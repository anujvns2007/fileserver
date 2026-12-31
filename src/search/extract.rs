//! Per-file content extraction and text chunking.

use super::Fail;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct RawChunk {
    pub kind: &'static str,
    pub text: String,
    pub ts: Option<[f32; 2]>,
}

#[derive(Debug)]
pub struct Extracted {
    pub chunks: Vec<RawChunk>,
    pub source: &'static str,
}

const CHUNK_CHARS: usize = 800;
const MAX_CHUNKS: usize = 64;
const MAX_TEXT_BYTES: u64 = 1024 * 1024;

pub fn chunk_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for para in text.split("\n\n") {
        let para = para.trim();
        if para.is_empty() {
            continue;
        }
        if out.len() + 1 >= MAX_CHUNKS {
            break;
        }
        if cur.len() + para.len() + 2 <= CHUNK_CHARS {
            if !cur.is_empty() {
                cur.push_str("\n\n");
            }
            cur.push_str(para);
            continue;
        }
        if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            if out.len() >= MAX_CHUNKS {
                break;
            }
        }
        // Long paragraph: split on sentence-ish boundaries, then hard-split.
        let mut rest = para;
        while rest.chars().count() > CHUNK_CHARS && out.len() < MAX_CHUNKS {
            let mut cut = CHUNK_CHARS;
            let boundary = rest
                .char_indices()
                .take(CHUNK_CHARS + 1)
                .filter(|(_, c)| matches!(c, '.' | '!' | '?' | '\n'))
                .map(|(i, c)| i + c.len_utf8())
                .last();
            if let Some(b) = boundary {
                if b * 2 >= CHUNK_CHARS {
                    cut = rest[..b].chars().count();
                }
            }
            let byte_idx = rest
                .char_indices()
                .nth(cut)
                .map(|(i, _)| i)
                .unwrap_or(rest.len());
            out.push(rest[..byte_idx].trim().to_string());
            rest = rest[byte_idx..].trim_start();
        }
        cur = rest.to_string();
    }
    if !cur.trim().is_empty() && out.len() < MAX_CHUNKS {
        out.push(cur.trim().to_string());
    }
    out.into_iter().filter(|c| !c.is_empty()).collect()
}

pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let in_tag = false;
    let mut skip_until: Option<&str> = None;
    let bytes = html.as_bytes();
    let mut i = 0;
    let lower = html.to_ascii_lowercase();
    while i < bytes.len() {
        if let Some(end) = skip_until {
            if let Some(pos) = lower[i..].find(end) {
                i += pos + end.len();
                skip_until = None;
            } else {
                break;
            }
            continue;
        }
        let c = bytes[i] as char;
        if c == '<' {
            for tag in ["script", "style"] {
                let open = format!("<{tag}");
                if lower[i..].starts_with(&open) {
                    skip_until = Some(if tag == "script" {
                        "</script>"
                    } else {
                        "</style>"
                    });
                    break;
                }
            }
            if skip_until.is_none() {
                // Read the whole tag; block tags become whitespace.
                let close = lower[i..]
                    .find('>')
                    .map(|p| i + p)
                    .unwrap_or(bytes.len() - 1);
                let tag = &lower[i..=close];
                if tag.starts_with("<br")
                    || tag.starts_with("</p")
                    || tag.starts_with("</div")
                    || tag.starts_with("</h")
                    || tag.starts_with("</li")
                    || tag.starts_with("</tr")
                {
                    out.push('\n');
                }
                i = close + 1;
                continue;
            }
            continue;
        }
        // Copy text up to the next '<' or entity.
        if c == '&' {
            // Entity window must end on a char boundary (non-ASCII after '&' used to panic).
            let mut win_end = (i + 10).min(html.len());
            while win_end > i && !html.is_char_boundary(win_end) {
                win_end -= 1;
            }
            if let Some(semi) = html[i..win_end].find(';') {
                let ent = &html[i + 1..i + semi];
                let decoded = match ent {
                    "amp" => Some("&"),
                    "lt" => Some("<"),
                    "gt" => Some(">"),
                    "quot" => Some("\""),
                    "apos" | "#39" => Some("'"),
                    "nbsp" => Some(" "),
                    _ => None,
                };
                if let Some(d) = decoded {
                    out.push_str(d);
                    i += semi + 1;
                    continue;
                }
            }
        }
        if !in_tag {
            out.push(html[i..].chars().next().unwrap_or(c));
            i += html[i..]
                .chars()
                .next()
                .map(|ch| ch.len_utf8())
                .unwrap_or(1);
        } else {
            i += 1;
        }
    }
    let _ = (in_tag, bytes);
    // Collapse runs of blank lines / spaces.
    let mut lines: Vec<&str> = out
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    lines.dedup();
    lines.join("\n")
}

fn strip_tags(xml: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut last_space = true;
    for ch in xml.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => {
                if ch == ' ' && last_space {
                    continue;
                }
                last_space = ch.is_whitespace();
                out.push(ch);
            }
            _ => {}
        }
    }
    out.trim().to_string()
}

fn lower_ext(name: &str) -> String {
    name.rsplit('.').next().unwrap_or("").to_ascii_lowercase()
}

fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "heic" | "heif"
    )
}

fn is_text_ext(ext: &str) -> bool {
    matches!(
        ext,
        "txt"
            | "md"
            | "markdown"
            | "json"
            | "csv"
            | "tsv"
            | "xml"
            | "html"
            | "htm"
            | "log"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "rs"
            | "py"
            | "js"
            | "ts"
            | "css"
            | "sh"
            | "c"
            | "cpp"
            | "h"
            | "java"
            | "go"
            | "sql"
    )
}

fn extract_text_file(path: &Path, ext: &str) -> Result<Extracted, Fail> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_TEXT_BYTES)
        .read_to_end(&mut buf)?;
    let raw = String::from_utf8_lossy(&buf);
    let text = if matches!(ext, "html" | "htm" | "xml") {
        html_to_text(&raw)
    } else {
        raw.into_owned()
    };
    Ok(Extracted {
        chunks: chunk_text(&text)
            .into_iter()
            .map(|t| RawChunk {
                kind: "text",
                text: t,
                ts: None,
            })
            .collect(),
        source: "text",
    })
}

fn extract_zip_xml(path: &Path, entry: &str) -> Result<Extracted, Fail> {
    let file = std::fs::File::open(path)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| Fail::Decode(e.to_string()))?;
    let mut xml = String::new();
    {
        use std::io::Read;
        let mut f = zip
            .by_name(entry)
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let mut raw = Vec::new();
        f.by_ref().take(MAX_TEXT_BYTES).read_to_end(&mut raw)?;
        xml = String::from_utf8_lossy(&raw).into_owned();
    }
    let text = strip_tags(&xml);
    Ok(Extracted {
        chunks: chunk_text(&text)
            .into_iter()
            .map(|t| RawChunk {
                kind: "text",
                text: t,
                ts: None,
            })
            .collect(),
        source: "text",
    })
}

const MAX_PDF_BYTES: u64 = 40 * 1024 * 1024;

fn extract_pdf(path: &Path) -> Result<Extracted, Fail> {
    if std::fs::metadata(path)
        .map(|m| m.len() > MAX_PDF_BYTES)
        .unwrap_or(false)
    {
        return Err(Fail::TooLarge);
    }
    let bytes = std::fs::read(path)?;
    let text =
        pdf_extract::extract_text_from_mem(&bytes).map_err(|e| Fail::Decode(e.to_string()))?;
    let chunks: Vec<RawChunk> = chunk_text(&text)
        .into_iter()
        .map(|t| RawChunk {
            kind: "text",
            text: t,
            ts: None,
        })
        .collect();
    if chunks.is_empty() {
        return Err(Fail::Decode("no_text".into()));
    }
    Ok(Extracted {
        chunks,
        source: "text",
    })
}

fn is_media(ext: &str) -> bool {
    matches!(
        ext,
        "mp3"
            | "m4a"
            | "aac"
            | "wav"
            | "flac"
            | "ogg"
            | "oga"
            | "opus"
            | "aiff"
            | "aif"
            | "mp4"
            | "m4v"
            | "mov"
            | "webm"
            | "mkv"
    )
}

pub fn extract(path: &Path, name: &str, mime: &str, _category: &str) -> Result<Extracted, Fail> {
    let ext = lower_ext(name);
    if is_image_ext(&ext) || mime.starts_with("image/") {
        if matches!(ext.as_str(), "heic" | "heif") {
            return Ok(Extracted {
                chunks: vec![],
                source: "filename",
            });
        }
        return Ok(Extracted {
            chunks: vec![RawChunk {
                kind: "image",
                text: name.to_string(),
                ts: None,
            }],
            source: "vision",
        });
    }
    if ext == "pdf" || mime == "application/pdf" {
        return extract_pdf(path);
    }
    if ext == "docx" {
        return extract_zip_xml(path, "word/document.xml");
    }
    if ext == "odt" {
        return extract_zip_xml(path, "content.xml");
    }
    if is_text_ext(&ext) || mime.starts_with("text/") {
        return extract_text_file(path, &ext);
    }
    if is_media(&ext) || mime.starts_with("audio/") || mime.starts_with("video/") {
        return Ok(Extracted {
            chunks: vec![],
            source: "media",
        });
    }
    Ok(Extracted {
        chunks: vec![],
        source: "filename",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_text_splits_on_boundaries_and_caps_64() {
        let s = "para one. ".repeat(200);
        let c = chunk_text(&s);
        assert!(c.len() <= 64);
        assert!(c.iter().all(|x| x.chars().count() <= 1200));
        assert!(c[0].starts_with("para one."));
    }

    #[test]
    fn html_strips_tags_and_script() {
        assert_eq!(
            html_to_text("<p>Hi <b>there</b><script>x()</script></p>").trim(),
            "Hi there"
        );
        assert_eq!(html_to_text("a &amp; b<br>c").trim(), "a & b\nc");
    }

    #[test]
    fn html_to_text_is_utf8_safe() {
        // '&' followed by multibyte chars: slicing a fixed byte window used to panic mid-char.
        let s = "<p>R&amp;D café & éééééé 日本語</p>";
        let out = html_to_text(s);
        assert!(out.contains("café"), "{out}");
        assert!(out.contains("日本語"), "{out}");
        assert_eq!(html_to_text("&nbsp;x").trim(), "x");
        assert!(html_to_text("&é").contains("é"));
        // '&' at an index where i+10 lands inside a multibyte char
        let s2 = "&ééééééééééééé";
        let _ = html_to_text(s2);
        let s3 = "x&🎉🎉🎉🎉hello";
        let _ = html_to_text(s3);
    }

    #[test]
    fn extracts_txt_html_docx_pdf() {
        let d = tempfile::tempdir().unwrap();
        let txt = d.path().join("note.txt");
        std::fs::write(&txt, "hello zanzibar note").unwrap();
        let e = extract(&txt, "note.txt", "text/plain", "file").unwrap();
        assert!(e.chunks.iter().any(|c| c.text.contains("zanzibar")));

        let html = d.path().join("page.html");
        std::fs::write(
            &html,
            "<html><body><h1>Hello</h1><p>quokka sighting</p></body></html>",
        )
        .unwrap();
        let e = extract(&html, "page.html", "text/html", "file").unwrap();
        assert!(e.chunks.iter().any(|c| c.text.contains("quokka")));

        let docx = d.path().join("doc.docx");
        {
            use std::io::Write;
            let mut zw = zip::ZipWriter::new(std::fs::File::create(&docx).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("word/document.xml", opts).unwrap();
            zw.write_all(b"<w:document><w:body><w:p><w:r><w:t>narwhal memo</w:t></w:r></w:p></w:body></w:document>").unwrap();
            zw.finish().unwrap();
        }
        let e = extract(
            &docx,
            "doc.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "file",
        )
        .unwrap();
        assert!(e.chunks.iter().any(|c| c.text.contains("narwhal")));

        let pdf = d.path().join("paper.pdf");
        std::fs::write(&pdf, minimal_pdf("pangolin")).unwrap();
        let e = extract(&pdf, "paper.pdf", "application/pdf", "file").unwrap();
        assert!(
            e.chunks.iter().any(|c| c.text.contains("pangolin")),
            "{:?}",
            e.chunks
        );
    }

    #[test]
    fn empty_or_scanned_pdf_is_skipped_with_reason() {
        let d = tempfile::tempdir().unwrap();
        let pdf = d.path().join("bad.pdf");
        std::fs::write(&pdf, b"not a pdf").unwrap();
        let e = extract(&pdf, "bad.pdf", "application/pdf", "file");
        assert!(matches!(e, Err(Fail::Decode(_))));
        let img = d.path().join("photo.heic");
        std::fs::write(&img, b"xx").unwrap();
        let e = extract(&img, "photo.heic", "image/heic", "camera").unwrap();
        assert_eq!(e.source, "filename");
    }

    #[test]
    fn image_is_a_single_image_chunk_with_filename_text() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("beach.jpg");
        std::fs::write(&p, b"xx").unwrap();
        let e = extract(&p, "beach.jpg", "image/jpeg", "camera").unwrap();
        assert_eq!(e.source, "vision");
        assert_eq!(e.chunks.len(), 1);
        assert_eq!(e.chunks[0].kind, "image");
        assert_eq!(e.chunks[0].text, "beach.jpg");
    }

    /// Minimal single-page PDF with one Helvetica text line.
    pub fn minimal_pdf(word: &str) -> Vec<u8> {
        let content = format!("BT /F1 24 Tf 72 720 Td ({word}) Tj ET");
        let objs: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{}\nendobj\n", i + 1, o));
        }
        let xref = out.len();
        out.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objs.len() + 1
        ));
        for off in &offsets {
            out.push_str(&format!("{off:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        ));
        out.into_bytes()
    }
}
