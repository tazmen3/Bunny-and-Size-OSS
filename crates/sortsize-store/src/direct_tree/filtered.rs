//! Private navigation indexes over shared immutable observations. Original
//! occurrence IDs survive both passes, including holes left by exclusions.
use super::*;
use sortsize_core::{CancellationToken, view_filter::ViewFilter};

const EXCLUDED: u32 = 0;
const INCLUDED: u32 = 1;
const ANCESTOR: u32 = 2;

impl DirectTree {
    pub fn visible_entry(&self, id: EntryId) -> Result<bool> {
        Ok(self.node(id)?.record != u64::MAX)
    }

    pub fn filtered_view(&self, rules: &ViewFilter, cancel: &CancellationToken) -> Result<Self> {
        if !self.finished || self.filtered_entries.is_some() {
            return Err(Error::Contract(
                "filter requires a finished source inventory",
            ));
        }
        let mut view = Self::with_budget(
            self.root.clone(),
            &self.scratch,
            self.disk.clone(),
            self.governor.clone(),
        )?;
        view.spool = self.spool.share_records()?;
        view.root_accessed = self.root_accessed;
        view.filtered_entries = Some(0);
        view.finished = true;
        view.revision = self.revision;
        view.errors = self.errors;
        view.denied = self.denied;
        view.detached = self.detached;
        view.duplicates = self.duplicates;
        view.observations = self.observations;
        let root = cleared(self.directory(EntryId(0))?);
        view.directories.edit(0, |directory| *directory = root)?;
        view.nodes.edit(0, |root| {
            root.same_hash = if rules.includes_all() {
                INCLUDED
            } else {
                ANCESTOR
            }
        })?;
        let mut parent_path = None;
        for id in 1..self.nodes.len as u32 {
            interrupted(cancel)?;
            let mut node = self.node(EntryId(id.into()))?;
            let inherited = view.node(EntryId(node.parent.into()))?.same_hash;
            // same_hash is unused in a finished tree. Keep the inclusion state
            // there until the reverse pass has finished folding all children.
            node.same_hash = if inherited == EXCLUDED {
                EXCLUDED
            } else {
                let path = match &mut parent_path {
                    Some((id, path)) if *id == node.parent => path,
                    slot => {
                        &mut slot
                            .insert((node.parent, self.path(EntryId(node.parent.into()))?))
                            .1
                    }
                };
                let mut relative = path
                    .strip_prefix(&self.root)
                    .map_err(|_| invalid_entry())?
                    .to_owned();
                let name = self.record_name(&node)?;
                relative.push(native_component(&name)?);
                let (include, exclude) = rules.matches(&self.root, &relative);
                if exclude {
                    EXCLUDED
                } else if include || inherited == INCLUDED {
                    INCLUDED
                } else {
                    ANCESTOR
                }
            };
            node.previous = NONE;
            node.next = NONE;
            if node.directory != NONE {
                let directory = self.directory(EntryId(id.into()))?;
                view.directories.reserve(1)?;
                view.directories.push(cleared(directory))?;
            }
            view.nodes.reserve(1)?;
            view.nodes.push(node)?;
        }
        for id in (1..self.nodes.len as u32).rev() {
            interrupted(cancel)?;
            let node = view.node(EntryId(id.into()))?;
            let directory = if node.directory != NONE {
                view.directories.get(node.directory)?
            } else {
                None
            };
            let keep = match directory {
                Some(dir) => {
                    node.same_hash != EXCLUDED
                        && (dir.first != NONE
                            || (node.same_hash == INCLUDED
                                && (!rules.hide_empty
                                    || !dir.ended
                                    || dir.incomplete
                                    || dir.pending != 0
                                    || dir.incomplete_descendants != 0)))
                }
                None => node.same_hash == INCLUDED,
            };
            if !keep {
                view.nodes.edit(id, |n| n.record = u64::MAX)?;
                continue;
            }
            let mut delta = directory.map(|dir| dir.subtotal).unwrap_or_default();
            let (kind, logical) = self.spool.with_record(node.record, |bytes| {
                let row = spool::record(bytes)?;
                delta.observe(&row.observation, &row.properties);
                Ok((row.observation.kind, row.observation.logical))
            })?;
            if let (Kind::File, Some(size)) = (kind, logical) {
                view.remember_top(id, size);
            }
            view.prepend(id, node, delta)?;
            *view.filtered_entries.as_mut().unwrap() += 1;
        }
        Ok(view)
    }

    fn prepend(&mut self, id: u32, node: Node, delta: Subtotal) -> Result<()> {
        let parent = self.node(EntryId(node.parent.into()))?.directory;
        let directory = self.directories.get(parent)?.ok_or_else(invalid_entry)?;
        if directory.first != NONE {
            self.nodes
                .edit(directory.first, |next| next.previous = id)?;
        }
        self.nodes
            .edit(id, |current| current.next = directory.first)?;
        if node.directory != NONE {
            if directory.first_folder != NONE {
                let first = self.node(EntryId(directory.first_folder.into()))?.directory;
                self.directories
                    .edit(first, |next| next.previous_folder = id)?;
            }
            self.directories.edit(node.directory, |dir| {
                dir.next_folder = directory.first_folder;
                dir.subtotal.latest_accessed = delta.latest_accessed;
                dir.subtotal.missing_accessed = delta.missing_accessed;
            })?;
        }
        self.directories.edit(parent, |dir| {
            dir.first = id;
            if dir.last == NONE {
                dir.last = id;
            }
            if node.directory != NONE {
                dir.first_folder = id;
                if dir.last_folder == NONE {
                    dir.last_folder = id;
                }
            }
            dir.subtotal.add(&delta);
        })
    }
}

fn cleared(directory: Directory) -> Directory {
    Directory {
        first: NONE,
        last: NONE,
        first_folder: NONE,
        last_folder: NONE,
        previous_folder: NONE,
        next_folder: NONE,
        subtotal: Subtotal::default(),
        ..directory
    }
}

fn interrupted(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into())
    } else {
        Ok(())
    }
}
