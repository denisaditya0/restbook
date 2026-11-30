//! The OS credential store: one key per purpose, generated once.
//!
//! All keys are 256 random bits kept in the platform's store (Windows
//! Credential Manager, macOS Keychain, or Secret Service). Nothing reads a key
//! back from disk, so a copied data directory does not carry its own way in.

use rand::RngCore as _;

use crate::{Error, Result};

/// Load the key stored under `account`, generating and saving it on first use.
pub(crate) fn load_or_create(account: &str) -> Result<[u8; 32]> {
    let entry = ::keyring::Entry::new("restbook", account)
        .map_err(|error| Error::Store(format!("keyring: {error}")))?;

    match entry.get_password() {
        Ok(encoded) => decode(&encoded),
        Err(::keyring::Error::NoEntry) => {
            let mut key = [0u8; 32];
            rand::thread_rng().fill_bytes(&mut key);
            let encoded = encode(&key);
            entry
                .set_password(&encoded)
                .map_err(|error| Error::Store(format!("keyring: {error}")))?;
            Ok(key)
        }
        Err(error) => Err(Error::Store(format!("keyring: {error}"))),
    }
}

fn encode(key: &[u8; 32]) -> String {
    key.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode(encoded: &str) -> Result<[u8; 32]> {
    let bytes = encoded.trim().as_bytes();
    if bytes.len() != 64 {
        return Err(Error::Store(
            "stored key has an unexpected length".to_owned(),
        ));
    }

    let mut key = [0u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        let pair = std::str::from_utf8(&bytes[index * 2..index * 2 + 2])
            .map_err(|_| Error::Store("stored key is not hex".to_owned()))?;
        *byte = u8::from_str_radix(pair, 16)
            .map_err(|_| Error::Store("stored key is not hex".to_owned()))?;
    }
    Ok(key)
}
