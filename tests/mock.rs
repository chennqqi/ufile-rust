//! HTTP-level tests against a local mock server.
//!
//! These verify request URLs, query parameters, headers, bodies and response
//! parsing without needing UFile credentials.

use bytes::Bytes;
use ufile::{BucketType, Config, PutOptions, StorageClass, UfileClient};
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> UfileClient {
    UfileClient::new(
        Config::new("test-public", "test-private", "cn-bj").with_endpoint(server.uri()),
    )
    .unwrap()
}

#[tokio::test]
async fn put_bytes_sends_signed_request() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/dir/hello.txt"))
        .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"abc\""))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    let result = object
        .put_bytes("dir/hello.txt", "hello world", Some("text/plain"))
        .await
        .unwrap();
    assert_eq!(result.etag.as_deref(), Some("abc"));

    let requests = server.received_requests().await.unwrap();
    let request = &requests[0];
    assert_eq!(request.url.path(), "/dir/hello.txt");
    assert_eq!(
        request
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        // Reference vector for PUT, bucket=test-bucket, key=dir/hello.txt,
        // content-type=text/plain, empty Content-MD5 and Date.
        "UCloud test-public:U8SkeB4HI6mXgjkMvXFFIykHc1Y="
    );
    assert_eq!(request.headers.get("content-type").unwrap(), "text/plain");
    assert_eq!(request.body, b"hello world");
}

#[tokio::test]
async fn object_key_is_percent_encoded_in_path() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"abc\""))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    object
        .put_bytes("a b/中文.txt", "data", None)
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].url.path(), "/a%20b/%E4%B8%AD%E6%96%87.txt");
}

#[tokio::test]
async fn multipart_init_part_and_complete() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/big.bin"))
        .and(query_param("uploads", ""))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "UploadId": "up-1",
            "BlkSize": 4194304,
        })))
        .mount(&server)
        .await;

    Mock::given(method("PUT"))
        .and(path("/big.bin"))
        .and(query_param("uploadId", "up-1"))
        .and(query_param("partNumber", "0"))
        .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"etag0\""))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/big.bin"))
        .and(query_param("uploadId", "up-1"))
        .and(body_string_contains("etag0"))
        .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"final\""))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    let session = object
        .initiate_multipart("big.bin", Some("application/octet-stream"))
        .await
        .unwrap();
    assert_eq!(session.upload_id(), "up-1");
    assert_eq!(session.blk_size(), 4 * 1024 * 1024);

    let etag = session
        .upload_part(0, Bytes::from_static(b"part zero"))
        .await
        .unwrap();
    assert_eq!(etag, "etag0");

    let mut etags = std::collections::BTreeMap::new();
    etags.insert(0, etag);
    let result = session.complete(&etags, None).await.unwrap();
    assert_eq!(result.etag.as_deref(), Some("final"));
}

#[tokio::test]
async fn get_uses_presigned_query_and_no_authorization_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/hello.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok".to_vec()))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    let body = object.get_bytes("hello.txt").await.unwrap();
    assert_eq!(body.as_ref(), b"ok");

    let requests = server.received_requests().await.unwrap();
    let request = &requests[0];
    let query = request.url.query().unwrap();
    assert!(query.contains("UCloudPublicKey=test-public"));
    assert!(query.contains("Signature="));
    assert!(query.contains("Expires="));
    assert!(request.headers.get("authorization").is_none());
}

#[tokio::test]
async fn upload_callback_policy_is_signed_and_returned() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/policy.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string("callback-ok"))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    let policy_json = r#"{"callbackUrl":"http://example.com/cb"}"#;
    let result = object
        .put_bytes_with_policy("policy.txt", "data", Some("text/plain"), policy_json)
        .await
        .unwrap();
    assert_eq!(result.callback_ret.as_deref(), Some("callback-ok"));

    let requests = server.received_requests().await.unwrap();
    let authorization = requests[0]
        .headers
        .get("authorization")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(authorization.ends_with(&format!(":{}", ufile::encode_policy(policy_json))));
}

#[tokio::test]
async fn copy_signature_excludes_copy_source_header() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/dst/key"))
        .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"copy\""))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    object
        .copy("dst/key", "src-bucket", "src/key")
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let request = &requests[0];
    assert_eq!(
        request.headers.get("x-ufile-copy-source").unwrap(),
        "/src-bucket/src/key"
    );
    assert_eq!(
        request
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        // PUT, bucket=test-bucket, key=dst/key, empty MD5/Content-Type/Date.
        "UCloud test-public:9bFzrla5eo0X13iUs3Is2WEQ/3Q="
    );
}

#[tokio::test]
async fn upload_part_copy_signs_copy_headers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/big.bin"))
        .and(query_param("uploads", ""))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "UploadId": "up-1",
            "BlkSize": 4194304,
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/big.bin"))
        .and(query_param("uploadId", "up-1"))
        .and(query_param("partNumber", "0"))
        .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"copy-etag\""))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    let session = object
        .initiate_multipart("big.bin", Some("application/octet-stream"))
        .await
        .unwrap();
    let etag = session
        .upload_part_copy(0, "src", "source.bin", 0, 10)
        .await
        .unwrap();
    assert_eq!(etag, "copy-etag");

    let requests = server.received_requests().await.unwrap();
    let request = requests
        .iter()
        .find(|request| request.url.query().unwrap_or("").contains("partNumber=0"))
        .unwrap();
    assert_eq!(
        request.headers.get("x-ufile-copy-source").unwrap(),
        "/src/source.bin"
    );
    assert_eq!(
        request.headers.get("x-ufile-copy-source-range").unwrap(),
        "bytes=0-9"
    );
    assert_eq!(
        request
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "UCloud test-public:dELZgDIS1rZrF5KwUR9L0RgF20w="
    );
}

#[tokio::test]
async fn put_options_set_metadata_and_storage_class() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/opts.bin"))
        .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"opt\""))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    let options = PutOptions::new()
        .content_type("application/octet-stream")
        .storage_class(StorageClass::Ia)
        .metadata("env", "test");
    object
        .put_bytes_with_options("opts.bin", "data", &options)
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let request = &requests[0];
    assert_eq!(request.headers.get("x-ufile-storage-class").unwrap(), "IA");
    assert_eq!(request.headers.get("x-ufile-meta-env").unwrap(), "test");
    assert_eq!(
        request
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        // Content-Type is signed; metadata/storage-class headers are not.
        "UCloud test-public:sXtHarq9VCmvbWu9ltgRCWmZu2Y="
    );
}

#[tokio::test]
async fn invalid_metadata_name_is_rejected() {
    let server = MockServer::start().await;
    let object = client(&server).object("test-bucket");
    let options = PutOptions::new().metadata("bad name", "value");
    let error = object
        .put_bytes_with_options("opts.bin", "data", &options)
        .await
        .unwrap_err();
    assert!(matches!(error, ufile::UfileError::InvalidArgument(_)));
}

#[tokio::test]
async fn rename_uses_query_parameters() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/old.txt"))
        .and(query_param("newFileName", "new.txt"))
        .and(query_param("force", "true"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    object.rename("old.txt", "new.txt", true).await.unwrap();

    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests[0]
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "UCloud test-public:8qThW6W/OED1ad7FLm2hTsTk3KA="
    );
}

#[tokio::test]
async fn ranged_get_sends_range_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file.bin"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"0123456789".to_vec()))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    let data = object
        .get_range("file.bin", 10, Some(19))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(data.as_ref(), b"0123456789");

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].headers.get("range").unwrap(), "bytes=10-19");
}

#[tokio::test]
async fn multipart_init_options_set_headers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/opts.bin"))
        .and(query_param("uploads", ""))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "UploadId": "up-opts",
            "BlkSize": 4194304,
        })))
        .mount(&server)
        .await;

    let object = client(&server).object("test-bucket");
    let options = PutOptions::new()
        .content_type("application/octet-stream")
        .storage_class(StorageClass::Archive)
        .metadata("env", "test");
    object
        .initiate_multipart_with_options("opts.bin", &options)
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let request = &requests[0];
    assert_eq!(
        request.headers.get("x-ufile-storage-class").unwrap(),
        "ARCHIVE"
    );
    assert_eq!(request.headers.get("x-ufile-meta-env").unwrap(), "test");
}

#[tokio::test]
async fn bucket_management_uses_signed_query() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "RetCode": 0,
            "Action": "DescribeBucket",
            "DataSet": [{
                "BucketName": "demo",
                "Region": "cn-bj",
                "Type": "private",
                "BucketId": "id-1"
            }]
        })))
        .mount(&server)
        .await;

    let client = UfileClient::new(
        Config::new("test-public", "test-private", "cn-bj").with_bucket_host(server.uri()),
    )
    .unwrap();
    let response = client.describe_bucket(None, 0, 10, None).await.unwrap();
    assert_eq!(response.data_set.len(), 1);
    assert_eq!(response.data_set[0].bucket_name, "demo");

    let requests = server.received_requests().await.unwrap();
    let query = requests[0].url.query().unwrap();
    assert!(query.contains("Action=DescribeBucket"));
    assert!(query.contains("PublicKey=test-public"));
    assert!(query.contains("Signature=ba2e7963b998722105d63bf2e6fa8b79754ada0d"));
    assert!(!query.contains("Signature=&"));
}

#[tokio::test]
async fn create_bucket_parses_ret_code() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("Action", "CreateBucket"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "RetCode": 0,
            "Action": "CreateBucket",
            "BucketName": "demo",
            "BucketId": "id-1"
        })))
        .mount(&server)
        .await;

    let client = UfileClient::new(
        Config::new("test-public", "test-private", "cn-bj").with_bucket_host(server.uri()),
    )
    .unwrap();
    let response = client
        .create_bucket("demo", "cn-bj", BucketType::Private, None)
        .await
        .unwrap();
    assert_eq!(response.bucket_name, "demo");
    assert_eq!(response.ret_code, 0);
}
