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

/// What the export line says, kept so it can be written in another language.
#[derive(Clone)]
enum Note {
    NoResults,
    Running,
    Finished(Outcome),
}

thread_local! {
    /// The note last shown, on the UI thread.
    static SHOWN: std::cell::RefCell<Option<Note>> = const { std::cell::RefCell::new(None) };
}

fn note_text(note: &Note) -> String {
    match note {
        Note::NoResults => tr!("No results to export.").into(),
        Note::Running => tr!("Export in progress…").into(),
        Note::Finished(Outcome::Done {
            path,
            records,
            complete,
        }) => {
            let mut text = tr_format!(
                "{} results exported to {}",
                crate::number_format::integer(u128::from(*records)),
                label(path)
            );
            if !complete {
                text.push_str(tr!(" · Partial"));
            }
            text
        }
        Note::Finished(Outcome::Failed(message)) => tr_format!("Export failed: {}", message),
    }
}

fn show(w: &SortSizeWindow, note: Note) {
    w.set_search_export_note(note_text(&note).into());
    SHOWN.with_borrow_mut(|shown| *shown = Some(note));
}

/// Writes the note on screen again after a language change, inside the new
/// presentation. A note that was cleared does not come back.
pub(crate) fn retranslate(w: &SortSizeWindow) {
    if w.get_search_export_note().is_empty() {
        return;
    }
    SHOWN.with_borrow(|shown| {
        if let Some(note) = shown {
            w.set_search_export_note(note_text(note).into());
        }
    });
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
                    show(w, Note::NoResults);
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
            Err(error) => show(w, Note::Finished(Outcome::Failed(error.to_string()))),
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
                    show(w, Note::Running);
                } else {
                    show(w, Note::NoResults);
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
            show(w, Note::Finished(outcome));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestPlatform(Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);
    impl slint::platform::Platform for TestPlatform {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn a_language_change_translates_the_export_note_on_screen() {
        crate::test_gate::hold();
        let adapter = slint::platform::software_renderer::MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        );
        slint::platform::set_platform(Box::new(TestPlatform(adapter))).unwrap();
        let (window, controller) =
            crate::new_session(Default::default(), Some("en".into())).unwrap();
        {
            let _scope = controller.borrow().presentation.enter();
            show(
                &window,
                Note::Finished(Outcome::Done {
                    path: "/tmp/essai.csv".into(),
                    records: 2,
                    complete: false,
                }),
            );
        }
        let english = window.get_search_export_note();
        assert!(english.starts_with("2 results exported to"), "{english}");
        window.invoke_set_language(2);
        let french = window.get_search_export_note();
        assert!(french.starts_with("2 résultats exportés vers"), "{french}");
        assert!(french.contains("essai.csv") && french.ends_with(" · Partiel"), "{french}");
        // A note cleared by a new search does not come back.
        window.set_search_export_note("".into());
        window.invoke_set_language(1);
        assert_eq!(window.get_search_export_note(), "");
    }
}
