//! Touch UI for inventories backed by Android's document providers.

use crate::android_inventory::{Comparison, Entry, Inventory, Measure, Query};
use crate::android_jobs::{self, JobError, Progress, Scan};
use crate::android_platform::{Bridge, PlatformError, ReportChoice, Selection, TreeChoice, Volume};
use crate::tablet_criteria::{self, Condition};
use crate::tablet_status::StatusLine;
use crate::treemap::{self, Projection, Target};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

mod ui {
    include!(concat!(env!("OUT_DIR"), "/android.rs"));
}
use ui::{TabletCondition, TabletRow, TabletTile, TabletVolume, TabletWindow};

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Folders,
    Largest,
    Types,
    Duplicates,
    History,
    Compare,
    Treemap,
}

impl View {
    fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Largest,
            2 => Self::Types,
            3 => Self::Duplicates,
            4 => Self::History,
            5 => Self::Compare,
            6 => Self::Treemap,
            _ => Self::Folders,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Preferences {
    dark: bool,
    french: bool,
    source: Option<Selection>,
    #[serde(default)]
    volume_sources: BTreeMap<String, Selection>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            dark: false,
            french: sys_locale::get_locale().is_some_and(|locale| locale.starts_with("fr")),
            source: None,
            volume_sources: BTreeMap::new(),
        }
    }
}

struct Task {
    kind: TaskKind,
    progress: Arc<Progress>,
    result: Receiver<std::result::Result<Outcome, JobError>>,
}

#[derive(Clone, Copy)]
enum TaskKind {
    Scan,
    Resume,
    Verify,
    Compare,
    Export,
}

/// A cancelled scan that can be resumed until another one starts, another
/// folder is chosen or the application closes.
struct Stopped {
    measure: i64,
    source: Selection,
    found: u64,
}

enum Outcome {
    Scan(Scan),
    Verify { skipped: u64 },
    Compare(Comparison),
    Export,
}

fn same_folder(one: &Selection, other: &Selection) -> bool {
    one.tree_uri == other.tree_uri && one.document_id == other.document_id
}

struct Controller {
    bridge: Bridge,
    inventory: Inventory,
    database_path: PathBuf,
    preferences_path: PathBuf,
    preferences: Preferences,
    active: Option<Measure>,
    reference: Option<Measure>,
    comparison: Option<Comparison>,
    stopped: Option<Stopped>,
    view: View,
    folders: Vec<(String, String)>,
    duplicate_group: Option<String>,
    filter: String,
    // ADR 0096, tranche 4b: conditions applied to the folder search.
    conditions: Vec<Condition>,
    combine: i32,
    criteria_on: bool,
    page: usize,
    has_more: bool,
    pending_report: Option<i64>,
    choosing_folder: Option<bool>,
    volumes: Vec<Volume>,
    next_volume_refresh: Instant,
    task: Option<Task>,
    reader: Option<ReadTask>,
    pending: Option<ReadQuery>,
    read_serial: u64,
    safe_insets: (f32, f32, f32, f32),
    status_line: RefCell<StatusLine>,
}

impl Controller {
    fn new(bridge: Bridge) -> Result<Self> {
        let data = bridge.data_dir().map_err(message)?;
        let database_path = data.join("bunny-inventories.sqlite3");
        let preferences_path = data.join("bunny-tablet-settings.json");
        let inventory = Inventory::open(&database_path).map_err(message)?;
        inventory.cleanup_unkept().map_err(message)?;
        let mut preferences: Preferences = std::fs::read(&preferences_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if let Some(source) = &preferences.source
            && let Ok(Some(id)) = bridge.volume_for_tree(source)
        {
            preferences
                .volume_sources
                .entry(id)
                .or_insert_with(|| source.clone());
        }
        let _ = bridge.set_dark_bars(preferences.dark);
        let volumes = bridge.volumes().unwrap_or_default();
        Ok(Self {
            bridge,
            inventory,
            database_path,
            preferences_path,
            preferences,
            active: None,
            reference: None,
            comparison: None,
            stopped: None,
            view: View::Folders,
            folders: Vec::new(),
            duplicate_group: None,
            filter: String::new(),
            conditions: Vec::new(),
            combine: 0,
            criteria_on: false,
            page: 0,
            has_more: false,
            pending_report: None,
            choosing_folder: None,
            volumes,
            next_volume_refresh: Instant::now() + Duration::from_secs(3),
            task: None,
            reader: None,
            pending: None,
            read_serial: 0,
            safe_insets: (0.0, 0.0, 0.0, 0.0),
            status_line: RefCell::default(),
        })
    }

    fn write_preferences(&self) -> Result<()> {
        let data = serde_json::to_vec(&self.preferences).map_err(message)?;
        let temporary = self.preferences_path.with_extension("tmp");
        std::fs::write(&temporary, data).map_err(message)?;
        std::fs::rename(temporary, &self.preferences_path).map_err(message)
    }

    fn replace_inventory(&mut self, window: &TabletWindow, new: Option<Measure>) {
        if let Some(old) = self.active.take() {
            let can_compare = new.as_ref().is_some_and(|current| {
                old.id != current.id
                    && old.source_key == current.source_key
                    && old.root_id == current.root_id
            });
            if can_compare {
                if let Some(previous) = self.reference.replace(old)
                    && new.as_ref().is_none_or(|current| previous.id != current.id)
                {
                    let _ = self.inventory.discard_unkept(previous.id);
                }
            } else if new.as_ref().is_none_or(|current| old.id != current.id) {
                let _ = self.inventory.discard_unkept(old.id);
                if let Some(reference) = self.reference.take() {
                    let _ = self.inventory.discard_unkept(reference.id);
                }
            }
        }
        self.active = new;
        self.comparison = None;
        self.folders.clear();
        self.filter.clear();
        self.criteria_on = false;
        window.set_filter_text("".into());
        self.select_view(window, View::Folders);
    }

    fn choose(&mut self, window: &TabletWindow) -> Result<()> {
        self.request_folder(window, None, self.preferences.source.is_none())
    }

    fn request_folder(
        &mut self,
        window: &TabletWindow,
        volume: Option<&str>,
        scan: bool,
    ) -> Result<()> {
        if self.task.is_none() && self.pending_report.is_none() && self.choosing_folder.is_none() {
            self.bridge.request_tree(volume).map_err(message)?;
            self.choosing_folder = Some(scan);
            self.status(
                window,
                "Choose a folder in Android.",
                "Choisis un dossier dans Android.",
            );
        }
        Ok(())
    }

    fn activate_source(&mut self, window: &TabletWindow, source: Selection) -> Result<()> {
        if self.active.as_ref().is_some_and(|measure| {
            measure.source_key != source.tree_uri || measure.root_id != source.document_id
        }) {
            self.replace_inventory(window, None);
        }
        if self
            .stopped
            .as_ref()
            .is_some_and(|stopped| !same_folder(&stopped.source, &source))
        {
            self.forget_stopped();
        }
        if let Some(volume) = self.bridge.volume_for_tree(&source).map_err(message)? {
            self.preferences
                .volume_sources
                .insert(volume, source.clone());
        }
        self.preferences.source = Some(source);
        self.refresh(window);
        self.write_preferences()
    }

    fn scan_volume(&mut self, window: &TabletWindow, id: &str) -> Result<()> {
        if self.task.is_some()
            || self.pending_report.is_some()
            || self.choosing_folder.is_some()
            || !self.volumes.iter().any(|volume| volume.id == id)
        {
            return Ok(());
        }
        if let Some(source) = self.preferences.volume_sources.get(id)
            && self.bridge.has_tree_permission(source).map_err(message)?
        {
            self.activate_source(window, source.clone())?;
            return self.start_scan(window);
        }
        self.request_folder(window, Some(id), true)
    }

    fn pick_result(&mut self, window: &TabletWindow) -> Result<()> {
        match self.bridge.poll_tree().map_err(message)? {
            Some(TreeChoice::Selected(source)) => {
                let scan = self.choosing_folder.take() == Some(true);
                self.activate_source(window, source)?;
                if scan {
                    return self.start_scan(window);
                }
                self.status(
                    window,
                    "Folder selected. Start the scan.",
                    "Dossier choisi. Lance l’analyse.",
                );
            }
            Some(TreeChoice::Cancelled) => {
                self.choosing_folder = None;
                self.status(window, "Selection cancelled.", "Sélection annulée.")
            }
            None => {}
        }
        Ok(())
    }

    fn start_scan(&mut self, window: &TabletWindow) -> Result<()> {
        let Some(source) = self.preferences.source.clone() else {
            return self.request_folder(window, None, true);
        };
        if !self.bridge.has_tree_permission(&source).map_err(message)? {
            let volume = self.bridge.volume_for_tree(&source).map_err(message)?;
            return self.request_folder(window, volume.as_deref(), true);
        }
        if self.is_occupied() {
            return Ok(());
        }
        if self.stopped.is_some() {
            self.forget_stopped();
            self.refresh(window);
        }
        let bridge = self.bridge.clone();
        self.start(window, TaskKind::Scan, move |db, progress| {
            android_jobs::acquire(db, &bridge, &source, progress).map(Outcome::Scan)
        })
    }

    fn resume_scan(&mut self, window: &TabletWindow) -> Result<()> {
        let Some(stopped) = &self.stopped else {
            return Ok(());
        };
        let (measure, source) = (stopped.measure, stopped.source.clone());
        if !self.bridge.has_tree_permission(&source).map_err(message)? {
            // Granting the same folder again keeps the stopped scan.
            let volume = self.bridge.volume_for_tree(&source).map_err(message)?;
            return self.request_folder(window, volume.as_deref(), false);
        }
        let bridge = self.bridge.clone();
        self.start(window, TaskKind::Resume, move |db, progress| {
            android_jobs::resume(db, measure, &bridge, &source, progress).map(Outcome::Scan)
        })
    }

    fn forget_stopped(&mut self) {
        if let Some(stopped) = self.stopped.take() {
            let _ = self.inventory.abort(stopped.measure);
        }
    }

    /// A resume refused at its start can be tried again; one that failed later
    /// has nothing left to resume.
    fn drop_ended_stop(&mut self) {
        if let Some(stopped) = &self.stopped
            && !self
                .inventory
                .is_unfinished(stopped.measure)
                .unwrap_or(false)
        {
            self.stopped = None;
        }
    }

    fn is_occupied(&self) -> bool {
        self.task.is_some() || self.pending_report.is_some() || self.choosing_folder.is_some()
    }

    fn start_duplicates(&mut self, window: &TabletWindow) -> Result<()> {
        let (Some(source), Some(active)) = (self.preferences.source.clone(), self.active.as_ref())
        else {
            self.status(
                window,
                "Choose the original folder to read its files.",
                "Choisis le dossier d’origine pour lire ses fichiers.",
            );
            return Ok(());
        };
        if source.tree_uri != active.source_key || source.document_id != active.root_id {
            self.status(
                window,
                "Choose the original folder to read its files.",
                "Choisis le dossier d’origine pour lire ses fichiers.",
            );
            return Ok(());
        }
        let measure = self.inventory.measure(active.id).map_err(message)?;
        let bridge = self.bridge.clone();
        self.start(window, TaskKind::Verify, move |db, progress| {
            android_jobs::verify_duplicates(db, &measure, &bridge, &source, progress)
                .map(|skipped| Outcome::Verify { skipped })
        })
    }

    fn save(&mut self, window: &TabletWindow) -> Result<()> {
        if self.task.is_none()
            && let Some(measure) = &self.active
        {
            self.inventory.save(measure.id).map_err(message)?;
            self.status(
                window,
                "Inventory saved for offline use.",
                "Inventaire enregistré pour la consultation hors ligne.",
            );
            self.refresh(window);
        }
        Ok(())
    }

    fn select_report_destination(&mut self, window: &TabletWindow) -> Result<()> {
        if self.task.is_none()
            && self.pending_report.is_none()
            && self.choosing_folder.is_none()
            && let Some(measure) = &self.active
        {
            self.bridge
                .request_report(&format!("Bunny-and-Size-inventory-{}.jsonl", measure.id))
                .map_err(message)?;
            self.pending_report = Some(measure.id);
            self.status(
                window,
                "Choose where to save the report.",
                "Choisis où enregistrer le rapport.",
            );
        }
        Ok(())
    }

    fn poll_report(&mut self, window: &TabletWindow) -> Result<()> {
        let Some(choice) = self.bridge.poll_report().map_err(message)? else {
            return Ok(());
        };
        let Some(id) = self.pending_report.take() else {
            return Ok(());
        };
        match choice {
            ReportChoice::Cancelled => {
                self.status(window, "Export cancelled.", "Export annulé.");
                Ok(())
            }
            ReportChoice::Selected(target) => {
                let bridge = self.bridge.clone();
                self.start(window, TaskKind::Export, move |db, progress| {
                    let file = bridge.open_report(&target).map_err(JobError::Platform)?;
                    db.export_jsonl(id, std::io::BufWriter::new(file), || {
                        progress.cancelled.load(Relaxed)
                    })
                    .map_err(|error| {
                        if progress.cancelled.load(Relaxed) {
                            JobError::Cancelled
                        } else {
                            JobError::from_error(error)
                        }
                    })?;
                    Ok(Outcome::Export)
                })
            }
        }
    }

    fn compare(&mut self, window: &TabletWindow) -> Result<()> {
        let (Some(before), Some(after)) = (&self.reference, &self.active) else {
            self.status(
                window,
                "Open two inventories from the same source, or scan the folder again.",
                "Ouvre deux inventaires de la même source, ou analyse à nouveau le dossier.",
            );
            return Ok(());
        };
        let mut ids = [before.id, after.id];
        if (before.saved_at_ms, before.id) > (after.saved_at_ms, after.id) {
            ids.reverse();
        }
        self.start(window, TaskKind::Compare, move |db, progress| {
            let comparison = db.compare(ids[0], ids[1]).map_err(JobError::from_error)?;
            if progress.cancelled.load(Relaxed) {
                return Err(JobError::Cancelled);
            }
            Ok(Outcome::Compare(comparison))
        })
    }

    fn start(
        &mut self,
        window: &TabletWindow,
        kind: TaskKind,
        operation: impl FnOnce(&Inventory, &Progress) -> std::result::Result<Outcome, JobError>
        + Send
        + 'static,
    ) -> Result<()> {
        if self.is_occupied() {
            return Ok(());
        }
        let database = self.database_path.clone();
        let progress = Arc::new(Progress::default());
        let worker_progress = progress.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("bunny-tablet-work".into())
            .spawn(move || {
                let result = Inventory::open(&database)
                    .map_err(JobError::from_error)
                    .and_then(|inventory| operation(&inventory, &worker_progress));
                let _ = tx.send(result);
            })
            .map_err(message)?;
        self.task = Some(Task {
            kind,
            progress,
            result: rx,
        });
        window.set_busy(true);
        self.status(window, "Working…", "Traitement en cours…");
        Ok(())
    }

    fn cancel(&self, window: &TabletWindow) {
        if let Some(task) = &self.task {
            task.progress.cancelled.store(true, Relaxed);
            let _ = self.bridge.cancel_operations();
            self.status(window, "Stopping…", "Annulation en cours…");
        }
    }

    fn poll(&mut self, window: &TabletWindow) {
        if let Ok(insets) = self.bridge.insets() {
            let safe = (insets.left, insets.top, insets.right, insets.bottom);
            if self.safe_insets != safe {
                self.safe_insets = safe;
                window.set_safe_left(insets.left);
                window.set_safe_top(insets.top);
                window.set_safe_right(insets.right);
                window.set_safe_bottom(insets.bottom);
            }
        }
        if let Err(error) = self.pick_result(window) {
            self.choosing_folder = None;
            self.show(window, error);
        }
        if Instant::now() >= self.next_volume_refresh {
            self.next_volume_refresh = Instant::now() + Duration::from_secs(3);
            if let Ok(volumes) = self.bridge.volumes()
                && volumes != self.volumes
            {
                self.volumes = volumes;
                self.render_volumes(window);
            }
        }
        if let Err(error) = self.poll_report(window) {
            self.pending_report = None;
            self.show(window, error);
        }
        if let Some(task) = &self.task {
            let progress = task.progress.processed.load(Relaxed);
            window.set_progress_text(
                match task.kind {
                    TaskKind::Scan | TaskKind::Resume => format!(
                        "{} {progress}",
                        language(self.french(), "Entries read", "Entrées lues")
                    ),
                    TaskKind::Verify => format!(
                        "{} {progress}",
                        language(self.french(), "Candidates checked", "Candidats vérifiés")
                    ),
                    TaskKind::Compare => language(
                        self.french(),
                        "Comparing saved data",
                        "Comparaison des données enregistrées",
                    )
                    .into(),
                    TaskKind::Export => {
                        language(self.french(), "Writing the report", "Écriture du rapport").into()
                    }
                }
                .into(),
            );
            match task.result.try_recv() {
                Ok(result) => self.finish_task(window, result),
                Err(TryRecvError::Disconnected) => self.finish_task(
                    window,
                    Err(JobError::Message(
                        language(
                            self.french(),
                            "The operation stopped unexpectedly.",
                            "L’opération s’est interrompue.",
                        )
                        .into(),
                    )),
                ),
                Err(TryRecvError::Empty) => {}
            }
        }
        self.poll_view(window);
    }

    fn finish_task(
        &mut self,
        window: &TabletWindow,
        result: std::result::Result<Outcome, JobError>,
    ) {
        let kind = self.task.take().map(|task| task.kind);
        let export = matches!(kind, Some(TaskKind::Export));
        window.set_busy(false);
        window.set_progress_text("".into());
        match result {
            Ok(Outcome::Scan(Scan::Finished(measure))) => {
                self.stopped = None;
                self.replace_inventory(window, Some(measure));
                if matches!(kind, Some(TaskKind::Resume)) {
                    self.status(
                        window,
                        "Analysis finished after a resume. Folders read before the interruption were not read again.",
                        "Analyse terminée après une reprise. Les dossiers lus avant l’interruption n’ont pas été relus.",
                    );
                } else {
                    self.status(window, "Analysis finished.", "Analyse terminée.");
                }
            }
            Ok(Outcome::Scan(Scan::Stopped(measure))) => {
                self.stopped = self.preferences.source.clone().map(|source| Stopped {
                    measure,
                    source,
                    found: self.inventory.found(measure).unwrap_or(0),
                });
                self.refresh(window);
                self.status(
                    window,
                    "Analysis stopped. You can resume it.",
                    "Analyse interrompue. Tu peux la reprendre.",
                );
            }
            Ok(Outcome::Verify { skipped }) => {
                self.select_view(window, View::Duplicates);
                if skipped == 0 {
                    self.status(
                        window,
                        "Exact verification finished.",
                        "Vérification exacte terminée.",
                    );
                } else {
                    self.say(
                        window,
                        format!("Partial verification. {skipped} files unavailable or changed."),
                        format!(
                            "Vérification partielle. {skipped} fichiers indisponibles ou modifiés."
                        ),
                    );
                }
            }
            Ok(Outcome::Compare(comparison)) => {
                self.comparison = Some(comparison);
                self.select_view(window, View::Compare);
                self.status(window, "Comparison finished.", "Comparaison terminée.");
            }
            Ok(Outcome::Export) => self.status(window, "Report exported.", "Rapport exporté."),
            Err(JobError::Cancelled) => {
                self.refresh(window);
                if export {
                    self.status(
                        window,
                        "Export cancelled. The selected file may contain an incomplete report.",
                        "Export annulé. Le fichier choisi peut contenir un rapport incomplet.",
                    );
                } else {
                    self.status(window, "Operation cancelled.", "Opération annulée.");
                }
            }
            Err(JobError::Message(error)) => {
                self.drop_ended_stop();
                self.refresh(window);
                self.show(window, error);
            }
            Err(JobError::Platform(error)) => {
                self.drop_ended_stop();
                self.refresh(window);
                let (english, french) = error.messages();
                self.say(window, english, french);
            }
        }
    }

    fn select_view(&mut self, window: &TabletWindow, view: View) {
        self.view = view;
        self.page = 0;
        self.duplicate_group = None;
        self.refresh(window);
    }

    fn open_row(&mut self, window: &TabletWindow, key: &str) -> Result<()> {
        if self.task.is_some() || self.pending_report.is_some() || key.is_empty() {
            return Ok(());
        }
        if self.view == View::History {
            let id = key.parse().map_err(message)?;
            let measure = self.inventory.measure(id).map_err(message)?;
            self.replace_inventory(window, Some(measure));
            self.status(
                window,
                "Saved inventory opened.",
                "Inventaire enregistré ouvert.",
            );
            return Ok(());
        }
        let Some(active) = &self.active else {
            return Ok(());
        };
        if self.view == View::Duplicates && self.duplicate_group.is_none() {
            self.duplicate_group = Some(key.into());
            self.page = 0;
            self.refresh(window);
        } else if matches!(
            self.view,
            View::Folders | View::Largest | View::Duplicates | View::Treemap
        ) {
            let entry = self.inventory.entry(active.id, key).map_err(message)?;
            if entry.directory {
                self.folders.push((entry.document_id, entry.name));
                self.filter.clear();
                self.criteria_on = false;
                window.set_filter_text("".into());
                let next = if self.view == View::Treemap {
                    View::Treemap
                } else {
                    View::Folders
                };
                self.select_view(window, next);
            } else {
                let size = |fr| {
                    entry.bytes.map_or_else(
                        || language(fr, "Size unknown", "Taille inconnue").into(),
                        |n| bytes(n.into(), fr),
                    )
                };
                self.say(
                    window,
                    format!("{} · {}", entry.name, size(false)),
                    format!("{} · {}", entry.name, size(true)),
                );
            }
        }
        Ok(())
    }

    fn go_up(&mut self, window: &TabletWindow) {
        if self.view == View::Duplicates {
            self.duplicate_group = None;
        } else {
            self.folders.pop();
        }
        self.page = 0;
        self.refresh(window);
    }

    fn change_page(&mut self, window: &TabletWindow, forward: bool) {
        if forward && self.has_more {
            self.page += 1;
        } else if !forward && self.page > 0 {
            self.page -= 1;
        } else {
            return;
        }
        self.refresh(window);
    }

    fn set_filter(&mut self, window: &TabletWindow, filter: &str) {
        self.filter = filter.trim().to_owned();
        self.view = View::Folders;
        self.page = 0;
        self.refresh(window);
        if let Some(pending) = &mut self.pending {
            pending.when = Instant::now() + Duration::from_millis(180);
        }
    }

    fn condition_rows(window: &TabletWindow) -> Vec<TabletCondition> {
        use slint::Model;
        window.get_conditions().iter().collect()
    }

    fn set_condition_rows(window: &TabletWindow, rows: Vec<TabletCondition>) {
        window.set_conditions(ModelRc::new(VecModel::from(rows)));
    }

    fn add_condition(&mut self, window: &TabletWindow) {
        let mut rows = Self::condition_rows(window);
        if rows.len() < tablet_criteria::MAX_CONDITIONS {
            rows.push(TabletCondition::default());
            Self::set_condition_rows(window, rows);
        }
    }

    fn remove_condition(&mut self, window: &TabletWindow, index: i32) {
        let mut rows = Self::condition_rows(window);
        if let Some(index) = usize::try_from(index).ok().filter(|&i| i < rows.len()) {
            rows.remove(index);
            Self::set_condition_rows(window, rows);
        }
    }

    fn toggle_except(&mut self, window: &TabletWindow, index: i32) {
        let mut rows = Self::condition_rows(window);
        if let Some(row) = usize::try_from(index).ok().and_then(|i| rows.get_mut(i)) {
            row.except = !row.except;
            Self::set_condition_rows(window, rows);
        }
    }

    /// Applies the panel conditions to the folder search, with the name
    /// typed in the search field (ADR 0096, tranche 4b).
    fn apply_conditions(&mut self, window: &TabletWindow) -> Result<()> {
        let conditions: Vec<Condition> = Self::condition_rows(window)
            .into_iter()
            .map(|row| Condition {
                field: row.field,
                value: row.value.to_string(),
                except: row.except,
            })
            .collect();
        let combine = window.get_conditions_combine();
        let fr = self.french();
        let asked = match tablet_criteria::expression("", combine, &conditions) {
            Ok(asked) => asked.is_some(),
            Err(tablet_criteria::Invalid::Bytes) => {
                return Err(language(
                    fr,
                    "Invalid size: enter a whole number of bytes.",
                    "Taille invalide : saisissez un nombre entier d’octets.",
                )
                .into());
            }
            Err(tablet_criteria::Invalid::Age) => {
                return Err(language(
                    fr,
                    "Invalid age: enter a whole number of days.",
                    "Âge invalide : saisissez un nombre entier de jours.",
                )
                .into());
            }
        };
        self.conditions = conditions;
        self.combine = combine;
        self.criteria_on = asked;
        self.filter = window.get_filter_text().trim().to_owned();
        self.folders.clear();
        self.select_view(window, View::Folders);
        if !asked {
            self.status(
                window,
                "No condition to apply.",
                "Aucune condition à appliquer.",
            );
        } else {
            // The panel would leave the results little room: it folds
            // away, and its button stays marked while conditions apply.
            window.set_conditions_open(false);
        }
        Ok(())
    }

    fn clear_conditions(&mut self, window: &TabletWindow) {
        Self::set_condition_rows(window, Vec::new());
        window.set_conditions_combine(0);
        if std::mem::take(&mut self.criteria_on) {
            self.page = 0;
            self.refresh(window);
        }
        self.status(window, "Conditions cleared.", "Conditions effacées.");
    }

    fn preferences(&mut self, window: &TabletWindow, dark: bool, french: bool) -> Result<()> {
        let relabel = self.preferences.french != french;
        self.preferences.dark = dark;
        self.preferences.french = french;
        let _ = self.bridge.set_dark_bars(dark);
        self.refresh(window);
        // A notice comes back with the next page, in the new language.
        if relabel && let Some(text) = self.status_line.borrow().relabel(french) {
            window.set_status_text(text.into());
        }
        self.write_preferences()
    }

    fn french(&self) -> bool {
        self.preferences.french
    }

    fn render_volumes(&self, window: &TabletWindow) {
        let french = self.french();
        let rows = self
            .volumes
            .iter()
            .map(|volume| {
                let source = self.preferences.volume_sources.get(&volume.id);
                let title = if volume.primary {
                    language(french, "Internal storage", "Stockage interne")
                } else {
                    &volume.title
                };
                let (capacity, free) = match (volume.free_bytes, volume.total_bytes) {
                    (Some(free), Some(total)) if free <= total => (
                        format!(
                            "{} {} / {}",
                            language(french, "Used", "Occupé"),
                            bytes((total - free).into(), french),
                            bytes(total.into(), french)
                        ),
                        format!(
                            "{} {}",
                            language(french, "Free", "Libre"),
                            bytes(free.into(), french)
                        ),
                    ),
                    _ => (String::new(), String::new()),
                };
                TabletVolume {
                    id: volume.id.as_str().into(),
                    title: title.into(),
                    detail: source
                        .map_or_else(
                            || language(french, "Set folder access", "Configurer l’accès").into(),
                            |source| {
                                format!(
                                    "{} · {}",
                                    language(french, "Folder", "Dossier"),
                                    source.title
                                )
                            },
                        )
                        .into(),
                    capacity: capacity.into(),
                    free: free.into(),
                    selected: source.is_some() && self.preferences.source.as_ref() == source,
                }
            })
            .collect::<Vec<_>>();
        window.set_volumes(ModelRc::new(VecModel::from(rows)));
    }

    fn status(&self, window: &TabletWindow, english: &str, french: &str) {
        self.say(window, english, french);
    }

    /// Shows a message known in both languages; a language change shows it
    /// again in the new one.
    fn say(&self, window: &TabletWindow, english: impl Into<String>, french: impl Into<String>) {
        let text = self
            .status_line
            .borrow_mut()
            .say(self.french(), english, french);
        window.set_status_text(text.into());
    }

    /// Shows an error or a notice, known in one language only.
    fn show(&self, window: &TabletWindow, text: impl Into<slint::SharedString>) {
        self.status_line.borrow_mut().show();
        window.set_status_text(text.into());
    }

    fn refresh(&mut self, window: &TabletWindow) {
        self.read_serial = self.read_serial.wrapping_add(1);
        self.has_more = false;
        let fr = self.french();
        self.render_volumes(window);
        window.set_dark_mode(self.preferences.dark);
        window.set_french(fr);
        window.set_active_view(self.view as i32);
        window.set_has_source(self.preferences.source.is_some());
        window.set_has_inventory(self.active.is_some());
        window.set_conditions_active(self.criteria_on);
        window.set_resume_text(
            self.stopped
                .as_ref()
                .map(|stopped| {
                    let (found, title) = (stopped.found, &stopped.source.title);
                    if fr {
                        format!("Analyse interrompue · {found} entrées lues · {title}")
                    } else {
                        format!("Stopped scan · {found} entries read · {title}")
                    }
                })
                .unwrap_or_default()
                .into(),
        );
        window.set_source_title(
            self.active
                .as_ref()
                .map(|m| m.label.as_str())
                .or_else(|| self.preferences.source.as_ref().map(|s| s.title.as_str()))
                .unwrap_or("")
                .into(),
        );
        window.set_location_title(
            self.folders
                .last()
                .map(|(_, label)| label.as_str())
                .unwrap_or("")
                .into(),
        );
        window.set_reference_title(
            self.reference
                .as_ref()
                .map(|m| saved_label(m, fr))
                .unwrap_or_default()
                .into(),
        );
        window.set_can_go_up(
            (matches!(self.view, View::Folders | View::Treemap) && !self.folders.is_empty())
                || self.duplicate_group.is_some(),
        );
        window.set_can_page_back(false);
        window.set_can_page_forward(false);
        window.set_page_label(format!("{} {}", language(fr, "Page", "Page"), self.page + 1).into());
        window.set_summary(
            self.active
                .as_ref()
                .map(|m| summary(m, fr))
                .unwrap_or_default()
                .into(),
        );
        window.set_rows(ModelRc::new(VecModel::default()));
        window.set_tiles(ModelRc::new(VecModel::default()));
        if self.view == View::Compare {
            self.pending = None;
            if let Some(comparison) = &self.comparison {
                window.set_rows(row_model(compare_rows(comparison, fr)));
            }
            return;
        }
        let location = self.folders.last().map(|(id, _)| id.clone());
        self.pending = Some(ReadQuery {
            serial: self.read_serial,
            when: Instant::now(),
            view: self.view,
            measure: self.active.as_ref().map(|m| m.id),
            location,
            filter: self.filter.clone(),
            criteria: self
                .criteria_on
                .then(|| (self.combine, self.conditions.clone())),
            duplicate_group: self.duplicate_group.clone(),
            page: self.page,
            french: fr,
        });
    }

    fn poll_view(&mut self, window: &TabletWindow) {
        if let Some(reader) = &self.reader {
            let serial = reader.serial;
            match reader.result.try_recv() {
                Ok(result) => {
                    self.reader = None;
                    if serial == self.read_serial {
                        match result {
                            Ok(ReadPayload::Rows(rows, more, notice)) => {
                                self.has_more = more;
                                if let Some(notice) = notice {
                                    self.show(window, notice);
                                }
                                window.set_can_page_back(self.page > 0);
                                window.set_can_page_forward(more);
                                window.set_rows(row_model(rows));
                            }
                            Ok(ReadPayload::Treemap(tiles)) => {
                                let model =
                                    tiles.into_iter().map(Tile::into_slint).collect::<Vec<_>>();
                                window.set_tiles(ModelRc::new(VecModel::from(model)));
                            }
                            Err(error) => self.show(window, error),
                        }
                    }
                }
                Err(TryRecvError::Disconnected) => self.reader = None,
                Err(TryRecvError::Empty) => return,
            }
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|query| query.when <= Instant::now())
        {
            let query = self.pending.take().unwrap();
            let serial = query.serial;
            let path = self.database_path.clone();
            let (tx, rx) = mpsc::channel();
            match std::thread::Builder::new()
                .name("bunny-tablet-page".into())
                .spawn(move || {
                    let result = Inventory::open(&path)
                        .map_err(message)
                        .and_then(|db| query.load(&db));
                    let _ = tx.send(result);
                }) {
                Ok(_) => self.reader = Some(ReadTask { serial, result: rx }),
                Err(error) => self.show(window, error.to_string()),
            }
        }
    }
}

struct ReadTask {
    serial: u64,
    result: Receiver<Result<ReadPayload>>,
}

enum ReadPayload {
    /// Rows, more pages, and a notice for the status line.
    Rows(Vec<Row>, bool, Option<String>),
    Treemap(Vec<Tile>),
}

struct ReadQuery {
    serial: u64,
    when: Instant,
    view: View,
    measure: Option<i64>,
    location: Option<String>,
    filter: String,
    /// Applied conditions and how they combine, when the search uses them.
    criteria: Option<(i32, Vec<Condition>)>,
    duplicate_group: Option<String>,
    page: usize,
    french: bool,
}

impl ReadQuery {
    fn load(self, inventory: &Inventory) -> Result<ReadPayload> {
        if self.view == View::Treemap {
            self.treemap(inventory).map(ReadPayload::Treemap)
        } else if self.view == View::Folders && self.criteria.is_some() {
            self.criteria_rows(inventory)
        } else {
            self.rows(inventory)
                .map(|(rows, more)| ReadPayload::Rows(rows, more, None))
        }
    }

    /// Folder search on the common criteria model (ADR 0096, tranche 4b).
    fn criteria_rows(&self, inventory: &Inventory) -> Result<ReadPayload> {
        let (Some(id), Some((combine, conditions))) = (self.measure, &self.criteria) else {
            return Ok(ReadPayload::Rows(Vec::new(), false, None));
        };
        let Some(expr) =
            tablet_criteria::expression(&self.filter, *combine, conditions).map_err(|_| {
                String::from(language(
                    self.french,
                    "Invalid search.",
                    "Recherche invalide.",
                ))
            })?
        else {
            return Ok(ReadPayload::Rows(Vec::new(), false, None));
        };
        let measure = inventory.measure(id).map_err(message)?;
        let prepared = tablet_criteria::prepare(&expr, measure.saved_at_ms).map_err(message)?;
        let found = inventory
            .search_criteria(id, &prepared, self.page)
            .map_err(message)?;
        let fr = self.french;
        let notice = tablet_criteria::notice(fr, found.matches, found.unknown);
        let page = crate::android_inventory::Page {
            rows: found.rows,
            has_more: found.has_more,
        };
        let (rows, more) = self.format_entries(inventory, id, page)?;
        Ok(ReadPayload::Rows(rows, more, Some(notice)))
    }

    fn treemap(&self, inventory: &Inventory) -> Result<Vec<Tile>> {
        let Some(id) = self.measure else {
            return Ok(Vec::new());
        };
        let measure = inventory.measure(id).map_err(message)?;
        let parent = self.location.as_deref().unwrap_or(&measure.root_id);
        let page = inventory
            .query(id, Query::Children(parent), 0)
            .map_err(message)?;
        let total = inventory.directory_bytes(id, parent).map_err(message)?;
        let Some(total) = u64::try_from(total).ok() else {
            return Ok(Vec::new());
        };
        let mut weights = Vec::new();
        for (index, child) in page.rows.iter().enumerate() {
            let size = if child.directory {
                u64::try_from(
                    inventory
                        .directory_bytes(id, &child.document_id)
                        .map_err(message)?,
                )
                .ok()
            } else {
                child.bytes
            };
            weights.push((index, size, size.is_none()));
        }
        let partial =
            measure.totals.coverage() != sortsize_core::inventory_contract::ScopeCoverage::Complete;
        let projected = Projection::new(weights.into_iter(), Some(total), partial, page.has_more);
        let width = 1000.0;
        let height = 700.0;
        let mut tiles = Vec::new();
        for (weight, rect) in
            projected
                .weights
                .iter()
                .zip(treemap::layout(&projected.weights, width, height))
        {
            let (key, title) = match weight.target {
                Target::Node(index) => (
                    page.rows[index].document_id.clone(),
                    page.rows[index].name.clone(),
                ),
                Target::Other => (
                    String::new(),
                    language(self.french, "Small entries", "Petites entrées").into(),
                ),
                Target::Omitted => (
                    String::new(),
                    language(self.french, "Other entries", "Autres entrées").into(),
                ),
            };
            tiles.push(Tile {
                key,
                title,
                value: bytes(weight.bytes.into(), self.french),
                x: rect.x as f32,
                y: rect.y as f32,
                w: rect.width as f32,
                h: rect.height as f32,
            });
        }
        Ok(tiles)
    }

    fn rows(self, inventory: &Inventory) -> Result<(Vec<Row>, bool)> {
        let fr = self.french;
        if self.view == View::History {
            let page = inventory.history(self.page).map_err(message)?;
            return Ok((
                page.rows
                    .into_iter()
                    .map(|measure| Row {
                        key: measure.id.to_string(),
                        title: saved_label(&measure, fr),
                        subtitle: summary(&measure, fr),
                        value: bytes(measure.totals.known_bytes, fr),
                        kind: "history",
                    })
                    .collect(),
                page.has_more,
            ));
        }
        let Some(id) = self.measure else {
            return Ok((Vec::new(), false));
        };
        match self.view {
            View::Types => {
                let page = inventory.statistics(id, self.page).map_err(message)?;
                Ok((
                    page.rows
                        .into_iter()
                        .map(|category| Row {
                            title: if category.extension.is_empty() {
                                language(fr, "No extension", "Sans extension").into()
                            } else {
                                category.extension
                            },
                            subtitle: if category.unknown_sizes == 0 {
                                format!("{} {}", category.files, language(fr, "files", "fichiers"))
                            } else {
                                format!(
                                    "{} {} · {} {}",
                                    category.files,
                                    language(fr, "files", "fichiers"),
                                    category.unknown_sizes,
                                    language(fr, "sizes unknown", "tailles inconnues")
                                )
                            },
                            value: bytes(category.known_bytes, fr),
                            ..Row::default()
                        })
                        .collect(),
                    page.has_more,
                ))
            }
            View::Duplicates => {
                if let Some(group) = &self.duplicate_group {
                    let page = inventory
                        .duplicate_members(id, group, self.page)
                        .map_err(message)?;
                    self.format_entries(inventory, id, page)
                } else {
                    let page = inventory.duplicate_groups(id, self.page).map_err(message)?;
                    let mut rows = Vec::new();
                    for group in page.rows {
                        let reference =
                            inventory.entry(id, &group.reference_id).map_err(message)?;
                        rows.push(Row {
                            key: group.reference_id,
                            title: reference.name,
                            subtitle: format!(
                                "{} {}",
                                group.files,
                                language(fr, "verified copies", "copies vérifiées")
                            ),
                            value: bytes(group.bytes.into(), fr),
                            kind: "group",
                        });
                    }
                    Ok((rows, page.has_more))
                }
            }
            View::Folders | View::Largest => {
                let measure = inventory.measure(id).map_err(message)?;
                let query = if self.view == View::Largest {
                    Query::Largest
                } else if self.filter.is_empty() {
                    Query::Children(self.location.as_deref().unwrap_or(&measure.root_id))
                } else {
                    Query::Search(&self.filter)
                };
                let page = inventory.query(id, query, self.page).map_err(message)?;
                self.format_entries(inventory, id, page)
            }
            View::History | View::Compare | View::Treemap => Ok((Vec::new(), false)),
        }
    }

    fn format_entries(
        &self,
        inventory: &Inventory,
        id: i64,
        page: crate::android_inventory::Page<Entry>,
    ) -> Result<(Vec<Row>, bool)> {
        let fr = self.french;
        let mut rows = Vec::with_capacity(page.rows.len());
        // Outside a folder listing, each row names its parent folder: the
        // rows of a search come from anywhere in the inventory.
        let elsewhere =
            self.view != View::Folders || !self.filter.is_empty() || self.criteria.is_some();
        for entry in page.rows {
            let title = entry.name;
            let parent = if elsewhere {
                entry
                    .parent_id
                    .as_deref()
                    .and_then(|parent| inventory.entry(id, parent).ok())
                    .map(|parent| parent.name)
            } else {
                None
            };
            let (kind, subtitle, value) = if entry.directory {
                let known = inventory
                    .directory_bytes(id, &entry.document_id)
                    .map_err(message)?;
                let folder = language(fr, "Folder", "Dossier");
                (
                    "folder",
                    parent.map_or_else(|| folder.into(), |parent| format!("{folder} · {parent}")),
                    bytes(known, fr),
                )
            } else {
                (
                    "file",
                    parent.unwrap_or_default(),
                    entry.bytes.map_or_else(
                        || language(fr, "Size unknown", "Taille inconnue").into(),
                        |n| bytes(n.into(), fr),
                    ),
                )
            };
            rows.push(Row {
                key: entry.document_id,
                title,
                subtitle,
                value,
                kind,
            });
        }
        Ok((rows, page.has_more))
    }
}

#[derive(Default)]
struct Row {
    key: String,
    title: String,
    subtitle: String,
    value: String,
    kind: &'static str,
}

struct Tile {
    key: String,
    title: String,
    value: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Tile {
    fn into_slint(self) -> TabletTile {
        TabletTile {
            key: self.key.into(),
            title: self.title.into(),
            value: self.value.into(),
            x: self.x,
            y: self.y,
            w: self.w,
            h: self.h,
        }
    }
}

fn row_model(rows: Vec<Row>) -> ModelRc<TabletRow> {
    let rows = rows
        .into_iter()
        .map(|row| TabletRow {
            key: row.key.into(),
            title: row.title.into(),
            subtitle: row.subtitle.into(),
            value: row.value.into(),
            kind: row.kind.into(),
        })
        .collect::<Vec<_>>();
    ModelRc::new(VecModel::from(rows))
}

fn saved_label(measure: &Measure, french: bool) -> String {
    format!(
        "{} · {} {}",
        measure.label,
        language(french, "Inventory", "Inventaire"),
        measure.id
    )
}

fn summary(measure: &Measure, french: bool) -> String {
    let totals = measure.totals;
    let result = format!(
        "{} · {} {} · {} {}",
        bytes(totals.known_bytes, french),
        totals.files,
        language(french, "files", "fichiers"),
        totals.directories,
        language(french, "folders", "dossiers")
    );
    if totals.coverage() == sortsize_core::inventory_contract::ScopeCoverage::Complete {
        result
    } else {
        format!(
            "{result} · {}",
            language(french, "Partial inventory", "Inventaire partiel")
        )
    }
}

fn compare_rows(comparison: &Comparison, french: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    for (title, measure) in [
        (
            language(french, "Earlier inventory", "Inventaire précédent"),
            &comparison.before,
        ),
        (
            language(french, "Later inventory", "Inventaire suivant"),
            &comparison.after,
        ),
    ] {
        rows.push(Row {
            title: title.into(),
            subtitle: saved_label(measure, french),
            value: bytes(measure.totals.known_bytes, french),
            ..Row::default()
        });
    }
    for (title, count) in [
        (
            language(french, "New files", "Nouveaux fichiers"),
            comparison.added_files,
        ),
        (
            language(
                french,
                "Files absent from the newer inventory",
                "Fichiers absents du nouvel inventaire",
            ),
            comparison.removed_files,
        ),
        (
            language(french, "Metadata changes", "Métadonnées modifiées"),
            comparison.changed_files,
        ),
        (
            language(french, "Uncertain changes", "Changements incertains"),
            comparison.uncertain_files,
        ),
    ] {
        rows.push(Row {
            title: title.into(),
            value: count.to_string(),
            ..Row::default()
        });
    }
    rows
}

fn bytes(count: u128, french: bool) -> String {
    let labels = if french {
        ["o", "Kio", "Mio", "Gio", "Tio", "Pio", "Eio"]
    } else {
        ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"]
    };
    let mut unit = 0;
    let mut factor = 1u128;
    while unit + 1 < labels.len() && count >= factor * 1024 {
        unit += 1;
        factor *= 1024;
    }
    let label = labels[unit];
    if unit == 0 {
        format!("{count} {label}")
    } else {
        let decimal = language(french, ".", ",");
        format!(
            "{}{decimal}{} {label}",
            count / factor,
            (count % factor) * 10 / factor
        )
    }
}

fn language<'a>(french: bool, english: &'a str, translation: &'a str) -> &'a str {
    if french { translation } else { english }
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(super) fn run(
    bridge: std::result::Result<Bridge, PlatformError>,
) -> std::result::Result<(), slint::PlatformError> {
    let window = TabletWindow::new()?;
    let version = env!("CARGO_PKG_VERSION");
    window.set_product_version(version.into());
    window.set_license_notice(
        include_str!("legal-notice-en.txt")
            .replace("@VERSION@", version)
            .into(),
    );
    window.set_license_text(include_str!("../../../LICENSE").into());
    let controller = match bridge.map_err(message).and_then(Controller::new) {
        Ok(controller) => Rc::new(RefCell::new(controller)),
        Err(error) => {
            window.set_status_text(error.into());
            return window.run();
        }
    };
    controller.borrow_mut().refresh(&window);

    macro_rules! wire {
        ($signal:ident, |$state:ident, $window:ident $(, $arg:ident)*| $body:expr) => {{
            let state = controller.clone();
            let weak = window.as_weak();
            window.$signal(move |$($arg),*| {
                if let Some($window) = weak.upgrade() {
                    let mut controller = state.borrow_mut();
                    let $state = &mut *controller;
                    let result: Result<()> = $body;
                    if let Err(error) = result {
                        $state.show(&$window, error);
                    }
                }
            });
        }};
    }

    wire!(on_choose_source, |state, view| state.choose(&view));
    wire!(on_scan_volume, |state, view, id| state
        .scan_volume(&view, id.as_str()));
    wire!(on_start_scan, |state, view| state.start_scan(&view));
    wire!(on_cancel_scan, |state, view| {
        state.cancel(&view);
        Ok(())
    });
    wire!(on_resume_scan, |state, view| state.resume_scan(&view));
    wire!(on_select_view, |state, view, index| {
        state.select_view(&view, View::from_index(index));
        Ok(())
    });
    wire!(on_open_row, |state, view, key| state
        .open_row(&view, key.as_str()));
    wire!(on_go_up, |state, view| {
        state.go_up(&view);
        Ok(())
    });
    wire!(on_change_page, |state, view, forward| {
        state.change_page(&view, forward);
        Ok(())
    });
    wire!(on_filter_changed, |state, view, filter| {
        state.set_filter(&view, filter.as_str());
        Ok(())
    });
    wire!(on_add_condition, |state, view| {
        state.add_condition(&view);
        Ok(())
    });
    wire!(on_remove_condition, |state, view, index| {
        state.remove_condition(&view, index);
        Ok(())
    });
    wire!(on_toggle_except, |state, view, index| {
        state.toggle_except(&view, index);
        Ok(())
    });
    wire!(on_apply_conditions, |state, view| state
        .apply_conditions(&view));
    wire!(on_clear_conditions, |state, view| {
        state.clear_conditions(&view);
        Ok(())
    });
    wire!(on_start_duplicates, |state, view| state
        .start_duplicates(&view));
    wire!(on_save_inventory, |state, view| state.save(&view));
    wire!(on_export_inventory, |state, view| state
        .select_report_destination(&view));
    wire!(on_compare_inventory, |state, view| state.compare(&view));
    wire!(on_preferences_changed, |state, view, dark, french| state
        .preferences(&view, dark, french));

    let weak = window.as_weak();
    let polling = controller.clone();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(80), move || {
        if let Some(window) = weak.upgrade() {
            polling.borrow_mut().poll(&window);
        }
    });
    let result = window.run();
    timer.stop();
    controller.borrow().cancel(&window);
    result
}
