//! Bouton « Exporter… » des résultats de recherche et de doublons (E06).
//! Le dialogue s'ouvre hors du fil de l'interface ; l'écriture a lieu dans le
//! fil qui détient les résultats ; ici, seulement l'aller et le retour.
use super::result_export::{Content, Outcome, Request};
use super::*;

#[derive(Default)]
pub(super) struct State {
    picker: Option<(Content, i32, crate::folder_picker::FolderPicker)>,
    pending: Option<Arc<Mutex<Option<Outcome>>>>,
}

impl Host {
    pub(super) fn start_export(&mut self, w: &SortSizeWindow) {
        if self.export.picker.is_some() || self.export.pending.is_some() || w.get_choosing_folder()
        {
            return;
        }
        let (content, token, name) = if w.get_duplicate_mode() > 0 {
            (Content::Duplicates, 0, "Bunny-and-Size-doublons.csv")
        } else {
            match self.search_current.as_ref() {
                Some(p) if !p.busy && !p.duplicates && p.matches > 0 => {
                    (Content::Search, p.token, "Bunny-and-Size-recherche.csv")
                }
                _ => {
                    w.set_search_export_note(tr!("No results to export.").into());
                    return;
                }
            }
        };
        let dialog = rfd::FileDialog::new()
            .set_title(tr!("Export the results"))
            .set_parent(&w.window().window_handle())
            .set_file_name(name)
            .add_filter(tr!("CSV (spreadsheet)"), &["csv"])
            .add_filter(tr!("JSON Lines"), &["jsonl"])
            .add_filter(tr!("Excel workbook"), &["xlsx"]);
        match crate::folder_picker::FolderPicker::start(move || dialog.save_file()) {
            Ok(picker) => {
                self.export.picker = Some((content, token, picker));
                w.set_search_export_note("".into());
            }
            Err(error) => w.set_search_export_note(
                tr_format!("Export failed: {}", error).into(),
            ),
        }
    }

    pub(super) fn poll_export(&mut self, w: &SortSizeWindow) {
        if let Some(result) = self.export.picker.as_ref().and_then(|(_, _, p)| p.poll()) {
            let (content, token, _) = self.export.picker.take().unwrap();
            if let Ok(Some(path)) = result {
                let outcome = Arc::new(Mutex::new(None));
                let request = Request {
                    token,
                    path,
                    outcome: outcome.clone(),
                };
                let sent = match content {
                    Content::Search => {
                        self.service.lane.lock().unwrap().search_export = Some(request);
                        service::notify(&self.service.lane);
                        true
                    }
                    Content::Duplicates => self.export_duplicates(request),
                };
                if sent {
                    self.export.pending = Some(outcome);
                    w.set_search_export_note(tr!("Export in progress…").into());
                } else {
                    w.set_search_export_note(tr!("No results to export.").into());
                }
            }
        }
        let finished = self
            .export
            .pending
            .as_ref()
            .and_then(|outcome| outcome.lock().unwrap().take());
        if let Some(outcome) = finished {
            self.export.pending = None;
            let note = match outcome {
                Outcome::Done {
                    path,
                    records,
                    complete,
                } => {
                    let mut text = tr_format!(
                        "{} results exported to {}",
                        crate::number_format::integer(u128::from(records)),
                        label(&path)
                    );
                    if !complete {
                        text.push_str(tr!(" · Partial"));
                    }
                    text
                }
                Outcome::Failed(message) => tr_format!("Export failed: {}", message),
            };
            w.set_search_export_note(note.into());
        }
    }
}
