use crate::auth::Signer;
use crate::config::Config;
use crate::error::Result;
use crate::object::ObjectClient;

/// Asynchronous UFile client.
///
/// The client is cheap to clone (it shares a [`reqwest::Client`] connection
/// pool) and is `Send + Sync`, so it can be shared across tasks.
#[derive(Clone, Debug)]
pub struct UfileClient {
    http: reqwest::Client,
    config: Config,
}

impl UfileClient {
    /// Create a client from configuration.
    pub fn new(config: Config) -> Result<Self> {
        config.validate()?;

        let mut builder = reqwest::Client::builder()
            .user_agent(&config.user_agent)
            // UFile does not use redirects; following them would invalidate the
            // signature (and may strip the Authorization header).
            .redirect(reqwest::redirect::Policy::none());
        if let Some(timeout) = config.connect_timeout {
            builder = builder.connect_timeout(timeout);
        }
        if let Some(timeout) = config.timeout {
            builder = builder.timeout(timeout);
        }
        let http = builder.build()?;

        Ok(Self { http, config })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Shared HTTP client, exposed for advanced configuration (e.g. proxies).
    pub fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    /// Build a signer from the configured credentials.
    pub fn signer(&self) -> Signer {
        Signer::new(
            self.config.credentials.public_key.clone(),
            self.config.credentials.private_key.clone(),
        )
    }

    pub(crate) fn security_token(&self) -> Option<&str> {
        self.config
            .credentials
            .security_token
            .as_deref()
            .filter(|token| !token.is_empty())
    }

    /// Create an object client for `bucket`, using the configured region.
    ///
    /// Use [`ObjectClient::with_region`] when the bucket lives in another
    /// region, and [`ObjectClient::with_endpoint`] for custom domains.
    pub fn object(&self, bucket: impl Into<String>) -> ObjectClient {
        ObjectClient::new(self.clone(), bucket.into(), self.config.region.clone())
    }
}
