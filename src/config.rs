use std::time::Duration;

use crate::error::{Result, UfileError};

/// UCloud API / bucket-token credentials.
///
/// Bucket management requires the account API keys; object operations accept
/// either the account keys or a bucket-scoped token. STS temporary credentials
/// additionally need [`Credentials::security_token`].
#[derive(Clone, Debug, Default)]
pub struct Credentials {
    pub public_key: String,
    pub private_key: String,
    /// STS temporary credentials require this token (`SecurityToken` header).
    pub security_token: Option<String>,
}

impl Credentials {
    pub fn new(public_key: impl Into<String>, private_key: impl Into<String>) -> Self {
        Self {
            public_key: public_key.into(),
            private_key: private_key.into(),
            security_token: None,
        }
    }

    pub fn with_security_token(mut self, token: impl Into<String>) -> Self {
        self.security_token = Some(token.into());
        self
    }

    /// Credentials are considered anonymous when either key is empty; requests
    /// to public buckets are then sent without an `Authorization` header.
    pub fn is_anonymous(&self) -> bool {
        self.public_key.is_empty() || self.private_key.is_empty()
    }
}

/// Protocol used to reach the object endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }
}

/// SDK configuration.
///
/// The defaults mirror the official Java 2.x SDK where it matters (HTTPS,
/// `ufileos.com` suffix, `api.ucloud.cn` for bucket management), while the
/// request signature follows the Go SDK's proven behaviour of leaving the
/// `Date` header empty (see [`crate::auth::Signer`]).
#[derive(Clone, Debug)]
pub struct Config {
    pub credentials: Credentials,
    /// Default region, e.g. `cn-bj`. Can be overridden per [`crate::ObjectClient`].
    pub region: String,
    /// Object host suffix, normally `ufileos.com`.
    pub proxy_suffix: String,
    pub scheme: Scheme,
    /// Base URL used for bucket management (UCloud OpenAPI).
    pub bucket_host: String,
    /// Optional custom object endpoint, e.g. `https://cdn.example.com`
    /// or `https://cdn.example.com/base`. Replaces `{bucket}.{region}.{suffix}`.
    pub endpoint: Option<String>,
    pub connect_timeout: Option<Duration>,
    pub timeout: Option<Duration>,
    /// Send `Content-MD5` and verify data integrity when supported.
    pub verify_md5: bool,
    pub user_agent: String,
}

impl Config {
    pub fn new(
        public_key: impl Into<String>,
        private_key: impl Into<String>,
        region: impl Into<String>,
    ) -> Self {
        Self {
            credentials: Credentials::new(public_key, private_key),
            region: region.into(),
            proxy_suffix: "ufileos.com".to_string(),
            scheme: Scheme::Https,
            bucket_host: "https://api.ucloud.cn".to_string(),
            endpoint: None,
            connect_timeout: Some(Duration::from_secs(10)),
            timeout: Some(Duration::from_secs(60)),
            verify_md5: false,
            user_agent: format!("ufile-rust/{}", env!("CARGO_PKG_VERSION")),
        }
    }

    pub fn with_proxy_suffix(mut self, suffix: impl Into<String>) -> Self {
        self.proxy_suffix = suffix.into();
        self
    }

    pub fn with_scheme(mut self, scheme: Scheme) -> Self {
        self.scheme = scheme;
        self
    }

    pub fn with_bucket_host(mut self, host: impl Into<String>) -> Self {
        self.bucket_host = host.into();
        self
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    pub fn with_security_token(mut self, token: impl Into<String>) -> Self {
        self.credentials.security_token = Some(token.into());
        self
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn with_verify_md5(mut self, verify: bool) -> Self {
        self.verify_md5 = verify;
        self
    }

    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.region.trim().is_empty() {
            return Err(UfileError::Config("region must not be empty".to_string()));
        }
        if self.proxy_suffix.trim().is_empty() {
            return Err(UfileError::Config(
                "proxy_suffix must not be empty".to_string(),
            ));
        }
        if self.bucket_host.trim().is_empty() {
            return Err(UfileError::Config(
                "bucket_host must not be empty".to_string(),
            ));
        }
        if let Some(endpoint) = &self.endpoint {
            let parsed = url::Url::parse(endpoint)
                .map_err(|e| UfileError::Config(format!("invalid endpoint {endpoint:?}: {e}")))?;
            if parsed.host_str().is_none() {
                return Err(UfileError::Config(format!(
                    "endpoint {endpoint:?} has no host"
                )));
            }
        }
        Ok(())
    }
}
