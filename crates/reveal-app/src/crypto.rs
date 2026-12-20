//! Fernet-compatible encryption for stored API keys (interoperable with 1.x).

use base64::engine::general_purpose::URL_SAFE;
use base64::Engine;
use fernet::Fernet;
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("decrypting a stored key failed (was PERFSAGE_SECRET changed?)")]
    Decrypt,
    #[error("decrypted key is not valid UTF-8")]
    Utf8,
}

fn fernet(secret: &str) -> Fernet {
    let key = URL_SAFE.encode(Sha256::digest(secret.as_bytes()));
    Fernet::new(&key).expect("a base64url-encoded SHA-256 digest is a valid Fernet key")
}

pub fn encrypt_key(plaintext: &str, secret: &str) -> String {
    fernet(secret).encrypt(plaintext.as_bytes())
}

pub fn decrypt_key(token: &str, secret: &str) -> Result<String, CryptoError> {
    let bytes = fernet(secret).decrypt(token).map_err(|_| CryptoError::Decrypt)?;
    String::from_utf8(bytes).map_err(|_| CryptoError::Utf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let t = encrypt_key("sk-abc", "secret");
        assert_eq!(decrypt_key(&t, "secret").unwrap(), "sk-abc");
        assert!(decrypt_key(&t, "other").is_err());
    }

    #[test]
    fn decrypts_tokens_written_by_the_python_app() {
        // Produced by perfsage.core.ai._crypto.encrypt_key("sk-test-123", "my-secret").
        let token = "gAAAAABrJ48CT-HwEoWzmKxChHHkzR9r-HBH3UjVxro-UMhxFhY8K5xSNMBreb51zAifvHKSSHR8vfM8PfBoWix3PZgKXsAxLQ==";
        assert_eq!(decrypt_key(token, "my-secret").unwrap(), "sk-test-123");
    }
}
