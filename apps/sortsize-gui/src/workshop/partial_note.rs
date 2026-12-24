//! RC4 (bilan 5): why the current folder's measure is partial, in plain words
//! and from facts the inventory already holds. No source access, no estimate.
use crate::UnreadFolderRow;
use sortsize_store::direct_tree::{UnreadFolders, UnreadReason};

/// Paths listed under the explanation; the counts above them stay exact.
pub(super) const SHOWN: usize = 50;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PartialNote {
    pub text: String,
    pub rows: Vec<UnreadFolderRow>,
    pub more: String,
    /// Every listed folder was refused: an administrator may read them.
    pub admin_hint: bool,
}

fn reason(reason: UnreadReason) -> &'static str {
    match reason {
        UnreadReason::AccessDenied => tr!("Access denied"),
        UnreadReason::ReadError => tr!("Read error or folder changed during the scan"),
        UnreadReason::Interrupted => tr!("Scan cancelled before this folder was read"),
        UnreadReason::NotRecorded => tr!("Reason not recorded in this measure"),
    }
}

/// `unread` covers the current folder's subtree; `unknown` counts its entries
/// of unknown size. `folder_partial` describes this folder, `scan_partial` the
/// whole scan. Empty while complete, or while a scan is still running.
pub(super) fn explain(
    unread: &UnreadFolders,
    unknown: u64,
    cancelled: bool,
    folder_partial: bool,
    scan_partial: bool,
    running: bool,
) -> PartialNote {
    let here = folder_partial || unread.listings != 0 || unread.pending != 0 || unknown != 0;
    if running || !(here || scan_partial) {
        return PartialNote::default();
    }
    if !here {
        // The heading says the scan is partial; this folder itself is whole.
        return PartialNote {
            text: if cancelled {
                tr!("Partial: scan cancelled; this folder was read completely.")
            } else {
                tr!("Partial: this folder was read completely; the items not read are elsewhere in the scan.")
            }
            .to_owned(),
            ..Default::default()
        };
    }
    let recorded_all = unread.folders.len() as u64 == unread.listings;
    let all_denied = unread.listings != 0
        && recorded_all
        && unread
            .folders
            .iter()
            .all(|(_, reason)| *reason == UnreadReason::AccessDenied);
    let mut parts = Vec::with_capacity(3);
    if unread.listings != 0 {
        parts.push(if all_denied {
            tr_count!(
                "{n} folder not read (access denied)",
                "{n} folders not read (access denied)",
                unread.listings
            )
        } else {
            tr_count!("{n} folder not read", "{n} folders not read", unread.listings)
        });
    }
    if cancelled {
        parts.push(if unread.pending != 0 {
            tr_count!(
                "scan cancelled, {n} folder not scanned",
                "scan cancelled, {n} folders not scanned",
                unread.pending
            )
        } else {
            tr!("scan cancelled before the end").to_owned()
        });
    }
    if unknown != 0 {
        parts.push(tr_count!(
            "{n} item of unknown size",
            "{n} items of unknown size",
            unknown
        ));
    }
    if parts.is_empty() {
        parts.push(tr!("some items could not be read").to_owned());
    }
    let rows = unread
        .folders
        .iter()
        .take(SHOWN)
        .map(|(path, why)| UnreadFolderRow {
            path: crate::tree::native_label(path).into(),
            reason: reason(*why).into(),
        })
        .collect::<Vec<_>>();
    let hidden = unread.listings.saturating_sub(rows.len() as u64);
    PartialNote {
        text: tr_format!("Partial: {}", parts.join(" · ")),
        more: if hidden == 0 || rows.is_empty() {
            String::new()
        } else {
            tr_count!(
                "and {n} other folder not read",
                "and {n} other folders not read",
                hidden
            )
        },
        admin_hint: rows
            .iter()
            .zip(&unread.folders)
            .any(|(_, (_, why))| *why == UnreadReason::AccessDenied),
        rows,
    }
}

/// Publish one note; the list stays closed until the user opens it.
pub(super) fn show(window: &crate::SortSizeWindow, note: &PartialNote) {
    use slint::{ModelRc, VecModel};
    window.set_partial_note(note.text.as_str().into());
    window.set_unread_more(note.more.as_str().into());
    window.set_unread_admin_hint(note.admin_hint);
    if note.rows.is_empty() {
        window.set_unread_open(false);
        window.set_unread_folders(ModelRc::default());
    } else {
        window.set_unread_folders(std::rc::Rc::new(VecModel::from(note.rows.clone())).into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{locale::Language, presentation::Context};
    use std::path::PathBuf;

    fn folders(reasons: &[UnreadReason]) -> UnreadFolders {
        UnreadFolders {
            listings: reasons.len() as u64,
            pending: 0,
            folders: reasons
                .iter()
                .enumerate()
                .map(|(i, r)| (PathBuf::from(format!("D:\\dossier-{i}")), *r))
                .collect(),
        }
    }

    #[test]
    fn partial_note_names_unread_folders_and_their_reason_without_estimates() {
        let _scope = Context {
            language: Language::English,
            ..Default::default()
        }
        .enter();
        // Complete, or still scanning: nothing to explain yet.
        assert_eq!(
            explain(&UnreadFolders::default(), 0, false, false, false, false),
            PartialNote::default()
        );
        let refused = folders(&[UnreadReason::AccessDenied, UnreadReason::AccessDenied]);
        assert_eq!(explain(&refused, 0, false, true, true, true), PartialNote::default());
        // D:\ in the RC3 test: two protected system folders.
        let note = explain(&refused, 0, false, true, true, false);
        assert_eq!(note.text, "Partial: 2 folders not read (access denied)");
        assert_eq!(note.rows.len(), 2);
        assert_eq!(note.rows[0].reason.as_str(), "Access denied");
        assert!(note.admin_hint);
        assert!(note.more.is_empty());
        // Mixed reasons: the count without a single cause; no admin advice
        // when no folder was refused.
        let mixed = folders(&[UnreadReason::ReadError, UnreadReason::Interrupted]);
        let note = explain(&mixed, 3, true, true, true, false);
        assert_eq!(
            note.text,
            "Partial: 2 folders not read · scan cancelled before the end · 3 items of unknown size"
        );
        assert!(!note.admin_hint);
        assert_eq!(
            note.rows[1].reason.as_str(),
            "Scan cancelled before this folder was read"
        );
        // A cancelled scan with folders never listed.
        let cancelled = UnreadFolders {
            pending: 1,
            ..Default::default()
        };
        assert_eq!(
            explain(&cancelled, 0, true, true, true, false).text,
            "Partial: scan cancelled, 1 folder not scanned"
        );
        // Unrecorded reason (saved measure): no claim about the cause.
        let saved = folders(&[UnreadReason::NotRecorded]);
        let note = explain(&saved, 0, false, true, true, false);
        assert_eq!(note.text, "Partial: 1 folder not read");
        assert!(!note.admin_hint);
        // Bounded paths, exact count: more unread folders than recorded.
        let mut many = folders(&[UnreadReason::AccessDenied; SHOWN + 5]);
        many.listings = 300;
        let note = explain(&many, 0, false, true, true, false);
        assert_eq!(note.rows.len(), SHOWN);
        assert_eq!(note.text, "Partial: 300 folders not read");
        assert_eq!(note.more, "and 250 other folders not read");
        // Partial without any recorded cause still says so.
        assert_eq!(
            explain(&UnreadFolders::default(), 0, false, true, true, false).text,
            "Partial: some items could not be read"
        );
        // A whole subfolder of a partial scan: the heading's "Partial" is
        // explained without inventing a cause for this folder.
        assert_eq!(
            explain(&UnreadFolders::default(), 0, false, false, true, false).text,
            "Partial: this folder was read completely; the items not read are elsewhere in the scan."
        );
        assert_eq!(
            explain(&UnreadFolders::default(), 0, true, false, true, false).text,
            "Partial: scan cancelled; this folder was read completely."
        );
    }

    #[test]
    fn partial_note_reads_naturally_in_french() {
        let _scope = Context {
            language: Language::French,
            ..Default::default()
        }
        .enter();
        let refused = folders(&[UnreadReason::AccessDenied, UnreadReason::AccessDenied]);
        let note = explain(&refused, 0, false, true, true, false);
        assert_eq!(note.text, "Partiel : 2 dossiers non lus (accès refusé)");
        assert_eq!(note.rows[0].reason.as_str(), "Accès refusé");
        let one = folders(&[UnreadReason::AccessDenied]);
        assert_eq!(
            explain(&one, 0, false, true, true, false).text,
            "Partiel : 1 dossier non lu (accès refusé)"
        );
    }
}
