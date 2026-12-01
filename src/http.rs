use std::path::Path;

use md5::Md5;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::header::HeaderMap;
use reqwest::Response;
use serde::de::DeserializeOwned;
use sha1::Digest;
use url::form_urlencoded;
use url::Url;

use crate::config::Config;
use crate::error::{Result, UfileError};

/// Percent-encode an object key as a URL path, keeping `/` separators.
const KEY_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub(crate) fn encode_key(key: &str) -> String {
    utf8_percent_encode(key, KEY_ENCODE_SET).to_string()
}

pub(crate) fn object_base_url(
    config: &Config,
    bucket: &str,
    region: &str,
    endpoint: Option<&str>,
) -> Result<String> {
    if let Some(endpoint) = endpoint {
        let base = endpoint.trim_end_matches('/');
        if base.is_empty() {
            return Err(UfileError::Config("endpoint must not be empty".to_string()));
        }
        return Ok(base.to_string());
    }

    validate_host_component("bucket", bucket)?;
    validate_host_component("region", region)?;
    validate_host_component("proxy_suffix", &config.proxy_suffix)?;

    Ok(format!(
        "{}://{}.{}.{}",
        config.scheme.as_str(),
        bucket,
        region,
        config.proxy_suffix
    ))
}

fn validate_host_component(name: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(UfileError::Config(format!("{name} must not be empty")));
    }
    if value
        .chars()
        .any(|c| c == '/' || c == ':' || c.is_whitespace())
    {
        return Err(UfileError::Config(format!(
            "{name} {value:?} contains characters that are invalid in a host name"
        )));
    }
    Ok(())
}

/// Build an object URL with an optional bare flag (e.g. `list`, `uploads`) and
/// query parameters. Values are percent-encoded by the serializer.
pub(crate) fn build_url(
    base: &str,
    key: &str,
    flag: Option<&str>,
    params: &[(&str, String)],
) -> Result<Url> {
    let base = base.trim_end_matches('/');
    let mut url = format!("{base}/{}", encode_key(key));

    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (name, value) in params {
        serializer.append_pair(name, value);
    }
    let query = serializer.finish();

    if flag.is_some() || !query.is_empty() {
        url.push('?');
        if let Some(flag) = flag {
            url.push_str(flag);
            if !query.is_empty() {
                url.push('&');
            }
        }
        url.push_str(&query);
    }

    Ok(Url::parse(&url)?)
}

pub(crate) async fn check_response(response: Response) -> Result<Response> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status().as_u16();
    let session_id = header_string(response.headers(), "X-SessionId");
    let body = response
        .bytes()
        .await
        .map(|b| b.to_vec())
        .unwrap_or_default();
    Err(UfileError::server(status, session_id, body))
}

pub(crate) fn etag_from_headers(headers: &HeaderMap) -> Option<String> {
    header_string(headers, "ETag")
        .or_else(|| header_string(headers, "Etag"))
        .map(|value| value.trim_matches('"').trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(crate) fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(ToString::to_string)
}

pub(crate) fn headers_to_vec(headers: &HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        if let Ok(value) = value.to_str() {
            out.push((name.as_str().to_string(), value.to_string()));
        }
    }
    out
}

pub(crate) fn md5_hex(data: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

pub(crate) async fn md5_file(path: &Path) -> Result<String> {
    use tokio::io::AsyncReadExt;

    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Md5::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(crate) fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(UfileError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_encoding_keeps_slashes() {
        assert_eq!(
            encode_key("a b/中文/+/%"),
            "a%20b/%E4%B8%AD%E6%96%87/%2B/%25"
        );
        assert_eq!(encode_key("dir/sub/file.txt"), "dir/sub/file.txt");
    }

    #[test]
    fn url_builder_handles_bare_flags() {
        let url = build_url(
            "https://bucket.cn-bj.ufileos.com",
            "",
            Some("list"),
            &[("prefix", "a b".to_string()), ("limit", "20".to_string())],
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            "https://bucket.cn-bj.ufileos.com/?list&prefix=a+b&limit=20"
        );
    }
}
