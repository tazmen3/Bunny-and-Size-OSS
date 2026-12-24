//! Bounded queries over a retained inventory. No filesystem operations.
use crate::{
    CancellationToken, Coverage, EntryDates, InventoryKind, InventoryReport, MetadataValue,
    NativePath,
};
use serde::Serialize;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::SystemTime};
pub const MAX_ANALYSIS_ENTRIES: usize = 50_000;
pub const MAX_QUERY_BYTES: usize = 4_096;
#[derive(Debug, Clone)]
pub struct AnalysisEntry {
    pub path: Arc<PathBuf>,
    pub kind: InventoryKind,
    pub logical_bytes: Option<u64>,
    pub modified: Option<SystemTime>,
}
#[derive(Debug, Clone)]
pub struct AnalysisSnapshot {
    pub entries: Vec<AnalysisEntry>,
    pub scan_coverage: Coverage,
    pub entries_omitted: u64,
}
impl AnalysisSnapshot {
    pub fn from_inventory(
        inventory: &InventoryReport,
        dates: &[EntryDates],
    ) -> Result<Self, &'static str> {
        if inventory.entries.len() > MAX_ANALYSIS_ENTRIES
            || (!dates.is_empty() && dates.len() != inventory.entries.len())
        {
            return Err("Inventory exceeds analysis limits or date table is inconsistent");
        }
        Ok(Self {
            entries: inventory
                .entries
                .iter()
                .enumerate()
                .map(|(i, e)| AnalysisEntry {
                    path: Arc::new(e.path.clone()),
                    kind: e.kind,
                    logical_bytes: e.logical_bytes,
                    modified: dates.get(i).and_then(|d| match d.modified {
                        MetadataValue::Known { value, .. } => Some(value),
                        _ => None,
                    }),
                })
                .collect(),
            scan_coverage: inventory.report.coverage,
            entries_omitted: inventory.entries_omitted,
        })
    }
    pub fn scope(&self) -> AnalysisScope {
        AnalysisScope {
            source: "retained_inventory",
            scan_coverage: self.scan_coverage,
            retained_entries: self.entries.len(),
            omitted_inventory_entries: self.entries_omitted,
            exhaustive: self.scan_coverage == Coverage::Complete && self.entries_omitted == 0,
        }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct AnalysisScope {
    pub source: &'static str,
    pub scan_coverage: Coverage,
    pub retained_entries: usize,
    pub omitted_inventory_entries: u64,
    pub exhaustive: bool,
}
#[derive(Debug, Default, Clone)]
pub struct SearchQuery {
    pub name: Option<String>,
    pub path: Option<String>,
    pub extension: Option<String>,
    /// Relative to the root; native globset semantics, no content search.
    pub glob: Option<String>,
    pub kind: Option<InventoryKind>,
    pub min_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
    pub modified_after: Option<SystemTime>,
    pub modified_before: Option<SystemTime>,
    pub case_sensitive: bool,
    /// Further criteria, combined with the fields above in one ALL
    /// (ADR 0096). Patterns keep their own case option.
    pub criteria: Option<crate::criteria::Expr>,
    /// Measurement date of the searched inventory, from which ages are
    /// counted (ADR 0096, point 4). An age without it is refused.
    pub reference: Option<SystemTime>,
}
#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub scope: AnalysisScope,
    pub indices: Vec<usize>,
    pub matching_entries: usize,
    pub omitted_results: usize,
    pub unknown_dates: usize,
    pub unknown_sizes: usize,
    /// Entries whose owner was not collected (E08): an analysis snapshot
    /// never collects it.
    pub unknown_owners: usize,
    /// Entries without recorded Windows attributes (E08).
    pub unknown_attributes: usize,
    pub complete: bool,
    pub unsearchable_native_text: usize,
    pub cancelled: bool,
    /// All observed matches, before limiting the result page.
    pub statistics: Statistics,
}
#[derive(Debug, Default, Clone, Serialize)]
pub struct Counts {
    pub files: u64,
    pub logical_bytes: u64,
    pub unknown_sizes: u64,
    pub overflow: bool,
}
impl Counts {
    fn add(&mut self, bytes: Option<u64>) {
        self.files += 1;
        match bytes {
            Some(bytes) => {
                if let Some(sum) = self.logical_bytes.checked_add(bytes) {
                    self.logical_bytes = sum;
                } else {
                    self.overflow = true;
                }
            }
            None => self.unknown_sizes += 1,
        }
    }
}
#[derive(Debug, Serialize)]
pub struct ExtensionBucket {
    pub extension: NativePath,
    pub counts: Counts,
}
#[derive(Debug, Serialize)]
pub struct Statistics {
    pub basis: &'static str,
    pub totals: Counts,
    pub extensions: Vec<ExtensionBucket>,
    /// [empty, 1..1023 B, 1 KiB..<1 MiB, 1 MiB..<1 GiB, >=1 GiB, unknown].
    pub size_classes: [Counts; 6],
}
impl Statistics {
    fn from_indices(snapshot: &AnalysisSnapshot, indices: &[usize]) -> Self {
        let mut totals = Counts::default();
        let mut sizes: [Counts; 6] = Default::default();
        let mut extensions = BTreeMap::<std::ffi::OsString, Counts>::new();
        for &i in indices {
            let e = &snapshot.entries[i];
            if e.kind != InventoryKind::File {
                continue;
            }
            totals.add(e.logical_bytes);
            let class = match e.logical_bytes {
                Some(0) => 0,
                Some(1..=1023) => 1,
                Some(1024..=1_048_575) => 2,
                Some(1_048_576..=1_073_741_823) => 3,
                Some(_) => 4,
                None => 5,
            };
            sizes[class].add(e.logical_bytes);
            extensions
                .entry(e.path.extension().unwrap_or_default().to_owned())
                .or_default()
                .add(e.logical_bytes);
        }
        Self {
            basis: "matched_regular_file_paths_logical_bytes",
            totals,
            extensions: extensions
                .into_iter()
                .map(|(extension, counts)| ExtensionBucket {
                    extension: NativePath::from(std::path::Path::new(&extension)),
                    counts,
                })
                .collect(),
            size_classes: sizes,
        }
    }
}
/// AND criteria and native path order. Invalid native text is skipped only when
/// a text predicate needs it. Locale-independent Unicode lowercase is used.
pub fn search(
    snapshot: &AnalysisSnapshot,
    query: &SearchQuery,
    max_results: usize,
    cancel: &CancellationToken,
) -> Result<SearchResult, String> {
    if snapshot.entries.len() > MAX_ANALYSIS_ENTRIES
        || max_results > MAX_ANALYSIS_ENTRIES
        || max_results == 0
    {
        return Err("Analysis/result limit must be between 1 and 50000".into());
    }
    let prepared = PreparedQuery::new(query)?;
    let mut indices = Vec::new();
    let mut unknown_dates = 0;
    let mut unknown_sizes = 0;
    let mut unknown_owners = 0;
    let mut unknown_attributes = 0;
    let mut unsearchable_native_text = 0;
    let root = snapshot.entries.first().map(|e| e.path.as_path());
    for (i, e) in snapshot.entries.iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        match prepared.evaluate(e, root) {
            Evaluation::Match => {}
            Evaluation::NoMatch => continue,
            Evaluation::UnknownSize => {
                unknown_sizes += 1;
                continue;
            }
            Evaluation::UnknownDate => {
                unknown_dates += 1;
                continue;
            }
            Evaluation::NativeText => {
                unsearchable_native_text += 1;
                continue;
            }
            Evaluation::UnknownOwner => {
                unknown_owners += 1;
                continue;
            }
            Evaluation::UnknownAttributes => {
                unknown_attributes += 1;
                continue;
            }
        }
        indices.push(i);
    }
    indices.sort_unstable_by(|&a, &b| {
        snapshot.entries[a]
            .path
            .cmp(&snapshot.entries[b].path)
            .then(a.cmp(&b))
    });
    let statistics = Statistics::from_indices(snapshot, &indices);
    let matching_entries = indices.len();
    indices.truncate(max_results);
    let complete = snapshot.scope().exhaustive
        && !cancel.is_cancelled()
        && matching_entries == indices.len()
        && unknown_dates == 0
        && unknown_sizes == 0
        && unknown_owners == 0
        && unknown_attributes == 0
        && unsearchable_native_text == 0;
    Ok(SearchResult {
        scope: snapshot.scope(),
        omitted_results: matching_entries - indices.len(),
        indices,
        matching_entries,
        unknown_dates,
        unknown_sizes,
        unknown_owners,
        unknown_attributes,
        complete,
        unsearchable_native_text,
        cancelled: cancel.is_cancelled(),
        statistics,
    })
}

/// One compiled predicate for retained and persisted inventories. No source I/O.
/// It evaluates the common criteria model (ADR 0096): the fields of
/// [`SearchQuery`] and its optional expression form one ALL.
pub struct PreparedQuery {
    query: SearchQuery,
    criteria: crate::criteria::Prepared,
    /// Folded name for the name index prefilter.
    name: Option<String>,
}
/// Creation and access dates of one entry, and its native owner, as its
/// source recorded them. All default to `NotCollected`.
#[derive(Debug, Clone, Copy)]
pub struct OtherDates {
    pub created: MetadataValue<SystemTime>,
    pub accessed: MetadataValue<SystemTime>,
    /// Collected only on request (`CollectionOptions::owners`, E08).
    pub owner: MetadataValue<crate::NativeOwnerId>,
    /// Allocated size of the entry itself, as the source recorded it (E08).
    pub allocated: MetadataValue<u64>,
    /// Windows attribute bits; only a Windows source records them (E08).
    pub windows_attributes: MetadataValue<u32>,
}
impl Default for OtherDates {
    fn default() -> Self {
        Self {
            created: MetadataValue::NotCollected,
            accessed: MetadataValue::NotCollected,
            owner: MetadataValue::NotCollected,
            allocated: MetadataValue::NotCollected,
            windows_attributes: MetadataValue::NotCollected,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evaluation {
    Match,
    NoMatch,
    UnknownSize,
    UnknownDate,
    NativeText,
    /// The owner was not collected or is not readable (E08).
    UnknownOwner,
    /// Windows attributes were not recorded: a non-Windows source, or an
    /// inventory that does not keep them (E08).
    UnknownAttributes,
}
impl PreparedQuery {
    pub fn new(query: &SearchQuery) -> Result<Self, String> {
        use crate::criteria::{self, Property};
        for s in [&query.name, &query.path, &query.extension, &query.glob]
            .into_iter()
            .flatten()
        {
            if s.len() > MAX_QUERY_BYTES {
                return Err("Query exceeds 4096 bytes".into());
            }
        }
        if [query.modified_after, query.modified_before]
            .into_iter()
            .flatten()
            .any(|t| criteria::Timestamp::from_system(t).is_none())
        {
            return Err("Invalid inclusive range".into());
        }
        // Ages count back from the measurement date of the inventory, never
        // from the clock; without that date they are refused.
        let prepared =
            criteria::Prepared::new(&criteria::from_search_query(query), query.reference).map_err(
                |e| match e {
                    criteria::Error::InvalidRange => "Invalid inclusive range".to_owned(),
                    criteria::Error::TextTooLong => "Query exceeds 4096 bytes".to_owned(),
                    other => other.to_string(),
                },
            )?;
        // Properties without a counter in the query evidence are not offered.
        if let Some(p) = prepared.properties().iter().find(|p| {
            !matches!(
                p,
                Property::Kind
                    | Property::Name
                    | Property::Path
                    | Property::Extension
                    | Property::LogicalSize
                    | Property::Modified
                    | Property::Created
                    | Property::Accessed
                    | Property::PathLength
                    | Property::Owner
                    | Property::AllocatedSize
                    | Property::WindowsAttributes
            )
        }) {
            return Err(format!("Criterion not available in this search: {p:?}"));
        }
        let name = query.name.as_deref().map(|s| {
            if query.case_sensitive {
                s.to_owned()
            } else {
                s.to_lowercase()
            }
        });
        Ok(Self {
            query: query.clone(),
            criteria: prepared,
            name,
        })
    }
    pub fn evaluate(&self, e: &AnalysisEntry, root: Option<&std::path::Path>) -> Evaluation {
        self.evaluate_path(&e.path, e.kind, e.logical_bytes, e.modified, root)
    }
    /// The query reads creation or access dates (ADR 0096, tranche 3b) or the
    /// owner (E08). Sources fetch them only then; without them, they are gaps.
    pub fn reads_other_dates(&self) -> bool {
        use crate::criteria::Property;
        self.criteria.properties().iter().any(|p| {
            matches!(
                p,
                Property::Created
                    | Property::Accessed
                    | Property::Owner
                    | Property::AllocatedSize
                    | Property::WindowsAttributes
            )
        })
    }
    /// Necessary folded text for the simple name predicate. The exact
    /// predicate still applies to every candidate, including case-sensitive
    /// ASCII matches. The returned flag restricts the gap count to files.
    /// A case-sensitive Unicode substring can't use this
    /// filter because folding can depend on surrounding characters.
    pub fn folded_name_prefilter(&self) -> Option<(std::borrow::Cow<'_, str>, bool)> {
        let SearchQuery {
            name: Some(_),
            path: None,
            extension: None,
            glob: None,
            kind: kind @ (Some(InventoryKind::File) | None),
            min_bytes: None,
            max_bytes: None,
            modified_after: None,
            modified_before: None,
            case_sensitive,
            criteria: None,
            reference: _,
        } = &self.query
        else {
            return None;
        };
        let needle = self.name.as_deref()?;
        let folded = if *case_sensitive {
            if !needle.is_ascii() {
                return None;
            }
            std::borrow::Cow::Owned(needle.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(needle)
        };
        Some((folded, kind.is_some()))
    }
    /// Evaluate a borrowed recorded path with the same predicate as retained
    /// entries. Disk-backed scans can reuse their bounded path buffer.
    ///
    /// Three-valued: an unknown value is reported only when no criterion is
    /// proven false, and then for the first unknown criterion in order
    /// (kind, size, date, then text).
    pub fn evaluate_path(
        &self,
        entry_path: &std::path::Path,
        kind: InventoryKind,
        logical_bytes: Option<u64>,
        modified: Option<SystemTime>,
        root: Option<&std::path::Path>,
    ) -> Evaluation {
        self.evaluate_dated(
            entry_path,
            kind,
            logical_bytes,
            modified,
            OtherDates::default(),
            root,
        )
    }
    /// [`Self::evaluate_path`] with the creation and access dates the source
    /// recorded. A date it did not collect stays a gap, never a non-match.
    pub fn evaluate_dated(
        &self,
        entry_path: &std::path::Path,
        kind: InventoryKind,
        logical_bytes: Option<u64>,
        modified: Option<SystemTime>,
        other: OtherDates,
        root: Option<&std::path::Path>,
    ) -> Evaluation {
        use crate::criteria::{Property, Reason, Subject, Truth, known_or_unknown};
        let mut subject = Subject::new(entry_path, root, kind);
        subject.logical_bytes = known_or_unknown(logical_bytes);
        subject.modified = known_or_unknown(modified);
        subject.created = other.created;
        subject.accessed = other.accessed;
        subject.allocated_bytes = other.allocated;
        subject.windows_attributes = other.windows_attributes;
        #[cfg(windows)]
        let sid;
        subject.owner = match other.owner {
            MetadataValue::Known { value, accuracy } => {
                let key = match value {
                    crate::NativeOwnerId::UnixUid(uid) => Some(crate::criteria::OwnerKey::Uid(uid)),
                    #[cfg(windows)]
                    crate::NativeOwnerId::WindowsSid(value) => {
                        sid = value;
                        Some(crate::criteria::OwnerKey::Sid(sid.as_bytes()))
                    }
                    #[allow(unreachable_patterns)]
                    _ => None,
                };
                key.map_or(MetadataValue::Unsupported, |value| MetadataValue::Known {
                    value,
                    accuracy,
                })
            }
            MetadataValue::Unknown => MetadataValue::Unknown,
            MetadataValue::Unsupported => MetadataValue::Unsupported,
            MetadataValue::AccessDenied => MetadataValue::AccessDenied,
            MetadataValue::NotCollected => MetadataValue::NotCollected,
        };
        match self.criteria.evaluate(&subject) {
            Truth::True => Evaluation::Match,
            Truth::False => Evaluation::NoMatch,
            Truth::Unknown(gap) => match (gap.property, gap.reason) {
                (_, Reason::NativeText) => Evaluation::NativeText,
                (Property::Modified | Property::Created | Property::Accessed, _) => {
                    Evaluation::UnknownDate
                }
                (Property::Owner, _) => Evaluation::UnknownOwner,
                (Property::WindowsAttributes, _) => Evaluation::UnknownAttributes,
                // Only sizes remain among the properties accepted by `new`.
                _ => Evaluation::UnknownSize,
            },
        }
    }
}
