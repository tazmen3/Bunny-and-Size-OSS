//! Windows Portable Devices metadata. A connection and its COM apartment live
//! on the caller's worker thread. A marshaled control reference can cancel
//! pending I/O on this connection only. WPD object IDs are session-local.

use super::{Capabilities, Page, RemoteEntry, RemoteError, RemoteKind, RemoteSource};
use crate::CancellationToken;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{marker::PhantomData, ptr, rc::Rc, sync::mpsc, thread, time::Duration};
use windows::{
    Win32::{
        Devices::PortableDevices::*,
        Foundation::{GENERIC_READ, PROPERTYKEY, S_FALSE},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
    },
    core::{AgileReference, GUID, PCWSTR, PWSTR, w},
};

/// Local sentinel for the WPD device object, distinct from all encoded object IDs.
pub const ROOT_FOLDER: &str = "";
const BATCH: usize = 32;
const MAX_ID_UNITS: usize = 12_288; // 32 KiB after encoding, the inventory's key limit.

#[derive(Clone, PartialEq, Eq)]
pub struct WpdDevice {
    pub id: String,
    pub name: String,
}

fn remote_error(error: windows::core::Error) -> RemoteError {
    match error.code().0 as u32 {
        0x8007_0005 => RemoteError::AccessDenied,
        0x8007_0002 | 0x8007_0003 | 0x8007_0490 => RemoteError::NotFound,
        0x8007_04C7 => RemoteError::Cancelled,
        _ => RemoteError::Unavailable,
    }
}

// Keep UTF-16 code units, including unpaired surrogates, distinct in SQLite.
fn encode_id(units: &[u16]) -> Result<String, RemoteError> {
    if units.is_empty() || units.len() > MAX_ID_UNITS || units.contains(&0) {
        return Err(RemoteError::InvalidResponse);
    }
    let bytes: Vec<_> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn decode_id(id: &str) -> Result<Vec<u16>, RemoteError> {
    if id.is_empty() || id.len() > 32768 {
        return Err(RemoteError::InvalidResponse);
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(id)
        .map_err(|_| RemoteError::InvalidResponse)?;
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(RemoteError::InvalidResponse);
    }
    let mut units: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
    if units.contains(&0) {
        return Err(RemoteError::InvalidResponse);
    }
    units.push(0);
    Ok(units)
}

struct Apartment(PhantomData<Rc<()>>);

impl Apartment {
    fn new() -> Result<Self, RemoteError> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(remote_error)?;
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

// WPD returns individually allocated, NUL-terminated strings. Reclaim every
// populated slot even if an HRESULT, count check or later conversion fails.
struct Strings(Vec<PWSTR>);

impl Drop for Strings {
    fn drop(&mut self) {
        for value in self.0.iter().filter(|value| !value.is_null()) {
            unsafe { CoTaskMemFree(Some(value.0.cast())) };
        }
    }
}

fn check_cancel(token: &CancellationToken) -> Result<(), RemoteError> {
    if token.is_cancelled() {
        Err(RemoteError::Cancelled)
    } else {
        Ok(())
    }
}

pub fn devices_cancellable(cancel: &CancellationToken) -> Result<Vec<WpdDevice>, RemoteError> {
    check_cancel(cancel)?;
    let result = discover(cancel);
    check_cancel(cancel)?;
    result
}

fn discover(cancel: &CancellationToken) -> Result<Vec<WpdDevice>, RemoteError> {
    let _apartment = Apartment::new()?;
    let manager: IPortableDeviceManager =
        unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER) }
            .map_err(remote_error)?;
    let mut count = 0;
    unsafe { manager.GetDevices(ptr::null_mut(), &mut count) }.map_err(remote_error)?;
    check_cancel(cancel)?;
    if count > 4096 {
        return Err(RemoteError::InvalidResponse);
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut ids = Strings(vec![PWSTR::null(); count as usize]);
    unsafe { manager.GetDevices(ids.0.as_mut_ptr(), &mut count) }.map_err(remote_error)?;
    let filled = ids
        .0
        .get(..count as usize)
        .ok_or(RemoteError::InvalidResponse)?;
    filled
        .iter()
        .enumerate()
        .map(|(index, id)| {
            check_cancel(cancel)?;
            if id.is_null() {
                return Err(RemoteError::InvalidResponse);
            }
            let name = friendly_name(&manager, PCWSTR(id.0))
                .unwrap_or_else(|| format!("WPD {}", index + 1));
            Ok(WpdDevice {
                id: encode_id(unsafe { id.as_wide() })?,
                name,
            })
        })
        .collect()
}

fn friendly_name(manager: &IPortableDeviceManager, id: PCWSTR) -> Option<String> {
    let mut size = 0;
    unsafe { manager.GetDeviceFriendlyName(id, PWSTR::null(), &mut size) }.ok()?;
    if !(1..=32768).contains(&size) {
        return None;
    }
    let mut buffer = vec![0u16; size as usize];
    unsafe { manager.GetDeviceFriendlyName(id, PWSTR(buffer.as_mut_ptr()), &mut size) }.ok()?;
    let end = buffer.iter().position(|&unit| unit == 0)?;
    (end > 0).then(|| String::from_utf16_lossy(&buffer[..end]))
}

struct Continuation {
    folder: String,
    cursor: String,
    enumeration: IEnumPortableDeviceObjectIDs,
    seen_storage: bool,
}

struct CancelWatch {
    stop: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl CancelWatch {
    fn start(device: &IPortableDevice, cancel: CancellationToken) -> Result<Self, RemoteError> {
        let agile = AgileReference::new(device).map_err(remote_error)?;
        let (ready, initialized) = mpsc::sync_channel(0);
        let (stop, finished) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("wpd-cancel".into())
            .spawn(move || {
                let Ok(_apartment) = Apartment::new() else {
                    return;
                };
                let device = agile.resolve();
                drop(agile);
                let Ok(device) = device else { return };
                if ready.send(()).is_err() {
                    return;
                }
                // Repeat on cancellation to close the race between a token check
                // and the next driver call starting. Drop wakes this wait directly.
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    finished.recv_timeout(Duration::from_millis(100))
                {
                    if cancel.is_cancelled() {
                        let _ = unsafe { device.Cancel() };
                    }
                }
            })
            .map_err(|_| RemoteError::Unavailable)?;
        let watch = Self {
            stop,
            thread: Some(thread),
        };
        initialized.recv().map_err(|_| RemoteError::Unavailable)?;
        Ok(watch)
    }
}

impl Drop for CancelWatch {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub struct WpdSource {
    _watch: CancelWatch,
    continuation: Option<Continuation>,
    keys: IPortableDeviceKeyCollection,
    properties: IPortableDeviceProperties,
    content: IPortableDeviceContent,
    _device: IPortableDevice,
    cancel: CancellationToken,
    sequence: u64,
    // Rust drops fields in declaration order. Release all COM objects first.
    _apartment: Apartment,
}

impl WpdSource {
    pub fn open_cancellable(id: &str, cancel: CancellationToken) -> Result<Self, RemoteError> {
        check_cancel(&cancel)?;
        let result = Self::open_device(id, cancel.clone());
        check_cancel(&cancel)?;
        result
    }

    fn open_device(id: &str, cancel: CancellationToken) -> Result<Self, RemoteError> {
        let id = decode_id(id)?;
        let apartment = Apartment::new()?;
        let client = read_only_client()?;
        let device: IPortableDevice =
            unsafe { CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER) }
                .map_err(remote_error)?;
        let watch = CancelWatch::start(&device, cancel.clone())?;
        check_cancel(&cancel)?;
        unsafe {
            device
                .Open(PCWSTR(id.as_ptr()), &client)
                .map_err(remote_error)?;
        }
        let content = unsafe { device.Content() }.map_err(remote_error)?;
        let properties = unsafe { content.Properties() }.map_err(remote_error)?;
        let keys: IPortableDeviceKeyCollection =
            unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }
                .map_err(remote_error)?;
        for key in [
            &WPD_OBJECT_PARENT_ID,
            &WPD_OBJECT_NAME,
            &WPD_OBJECT_ORIGINAL_FILE_NAME,
            &WPD_OBJECT_SIZE,
            &WPD_OBJECT_CONTENT_TYPE,
            &WPD_FUNCTIONAL_OBJECT_CATEGORY,
        ] {
            unsafe { keys.Add(key) }.map_err(remote_error)?;
        }
        Ok(Self {
            _watch: watch,
            continuation: None,
            keys,
            properties,
            content,
            _device: device,
            cancel,
            sequence: 0,
            _apartment: apartment,
        })
    }

    fn describe(
        &self,
        object: PCWSTR,
        parent: &[u16],
        root: bool,
    ) -> Result<Option<RemoteEntry>, RemoteError> {
        let units = unsafe { object.as_wide() };
        let id = encode_id(units)?;
        if units == unsafe { WPD_DEVICE_OBJECT_ID.as_wide() } {
            return Err(RemoteError::InvalidResponse);
        }
        let mut entry = RemoteEntry {
            id,
            name: String::from_utf16_lossy(units),
            kind: RemoteKind::Unavailable,
        };
        let values = match unsafe { self.properties.GetValues(object, &self.keys) } {
            Ok(values) => values,
            Err(error) => {
                return match remote_error(error) {
                    RemoteError::AccessDenied | RemoteError::NotFound => Ok(Some(entry)),
                    error => Err(error),
                };
            }
        };
        Ok(describe_values(&values, &mut entry, parent, root).then_some(entry))
    }
}

fn read_only_client() -> Result<IPortableDeviceValues, RemoteError> {
    let client: IPortableDeviceValues =
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
            .map_err(remote_error)?;
    unsafe {
        client
            .SetStringValue(&WPD_CLIENT_NAME, w!("Bunny and Size"))
            .map_err(remote_error)?;
        // WPD defaults to read/write if this property is omitted.
        client
            .SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, GENERIC_READ.0)
            .map_err(remote_error)?;
        // Let the local driver apply the calling user's access checks.
        client
            .SetUnsignedIntegerValue(
                &WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE,
                windows_sys::Win32::Storage::FileSystem::SECURITY_IMPERSONATION,
            )
            .map_err(remote_error)?;
    }
    Ok(client)
}

fn describe_values(
    values: &IPortableDeviceValues,
    entry: &mut RemoteEntry,
    parent: &[u16],
    root: bool,
) -> bool {
    if property_string(values, &WPD_OBJECT_PARENT_ID).as_deref() != Some(parent) {
        return true;
    }
    if let Some(name) = property_string(values, &WPD_OBJECT_ORIGINAL_FILE_NAME)
        .filter(|value| !value.is_empty())
        .or_else(|| property_string(values, &WPD_OBJECT_NAME).filter(|value| !value.is_empty()))
    {
        entry.name = String::from_utf16_lossy(&name);
    }
    let content_type = unsafe { values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE) }.ok();
    let category = if content_type == Some(WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT) {
        unsafe { values.GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY) }.ok()
    } else {
        None
    };
    let size = || unsafe { values.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE) }.ok();
    let Some(kind) = classify(root, content_type, category, size) else {
        return false;
    };
    entry.kind = kind;
    true
}

fn property_string(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<Vec<u16>> {
    let value = unsafe { values.GetStringValue(key) }.ok()?;
    let _owner = Strings(vec![value]);
    if value.is_null() {
        return None;
    }
    let units = unsafe { value.as_wide() };
    (units.len() <= 32768).then(|| units.to_vec())
}

fn classify(
    root: bool,
    content: Option<GUID>,
    category: Option<GUID>,
    size: impl FnOnce() -> Option<u64>,
) -> Option<RemoteKind> {
    match content {
        Some(WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT) => match category {
            Some(WPD_FUNCTIONAL_CATEGORY_STORAGE) => Some(RemoteKind::Directory),
            Some(_) => None, // Other WPD services (e.g. contacts) are outside storage scope.
            None => Some(RemoteKind::Unavailable),
        },
        _ if root => Some(RemoteKind::Unavailable),
        Some(WPD_CONTENT_TYPE_FOLDER) => Some(RemoteKind::Directory),
        Some(
            WPD_CONTENT_TYPE_GENERIC_FILE
            | WPD_CONTENT_TYPE_IMAGE
            | WPD_CONTENT_TYPE_AUDIO
            | WPD_CONTENT_TYPE_VIDEO
            | WPD_CONTENT_TYPE_DOCUMENT
            | WPD_CONTENT_TYPE_PROGRAM,
        ) => Some(RemoteKind::File {
            logical_bytes: size(),
        }),
        // E.g. section, album, vendor-specific or unspecified objects do not
        // establish that an independent physical file exists.
        _ => Some(RemoteKind::Unavailable),
    }
}

impl RemoteSource for WpdSource {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            logical_sizes: true,
        }
    }

    fn list(&mut self, folder: &str, cursor: Option<&str>) -> Result<Page, RemoteError> {
        check_cancel(&self.cancel)?;
        let result = self.list_page(folder, cursor);
        check_cancel(&self.cancel)?;
        result
    }
}

impl WpdSource {
    fn list_page(&mut self, folder: &str, cursor: Option<&str>) -> Result<Page, RemoteError> {
        let root = folder == ROOT_FOLDER;
        let parent = if root {
            unsafe { WPD_DEVICE_OBJECT_ID.as_wide() }
                .iter()
                .copied()
                .chain([0])
                .collect()
        } else {
            decode_id(folder)?
        };
        let (enumeration, mut seen_storage) = match cursor {
            None => {
                self.continuation = None;
                let enumeration =
                    unsafe { self.content.EnumObjects(0, PCWSTR(parent.as_ptr()), None) }
                        .map_err(remote_error)?;
                (enumeration, false)
            }
            Some(token) => {
                let active = self
                    .continuation
                    .take()
                    .filter(|active| active.folder == folder && active.cursor == token)
                    .ok_or(RemoteError::InvalidResponse)?;
                (active.enumeration, active.seen_storage)
            }
        };
        let mut ids = Strings(vec![PWSTR::null(); BATCH]);
        let mut count = 0;
        let result = unsafe { enumeration.Next(&mut ids.0, &mut count) };
        result.ok().map_err(remote_error)?;
        let filled = ids
            .0
            .get(..count as usize)
            .ok_or(RemoteError::InvalidResponse)?;
        let mut entries = Vec::with_capacity(filled.len());
        for id in filled {
            check_cancel(&self.cancel)?;
            if id.is_null() {
                return Err(RemoteError::InvalidResponse);
            }
            if let Some(entry) = self.describe(PCWSTR(id.0), &parent[..parent.len() - 1], root)? {
                seen_storage |= entry.kind == RemoteKind::Directory;
                entries.push(entry);
            }
        }
        let next = if result == S_FALSE || filled.is_empty() {
            // A locked phone can enumerate successfully yet expose no storage.
            if root && !seen_storage {
                return Err(RemoteError::Unavailable);
            }
            None
        } else {
            self.sequence = self
                .sequence
                .checked_add(1)
                .ok_or(RemoteError::InvalidResponse)?;
            let token = self.sequence.to_string();
            self.continuation = Some(Continuation {
                folder: folder.into(),
                cursor: token.clone(),
                enumeration,
                seen_storage,
            });
            Some(token)
        };
        Ok(Page { entries, next })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_discovery_and_open_skip_native_access() {
        let token = CancellationToken::default();
        token.cancel();
        assert!(matches!(
            devices_cancellable(&token),
            Err(RemoteError::Cancelled)
        ));
        assert!(matches!(
            WpdSource::open_cancellable("invalid", token),
            Err(RemoteError::Cancelled)
        ));
    }

    #[test]
    fn opaque_ids_round_trip_non_unicode_and_path_like_spellings() {
        let mut units: Vec<_> = "a//../B:%2f".encode_utf16().collect();
        units.push(0xd800);
        let encoded = encode_id(&units).unwrap();
        units.push(0);
        assert_eq!(decode_id(&encoded).unwrap(), units);
        assert!(encode_id(&[]).is_err());
        assert!(encode_id(&[65, 0, 66]).is_err());
        assert!(decode_id("AAA").is_err()); // Embedded UTF-16 NUL.
        assert!(decode_id("YQ").is_err()); // Incomplete UTF-16 unit.
        assert!(decode_id("a/../b").is_err());
        assert!(decode_id(&"A".repeat(32769)).is_err());
    }

    #[test]
    fn storage_only_root_unknown_type_and_missing_size() {
        let classify = |root, content, category| classify(root, content, category, || None);
        let storage = Some(WPD_FUNCTIONAL_CATEGORY_STORAGE);
        let function = Some(WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT);
        assert_eq!(
            classify(true, function, storage),
            Some(RemoteKind::Directory)
        );
        assert_eq!(
            classify(
                true,
                function,
                Some(WPD_FUNCTIONAL_CATEGORY_RENDERING_INFORMATION)
            ),
            None
        );
        assert_eq!(
            classify(true, function, None),
            Some(RemoteKind::Unavailable)
        );
        assert_eq!(
            classify(true, Some(WPD_CONTENT_TYPE_FOLDER), None),
            Some(RemoteKind::Unavailable)
        );
        assert_eq!(
            classify(false, Some(WPD_CONTENT_TYPE_UNSPECIFIED), None),
            Some(RemoteKind::Unavailable)
        );
        assert_eq!(
            classify(false, Some(WPD_CONTENT_TYPE_SECTION), None),
            Some(RemoteKind::Unavailable)
        );
        assert_eq!(classify(false, None, None), Some(RemoteKind::Unavailable));
        assert_eq!(
            classify(false, Some(WPD_CONTENT_TYPE_FOLDER), None),
            Some(RemoteKind::Directory)
        );
        assert_eq!(
            classify(false, Some(WPD_CONTENT_TYPE_GENERIC_FILE), None),
            Some(RemoteKind::File {
                logical_bytes: None
            })
        );
    }

    #[test]
    fn native_wpd_properties_verify_parent_name_size_and_access_mask() {
        let _apartment = Apartment::new().unwrap();
        let values = read_only_client().unwrap();
        unsafe {
            assert_eq!(
                values
                    .GetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS)
                    .unwrap(),
                GENERIC_READ.0
            );
            values
                .SetStringValue(&WPD_OBJECT_PARENT_ID, w!("P/../x"))
                .unwrap();
            values
                .SetStringValue(&WPD_OBJECT_NAME, w!("internal"))
                .unwrap();
            values
                .SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, w!("été.jpg"))
                .unwrap();
            values
                .SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_IMAGE)
                .unwrap();
        }
        let mut entry = RemoteEntry {
            id: "token".into(),
            name: "fallback".into(),
            kind: RemoteKind::Unavailable,
        };
        assert!(describe_values(&values, &mut entry, &[65], false));
        assert_eq!(
            (entry.name.as_str(), entry.kind),
            ("fallback", RemoteKind::Unavailable)
        );
        let parent: Vec<_> = "P/../x".encode_utf16().collect();
        assert!(describe_values(&values, &mut entry, &parent, false));
        assert_eq!(
            (entry.name.as_str(), entry.kind),
            (
                "été.jpg",
                RemoteKind::File {
                    logical_bytes: None
                }
            )
        );
        unsafe {
            values
                .SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, 0)
                .unwrap();
        }
        assert!(describe_values(&values, &mut entry, &parent, false));
        assert_eq!(
            entry.kind,
            RemoteKind::File {
                logical_bytes: Some(0)
            }
        );
    }

    #[test]
    #[ignore = "hardware-dependent, explicit read-only device discovery"]
    fn discover_attached_devices() {
        let discovered = devices_cancellable(&CancellationToken::default()).unwrap();
        eprintln!("WPD devices discovered: {}", discovered.len());
        for device in discovered {
            assert!(!device.name.is_empty());
            assert!(decode_id(&device.id).is_ok());
        }
    }

    #[test]
    #[ignore = "requires BUNNY_WPD_TEST_DEVICE naming a selected WPD device"]
    fn selected_device_storage_root() {
        let name = std::env::var("BUNNY_WPD_TEST_DEVICE").unwrap();
        let matches: Vec<_> = devices_cancellable(&CancellationToken::default())
            .unwrap()
            .into_iter()
            .filter(|device| device.name == name)
            .collect();
        assert_eq!(matches.len(), 1);
        let cancel = CancellationToken::default();
        let mut source = WpdSource::open_cancellable(&matches[0].id, cancel.clone()).unwrap();
        let page = source.list(ROOT_FOLDER, None);
        if std::env::var("BUNNY_WPD_EXPECT_NO_STORAGE").as_deref() == Ok("1") {
            assert!(matches!(page, Err(RemoteError::Unavailable)));
        } else {
            let mut page = page.unwrap();
            loop {
                if page
                    .entries
                    .iter()
                    .any(|entry| entry.kind == RemoteKind::Directory)
                {
                    break;
                }
                let cursor = page.next.expect("the selected device exposes a storage");
                page = source.list(ROOT_FOLDER, Some(&cursor)).unwrap();
            }
        }
        assert!(matches!(
            source.list(ROOT_FOLDER, Some("bad cursor")),
            Err(RemoteError::InvalidResponse)
        ));
        cancel.cancel();
        assert!(matches!(
            source.list(ROOT_FOLDER, None),
            Err(RemoteError::Cancelled)
        ));
    }
}
