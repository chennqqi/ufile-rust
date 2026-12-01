//! Bucket management through UCloud's OpenAPI (`https://api.ucloud.cn`).
//!
//! Bucket management requires the account API key pair, not a bucket token.

use std::str::FromStr;

use serde::{Deserialize, Deserializer};
use url::Url;

use crate::client::UfileClient;
use crate::error::{Result, UfileError};
use crate::http::{check_response, parse_json};

/// Bucket access type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BucketType {
    Public,
    Private,
}

impl BucketType {
    pub fn as_str(self) -> &'static str {
        match self {
            BucketType::Public => "public",
            BucketType::Private => "private",
        }
    }
}

impl std::fmt::Display for BucketType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BucketType {
    type Err = UfileError;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "public" => Ok(Self::Public),
            "private" => Ok(Self::Private),
            other => Err(UfileError::InvalidArgument(format!(
                "invalid bucket type {other:?}, expected \"public\" or \"private\""
            ))),
        }
    }
}

/// Response of CreateBucket / UpdateBucket / DeleteBucket.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct BucketResponse {
    #[serde(rename = "RetCode", default)]
    pub ret_code: i64,
    #[serde(rename = "Action", default)]
    pub action: String,
    #[serde(rename = "BucketName", default)]
    pub bucket_name: String,
    #[serde(rename = "BucketId", default)]
    pub bucket_id: String,
    #[serde(rename = "Message", default)]
    pub message: String,
}

/// Domain settings attached to a bucket.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct DomainSet {
    #[serde(rename = "Src", default)]
    pub src: Vec<String>,
    #[serde(rename = "Cdn", default)]
    pub cdn: Vec<String>,
    #[serde(rename = "CustomSrc", default)]
    pub custom_src: Vec<String>,
    #[serde(rename = "CustomCdn", default)]
    pub custom_cdn: Vec<String>,
}

/// One bucket entry returned by DescribeBucket.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct BucketDataSet {
    #[serde(rename = "BucketName", default)]
    pub bucket_name: String,
    #[serde(rename = "BucketId", default)]
    pub bucket_id: String,
    #[serde(
        rename = "Domain",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub domain: DomainSet,
    #[serde(rename = "Type", default)]
    pub bucket_type: String,
    #[serde(rename = "CreateTime", default)]
    pub create_time: i64,
    #[serde(rename = "ModifyTime", default)]
    pub modify_time: i64,
    #[serde(
        rename = "CdnDomainId",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub cdn_domain_ids: Vec<String>,
    #[serde(rename = "Biz", default)]
    pub biz: String,
    #[serde(rename = "Region", default)]
    pub region: String,
    #[serde(rename = "HasUserDomain", default)]
    pub has_user_domain: i32,
}

/// Response of DescribeBucket.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct BucketListResponse {
    #[serde(rename = "RetCode", default)]
    pub ret_code: i64,
    #[serde(rename = "Action", default)]
    pub action: String,
    #[serde(rename = "Message", default)]
    pub message: String,
    #[serde(
        rename = "DataSet",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub data_set: Vec<BucketDataSet>,
}

impl UfileClient {
    /// Create a bucket. `bucket_name` must be lowercase letters, digits or `-`.
    pub async fn create_bucket(
        &self,
        bucket_name: &str,
        region: &str,
        bucket_type: BucketType,
        project_id: Option<&str>,
    ) -> Result<BucketResponse> {
        if bucket_name.is_empty() || region.is_empty() {
            return Err(UfileError::InvalidArgument(
                "bucket_name and region must not be empty".to_string(),
            ));
        }
        let mut query = vec![
            ("Action".to_string(), "CreateBucket".to_string()),
            ("BucketName".to_string(), bucket_name.to_string()),
            ("Type".to_string(), bucket_type.as_str().to_string()),
            ("Region".to_string(), region.to_string()),
        ];
        push_project_id(&mut query, project_id);
        let body = self.bucket_request(query).await?;
        let response: BucketResponse = decode(&body)?;
        check_ret_code(response.ret_code, &response.message, body)?;
        Ok(response)
    }

    /// Delete a bucket.
    pub async fn delete_bucket(
        &self,
        bucket_name: &str,
        project_id: Option<&str>,
    ) -> Result<BucketResponse> {
        if bucket_name.is_empty() {
            return Err(UfileError::InvalidArgument(
                "bucket_name must not be empty".to_string(),
            ));
        }
        let mut query = vec![
            ("Action".to_string(), "DeleteBucket".to_string()),
            ("BucketName".to_string(), bucket_name.to_string()),
        ];
        push_project_id(&mut query, project_id);
        let body = self.bucket_request(query).await?;
        let response: BucketResponse = decode(&body)?;
        check_ret_code(response.ret_code, &response.message, body)?;
        Ok(response)
    }

    /// Change a bucket's access type.
    pub async fn update_bucket(
        &self,
        bucket_name: &str,
        bucket_type: BucketType,
        project_id: Option<&str>,
    ) -> Result<BucketResponse> {
        if bucket_name.is_empty() {
            return Err(UfileError::InvalidArgument(
                "bucket_name must not be empty".to_string(),
            ));
        }
        let mut query = vec![
            ("Action".to_string(), "UpdateBucket".to_string()),
            ("BucketName".to_string(), bucket_name.to_string()),
            ("Type".to_string(), bucket_type.as_str().to_string()),
        ];
        push_project_id(&mut query, project_id);
        let body = self.bucket_request(query).await?;
        let response: BucketResponse = decode(&body)?;
        check_ret_code(response.ret_code, &response.message, body)?;
        Ok(response)
    }

    /// Describe one bucket, or all buckets of the account when `bucket_name`
    /// is `None`/empty.
    pub async fn describe_bucket(
        &self,
        bucket_name: Option<&str>,
        offset: usize,
        limit: usize,
        project_id: Option<&str>,
    ) -> Result<BucketListResponse> {
        let mut query = vec![("Action".to_string(), "DescribeBucket".to_string())];
        if let Some(name) = bucket_name.filter(|name| !name.is_empty()) {
            query.push(("BucketName".to_string(), name.to_string()));
        }
        query.push(("Offset".to_string(), offset.to_string()));
        query.push((
            "Limit".to_string(),
            if limit == 0 { 20 } else { limit }.to_string(),
        ));
        push_project_id(&mut query, project_id);
        let body = self.bucket_request(query).await?;
        let response: BucketListResponse = decode(&body)?;
        check_ret_code(response.ret_code, &response.message, body)?;
        Ok(response)
    }

    async fn bucket_request(&self, mut query: Vec<(String, String)>) -> Result<Vec<u8>> {
        let signer = self.signer();
        if signer.is_anonymous() {
            return Err(UfileError::Config(
                "bucket management requires a non-empty public/private key pair".to_string(),
            ));
        }

        query.push(("PublicKey".to_string(), signer.public_key().to_string()));
        let signature = signer
            .bucket_signature(&query)
            .ok_or_else(|| UfileError::Signature("could not sign bucket request".to_string()))?;
        query.push(("Signature".to_string(), signature));

        let mut url = Url::parse(self.config().bucket_host.trim_end_matches('/'))?;
        {
            let mut pairs = url.query_pairs_mut();
            for (name, value) in &query {
                pairs.append_pair(name, value);
            }
        }

        let response = self.http_client().get(url).send().await?;
        let response = check_response(response).await?;
        Ok(response.bytes().await?.to_vec())
    }
}

fn push_project_id(query: &mut Vec<(String, String)>, project_id: Option<&str>) {
    if let Some(project_id) = project_id.filter(|id| !id.is_empty()) {
        query.push(("ProjectId".to_string(), project_id.to_string()));
    }
}

fn decode<T: for<'de> Deserialize<'de> + Default>(body: &[u8]) -> Result<T> {
    if body.is_empty() {
        return Ok(T::default());
    }
    parse_json(body)
}

fn check_ret_code(code: i64, message: &str, body: Vec<u8>) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(UfileError::bucket_error(code, message, body))
    }
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}
