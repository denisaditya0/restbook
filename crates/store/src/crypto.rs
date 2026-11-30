//! The key and envelope for values kept outside SQLCipher.
//!
//! A workspace's local state and a value shared in a tracked file are sealed
//! with XChaCha20-Poly1305 rather than stored in the clear. The associated data
//! names the slot, so a ciphertext moved to another row or file does not open.
//! The envelope is text, so it survives JSON and a `*.json` file a person edits.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit as _, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

use crate::{Error, Result};

/// Marks a sealed value. Only this prefix is treated as ciphertext, so a
/// pre-encryption value still reads as the plain string it is.
pub(crate) const PREFIX: &str = "enc:v1:";

const NONCE: usize = 24;
const TAG: usize = 16;

/// The key for one kind of sealed value. A workspace has at most two: the
/// machine-local state key and an out-of-band key a teammate is given.
#[derive(Clone)]
pub(crate) struct Cipher {
    key: [u8; 32],
}

impl Cipher {
    pub(crate) fn new(key: [u8; 32]) -> Self {
        Self { key }
    }

    /// Seal `plaintext`, binding it to `aad` (the slot's name).
    pub(crate) fn seal(&self, plaintext: &str, aad: &str) -> Result<String> {
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        // Filled directly: a zeroed buffer that is overwritten still reads as a
        // hard-coded nonce to static analysis.
        let nonce: [u8; NONCE] = rand::random();
        let sealed = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| Error::Store("could not encrypt a local value".to_owned()))?;

        let mut bytes = Vec::with_capacity(NONCE + sealed.len());
        bytes.extend_from_slice(&nonce);
        bytes.extend_from_slice(&sealed);
        Ok(format!("{PREFIX}{}", BASE64.encode(bytes)))
    }

    /// Open an envelope, or `None` when this key cannot: a different key, a
    /// different slot, or a value that is not an envelope at all.
    pub(crate) fn open(&self, envelope: &str, aad: &str) -> Option<String> {
        let encoded = envelope.strip_prefix(PREFIX)?;
        let bytes = BASE64.decode(encoded).ok()?;
        if bytes.len() < NONCE + TAG {
            return None;
        }
        let (nonce, sealed) = bytes.split_at(NONCE);
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let plain = cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: sealed,
                    aad: aad.as_bytes(),
                },
            )
            .ok()?;
        String::from_utf8(plain).ok()
    }
}

pub(crate) fn is_envelope(value: &str) -> bool {
    value.starts_with(PREFIX)
}

/// A 32-byte key as 64 hex characters or standard base64. This is the shape a
/// person pastes into `RESTBOOK_WORKSPACE_KEY`.
pub(crate) fn parse_key(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    if text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let mut key = [0u8; 32];
        for (index, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
        }
        return Some(key);
    }
    let bytes = BASE64.decode(text).ok()?;
    bytes.try_into().ok()
}

/// The slot keys used as associated data. They are deliberately readable: they
/// are not secret, and keeping them stable is what makes an old ciphertext stop
/// opening once it is copied elsewhere.
pub(crate) fn local_secret_aad(key: &str) -> String {
    format!("local:secret:{key}")
}

pub(crate) fn local_global_aad(key: &str) -> String {
    format!("local:global:{key}")
}

pub(crate) const LOCAL_DRAFTS_AAD: &str = "local:drafts";

pub(crate) fn tracked_aad(kind: &str, owner: &str, row: &str) -> String {
    format!("tracked:{kind}:{owner}:{row}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    #[test]
    fn a_value_roundtrips_only_under_its_own_slot() {
        let cipher = Cipher::new(key(7));
        let sealed = cipher.seal("token", "local:secret:env:dev:TOKEN").unwrap();
        assert!(is_envelope(&sealed));
        assert!(!sealed.contains("token"));
        assert_eq!(
            cipher.open(&sealed, "local:secret:env:dev:TOKEN"),
            Some("token".to_owned())
        );
        assert_eq!(
            cipher.open(&sealed, "local:secret:env:dev:OTHER"),
            None,
            "a ciphertext does not open under another slot"
        );
    }

    #[test]
    fn another_key_cannot_open_the_envelope() {
        let sealed = Cipher::new(key(1)).seal("x", "a").unwrap();
        assert_eq!(Cipher::new(key(2)).open(&sealed, "a"), None);
    }

    #[test]
    fn a_plain_value_is_not_an_envelope() {
        assert!(!is_envelope("sk-live-token"));
        assert_eq!(Cipher::new(key(1)).open("sk-live-token", "a"), None);
    }

    #[test]
    fn a_workspace_key_is_hex_or_base64() {
        let bytes = [9u8; 32];
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(parse_key(&hex), Some(bytes));
        assert_eq!(parse_key(&BASE64.encode(bytes)), Some(bytes));
        assert_eq!(parse_key("too short"), None);
    }
}
