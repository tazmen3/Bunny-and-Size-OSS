//! Access only Android sources selected with the system document picker.

use jni::errors::{Error as JniError, Result as JniResult};
use jni::objects::{GlobalRef, JFloatArray, JObject, JString, JValue, JValueOwned};
use jni::{JNIEnv, JavaVM};
use serde::{Deserialize, Serialize};
use slint::android::AndroidApp;
use std::fmt;
use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Selection {
    pub tree_uri: String,
    pub document_id: String,
    pub title: String,
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
pub(crate) struct Volume {
    pub id: String,
    pub title: String,
    pub primary: bool,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
}

pub(crate) enum TreeChoice {
    Selected(Selection),
    Cancelled,
}

pub(crate) struct ReportTarget {
    token: i64,
}

pub(crate) enum ReportChoice {
    Selected(ReportTarget),
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SafeInsets {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Document {
    pub id: String,
    pub title: String,
    pub is_directory: bool,
    pub bytes: Option<u64>,
    pub modified_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlatformError {
    Denied,
    Cancelled,
    Unavailable,
    Bridge,
    Malformed,
}

impl PlatformError {
    pub fn is_denied(self) -> bool {
        self == Self::Denied
    }

    pub fn is_recoverable(self) -> bool {
        matches!(self, Self::Denied | Self::Unavailable)
    }
}

impl std::error::Error for PlatformError {}

impl PlatformError {
    /// The message in English and in French, for the tablet status line.
    pub fn messages(self) -> (&'static str, &'static str) {
        match self {
            Self::Denied => (
                "Android denied access to the selected source.",
                "Android a refusé l’accès à la source choisie.",
            ),
            Self::Cancelled => (
                "The Android operation was cancelled.",
                "L’opération Android a été annulée.",
            ),
            Self::Unavailable => (
                "The Android storage provider did not return a complete result: the folder may have been moved, deleted or disconnected.",
                "Le fournisseur de stockage Android n’a pas renvoyé de résultat complet : le dossier a peut-être été déplacé, supprimé ou déconnecté.",
            ),
            Self::Bridge => (
                "The Android storage service could not be contacted.",
                "Le service de stockage Android n’a pas pu être joint.",
            ),
            Self::Malformed => (
                "The Android storage provider returned invalid information.",
                "Le fournisseur de stockage Android a renvoyé des informations invalides.",
            ),
        }
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.messages().0)
    }
}

impl From<JniError> for PlatformError {
    fn from(_: JniError) -> Self {
        Self::Bridge
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PickerMessage {
    Selected {
        #[serde(flatten)]
        selection: Selection,
    },
    Cancelled,
    Denied,
    Unavailable,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ReportMessage {
    Selected { token: i64 },
    Cancelled,
    Denied,
    Unavailable,
}

#[derive(Clone)]
pub(crate) struct Bridge {
    vm: Arc<JavaVM>,
    activity: GlobalRef,
    data_dir: Option<PathBuf>,
}

impl Bridge {
    pub fn new(app: &AndroidApp) -> Result<Self, PlatformError> {
        // Android owns the VM and keeps it alive for this application process.
        let vm = Arc::new(unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }?);
        let activity = {
            let env = vm.attach_current_thread()?;
            let raw = env.get_raw();
            // `activity_as_ptr` borrows the runtime's global reference. Make our own local
            // reference before wrapping it as a 0.21 JObject, then retain it across threads.
            let new_local_ref = unsafe { (**raw).NewLocalRef }.ok_or(PlatformError::Bridge)?;
            let local = unsafe { new_local_ref(raw, app.activity_as_ptr().cast()) };
            if local.is_null() {
                let _ = env.exception_clear();
                return Err(PlatformError::Bridge);
            }
            // `NewLocalRef` gave this thread its own reference, valid in the current frame.
            let local = env.auto_local(unsafe { JObject::from_raw(local) });
            let retained = env.new_global_ref(local.as_ref())?;
            if retained.as_obj().is_null() {
                let _ = env.exception_clear();
                return Err(PlatformError::Bridge);
            }
            retained
        };
        Ok(Self {
            vm,
            activity,
            data_dir: app.internal_data_path(),
        })
    }

    pub fn data_dir(&self) -> Result<PathBuf, PlatformError> {
        self.data_dir.clone().ok_or(PlatformError::Unavailable)
    }

    pub fn insets(&self) -> Result<SafeInsets, PlatformError> {
        let values = self.with_env(|env| {
            let array = JFloatArray::from(
                env.call_method(self.activity.as_obj(), "bunnySafeInsets", "()[F", &[])?
                    .l()?,
            );
            if array.is_null() || env.get_array_length(&array)? != 4 {
                return Ok(None);
            }
            let mut insets = [0.0; 4];
            env.get_float_array_region(&array, 0, &mut insets)?;
            Ok(Some(insets))
        })?;
        let values = values.ok_or(PlatformError::Malformed)?;
        if values.iter().any(|side| !side.is_finite() || *side < 0.0) {
            return Err(PlatformError::Malformed);
        }
        let [left, top, right, bottom] = values;
        Ok(SafeInsets {
            left,
            top,
            right,
            bottom,
        })
    }

    pub fn set_dark_bars(&self, dark: bool) -> Result<(), PlatformError> {
        self.with_env(|env| {
            env.call_method(
                self.activity.as_obj(),
                "setBunnyDarkBars",
                "(Z)V",
                &[JValue::Bool(u8::from(dark))],
            )?;
            Ok(())
        })
    }

    pub fn volumes(&self) -> Result<Vec<Volume>, PlatformError> {
        let json = self
            .with_env(|env| {
                let result = env.call_method(
                    self.activity.as_obj(),
                    "bunnyStorageVolumes",
                    "()Ljava/lang/String;",
                    &[],
                )?;
                java_string(env, result)
            })?
            .ok_or(PlatformError::Malformed)?;
        serde_json::from_str(&json).map_err(|_| PlatformError::Malformed)
    }

    pub fn volume_for_tree(&self, source: &Selection) -> Result<Option<String>, PlatformError> {
        self.with_env(|env| {
            let tree = env.new_string(&source.tree_uri)?;
            let result = env.call_method(
                self.activity.as_obj(),
                "bunnyVolumeForTree",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(tree.as_ref())],
            )?;
            java_string(env, result)
        })
    }

    pub fn has_tree_permission(&self, source: &Selection) -> Result<bool, PlatformError> {
        self.with_env(|env| {
            let tree = env.new_string(&source.tree_uri)?;
            env.call_method(
                self.activity.as_obj(),
                "bunnyHasTreePermission",
                "(Ljava/lang/String;)Z",
                &[JValue::Object(tree.as_ref())],
            )?
            .z()
        })
    }

    pub fn request_tree(&self, volume: Option<&str>) -> Result<(), PlatformError> {
        self.with_env(|env| {
            let volume = env.new_string(volume.unwrap_or_default())?;
            env.call_method(
                self.activity.as_obj(),
                "requestBunnyTree",
                "(Ljava/lang/String;)V",
                &[JValue::Object(volume.as_ref())],
            )?;
            Ok(())
        })
    }

    pub fn poll_tree(&self) -> Result<Option<TreeChoice>, PlatformError> {
        match self.picker_message("takeBunnyTreeResult")? {
            None => Ok(None),
            Some(PickerMessage::Selected { selection }) => {
                Ok(Some(TreeChoice::Selected(selection)))
            }
            Some(PickerMessage::Cancelled) => Ok(Some(TreeChoice::Cancelled)),
            Some(PickerMessage::Denied) => Err(PlatformError::Denied),
            Some(PickerMessage::Unavailable) => Err(PlatformError::Unavailable),
        }
    }

    pub fn request_report(&self, suggested_name: &str) -> Result<(), PlatformError> {
        if suggested_name.is_empty()
            || suggested_name
                .chars()
                .any(|character| character.is_control() || matches!(character, '/' | '\\'))
        {
            return Err(PlatformError::Malformed);
        }
        self.with_env(|env| {
            let name = env.new_string(suggested_name)?;
            env.call_method(
                self.activity.as_obj(),
                "requestBunnyReport",
                "(Ljava/lang/String;)V",
                &[JValue::Object(name.as_ref())],
            )?;
            Ok(())
        })
    }

    pub fn poll_report(&self) -> Result<Option<ReportChoice>, PlatformError> {
        match self.picker_message("takeBunnyReportResult")? {
            None => Ok(None),
            Some(ReportMessage::Selected { token }) if token > 0 => {
                Ok(Some(ReportChoice::Selected(ReportTarget { token })))
            }
            Some(ReportMessage::Selected { .. }) => Err(PlatformError::Malformed),
            Some(ReportMessage::Cancelled) => Ok(Some(ReportChoice::Cancelled)),
            Some(ReportMessage::Denied) => Err(PlatformError::Denied),
            Some(ReportMessage::Unavailable) => Err(PlatformError::Unavailable),
        }
    }

    pub fn open_report(&self, report: &ReportTarget) -> Result<File, PlatformError> {
        let fd = self.with_env(|env| {
            env.call_method(
                self.activity.as_obj(),
                "openBunnyReport",
                "(J)I",
                &[JValue::Long(report.token)],
            )?
            .i()
        })?;
        take_file_descriptor(fd)
    }

    pub fn visit_children(
        &self,
        tree: &Selection,
        parent_id: &str,
        mut visitor: impl FnMut(&[Document]) -> bool,
    ) -> Result<(), PlatformError> {
        // Keep the worker attached across pages. Each individual call still has a
        // local frame so temporary Java references are released before the next page.
        let _attached = self.vm.attach_current_thread()?;
        let handle = self.call_with_document(
            tree,
            parent_id,
            "openBunnyChildren",
            "(Ljava/lang/String;Ljava/lang/String;)J",
            |_, value| value.j(),
        )?;
        if handle <= 0 {
            return Err(PlatformError::Malformed);
        }
        let cursor = ChildCursor {
            bridge: self,
            handle,
        };
        loop {
            let batch = cursor.next()?;
            if batch.is_empty() {
                return Ok(());
            }
            if !visitor(&batch) {
                return Err(PlatformError::Cancelled);
            }
        }
    }

    pub fn document(&self, tree: &Selection, id: &str) -> Result<Document, PlatformError> {
        let payload = self.call_with_document(
            tree,
            id,
            "queryBunnyDocument",
            "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            java_string,
        )?;
        decode(payload)
    }

    pub fn open_content(&self, tree: &Selection, id: &str) -> Result<File, PlatformError> {
        let fd = self.call_with_document(
            tree,
            id,
            "openBunnyContent",
            "(Ljava/lang/String;Ljava/lang/String;)I",
            |_, value| value.i(),
        )?;
        take_file_descriptor(fd)
    }

    pub fn cancel_operations(&self) -> Result<(), PlatformError> {
        self.with_env(|env| {
            env.call_method(self.activity.as_obj(), "cancelBunnyOperations", "()V", &[])?;
            Ok(())
        })
    }

    fn picker_message<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
    ) -> Result<Option<T>, PlatformError> {
        let payload = self.with_env(|env| {
            let result =
                env.call_method(self.activity.as_obj(), method, "()Ljava/lang/String;", &[])?;
            java_string(env, result)
        })?;
        payload
            .map(|payload| serde_json::from_str(&payload).map_err(|_| PlatformError::Malformed))
            .transpose()
    }

    fn call_with_document<T>(
        &self,
        tree: &Selection,
        id: &str,
        method: &str,
        signature: &str,
        convert: impl for<'local> FnOnce(&mut JNIEnv<'local>, JValueOwned<'local>) -> JniResult<T>,
    ) -> Result<T, PlatformError> {
        self.with_env(|env| {
            let uri = env.new_string(&tree.tree_uri)?;
            let id = env.new_string(id)?;
            let args = [JValue::Object(uri.as_ref()), JValue::Object(id.as_ref())];
            let result = env.call_method(self.activity.as_obj(), method, signature, &args)?;
            convert(env, result)
        })
    }

    fn with_env<T>(
        &self,
        call: impl FnOnce(&mut JNIEnv<'_>) -> JniResult<T>,
    ) -> Result<T, PlatformError> {
        let mut env = self.vm.attach_current_thread()?;
        env.with_local_frame(16, |env| {
            call(env).map_err(|error| translate_exception(env, error))
        })
    }
}

fn take_file_descriptor(fd: i32) -> Result<File, PlatformError> {
    if fd < 0 {
        return Err(PlatformError::Unavailable);
    }
    // Both open methods detach the descriptor in Java and transfer exclusive ownership.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

struct ChildCursor<'bridge> {
    bridge: &'bridge Bridge,
    handle: i64,
}

impl ChildCursor<'_> {
    fn next(&self) -> Result<Vec<Document>, PlatformError> {
        let payload = self.bridge.with_env(|env| {
            let result = env.call_method(
                self.bridge.activity.as_obj(),
                "nextBunnyChildren",
                "(J)Ljava/lang/String;",
                &[JValue::Long(self.handle)],
            )?;
            java_string(env, result)
        })?;
        decode(payload)
    }
}

impl Drop for ChildCursor<'_> {
    fn drop(&mut self) {
        let _ = self.bridge.with_env(|env| {
            env.call_method(
                self.bridge.activity.as_obj(),
                "closeBunnyChildren",
                "(J)V",
                &[JValue::Long(self.handle)],
            )?;
            Ok(())
        });
    }
}

fn java_string<'local>(
    env: &mut JNIEnv<'local>,
    value: JValueOwned<'local>,
) -> JniResult<Option<String>> {
    let value = value.l()?;
    if value.is_null() {
        return Ok(None);
    }
    let value = JString::from(value);
    Ok(Some(env.get_string(&value)?.into()))
}

fn decode<T: serde::de::DeserializeOwned>(payload: Option<String>) -> Result<T, PlatformError> {
    let payload = payload.ok_or(PlatformError::Malformed)?;
    serde_json::from_str(&payload).map_err(|_| PlatformError::Malformed)
}

fn translate_exception(env: &mut JNIEnv<'_>, error: JniError) -> PlatformError {
    if !matches!(error, JniError::JavaException) {
        return PlatformError::Bridge;
    }
    let throwable = env.exception_occurred();
    let _ = env.exception_clear();
    let Ok(throwable) = throwable else {
        return PlatformError::Bridge;
    };
    if throwable.is_null() {
        return PlatformError::Bridge;
    }

    // Keep provider diagnostics and document identifiers out of application logs.
    let classes = [
        ("java/lang/SecurityException", PlatformError::Denied),
        (
            "android/os/OperationCanceledException",
            PlatformError::Cancelled,
        ),
        ("java/io/IOException", PlatformError::Unavailable),
        (
            "java/lang/IllegalArgumentException",
            PlatformError::Unavailable,
        ),
        (
            "java/lang/IllegalStateException",
            PlatformError::Unavailable,
        ),
        ("android/database/SQLException", PlatformError::Unavailable),
        ("android/os/ParcelableException", PlatformError::Unavailable),
    ];
    for (class, translated) in classes {
        match env.is_instance_of(&throwable, class) {
            Ok(true) => return translated,
            Ok(false) => (),
            Err(_) => {
                let _ = env.exception_clear();
            }
        }
    }
    PlatformError::Bridge
}
