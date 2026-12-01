//! Upload, inspect, download, pre-sign and delete a small object.
//!
//! Required environment variables:
//! `UFILE_PUBLIC_KEY`, `UFILE_PRIVATE_KEY`, `UFILE_REGION`, `UFILE_BUCKET`.
//! Optional: `UFILE_KEY`, `UFILE_PROXY_SUFFIX`.

use std::env;
use std::time::Duration;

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
    let key = env::var("UFILE_KEY").unwrap_or_else(|_| "ufile-rust/hello.txt".to_string());

    let result = object
        .put_bytes(&key, "hello from ufile-rust", Some("text/plain"))
        .await?;
    println!("uploaded {key:?}, etag={:?}", result.etag);

    let head = object.head(&key).await?;
    println!(
        "head: size={:?}, content_type={:?}, etag={:?}",
        head.content_length, head.content_type, head.etag
    );

    let body = object.get_bytes(&key).await?;
    println!("downloaded: {}", String::from_utf8_lossy(&body));

    let url = object.presigned_get_url(&key, Duration::from_secs(3600))?;
    println!("pre-signed URL (valid 1h): {url}");

    object.delete(&key).await?;
    println!("deleted {key:?}");
    Ok(())
}

fn env_var(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("environment variable {name} is required"))
}
