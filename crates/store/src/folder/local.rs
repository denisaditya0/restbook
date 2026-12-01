//! The gitignored half of a workspace: the active environment, the global
//! variables, the drafts, and the real values behind the placeholders in tracked
//! files. Sealed under a per-machine key when one is available.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use restbook_core::secrets::{SecretSlot, REDACTED};
use restbook_core::store::Draft;
use restbook_core::{Error, Kv, Result};

use crate::crypto::{self, Cipher};

/// The gitignored half of a workspace: things that are true for *this* machine
/// or *this* person, not for everyone who clones it.
///
/// Every value in it is sensitive, so it is sealed on disk under the machine
/// key. This type is the decrypted, in-memory view; [`LocalFile`] is the wire
/// shape. A value the current key cannot open stays sealed here rather than
/// being replaced by an empty one.
#[derive(Debug, Default)]
pub(super) struct Local {
    pub(super) active_environment: Option<String>,
    pub(super) globals: Vec<Kv>,
    pub(super) drafts: Vec<Draft>,
    /// Values behind secrets in tracked files: a tracked file keeps the row (so
    /// `{{TOKEN}}` still resolves and the shape is diffable) but writes a
    /// placeholder, and the real value lives here and is spliced back in when
    /// the file is read. Keys are `"<kind>:<owner>:<row>"`, e.g.
    /// `env:dev:TOKEN`. See `secret_key`.
    pub(super) secrets: BTreeMap<String, String>,
    /// Secret rows that could not be opened with the current key. Their
    /// ciphertext is written back unchanged, so a save cannot destroy a value
    /// another machine can still read.
    sealed_secrets: BTreeMap<String, String>,
    /// Global rows whose value is a ciphertext this key cannot open. The value
    /// stays in `globals` as an envelope and is not re-sealed on write.
    sealed_globals: BTreeSet<String>,
    /// The drafts blob as read, kept when it cannot be opened.
    drafts_enc: Option<String>,
    drafts_locked: bool,
}

/// The JSON shape of `restbook.local.json`. The plaintext fields are what an
/// older build wrote and what a build without a key still writes; a sealed
/// field is what this build writes, and the two are never written together for
/// the same value.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct LocalFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) active_environment: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) globals: Vec<Kv>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) drafts: Vec<Draft>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) secrets: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) drafts_enc: Option<String>,
}

impl Local {
    /// Sort the variable rows by key so a re-save is byte-identical. Only the
    /// order changes; duplicates are left alone, because the resolve rules
    /// already decide which one wins and reordering must not change that.
    pub(super) fn normalize(&mut self) {
        self.globals.sort_by(|a, b| a.key.cmp(&b.key));
    }

    /// Decode the on-disk file. Values that are not envelopes are from a build
    /// before this one and are taken as plain text; they are sealed again on the
    /// next write. Every value that cannot be opened is named in the returned
    /// warnings and kept verbatim.
    fn open(file: LocalFile, cipher: Option<&Cipher>) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut local = Local {
            active_environment: file.active_environment,
            ..Self::default()
        };

        for (key, value) in file.secrets {
            if value.is_empty() || !crypto::is_envelope(&value) {
                local.secrets.insert(key, value);
                continue;
            }
            match cipher.and_then(|cipher| cipher.open(&value, &crypto::local_secret_aad(&key))) {
                Some(plain) => {
                    local.secrets.insert(key, plain);
                }
                None => {
                    warnings.push(format!("local secret `{key}` could not be decrypted"));
                    local.sealed_secrets.insert(key, value);
                }
            }
        }

        for mut kv in file.globals {
            if crypto::is_envelope(&kv.value) {
                match cipher
                    .and_then(|cipher| cipher.open(&kv.value, &crypto::local_global_aad(&kv.key)))
                {
                    Some(plain) => kv.value = plain,
                    None => {
                        warnings.push(format!(
                            "local variable `{}` could not be decrypted",
                            kv.key
                        ));
                        local.sealed_globals.insert(kv.key.clone());
                    }
                }
            }
            local.globals.push(kv);
        }

        match file.drafts_enc {
            Some(envelope) => match cipher
                .and_then(|cipher| cipher.open(&envelope, crypto::LOCAL_DRAFTS_AAD))
                .and_then(|json| serde_json::from_str::<Vec<Draft>>(&json).ok())
            {
                Some(drafts) => local.drafts = drafts,
                None => {
                    warnings.push("local drafts could not be decrypted".to_owned());
                    local.drafts_enc = Some(envelope);
                    local.drafts_locked = true;
                }
            },
            None => local.drafts = file.drafts,
        }

        (local, warnings)
    }

    /// Encode for disk. With a key, every value is sealed and drafts are one
    /// sealed blob; without one, values are written in the clear because there
    /// is nowhere else to put them, and the caller reports that.
    pub(super) fn to_file(&self, cipher: Option<&Cipher>) -> Result<LocalFile> {
        let mut file = LocalFile {
            active_environment: self.active_environment.clone(),
            ..LocalFile::default()
        };

        for (key, value) in &self.secrets {
            let stored = match cipher {
                Some(cipher) if !value.is_empty() => {
                    cipher.seal(value, &crypto::local_secret_aad(key))?
                }
                _ => value.clone(),
            };
            file.secrets.insert(key.clone(), stored);
        }
        for (key, value) in &self.sealed_secrets {
            file.secrets.insert(key.clone(), value.clone());
        }

        for kv in &self.globals {
            let mut row = kv.clone();
            if let Some(cipher) = cipher {
                if !row.value.is_empty() && !self.sealed_globals.contains(&row.key) {
                    row.value = cipher.seal(&row.value, &crypto::local_global_aad(&row.key))?;
                }
            }
            file.globals.push(row);
        }

        if self.drafts_locked {
            file.drafts_enc = self.drafts_enc.clone();
        } else if let Some(cipher) = cipher {
            let json = serde_json::to_string(&self.drafts)?;
            file.drafts_enc = Some(cipher.seal(&json, crypto::LOCAL_DRAFTS_AAD)?);
        } else {
            file.drafts = self.drafts.clone();
        }

        Ok(file)
    }

    /// Whether anything in this file would be readable if written without a key.
    pub(super) fn holds_sensitive_values(&self) -> bool {
        self.secrets.values().any(|value| !value.is_empty())
            || !self.sealed_secrets.is_empty()
            || self.globals.iter().any(|kv| !kv.value.is_empty())
            || !self.drafts.is_empty()
            || self.drafts_locked
    }
}

pub(super) fn read_local(path: &Path, cipher: Option<&Cipher>) -> Result<(Local, Vec<String>)> {
    match fs::read(path) {
        Ok(bytes) => {
            let file: LocalFile = serde_json::from_slice(&bytes)
                .map_err(|error| Error::Store(format!("local workspace file: {error}")))?;
            Ok(Local::open(file, cipher))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok((Local::default(), Vec::new()))
        }
        Err(error) => Err(error.into()),
    }
}

/// The `Local::secrets` key for one secret value.
///
/// The tuple is only used to look a value back up, so it must stay stable
/// across a rename of the workspace path — hence a collection id, an
/// environment name, or a row's key rather than a path.
fn slot_key(kind: &str, owner: &str, row: &str) -> String {
    format!("{kind}:{owner}:{row}")
}

/// Take one credential out of the tracked file.
///
/// With a workspace key the value is sealed in place, so a teammate given the
/// key out of band can read it and a clone without it cannot. Otherwise the
/// value moves to `restbook.local.json` (itself sealed) and a placeholder is
/// left behind. A value that is already a placeholder or a ciphertext is left
/// alone, so re-saving a collection whose secret this machine cannot open does
/// not destroy it.
pub(super) fn redact_into(
    slot: SecretSlot<'_>,
    secrets: &mut BTreeMap<String, String>,
    workspace: Option<&Cipher>,
) {
    if *slot.value == REDACTED || crypto::is_envelope(slot.value) {
        return;
    }
    let key = slot_key(slot.kind, slot.owner, slot.row);
    if let Some(cipher) = workspace {
        match cipher.seal(
            slot.value,
            &crypto::tracked_aad(slot.kind, slot.owner, slot.row),
        ) {
            Ok(envelope) => {
                *slot.value = envelope;
                return;
            }
            Err(error) => log::warn!("could not encrypt a tracked secret: {error}"),
        }
    }
    let value = std::mem::take(slot.value);
    secrets.insert(key, value);
    *slot.value = REDACTED.to_owned();
}

/// The inverse of [`redact_into`]: put back any value this machine knows for a
/// slot the tracked file left as a placeholder, or open a ciphertext with the
/// workspace key. A value that cannot be opened is left as it is and named, so
/// the next save writes the same bytes back.
pub(super) fn restore_from(
    slot: SecretSlot<'_>,
    secrets: &BTreeMap<String, String>,
    workspace: Option<&Cipher>,
) {
    let key = slot_key(slot.kind, slot.owner, slot.row);
    if *slot.value == REDACTED {
        if let Some(value) = secrets.get(&key) {
            *slot.value = value.clone();
        }
        return;
    }
    if !crypto::is_envelope(slot.value) {
        return;
    }
    match workspace.and_then(|cipher| {
        cipher.open(
            slot.value,
            &crypto::tracked_aad(slot.kind, slot.owner, slot.row),
        )
    }) {
        Some(plain) => *slot.value = plain,
        None => log::warn!("a tracked secret needs the workspace key to decrypt"),
    }
}

/// The machine key for `restbook.local.json`. A build without SQLCipher has no
/// credential store, so the file stays plain text and the reason is reported.
#[cfg(feature = "sqlcipher")]
pub(super) fn default_local_key() -> Option<[u8; 32]> {
    match crate::keyring::load_or_create("workspace-local-key") {
        Ok(key) => Some(key),
        Err(error) => {
            log::error!(
                "workspace secrets cannot be encrypted ({error}); they are stored in plain text"
            );
            None
        }
    }
}

#[cfg(not(feature = "sqlcipher"))]
pub(super) fn default_local_key() -> Option<[u8; 32]> {
    None
}

/// The out-of-band key that makes a tracked secret readable to a teammate who
/// clones the workspace. It is never read from the repository.
pub(super) fn workspace_key() -> Option<[u8; 32]> {
    let Ok(text) = std::env::var("RESTBOOK_WORKSPACE_KEY") else {
        return None;
    };
    if text.trim().is_empty() {
        return None;
    }
    match crypto::parse_key(&text) {
        Some(key) => Some(key),
        None => {
            log::error!(
                "RESTBOOK_WORKSPACE_KEY is not a 32-byte hex or base64 key; tracked secrets stay redacted"
            );
            None
        }
    }
}
