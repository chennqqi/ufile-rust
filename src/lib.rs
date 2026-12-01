//! Native Rust SDK for UCloud UFile (US3) object storage.
//!
//! This crate implements the UFile REST protocol directly (HMAC-SHA1 signatures,
//! native bucket/object endpoints), it is **not** an S3 compatibility layer.
//!
//! # Quick start
//!
//! ```no_run
//! use ufile::{Config, UfileClient};
//!
//! # async fn run() -> ufile::Result<()> {
//! let client = UfileClient::new(Config::new(
//!     std::env::var("UFILE_PUBLIC_KEY").unwrap(),
//!     std::env::var("UFILE_PRIVATE_KEY").unwrap(),
//!     "cn-bj",
//! ))?;
//!
//! let object = client.object("my-bucket");
//! object.put_bytes("hello.txt", "hello world", Some("text/plain")).await?;
//! let data = object.get_bytes("hello.txt").await?;
//! # Ok(())
//! # }
//! ```
//!
//! See the `examples/` directory for runnable programs.

#![forbid(unsafe_code)]

pub mod auth;
pub mod bucket;
pub mod client;
pub mod config;
pub mod error;
pub mod etag;
mod http;
pub mod multipart;
pub mod object;

pub use auth::{encode_policy, Signer};
pub use bucket::{BucketDataSet, BucketListResponse, BucketResponse, BucketType, DomainSet};
pub use client::UfileClient;
pub use config::{Config, Credentials, Scheme};
pub use error::{Result, UfileError};
pub use etag::{etag_bytes, etag_file, etag_reader, BLOCK_SIZE as ETAG_BLOCK_SIZE};
pub use multipart::{ListPartsResponse, MultipartInitResponse, MultipartPart, MultipartUpload};
pub use object::{
    AccessControlList, AccessControlPolicy, CommonPrefix, FileDataSet, FileListResponse,
    HeadObject, ListObjectsResponse, ObjectClient, ObjectInfo, ObjectResponse, Owner,
    PutObjectResult, PutOptions, StorageClass, Tag, TagSet,
};
