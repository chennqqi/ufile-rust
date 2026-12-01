//! Multipart upload with bounded concurrency.
//!
//! Required environment variables:
//! `UFILE_PUBLIC_KEY`, `UFILE_PRIVATE_KEY`, `UFILE_REGION`, `UFILE_BUCKET`,
//! `UFILE_FILE` (local path).
//! Optional: `UFILE_KEY`, `UFILE_MIME`, `UFILE_CONCURRENCY`, `UFILE_PROXY_SUFFIX`.

use std::env;

use ufile::{Config, UfileClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = Config::new(
        env_var("UFILE_PUBLIC_KEY"),
        env_var("UFILE_PRIVATE_KEY"),
        env_var("UFILE_REGION"),
    );
    if let Ok(suffix) = env::var("UFILE_PROXY_SUFFIX") {
        config = config.with_proxy_suffix(suffix);
    }
    let client = UfileClient::new(config)?;
    let object = client.object(env_var("UFILE_BUCKET"));

    let path = env_var("UFILE_FILE");
    let key = env::var("UFILE_KEY").unwrap_or_else(|_| {
        std::path::Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "upload.bin".to_string())
    });
    let content_type = env::var("UFILE_MIME").ok();
    let concurrency = env::var("UFILE_CONCURRENCY")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(10);

    let result = object
        .upload_file_multipart(&key, &path, content_type.as_deref(), concurrency)
        .await?;
    println!("uploaded {path} -> {key:?}, etag={:?}", result.etag);

    let head = object.head(&key).await?;
    println!("remote size: {:?}", head.content_length);
    Ok(())
}

fn env_var(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("environment variable {name} is required"))
}
