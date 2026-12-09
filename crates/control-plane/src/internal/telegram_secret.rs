//! Encryption at rest for the Telegram bot token.
//!
//! The token is a CP-held secret: unlike adapter env values it cannot be
//! sealed to a node (the CP itself must forward it to Telegram), so it lives
//! in the operator-only SQLite file. Encrypting it with a key derived from
//! `AGENTGRID_JWT_SECRET` raises the bar for a copied `control-plane.db` or a
//! backup. This is not a hardware-backed vault: anyone who can read both the
//! DB and the CP's environment can still recover the token, which is the same
//! trust boundary as the JWT secret itself.
//!
//! Format: `v1.<hex(nonce || AES-256-GCM ciphertext || tag)>`, with HKDF-SHA256
//! domain separation and a fixed AAD. Rows without the `v1.` prefix are
//! treated as legacy plaintext so a CP upgraded from the first UI release
//! keeps working; the next save rewrites them encrypted.

use anyhow::{anyhow, Result};
use ring::{
    aead,
    hkdf,
    rand::{SecureRandom, SystemRandom},
};

const PREFIX: &str = "v1.";
const NONCE_LEN: usize = 12;
const HKDF_SALT: &[u8] = b"agentgrid-telegram-integration-v1";
const HKDF_INFO: &[u8] = b"bot-token";
const AAD_TELEGRAM: &[u8] = b"agentgrid-telegram-token-v1";
const AAD_CATALOG: &[u8] = b"agentgrid-model-catalog-token-v1";

fn aes_key(jwt_secret: &[u8]) -> Result<aead::LessSafeKey> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, HKDF_SALT).extract(jwt_secret);
    let okm = prk
        .expand(&[HKDF_INFO], hkdf::HKDF_SHA256)
        .map_err(|_| anyhow!("HKDF expand failed"))?;
    let mut raw = [0u8; 32];
    okm.fill(&mut raw)
        .map_err(|_| anyhow!("HKDF fill failed"))?;
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, &raw)
        .map_err(|_| anyhow!("invalid AES key"))?;
    Ok(aead::LessSafeKey::new(unbound))
}

/// Encrypt a token for storage. Empty stays empty (a clear operation).
fn seal_with(jwt_secret: &[u8], aad: &[u8], plaintext: &str) -> Result<String> {
    if plaintext.is_empty() {
        return Ok(String::new());
    }
    let key = aes_key(jwt_secret)?;
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| anyhow!("system RNG failed"))?;
    let mut buf = plaintext.as_bytes().to_vec();
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(aad),
        &mut buf,
    )
    .map_err(|_| anyhow!("encryption failed"))?;
    let mut blob = Vec::with_capacity(NONCE_LEN + buf.len());
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&buf);
    Ok(format!("{PREFIX}{}", hex::encode(blob)))
}

/// Decrypt a stored token. A missing prefix means a legacy plaintext row.
/// An error means the JWT secret rotated or the row was tampered with — the
/// caller decides whether to degrade the UI view or fail the request.
fn open_with(jwt_secret: &[u8], aad: &[u8], stored: &str) -> Result<String> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    let Some(encoded) = stored.strip_prefix(PREFIX) else {
        return Ok(stored.to_string());
    };
    let blob = hex::decode(encoded).map_err(|e| anyhow!("invalid ciphertext encoding: {e}"))?;
    if blob.len() <= NONCE_LEN {
        return Err(anyhow!("ciphertext too short"));
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&blob[..NONCE_LEN]);
    let mut buf = blob[NONCE_LEN..].to_vec();
    let key = aes_key(jwt_secret)?;
    let plain = key
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad),
            &mut buf,
        )
        .map_err(|_| anyhow!("cannot decrypt token (JWT secret changed or data tampered)"))?;
    String::from_utf8(plain.to_vec()).map_err(|e| anyhow!("decrypted token is not UTF-8: {e}"))
}

/// Telegram bot token (AAD bound to that integration).
pub fn seal(jwt_secret: &[u8], plaintext: &str) -> Result<String> {
    seal_with(jwt_secret, AAD_TELEGRAM, plaintext)
}

pub fn open(jwt_secret: &[u8], stored: &str) -> Result<String> {
    open_with(jwt_secret, AAD_TELEGRAM, stored)
}

/// Model-catalog provider token. Same key as the Telegram secret, different
/// AAD: a ciphertext from one integration cannot be replayed in the other.
pub fn seal_catalog(jwt_secret: &[u8], plaintext: &str) -> Result<String> {
    seal_with(jwt_secret, AAD_CATALOG, plaintext)
}

pub fn open_catalog(jwt_secret: &[u8], stored: &str) -> Result<String> {
    open_with(jwt_secret, AAD_CATALOG, stored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_fresh_nonces() {
        let secret = b"a-jwt-secret-that-is-long-enough";
        let a = seal(secret, "123456:secret-token").unwrap();
        let b = seal(secret, "123456:secret-token").unwrap();
        assert!(a.starts_with(PREFIX));
        assert_ne!(a, b, "each seal must use a fresh nonce");
        assert_eq!(open(secret, &a).unwrap(), "123456:secret-token");
        assert_eq!(open(secret, &b).unwrap(), "123456:secret-token");
    }

    #[test]
    fn wrong_secret_cannot_open() {
        let a = seal(b"first-secret", "123:abc").unwrap();
        assert!(open(b"second-secret", &a).is_err());
    }

    #[test]
    fn legacy_plaintext_is_still_readable_and_empty_stays_empty() {
        assert_eq!(open(b"any", "123:plain").unwrap(), "123:plain");
        assert_eq!(open(b"any", "").unwrap(), "");
        assert_eq!(seal(b"any", "").unwrap(), "");
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let mut a = seal(b"secret", "123:abc").unwrap();
        let last = a.pop().unwrap();
        a.push(if last == '0' { '1' } else { '0' });
        assert!(open(b"secret", &a).is_err());
    }
}
