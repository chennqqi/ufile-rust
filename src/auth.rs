//! UFile request signing.
//!
//! UFile uses three related but distinct schemes:
//!
//! * object requests: `Authorization: UCloud <public_key>:<Base64(HMAC-SHA1)>`
//! * private URLs: a signature query parameter computed over `Expires`
//! * bucket management: plain `SHA1` over sorted query parameters + private key
//!
//! The string-to-sign never URL-encodes the resource; query values are signed
//! verbatim.

use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use base64::Engine;
use hmac::{Hmac, Mac};
use sha1::{Digest, Sha1};

/// Local signer built from a public/private key pair.
#[derive(Clone, Debug)]
pub struct Signer {
    public_key: String,
    private_key: String,
}

impl Signer {
    pub fn new(public_key: impl Into<String>, private_key: impl Into<String>) -> Self {
        Self {
            public_key: public_key.into(),
            private_key: private_key.into(),
        }
    }

    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    pub fn private_key(&self) -> &str {
        &self.private_key
    }

    pub fn is_anonymous(&self) -> bool {
        self.public_key.is_empty() || self.private_key.is_empty()
    }

    /// Build the `Authorization` header value for an object request.
    ///
    /// `extra_headers` participates in the signature after `Date`; pass
    /// `x-ufile-copy-source` / `x-ufile-copy-source-range` for copy requests.
    /// `policy` must already be URL-safe Base64 encoded (see [`encode_policy`]).
    ///
    /// Returns `None` for anonymous credentials.
    // The signature is a protocol-level primitive; keeping the exact fields
    // explicit is clearer than hiding them in a builder.
    #[allow(clippy::too_many_arguments)]
    pub fn object_authorization(
        &self,
        method: &str,
        bucket: &str,
        key: &str,
        content_md5: &str,
        content_type: &str,
        date: &str,
        extra_headers: &[(&str, &str)],
        policy: Option<&str>,
    ) -> Option<String> {
        if self.is_anonymous() {
            return None;
        }

        let mut data = String::new();
        data.push_str(&method.to_ascii_uppercase());
        data.push('\n');
        data.push_str(content_md5);
        data.push('\n');
        data.push_str(content_type);
        data.push('\n');
        data.push_str(date);
        data.push('\n');
        for (name, value) in extra_headers {
            data.push_str(&name.to_ascii_lowercase());
            data.push(':');
            data.push_str(value);
            data.push('\n');
        }
        data.push('/');
        data.push_str(bucket);
        data.push('/');
        data.push_str(key);
        if let Some(policy) = policy {
            data.push_str(policy);
        }

        let signature = self.hmac_sha1_base64(data.as_bytes())?;
        let mut header = format!("UCloud {}:{}", self.public_key, signature);
        if let Some(policy) = policy {
            if !policy.is_empty() {
                header.push(':');
                header.push_str(policy);
            }
        }
        Some(header)
    }

    /// Signature used in a private (pre-signed) URL query string.
    ///
    /// The caller appends `UCloudPublicKey`, `Signature` and `Expires`.
    pub fn presigned_signature(
        &self,
        method: &str,
        bucket: &str,
        key: &str,
        content_md5: &str,
        content_type: &str,
        expires: u64,
    ) -> Option<String> {
        if self.is_anonymous() {
            return None;
        }
        let data = format!(
            "{}\n{}\n{}\n{}\n/{}/{}",
            method.to_ascii_uppercase(),
            content_md5,
            content_type,
            expires,
            bucket,
            key
        );
        self.hmac_sha1_base64(data.as_bytes())
    }

    /// Signature for bucket management (UCloud OpenAPI) query parameters.
    ///
    /// `params` must already contain `PublicKey`. The result is lowercase hex
    /// SHA1 over `sorted(key + value) + private_key`.
    pub fn bucket_signature(&self, params: &[(String, String)]) -> Option<String> {
        if self.is_anonymous() {
            return None;
        }
        let mut sorted: Vec<&(String, String)> = params.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));

        let mut data = String::new();
        for (key, value) in sorted {
            data.push_str(key);
            data.push_str(value);
        }
        data.push_str(&self.private_key);

        Some(hex::encode(Sha1::digest(data.as_bytes())))
    }

    fn hmac_sha1_base64(&self, data: &[u8]) -> Option<String> {
        let mut mac = Hmac::<Sha1>::new_from_slice(self.private_key.as_bytes()).ok()?;
        mac.update(data);
        Some(STANDARD.encode(mac.finalize().into_bytes()))
    }
}

/// URL-safe Base64 encode a JSON upload policy.
pub fn encode_policy(policy_json: &str) -> String {
    URL_SAFE.encode(policy_json.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signer() -> Signer {
        Signer::new("test-public", "test-private")
    }

    #[test]
    fn object_authorization_matches_reference_vector() {
        let header = signer()
            .object_authorization(
                "PUT",
                "test-bucket",
                "dir/hello.txt",
                "",
                "text/plain",
                "",
                &[],
                None,
            )
            .unwrap();
        assert_eq!(header, "UCloud test-public:U8SkeB4HI6mXgjkMvXFFIykHc1Y=");
    }

    #[test]
    fn presigned_signature_matches_reference_vector() {
        let signature = signer()
            .presigned_signature("GET", "test-bucket", "dir/hello.txt", "", "", 1_700_000_000)
            .unwrap();
        assert_eq!(signature, "1Bf4jf9skKldwtVARk0O2LUpMb4=");
    }

    #[test]
    fn bucket_signature_matches_reference_vector() {
        let params = vec![
            ("Action".into(), "CreateBucket".into()),
            ("BucketName".into(), "test-bucket".into()),
            ("PublicKey".into(), "test-public".into()),
            ("Region".into(), "cn-bj".into()),
            ("Type".into(), "private".into()),
        ];
        let signature = signer().bucket_signature(&params).unwrap();
        assert_eq!(signature, "bbdd283d41986ac888586c61533b08d3965ed047");
    }

    #[test]
    fn copy_headers_are_part_of_object_signature() {
        let plain = signer()
            .object_authorization("PUT", "dst", "copy.bin", "", "", "", &[], None)
            .unwrap();
        let signed = signer()
            .object_authorization(
                "PUT",
                "dst",
                "copy.bin",
                "",
                "",
                "",
                &[("x-ufile-copy-source", "/src/source.bin")],
                None,
            )
            .unwrap();
        assert_ne!(plain, signed);
    }

    #[test]
    fn policy_is_appended_to_signature_and_header() {
        let policy = encode_policy(r#"{"callbackUrl":"http://example.com"}"#);
        let header = signer()
            .object_authorization("PUT", "bucket", "key", "", "", "", &[], Some(&policy))
            .unwrap();
        assert!(header.ends_with(&format!(":{policy}")));
    }

    #[test]
    fn anonymous_credentials_produce_no_signature() {
        let signer = Signer::new("", "");
        assert!(signer
            .object_authorization("GET", "b", "k", "", "", "", &[], None)
            .is_none());
        assert!(signer.bucket_signature(&[]).is_none());
    }
}
