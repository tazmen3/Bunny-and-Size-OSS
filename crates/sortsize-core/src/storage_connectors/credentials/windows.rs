use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND, ERROR_NOT_SUPPORTED,
};
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};

use super::{MAX_SECRET_BYTES, StoredSecret, VaultError, wipe};

fn target(id: &str) -> Vec<u16> {
    "TazmenWorld/BunnyAndSize/StorageConnector/"
        .encode_utf16()
        .chain(id.encode_utf16())
        .chain([0])
        .collect()
}

fn classify(error: u32) -> VaultError {
    match error {
        ERROR_NO_SUCH_LOGON_SESSION | ERROR_NOT_SUPPORTED => VaultError::Unavailable,
        ERROR_ACCESS_DENIED => VaultError::Locked,
        _ => VaultError::Failed,
    }
}

fn last_error() -> u32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or_default() as u32
}

pub(super) fn put(id: &str, secret: &str) -> Result<(), VaultError> {
    let mut name = target(id);
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: name.as_mut_ptr(),
        CredentialBlobSize: secret.len() as u32,
        CredentialBlob: secret.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: this is an in-only operation. The NUL-terminated target and the
    // validated, size-bounded secret stay alive for the duration of the call.
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        return Err(classify(last_error()));
    }
    Ok(())
}

struct ReadCredential(*mut CREDENTIALW);

impl Drop for ReadCredential {
    fn drop(&mut self) {
        // SAFETY: CredReadW allocated a single block owned by this guard.
        unsafe { CredFree(self.0.cast()) }
    }
}

pub(super) fn get(id: &str) -> Result<Option<StoredSecret>, VaultError> {
    let name = target(id);
    let mut read = null_mut();
    // SAFETY: target is NUL-terminated and the out-parameter is writable.
    if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut read) } == 0 {
        let error = last_error();
        return if error == ERROR_NOT_FOUND {
            Ok(None)
        } else {
            Err(classify(error))
        };
    }
    if read.is_null() {
        return Err(VaultError::Failed);
    }
    let read = ReadCredential(read);
    // SAFETY: success gives this guard sole ownership of a CREDENTIALW block.
    let credential = unsafe { &*read.0 };
    let size = credential.CredentialBlobSize as usize;
    if size == 0 || size > MAX_SECRET_BYTES || credential.CredentialBlob.is_null() {
        return Err(VaultError::InvalidSecret);
    }
    // SAFETY: CredReadW owns size bytes of mutable credential data in that block.
    let blob = unsafe { std::slice::from_raw_parts_mut(credential.CredentialBlob, size) };
    let secret = std::str::from_utf8(blob)
        .map_err(|_| VaultError::InvalidSecret)
        .and_then(StoredSecret::new);
    wipe(blob);
    secret.map(Some)
}

pub(super) fn remove(id: &str) -> Result<(), VaultError> {
    let name = target(id);
    // SAFETY: target is NUL-terminated and borrowed only for this call.
    if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
        let error = last_error();
        if error != ERROR_NOT_FOUND {
            return Err(classify(error));
        }
    }
    Ok(())
}
