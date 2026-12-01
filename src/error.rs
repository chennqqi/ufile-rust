/// Result alias used throughout the SDK.
pub type Result<T> = std::result::Result<T, UfileError>;

/// Errors returned by the SDK.
#[derive(Debug, thiserror::Error)]
pub enum UfileError {
    #[error("invalid configuration: {0}")]
    Config(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("signing failed: {0}")]
    Signature(String),

    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid URL: {0}")]
    Url(#[from] url::ParseError),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// UFile answered with a non-success HTTP status or a non-zero `RetCode`.
    #[error(
        "UFile server error: HTTP {status}, code={code:?}, message={message}, session_id={session_id:?}"
    )]
    Server {
        status: u16,
        code: Option<i64>,
        message: String,
        session_id: Option<String>,
        /// Raw response body, kept for diagnostics.
        body: Vec<u8>,
    },

    #[error("unexpected response: {0}")]
    Unexpected(String),
}

impl UfileError {
    pub(crate) fn server(status: u16, session_id: Option<String>, body: Vec<u8>) -> Self {
        let (code, message) = parse_error_body(&body);
        let message = message.unwrap_or_else(|| {
            let text = String::from_utf8_lossy(&body).trim().to_string();
            if text.is_empty() {
                format!("HTTP {status}")
            } else {
                text
            }
        });
        Self::Server {
            status,
            code,
            message,
            session_id,
            body,
        }
    }

    /// Build an error for UCloud OpenAPI responses that returned HTTP 200 but
    /// a non-zero `RetCode`.
    pub(crate) fn bucket_error(code: i64, message: impl Into<String>, body: Vec<u8>) -> Self {
        Self::Server {
            status: 200,
            code: Some(code),
            message: message.into(),
            session_id: None,
            body,
        }
    }

    /// True when the server reported a missing object/bucket (HTTP 404).
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Server { status: 404, .. })
    }

    /// Raw response body for server errors, if any.
    pub fn body(&self) -> Option<&[u8]> {
        match self {
            Self::Server { body, .. } if !body.is_empty() => Some(body),
            _ => None,
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Server { session_id, .. } => session_id.as_deref(),
            _ => None,
        }
    }
}

fn parse_error_body(body: &[u8]) -> (Option<i64>, Option<String>) {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return (None, None);
    };
    let code = value
        .get("RetCode")
        .or_else(|| value.get("Code"))
        .and_then(|v| v.as_i64());
    let message = value
        .get("ErrMsg")
        .or_else(|| value.get("Message"))
        .or_else(|| value.get("message"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    (code, message)
}
