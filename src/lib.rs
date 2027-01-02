pub mod grpc;
pub mod http_api;
pub mod media;
pub mod multipart;
pub mod quic;
pub mod reels;
pub mod search;
pub mod store;
pub mod thumbs;
pub mod transport;

/// Generated protobuf messages from `proto/fileserver.proto`.
pub mod proto {
    pub mod fs {
        include!(concat!(env!("OUT_DIR"), "/fs.rs"));
    }
}
