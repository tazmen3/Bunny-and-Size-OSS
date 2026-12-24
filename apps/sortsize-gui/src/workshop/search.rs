//! One replaceable explicit query on the certified read owner.
//! Its immutable generation stays pinned while the independent acquisition owner advances.
use super::*;
use service::Lane;
pub(super) struct Frozen<'a> {
    pub store: &'a sortsize_store::inventory::Store,
    pub certified: Option<&'a sortsize_store::inventory::generation_a::CertifiedGeneration>,
    pub c: AcquisitionContext,
    pub root: &'a Path,
    pub scratch: &'a Path,
    pub started: std::time::SystemTime,
    pub sealed: std::time::SystemTime,
}

use sortsize_core::{
    CancellationToken,
    analysis::SearchQuery,
    resources::{Category, Governor, Reservation},
};
use sortsize_store::inventory::queries::{Query, Row, duplicates::DuplicateFileProfile};
use std::time::{Duration, Instant};

pub(super) const MODES: [MemoryMode; 6] = [
    MemoryMode::Auto,
    MemoryMode::Entries50k,
    MemoryMode::Entries250k,
    MemoryMode::Entries1m,
    MemoryMode::Entries5m,
    MemoryMode::UnlimitedCount,
];
pub(super) struct Request {
    pub id: u64,
    pub query: SearchQuery,
    pub cancel: CancellationToken,
}
pub(super) struct Prepared {
    pub id: u64,
    #[cfg(feature = "benchmarks")]
    pub counts: sortsize_store::inventory::queries::QueryCounts,
    #[cfg(feature = "benchmarks")]
    pub indexed: bool,
    #[cfg(feature = "benchmarks")]
    pub predicate_evaluated: u64,
    #[cfg(feature = "benchmarks")]
    pub source_context: Option<AcquisitionContext>,
    pub presentation: crate::presentation::Context,
    pub token: i32,
    pub rows: Vec<Row>,
    pub model: Vec<crate::AnalysisRow>,
    /// RC4: the cells of the results table, row by row.
    pub columns: Vec<crate::SearchResultRow>,
    /// Native owner of each row, for the names resolved later.
    pub owners: Vec<sortsize_core::MetadataValue<sortsize_core::NativeOwnerId>>,
    pub status: String,
    pub scope: String,
    /// Date the ages of this search count back from (ADR 0096).
    pub reference: Option<std::time::SystemTime>,
    pub statistics: String,
    pub busy: bool,
    pub previous: bool,
    pub next: bool,
    pub complete: bool,
    pub matches: u64,
    pub duplicates: bool,
    pub duplicate_group_first: Vec<bool>,
    #[allow(dead_code)] // Native rendered qualification receipt.
    pub duplicate_groups: Option<u64>,
    pub sort_index: i32,
    pub _memory: Option<Reservation>,
}
impl Prepared {
    pub(super) fn error(id: u64, message: String) -> Self {
        Self {
            id,
            #[cfg(feature = "benchmarks")]
            counts: Default::default(),
            #[cfg(feature = "benchmarks")]
            indexed: false,
            #[cfg(feature = "benchmarks")]
            predicate_evaluated: 0,
            #[cfg(feature = "benchmarks")]
            source_context: None,
            presentation: crate::presentation::Context::current(),
            token: 0,
            rows: vec![],
            model: vec![],
            columns: vec![],
            owners: vec![],
            status: message,
            scope: String::new(),
            reference: None,
            statistics: String::new(),
            busy: false,
            previous: false,
            next: false,
            complete: false,
            matches: 0,
            duplicates: false,
            duplicate_group_first: Vec::new(),
            duplicate_groups: None,
            sort_index: 0,
            _memory: None,
        }
    }
}
#[derive(Default)]
pub(super) struct Meter {
    last: Option<Instant>,
    mode: Option<MemoryMode>,
    presentation: Option<crate::presentation::Context>,
}
impl Meter {
    pub fn update(
        &mut self,
        lane: &Shared<Lane>,
        output: &Shared<Option<(crate::presentation::Context, String)>>,
        units: crate::units::Units,
    ) {
        let mode = lane.lock().unwrap().memory;
        let changed = self.mode != Some(mode);
        let presentation = crate::presentation::Context::current();
        let translated = self.presentation != Some(presentation);
        self.presentation = Some(presentation);
        if changed {
            Governor::global().configure(mode, sortsize_core::resources::native_memory());
            self.mode = Some(mode);
        }
        if changed
            || translated
            || self
                .last
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
        {
            let u = Governor::global().usage();
            let count = u
                .limits
                .entries
                .map_or_else(|| tr!("Unlimited count").to_owned(), |n| n.to_string());
            *output.lock().unwrap() = Some((
                presentation,
                format!(
                    "{} {} · {} {} / {} · {}",
                    tr!("Effective entry ceiling:"),
                    count,
                    tr!("Accounted memory:"),
                    units.format(u.categories.iter().sum()),
                    units.format(u.limits.bytes),
                    tr!("Not process RSS; byte limits always apply.")
                ),
            ));
            self.last = Some(Instant::now());
        }
    }
}
pub(super) fn token() -> sortsize_store::inventory::Result<i32> {
    use std::sync::atomic::{AtomicI32, Ordering};
    static TOKEN: AtomicI32 = AtomicI32::new(0);
    TOKEN
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map(|n| n + 1)
        .map_err(|_| sortsize_store::inventory::Error::Contract("search token exhausted"))
}
fn scope(a: &Frozen<'_>) -> String {
    let date = |t| {
        crate::date_label::format_local_minute(sortsize_core::MetadataValue::Known {
            value: t,
            accuracy: sortsize_core::ValueAccuracy::Exact,
        })
    };
    format!(
        "{} {} · {}\n{} → {}",
        tr!("Frozen inventory, generation"),
        a.c.generation.0,
        short_label(a.root),
        date(a.started),
        date(a.sealed)
    )
}
/// Recorded properties of one result, as the results table shows them
/// (RC4, E08): the same labels as the folder contents table.
pub(super) struct Cells<'a> {
    pub path: &'a Path,
    pub kind: sortsize_store::inventory::Kind,
    pub logical: Option<u64>,
    pub allocated: sortsize_core::MetadataValue<u64>,
    pub modified: sortsize_core::MetadataValue<std::time::SystemTime>,
    pub created: sortsize_core::MetadataValue<std::time::SystemTime>,
    pub accessed: sortsize_core::MetadataValue<std::time::SystemTime>,
    pub owner: sortsize_core::MetadataValue<sortsize_core::NativeOwnerId>,
    pub windows: Option<sortsize_core::acquisition::WindowsFileProperties>,
    /// A local live scan may name types from the system associations.
    pub local: bool,
}
pub(super) fn result_row(c: Cells<'_>, units: crate::units::Units) -> crate::SearchResultRow {
    let name = c.path.file_name().map(Path::new).unwrap_or(c.path);
    let folder = c
        .path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && c.path.file_name().is_some())
        .map(short_label)
        .unwrap_or_default();
    crate::SearchResultRow {
        name: short_label(name).into(),
        folder: folder.into(),
        size: c
            .logical
            .map_or_else(|| "—".into(), |n| units.format(n))
            .into(),
        allocated: crate::allocation_label::format_value(c.allocated, units).into(),
        kind: super::entry_type::label(c.path, c.kind, false, c.local).into(),
        owner: crate::owner_view::fallback(c.owner),
        modified: crate::date_label::format_local_minute(c.modified).into(),
        created: crate::date_label::format_local_minute(c.created).into(),
        accessed: crate::date_label::format_local_minute(c.accessed).into(),
        attributes: crate::detail_metrics::attributes(c.windows).into(),
        group: Default::default(),
        first: false,
    }
}
/// Counter and coverage of a search, in words (RC4): matches among the
/// entries examined, then only the gaps that occurred.
pub(super) fn status_text(
    state: &str,
    matches: u64,
    evaluated: u64,
    gaps: &[(&str, u64)],
) -> String {
    let mut status = format!(
        "{state} · {}",
        tr_format!("{} results among {} entries examined", matches, evaluated)
    );
    let gaps: Vec<String> = gaps
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(label, n)| {
            if label.is_empty() {
                n.to_string()
            } else {
                format!("{label} {n}")
            }
        })
        .collect();
    if !gaps.is_empty() {
        status.push_str(&format!(
            " · {} {}",
            tr!("Not evaluable (value unknown):"),
            gaps.join(", ")
        ));
    }
    status
}
fn prepare(
    a: &Frozen<'_>,
    id: u64,
    q: &Query<'_>,
    rows: Vec<Row>,
    pages: (bool, bool),
    statistics: &str,
    units: crate::units::Units,
) -> sortsize_store::inventory::Result<Prepared> {
    let longest = rows
        .iter()
        .map(|r| r.path.as_os_str().as_encoded_bytes().len())
        .max()
        .unwrap_or(0);
    let bytes = 64 * 1024
        + longest * 8
        + rows.capacity() * std::mem::size_of::<Row>()
        + rows
            .iter()
            .map(|r| {
                let n = r.path.as_os_str().as_encoded_bytes().len();
                n * 4 + 2 * (n * 4).min(2048) + 3072
            })
            .sum::<usize>();
    let memory = Governor::global()
        .reserve(Category::Publications, bytes as u64, None)
        .ok_or(sortsize_store::inventory::Error::Contract(
            "search publication memory unavailable",
        ))?;
    let done = q.evaluation_finished();
    let mut status = status_text(
        if !done {
            if q.indexed() {
                tr!("Preparing the search results…")
            } else {
                tr!("Searching the entire inventory…")
            }
        } else if q.counts.cancelled {
            tr!("Cancelled")
        } else if q.complete() {
            tr!("Complete")
        } else {
            tr!("Partial")
        },
        q.counts.matches,
        q.counts.evaluated,
        &[
            (tr!("size"), q.counts.unknown_sizes),
            (tr!("date"), q.counts.unknown_dates),
            (tr!("text not readable"), q.counts.native_text),
            (tr!("path too long"), q.counts.oversized_paths),
            (tr!("type"), q.counts.unknown_kinds),
        ],
    );
    if done && q.counts.matches == 0 {
        status.push_str(if q.complete() {
            tr!(" · No match in this inventory.")
        } else {
            tr!(" · No match observed; coverage is partial.")
        });
    }
    if q.counts.unknown_owners > 0 {
        status.push_str(&tr_format!(
            " · Owner unknown (not collected or unreadable): {}",
            q.counts.unknown_owners
        ));
    }
    if q.counts.unknown_attributes > 0 {
        status.push_str(&tr_format!(
            " · Windows attributes not recorded: {}",
            q.counts.unknown_attributes
        ));
    }
    let model = rows
        .iter()
        .enumerate()
        .map(|(i, r)| crate::AnalysisRow {
            id: i as i32,
            label: short_label(&r.path).into(),
            size: r
                .logical
                .map_or_else(|| "—".into(), |n| units.format(n))
                .into(),
            fraction: 0.,
        })
        .collect();
    let mut columns = Vec::with_capacity(rows.len());
    let mut owners = Vec::with_capacity(rows.len());
    for r in &rows {
        // Point reads of the frozen generation; a failed read stays unknown.
        let properties = a.store.entry_properties(r.key).unwrap_or_default();
        let unknown = |_| sortsize_core::MetadataValue::Unknown;
        owners.push(properties.owner.id);
        columns.push(result_row(
            Cells {
                path: &r.path,
                kind: r.kind,
                logical: r.logical,
                allocated: properties.allocated,
                modified: a.store.entry_modified(r.key).unwrap_or_else(unknown),
                created: a.store.entry_created(r.key).unwrap_or_else(unknown),
                accessed: properties.accessed,
                owner: properties.owner.id,
                windows: properties.windows,
                local: false,
            },
            units,
        ));
    }
    Ok(Prepared {
        id,
        #[cfg(feature = "benchmarks")]
        counts: q.counts,
        #[cfg(feature = "benchmarks")]
        indexed: q.indexed(),
        #[cfg(feature = "benchmarks")]
        predicate_evaluated: q.predicate_evaluated(),
        #[cfg(feature = "benchmarks")]
        source_context: Some(a.c),
        presentation: crate::presentation::Context::current(),
        token: token()?,
        rows,
        model,
        columns,
        owners,
        status,
        scope: scope(a),
        reference: Some(a.sealed),
        statistics: statistics.into(),
        busy: !done,
        previous: pages.0,
        next: pages.1,
        complete: q.complete(),
        matches: q.counts.matches,
        duplicates: false,
        duplicate_group_first: Vec::new(),
        duplicate_groups: None,
        sort_index: 0,
        _memory: Some(memory),
    })
}
/// E06 : toutes les correspondances de la recherche, pas seulement la page.
fn export_search(
    a: &Frozen<'_>,
    q: &Query<'_>,
    path: &Path,
    cancel: &CancellationToken,
    owners: Vec<sortsize_store::inventory::ordered::OwnerLabel>,
) -> std::io::Result<(u64, bool)> {
    use super::result_export::{Content, Facts, Writer, kind_name};
    let measured = a
        .sealed
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs());
    let mut writer = Writer::create(
        path,
        Content::Search,
        serde_json::json!({
            "search_export_schema": 1,
            "record": "header",
            "scope": sortsize_core::NativePath::from(a.root),
            "measured_unix": measured,
            "query_matches": q.counts.matches.to_string(),
            "query_complete": q.complete(),
        }),
    )?
    .with_owner_names(owners);
    let mut written = 0u64;
    let mut cancelled = false;
    let mut failure = None;
    q.for_each_match(|row| {
        if cancel.is_cancelled() {
            cancelled = true;
            return Ok(false);
        }
        // Same point reads as the results table; a failed read stays unknown.
        let properties = a.store.entry_properties(row.key).unwrap_or_default();
        let unknown = |_| sortsize_core::MetadataValue::Unknown;
        let facts = Facts {
            logical: row.logical,
            allocated: properties.allocated,
            modified: a.store.entry_modified(row.key).unwrap_or_else(unknown),
            created: a.store.entry_created(row.key).unwrap_or_else(unknown),
            accessed: properties.accessed,
            owner: properties.owner.id,
            attributes: properties.windows.map(|w| w.attributes),
        };
        if let Err(error) = writer.entry(row.key.entry.0, &row.path, kind_name(row.kind), facts) {
            failure = Some(error);
            return Ok(false);
        }
        written += 1;
        Ok(true)
    })
    .map_err(|e| std::io::Error::other(e.to_string()))?;
    if let Some(error) = failure {
        return Err(error);
    }
    let complete = q.complete() && !cancelled && written == q.counts.matches;
    writer.finish(
        path,
        complete,
        serde_json::json!({"search_export_schema": 1, "record": "end", "cancelled": cancelled}),
    )
}
fn statistics_text(report: &sortsize_store::inventory::queries::reports::Statistics) -> String {
    // Whole-query logical file totals, not a reduction of the visible page.
    let mut statistics = format!(
        "{}: {} · {}: {} · {}: {}\n{}: {}",
        tr!("Files"),
        report.totals.files,
        tr!("Known logical bytes"),
        report.totals.known_bytes,
        tr!("Unknown sizes"),
        report.totals.unknown_sizes,
        tr!("Size classes (0 / <1 KiB / <1 MiB / <1 GiB / ≥1 GiB / unknown)"),
        report.size_classes.map(|c| c.files.to_string()).join(" / ")
    );
    statistics.push_str(if report.complete {
        tr!(" · Complete")
    } else {
        tr!(" · Partial")
    });
    for group in &report.extensions {
        let extension: String = group.extension.display.chars().take(512).collect();
        statistics.push_str(&format!(
            "\n{}: {} / {}",
            extension, group.counts.files, group.counts.known_bytes
        ));
    }
    statistics.push_str(&format!(
        "\n{}: {} / {}",
        tr!("Other extensions"),
        report.others.files,
        report.others.known_bytes
    ));

    statistics
}
/// The global order a search table index asks for (RC4): column orders as
/// `search-order` numbers them, 0 to 2 as before (path, size up, size down).
pub(super) const SORT_ORDERS: i32 = 20;
enum StoreOrder {
    Natural,
    Size(bool),
    Key(sortsize_store::inventory::queries::key_order::OrderKey, bool),
}
fn store_order(index: i32) -> StoreOrder {
    use sortsize_store::inventory::queries::key_order::OrderKey;
    let descending = index % 2 == 1;
    match index {
        1 => StoreOrder::Size(false),
        2 => StoreOrder::Size(true),
        3 => StoreOrder::Key(OrderKey::Path, true),
        4 | 5 => StoreOrder::Key(OrderKey::Name, descending),
        6 | 7 => StoreOrder::Key(OrderKey::Allocated, descending),
        8 | 9 => StoreOrder::Key(OrderKey::Modified, descending),
        10 | 11 => StoreOrder::Key(OrderKey::Created, descending),
        12 | 13 => StoreOrder::Key(OrderKey::Accessed, descending),
        14 | 15 => StoreOrder::Key(OrderKey::Owner, descending),
        16 | 17 => StoreOrder::Key(OrderKey::Kind, descending),
        // Saved inventories record no Windows attributes: every value is
        // unknown, and unknown values keep the path order.
        _ => StoreOrder::Natural,
    }
}
/// The same orders on the in-memory tree of a live scan.
pub(super) fn direct_order(index: i32) -> i32 {
    match index {
        1 => 1,
        2 => 0,
        3 => 3,
        4 => 40,
        5 => 41,
        6 => 5,
        7 => 4,
        8 => 9,
        9 => 8,
        10 => 42,
        11 => 43,
        12 => 11,
        13 => 10,
        14 => 6,
        15 => 7,
        16 => 44,
        17 => 45,
        18 => 46,
        19 => 47,
        _ => 2,
    }
}
enum Ordered<'q, 's> {
    Size(Box<sortsize_store::inventory::queries::ordering::SizeOrder<'q, 's>>),
    Key(Box<sortsize_store::inventory::queries::key_order::KeyOrder<'q, 's>>),
}
impl Ordered<'_, '_> {
    fn page(
        &self,
        cursor: Option<&sortsize_store::inventory::queries::Cursor>,
        reverse: bool,
    ) -> sortsize_store::inventory::Result<sortsize_store::inventory::queries::Page> {
        match self {
            Self::Size(order) => order.page(cursor, reverse),
            Self::Key(order) => order.page(cursor, reverse),
        }
    }
}
pub(super) fn run(
    a: &Frozen<'_>,
    request: Request,
    lane: &Shared<Lane>,
    output: &Shared<Option<Prepared>>,
    resources: &Shared<Option<(crate::presentation::Context, String)>>,
) {
    run_mode(a, request, lane, output, resources, RunMode::default());
}
#[derive(Clone, Copy, Default)]
struct RunMode {
    initial_duplicates: Option<DuplicateFileProfile>,
    epoch: Option<(u64, u64)>,
}
impl RunMode {
    fn publish(
        &self,
        lane: &Shared<Lane>,
        output: &Shared<Option<Prepared>>,
        page: Prepared,
    ) -> bool {
        let l = lane.lock().unwrap();
        if self.superseded(&l, page.id) {
            return false;
        }
        *output.lock().unwrap() = Some(page);
        true
    }
    fn superseded(&self, lane: &Lane, id: u64) -> bool {
        superseded(lane, id)
            || self
                .epoch
                .is_some_and(|epoch| epoch != (lane.source_epoch, lane.view_epoch))
    }
}
pub(super) fn run_explicit_duplicates(
    a: &Frozen<'_>,
    request: Request,
    lane: &Shared<Lane>,
    output: &Shared<Option<Prepared>>,
    resources: &Shared<Option<(crate::presentation::Context, String)>>,
    epoch: (u64, u64),
    profile: DuplicateFileProfile,
) {
    run_mode(
        a,
        request,
        lane,
        output,
        resources,
        RunMode {
            initial_duplicates: Some(profile),
            epoch: Some(epoch),
        },
    );
}
fn run_mode(
    a: &Frozen<'_>,
    mut request: Request,
    lane: &Shared<Lane>,
    output: &Shared<Option<Prepared>>,
    resources: &Shared<Option<(crate::presentation::Context, String)>>,
    mode: RunMode,
) {
    // Ages count back from the measurement date of the frozen inventory.
    request.query.reference.get_or_insert(a.sealed);
    {
        let mut l = lane.lock().unwrap();
        if mode.superseded(&l, request.id) {
            return;
        }
        l.query_cancel = Some(request.cancel.clone());
    }
    let result = (|| -> sortsize_store::inventory::Result<()> {
        let scratch = a.scratch;
        let _pages = Governor::global()
            .reserve(Category::Queries, 1024 * 1024, None)
            .ok_or(sortsize_store::inventory::Error::Contract(
                "search page memory unavailable",
            ))?;
        let mut q = if let Some(certified) = a.certified {
            certified.start_query(&request.query, scratch, 512 * 1024 * 1024)?
        } else {
            a.store.start_query(
                a.c.generation,
                a.root,
                &request.query,
                scratch,
                512 * 1024 * 1024,
            )?
        };
        let mut meter = Meter::default();
        let mut last: Option<Instant> = None;
        while !q.evaluation_finished() {
            let (units, presentation) = {
                let l = lane.lock().unwrap();
                if mode.superseded(&l, request.id) {
                    return Ok(());
                }
                (l.units, l.presentation)
            };
            let _scope = presentation.enter();
            meter.update(lane, resources, units);
            q.advance(&request.cancel)?;
            // A completed preview has no stable paging flags. Only results()
            // may publish the terminal page, including partial terminal queries.
            if !q.evaluation_finished()
                && last.is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
            {
                let prepared = prepare(
                    a,
                    request.id,
                    &q,
                    q.preview()?.rows,
                    (false, false),
                    "",
                    units,
                )?;
                if !mode.publish(lane, output, prepared) {
                    return Ok(());
                }
                service::notify(lane);
                last = Some(Instant::now());
            }
            std::thread::yield_now();
        }
        results(a, &request, &q, lane, output, resources, mode)
    })();
    if let Err(e) = result
        && mode.publish(lane, output, Prepared::error(request.id, e.to_string()))
    {
        service::notify(lane);
    }
}
fn results(
    a: &Frozen<'_>,
    request: &Request,
    q: &Query<'_>,
    lane: &Shared<Lane>,
    output: &Shared<Option<Prepared>>,
    resources: &Shared<Option<(crate::presentation::Context, String)>>,
    mut mode: RunMode,
) -> sortsize_store::inventory::Result<()> {
    use sortsize_store::inventory::queries::duplicates::DuplicateJob;
    let mut meter = Meter::default();
    let mut page = q.page(None)?;
    let mut current_token = 0;
    let mut sort_index = 0;
    let mut statistics = None;
    let mut error = None;
    let mut duplicates: Option<DuplicateJob<'_, '_>> = None;
    let mut duplicate_page = None;
    // Order number (1, 2, 3…) of the first group shown on the page.
    let mut duplicate_first = 1u64;
    let mut duplicate_profile = None;
    let mut force = true;
    let mut order: Option<Ordered<'_, '_>> = None;
    loop {
        let (next, stats, dupes, sort, refresh, units, presentation) = {
            let mut l = lane.lock().unwrap();
            if mode.superseded(&l, request.id) {
                return Ok(());
            }
            (
                l.search_page.take(),
                l.search_statistics.take(),
                l.search_duplicates.take(),
                l.search_sort.take(),
                std::mem::take(&mut l.search_refresh),
                l.units,
                l.presentation,
            )
        };
        let _scope = presentation.enter();
        meter.update(lane, resources, units);
        force |= refresh;
        let (export, owners) = {
            let mut l = lane.lock().unwrap();
            let export = l.search_export.take();
            let owners = if export.is_some() {
                l.search_owner_labels.clone()
            } else {
                Vec::new()
            };
            (export, owners)
        };
        if let Some(export) = export {
            if export.token == current_token && duplicates.is_none() {
                export.reply(export_search(a, q, &export.path, &request.cancel, owners));
            } else {
                export.reply(Err(std::io::Error::other(tr!(
                    "The results changed. Export again."
                ))));
            }
            service::notify(lane);
        }
        if let Some((_, index)) = sort.filter(|(t, _)| *t == current_token && duplicates.is_none())
        {
            // Build beside the current immutable view under the same workspace
            // quota. Errors and cancellation never discard the previous order.
            let attempt = (|| -> sortsize_store::inventory::Result<_> {
                match store_order(index) {
                    StoreOrder::Natural => Ok(Some((None, q.page(None)?))),
                    StoreOrder::Size(descending) => {
                        let mut new_order =
                            q.order_by_size(descending, a.scratch, 512 * 1024 * 1024)?;
                        while !new_order.advance(&request.cancel)? {
                            let l = lane.lock().unwrap();
                            if mode.superseded(&l, request.id) {
                                return Ok(None);
                            }
                            std::thread::yield_now();
                        }
                        let new_page = new_order.page(None, false)?;
                        Ok(Some((Some(Ordered::Size(Box::new(new_order))), new_page)))
                    }
                    StoreOrder::Key(key, descending) => {
                        let labels = lane.lock().unwrap().search_owner_labels.clone();
                        let new_order =
                            q.order_by_key(key, descending, &labels, &request.cancel)?;
                        let new_page = new_order.page(None, false)?;
                        Ok(Some((Some(Ordered::Key(Box::new(new_order))), new_page)))
                    }
                }
            })();
            match attempt {
                Ok(Some((new_order, new_page))) => {
                    order = new_order;
                    page = new_page;
                    sort_index = index;
                    error = None;
                }
                Ok(None) => return Ok(()),
                Err(e) => error = Some(e.to_string()),
            }
            force = true;
        }
        let requested_profile = mode.initial_duplicates.take().or_else(|| {
            dupes
                .filter(|(token, _)| *token == current_token)
                .map(|(_, profile)| profile)
        });
        if let Some(profile) = requested_profile
            && duplicates.is_none()
            && !request.cancel.is_cancelled()
        {
            order = None;
            page = q.page(None)?;
            sort_index = 0;
            let attempt = (|| -> sortsize_store::inventory::Result<_> {
                let mut job = q.prepare_duplicates_with_profile(
                    a.scratch,
                    512 * 1024 * 1024,
                    profile,
                    &request.cancel,
                )?;
                let guard = sortsize_core::acquisition::Guard::open(
                    a.root,
                    sortsize_core::acquisition::Policy {
                        explicit_root: true,
                        ..Default::default()
                    },
                )?;
                job.verify(
                    &guard,
                    sortsize_core::duplicates::DuplicateOptions::default(),
                    &request.cancel,
                )?;
                let p = job.page(None, false)?;
                Ok((job, p))
            })();
            match attempt {
                Ok((job, p)) => {
                    duplicates = Some(job);
                    duplicate_profile = Some(profile);
                    duplicate_page = Some(p);
                    duplicate_first = 1;
                    error = None;
                }
                Err(e) => error = Some(e.to_string()),
            }
            force = true;
        }
        if let Some((_, forward)) = next.filter(|(t, _)| *t == current_token) {
            if let (Some(job), Some(p)) = (&duplicates, &duplicate_page) {
                if forward && p.more {
                    let following = job.page(p.last.as_ref(), false)?;
                    duplicate_first = super::duplicates::next_page_first(p, duplicate_first, &following);
                    duplicate_page = Some(following);
                    force = true;
                } else if !forward {
                    let prev = job.page(p.first.as_ref(), true)?;
                    if !prev.rows.is_empty() {
                        duplicate_first = super::duplicates::previous_page_first(p, duplicate_first, &prev);
                        duplicate_page = Some(prev);
                        force = true;
                    }
                }
            } else if forward && page.more {
                page = if let Some(o) = &order {
                    o.page(page.next.as_ref(), false)?
                } else {
                    q.page(page.next.as_ref())?
                };
                force = true;
            } else if !forward && let Some(first) = &page.first {
                let prev = if let Some(o) = &order {
                    o.page(Some(first), true)?
                } else {
                    q.page_before(first)?
                };
                if !prev.rows.is_empty() {
                    page = prev;
                    force = true;
                }
            }
        }
        if stats == Some(current_token) && duplicates.is_none() && !request.cancel.is_cancelled() {
            match q.statistics(a.scratch, 512 * 1024 * 1024, &request.cancel) {
                Ok(report) => {
                    statistics = Some(report);
                    error = None;
                }
                Err(e) => error = Some(e.to_string()),
            }
            force = true;
        }
        if force {
            let previous = if let (Some(job), Some(p)) = (&duplicates, &duplicate_page) {
                p.first
                    .as_ref()
                    .map(|c| job.page(Some(c), true).map(|p| !p.rows.is_empty()))
                    .transpose()?
                    .unwrap_or(false)
            } else {
                page.first
                    .as_ref()
                    .map(|c| {
                        if let Some(o) = &order {
                            o.page(Some(c), true).map(|p| !p.rows.is_empty())
                        } else {
                            q.page_before(c).map(|p| !p.rows.is_empty())
                        }
                    })
                    .transpose()?
                    .unwrap_or(false)
            };
            let (rows, next) = duplicate_page
                .as_ref()
                .map(|p| (p.rows.clone(), p.more))
                .unwrap_or_else(|| (page.rows.clone(), page.more));
            let mut p = prepare(
                a,
                request.id,
                q,
                rows,
                (previous, next),
                &error.clone().unwrap_or_else(|| {
                    statistics.as_ref().map(statistics_text).unwrap_or_default()
                }),
                units,
            )?;
            if let (Some(job), Some(dp)) = (&duplicates, &duplicate_page) {
                let s = job.summary();
                p.duplicates = true;
                p.duplicate_groups = Some(s.groups);
                p.complete = s.complete;
                p.matches = s.independent_members + s.aliases;
                p.status = format!(
                    "{} {}",
                    if s.complete {
                        tr!("Complete")
                    } else {
                        tr!("Incomplete coverage")
                    },
                    tr_format!(
                        "Exact groups: {} · bytes read: {} · hardlink aliases: {} · errors: {}.",
                        s.groups,
                        s.bytes_read,
                        s.aliases,
                        s.errors
                    )
                );
                let profile = duplicate_profile.expect("verified duplicate search profile");
                let counts = crate::display_preferences::profile_counts(
                    profile,
                    s.examined_files.into(),
                    s.excluded_by_size.into(),
                    s.excluded_empty.into(),
                );
                p.statistics = format!(
                    "{counts} {}",
                    tr!(
                        "SHA-256 candidates are compared byte for byte. Hardlink aliases are the same file."
                    )
                );
                if s.directory_listing_sources > 0 {
                    let warning = tr!(
                        "Archived directory sizes may be outdated. Some duplicates may be missed. Verify the saved inventories before searching again."
                    );
                    p.statistics.push(' ');
                    p.statistics.push_str(warning);
                }
                if s.budget_limited {
                    p.statistics.push(' ');
                    p.statistics.push_str(tr!(
                        "Read budget or file-size limit reached. Results are incomplete."
                    ));
                }
                if s.cancelled {
                    p.statistics.push(' ');
                    p.statistics
                        .push_str(tr!("Cancelled. Only finished groups are shown."));
                }
                if s.unverified_sources > 0 {
                    p.statistics.push_str(&format!(
                        "\n{} {}",
                        tr_format!("Unverified sources: {}.", s.unverified_sources),
                        tr!("Source continuity is unverified. Current file contents can be compared, but inventory coverage and independent copies are not proven.")
                    ));
                }
                p.duplicate_group_first = (0..p.model.len())
                    .map(|index| dp.starts_group_at(index))
                    .collect();
                // RC4: groups numbered 1, 2, 3… in order, not by internal id.
                let numbers = super::duplicates::page_group_numbers(dp, duplicate_first);
                for (index, (cell, ((_, copy, alias), group))) in p
                    .columns
                    .iter_mut()
                    .zip(dp.labels.iter().zip(&numbers))
                    .enumerate()
                {
                    let label = if s.unverified_sources > 0 {
                        tr_format!("Group {} · location {} ·", group, copy)
                    } else {
                        tr_format!("Group {} · copy {} ·", group, copy)
                    };
                    let label = label.trim_end_matches(" ·").trim_end_matches('·').trim_end();
                    cell.group = if *alias {
                        format!("{label} · {}", tr!("Hardlink alias"))
                    } else {
                        label.to_owned()
                    }
                    .into();
                    cell.first = p.duplicate_group_first.get(index).copied().unwrap_or(false);
                }
                for (row, ((_, copy, alias), group)) in
                    p.model.iter_mut().zip(dp.labels.iter().zip(&numbers))
                {
                    row.label = format!(
                        "{} {}{}",
                        if s.unverified_sources > 0 {
                            tr_format!("Group {} · location {} ·", group, copy)
                        } else {
                            tr_format!("Group {} · copy {} ·", group, copy)
                        },
                        if *alias {
                            format!("{} · ", tr!("Hardlink alias"))
                        } else {
                            String::new()
                        },
                        row.label
                    )
                    .into();
                }
            } else if let Some(e) = &error {
                p.status = e.clone();
            }
            p.sort_index = sort_index;
            current_token = p.token;
            if !mode.publish(lane, output, p) {
                return Ok(());
            }
            service::notify(lane);
            force = false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
impl Host {
    pub(super) fn close_search(&mut self, w: &SortSizeWindow) {
        self.close_empty_analysis(w);
        self.cancel_duplicate_task();
        self.reset_duplicate_review(w, true);
        self.search_cancel.cancel();
        self.search_id += 1;
        self.search_current = None;
        self.search_pending = None;
        let mut l = self.service.lane.lock().unwrap();
        l.search = None;
        l.search_current = None;
        l.search_page = None;
        l.search_statistics = None;
        l.search_duplicates = None;
        l.search_sort = None;
        w.set_search_visible(false);
        w.set_search_busy(false);
        w.set_duplicate_waiting_for_scan(false);
        w.set_search_token(0);
        w.set_search_scope("".into());
        w.set_search_age_reference("".into());
        w.set_search_statistics("".into());
        w.set_search_export_note("".into());
        w.set_search_complete(false);
        w.set_search_duplicates_visible(false);
        w.set_search_order(0);
        w.set_search_matches("".into());
        w.set_search_scroll_y(0.);
        w.set_search_statistics_visible(false);
        w.set_search_results(ModelRc::default());
        w.set_search_rows(ModelRc::default());
        w.set_search_selected(-1);
        w.set_search_full_path("".into());
        w.set_search_previous(false);
        w.set_search_next(false);
        w.set_duplicate_rows(ModelRc::default());
        w.set_duplicate_folder_view(false);
        w.set_duplicate_folder_detail(false);
        w.set_duplicate_reference_available(false);
        w.set_duplicate_folder_count("0".into());
        w.set_duplicate_file_count("0".into());
        w.set_duplicate_summary("".into());
        w.set_duplicate_tree_run("".into());
        w.set_duplicate_warning("".into());
        w.set_duplicate_details("".into());
        w.set_duplicate_content_retry(false);
        w.set_duplicate_content_limits_expanded(false);
        w.set_duplicate_content_limits_error("".into());
        w.set_duplicate_scope_summary(Default::default());
    }
    pub(super) fn show_analysis(&mut self, w: &SortSizeWindow, c: &Controller) {
        self.close_empty_analysis(w);
        if matches!(w.get_preview_state(), 1 | 2) {
            w.set_busy(false);
        }
        self.clear_preview(w, 0);
        self.cache_cancel.cancel();
        self.cache_id += 1;
        self.cache_wait = None;
        self.cache_comparing = false;
        w.set_cache_visible(false);
        w.set_smb_server_visible(false);
        w.set_search_visible(true);
        if matches!(w.get_duplicate_mode(), 1 | 2) {
            self.refresh_duplicate_choices(w, c);
        }
        w.set_top_visible(false);
        self.request_owner_choices();
        w.invoke_focus_search();
    }
    /// Tree shortcut (ADR 0096): long paths below the clicked folder, with
    /// the proposed threshold. The fields stay visible and editable.
    pub(super) fn find_long_paths(&mut self, w: &SortSizeWindow, c: &Controller, folder: &Path) {
        self.close_search(w);
        w.set_duplicate_mode(0);
        w.set_duplicate_reveal_allowed(true);
        self.show_analysis(w, c);
        let glob = self
            .requested
            .as_deref()
            .and_then(|root| crate::search_criteria::folder_glob(root, folder));
        if glob.is_none() {
            w.set_status(
                tr!("This folder cannot be expressed as a search pattern; the whole inventory is searched.")
                    .into(),
            );
        }
        write_panel(
            w,
            &crate::search_criteria::Panel {
                glob: glob.unwrap_or_default(),
                // Native names: exact on Linux and Android, case-insensitive on Windows.
                case_sensitive: !cfg!(windows),
                path_length: crate::search_criteria::long_path_threshold().into(),
                ..Default::default()
            },
        );
        self.begin_search(w);
    }
    fn begin_search(&mut self, w: &SortSizeWindow) {
        // Any other action drops a pending Replace or Confirm deletion.
        w.set_search_template_pending(0);
        self.cancel_duplicate_task();
        self.reset_duplicate_review(w, true);
        {
            let lane = self.service.lane.lock().unwrap();
            if lane.direct_view.is_none()
                && !lane.reader_active
                && lane
                    .phase
                    .is_some_and(|(_, phase, _)| matches!(phase, service::Phase::Cancelled))
            {
                w.set_search_status(tr!("Cancelled").into());
                w.set_search_busy(false);
                return;
            }
        }
        // ADR 0097: the panel as typed, the form a saved search keeps.
        let query = match read_panel(w).query() {
            Ok(query) => query,
            Err(error) => {
                w.set_search_status(panel_message(error).into());
                return;
            }
        };
        if self.requested.is_none() {
            w.set_search_status(tr!("Choose a source and start an inventory first.").into());
            return;
        }
        self.search_cancel.cancel();
        self.search_cancel = Default::default();
        self.search_id += 1;
        self.search_current = None;
        self.search_pending = None;
        let mut l = self.service.lane.lock().unwrap();
        l.search_current = Some(self.search_id);
        l.search = Some(Request {
            id: self.search_id,
            query,
            cancel: self.search_cancel.clone(),
        });
        l.search_page = None;
        l.search_statistics = None;
        l.search_duplicates = None;
        l.search_sort = None;
        w.set_search_token(0);
        w.set_search_scope("".into());
        w.set_search_age_reference("".into());
        w.set_search_statistics("".into());
        w.set_search_export_note("".into());
        w.set_search_complete(false);
        w.set_search_duplicates_visible(false);
        w.set_search_order(0);
        w.set_search_matches("".into());
        w.set_search_scroll_y(0.);
        w.set_search_statistics_visible(false);
        w.set_search_results(ModelRc::default());
        w.set_search_rows(ModelRc::default());
        w.set_search_statistics("".into());
        w.set_search_export_note("".into());
        w.set_search_selected(-1);
        w.set_search_full_path("".into());
        w.set_search_busy(true);
        w.set_search_previous(false);
        w.set_search_next(false);
        w.set_search_status(
            tr!("Waiting for the frozen inventory; cancelling search leaves the scan running.")
                .into(),
        );
    }
    pub(super) fn poll_search(&mut self, w: &SortSizeWindow) {
        if let Ok(mut r) = self.service.resources.try_lock()
            && let Some((_, text)) = r
                .take()
                .filter(|(context, _)| *context == self.presentation)
        {
            w.set_memory_status(text.into());
        }
        if let Ok(mut o) = self.service.search_output.try_lock()
            && let Some(p) = o
                .take()
                .filter(|p| p.id == self.search_id && p.presentation == self.presentation)
        {
            self.search_pending = Some(p);
        }
        if !self.gesture
            && let Some(p) = self
                .search_pending
                .take()
                .filter(|p| p.id == self.search_id && p.presentation == self.presentation)
        {
            #[cfg(feature = "benchmarks")]
            let apply_begin = Instant::now();
            let selected = self
                .search_current
                .as_ref()
                .and_then(|old| {
                    usize::try_from(w.get_search_selected())
                        .ok()
                        .and_then(|i| old.rows.get(i))
                })
                .map(|r| r.key);
            let anchor = self
                .search_current
                .as_ref()
                .and_then(|old| {
                    old.rows
                        .get(((-w.get_search_scroll_y()).max(0.) / w.get_search_result_row_height()) as usize)
                })
                .map(|r| r.key);
            let offset = (-w.get_search_scroll_y()).max(0.) % w.get_search_result_row_height();
            let index = selected.and_then(|key| p.rows.iter().position(|r| r.key == key));
            let scroll = anchor
                .and_then(|key| p.rows.iter().position(|r| r.key == key))
                .map_or(0., |i| -(i as f32 * w.get_search_result_row_height() + offset));
            w.set_search_complete(p.complete);
            w.set_search_duplicates_visible(p.duplicates);
            w.set_search_order(p.sort_index);
            w.set_search_matches(p.matches.to_string().into());
            w.set_search_token(p.token);
            if p.duplicates {
                w.set_duplicate_menu_token(w.get_duplicate_menu_token().wrapping_add(1));
                w.set_search_group_first(
                    Rc::new(VecModel::from(p.duplicate_group_first.clone())).into(),
                );
            }
            w.set_search_results(Rc::new(VecModel::from(p.model.clone())).into());
            let mut columns = p.columns.clone();
            self.name_owners(w, &p.owners, &mut columns);
            w.set_search_rows(Rc::new(VecModel::from(columns)).into());
            w.set_search_status(p.status.clone().into());
            w.set_search_scope(p.scope.clone().into());
            w.set_search_age_reference(crate::search_criteria::age_reference(p.reference));
            w.set_search_statistics(p.statistics.clone().into());
            w.set_search_busy(p.busy);
            w.set_search_previous(p.previous);
            w.set_search_next(p.next);
            w.set_search_selected(index.map_or(-1, |i| i as i32));
            w.set_search_full_path(
                index
                    .map_or_else(String::new, |i| label(&p.rows[i].path))
                    .into(),
            );
            w.set_search_scroll_y(scroll);
            self.search_current = Some(p);
            self.request_owner_names(w);
            #[cfg(feature = "benchmarks")]
            {
                self.search_applied_at = Some(Instant::now());
                self.search_apply_ms = apply_begin.elapsed().as_secs_f64() * 1000.;
                if self.native_probe_phases
                    && self
                        .search_current
                        .as_ref()
                        .is_some_and(|p| !p.busy && p.token > 0)
                {
                    i_slint_backend_winit::presentation_probe::phase(3);
                }
            }
        }
    }
}
/// Applies `edit` to the additional condition rows (ADR 0096, tranche 4)
/// and tells the panel how much room is left.
fn edit_conditions(w: &SortSizeWindow, edit: impl FnOnce(&mut Vec<crate::SearchCondition>)) {
    w.set_search_template_pending(0);
    let mut rows: Vec<_> = w.get_search_conditions().iter().collect();
    edit(&mut rows);
    let (condition, group) = crate::search_criteria::condition_room(&rows);
    w.set_search_condition_room(condition);
    w.set_search_group_room(group);
    w.set_search_conditions(Rc::new(VecModel::from(rows)).into());
}
/// The six Windows attribute choices of the panel, in their order.
fn attribute_choices(w: &SortSizeWindow) -> [i32; 6] {
    [
        w.get_search_attribute_hidden(),
        w.get_search_attribute_system(),
        w.get_search_attribute_read_only(),
        w.get_search_attribute_archive(),
        w.get_search_attribute_compressed(),
        w.get_search_attribute_encrypted(),
    ]
}
fn show_attribute_choices(w: &SortSizeWindow, choices: [i32; 6]) {
    w.set_search_attribute_hidden(choices[0]);
    w.set_search_attribute_system(choices[1]);
    w.set_search_attribute_read_only(choices[2]);
    w.set_search_attribute_archive(choices[3]);
    w.set_search_attribute_compressed(choices[4]);
    w.set_search_attribute_encrypted(choices[5]);
}
/// The Atelier search panel as typed (ADR 0097). Sizes are kept in bytes,
/// dates in their ISO form; the period list chooses between dates, ready
/// ages and typed days (RC4).
pub(super) fn read_panel(w: &SortSizeWindow) -> crate::search_criteria::Panel {
    use crate::search_criteria::{
        Combine, DateChoice, KindChoice, PERIOD_DATES, PERIOD_DAYS, PERIOD_PRESETS, Panel, Row,
        date_value, size_value,
    };
    let period = w.get_search_period();
    let (min_age_days, max_age_days, after, before) = match period {
        PERIOD_DATES => (
            String::new(),
            String::new(),
            date_value(&w.get_search_after()),
            date_value(&w.get_search_before()),
        ),
        PERIOD_DAYS => (
            w.get_search_min_age().trim().to_owned(),
            w.get_search_max_age().trim().to_owned(),
            String::new(),
            String::new(),
        ),
        _ => usize::try_from(period - 2)
            .ok()
            .and_then(|i| PERIOD_PRESETS.get(i))
            .map_or_else(Default::default, |(least, most)| {
                ((*least).into(), (*most).into(), String::new(), String::new())
            }),
    };
    let owner = usize::try_from(w.get_search_owner_index())
        .ok()
        .filter(|i| *i > 0)
        .and_then(|i| w.get_search_owner_ids().row_data(i))
        .map(String::from)
        .unwrap_or_default();
    Panel {
        name: w.get_search_name().into(),
        path: w.get_search_path().into(),
        extension: w.get_search_extension().into(),
        glob: w.get_search_glob().into(),
        min_bytes: size_value(&w.get_search_min(), w.get_search_min_unit()),
        max_bytes: size_value(&w.get_search_max(), w.get_search_max_unit()),
        path_length: w.get_search_path_length().into(),
        kind: KindChoice::of(w.get_search_kind()),
        date: DateChoice::of(w.get_search_date_kind()),
        min_age_days,
        max_age_days,
        after,
        before,
        min_allocated: size_value(
            &w.get_search_min_allocated(),
            w.get_search_min_allocated_unit(),
        ),
        max_allocated: size_value(
            &w.get_search_max_allocated(),
            w.get_search_max_allocated_unit(),
        ),
        owner,
        attributes: if w.get_search_attributes_available() {
            crate::search_criteria::attribute_letters(&attribute_choices(w))
        } else {
            String::new()
        },
        case_sensitive: w.get_search_case(),
        combine: Combine::of(w.get_search_combine()),
        conditions: w
            .get_search_conditions()
            .iter()
            .map(|row| Row::from_panel(&row))
            .collect(),
    }
}
/// Fills every field of the panel, conditions included. An owner missing
/// from the list is added to it under its native identity.
pub(super) fn write_panel(w: &SortSizeWindow, panel: &crate::search_criteria::Panel) {
    use crate::search_criteria::size_field;
    w.set_search_name(panel.name.as_str().into());
    w.set_search_path(panel.path.as_str().into());
    w.set_search_extension(panel.extension.as_str().into());
    w.set_search_glob(panel.glob.as_str().into());
    for (bytes, text, unit) in [
        (
            &panel.min_bytes,
            SortSizeWindow::set_search_min as fn(&SortSizeWindow, slint::SharedString),
            SortSizeWindow::set_search_min_unit as fn(&SortSizeWindow, i32),
        ),
        (
            &panel.max_bytes,
            SortSizeWindow::set_search_max,
            SortSizeWindow::set_search_max_unit,
        ),
        (
            &panel.min_allocated,
            SortSizeWindow::set_search_min_allocated,
            SortSizeWindow::set_search_min_allocated_unit,
        ),
        (
            &panel.max_allocated,
            SortSizeWindow::set_search_max_allocated,
            SortSizeWindow::set_search_max_allocated_unit,
        ),
    ] {
        let (value, index) = size_field(bytes);
        text(w, value.into());
        unit(w, index);
    }
    w.set_search_path_length(panel.path_length.as_str().into());
    w.set_search_kind(panel.kind.index());
    w.set_search_date_kind(panel.date.index());
    w.set_search_period(crate::search_criteria::period_of(panel));
    w.set_search_min_age(panel.min_age_days.as_str().into());
    w.set_search_max_age(panel.max_age_days.as_str().into());
    w.set_search_after(panel.after.as_str().into());
    w.set_search_before(panel.before.as_str().into());
    show_owner(w, &panel.owner);
    show_attribute_choices(w, crate::search_criteria::attribute_choices(&panel.attributes));
    w.set_search_case(panel.case_sensitive);
    w.set_search_combine(panel.combine.index());
    edit_conditions(w, |rows| {
        *rows = panel
            .conditions
            .iter()
            .map(crate::search_criteria::Row::to_panel)
            .collect();
    });
}
/// Selects `owner` (native identity text) in the owner list, adding it at
/// the end when the inventory shown does not list it.
fn show_owner(w: &SortSizeWindow, owner: &str) {
    let owner = owner.trim();
    if owner.is_empty() {
        w.set_search_owner_index(0);
        return;
    }
    let ids = w.get_search_owner_ids();
    if let Some(index) = ids.iter().position(|id| id.as_str() == owner) {
        w.set_search_owner_index(index as i32);
        return;
    }
    let mut ids: Vec<slint::SharedString> = ids.iter().collect();
    let mut labels: Vec<slint::SharedString> = w.get_search_owner_labels().iter().collect();
    if ids.is_empty() {
        ids.push(Default::default());
        labels.push(tr!("Any owner").into());
    }
    ids.push(owner.into());
    labels.push(owner.into());
    w.set_search_owner_ids(Rc::new(VecModel::from(ids)).into());
    w.set_search_owner_labels(Rc::new(VecModel::from(labels)).into());
    w.set_search_owner_index(w.get_search_owner_ids().row_count() as i32 - 1);
}
fn panel_message(error: crate::search_criteria::PanelError) -> String {
    use crate::search_criteria::PanelError;
    match error {
        PanelError::Bytes => tr!("Invalid size: type a number, such as 10 or 1.5.").into(),
        PanelError::SizeRange => tr!("Invalid size range.").into(),
        PanelError::PathLength => tr!("Invalid path length.").into(),
        PanelError::Age => tr!("Invalid age.").into(),
        PanelError::Date => {
            tr!("Invalid date: choose it in the calendar, or type it as 2026-03-31.").into()
        }
        PanelError::DateRange => tr!("Invalid date range: the first date is after the second.").into(),
        PanelError::Owner => tr!("Invalid owner: type a UID, or a SID such as S-1-5-21-….").into(),
        PanelError::Attributes => tr!("Invalid attributes: type letters among R, H, S, A, T, P, L, C, O, E, each once, with a minus sign to exclude one, such as H, -S.").into(),
        PanelError::Query => tr!("Invalid search query.").into(),
    }
}
impl Host {
    /// Opens the saved searches of the local profile (ADR 0097). An
    /// unreadable file is left as it is and refuses every write.
    pub(crate) fn open_templates(&mut self, w: &SortSizeWindow, path: PathBuf) {
        let library = crate::search_templates::Library::open(path);
        if !library.readable() {
            w.set_search_status(
                tr!("Saved searches could not be read; the file is left unchanged.").into(),
            );
        }
        self.templates = Some(library);
        self.show_templates(w, None);
    }
    fn show_templates(&self, w: &SortSizeWindow, selected: Option<usize>) {
        let (names, writable) = self
            .templates
            .as_ref()
            .map_or((Vec::new(), false), |library| (library.names(), library.readable()));
        let names: Vec<slint::SharedString> = names.into_iter().map(Into::into).collect();
        w.set_search_template_names(Rc::new(VecModel::from(names)).into());
        w.set_search_templates_writable(writable);
        w.set_search_template_index(selected.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
        w.set_search_template_pending(0);
    }
    fn chosen_template(&self, w: &SortSizeWindow) -> Option<(usize, crate::search_templates::Template)> {
        let index = usize::try_from(w.get_search_template_index()).ok()?;
        let template = self.templates.as_ref()?.get(index)?.clone();
        Some((index, template))
    }
    /// Fills the panel from the chosen template and runs the search.
    pub(super) fn apply_template(&mut self, w: &SortSizeWindow) {
        w.set_search_template_pending(0);
        let Some((_, template)) = self.chosen_template(w) else {
            return;
        };
        write_panel(w, &template.panel);
        w.set_search_template_name(template.name.as_str().into());
        w.set_search_statistics_visible(false);
        self.begin_search(w);
    }
    /// Saves the panel under the typed name; an existing name asks for a
    /// second press, on Replace.
    pub(super) fn save_template(&mut self, w: &SortSizeWindow) {
        use crate::search_templates::{MAX_NAME_CHARS, MAX_TEMPLATES, Refusal};
        let replace = w.get_search_template_pending() == 1;
        w.set_search_template_pending(0);
        let Some(library) = self.templates.as_mut() else {
            w.set_search_status(tr!("Saved searches are unavailable: no profile folder.").into());
            return;
        };
        let panel = read_panel(w);
        let query = match panel.query() {
            Ok(query) => query,
            Err(error) => {
                w.set_search_status(panel_message(error).into());
                return;
            }
        };
        let Some(criteria) = crate::search_templates::criteria_document(&query) else {
            w.set_search_status(tr!("Nothing to save: the search has no criterion.").into());
            return;
        };
        let name = w.get_search_template_name().trim().to_owned();
        let replaced = replace && library.find(&name).is_some();
        let status = match library.save(&name, panel, criteria, replace) {
            Ok(index) => {
                self.show_templates(w, Some(index));
                w.set_search_template_name(name.as_str().into());
                if replaced {
                    tr_format!("Saved search replaced: {}.", name)
                } else {
                    tr_format!("Search saved as {}.", name)
                }
            }
            Err(Refusal::Exists(index)) => {
                w.set_search_template_index(i32::try_from(index).unwrap_or(-1));
                w.set_search_template_pending(1);
                tr_format!("A saved search is named {}: press Replace to overwrite it.", name)
            }
            Err(Refusal::Unreadable) => {
                tr!("Saved searches could not be read; the file is left unchanged.").into()
            }
            Err(Refusal::EmptyName) => tr!("Enter a name for the saved search.").into(),
            Err(Refusal::NameTooLong) => {
                tr_format!("A name holds at most {} characters.", MAX_NAME_CHARS)
            }
            Err(Refusal::Full) => tr_format!("At most {} saved searches.", MAX_TEMPLATES),
            Err(Refusal::TooLarge) => tr!("The saved searches file would be too large.").into(),
            Err(Refusal::Write) => tr!("The saved search could not be written.").into(),
        };
        w.set_search_status(status.into());
    }
    /// Deletes the chosen template on a second press, on Confirm deletion.
    /// Only the saved searches file changes.
    pub(super) fn delete_template(&mut self, w: &SortSizeWindow) {
        let Some((index, template)) = self.chosen_template(w) else {
            return;
        };
        if w.get_search_template_pending() != 2 {
            w.set_search_template_pending(2);
            w.set_search_status(
                tr_format!("Press Confirm deletion to delete {}.", template.name).into(),
            );
            return;
        }
        w.set_search_template_pending(0);
        let Some(library) = self.templates.as_mut() else {
            return;
        };
        let status = match library.remove(index) {
            Ok(()) => {
                self.show_templates(w, None);
                tr_format!("Saved search deleted: {}.", template.name)
            }
            Err(crate::search_templates::Refusal::Unreadable) => {
                tr!("Saved searches could not be read; the file is left unchanged.").into()
            }
            Err(_) => tr!("The saved search could not be written.").into(),
        };
        w.set_search_status(status.into());
    }
}
fn superseded(lane: &Lane, id: u64) -> bool {
    lane.stop
        || lane.start.is_some()
        || lane.navigation.is_some()
        || lane.search.is_some()
        || lane
            .cache
            .as_ref()
            .is_some_and(|request| !matches!(request.action, super::cache::Action::Refresh))
        || lane.search_current != Some(id)
}
impl Drop for Host {
    fn drop(&mut self) {
        self.cache_cancel.cancel();
        self.search_cancel.cancel();
    }
}
pub(super) fn connect(w: &SortSizeWindow, c: &Rc<RefCell<Controller>>, h: &Rc<RefCell<Host>>) {
    w.set_long_path_threshold(crate::search_criteria::long_path_threshold());
    macro_rules! connect {($method:ident,|$w:ident,$h:ident,$c:ident $(,$arg:ident)*|$body:block)=>{{let weak=w.as_weak();let h=h.clone();let c=c.clone();w.$method(move |$($arg),*|{if let Some($w)=weak.upgrade(){#[allow(unused_mut)]let mut $h=h.borrow_mut();#[allow(unused_mut)]let mut $c=c.borrow_mut();let _scope=$c.presentation.enter();$body}});}};}
    connect!(on_show_analysis, |w, h, c| {
        h.show_analysis(&w, &c);
    });
    connect!(on_close_search, |w, h, _c| {
        h.close_search(&w);
        h.navigate(Navigate::Refresh);
    });
    connect!(on_search_submit, |w, h, _c| {
        if w.get_duplicate_mode() == 0 {
            h.begin_search(&w);
        }
    });
    // ADR 0096, tranche 4: rows of additional conditions, edited in place.
    // RC4: year, month and day of a typed date for the calendar, or of
    // today when the field holds none.
    w.on_search_date_parts(|text| {
        let (year, month, day) = crate::search_criteria::parse_date(&text)
            .unwrap_or_else(crate::search_criteria::today);
        Rc::new(VecModel::from(vec![year, month as i32, day as i32])).into()
    });
    w.on_search_date_text(|year, month, day| {
        crate::search_criteria::date_text(year, month.max(1) as u32, day.max(1) as u32).into()
    });
    w.set_search_attributes_available(cfg!(windows));
    connect!(on_search_add_condition, |w, _h, _c| {
        edit_conditions(&w, |rows| {
            crate::search_criteria::add_condition(rows, None);
        });
    });
    connect!(on_search_add_group, |w, _h, _c| {
        edit_conditions(&w, |rows| {
            crate::search_criteria::add_group(rows);
        });
    });
    connect!(on_search_add_to_group, |w, _h, _c, index| {
        edit_conditions(&w, |rows| {
            crate::search_criteria::add_condition(rows, usize::try_from(index).ok());
        });
    });
    connect!(on_search_remove_condition, |w, _h, _c, index| {
        edit_conditions(&w, |rows| {
            if let Ok(index) = usize::try_from(index) {
                crate::search_criteria::remove_condition(rows, index);
            }
        });
    });
    // RC4: empty every criterion, conditions included.
    connect!(on_search_clear, |w, _h, _c| {
        write_panel(&w, &crate::search_criteria::Panel::default());
        w.set_search_status("".into());
    });
    // ADR 0097: saved searches.
    connect!(on_search_template_apply, |w, h, _c| {
        h.apply_template(&w);
    });
    connect!(on_search_template_save, |w, h, _c| {
        h.save_template(&w);
    });
    connect!(on_search_template_delete, |w, h, _c| {
        h.delete_template(&w);
    });
    connect!(on_search_cancel, |w, h, _c| {
        if w.get_duplicate_mode() > 0 {
            h.cancel_duplicate_verification(&w);
            return;
        }
        h.search_cancel.cancel();
        let mut l = h.service.lane.lock().unwrap();
        if l.search.take().is_some() {
            w.set_search_busy(false);
            w.set_search_status(tr!("Search cancelled; the scan continues.").into());
        }
    });
    connect!(on_search_page, |_w, h, _c, token, next| {
        if _w.get_duplicate_mode() > 0 {
            h.page_duplicates(next);
            return;
        }
        if h.search_current.as_ref().is_some_and(|p| p.token == token) {
            h.service.lane.lock().unwrap().search_page = Some((token, next));
        }
    });
    connect!(on_search_sort, |w, h, _c, token, index| {
        if !h.search_cancel.is_cancelled()
            && h.search_current
                .as_ref()
                .is_some_and(|p| p.token == token && !p.busy && !p.duplicates)
            && (0..SORT_ORDERS).contains(&index)
        {
            h.service.lane.lock().unwrap().search_sort = Some((token, index));
            w.set_search_busy(true);
            w.set_search_status(tr!("Preparing inventory…").into());
        }
    });
    connect!(on_search_duplicates, |w, h, _c, token| {
        if !h.search_cancel.is_cancelled()
            && h.search_current
                .as_ref()
                .is_some_and(|p| p.token == token && !p.busy && !p.duplicates)
        {
            h.service.lane.lock().unwrap().search_duplicates =
                Some((token, duplicate_ui::effective_profile(&w)));
            w.set_search_busy(true);
            w.set_search_status(tr!("Preparing inventory…").into());
        }
    });
    connect!(on_search_stats, |w, h, _c, token| {
        if !h.search_cancel.is_cancelled()
            && h.search_current.as_ref().is_some_and(|p| p.token == token)
        {
            h.service.lane.lock().unwrap().search_statistics = Some(token);
            w.set_search_busy(true);
        }
    });
    connect!(on_search_select, |w, h, _c, token, index, reveal| {
        if w.get_duplicate_mode() > 0 {
            h.select_duplicate(&w, index);
            return;
        }
        if let Some(p) = h
            .search_current
            .as_ref()
            .filter(|p| p.token == token && p.id == h.search_id)
            && let Some(row) = usize::try_from(index).ok().and_then(|i| p.rows.get(i))
        {
            let key = row.key;
            w.set_search_selected(index);
            w.set_search_full_path(label(&row.path).into());
            if reveal {
                w.set_entry_path(label(&row.path).into());
                h.selected = Some(key);
                h.close_search(&w);
                h.navigate(Navigate::Reveal(key));
            }
        }
    });
    connect!(on_memory_limit_apply, |w, _h, c| {
        let text = w.get_memory_limit();
        let bytes = if text.trim().is_empty() {
            None
        } else {
            let Some(bytes) = text
                .trim()
                .parse::<u64>()
                .ok()
                .and_then(crate::display_preferences::memory_limit_bytes)
            else {
                w.set_memory_status(
                    tr!("Enter at least 128 MiB, or leave empty for automatic.").into(),
                );
                return;
            };
            Some(bytes)
        };
        c.preferences.memory_bytes = bytes;
        Governor::global().set_byte_limit(bytes);
        let units = c.preferences.units;
        c.display_changed(&w, units);
    });
    connect!(on_memory_select, |w, _h, c, index| {
        if let Some(mode) = usize::try_from(index).ok().and_then(|i| MODES.get(i)) {
            let previous = c.preferences.units;
            c.preferences.memory = *mode;
            c.display_changed(&w, previous);
        }
    });
}

#[cfg(test)]
#[test]
fn explicit_duplicate_late_publication_preserves_new_mailbox_and_controls() {
    crate::test_gate::hold();
    // The old worker has already prepared its response before another UI
    // intention wins. Exercise that interleaving without a scheduling delay.
    for changed in 0..4 {
        let mode = RunMode {
            initial_duplicates: Some(DuplicateFileProfile::Exhaustive),
            epoch: Some((10, 12)),
        };
        let old = Prepared::error(7, "old completed response".into());
        let mut state = Lane::default();
        state.source_epoch = 10;
        state.view_epoch = 12;
        state.search_current = Some(7);
        let lane = Shared::detached(state);
        let output = Shared::detached(None);
        {
            let mut current = lane.lock().unwrap();
            match changed {
                0 => current.search_current = Some(8),
                1 => current.source_epoch = 11,
                2 => current.view_epoch = 13,
                _ => current.stop = true,
            }
            current.search_page = Some((91, true));
            current.search_statistics = Some(91);
            current.search_duplicates = Some((91, DuplicateFileProfile::Exhaustive));
            current.search_sort = Some((91, 2));
            current.search_refresh = true;
            *output.lock().unwrap() = Some(Prepared::error(8, "new response".into()));
        }
        assert!(!mode.publish(&lane, &output, old));
        let page = output.lock().unwrap();
        assert_eq!(page.as_ref().unwrap().id, 8);
        assert_eq!(page.as_ref().unwrap().status, "new response");
        drop(page);
        let current = lane.lock().unwrap();
        assert_eq!(current.search_page, Some((91, true)));
        assert_eq!(current.search_statistics, Some(91));
        assert_eq!(
            current.search_duplicates,
            Some((91, DuplicateFileProfile::Exhaustive))
        );
        assert_eq!(current.search_sort, Some((91, 2)));
        assert!(current.search_refresh);
    }
    let mut state = Lane::default();
    state.source_epoch = 10;
    state.view_epoch = 12;
    state.search_current = Some(7);
    let lane = Shared::detached(state);
    let output = Shared::detached(None);
    let mode = RunMode {
        initial_duplicates: Some(DuplicateFileProfile::Exhaustive),
        epoch: Some((10, 12)),
    };
    assert!(mode.publish(
        &lane,
        &output,
        Prepared::error(7, "current response".into())
    ));
    assert_eq!(output.lock().unwrap().as_ref().unwrap().id, 7);
}
