fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=proto/fileserver.proto");
    let fds = protox::compile(["proto/fileserver.proto"], ["proto"])
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    let mut config = prost_build::Config::new();
    config.bytes([".fs.UploadChunkRequest.data"]);
    config.compile_fds(fds)
}
