//! Owner names of the search table and of its owner list (RC4, E08). One
//! bounded coordinator resolves each distinct owner once, only while owner
//! names are enabled; native identities remain the criteria.
use super::*;
use slint::Model;
use sortsize_core::{
    MetadataValue, NativeOwnerId, ValueAccuracy,
    resources::{Category, Governor},
};

/// Owners listed in the search panel, at most.
pub(super) const OWNER_CHOICES: usize = 64;

fn known(id: NativeOwnerId) -> MetadataValue<NativeOwnerId> {
    MetadataValue::Known {
        value: id,
        accuracy: ValueAccuracy::Exact,
    }
}

impl Host {
    /// Asks the worker serving the inventory for its distinct owners.
    pub(super) fn request_owner_choices(&mut self) {
        self.search_owner_serial = self.search_owner_serial.wrapping_add(1);
        let mut lane = self.service.lane.lock().unwrap();
        lane.search_owner_list = Some(self.search_owner_serial);
        lane.search_owner_choices = None;
    }

    /// Resolved name when names are enabled and known, else the identity.
    fn owner_label(&self, w: &SortSizeWindow, id: NativeOwnerId) -> slint::SharedString {
        if w.get_resolve_owner()
            && let Some(label) = crate::owner_view::label_for(&self.search_owner_names, id)
        {
            return label.clone();
        }
        crate::owner_view::fallback(known(id))
    }

    pub(super) fn name_owners(
        &self,
        w: &SortSizeWindow,
        owners: &[MetadataValue<NativeOwnerId>],
        columns: &mut [crate::SearchResultRow],
    ) {
        for (cell, owner) in columns.iter_mut().zip(owners) {
            if let MetadataValue::Known { value, .. } = owner {
                cell.owner = self.owner_label(w, *value);
            }
        }
    }

    /// The owner list of the panel, by name, keeping the chosen owner.
    fn show_owner_choices(&self, w: &SortSizeWindow) {
        let selected = usize::try_from(w.get_search_owner_index())
            .ok()
            .filter(|i| *i > 0)
            .and_then(|i| w.get_search_owner_ids().row_data(i))
            .unwrap_or_default();
        let mut choices: Vec<(slint::SharedString, slint::SharedString)> = self
            .search_owner_choices
            .iter()
            .map(|id| {
                (
                    self.owner_label(w, *id),
                    slint::SharedString::from(
                        sortsize_owner_resolution::owner_id_text(*id).unwrap_or_default(),
                    ),
                )
            })
            .filter(|(_, id)| !id.is_empty())
            .collect();
        choices.sort_by(|a, b| {
            a.0.to_lowercase()
                .cmp(&b.0.to_lowercase())
                .then_with(|| a.1.cmp(&b.1))
        });
        let mut labels = vec![slint::SharedString::from(tr!("Any owner"))];
        let mut ids = vec![slint::SharedString::default()];
        for (label, id) in choices {
            labels.push(label);
            ids.push(id);
        }
        if !selected.is_empty() && !ids.contains(&selected) {
            labels.push(selected.clone());
            ids.push(selected.clone());
        }
        let index = ids.iter().position(|id| *id == selected).unwrap_or(0);
        w.set_search_owner_labels(Rc::new(VecModel::from(labels)).into());
        w.set_search_owner_ids(Rc::new(VecModel::from(ids)).into());
        w.set_search_owner_index(index as i32);
        w.set_search_owner_note(
            if self.search_owner_more {
                tr_format!("Only the first {} owners are listed.", OWNER_CHOICES)
            } else if self.search_owner_choices.is_empty() {
                tr!("No owner is recorded in this inventory.").into()
            } else {
                String::new()
            }
            .into(),
        );
    }

    /// Resolves the owners shown, on the table page and in the list.
    pub(super) fn request_owner_names(&mut self, w: &SortSizeWindow) {
        if !w.get_resolve_owner() {
            return;
        }
        let mut visible: Vec<NativeOwnerId> = self.search_owner_choices.clone();
        if let Some(page) = &self.search_current {
            visible.extend(page.owners.iter().filter_map(|owner| match owner {
                MetadataValue::Known { value, .. } => Some(*value),
                _ => None,
            }));
        }
        visible.retain(|id| crate::owner_view::label_for(&self.search_owner_names, *id).is_none());
        visible.sort_unstable_by(|a, b| crate::owner_view::compare_id(*a, *b));
        visible.dedup_by(|a, b| crate::owner_view::compare_id(*a, *b).is_eq());
        if visible.is_empty() {
            return;
        }
        if self.search_owner_task.is_none() {
            let Some(memory) = Governor::global().reserve(Category::Queries, 2 * 1024 * 1024, None)
            else {
                return;
            };
            let provider = Arc::new(sortsize_owner_resolution::SystemOwnerLookup::new(
                sortsize_owner_resolution::SystemProviderConsent::AllowPotentialNetworkLookup,
            ));
            match crate::owner_view::Task::start(provider) {
                Ok(task) => {
                    self.search_owner_task = Some(task);
                    self.search_owner_memory = Some(memory);
                }
                Err(_) => return,
            }
        }
        self.search_owner_page = self.search_owner_page.wrapping_add(1);
        if let Some(task) = self.search_owner_task.as_mut() {
            task.request(crate::owner_view::Request {
                generation: 0,
                page: self.search_owner_page,
                enabled: true,
                data: Some(Arc::new(crate::owner_view::OwnerData {
                    owners: Box::default(),
                    ranges: Box::default(),
                    children: Box::default(),
                    directories: Box::default(),
                })),
                visible,
                sort: None,
            });
        }
    }

    /// Names the worker sorts the Owner column by: none while owner names
    /// are off, so the column then sorts by identity, as it shows them.
    fn share_owner_labels(&self, w: &SortSizeWindow) {
        let labels = if w.get_resolve_owner() {
            self.search_owner_names
                .iter()
                .map(|name| sortsize_store::inventory::ordered::OwnerLabel {
                    owner: name.id,
                    label: name.label.to_string(),
                })
                .collect()
        } else {
            Vec::new()
        };
        self.service.lane.lock().unwrap().search_owner_labels = labels;
    }

    /// Owner list from the worker, names from the coordinator, and a new
    /// rendering when owner names are switched on or off.
    pub(super) fn poll_search_owners(&mut self, w: &SortSizeWindow) {
        let mut changed = false;
        let choices = self
            .service
            .lane
            .try_lock()
            .ok()
            .and_then(|mut lane| lane.search_owner_choices.take());
        if let Some((serial, (owners, more))) = choices
            && serial == self.search_owner_serial
        {
            self.search_owner_choices = owners;
            self.search_owner_more = more;
            changed = true;
            self.request_owner_names(w);
        }
        if let Some(update) = self
            .search_owner_task
            .as_mut()
            .and_then(|task| task.poll().page)
            .filter(|update| update.page == self.search_owner_page)
        {
            let mut names = self.search_owner_names.clone();
            for name in update.names.iter() {
                match names.binary_search_by(|known| crate::owner_view::compare_id(known.id, name.id)) {
                    Ok(index) => names[index] = name.clone(),
                    Err(index) => names.insert(index, name.clone()),
                }
            }
            if names.len() != self.search_owner_names.len() || !update.names.is_empty() {
                self.search_owner_names = names;
                self.share_owner_labels(w);
                changed = true;
            }
        }
        let resolving = w.get_resolve_owner();
        if resolving != self.search_owner_resolving {
            self.search_owner_resolving = resolving;
            changed = true;
            self.share_owner_labels(w);
            if resolving {
                self.request_owner_names(w);
            }
        }
        if !changed {
            return;
        }
        self.show_owner_choices(w);
        if let Some(page) = &self.search_current {
            let model = w.get_search_rows();
            for (index, owner) in page.owners.iter().enumerate() {
                if let (MetadataValue::Known { value, .. }, Some(mut row)) =
                    (owner, model.row_data(index))
                {
                    let label = self.owner_label(w, *value);
                    if row.owner != label {
                        row.owner = label;
                        model.set_row_data(index, row);
                    }
                }
            }
        }
    }
}
