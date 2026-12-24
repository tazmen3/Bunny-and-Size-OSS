//! A private navigation derivative of a sealed SQLite inventory. The original
//! connection supplies read-only evidence and remains the only source for saves.
use super::*;
use queries::workspace::{Workspace, vfs::Vfs};
use sortsize_core::view_filter::ViewFilter;
use std::sync::Arc;

pub struct FilteredStore {
    store: Store,
    _vfs: Vfs,
    _space: Arc<Workspace>,
    _accounting: FilterAccounting,
}

// Folder and order workers account the directory when admitting their own
// derivatives. Release that accounting only after its private VFS has closed.
struct FilterAccounting(PathBuf);
impl Drop for FilterAccounting {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.0)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            sortsize_core::resources::Governor::global().forget_deleted_artifact_group(&self.0);
        }
    }
}

impl FilteredStore {
    pub fn store(&self) -> &Store {
        &self.store
    }
}

impl Store {
    pub fn filtered_navigation(
        &self,
        c: AcquisitionContext,
        root: &Path,
        scratch: &Path,
        rules: &ViewFilter,
        cancelled: impl Fn() -> bool,
    ) -> Result<FilteredStore> {
        self.require_integrity()?;
        require_generation_state(&self.db, c, true)?;
        let pages: u32 = self
            .db
            .pragma_query_value(None, "page_count", |r| r.get(0))?;
        let size: u32 = self
            .db
            .pragma_query_value(None, "page_size", |r| r.get(0))?;
        let ceiling = u64::from(pages)
            .checked_mul(u64::from(size))
            .and_then(|n| n.checked_mul(3))
            .and_then(|n| n.checked_add(1024 * 1024))
            .ok_or(Error::Contract("filtered copy too large"))?;
        let memory = Self::reserve_memory()?;
        let space = Workspace::derived_growing(self, scratch, ceiling)?;
        let vfs = Vfs::new(space.clone())?;
        let mut db = crate::open_with_vfs(
            &space.path().join("inventory.db"),
            Durability::Reconstructible,
            Some(vfs.name()),
        )?;
        {
            let copier = rusqlite::backup::Backup::new(&self.db, &mut db)?;
            loop {
                check(&cancelled)?;
                match copier.step(128)? {
                    rusqlite::backup::StepResult::Done => break,
                    rusqlite::backup::StepResult::More => {}
                    _ => return Err(Error::Contract("recorded inventory busy while filtering")),
                }
            }
        }
        Self::configure_cache(&db, &memory)?;
        // This unnamed, quota-charged derivative has no acquisition/retention
        // authority. Never run a trigger from the copied archive on user input.
        db.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER,
            false,
        )?;
        let generation = unsigned(c.generation.0);
        let tx = db.transaction()?;
        {
            let mut rows = self.db.prepare(
                "SELECT id,parent,kind,name FROM entries WHERE generation=?1 AND id>?2 ORDER BY id",
            )?;
            let mut rows = rows.query(params![generation, unsigned(0)])?;
            let mut current = CurrentBranch::new(&self.db, c.generation)?;
            let mut set =
                tx.prepare("UPDATE entries SET present=?3 WHERE generation=?1 AND id=?2")?;
            let mut parent_state =
                tx.prepare("SELECT present FROM entries WHERE generation=?1 AND id=?2")?;
            // 0 excludes the subtree, 1 selects it, 2 retains a candidate ancestor.
            set.execute(params![
                generation,
                unsigned(0),
                if rules.includes_all() { 1 } else { 2 }
            ])?;
            let mut cached_parent: Option<(EntryId, i32, PathBuf)> = None;
            while let Some(row) = rows.next()? {
                check(&cancelled)?;
                let id = EntryId(number(row, 0)?);
                let parent = EntryId(number(row, 1)?);
                if !current.check(id, false)? {
                    set.execute(params![generation, unsigned(id.0), 0])?;
                    continue;
                }
                if cached_parent
                    .as_ref()
                    .is_none_or(|(last, _, _)| *last != parent)
                {
                    let state = parent_state
                        .query_row(params![generation, unsigned(parent.0)], |r| r.get(0))?;
                    let path = self.recorded_path(c.generation, parent, root)?;
                    cached_parent = Some((
                        parent,
                        state,
                        path.strip_prefix(root)
                            .map_err(|_| Error::Contract("invalid recorded filter path"))?
                            .to_owned(),
                    ));
                }
                let (_, inherited, prefix) = cached_parent.as_ref().unwrap();
                let state = if *inherited == 0 {
                    0
                } else {
                    let name = NativeName::decode(
                        row.get_ref(3)?.as_blob().map_err(rusqlite::Error::from)?,
                    )
                    .map_err(|_| Error::Contract("invalid recorded filter name"))?;
                    let relative = prefix.join(crate::direct_tree::native_component(&name)?);
                    let (include, exclude) = rules.matches(root, &relative);
                    if exclude {
                        0
                    } else if include || *inherited == 1 {
                        1
                    } else if row.get::<_, i64>(2)? == Kind::Directory as i64 {
                        2
                    } else {
                        0
                    }
                };
                set.execute(params![generation, unsigned(id.0), state])?;
            }
        }
        {
            let mut dirs = self.db.prepare(
                "SELECT id FROM entries WHERE generation=?1 AND id>?2 AND kind=2 ORDER BY id DESC",
            )?;
            let mut dirs = dirs.query(params![generation, unsigned(0)])?;
            let mut settle = tx.prepare(
                "UPDATE entries SET present=(present!=0 AND (
                    EXISTS(SELECT 1 FROM entries AS child INDEXED BY entries_parent_id
                        WHERE child.generation=?1 AND child.parent=?2 AND child.present=1)
                    OR (present=1 AND (?3=0 OR NOT EXISTS(
                        SELECT 1 FROM tasks WHERE generation=?1 AND directory=?2 AND kind=0 AND listing=1)))))
                 WHERE generation=?1 AND id=?2")?;
            while let Some(row) = dirs.next()? {
                check(&cancelled)?;
                settle.execute(params![
                    generation,
                    unsigned(number(row, 0)?),
                    rules.hide_empty
                ])?;
            }
        }
        tx.execute(
            "UPDATE entries SET present=1 WHERE generation=?1 AND id=?2",
            params![generation, unsigned(0)],
        )?;
        tx.commit()?;
        db.pragma_update(None, "query_only", true)?;
        Ok(FilteredStore {
            store: Store {
                directory: space.path().to_owned(),
                db,
                _canonical: None,
                folder_projection: Default::default(),
                _memory: memory,
                folder_memory: Default::default(),
                folder_cache_ready: Default::default(),
                _owner: self._owner.clone(),
                inventory: c.inventory,
                source: c.source,
                integrity_verified: true,
                retained_writer: false,
                fast_writer: false,
            },
            _vfs: vfs,
            _accounting: FilterAccounting(space.path().to_owned()),
            _space: space,
        })
    }
}

fn check(cancelled: &impl Fn() -> bool) -> Result<()> {
    if cancelled() {
        Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::tests::{attempt_id, batch, context_id, fold, observation, reconcile};
    use sortsize_core::view_filter::Syntax;

    #[test]
    fn filtered_sqlite_navigation_retains_original_rows_and_offline_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("not-mounted");
        let c = context_id(1);
        let mut source = Store::create(
            &dir.path().join("archive"),
            c.inventory,
            c.source,
            Durability::Retained,
        )
        .unwrap();
        source.create_generation(c).unwrap();
        let a = attempt_id(1, 0, 1);
        source.begin_attempt(a).unwrap();
        let rows = [("note.txt", 1), ("keep.bin", 50)].map(|(name, size)| Observation {
            name: queries::native_path(Path::new(name)),
            ..observation(size, Kind::File)
        });
        batch(&mut source, a, 0, Some(ListingEnd::Exhausted), &rows).unwrap();
        reconcile(&mut source, a);
        fold(&mut source, 1);
        source.seal(c).unwrap();
        let filter = ViewFilter::compile(["*.bin", "", "", ""], Syntax::Glob, true)
            .unwrap()
            .unwrap();
        let view = source
            .filtered_navigation(c, &root, dir.path(), &filter, || false)
            .unwrap();
        crate::inventory::tests::assert_progressive_view_reservation(&view._space);
        let mut fold = folder_totals::FolderFold::default();
        while !view
            .store()
            .folder_fold_step_at(c.generation, &mut fold, dir.path())
            .unwrap()
        {}
        let measure = view
            .store()
            .folder_measure(c.generation, EntryId(0), &fold)
            .unwrap()
            .unwrap();
        assert_eq!((measure.logical, measure.files), (Some(50), 1));
        assert_eq!(
            view.store().top100(c.generation, &root).unwrap().rows[0]
                .key
                .entry,
            EntryId(2)
        );
        assert_eq!(source.top100(c.generation, &root).unwrap().rows.len(), 2);
        let derived = view.store().directory().to_owned();
        drop(view);
        assert!(
            !derived.exists(),
            "filtered scratch remained at {derived:?}"
        );
        assert!(
            source
                .filtered_navigation(c, &root, dir.path(), &filter, || true)
                .is_err()
        );
    }
}
