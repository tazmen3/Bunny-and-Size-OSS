use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use super::{StoredSecret, VaultError, wipe};

type Object = *mut c_void;
type ErrorOut = *mut *mut GError;

#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *mut c_char,
}

// Published libsecret-1 and GLib ABIs. Runtime loading keeps ordinary offline
// analysis usable on headless systems with neither libsecret nor a session bus.
struct Api {
    service_get: unsafe extern "C" fn(c_int, Object, ErrorOut) -> Object,
    default_collection:
        unsafe extern "C" fn(Object, *const c_char, c_int, Object, ErrorOut) -> Object,
    is_locked: unsafe extern "C" fn(Object) -> c_int,
    schema_new: unsafe extern "C" fn(*const c_char, c_int, ...) -> Object,
    schema_unref: unsafe extern "C" fn(Object),
    password_store: unsafe extern "C" fn(
        Object,
        *const c_char,
        *const c_char,
        *const c_char,
        Object,
        ErrorOut,
        ...
    ) -> c_int,
    password_lookup: unsafe extern "C" fn(Object, Object, ErrorOut, ...) -> *mut c_char,
    password_clear: unsafe extern "C" fn(Object, Object, ErrorOut, ...) -> c_int,
    password_free: unsafe extern "C" fn(*mut c_char),
    error_domain: unsafe extern "C" fn() -> u32,
    free_error: unsafe extern "C" fn(*mut GError),
    object_unref: unsafe extern "C" fn(Object),
}

impl Api {
    fn get() -> Result<&'static Self, VaultError> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(Self::load)
            .as_ref()
            .ok_or(VaultError::Unavailable)
    }

    #[expect(
        clippy::missing_transmute_annotations,
        reason = "the declared Api fields specify every C ABI target type"
    )]
    fn load() -> Option<Self> {
        // SAFETY: the name is NUL-terminated and the flags request a local handle.
        let handle = unsafe {
            libc::dlopen(
                c"libsecret-1.so.0".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            )
        };
        if handle.is_null() {
            return None;
        }

        macro_rules! symbol {
            ($name:literal) => {{
                // SAFETY: the handle is live and c-string names use the published ABI.
                let pointer = unsafe { libc::dlsym(handle, $name.as_ptr()) };
                if pointer.is_null() {
                    // SAFETY: no function has been called through this handle yet.
                    unsafe { libc::dlclose(handle) };
                    return None;
                }
                // SAFETY: each function pointer below uses the named symbol's C signature.
                unsafe { std::mem::transmute::<*mut c_void, _>(pointer) }
            }};
        }

        // The GLib type registry keeps references to libsecret classes for the
        // life of the process. Keep our successful dlopen reference alive too.
        Some(Self {
            service_get: symbol!(c"secret_service_get_sync"),
            default_collection: symbol!(c"secret_collection_for_alias_sync"),
            is_locked: symbol!(c"secret_collection_get_locked"),
            schema_new: symbol!(c"secret_schema_new"),
            schema_unref: symbol!(c"secret_schema_unref"),
            password_store: symbol!(c"secret_password_store_sync"),
            password_lookup: symbol!(c"secret_password_lookup_sync"),
            password_clear: symbol!(c"secret_password_clear_sync"),
            password_free: symbol!(c"secret_password_free"),
            error_domain: symbol!(c"secret_error_get_quark"),
            free_error: symbol!(c"g_error_free"),
            object_unref: symbol!(c"g_object_unref"),
        })
    }

    fn ensure_unlocked(&self) -> Result<(), VaultError> {
        let mut error = null_mut();
        // SAFETY: flags are SECRET_SERVICE_NONE; no cancellable is supplied.
        let service = unsafe { (self.service_get)(0, null_mut(), &mut error) };
        self.finish(error, VaultError::Unavailable)?;
        if service.is_null() {
            return Err(VaultError::Unavailable);
        }

        let mut error = null_mut();
        // SAFETY: service is a live owned reference; alias and out-parameter are valid.
        let collection = unsafe {
            (self.default_collection)(service, c"default".as_ptr(), 0, null_mut(), &mut error)
        };
        // SAFETY: release the service reference returned above.
        unsafe { (self.object_unref)(service) };
        self.finish(error, VaultError::Unavailable)?;
        if collection.is_null() {
            return Err(VaultError::Unavailable);
        }

        // SAFETY: collection is a live owned reference. Release it after reading its state.
        let locked = unsafe {
            let locked = (self.is_locked)(collection);
            (self.object_unref)(collection);
            locked
        };
        if locked != 0 {
            return Err(VaultError::Locked);
        }
        Ok(())
    }

    fn finish(&self, error: *mut GError, fallback: VaultError) -> Result<(), VaultError> {
        if error.is_null() {
            return Ok(());
        }
        // SAFETY: non-null GError output is owned by the caller. Never read or
        // log the native message, which could contain provider or vault details.
        let locked = unsafe {
            let locked = (*error).domain == (self.error_domain)() && (*error).code == 2;
            (self.free_error)(error);
            locked
        };
        Err(if locked { VaultError::Locked } else { fallback })
    }
}

struct Entry {
    api: &'static Api,
    schema: Object,
    id: std::ffi::CString,
}

impl Entry {
    fn new(id: &str) -> Result<Self, VaultError> {
        let api = Api::get()?;
        api.ensure_unlocked()?;
        let id = std::ffi::CString::new(id).map_err(|_| VaultError::InvalidId)?;
        // SAFETY: SECRET_SCHEMA_NONE, followed by one string attribute and sentinel.
        let schema = unsafe {
            (api.schema_new)(
                c"com.tazmenworld.BunnyAndSize.Connector".as_ptr(),
                0,
                c"source-id".as_ptr(),
                0 as c_int,
                null::<c_char>(),
            )
        };
        if schema.is_null() {
            return Err(VaultError::Failed);
        }
        Ok(Self { api, schema, id })
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: this entry owns the schema created by secret_schema_new.
        unsafe { (self.api.schema_unref)(self.schema) }
    }
}

pub(super) fn put(id: &str, secret: &str) -> Result<(), VaultError> {
    let entry = Entry::new(id)?;
    let mut password = Vec::with_capacity(secret.len() + 1);
    password.extend_from_slice(secret.as_bytes());
    password.push(0);
    let mut error = null_mut();
    // SAFETY: the secret input is validated and NUL-terminated; all borrowed
    // pointers outlive the synchronous call. The attribute list ends with NULL.
    let stored = unsafe {
        (entry.api.password_store)(
            entry.schema,
            c"default".as_ptr(),
            c"Bunny and Size storage connector".as_ptr(),
            password.as_ptr().cast(),
            null_mut(),
            &mut error,
            c"source-id".as_ptr(),
            entry.id.as_ptr(),
            null::<c_char>(),
        )
    };
    wipe(&mut password);
    entry.api.finish(error, VaultError::Failed)?;
    if stored == 0 {
        return Err(VaultError::Failed);
    }
    Ok(())
}

pub(super) fn get(id: &str) -> Result<Option<StoredSecret>, VaultError> {
    let entry = Entry::new(id)?;
    let mut error = null_mut();
    // SAFETY: all pointers outlive this call. Attributes are terminated with NULL.
    let password = unsafe {
        (entry.api.password_lookup)(
            entry.schema,
            null_mut(),
            &mut error,
            c"source-id".as_ptr(),
            entry.id.as_ptr(),
            null::<c_char>(),
        )
    };
    entry.api.finish(error, VaultError::Failed)?;
    if password.is_null() {
        return Ok(None);
    }
    // SAFETY: libsecret returns an owned NUL-terminated password, which
    // secret_password_free releases and wipes after creating the Rust owner.
    let secret = unsafe {
        let result = CStr::from_ptr(password)
            .to_str()
            .map_err(|_| VaultError::InvalidSecret)
            .and_then(StoredSecret::new);
        (entry.api.password_free)(password);
        result
    };
    secret.map(Some)
}

pub(super) fn remove(id: &str) -> Result<(), VaultError> {
    let entry = Entry::new(id)?;
    let mut error = null_mut();
    // SAFETY: all pointers outlive this call. Attributes are terminated with NULL.
    // A false return without a GError means no matching credential remains.
    unsafe {
        (entry.api.password_clear)(
            entry.schema,
            null_mut(),
            &mut error,
            c"source-id".as_ptr(),
            entry.id.as_ptr(),
            null::<c_char>(),
        );
    }
    entry.api.finish(error, VaultError::Failed)
}
