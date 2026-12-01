//! Multipart upload support.
//!
//! UFile part numbers start at 0. Completion sends the part ETags in ascending
//! part order, comma separated, as the request body. The server's `BlkSize`
//! from the init response should be used as the part size.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use reqwest::header::CONTENT_TYPE;
use reqwest::Method;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::auth::encode_policy;
use crate::error::{Result, UfileError};
use crate::http::{check_response, etag_from_headers, md5_hex, parse_json};
use crate::object::{
    apply_put_options, validate_put_options, ObjectClient, PutObjectResult, PutOptions,
    DEFAULT_CONTENT_TYPE,
};

/// Response of `POST <key>?uploads`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct MultipartInitResponse {
    #[serde(rename = "UploadId", alias = "UploadID", default)]
    pub upload_id: String,
    #[serde(rename = "BlkSize", default)]
    pub blk_size: usize,
    #[serde(rename = "Bucket", default)]
    pub bucket: String,
    #[serde(rename = "Key", default)]
    pub key: String,
}

/// State of an in-progress multipart upload.
#[derive(Clone, Debug)]
pub struct MultipartUpload {
    object: ObjectClient,
    key: String,
    upload_id: String,
    blk_size: usize,
    content_type: String,
}

impl MultipartUpload {
    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn upload_id(&self) -> &str {
        &self.upload_id
    }

    pub fn blk_size(&self) -> usize {
        self.blk_size
    }

    pub fn content_type(&self) -> &str {
        &self.content_type
    }

    /// Upload one part and return its ETag.
    pub async fn upload_part(&self, part_number: usize, data: impl Into<Bytes>) -> Result<String> {
        let data = data.into();
        let md5 = self.object.verify_md5().then(|| md5_hex(&data));
        let authorization = self.object.authorization(
            "PUT",
            &self.key,
            md5.as_deref().unwrap_or(""),
            &self.content_type,
            &[],
            None,
        );

        let params = vec![
            ("uploadId", self.upload_id.clone()),
            ("partNumber", part_number.to_string()),
        ];
        let mut request = self
            .object
            .request(Method::PUT, &self.key, None, &params)?
            .header(CONTENT_TYPE, &self.content_type);
        if let Some(md5) = &md5 {
            request = request.header("Content-MD5", md5);
        }
        let request = self.object.authorize(request, authorization);
        let response = check_response(request.body(data).send().await?).await?;
        etag_from_headers(response.headers()).ok_or_else(|| {
            UfileError::Unexpected(format!(
                "upload part {part_number} response did not contain an ETag"
            ))
        })
    }

    /// Upload a part by copying a byte range from another object.
    ///
    /// `size` is the number of bytes to copy beginning at `offset`.
    pub async fn upload_part_copy(
        &self,
        part_number: usize,
        src_bucket: &str,
        src_key: &str,
        offset: u64,
        size: u64,
    ) -> Result<String> {
        if size == 0 {
            return Err(UfileError::InvalidArgument(
                "copy part size must be greater than zero".to_string(),
            ));
        }
        let source = format!("/{src_bucket}/{src_key}");
        let range = format!("bytes={}-{}", offset, offset + size - 1);
        // Java 2.x's UploadCopyPartApi signs an empty Content-Type and does not
        // send one; the copy headers are part of the signature.
        let authorization = self.object.authorization(
            "PUT",
            &self.key,
            "",
            "",
            &[
                ("x-ufile-copy-source", source.as_str()),
                ("x-ufile-copy-source-range", range.as_str()),
            ],
            None,
        );

        let params = vec![
            ("uploadId", self.upload_id.clone()),
            ("partNumber", part_number.to_string()),
        ];
        let request = self
            .object
            .request(Method::PUT, &self.key, None, &params)?
            .header("X-Ufile-Copy-Source", &source)
            .header("X-Ufile-Copy-Source-Range", &range);
        let request = self.object.authorize(request, authorization);
        let response = check_response(request.send().await?).await?;
        etag_from_headers(response.headers()).ok_or_else(|| {
            UfileError::Unexpected(format!(
                "copy part {part_number} response did not contain an ETag"
            ))
        })
    }

    /// Finish the upload. `etags` maps part numbers to the ETags returned by
    /// [`Self::upload_part`]; part numbers must be contiguous from 0.
    pub async fn complete(
        &self,
        etags: &BTreeMap<usize, String>,
        new_key: Option<&str>,
    ) -> Result<PutObjectResult> {
        self.complete_internal(etags, new_key, None).await
    }

    /// Finish the upload with an upload-callback policy (raw JSON).
    pub async fn complete_with_policy(
        &self,
        etags: &BTreeMap<usize, String>,
        new_key: Option<&str>,
        policy_json: &str,
    ) -> Result<PutObjectResult> {
        let policy = encode_policy(policy_json);
        self.complete_internal(etags, new_key, Some(&policy)).await
    }

    async fn complete_internal(
        &self,
        etags: &BTreeMap<usize, String>,
        new_key: Option<&str>,
        policy: Option<&str>,
    ) -> Result<PutObjectResult> {
        if etags.is_empty() {
            return Err(UfileError::InvalidArgument(
                "multipart upload requires at least one part".to_string(),
            ));
        }
        for expected in 0..etags.len() {
            if !etags.contains_key(&expected) {
                return Err(UfileError::InvalidArgument(format!(
                    "missing part {expected} in multipart upload"
                )));
            }
        }

        let body = etags.values().cloned().collect::<Vec<_>>().join(",");
        let mut params = vec![("uploadId", self.upload_id.clone())];
        if let Some(new_key) = new_key.filter(|key| !key.is_empty()) {
            params.push(("newKey", new_key.to_string()));
        }

        let authorization =
            self.object
                .authorization("POST", &self.key, "", &self.content_type, &[], policy);
        let request = self
            .object
            .request(Method::POST, &self.key, None, &params)?
            .header(CONTENT_TYPE, &self.content_type)
            .body(body);
        let request = self.object.authorize(request, authorization);
        let response = check_response(request.send().await?).await?;
        PutObjectResult::from_response_with_policy(response, policy.is_some()).await
    }

    /// Abort the upload and discard all uploaded parts.
    pub async fn abort(&self) -> Result<()> {
        let params = vec![("uploadId", self.upload_id.clone())];
        let authorization = self
            .object
            .authorization("DELETE", &self.key, "", "", &[], None);
        let request = self.object.authorize(
            self.object
                .request(Method::DELETE, &self.key, None, &params)?,
            authorization,
        );
        check_response(request.send().await?).await?;
        Ok(())
    }

    /// List successfully uploaded parts.
    pub async fn list_parts(
        &self,
        max_parts: usize,
        part_number_marker: usize,
    ) -> Result<ListPartsResponse> {
        self.object
            .list_parts(&self.upload_id, max_parts, part_number_marker)
            .await
    }
}

/// One uploaded part.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct MultipartPart {
    #[serde(rename = "PartNum", default)]
    pub part_num: u32,
    #[serde(rename = "LastModified", default)]
    pub last_modified: i64,
    #[serde(rename = "Etag", alias = "ETag", default)]
    pub etag: String,
    #[serde(rename = "Size", default)]
    pub size: u64,
}

/// Response of `GET /?muploadpart`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ListPartsResponse {
    #[serde(rename = "Bucket", default)]
    pub bucket: String,
    #[serde(rename = "Key", default)]
    pub key: String,
    #[serde(rename = "StorageClass", default)]
    pub storage_class: String,
    #[serde(rename = "UploadId", alias = "UploadID", default)]
    pub upload_id: String,
    #[serde(rename = "Status", default)]
    pub status: i32,
    #[serde(rename = "NextPartNumberMarker", default)]
    pub next_part_number_marker: u32,
    #[serde(rename = "MaxParts", default)]
    pub max_parts: u32,
    #[serde(rename = "IsTruncated", default)]
    pub is_truncated: bool,
    #[serde(rename = "Parts", default)]
    pub parts: Vec<MultipartPart>,
}

impl ObjectClient {
    /// Initialize a multipart upload. The server decides the part size.
    pub async fn initiate_multipart(
        &self,
        key: &str,
        content_type: Option<&str>,
    ) -> Result<MultipartUpload> {
        let options = PutOptions {
            content_type: content_type.map(ToString::to_string),
            ..PutOptions::default()
        };
        self.initiate_multipart_with_options(key, &options).await
    }

    /// Initialize a multipart upload with storage class and custom metadata.
    ///
    /// The policy field of [`PutOptions`] is ignored here; pass it to
    /// [`MultipartUpload::complete_with_policy`] instead.
    pub async fn initiate_multipart_with_options(
        &self,
        key: &str,
        options: &PutOptions,
    ) -> Result<MultipartUpload> {
        if key.is_empty() {
            return Err(UfileError::InvalidArgument(
                "object key must not be empty".to_string(),
            ));
        }
        validate_put_options(options)?;
        let content_type = options
            .content_type
            .as_deref()
            .unwrap_or(DEFAULT_CONTENT_TYPE);
        let authorization = self.authorization("POST", key, "", content_type, &[], None);
        let mut request = self
            .request(Method::POST, key, Some("uploads"), &[])?
            .header(CONTENT_TYPE, content_type);
        request = apply_put_options(request, options);
        let request = self.authorize(request, authorization);
        let response = check_response(request.send().await?).await?;
        let body = response.bytes().await?;
        let init: MultipartInitResponse = parse_json(&body)?;
        if init.upload_id.is_empty() {
            return Err(UfileError::Unexpected(
                "multipart init response did not contain an UploadId".to_string(),
            ));
        }
        let blk_size = if init.blk_size == 0 {
            crate::etag::BLOCK_SIZE
        } else {
            init.blk_size
        };

        Ok(MultipartUpload {
            object: self.clone(),
            key: key.to_string(),
            upload_id: init.upload_id,
            blk_size,
            content_type: content_type.to_string(),
        })
    }

    /// List uploaded parts of an upload.
    pub async fn list_parts(
        &self,
        upload_id: &str,
        max_parts: usize,
        part_number_marker: usize,
    ) -> Result<ListPartsResponse> {
        if upload_id.is_empty() {
            return Err(UfileError::InvalidArgument(
                "upload_id must not be empty".to_string(),
            ));
        }
        let max_parts = if max_parts == 0 { 100 } else { max_parts };
        let params = vec![
            ("uploadId", upload_id.to_string()),
            ("max-parts", max_parts.to_string()),
            ("part-number-marker", part_number_marker.to_string()),
        ];
        let authorization = self.authorization("GET", "", "", "", &[], None);
        let request = self.authorize(
            self.request(Method::GET, "", Some("muploadpart"), &params)?,
            authorization,
        );
        let response = check_response(request.send().await?).await?;
        let body = response.bytes().await?;
        parse_json(&body)
    }

    /// Upload a file with multipart concurrency.
    ///
    /// Empty files fall back to a simple `PUT`. The number of in-flight parts
    /// is bounded by `concurrency` (0 means 10).
    pub async fn upload_file_multipart(
        &self,
        key: &str,
        path: impl AsRef<Path>,
        content_type: Option<&str>,
        concurrency: usize,
    ) -> Result<PutObjectResult> {
        let path = path.as_ref();
        let metadata = tokio::fs::metadata(path).await?;
        if metadata.len() == 0 {
            return self.put_file(key, path, content_type).await;
        }
        let file = tokio::fs::File::open(path).await?;
        self.upload_reader_multipart(key, file, content_type, concurrency)
            .await
    }

    /// Upload from an `AsyncRead` using multipart concurrency.
    ///
    /// The reader must yield at least one byte; empty input is rejected because
    /// UFile multipart uploads require parts. Use [`Self::put_bytes`] for empty
    /// content.
    pub async fn upload_reader_multipart<R>(
        &self,
        key: &str,
        mut reader: R,
        content_type: Option<&str>,
        concurrency: usize,
    ) -> Result<PutObjectResult>
    where
        R: AsyncRead + Unpin,
    {
        let session = self.initiate_multipart(key, content_type).await?;
        let concurrency = if concurrency == 0 {
            10
        } else {
            concurrency.min(64)
        };
        let semaphore = Arc::new(Semaphore::new(concurrency));
        let mut tasks: JoinSet<(usize, Result<String>)> = JoinSet::new();
        let mut etags: BTreeMap<usize, String> = BTreeMap::new();
        let mut next_part = 0usize;
        let mut failure: Option<UfileError> = None;

        loop {
            let mut buffer = vec![0u8; session.blk_size];
            let read = match read_full(&mut reader, &mut buffer).await {
                Ok(read) => read,
                Err(error) => {
                    let _ = session.abort().await;
                    return Err(error);
                }
            };
            if read == 0 {
                break;
            }
            buffer.truncate(read);
            let permit = match semaphore.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => {
                    failure = Some(UfileError::Unexpected(
                        "multipart semaphore was closed".to_string(),
                    ));
                    break;
                }
            };

            let part_number = next_part;
            next_part += 1;
            let upload = session.clone();
            tasks.spawn(async move {
                let result = upload.upload_part(part_number, Bytes::from(buffer)).await;
                drop(permit);
                (part_number, result)
            });

            while let Some(joined) = tasks.try_join_next() {
                collect_result(joined, &mut etags, &mut failure);
            }
            if failure.is_some() {
                break;
            }
        }

        while let Some(joined) = tasks.join_next().await {
            collect_result(joined, &mut etags, &mut failure);
        }

        if let Some(error) = failure {
            let _ = session.abort().await;
            return Err(error);
        }
        if etags.is_empty() {
            let _ = session.abort().await;
            return Err(UfileError::InvalidArgument(format!(
                "multipart upload of {key:?} produced no parts"
            )));
        }

        session.complete(&etags, None).await
    }
}

fn collect_result(
    joined: std::result::Result<(usize, Result<String>), tokio::task::JoinError>,
    etags: &mut BTreeMap<usize, String>,
    failure: &mut Option<UfileError>,
) {
    match joined {
        Ok((part_number, Ok(etag))) => {
            etags.insert(part_number, etag);
        }
        Ok((_, Err(error))) => {
            if failure.is_none() {
                *failure = Some(error);
            }
        }
        Err(error) => {
            if failure.is_none() {
                *failure = Some(UfileError::Unexpected(format!(
                    "multipart upload task failed: {error}"
                )));
            }
        }
    }
}

async fn read_full<R: AsyncRead + Unpin>(reader: &mut R, buffer: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = reader.read(&mut buffer[filled..]).await?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}
