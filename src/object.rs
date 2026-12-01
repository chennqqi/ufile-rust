//! Object (file) operations against the native UFile object endpoint.

use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures_util::Stream;
use reqwest::header::{HeaderMap, CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Body, Method, RequestBuilder, Response};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::io::AsyncRead;
use tokio_util::io::ReaderStream;
use url::Url;

use crate::auth::encode_policy;
use crate::client::UfileClient;
use crate::error::{Result, UfileError};
use crate::http::{
    build_url, check_response, etag_from_headers, header_string, headers_to_vec, md5_file, md5_hex,
    object_base_url, parse_json,
};

pub(crate) const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";

/// Options for simple `PUT` uploads: content type, storage class, user
/// metadata (`X-Ufile-Meta-*`) and an optional upload-callback policy.
#[derive(Clone, Debug, Default)]
pub struct PutOptions {
    pub content_type: Option<String>,
    pub storage_class: Option<StorageClass>,
    /// Custom metadata; emitted as `X-Ufile-Meta-<key>` headers.
    pub metadata: Vec<(String, String)>,
    /// Raw JSON upload policy; URL-safe Base64 encoded before signing.
    pub policy_json: Option<String>,
}

impl PutOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }

    pub fn storage_class(mut self, storage_class: StorageClass) -> Self {
        self.storage_class = Some(storage_class);
        self
    }

    /// Add a custom metadata entry (`X-Ufile-Meta-<name>`).
    pub fn metadata(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.push((name.into(), value.into()));
        self
    }

    pub fn policy_json(mut self, policy_json: impl Into<String>) -> Self {
        self.policy_json = Some(policy_json.into());
        self
    }
}

/// Client bound to one bucket (and optionally a region / custom endpoint).
#[derive(Clone, Debug)]
pub struct ObjectClient {
    client: UfileClient,
    bucket: String,
    region: String,
    endpoint: Option<String>,
}

impl ObjectClient {
    pub(crate) fn new(client: UfileClient, bucket: String, region: String) -> Self {
        let endpoint = client.config().endpoint.clone();
        Self {
            client,
            bucket,
            region,
            endpoint,
        }
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn region(&self) -> &str {
        &self.region
    }

    /// Override the region used to build the object host.
    pub fn with_region(mut self, region: impl Into<String>) -> Self {
        self.region = region.into();
        self
    }

    /// Use a custom domain (or a custom endpoint with a path prefix).
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    pub fn ufile(&self) -> &UfileClient {
        &self.client
    }

    /// Public (unsigned) URL of an object.
    pub fn public_url(&self, key: &str) -> Result<String> {
        Ok(self.url(key, None, &[])?.into())
    }

    /// Generate a signed URL valid for `expires` from now.
    pub fn presigned_url(&self, key: &str, method: &str, expires: Duration) -> Result<String> {
        require_key(key)?;
        let signer = self.client.signer();
        if signer.is_anonymous() {
            return Err(UfileError::Config(
                "pre-signed URLs require a non-empty public/private key pair".to_string(),
            ));
        }
        let expires_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| UfileError::Unexpected(format!("system clock before UNIX epoch: {e}")))?
            .as_secs()
            .saturating_add(expires.as_secs());
        let signature = signer
            .presigned_signature(method, &self.bucket, key, "", "", expires_at)
            .ok_or_else(|| UfileError::Signature("could not sign URL".to_string()))?;

        let mut url = self.url(key, None, &[])?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("UCloudPublicKey", signer.public_key())
                .append_pair("Signature", &signature)
                .append_pair("Expires", &expires_at.to_string());
            if let Some(token) = self.client.security_token() {
                pairs.append_pair("SecurityToken", token);
            }
        }
        Ok(url.into())
    }

    /// Convenience for [`Self::presigned_url`] with `GET`.
    pub fn presigned_get_url(&self, key: &str, expires: Duration) -> Result<String> {
        self.presigned_url(key, "GET", expires)
    }

    /// Upload an in-memory buffer with `PUT`.
    pub async fn put_bytes(
        &self,
        key: &str,
        data: impl Into<Bytes>,
        content_type: Option<&str>,
    ) -> Result<PutObjectResult> {
        let options = PutOptions {
            content_type: content_type.map(ToString::to_string),
            ..PutOptions::default()
        };
        self.put_bytes_with_options(key, data, &options).await
    }

    /// Upload in-memory data with an upload-callback policy (raw JSON).
    ///
    /// The policy is URL-safe Base64 encoded and appended to the signature,
    /// matching UFile's upload-callback protocol.
    pub async fn put_bytes_with_policy(
        &self,
        key: &str,
        data: impl Into<Bytes>,
        content_type: Option<&str>,
        policy_json: &str,
    ) -> Result<PutObjectResult> {
        let options = PutOptions {
            content_type: content_type.map(ToString::to_string),
            policy_json: Some(policy_json.to_string()),
            ..PutOptions::default()
        };
        self.put_bytes_with_options(key, data, &options).await
    }

    /// Upload in-memory data with storage class, metadata and/or policy options.
    pub async fn put_bytes_with_options(
        &self,
        key: &str,
        data: impl Into<Bytes>,
        options: &PutOptions,
    ) -> Result<PutObjectResult> {
        self.put_bytes_internal(key, data.into(), options).await
    }

    async fn put_bytes_internal(
        &self,
        key: &str,
        data: Bytes,
        options: &PutOptions,
    ) -> Result<PutObjectResult> {
        require_key(key)?;
        validate_put_options(options)?;
        let content_type = options
            .content_type
            .as_deref()
            .unwrap_or(DEFAULT_CONTENT_TYPE);
        let policy = options
            .policy_json
            .as_deref()
            .filter(|policy| !policy.is_empty())
            .map(encode_policy);
        let md5 = self.verify_md5().then(|| md5_hex(&data));
        let authorization = self.authorization(
            "PUT",
            key,
            md5.as_deref().unwrap_or(""),
            content_type,
            &[],
            policy.as_deref(),
        );

        let mut request = self
            .request(Method::PUT, key, None, &[])?
            .header(CONTENT_TYPE, content_type);
        request = apply_put_options(request, options);
        if let Some(md5) = &md5 {
            request = request.header("Content-MD5", md5);
        }
        let request = self.authorize(request, authorization);
        let response = check_response(request.body(data).send().await?).await?;
        PutObjectResult::from_response_with_policy(response, policy.is_some()).await
    }

    /// Upload a file with `PUT` (streams from disk).
    pub async fn put_file(
        &self,
        key: &str,
        path: impl AsRef<Path>,
        content_type: Option<&str>,
    ) -> Result<PutObjectResult> {
        let options = PutOptions {
            content_type: content_type.map(ToString::to_string),
            ..PutOptions::default()
        };
        self.put_file_with_options(key, path, &options).await
    }

    /// Upload a file with an upload-callback policy (raw JSON).
    pub async fn put_file_with_policy(
        &self,
        key: &str,
        path: impl AsRef<Path>,
        content_type: Option<&str>,
        policy_json: &str,
    ) -> Result<PutObjectResult> {
        let options = PutOptions {
            content_type: content_type.map(ToString::to_string),
            policy_json: Some(policy_json.to_string()),
            ..PutOptions::default()
        };
        self.put_file_with_options(key, path, &options).await
    }

    /// Upload a file with storage class, metadata and/or policy options.
    pub async fn put_file_with_options(
        &self,
        key: &str,
        path: impl AsRef<Path>,
        options: &PutOptions,
    ) -> Result<PutObjectResult> {
        self.put_file_internal(key, path.as_ref(), options).await
    }

    async fn put_file_internal(
        &self,
        key: &str,
        path: &Path,
        options: &PutOptions,
    ) -> Result<PutObjectResult> {
        require_key(key)?;
        validate_put_options(options)?;
        let file_metadata = tokio::fs::metadata(path).await?;
        let content_type = options
            .content_type
            .as_deref()
            .unwrap_or(DEFAULT_CONTENT_TYPE);
        let policy = options
            .policy_json
            .as_deref()
            .filter(|policy| !policy.is_empty())
            .map(encode_policy);
        let md5 = if self.verify_md5() {
            Some(md5_file(path).await?)
        } else {
            None
        };

        let authorization = self.authorization(
            "PUT",
            key,
            md5.as_deref().unwrap_or(""),
            content_type,
            &[],
            policy.as_deref(),
        );
        let file = tokio::fs::File::open(path).await?;
        let body = Body::wrap_stream(ReaderStream::new(file));

        let mut request = self
            .request(Method::PUT, key, None, &[])?
            .header(CONTENT_TYPE, content_type)
            .header(CONTENT_LENGTH, file_metadata.len().to_string());
        request = apply_put_options(request, options);
        if let Some(md5) = &md5 {
            request = request.header("Content-MD5", md5);
        }
        let request = self.authorize(request, authorization);
        let response = check_response(request.body(body).send().await?).await?;
        PutObjectResult::from_response_with_policy(response, policy.is_some()).await
    }

    /// Upload from a tokio `AsyncRead` with a known length.
    pub async fn put_reader<R>(
        &self,
        key: &str,
        reader: R,
        length: u64,
        content_type: Option<&str>,
    ) -> Result<PutObjectResult>
    where
        R: AsyncRead + Send + 'static,
    {
        self.put_stream(key, ReaderStream::new(reader), Some(length), content_type)
            .await
    }

    /// Upload from a stream of byte chunks. `length` enables `Content-Length`.
    pub async fn put_stream<S>(
        &self,
        key: &str,
        stream: S,
        length: Option<u64>,
        content_type: Option<&str>,
    ) -> Result<PutObjectResult>
    where
        S: Stream<Item = std::result::Result<Bytes, std::io::Error>> + Send + 'static,
    {
        require_key(key)?;
        let content_type = content_type.unwrap_or(DEFAULT_CONTENT_TYPE);
        let authorization = self.authorization("PUT", key, "", content_type, &[], None);

        let mut request = self
            .request(Method::PUT, key, None, &[])?
            .header(CONTENT_TYPE, content_type);
        if let Some(length) = length {
            request = request.header(CONTENT_LENGTH, length.to_string());
        }
        let request = self.authorize(request, authorization);
        let response =
            check_response(request.body(Body::wrap_stream(stream)).send().await?).await?;
        Ok(PutObjectResult::from_response(&response))
    }

    /// Upload a file using the `multipart/form-data` `POST` interface.
    ///
    /// Recommended by UCloud for files smaller than 100 MB. The signature is
    /// computed with the object's MIME type, matching the official SDKs.
    pub async fn post_form_file(
        &self,
        key: &str,
        path: impl AsRef<Path>,
        content_type: Option<&str>,
    ) -> Result<PutObjectResult> {
        require_key(key)?;
        let path = path.as_ref();
        let metadata = tokio::fs::metadata(path).await?;
        let content_type = content_type.unwrap_or(DEFAULT_CONTENT_TYPE);
        let md5 = if self.verify_md5() {
            Some(md5_file(path).await?)
        } else {
            None
        };

        let authorization = self
            .authorization(
                "POST",
                key,
                md5.as_deref().unwrap_or(""),
                content_type,
                &[],
                None,
            )
            .ok_or_else(|| UfileError::Config("form upload requires credentials".to_string()))?;

        let file = tokio::fs::File::open(path).await?;
        let part = reqwest::multipart::Part::stream_with_length(
            Body::wrap_stream(ReaderStream::new(file)),
            metadata.len(),
        )
        .file_name(key.to_string())
        .mime_str(content_type)?;

        let mut form = reqwest::multipart::Form::new()
            .text("Authorization", authorization)
            .text("Content-Type", content_type.to_string())
            .text("FileName", key.to_string());
        if let Some(md5) = &md5 {
            form = form.text("Content-MD5", md5.clone());
        }
        let form = form.part("file", part);

        let request = self.request(Method::POST, "", None, &[])?.multipart(form);
        let mut request = self.authorize(request, None);
        if let Some(md5) = &md5 {
            request = request.header("Content-MD5", md5);
        }
        let response = check_response(request.send().await?).await?;
        Ok(PutObjectResult::from_response(&response))
    }

    /// Start a `GET` and return the streaming response wrapper.
    pub async fn get(&self, key: &str) -> Result<ObjectResponse> {
        require_key(key)?;
        let request = self.authorize(
            self.client
                .http_client()
                .request(Method::GET, self.download_url(key)?),
            None,
        );
        let response = check_response(request.send().await?).await?;
        Ok(ObjectResponse { response })
    }

    /// Start a ranged `GET` (`Range: bytes=<start>-[end]`), useful for
    /// concurrent downloads of large objects.
    pub async fn get_range(
        &self,
        key: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<ObjectResponse> {
        require_key(key)?;
        let range = match end {
            Some(end) => format!("bytes={start}-{end}"),
            None => format!("bytes={start}-"),
        };
        let request = self
            .authorize(
                self.client
                    .http_client()
                    .request(Method::GET, self.download_url(key)?),
                None,
            )
            .header("Range", range);
        let response = check_response(request.send().await?).await?;
        Ok(ObjectResponse { response })
    }

    /// Download an object into memory.
    pub async fn get_bytes(&self, key: &str) -> Result<Bytes> {
        self.get(key).await?.bytes().await
    }

    /// Download an object to a file.
    pub async fn download(&self, key: &str, path: impl AsRef<Path>) -> Result<u64> {
        self.get(key).await?.copy_to_file(path).await
    }

    /// Retrieve object metadata.
    pub async fn head(&self, key: &str) -> Result<HeadObject> {
        require_key(key)?;
        let authorization = self.authorization("HEAD", key, "", "", &[], None);
        let request = self.authorize(self.request(Method::HEAD, key, None, &[])?, authorization);
        let response = check_response(request.send().await?).await?;
        let headers = response.headers();
        Ok(HeadObject {
            status: response.status().as_u16(),
            etag: etag_from_headers(headers),
            content_length: header_string(headers, "Content-Length")
                .and_then(|value| value.parse().ok()),
            content_type: header_string(headers, "Content-Type"),
            last_modified: header_string(headers, "Last-Modified"),
            storage_class: header_string(headers, "X-Ufile-Storage-Class"),
            session_id: header_string(headers, "X-SessionId"),
            headers: headers_to_vec(headers),
        })
    }

    /// Delete an object. A successful delete normally returns HTTP 204.
    pub async fn delete(&self, key: &str) -> Result<()> {
        require_key(key)?;
        let authorization = self.authorization("DELETE", key, "", "", &[], None);
        let request = self.authorize(self.request(Method::DELETE, key, None, &[])?, authorization);
        check_response(request.send().await?).await?;
        Ok(())
    }

    /// Rename an object within the same bucket (`?newFileName=..&force=..`).
    pub async fn rename(&self, key: &str, new_key: &str, force: bool) -> Result<PutObjectResult> {
        require_key(key)?;
        require_key(new_key)?;
        let params = vec![
            ("newFileName", new_key.to_string()),
            ("force", force.to_string()),
        ];
        // Java's RenameObjectApi signs and sends this JSON content type.
        let content_type = "application/json; charset=utf-8";
        let authorization = self.authorization("PUT", key, "", content_type, &[], None);
        let request = self
            .authorize(
                self.request(Method::PUT, key, None, &params)?,
                authorization,
            )
            .header(CONTENT_TYPE, content_type);
        let response = check_response(request.send().await?).await?;
        Ok(PutObjectResult::from_response(&response))
    }

    /// Copy an object within the same organization.
    pub async fn copy(
        &self,
        dst_key: &str,
        src_bucket: &str,
        src_key: &str,
    ) -> Result<PutObjectResult> {
        require_key(dst_key)?;
        require_key(src_key)?;
        let source = format!("/{src_bucket}/{src_key}");
        // Both official SDKs sign a simple copy without the copy-source header
        // (Java's CopyObjectApi does not pass it to the authorizer). Upload-part
        // copy is different: Java 2.x includes the copy headers in the signature.
        let authorization = self.authorization("PUT", dst_key, "", "", &[], None);
        let request = self
            .request(Method::PUT, dst_key, None, &[])?
            .header("X-Ufile-Copy-Source", &source);
        let request = self.authorize(request, authorization);
        let response = check_response(request.send().await?).await?;
        Ok(PutObjectResult::from_response(&response))
    }

    /// List objects by prefix (`?list`).
    pub async fn list_prefix(
        &self,
        prefix: &str,
        marker: &str,
        limit: usize,
    ) -> Result<FileListResponse> {
        let limit = if limit == 0 { 20 } else { limit };
        let params = vec![
            ("prefix", prefix.to_string()),
            ("marker", marker.to_string()),
            ("limit", limit.to_string()),
        ];
        let authorization = self.authorization("GET", "", "", "", &[], None);
        let request = self.authorize(
            self.request(Method::GET, "", Some("list"), &params)?,
            authorization,
        );
        let response = check_response(request.send().await?).await?;
        let body = response.bytes().await?;
        parse_json(&body)
    }

    /// List objects in directory form (`?listobjects`).
    pub async fn list_objects(
        &self,
        prefix: &str,
        marker: &str,
        delimiter: &str,
        max_keys: usize,
    ) -> Result<ListObjectsResponse> {
        let max_keys = if max_keys == 0 { 100 } else { max_keys };
        let params = vec![
            ("prefix", prefix.to_string()),
            ("marker", marker.to_string()),
            ("delimiter", delimiter.to_string()),
            ("max-keys", max_keys.to_string()),
        ];
        let authorization = self.authorization("GET", "", "", "", &[], None);
        let request = self.authorize(
            self.request(Method::GET, "", Some("listobjects"), &params)?,
            authorization,
        );
        let response = check_response(request.send().await?).await?;
        let body = response.bytes().await?;
        parse_json(&body)
    }

    /// Set or replace object tags.
    pub async fn put_tagging(&self, key: &str, tags: &TagSet) -> Result<()> {
        require_key(key)?;
        let body = serde_json::to_vec(tags)?;
        let content_type = "application/json";
        let authorization = self.authorization("PUT", key, "", content_type, &[], None);
        let request = self.authorize(
            self.request(Method::PUT, key, Some("tagging"), &[])?
                .header(CONTENT_TYPE, content_type)
                .body(body),
            authorization,
        );
        check_response(request.send().await?).await?;
        Ok(())
    }

    /// Get object tags.
    pub async fn get_tagging(&self, key: &str) -> Result<TagSet> {
        require_key(key)?;
        let authorization = self.authorization("GET", key, "", "", &[], None);
        let request = self.authorize(
            self.request(Method::GET, key, Some("tagging"), &[])?,
            authorization,
        );
        let response = check_response(request.send().await?).await?;
        let body = response.bytes().await?;
        parse_json(&body)
    }

    /// Delete all tags from an object.
    pub async fn delete_tagging(&self, key: &str) -> Result<()> {
        require_key(key)?;
        let authorization = self.authorization("DELETE", key, "", "", &[], None);
        let request = self.authorize(
            self.request(Method::DELETE, key, Some("tagging"), &[])?,
            authorization,
        );
        check_response(request.send().await?).await?;
        Ok(())
    }

    /// Set the object ACL. Only `default` and `public-read` are accepted.
    pub async fn put_acl(&self, key: &str, acl: &str) -> Result<()> {
        require_key(key)?;
        if acl != "default" && acl != "public-read" {
            return Err(UfileError::InvalidArgument(format!(
                "invalid object ACL {acl:?}, expected \"default\" or \"public-read\""
            )));
        }
        let authorization = self.authorization("PUT", key, "", "", &[], None);
        let request = self.authorize(
            self.request(Method::PUT, key, Some("acl"), &[])?
                .header("x-ufile-object-acl", acl),
            authorization,
        );
        check_response(request.send().await?).await?;
        Ok(())
    }

    /// Get the object ACL grant.
    pub async fn get_acl(&self, key: &str) -> Result<String> {
        require_key(key)?;
        let authorization = self.authorization("GET", key, "", "", &[], None);
        let request = self.authorize(
            self.request(Method::GET, key, Some("acl"), &[])?,
            authorization,
        );
        let response = check_response(request.send().await?).await?;
        let body = response.bytes().await?;
        let policy: AccessControlPolicy = parse_json(&body)?;
        Ok(policy.access_control_list.grant)
    }

    /// Restore an archived (cold storage) object.
    pub async fn restore(&self, key: &str) -> Result<()> {
        require_key(key)?;
        let authorization = self.authorization("PUT", key, "", "", &[], None);
        let request = self.authorize(
            self.request(Method::PUT, key, Some("restore"), &[])?,
            authorization,
        );
        check_response(request.send().await?).await?;
        Ok(())
    }

    /// Change the storage class of an object.
    pub async fn set_storage_class(&self, key: &str, storage_class: StorageClass) -> Result<()> {
        require_key(key)?;
        let params = vec![("storageClass", storage_class.as_str().to_string())];
        let authorization = self.authorization("PUT", key, "", "", &[], None);
        let request = self.authorize(
            self.request(Method::PUT, key, None, &params)?,
            authorization,
        );
        check_response(request.send().await?).await?;
        Ok(())
    }

    /// Compare the remote ETag with the UFile ETag of a local file.
    pub async fn compare_etag(&self, key: &str, local_path: impl AsRef<Path>) -> Result<bool> {
        let head = self.head(key).await?;
        let Some(remote) = head.etag else {
            return Ok(false);
        };
        let local = crate::etag::etag_file(local_path)?;
        Ok(remote == local)
    }

    pub(crate) fn verify_md5(&self) -> bool {
        self.client.config().verify_md5
    }

    pub(crate) fn base_url(&self) -> Result<String> {
        object_base_url(
            self.client.config(),
            &self.bucket,
            &self.region,
            self.endpoint.as_deref(),
        )
    }

    pub(crate) fn url(
        &self,
        key: &str,
        flag: Option<&str>,
        params: &[(&str, String)],
    ) -> Result<Url> {
        build_url(&self.base_url()?, key, flag, params)
    }

    /// Downloads use the pre-signed URL flow proven by the official SDKs;
    /// anonymous clients use the plain URL.
    fn download_url(&self, key: &str) -> Result<Url> {
        if self.client.signer().is_anonymous() {
            self.url(key, None, &[])
        } else {
            Ok(Url::parse(&self.presigned_url(
                key,
                "GET",
                Duration::from_secs(3600),
            )?)?)
        }
    }

    pub(crate) fn request(
        &self,
        method: Method,
        key: &str,
        flag: Option<&str>,
        params: &[(&str, String)],
    ) -> Result<RequestBuilder> {
        Ok(self
            .client
            .http_client()
            .request(method, self.url(key, flag, params)?))
    }

    pub(crate) fn authorization(
        &self,
        method: &str,
        key: &str,
        content_md5: &str,
        content_type: &str,
        extra_headers: &[(&str, &str)],
        policy: Option<&str>,
    ) -> Option<String> {
        self.client.signer().object_authorization(
            method,
            &self.bucket,
            key,
            content_md5,
            content_type,
            "",
            extra_headers,
            policy,
        )
    }

    pub(crate) fn authorize(
        &self,
        mut request: RequestBuilder,
        authorization: Option<String>,
    ) -> RequestBuilder {
        if let Some(authorization) = authorization {
            request = request.header("Authorization", authorization);
        }
        if let Some(token) = self.client.security_token() {
            request = request.header("SecurityToken", token);
        }
        request
    }
}

/// Result of a successful upload/copy.
#[derive(Clone, Debug, Default)]
pub struct PutObjectResult {
    pub etag: Option<String>,
    pub status: u16,
    /// Body returned by an upload-callback policy, when one was used.
    pub callback_ret: Option<String>,
}

impl PutObjectResult {
    fn from_response(response: &Response) -> Self {
        Self {
            etag: etag_from_headers(response.headers()),
            status: response.status().as_u16(),
            callback_ret: None,
        }
    }

    pub(crate) async fn from_response_with_policy(
        response: Response,
        with_policy: bool,
    ) -> Result<Self> {
        let etag = etag_from_headers(response.headers());
        let status = response.status().as_u16();
        let callback_ret = if with_policy {
            Some(response.text().await?)
        } else {
            None
        };
        Ok(Self {
            etag,
            status,
            callback_ret,
        })
    }
}

/// Streaming object response; the body can be consumed as bytes, a stream, or
/// copied to a file.
pub struct ObjectResponse {
    response: Response,
}

impl ObjectResponse {
    pub fn status(&self) -> u16 {
        self.response.status().as_u16()
    }

    pub fn headers(&self) -> &HeaderMap {
        self.response.headers()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.response.headers().get(name)?.to_str().ok()
    }

    pub fn bytes_stream(self) -> impl Stream<Item = std::result::Result<Bytes, reqwest::Error>> {
        self.response.bytes_stream()
    }

    pub async fn bytes(self) -> Result<Bytes> {
        Ok(self.response.bytes().await?)
    }

    pub async fn text(self) -> Result<String> {
        Ok(self.response.text().await?)
    }

    /// Stream the body into a file, returning the number of bytes written.
    pub async fn copy_to_file(self, path: impl AsRef<Path>) -> Result<u64> {
        use futures_util::StreamExt;
        use tokio::io::AsyncWriteExt;

        let mut file = tokio::fs::File::create(path).await?;
        let mut stream = self.response.bytes_stream();
        let mut written = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            file.write_all(&chunk).await?;
            written += chunk.len() as u64;
        }
        file.flush().await?;
        Ok(written)
    }
}

/// Object metadata returned by `HEAD`.
#[derive(Clone, Debug, Default)]
pub struct HeadObject {
    pub status: u16,
    pub etag: Option<String>,
    pub content_length: Option<u64>,
    pub content_type: Option<String>,
    pub last_modified: Option<String>,
    pub storage_class: Option<String>,
    pub session_id: Option<String>,
    pub headers: Vec<(String, String)>,
}

/// Storage class values accepted by UFile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageClass {
    Standard,
    Ia,
    Archive,
}

impl StorageClass {
    pub fn as_str(self) -> &'static str {
        match self {
            StorageClass::Standard => "STANDARD",
            StorageClass::Ia => "IA",
            StorageClass::Archive => "ARCHIVE",
        }
    }
}

impl std::fmt::Display for StorageClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StorageClass {
    type Err = UfileError;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "STANDARD" => Ok(Self::Standard),
            "IA" => Ok(Self::Ia),
            "ARCHIVE" => Ok(Self::Archive),
            other => Err(UfileError::InvalidArgument(format!(
                "invalid storage class {other:?}"
            ))),
        }
    }
}

/// Response of `?list`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct FileListResponse {
    #[serde(rename = "BucketName", default)]
    pub bucket_name: String,
    #[serde(rename = "BucketId", default)]
    pub bucket_id: String,
    #[serde(rename = "NextMarker", default)]
    pub next_marker: String,
    #[serde(
        rename = "DataSet",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub data_set: Vec<FileDataSet>,
}

/// One file returned by `?list`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct FileDataSet {
    #[serde(rename = "BucketName", default)]
    pub bucket_name: String,
    #[serde(rename = "FileName", default)]
    pub file_name: String,
    #[serde(rename = "Hash", default)]
    pub hash: String,
    #[serde(rename = "MimeType", default)]
    pub mime_type: String,
    #[serde(rename = "first_object", default)]
    pub first_object: String,
    #[serde(
        rename = "Size",
        default,
        deserialize_with = "deserialize_string_or_number"
    )]
    pub size: String,
    #[serde(rename = "CreateTime", default)]
    pub create_time: i64,
    #[serde(rename = "ModifyTime", default)]
    pub modify_time: i64,
    #[serde(rename = "StorageClass", default)]
    pub storage_class: String,
    #[serde(rename = "RestoreStatus", default)]
    pub restore_status: String,
}

/// Response of `?listobjects`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ListObjectsResponse {
    #[serde(rename = "Name", default)]
    pub name: String,
    #[serde(rename = "Prefix", default)]
    pub prefix: String,
    #[serde(
        rename = "MaxKeys",
        default,
        deserialize_with = "deserialize_string_or_number"
    )]
    pub max_keys: String,
    #[serde(rename = "Delimiter", default)]
    pub delimiter: String,
    #[serde(rename = "IsTruncated", default)]
    pub is_truncated: bool,
    #[serde(rename = "NextMarker", default)]
    pub next_marker: String,
    #[serde(
        rename = "Contents",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub contents: Vec<ObjectInfo>,
    #[serde(
        rename = "CommonPrefixes",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub common_prefixes: Vec<CommonPrefix>,
}

/// Object entry in `?listobjects`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ObjectInfo {
    #[serde(rename = "Key", default)]
    pub key: String,
    #[serde(rename = "MimeType", default)]
    pub mime_type: String,
    #[serde(rename = "LastModified", default)]
    pub last_modified: i64,
    #[serde(rename = "CreateTime", default)]
    pub create_time: i64,
    #[serde(rename = "Etag", alias = "ETag", default)]
    pub etag: String,
    #[serde(
        rename = "Size",
        default,
        deserialize_with = "deserialize_string_or_number"
    )]
    pub size: String,
    #[serde(rename = "StorageClass", default)]
    pub storage_class: String,
    #[serde(
        rename = "UserMeta",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub user_meta: std::collections::HashMap<String, String>,
}

/// Common prefix in `?listobjects`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CommonPrefix {
    #[serde(rename = "Prefix", default)]
    pub prefix: String,
}

/// Object tag.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Tag {
    #[serde(rename = "Key")]
    pub key: String,
    #[serde(rename = "Value")]
    pub value: String,
}

/// Tag collection.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TagSet {
    #[serde(
        rename = "Tags",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub tags: Vec<Tag>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Owner {
    #[serde(rename = "ID", default)]
    pub id: String,
    #[serde(rename = "DisplayName", default)]
    pub display_name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccessControlList {
    #[serde(rename = "Grant", default)]
    pub grant: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccessControlPolicy {
    #[serde(rename = "Owner", default)]
    pub owner: Owner,
    #[serde(rename = "AccessControlList", default)]
    pub access_control_list: AccessControlList,
}

pub(crate) fn validate_put_options(options: &PutOptions) -> Result<()> {
    for (name, _) in &options.metadata {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(UfileError::InvalidArgument(format!(
                "invalid metadata name {name:?}: use ASCII letters, digits, '-' or '_'"
            )));
        }
    }
    Ok(())
}

pub(crate) fn apply_put_options(
    mut request: RequestBuilder,
    options: &PutOptions,
) -> RequestBuilder {
    if let Some(storage_class) = options.storage_class {
        request = request.header("X-Ufile-Storage-Class", storage_class.as_str());
    }
    for (name, value) in &options.metadata {
        request = request.header(format!("X-Ufile-Meta-{name}"), value);
    }
    request
}

fn require_key(key: &str) -> Result<()> {
    if key.is_empty() {
        return Err(UfileError::InvalidArgument(
            "object key must not be empty".to_string(),
        ));
    }
    Ok(())
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_string_or_number<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::String(value) => Ok(value),
        serde_json::Value::Number(value) => Ok(value.to_string()),
        serde_json::Value::Null => Ok(String::new()),
        other => Err(D::Error::custom(format!(
            "expected string or number, got {other}"
        ))),
    }
}
