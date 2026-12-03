//! okkama-grpc-core: the gRPC client behind okkama-grpc, over tonic, with no
//! Okkama SDK dependency. Messages are opaque bytes (the Okkama side encodes
//! protobuf); this crate moves them, with metadata, deadlines, cancellation,
//! statuses and bounded server streams.
//!
//! Everything that waits runs on the crate's own Tokio runtime
//! ([`runtime`]); a caller on another thread waits in short slices and can
//! give up between them ([`Stop`]), which is how the native extension honours
//! Okkama cancellation.

pub mod channel;
pub mod codec;
pub mod failure;
pub mod metadata;
pub mod options;
pub mod runtime;
pub mod status;
pub mod stream;
pub mod wait;

pub use channel::{Call, Channel, Reply};
pub use failure::Failure;
pub use metadata::{Metadata, RequestMetadata};
pub use options::{ChannelOptions, Tls};
pub use status::{Outcome, StatusInfo};
pub use stream::{Item, Stream};
pub use wait::Stop;
