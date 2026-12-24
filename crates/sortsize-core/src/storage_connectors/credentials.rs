//! Connectors keep reusable secrets in the signed-in user's system vault.
//!
//! Calls may wait for the OS and belong on a worker thread. Callers must
//! distinguish a missing entry from an inaccessible vault and must persist only
//! the generated source ID in preferences or inventories.

use std::fmt;

#[cfg(target_os = "linux")]
#[path = "credentials/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "credentials/windows.rs"]
mod platform;

const MAX_ID_BYTES: usize = 160;
// Windows generic credentials accept at most 2,560 bytes. Keep a portable format.
const MAX_SECRET_BYTES: usize = 2560;

/// A vault entry is named with a generated application ID, never a path or username.
pub trait CredentialVault: Send + Sync {
    fn put(&self, id: &str, secret: &str) -> Result<(), VaultError>;
    fn get(&self, id: &str) -> Result<Option<StoredSecret>, VaultError>;
    fn remove(&self, id: &str) -> Result<(), VaultError>;
}

#[derive(Clone, Copy, Default)]
pub struct SystemCredentialVault;

impl CredentialVault for SystemCredentialVault {
    fn put(&self, id: &str, secret: &str) -> Result<(), VaultError> {
        validate_id(id)?;
        validate_secret(secret)?;
        platform::put(id, secret)
    }

    fn get(&self, id: &str) -> Result<Option<StoredSecret>, VaultError> {
        validate_id(id)?;
        platform::get(id)
    }

    fn remove(&self, id: &str) -> Result<(), VaultError> {
        validate_id(id)?;
        platform::remove(id)
    }
}

/// Owned secret with deliberately redacted debug output and a wiped buffer on drop.
pub struct StoredSecret(String);

impl StoredSecret {
    /// Validates and owns the supplied value. The caller still owns its input buffer.
    pub fn new(secret: &str) -> Result<Self, VaultError> {
        validate_secret(secret)?;
        Ok(Self(secret.to_owned()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for StoredSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("StoredSecret([redacted])")
    }
}

impl Drop for StoredSecret {
    fn drop(&mut self) {
        // SAFETY: replacing the contents with zero bytes preserves valid UTF-8.
        wipe(unsafe { self.0.as_bytes_mut() });
    }
}

fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: each byte is writable through the exclusive borrow. The volatile
        // store keeps the compiler from eliminating the overwrite on drop.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultError {
    InvalidId,
    InvalidSecret,
    Unavailable,
    Locked,
    Failed,
}

impl fmt::Display for VaultError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidId => "Invalid credential ID",
            Self::InvalidSecret => "Invalid credential format or length",
            Self::Unavailable => "The system credential vault is unavailable",
            Self::Locked => "The system credential vault is locked or access was denied",
            Self::Failed => "The system credential vault operation failed",
        })
    }
}

impl std::error::Error for VaultError {}

fn validate_id(id: &str) -> Result<(), VaultError> {
    if id.is_empty()
        || id.len() > MAX_ID_BYTES
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(VaultError::InvalidId);
    }
    Ok(())
}

fn validate_secret(secret: &str) -> Result<(), VaultError> {
    if secret.is_empty() || secret.len() > MAX_SECRET_BYTES || secret.contains('\0') {
        return Err(VaultError::InvalidSecret);
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use super::{StoredSecret, VaultError};

    pub(super) fn put(_: &str, _: &str) -> Result<(), VaultError> {
        Err(VaultError::Unavailable)
    }

    pub(super) fn get(_: &str) -> Result<Option<StoredSecret>, VaultError> {
        Err(VaultError::Unavailable)
    }

    pub(super) fn remove(_: &str) -> Result<(), VaultError> {
        Err(VaultError::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_before_touching_the_system() {
        let vault = SystemCredentialVault;
        for id in [
            "",
            "user@example.com",
            "file/name",
            "nom.é",
            " key",
            "nul\0",
        ] {
            assert_eq!(vault.get(id).unwrap_err(), VaultError::InvalidId);
            assert_eq!(vault.remove(id), Err(VaultError::InvalidId));
        }
        for secret in ["", "nul\0", &"x".repeat(MAX_SECRET_BYTES + 1)] {
            assert_eq!(
                vault.put("dropbox_test-1", secret),
                Err(VaultError::InvalidSecret)
            );
        }
    }

    #[test]
    fn debug_does_not_expose_a_secret() {
        let secret = StoredSecret::new("clé de validation\n").unwrap();
        assert_eq!(secret.expose(), "clé de validation\n");
        assert_eq!(format!("{secret:?}"), "StoredSecret([redacted])");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires an isolated session with no Secret Service"]
    fn unavailable_linux_vault_is_not_a_missing_entry() {
        assert_eq!(
            SystemCredentialVault.get("validation-entry").unwrap_err(),
            VaultError::Unavailable
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires an isolated session with a locked default keyring"]
    fn locked_linux_vault_is_not_a_missing_entry() {
        let vault = SystemCredentialVault;
        assert_eq!(
            vault.get("validation-entry").unwrap_err(),
            VaultError::Locked
        );
        assert_eq!(
            vault.put("validation-entry", "synthetic"),
            Err(VaultError::Locked)
        );
        assert_eq!(vault.remove("validation-entry"), Err(VaultError::Locked));
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    #[ignore = "requires a signed-in user and unlocked operating system vault"]
    fn live_vault_round_trip() {
        struct TestEntry(String);

        impl Drop for TestEntry {
            fn drop(&mut self) {
                let _ = SystemCredentialVault.remove(&self.0);
            }
        }

        let suffix = tempfile::Builder::new()
            .prefix("bunny-vault-")
            .tempdir()
            .unwrap();
        let id = suffix.path().file_name().unwrap().to_str().unwrap();
        let vault = SystemCredentialVault;
        assert!(vault.get(id).unwrap().is_none());
        let entry = TestEntry(id.to_owned());
        vault.put(&entry.0, "clé fictive\n").unwrap();
        assert!(vault.get(&entry.0).unwrap().unwrap().expose() == "clé fictive\n");
        vault.put(&entry.0, "autre clé").unwrap();
        assert!(vault.get(&entry.0).unwrap().unwrap().expose() == "autre clé");
        vault.remove(&entry.0).unwrap();
        assert!(vault.get(&entry.0).unwrap().is_none());
        vault.remove(&entry.0).unwrap();
    }
}
