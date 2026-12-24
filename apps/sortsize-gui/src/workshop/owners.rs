//! Account names for owners, looked up by the bounded owner coordinator only
//! while "Show account names" is ticked (on by default, remembered).
use super::*;
use sortsize_core::{
    MetadataValue, NativeOwnerId,
    resources::{Category, Governor, Reservation},
};
use sortsize_owner_resolution::{
    LookupLimits, OwnerLookup, OwnerNameResolution, SystemOwnerLookup, SystemProviderConsent,
};
struct BudgetedLookup {
    inner: Box<dyn OwnerLookup>,
    _memory: Arc<Reservation>,
}
impl OwnerLookup for BudgetedLookup {
    fn lookup(&self, id: NativeOwnerId, limits: LookupLimits) -> OwnerNameResolution {
        self.inner.lookup(id, limits)
    }
}

/// A coordinator over the provider of this platform: on Linux the local
/// account files only when the window asks for local resolution; elsewhere
/// the system, which may ask a domain controller about a domain account. The
/// coordinator bounds pending work and never blocks the UI thread; an owner
/// without an answer keeps its identifier.
fn start_task(w: &SortSizeWindow) -> Option<crate::owner_view::Task> {
    let memory = Governor::global().reserve(Category::Queries, 2 * 1024 * 1024, None)?;
    #[cfg(target_os = "linux")]
    let inner: Box<dyn OwnerLookup> = if w.get_local_owner_resolution() {
        Box::new(sortsize_owner_resolution::LocalLinuxOwnerLookup)
    } else {
        Box::new(SystemOwnerLookup::new(
            SystemProviderConsent::AllowPotentialNetworkLookup,
        ))
    };
    #[cfg(not(target_os = "linux"))]
    let inner: Box<dyn OwnerLookup> = {
        let _ = w;
        Box::new(SystemOwnerLookup::new(
            SystemProviderConsent::AllowPotentialNetworkLookup,
        ))
    };
    crate::owner_view::Task::start(Arc::new(BudgetedLookup {
        inner,
        _memory: Arc::new(memory),
    }))
    .ok()
}

/// Names of the owners listed by the Distribution, sorted by identifier.
#[derive(Default)]
pub(super) struct DistributionOwners {
    task: Option<crate::owner_view::Task>,
    requested: Option<Vec<NativeOwnerId>>,
    page: u64,
    names: Arc<[crate::owner_view::DisplayOwner]>,
}
impl DistributionOwners {
    /// Shown label of each listed owner; `None` while names are not shown.
    pub(super) fn labels(&self, ids: &[NativeOwnerId], fallback: &[String]) -> Option<Vec<String>> {
        self.task.as_ref()?;
        Some(
            ids.iter()
                .enumerate()
                .map(|(i, id)| {
                    crate::owner_view::label_for(&self.names, *id)
                        .map(|label| label.to_string())
                        .unwrap_or_else(|| fallback.get(i).cloned().unwrap_or_default())
                })
                .collect(),
        )
    }
}

impl Host {
    fn distribution_owner_ids(&self) -> Vec<NativeOwnerId> {
        match self
            .current
            .as_ref()
            .and_then(|page| page.distribution.as_ref())
            .map(|page| &page.state)
        {
            Some(service::DistributionState::Ready(d)) => d.owners.iter().map(|g| g.key).collect(),
            _ => Vec::new(),
        }
    }

    /// Keeps the Distribution "By owner" in step with "Show account names".
    fn poll_distribution_owners(&mut self, w: &SortSizeWindow) {
        let wanted = w.get_resolve_owner()
            && w.get_distribution_visible()
            && w.get_distribution_mode() == 3;
        let ids = if wanted {
            self.distribution_owner_ids()
        } else {
            Vec::new()
        };
        if ids.is_empty() {
            let state = &mut self.distribution_owners;
            if state.task.take().is_some() {
                state.requested = None;
                state.names = Arc::default();
                self.render_distribution(w);
            }
            return;
        }
        let state = &mut self.distribution_owners;
        if state.task.is_none() {
            let Some(task) = start_task(w) else {
                return;
            };
            state.task = Some(task);
            state.requested = None;
        }
        let Some(task) = state.task.as_mut() else {
            return;
        };
        if state.requested.as_ref() != Some(&ids) {
            // Same generation: names already found stay in the provider cache.
            state.page = state.page.wrapping_add(1);
            state.names = Arc::default();
            task.request(crate::owner_view::Request {
                generation: 1,
                page: state.page,
                enabled: true,
                data: Some(Arc::new(crate::owner_view::OwnerData {
                    owners: Box::default(),
                    ranges: Box::default(),
                    children: Box::default(),
                    directories: Box::default(),
                })),
                visible: ids.clone(),
                sort: None,
            });
            state.requested = Some(ids);
        }
        let page = state.page;
        if let Some(update) = task.poll().page.filter(|p| p.page == page) {
            self.distribution_owners.names = update.names;
            self.render_distribution(w);
        }
    }

    pub(super) fn poll_owners(&mut self, w: &SortSizeWindow) {
        self.poll_distribution_owners(w);
        #[cfg(any(windows, target_os = "linux"))]
        if w.get_targeted_owner() {
            // A live source shows the owner read now for each visible row.
            self.poll_windows_owners(w);
            if self.owner_live_source {
                return;
            }
            // A saved measure shows the owners recorded by its scan: their
            // identifiers get names below, never live values.
        }
        let enabled = w.get_resolve_owner();
        let Some(current) = self.current.as_ref().filter(|p| p.epoch == self.epoch) else {
            return;
        };
        let request = (self.epoch, current.token, enabled);
        if self.owner_request != Some(request) {
            if enabled && self.owner_task.is_none() {
                match start_task(w) {
                    Some(task) => self.owner_task = Some(task),
                    None => {
                        w.set_owner_status(
                            crate::presentation::OwnerStatus::Unavailable
                                .render()
                                .into(),
                        );
                        return;
                    }
                }
            }
            if let Some(task) = self.owner_task.as_mut() {
                let owners = current.owners.clone().into_boxed_slice();
                let visible = owners
                    .iter()
                    .filter_map(|p| match p.id {
                        MetadataValue::Known { value, .. } => Some(value),
                        _ => None,
                    })
                    .collect();
                let n = owners.len();
                let data = crate::owner_view::OwnerData {
                    owners,
                    ranges: vec![0..0; n].into_boxed_slice(),
                    children: Vec::new().into_boxed_slice(),
                    directories: current
                        .frame
                        .rows
                        .iter()
                        .map(|r| r.kind == sortsize_store::inventory::Kind::Directory)
                        .collect::<Vec<_>>()
                        .into_boxed_slice(),
                };
                task.request(crate::owner_view::Request {
                    generation: self.epoch,
                    page: current.token as u64,
                    enabled,
                    data: Some(Arc::new(data)),
                    visible,
                    sort: None,
                });
            }
            self.owner_request = Some(request);
            if enabled {
                w.set_owner_status(crate::presentation::OwnerStatus::Resolving.render().into());
            }
            if !enabled {
                self.owner_names = Arc::default();
                self.owner_names_tag = None;
                patch_owners(w, &current.owners, |o| crate::owner_view::fallback(o.id));
                w.set_owner_status(crate::presentation::OwnerStatus::Idle.render().into());
            }
        }
        let Some(task) = self.owner_task.as_mut() else {
            return;
        };
        if let Some(p) = task
            .poll()
            .page
            .filter(|p| enabled && p.generation == self.epoch && p.page == current.token as u64)
        {
            self.owner_names = p.names.clone();
            self.owner_names_tag = Some((self.epoch, current.token));
            patch_owners(w, &current.owners, |o| match o.id {
                MetadataValue::Known { value, .. } => crate::owner_view::label_for(&p.names, value)
                    .cloned()
                    .unwrap_or_else(|| crate::owner_view::fallback(o.id)),
                _ => crate::owner_view::fallback(o.id),
            });
            w.set_owner_status(
                crate::presentation::OwnerStatus::Page {
                    pending: p.pending,
                    waiting: p.waiting_for_previous,
                }
                .render()
                .into(),
            );
        }
    }
}

/// Owner cells only, in place: the page, its selection and scroll stay.
fn patch_owners(
    w: &SortSizeWindow,
    owners: &[sortsize_core::EntryOwner],
    label: impl Fn(&sortsize_core::EntryOwner) -> slint::SharedString,
) {
    use slint::Model;
    let model = w.get_details();
    for (i, owner) in owners.iter().enumerate() {
        if let Some(mut row) = model.row_data(i) {
            let text = label(owner);
            if row.owner != text {
                row.owner = text;
                model.set_row_data(i, row);
            }
        }
    }
}
