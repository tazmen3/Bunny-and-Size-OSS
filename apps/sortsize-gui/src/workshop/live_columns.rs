//! Ephemeral enrichment of just the visible rows of a live Windows page.
mod worker;

use super::*;
use sortsize_core::live_properties::{LiveProperties, LivePropertyRequest, read_live_properties};
use sortsize_store::inventory::Kind;
use worker::{Demand, MAX_PATH_BYTES, Worker};

#[derive(Default)]
pub(super) struct State {
    worker: Worker,
    paused_fields: Option<LivePropertyRequest>,
}

impl State {
    pub fn invalidate(&mut self) {
        self.worker.interrupt();
        self.paused_fields = None;
    }

    pub fn cancel(&mut self, prefs: &crate::display_preferences::Preferences) {
        self.paused_fields = Some(worker::columns(|i| prefs.visible[i]));
        self.worker.interrupt();
    }
}

fn assign(target: &mut DetailRow, properties: &LiveProperties, units: crate::units::Units) {
    target.live_permissions = properties.permissions.as_deref().unwrap_or_default().into();
    target.live_file_version = properties.version.as_deref().unwrap_or_default().into();
    target.live_author = properties.author.as_deref().unwrap_or_default().into();
    target.live_last_saved = properties.last_saved.as_deref().unwrap_or_default().into();
    target.live_description = properties.description.as_deref().unwrap_or_default().into();
    target.live_ntfs_external = properties
        .ntfs_external
        .map(|n| units.format_file(n))
        .unwrap_or_default()
        .into();
}

fn update(page: &mut Prepared, model: &ModelRc<DetailRow>, i: usize, values: &LiveProperties) {
    if let (Some(base), Some(mut displayed)) = (page.details.get_mut(i), model.row_data(i)) {
        assign(base, values, page.units);
        // Owner resolution also patches this model. Preserve its latest label.
        assign(&mut displayed, values, page.units);
        model.set_row_data(i, displayed);
    }
}

impl Host {
    pub(super) fn poll_live_columns(
        &mut self,
        w: &SortSizeWindow,
        prefs: &crate::display_preferences::Preferences,
    ) {
        let state = &mut self.live_columns;
        let fields = worker::columns(|i| prefs.visible[i]);
        if fields == LivePropertyRequest::default() && state.worker.demand.is_none() {
            state.paused_fields = None;
            state.worker.drain(|_| {});
            return;
        }
        if state.paused_fields != Some(fields) {
            state.paused_fields = None;
        }
        let demand = self.current.as_ref().and_then(|page| {
            if fields == LivePropertyRequest::default()
                || state.paused_fields.is_some()
                || page.live_property_guard.is_none()
                || !self.owner_live_source
                || page.epoch != self.epoch
                || page.token != w.get_workshop_token()
                || self.pending_folder.is_some()
                || self.failed
                || w.get_cancelling()
                || w.get_top_visible()
                || w.get_search_visible()
                || w.get_smb_server_visible()
                || w.get_cache_visible()
                || w.get_preferences_open()
            {
                return None;
            }
            let rows = worker::visible_rows(
                -w.get_detail_scroll_y(),
                w.get_detail_viewport_height(),
                w.get_detail_row_height(),
                page.frame.rows.len(),
            );
            (!rows.is_empty()).then_some(Demand {
                epoch: page.epoch,
                token: page.token,
                rows,
                fields,
            })
        });
        if state.worker.demand != demand {
            if let Some(old) = &state.worker.demand
                && let Some(page) = self.current.as_mut().filter(|p| p.token == old.token)
                && w.get_workshop_token() == old.token
            {
                let model = w.get_details();
                for i in old.rows.clone() {
                    update(page, &model, i, &LiveProperties::default());
                }
            }
            state.worker.select(demand);
        }
        let Some(page) = self.current.as_mut() else {
            state.worker.drain(|_| {});
            return;
        };
        let model = w.get_details();
        state.worker.drain(|row| {
            if page
                .frame
                .rows
                .get(row.index)
                .is_some_and(|source| source.key == row.key)
            {
                update(page, &model, row.index, &row.properties);
            }
        });
        if !state.worker.needs_work() {
            return;
        }
        let demand = state.worker.demand.as_ref().unwrap();
        let guard = Arc::clone(page.live_property_guard.as_ref().unwrap());
        let mut path_budget = MAX_PATH_BYTES;
        let mut paths = Vec::new();
        for i in demand.rows.clone() {
            let row = &page.frame.rows[i];
            if row.kind != Kind::File && !(row.kind == Kind::Directory && fields.permissions) {
                continue;
            }
            if let Some(remaining) =
                path_budget.checked_sub(row.path.as_os_str().as_encoded_bytes().len())
            {
                path_budget = remaining;
                paths.push((i, row.key, row.path.clone()));
            }
        }
        state.worker.start(paths, move |path, cancel| {
            read_live_properties(&guard, path, fields, cancel)
        });
    }
}
