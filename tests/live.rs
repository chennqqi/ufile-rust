//! Live integration tests.
//!
//! These tests talk to a real UFile bucket and are ignored by default:
//!
//! ```bash
//! UFILE_PUBLIC_KEY=... UFILE_PRIVATE_KEY=... UFILE_REGION=cn-bj UFILE_BUCKET=... \
//!     cargo test --test live -- --ignored --nocapture
//! ```

use std::env;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ufile::{Config, ObjectClient, UfileClient};

fn object_client() -> (UfileClient, ObjectClient) {
    let mut config = Config::new(
        env::var("UFILE_PUBLIC_KEY").expect("UFILE_PUBLIC_KEY is required"),
        env::var("UFILE_PRIVATE_KEY").expect("UFILE_PRIVATE_KEY is required"),
        env::var("UFILE_REGION").expect("UFILE_REGION is required"),
    );
    if let Ok(suffix) = env::var("UFILE_PROXY_SUFFIX") {
        config = config.with_proxy_suffix(suffix);
    }
    if let Ok(endpoint) = env::var("UFILE_CUSTOM_ENDPOINT") {
        config = config.with_endpoint(endpoint);
    }
    if let Ok(token) = env::var("UFILE_SECURITY_TOKEN") {
        config = config.with_security_token(token);
    }
    let client = UfileClient::new(config).expect("failed to build UFile client");
    let bucket = env::var("UFILE_BUCKET").expect("UFILE_BUCKET is required");
    (client.clone(), client.object(bucket))
}

fn object_key(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}/{}-{nanos}.bin", std::process::id())
}

fn temp_path(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    env::temp_dir().join(format!("ufile-rust-{}-{nanos}-{name}", std::process::id()))
}

#[tokio::test]
#[ignore = "requires real UFile credentials"]
async fn put_get_head_delete_roundtrip() {
    let (_client, object) = object_client();
    let key = object_key("ufile-rust-test");
    let data = b"hello from ufile-rust integration test";

    let put = object
        .put_bytes(&key, data.as_slice(), Some("text/plain"))
        .await
        .expect("put failed");
    assert!(put.etag.is_some(), "PUT should return an ETag");

    let head = object.head(&key).await.expect("head failed");
    assert_eq!(head.content_length, Some(data.len() as u64));
    assert_eq!(head.etag.as_deref(), Some(ufile::etag_bytes(data).as_str()));

    let downloaded = object.get_bytes(&key).await.expect("get failed");
    assert_eq!(downloaded.as_ref(), data);

    object.delete(&key).await.expect("delete failed");
    let error = object
        .get_bytes(&key)
        .await
        .expect_err("object should be gone");
    assert!(error.is_not_found(), "unexpected error: {error}");
}

#[tokio::test]
#[ignore = "requires real UFile credentials"]
async fn form_upload_roundtrip() {
    let (_client, object) = object_client();
    let key = object_key("ufile-rust-test-form");
    let path = temp_path("form.txt");
    let data = b"form upload body";
    tokio::fs::write(&path, data).await.unwrap();

    object
        .post_form_file(&key, &path, Some("text/plain"))
        .await
        .expect("form upload failed");
    let downloaded = object.get_bytes(&key).await.expect("get failed");
    assert_eq!(downloaded.as_ref(), data);
    object.delete(&key).await.expect("delete failed");
    let _ = tokio::fs::remove_file(&path).await;
}

#[tokio::test]
#[ignore = "requires real UFile credentials"]
async fn multipart_upload_roundtrip() {
    let (_client, object) = object_client();
    let key = object_key("ufile-rust-test-multipart");
    let path = temp_path("multipart.bin");

    let data = vec![0x5au8; 9 * 1024 * 1024 + 7];
    tokio::fs::write(&path, &data).await.unwrap();

    let result = object
        .upload_file_multipart(&key, &path, Some("application/octet-stream"), 3)
        .await
        .expect("multipart upload failed");
    assert!(result.etag.is_some());

    let head = object.head(&key).await.expect("head failed");
    assert_eq!(head.content_length, Some(data.len() as u64));
    assert_eq!(
        head.etag.as_deref(),
        Some(ufile::etag_file(&path).unwrap().as_str())
    );

    object.delete(&key).await.expect("delete failed");
    let _ = tokio::fs::remove_file(&path).await;
}

#[tokio::test]
#[ignore = "requires real UFile credentials"]
async fn rename_and_range_roundtrip() {
    let (_client, object) = object_client();
    let key = object_key("ufile-rust-test-rename");
    let renamed = format!("{key}.renamed");
    let data: Vec<u8> = (0..100u8).collect();

    object
        .put_bytes(&key, data.clone(), Some("application/octet-stream"))
        .await
        .expect("put failed");

    let range = object
        .get_range(&key, 10, Some(19))
        .await
        .expect("ranged get failed")
        .bytes()
        .await
        .expect("range body failed");
    assert_eq!(range.as_ref(), &data[10..=19]);

    object
        .rename(&key, &renamed, true)
        .await
        .expect("rename failed");
    let moved = object
        .get_bytes(&renamed)
        .await
        .expect("get renamed failed");
    assert_eq!(moved.as_ref(), data.as_slice());

    object.delete(&renamed).await.expect("delete failed");
    let _ = object.delete(&key).await;
}

#[tokio::test]
#[ignore = "requires real UFile credentials"]
async fn presigned_get_url_works() {
    let (_client, object) = object_client();
    let key = object_key("ufile-rust-test-presign");
    let data = b"presigned body";

    object
        .put_bytes(&key, data.as_slice(), Some("text/plain"))
        .await
        .expect("put failed");

    let url = object
        .presigned_get_url(&key, Duration::from_secs(300))
        .expect("presign failed");
    let response = reqwest::get(&url).await.expect("presigned GET failed");
    assert!(response.status().is_success());
    assert_eq!(response.bytes().await.unwrap().as_ref(), data);

    object.delete(&key).await.expect("delete failed");
}
