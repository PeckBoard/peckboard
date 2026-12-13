//! Vault SSH key metadata (`ssh_key_list`).

use serde::Serialize;

use super::error_json;
use crate::db::Db;

/// View returned by `peckboard_ssh_key_list` — vault key METADATA only.
/// Deliberately hand-built (never derives from `SshKey` directly, which
/// carries `private_key_ciphertext`/`private_key_nonce`/
/// `passphrase_ciphertext`/`passphrase_nonce`) so a serialization mistake
/// can't leak sealed key material to a plugin.
#[derive(Serialize)]
struct SshKeyListItem {
    id: String,
    name: String,
    key_type: String,
    fingerprint: String,
    has_passphrase: bool,
    created_at: String,
}

impl From<&crate::db::models::SshKey> for SshKeyListItem {
    fn from(k: &crate::db::models::SshKey) -> Self {
        SshKeyListItem {
            id: k.id.clone(),
            name: k.name.clone(),
            key_type: k.key_type.clone(),
            fingerprint: k.fingerprint.clone(),
            has_passphrase: k.passphrase_ciphertext.is_some(),
            created_at: k.created_at.clone(),
        }
    }
}

/// `peckboard_ssh_key_list` backend — list vault key metadata (never the
/// private key, its ciphertext/nonce, or the passphrase).
pub(crate) fn ssh_key_list_impl(db: &Db) -> String {
    match db.list_ssh_keys_blocking() {
        Ok(keys) => {
            let items: Vec<SshKeyListItem> = keys.iter().map(SshKeyListItem::from).collect();
            serde_json::json!({ "keys": items }).to_string()
        }
        Err(e) => error_json(e),
    }
}
