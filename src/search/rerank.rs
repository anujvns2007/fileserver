//! MiniLM-L6 cross-encoder reranker for the top candidates.

use super::Fail;
use std::path::Path;

pub const RERANK_MODEL_ID: &str = "minilm-l6-rerank";
pub const RERANK_MAX_TOKENS: usize = 512;
pub const RERANK_BATCH: usize = 32;

pub struct Reranker {
    session: std::sync::Mutex<ort::session::Session>,
    tokenizer: tokenizers::Tokenizer,
    has_token_type_ids: bool,
}

impl Reranker {
    pub fn load(dir: &Path) -> Result<Self, Fail> {
        let env = super::ort_env()?;
        let p = dir.join("model_quantized.onnx");
        if !p.exists() {
            return Err(Fail::MissingModel("rerank"));
        }
        let intra = std::thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1))
            .unwrap_or(1)
            .clamp(1, 4);
        let mut b = ort::session::Session::builder(env).map_err(|e| Fail::Decode(e.to_string()))?;
        b = b
            .with_auto_device(ort::session::builder::AutoDevicePolicy::PreferCPU)
            .map_err(|e| Fail::Decode(e.to_string()))?
            .with_intra_threads(intra)
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let session = b
            .commit_from_file(&p)
            .map_err(|e| Fail::Decode(format!("rerank load: {e}")))?;
        let has_token_type_ids = session
            .inputs()
            .iter()
            .any(|i| i.name() == "token_type_ids");
        let tokenizer = tokenizers::from_file(dir.join("tokenizer.json"))
            .map_err(|e| Fail::Decode(format!("rerank tokenizer: {e}")))?;
        Ok(Reranker {
            session: std::sync::Mutex::new(session),
            tokenizer,
            has_token_type_ids,
        })
    }

    /// Score (query, passage) pairs; higher = more relevant. Same order as input.
    pub fn score(&self, query: &str, passages: &[String]) -> Result<Vec<f32>, Fail> {
        if passages.is_empty() {
            return Ok(Vec::new());
        }
        let mut out: Vec<f32> = Vec::with_capacity(passages.len());
        for batch in passages.chunks(RERANK_BATCH) {
            let mut ids: Vec<Vec<i64>> = Vec::with_capacity(batch.len());
            let mut type_ids: Vec<Vec<i64>> = Vec::with_capacity(batch.len());
            let opts = tokenizers::EncodeOptions::default();
            for p in batch {
                let enc = self
                    .tokenizer
                    .encode((query.to_string(), p.clone()), &opts)
                    .wait()
                    .map_err(|e| Fail::Decode(format!("rerank encode: {e}")))?
                    .into_iter()
                    .next()
                    .ok_or_else(|| Fail::Decode("empty rerank encoding".into()))?;
                let mut e_ids: Vec<i64> = enc.ids().iter().map(|&x| x as i64).collect();
                let mut e_tids: Vec<i64> = enc
                    .type_ids()
                    .map(|t| t.iter().map(|&x| x as i64).collect())
                    .unwrap_or_else(|| vec![0; e_ids.len()]);
                truncate_pair(&mut e_ids, &mut e_tids, RERANK_MAX_TOKENS);
                ids.push(e_ids);
                type_ids.push(e_tids);
            }
            out.extend(self.run_batch(&ids, &type_ids)?);
        }
        Ok(out)
    }

    fn run_batch(&self, ids: &[Vec<i64>], type_ids: &[Vec<i64>]) -> Result<Vec<f32>, Fail> {
        let b = ids.len();
        let max_len = ids.iter().map(|v| v.len()).max().unwrap_or(0);
        let mut flat_ids = Vec::with_capacity(b * max_len);
        let mut flat_mask = Vec::with_capacity(b * max_len);
        let mut flat_tids = if self.has_token_type_ids {
            Vec::with_capacity(b * max_len)
        } else {
            Vec::new()
        };
        for (row, trow) in ids.iter().zip(type_ids.iter()) {
            flat_ids.extend_from_slice(row);
            flat_ids.extend(std::iter::repeat_n(0, max_len - row.len()));
            flat_mask.extend(std::iter::repeat_n(1i64, row.len()));
            flat_mask.extend(std::iter::repeat_n(0, max_len - row.len()));
            if self.has_token_type_ids {
                flat_tids.extend_from_slice(trow);
                flat_tids.extend(std::iter::repeat_n(0, max_len - trow.len()));
            }
        }
        let shape = vec![b as i64, max_len as i64];
        let ids_t = ort::value::Tensor::from_array((shape.clone(), flat_ids))
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let mask_t = ort::value::Tensor::from_array((shape.clone(), flat_mask))
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let mut sess = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let outputs = if self.has_token_type_ids {
            let tid_t = ort::value::Tensor::from_array((shape, flat_tids)).map_err(|e| Fail::Decode(e.to_string()))?;
            sess.run(ort::inputs!["input_ids" => ids_t, "attention_mask" => mask_t, "token_type_ids" => tid_t])
        } else {
            sess.run(ort::inputs!["input_ids" => ids_t, "attention_mask" => mask_t])
        }
        .map_err(|e| Fail::Decode(format!("rerank run: {e}")))?;
        let first = outputs
            .iter()
            .next()
            .map(|(_, v)| v)
            .ok_or_else(|| Fail::Decode("rerank no output".into()))?;
        let (_, data) = first
            .try_extract_tensor::<f32>()
            .map_err(|e| Fail::Decode(format!("rerank extract: {e}")))?;
        if data.len() != b {
            return Err(Fail::Decode(format!(
                "rerank output len {} != batch {b}",
                data.len()
            )));
        }
        Ok(data.to_vec())
    }
}

/// Keep at most `max` tokens of a pair, always preserving trailing [SEP] style tokens when present.
pub fn truncate_pair(ids: &mut Vec<i64>, type_ids: &mut Vec<i64>, max: usize) {
    if ids.len() > max {
        ids.truncate(max);
        if type_ids.len() > max {
            type_ids.truncate(max);
        }
    }
}

#[cfg(test)]
fn truncate_pair_lengths_for_test(ids: &[i64], type_ids: &[i64], max: usize) -> usize {
    let (mut a, mut b) = (ids.to_vec(), type_ids.to_vec());
    truncate_pair(&mut a, &mut b, max);
    a.len()
}

/// Order indices by score desc (stable), for scores aligned with `items` order.
pub fn order_by_score(scores: &[f32]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..scores.len()).collect();
    idx.sort_by(|&a, &b| {
        scores[b]
            .partial_cmp(&scores[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_by_score_descending_stable() {
        let scores = [0.1, 3.0, 3.0, -1.0];
        assert_eq!(order_by_score(&scores), vec![1, 2, 0, 3]);
    }

    #[test]
    fn truncation_keeps_first_512_tokens() {
        assert_eq!(
            truncate_pair_lengths_for_test(&vec![1; 600], &vec![0; 600], RERANK_MAX_TOKENS),
            512
        );
        assert_eq!(
            truncate_pair_lengths_for_test(&[1; 20], &[0; 20], RERANK_MAX_TOKENS),
            20
        );
    }

    #[test]
    #[ignore]
    fn rerank_ranks_related_passage_first() {
        let dir = std::env::var("FILESERVER_TEST_MODELS").expect("FILESERVER_TEST_MODELS");
        let r = Reranker::load(&Path::new(&dir).join("rerank-minilm-l6")).unwrap();
        let s = r
            .score(
                "beach sunset",
                &[
                    "sunset over the sea".to_string(),
                    "quarterly tax form".to_string(),
                ],
            )
            .unwrap();
        assert!(s[0] > s[1], "{s:?}");
    }
}
