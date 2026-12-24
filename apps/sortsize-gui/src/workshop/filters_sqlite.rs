use super::*;

impl Active {
    /// A fast preview and its certified replacement can share occurrence IDs
    /// but own different scratch directories. Rebuild the derivative there.
    pub(in super::super) fn handoff_navigation_filter(
        &self,
        previous: Option<&Self>,
        lane: &Shared<Lane>,
    ) {
        let mut l = lane.lock().unwrap();
        if l.direct_view.is_some() || self.source_epoch != l.source_epoch {
            return;
        }
        let prior = previous.filter(|old| old.c == self.c && old.source_epoch == self.source_epoch);
        if l.filter_request.is_none() {
            l.filter_request = prior.and_then(|old| old.filter_applied.clone());
        }
        let pending = l.filter_request.as_ref().is_some_and(|r| {
            r.inventory == self.c.inventory
                && r.generation == self.c.generation
                && r.source == self.source_epoch
        });
        l.filter_feedback = Some((
            self.source_epoch,
            filters::Feedback {
                state: if pending { 1 } else { 0 },
                error: String::new(),
            },
        ));
    }

    pub(in super::super) fn advance_navigation_fold(
        &mut self,
    ) -> sortsize_store::inventory::Result<bool> {
        self.session
            .navigation_store(&self.filter_store)
            .folder_fold_step_at(self.c.generation, &mut self.fold, self._temporary.path())
    }

    pub(in super::super) fn update_navigation_filter(&mut self, lane: &Shared<Lane>) {
        let request = {
            let mut l = lane.lock().unwrap();
            if self.source_epoch != l.source_epoch || l.direct_view.is_some() {
                return;
            }
            l.filter_request.take().filter(|r| {
                r.source == self.source_epoch
                    && r.inventory == self.c.inventory
                    && r.generation == self.c.generation
            })
        };
        let Some(request) = request else { return };
        let cancelled = || {
            let l = lane.lock().unwrap();
            l.stop
                || self.source_epoch != l.source_epoch
                || l.direct_view.is_some()
                || l.filter_request.is_some()
        };
        let mut fold = FolderFold::default();
        let outcome = sortsize_core::view_filter::ViewFilter::compile(
            request.patterns.each_ref().map(String::as_str),
            request.syntax,
            request.hide_empty,
        )
        .and_then(|rules| {
            rules
                .map(|rules| {
                    let view = self
                        .session
                        .store()
                        .filtered_navigation(
                            self.c,
                            &self.root,
                            self._temporary.path(),
                            &rules,
                            cancelled,
                        )
                        .map_err(|e| e.to_string())?;
                    while !view
                        .store()
                        .folder_fold_step_at(self.c.generation, &mut fold, self._temporary.path())
                        .map_err(|e| e.to_string())?
                    {
                        if cancelled() {
                            return Err(tr!("Cancelled").to_owned());
                        }
                    }
                    Ok(view)
                })
                .transpose()
        });
        {
            let l = lane.lock().unwrap();
            if self.source_epoch != l.source_epoch || l.filter_request.is_some() {
                return;
            }
        }
        let (state, error) = match outcome {
            Ok(view) => {
                self.filter_store = view;
                self.filter_applied = self.filter_store.is_some().then_some(request);
                self.fold = fold;
                *self.folder_tree.borrow_mut() = Default::default();
                self.ordered = None;
                self.ordered_page = None;
                self.anchor = None;
                self.cursor = None;
                *self.next.borrow_mut() = None;
                self.pending_page = None;
                self.parent.entry = EntryId(0);
                self.force = true;
                (
                    if self.filter_store.is_some() { 2 } else { 0 },
                    String::new(),
                )
            }
            Err(error) => (3, error),
        };
        let mut l = lane.lock().unwrap();
        if self.source_epoch != l.source_epoch || l.filter_request.is_some() {
            return;
        }
        if state != 3 {
            l.desired_folder = None;
            l.desired_relative = None;
            l.top_scope = None;
            l.distribution_scope = None;
        }
        l.filter_feedback = Some((self.source_epoch, filters::Feedback { state, error }));
        drop(l);
        notify(lane);
    }
}
