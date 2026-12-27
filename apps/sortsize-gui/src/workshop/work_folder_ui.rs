//! ADR 0094: working folder chosen in Saved measures, without restarting.
//! The choice is a desktop preference. `BUNNY_AND_SIZE_STORE_DIR` outranks it,
//! and each operation reads the value current when it starts.
use super::*;
use crate::WorkFolderCandidate;
use sortsize_store::inventory::placement::{self, Residue, Residues, WorkCapacity, WorkVerdict};

/// Default parent as the store resolves it, for comparison with chosen ones.
fn default_parent() -> Option<PathBuf> {
    #[cfg(test)]
    service::isolate_local_state();
    let parent = placement::default_parent().ok()?;
    Some(std::fs::canonicalize(&parent).unwrap_or(parent))
}

/// Free space, ceiling and verdict for one candidate parent.
pub(super) fn capacity_text(units: crate::units::Units, capacity: Option<WorkCapacity>) -> String {
    let Some(capacity) = capacity else {
        return tr!("Free space unavailable for this folder.").into();
    };
    let verdict = match capacity.verdict {
        WorkVerdict::Full => tr!("enough for the full working budget."),
        WorkVerdict::Reduced => {
            tr!("reduced working budget only: larger scans stop cleanly when it runs out.")
        }
        WorkVerdict::Insufficient => tr!("not enough for a scan or a save."),
    };
    tr_format!(
        "{} free. Bunny and Size uses at most {} here: {}",
        units.format(capacity.free),
        units.format(capacity.limit),
        verdict
    )
}

fn measure(parent: &Path) -> Option<WorkCapacity> {
    WorkCapacity::measure(parent, service::START_DISK_BYTES).ok()
}

/// R01 and an unavailable chosen folder: offer the choice next to Retry.
/// The prefixes are those of the localized messages shown in the error area.
pub(super) fn suggests_work_folder(errors: &str) -> bool {
    [
        tr!("Not enough free space for the working folder {}: {} free. To protect the remaining space, Bunny and Size uses at most {} for its working files, and this operation needs {}. Free up space on this volume, or choose a working folder on another volume."),
        tr!("The working folder is unavailable. Choose another working folder in Saved measures, or set BUNNY_AND_SIZE_STORE_DIR to an existing local folder and restart Bunny and Size."),
    ]
    .iter()
    .filter_map(|message| message.split("{}").next())
    .any(|prefix| prefix.len() > 8 && errors.contains(prefix))
}

/// Hand the preference to the worker threads: each operation reads it once.
#[cfg(not(test))]
fn publish(folder: &crate::display_preferences::WorkFolder) {
    service::set_work_parent(folder.parent.clone());
    service::set_earlier_work_parents(folder.previous.clone());
}

/// Tests run in parallel in one process: they observe the published value on
/// their own thread and never redirect the operations of other tests.
#[cfg(test)]
fn publish(folder: &crate::display_preferences::WorkFolder) {
    tests_support::PUBLISHED.with_borrow_mut(|published| *published = Some(folder.clone()));
}

/// `BUNNY_AND_SIZE_STORE_DIR`, or its per-thread substitute in tests: the
/// process environment is never changed.
fn forced_parent() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(forced) = tests_support::FORCED.with_borrow(Clone::clone) {
        return Some(forced);
    }
    placement::environment_parent()
}

thread_local! {
    /// R10: the leftovers last listed for the working folder, on the UI thread.
    static LISTED: std::cell::RefCell<Vec<Residue>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The same listing, or its refusal, to write its lines in another language.
    static SHOWN: std::cell::RefCell<Option<Result<Residues, String>>> =
        const { std::cell::RefCell::new(None) };
}

/// Total of the listed leftovers, "at least" when one size is a lower bound.
/// At exit, once the session is released. The window is already hidden.
pub(crate) fn finish_temporary_folders() {
    placement::wait_for_own_folders(std::time::Duration::from_secs(5));
}

fn residue_size(units: crate::units::Units, residues: &Residues) -> String {
    let (bytes, partial) = residues.bytes();
    if partial {
        tr_format!("at least {}", units.format(bytes))
    } else {
        units.format(bytes)
    }
}

/// Lines of the working folder panel and of the start notice.
fn residue_texts(units: crate::units::Units, result: &Result<Residues, String>) -> (String, bool, String) {
    match result {
        Ok(Residues::Busy) => (
            tr!("Another Bunny and Size window uses this working folder: leftovers of earlier sessions are not listed while it runs.").into(),
            false,
            String::new(),
        ),
        Ok(found) if found.items().is_empty() => {
            (tr!("No leftovers from earlier sessions.").into(), false, String::new())
        }
        // Empty temporary folders: still listed and removable, but "0 bytes"
        // read as an error and they deserve no start notice (R10).
        Ok(found) if found.bytes() == (0, false) => (
            tr_format!(
                "Empty temporary folders left by earlier sessions: {}. They take no space and are never reused.",
                found.items().len()
            ),
            true,
            String::new(),
        ),
        Ok(found) => {
            let size = residue_size(units, found);
            (
                tr_format!(
                    "Leftovers from earlier sessions: {} in temporary folders: {}. A forced stop left them; they are never reused.",
                    size,
                    found.items().len()
                ),
                true,
                tr_format!(
                    "The working folder holds leftovers from earlier sessions: {}. Nothing is deleted without your confirmation.",
                    size
                ),
            )
        }
        Err(error) => (
            tr_format!("Leftovers of earlier sessions could not be listed: {}", error),
            false,
            String::new(),
        ),
    }
}

/// The working folder current for a new operation, held by this process.
fn current_workspace(chosen: Option<&Path>) -> Result<placement::Workspace, String> {
    #[cfg(test)]
    service::isolate_local_state();
    let workspace = placement::Workspace::selected_with(chosen).map_err(|e| e.to_string())?;
    workspace.hold_activity().map_err(|e| e.to_string())?;
    Ok(workspace)
}

/// Lists the leftovers off the UI thread, then shows them.
fn refresh_residues(w: &SortSizeWindow, chosen: Option<PathBuf>, units: crate::units::Units, notice: bool) {
    let weak = w.as_weak();
    let job = move || {
        let result = current_workspace(chosen.as_deref()).and_then(|workspace| {
            workspace.residues().map_err(|e| e.to_string())
        });
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            show_residues(&w, units, &result, notice);
        });
    };
    if std::thread::Builder::new()
        .name("work-residues".into())
        .spawn(job)
        .is_err()
    {
        w.set_work_folder_residues(tr!("Leftovers of earlier sessions could not be listed.").into());
    }
}

fn show_residues(w: &SortSizeWindow, units: crate::units::Units, result: &Result<Residues, String>, notice: bool) {
    let (line, cleanable, start) = residue_texts(units, result);
    LISTED.with_borrow_mut(|listed| {
        *listed = result
            .as_ref()
            .map(|r| r.items().to_vec())
            .unwrap_or_default();
    });
    w.set_work_folder_residues(line.into());
    w.set_work_folder_residues_cleanable(cleanable);
    w.set_work_folder_residues_confirm(false);
    if notice || !cleanable || start.is_empty() {
        w.set_work_residues_notice(start.into());
    }
    SHOWN.with_borrow_mut(|shown| *shown = Some(result.clone()));
}

/// Writes the lines on screen again after a language change, inside the new
/// presentation. Nothing is listed again, shown again or confirmed.
pub(crate) fn retranslate(w: &SortSizeWindow, units: crate::units::Units) {
    SHOWN.with_borrow(|shown| {
        let Some(result) = shown else { return };
        let (line, _, start) = residue_texts(units, result);
        if !w.get_work_folder_residues().is_empty() {
            w.set_work_folder_residues(line.into());
        }
        if !w.get_work_residues_notice().is_empty() {
            w.set_work_residues_notice(start.into());
        }
    });
}

/// Deletes the leftovers listed on screen, after the store checks each one again.
fn clean_residues(w: &SortSizeWindow, chosen: Option<PathBuf>, units: crate::units::Units) {
    let listed = LISTED.with_borrow(Clone::clone);
    if listed.is_empty() {
        return;
    }
    w.set_work_folder_residues_cleanable(false);
    let weak = w.as_weak();
    let job = move || {
        let result = current_workspace(chosen.as_deref()).and_then(|workspace| {
            let cleaned = workspace.clean_residues(&listed).map_err(|e| e.to_string());
            let after = workspace.residues().map_err(|e| e.to_string());
            cleaned.map(|c| (c, after))
        });
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            match result {
                Ok((cleaned, after)) => {
                    show_residues(&w, units, &after, false);
                    w.set_work_folder_changed(
                        tr_format!(
                            "Leftovers deleted, folders: {}; space freed: {}. Kept because they changed or could not be removed: {}.",
                            cleaned.removed,
                            units.format(cleaned.bytes),
                            cleaned.kept
                        )
                        .into(),
                    );
                }
                Err(error) => {
                    w.set_work_folder_residues_cleanable(true);
                    w.set_work_folder_error(
                        tr_format!("The leftovers were not deleted: {}", error).into(),
                    );
                }
            }
        });
    };
    if std::thread::Builder::new()
        .name("work-residues".into())
        .spawn(job)
        .is_err()
    {
        w.set_work_folder_residues_cleanable(true);
    }
}

impl Controller {
    pub(crate) fn show_work_folder(&mut self, w: &SortSizeWindow) {
        let units = self.preferences.units;
        let forced = forced_parent();
        let chosen = self.preferences.work_folder.parent.clone();
        let default = default_parent();
        let current = forced
            .clone()
            .or_else(|| chosen.clone())
            .or_else(|| default.clone());
        w.set_work_folder_forced(forced.is_some());
        w.set_work_folder_path(current.as_deref().map_or_else(String::new, label).into());
        w.set_work_folder_detail(
            match current.as_deref() {
                Some(parent) => capacity_text(units, measure(parent)),
                None => tr!("The default working folder is unavailable.").into(),
            }
            .into(),
        );
        w.set_work_folder_note(
            if forced.is_some() {
                tr!("Set by BUNNY_AND_SIZE_STORE_DIR. To choose here, remove this variable and restart Bunny and Size.")
            } else if chosen.is_none() {
                tr!("Default location, beside the local history.")
            } else {
                Default::default()
            }
            .into(),
        );
        let mut candidates = Vec::new();
        if forced.is_none() {
            if chosen.is_some() && default.is_some() {
                candidates.push(None);
            }
            for parent in &self.preferences.work_folder.previous {
                if Some(parent) != current.as_ref() && Some(parent) != default.as_ref() {
                    candidates.push(Some(parent.clone()));
                }
            }
        }
        let rows = candidates
            .iter()
            .map(|candidate| {
                let parent = candidate.as_ref().or(default.as_ref());
                WorkFolderCandidate {
                    path: match candidate {
                        None => tr_format!(
                            "Default location: {}",
                            default.as_deref().map_or_else(String::new, label)
                        ),
                        Some(parent) => label(parent),
                    }
                    .into(),
                    detail: capacity_text(units, parent.and_then(|parent| measure(parent))).into(),
                }
            })
            .collect::<Vec<_>>();
        w.set_work_folder_candidates(ModelRc::new(VecModel::from(rows)));
        self.work_folder_candidates = candidates;
        refresh_residues(w, chosen, units, false);
    }

    /// Check, save and apply a new parent (None: default location). On a
    /// refusal the previous choice stays in place and the reason is shown.
    pub(crate) fn set_work_parent(&mut self, w: &SortSizeWindow, parent: Option<PathBuf>) {
        w.set_work_folder_error("".into());
        w.set_work_folder_changed("".into());
        if forced_parent().is_some() {
            self.show_work_folder(w);
            return;
        }
        let parent = match parent {
            Some(parent) => match placement::Workspace::explicit(&parent) {
                Ok(workspace) => Some(workspace.parent().to_owned()),
                Err(error) => {
                    w.set_work_folder_error(
                        tr_format!(
                            "{} cannot hold the working folder. The previous choice is kept. {}",
                            label(&parent),
                            error
                        )
                        .into(),
                    );
                    return;
                }
            },
            None => None,
        };
        if parent != self.preferences.work_folder.parent {
            let left = self
                .preferences
                .work_folder
                .parent
                .clone()
                .or_else(default_parent);
            self.preferences.work_folder.choose(parent, left);
            publish(&self.preferences.work_folder);
            self.save_preferences(w);
            w.set_work_folder_changed(
                tr!("Working folder changed. The next scan, save or search uses it, without restarting. Operations already running keep their folder.")
                    .into(),
            );
            // Saved measures list the new catalogue and the earlier ones. The
            // panel handlers borrow the controller: refresh after this one.
            let weak = w.as_weak();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade()
                    && w.get_cache_visible()
                {
                    w.invoke_cache_action(0, w.get_cache_choice(), w.get_cache_token());
                }
            });
        }
        self.show_work_folder(w);
    }

    pub(crate) fn poll_work_folder_picker(&mut self, w: &SortSizeWindow) {
        let Some(result) = self
            .work_folder_picker
            .as_ref()
            .and_then(|picker| picker.poll())
        else {
            return;
        };
        self.work_folder_picker = None;
        w.set_choosing_folder(false);
        match result {
            Ok(Some(Ok(path))) => self.set_work_parent(w, Some(path)),
            Ok(None) => {}
            Ok(Some(Err(()))) => w.set_work_folder_error(
                tr!("Choose a local folder: the working folder cannot be on a network share.")
                    .into(),
            ),
            Err(_) => w.set_work_folder_error(tr!("Could not choose the working folder.").into()),
        }
    }
}

pub(super) fn connect(w: &SortSizeWindow, c: &Rc<RefCell<Controller>>) {
    macro_rules! connect {($method:ident,|$w:ident,$c:ident $(,$arg:ident)*|$body:block)=>{{let weak=w.as_weak();let c=c.clone();w.$method(move |$($arg),*|{if let Some($w)=weak.upgrade(){#[allow(unused_mut)]let mut $c=c.borrow_mut();let _scope=$c.presentation.enter();$body}});}};}
    publish(&c.borrow().preferences.work_folder);
    w.on_work_folder_suggested(|errors| suggests_work_folder(errors.as_str()));
    // R10: list the leftovers once at start, off the UI thread.
    #[cfg(not(test))]
    refresh_residues(
        w,
        c.borrow().preferences.work_folder.parent.clone(),
        c.borrow().preferences.units,
        true,
    );
    connect!(on_work_folder_clean_residues, |w, c| {
        w.set_work_folder_error("".into());
        w.set_work_folder_changed("".into());
        clean_residues(&w, c.preferences.work_folder.parent.clone(), c.preferences.units);
    });
    connect!(on_work_folder_refresh, |w, c| {
        w.set_work_folder_error("".into());
        w.set_work_folder_changed("".into());
        c.show_work_folder(&w);
    });
    connect!(on_work_folder_choose, |w, c, index| {
        if w.get_choosing_folder() {
            return;
        }
        if let Some(candidate) = usize::try_from(index)
            .ok()
            .and_then(|index| c.work_folder_candidates.get(index).cloned())
        {
            c.set_work_parent(&w, candidate);
        }
    });
    connect!(on_work_folder_browse, |w, c| {
        if w.get_choosing_folder() || !w.get_folder_picker_enabled() || forced_parent().is_some() {
            return;
        }
        let mut dialog = rfd::FileDialog::new()
            .set_title(tr!("Choose the working folder"))
            .set_parent(&w.window().window_handle());
        if let Some(parent) = &c.preferences.work_folder.parent {
            dialog = dialog.set_directory(parent);
        }
        w.set_work_folder_error("".into());
        w.set_work_folder_changed("".into());
        let pick = move || {
            let path = dialog.pick_folder()?;
            Some(
                if path.is_absolute()
                    && matches!(
                        sortsize_core::acquisition::source_class(&path),
                        Ok(sortsize_core::acquisition::SourceClass::Local)
                    )
                {
                    Ok(path)
                } else {
                    Err(())
                },
            )
        };
        match crate::folder_picker::FolderPicker::start(pick) {
            Ok(picker) => {
                c.work_folder_picker = Some(picker);
                w.set_choosing_folder(true);
            }
            Err(_) => w.set_work_folder_error(tr!("Could not choose the working folder.").into()),
        }
    });
}

#[cfg(test)]
pub(super) mod tests_support {
    use std::{cell::RefCell, path::PathBuf};
    thread_local! {
        pub static FORCED: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        pub static PUBLISHED: RefCell<Option<crate::display_preferences::WorkFolder>> =
            const { RefCell::new(None) };
    }
}

#[cfg(test)]
mod residue_text_tests {
    use super::*;
    use sortsize_store::inventory::placement::Residue;

    struct TestPlatform(Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);
    impl slint::platform::Platform for TestPlatform {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn found(bytes: &[u64]) -> Result<Residues, String> {
        Ok(Residues::Found(
            bytes
                .iter()
                .enumerate()
                .map(|(i, &bytes)| Residue {
                    path: PathBuf::from(format!("bunny-direct-view-{i}")),
                    bytes,
                    partial: false,
                    modified: None,
                })
                .collect(),
        ))
    }

    #[test]
    fn empty_leftovers_are_named_as_such_without_a_start_notice() {
        let units = crate::units::Units::default();
        let (line, cleanable, start) = residue_texts(units, &found(&[0, 0, 0]));
        assert!(line.contains('3'), "{line}");
        assert!(!line.contains(&units.format(0)), "{line}");
        assert!(cleanable);
        assert!(start.is_empty());
        let (line, cleanable, start) = residue_texts(units, &found(&[0, 4096]));
        assert!(line.contains(&units.format(4096)), "{line}");
        assert!(cleanable && !start.is_empty());
    }

    #[test]
    fn a_language_change_translates_the_leftover_lines_without_listing_again() {
        crate::test_gate::hold();
        let adapter = slint::platform::software_renderer::MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        );
        slint::platform::set_platform(Box::new(TestPlatform(adapter))).unwrap();
        let (window, controller) =
            crate::new_session(Default::default(), Some("en".into())).unwrap();
        let units = controller.borrow().preferences.units;
        {
            let _scope = controller.borrow().presentation.enter();
            show_residues(&window, units, &found(&[4096]), true);
        }
        window.set_work_folder_residues_confirm(true);
        assert!(window.get_work_residues_notice().starts_with("The working folder holds"));
        window.invoke_set_language(2);
        assert!(
            window.get_work_residues_notice().starts_with("Le dossier de travail"),
            "{}",
            window.get_work_residues_notice()
        );
        assert!(!window.get_work_folder_residues().starts_with("Leftovers"));
        // Only the words change: the listing and the pending confirmation stay.
        assert!(window.get_work_folder_residues_cleanable());
        assert!(window.get_work_folder_residues_confirm());
        LISTED.with_borrow(|listed| assert_eq!(listed.len(), 1));
        // A notice that is not on screen does not come back.
        window.set_work_residues_notice("".into());
        window.invoke_set_language(1);
        assert_eq!(window.get_work_residues_notice(), "");
        assert!(window.get_work_folder_residues().starts_with("Leftovers from earlier"));
    }
}
