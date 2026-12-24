//! One debounced folder-contents request, independent of navigation and selection.
use super::*;
use sortsize_store::inventory::Result;
use std::time::{Duration, Instant};

const PREVIEW_DELAY: Duration = Duration::from_millis(220);
pub(super) const NAMES: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    epoch: u64,
    key: EntryKey,
    revision: Revision,
}

enum Answer {
    Observed(String),
    Unavailable,
}

#[derive(Default)]
pub(super) struct Mailbox {
    target: Option<(Target, Instant)>,
    answer: Option<Answer>,
}

impl Host {
    pub(super) fn poll_folder_preview(&self, window: &SortSizeWindow) {
        let target = self.current.as_ref().and_then(|page| {
            if self.epoch != page.epoch
                || window.get_touch_mode()
                || window.get_search_visible()
                || window.get_top_visible()
                || window.get_cache_visible()
                || window.get_sidebar_collapsed()
            {
                return None;
            }
            let index = usize::try_from(window.get_tree_preview_index()).ok()?;
            let folder_tree::TreeTarget::Folder { key, .. } = page.folder_keys.get(index)? else {
                return None;
            };
            Some(Target {
                epoch: page.epoch,
                key: *key,
                revision: page.frame.stamp.revision,
            })
        });
        let mut lane = self.service.lane.lock().unwrap();
        let mailbox = &mut lane.tree_preview;
        if mailbox.target.map(|(current, _)| current) != target {
            mailbox.target = target.map(|t| (t, Instant::now()));
            mailbox.answer = None;
        }
        let (state, content) = match &mailbox.answer {
            Some(Answer::Observed(text)) => (2, text.as_str()),
            Some(Answer::Unavailable) => (3, ""),
            None => (i32::from(target.is_some()), ""),
        };
        let changed_text =
            (window.get_tree_preview_text().as_str() != content).then(|| content.into());
        drop(lane);
        if let Some(text) = changed_text {
            window.set_tree_preview_text(text);
        }
        if window.get_tree_preview_state() != state {
            window.set_tree_preview_state(state);
        }
    }
}

pub(super) fn serve(
    lane: &Shared<service::Lane>,
    epoch: u64,
    c: AcquisitionContext,
    read: impl FnOnce(EntryKey) -> Result<(Vec<PathBuf>, bool)>,
) {
    let target = {
        let lane = lane.lock().unwrap();
        let mailbox = &lane.tree_preview;
        let Some((target, since)) = mailbox.target else {
            return;
        };
        if mailbox.answer.is_some()
            || since.elapsed() < PREVIEW_DELAY
            || target.epoch != epoch
            || target.key.inventory != c.inventory
            || target.key.generation != c.generation
        {
            return;
        }
        target
    };
    let answer = read(target.key)
        .map(|(names, more)| {
            let mut lines = names
                .iter()
                .take(NAMES)
                .map(|name| {
                    let label =
                        crate::tree::native_label(name.file_name().map(Path::new).unwrap_or(name));
                    let mut chars = label.chars();
                    let mut shown: String = chars
                        .by_ref()
                        .take(80)
                        .map(|ch| if ch.is_control() { '�' } else { ch })
                        .collect();
                    if chars.next().is_some() {
                        shown.push('…');
                    }
                    shown
                })
                .collect::<Vec<_>>();
            if more {
                lines.push("…".to_owned());
            }
            Answer::Observed(lines.join("\n"))
        })
        .unwrap_or(Answer::Unavailable);
    let mut lane = lane.lock().unwrap();
    if lane
        .tree_preview
        .target
        .is_some_and(|(current, _)| current == target)
    {
        lane.tree_preview.answer = Some(answer);
    }
}
