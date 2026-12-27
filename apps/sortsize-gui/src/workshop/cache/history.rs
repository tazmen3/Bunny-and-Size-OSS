//! Presentation of retained measurements. Sizes are logical bytes per path.
use super::*;
use crate::{EvolutionRow, HistoryRow, units::Units};
use sortsize_store::inventory::{
    Result,
    differential::{RootChange, largest_root_entries},
};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Report {
    pub heading: String,
    pub scope: String,
    pub rows: Vec<HistoryRow>,
    pub compared: Option<[ArchivePoint; 2]>,
    pub note: String,
}

/// Identity and data represented by a complete point on this timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ArchivePoint {
    context: AcquisitionContext,
    root: std::ffi::OsString,
    continuity: [u8; 32],
    started: i64,
    measured: i64,
    bytes: u64,
}

impl ArchivePoint {
    fn read(saved: &Saved) -> Option<Self> {
        if !retained(saved) || saved.coverage != ScopeCoverage::Complete || saved.unknown != 0 {
            return None;
        }
        Some(Self {
            context: saved.context,
            continuity: saved.continuity?,
            started: saved.started,
            measured: saved.measured?,
            bytes: saved.logical?,
            root: saved.root.as_os_str().to_owned(),
        })
    }

    fn matches(&self, saved: &Saved) -> bool {
        saved.context == self.context && Self::read(saved).as_ref() == Some(self)
    }
}

pub(super) struct Evolution {
    pub root: String,
    anchor: i64,
    selected: i32,
    measures: Vec<Measure>,
    pub pair: Option<[ArchivePoint; 2]>,
    latest: Option<(usize, u64)>,
    earlier: Option<(usize, u64)>,
}

struct Measure {
    time: i64,
    coverage: ScopeCoverage,
    same_scope: bool,
    logical: Option<u64>,
    comparable: Option<u64>,
}

pub(super) struct Timeline {
    pub rows: Vec<EvolutionRow>,
    pub anchor: String,
    pub selected: i32,
    pub latest_date: String,
    pub latest_size: String,
    pub earlier_date: String,
    pub exact_delta: String,
    pub display_delta: String,
    pub period_start: String,
    pub period_delta: String,
    pub period_exact: String,
    pub size_ticks: Vec<slint::SharedString>,
    pub first: String,
    pub middle: String,
    pub middle_x: f32,
    pub last: String,
}

pub(super) fn retained(saved: &Saved) -> bool {
    !is_snapshot(saved) && saved.measured.is_some()
}

pub(super) fn coverage(coverage: ScopeCoverage) -> &'static str {
    match coverage {
        ScopeCoverage::Complete => tr!("Complete"),
        ScopeCoverage::Partial => tr!("Partial"),
        ScopeCoverage::Unknown => tr!("Unknown"),
    }
}

pub(super) fn size(units: Units, logical: Option<u64>) -> String {
    logical.map_or_else(|| tr!("Unavailable").into(), |n| units.format_file(n))
}

pub(super) fn delta(units: Units, n: i128) -> String {
    format!("{}{}", sign(n), units.format_file(n.unsigned_abs() as u64))
}

fn sign(n: i128) -> &'static str {
    match n.cmp(&0) {
        std::cmp::Ordering::Less => "−",
        std::cmp::Ordering::Equal => "",
        std::cmp::Ordering::Greater => "+",
    }
}

fn entry(
    row: impl Into<slint::SharedString>,
    type_label: &str,
    units: Units,
    magnitude: u64,
    peak: u64,
    direction: i32,
) -> HistoryRow {
    let prefix = sign(i128::from(direction));
    HistoryRow {
        title: row.into(),
        state: type_label.into(),
        value: format!("{prefix}{}", units.format_file(magnitude)).into(),
        exact: format!("{prefix}{}", tr_count!("{n} byte", "{n} bytes", magnitude)).into(),
        bytes: format!("{}{magnitude}", if direction < 0 { "-" } else { "" }).into(),
        fraction: (magnitude as f64 / peak.max(1) as f64) as f32,
        direction,
    }
}

pub(super) fn open_selected(request: &Request, saved: &Saved) -> Result<service::Active> {
    let active = service::Active::open_saved(request.epoch, saved, None, &request.cancel)?;
    let actual = active.session.store().saved(saved.context.generation)?;
    let comparison_data_changed = matches!(request.action, Action::CompareSaved(..))
        && (actual.started != saved.started
            || actual.coverage != saved.coverage
            || actual.unknown != saved.unknown
            || actual.logical != saved.logical
            || actual.continuity != saved.continuity);
    if actual.context != saved.context
        || actual.root.as_os_str() != saved.root.as_os_str()
        || actual.measured != saved.measured
        || comparison_data_changed
    {
        return Err(sortsize_store::inventory::Error::Contract(
            "saved measure changed; refresh the catalogue",
        ));
    }
    Ok(active)
}

pub(super) fn ranking(request: &Request, saved: &Saved, units: Units) -> Result<Report> {
    let scratch = service::work_location()?.temporary("bunny-ranking-")?;
    let source = open_selected(request, saved)?;
    let store = source.session.store();
    let lease = store.lease(saved.context.generation)?;
    let measurement = &lease.measurement;
    let entries = largest_root_entries(&lease, scratch.path(), &request.cancel)?;
    let peak = entries.largest.iter().map(|r| r.logical).max().unwrap_or(0);
    let mut rows = entries
        .largest
        .into_iter()
        .map(|r| {
            entry(
                label(Path::new(&r.name)),
                if r.is_folder {
                    tr!("Folder")
                } else {
                    tr!("File")
                },
                units,
                r.logical,
                peak,
                0,
            )
        })
        .collect::<Vec<_>>();
    if entries.others > 0 {
        // The list is limited: its last line says what it leaves out. No bar,
        // since a sum does not compare with single entries.
        rows.push(HistoryRow {
            fraction: 0.,
            ..entry(
                tr_format!(
                    "Other entries ({})",
                    crate::number_format::integer(entries.others.into())
                ),
                "",
                units,
                entries.others_logical,
                peak,
                0,
            )
        });
    }
    Ok(Report {
        heading: tr!("Largest entries · observed logical size").into(),
        scope: format!(
            "{}\n{} · {} · {}\n{}",
            label(&measurement.root),
            format_args!(
                "{}: {}",
                tr!("Acquisition date"),
                date(measurement.measured)
            ),
            coverage(measurement.coverage),
            super::printable::observed(
                measurement.logical,
                measurement.unknown,
                measurement.coverage != ScopeCoverage::Complete,
                units,
            ),
            if rows.is_empty() {
                tr!("No entries with a known logical size.")
            } else {
                tr!("Direct files and immediate folders, including their descendants.")
            }
        ),
        rows,
        ..Default::default()
    })
}

pub(super) fn contributions(
    diff: &Diff<'_>,
    changes: &[RootChange],
    units: Units,
    archives: [&Saved; 2],
) -> Report {
    let (old, new) = diff.measurements();
    // Each delta is the difference of two u64 logical sizes.
    let peak = changes
        .iter()
        .map(|r| r.delta.unsigned_abs() as u64)
        .max()
        .unwrap_or(0);
    let rows = changes
        .iter()
        .map(|r| {
            entry(
                label(Path::new(&r.name)),
                "",
                units,
                r.delta.unsigned_abs() as u64,
                peak,
                r.delta.signum() as i32,
            )
        })
        .collect::<Vec<_>>();
    let note = if !diff.summary().compatible {
        tr!("The two scopes could not be matched.")
    } else if diff.summary().comparable_delta.is_none() {
        tr!("The comparison needs two complete measures with known logical totals.")
    } else if rows.is_empty() {
        tr!("No logical size changes in immediate folders.")
    } else {
        tr!(
            "Up to five increases and five decreases among immediate folders. Direct files also affect the total."
        )
    };
    let scope = if old.root == new.root {
        label(&old.root)
    } else {
        format!("{} → {}", label(&old.root), label(&new.root))
    };
    // open_selected revalidated both archive descriptors before the leases.
    // Only attest the numbers that the completed differential itself verified.
    let compared = if diff.summary().finished
        && diff.summary().compatible
        && diff.summary().comparable_delta.is_some()
        && diff.summary().old_unknown == 0
        && diff.summary().new_unknown == 0
        && diff.summary().old_logical == archives[0].logical
        && diff.summary().new_logical == archives[1].logical
    {
        ArchivePoint::read(archives[0])
            .zip(ArchivePoint::read(archives[1]))
            .map(|(a, b)| [a, b])
    } else {
        None
    };
    Report {
        heading: tr!("Folder changes · logical size").into(),
        scope: format!("{scope}\n{note}"),
        rows,
        compared,
        note: note.into(),
    }
}

/// Keep every retained acquisition at this native path in date order. A different
/// scope or incomplete acquisition occupies a position but breaks the line.
pub(super) fn evolution(selected: &Saved, catalogue: &[Saved]) -> Evolution {
    let mut seen = HashSet::new();
    let mut archives = catalogue
        .iter()
        .filter(|s| {
            !is_snapshot(s)
                && s.root.as_os_str() == selected.root.as_os_str()
                && seen.insert(s.context)
        })
        .collect::<Vec<_>>();
    archives.sort_by_key(|s| {
        (
            s.measured.unwrap_or(s.started),
            s.started,
            s.context.inventory.0,
            s.context.generation.0,
        )
    });
    let anchor_index = archives.iter().position(|s| s.context == selected.context);
    let measures = archives
        .iter()
        .map(|s| {
            let same_scope = selected.same_scope(s);
            let coverage = if s.measured.is_some() {
                s.coverage
            } else {
                ScopeCoverage::Partial
            };
            let complete = coverage == ScopeCoverage::Complete;
            // Partial acquisitions can carry an observed subtotal. A sum of
            // zero with missing sizes cannot establish a zero-byte measure.
            let logical = s
                .logical
                .filter(|&n| s.unknown == 0 || (!complete && n > 0));
            Measure {
                time: s.measured.unwrap_or(s.started),
                coverage,
                same_scope,
                logical,
                comparable: logical.filter(|_| same_scope && complete),
            }
        })
        .collect::<Vec<_>>();
    let mut comparable = measures
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(i, m)| m.comparable.map(|n| (i, n)));
    let latest = comparable.next();
    let earlier =
        latest.and_then(|(i, _)| comparable.find(|(j, _)| measures[*j].time < measures[i].time));
    Evolution {
        root: label(&selected.root),
        anchor: selected.measured.unwrap_or(selected.started),
        selected: latest
            .map(|(i, _)| i)
            .or(anchor_index)
            .map_or(-1, |i| i as i32),
        pair: earlier.zip(latest).and_then(|((old, _), (new, _))| {
            Some([
                ArchivePoint::read(archives[old])?,
                ArchivePoint::read(archives[new])?,
            ])
        }),
        measures,
        latest,
        earlier,
    }
}

impl Evolution {
    /// The second selector has a placeholder and lists only retained archives.
    pub(super) fn comparison_indices(&self, catalogue: &[Saved]) -> Option<(i32, i32)> {
        let [old, new] = self.pair.as_ref()?;
        let earlier = catalogue.iter().position(|s| old.matches(s))?;
        let later = catalogue
            .iter()
            .filter(|s| retained(s))
            .position(|s| new.matches(s))?;
        Some((earlier as i32, later as i32 + 1))
    }

    pub(super) fn matches_report(&self, report: &Report, indices: Option<(i32, i32)>) -> bool {
        indices.is_some() && self.pair.is_some() && self.pair == report.compared
    }

    pub(super) fn timeline(&self, units: Units) -> Timeline {
        let axis_max = self
            .measures
            .iter()
            .filter_map(|m| m.comparable)
            .max()
            .unwrap_or(0)
            .max(2);
        let axis_max = axis_max.saturating_add(axis_max % 2);
        let first = self.measures.first().map_or(self.anchor, |m| m.time);
        let last = self.measures.last().map_or(first, |m| m.time);
        let range = i128::from(last) - i128::from(first);
        let midpoint = (range > 1).then(|| (i128::from(first) + range / 2) as i64);
        let tick_label = |time| axis_date(time, first, midpoint, last);
        // A gap at a shared timestamp must remain visible even if a complete
        // measurement at the same instant would otherwise bridge both sides.
        let gaps: HashSet<_> = self
            .measures
            .iter()
            .filter(|m| m.comparable.is_none())
            .map(|m| m.time)
            .collect();
        let mut previous = None;
        let rows = self
            .measures
            .iter()
            .map(|m| {
                let x = if range == 0 {
                    0.5
                } else {
                    ((i128::from(m.time) - i128::from(first)) as f64 / range as f64) as f32
                };
                let y = m
                    .comparable
                    .map_or(1., |n| ((axis_max - n) as f64 / axis_max as f64) as f32);
                let can_connect = !gaps.contains(&m.time);
                let from = previous.filter(|(timestamp, _, _)| can_connect && *timestamp < m.time);
                let (_, previous_x, previous_y) = from.unwrap_or((m.time, x, y));
                previous = can_connect.then_some((m.time, x, y));
                let coverage = match m.coverage {
                    ScopeCoverage::Complete => tr!("Complete"),
                    ScopeCoverage::Partial => tr!("Partial"),
                    ScopeCoverage::Unknown => tr!("Unknown"),
                };
                let coverage = if m.same_scope {
                    coverage.into()
                } else {
                    format!("{coverage} · {}", tr!("Incomparable scope"))
                };
                EvolutionRow {
                    date: date(m.time).into(),
                    size: size(units, m.logical).into(),
                    bytes: m.logical.map_or_else(String::new, |n| n.to_string()).into(),
                    coverage: coverage.into(),
                    x,
                    y,
                    previous_x,
                    previous_y,
                    connect: from.is_some(),
                    gap: m.comparable.is_none(),
                }
            })
            .collect();
        let mut timeline = Timeline {
            rows,
            anchor: date(self.anchor),
            selected: self.selected,
            latest_date: String::new(),
            latest_size: String::new(),
            earlier_date: String::new(),
            exact_delta: String::new(),
            display_delta: String::new(),
            period_start: String::new(),
            period_delta: String::new(),
            period_exact: String::new(),
            size_ticks: Vec::new(),
            first: if self.measures.is_empty() {
                String::new()
            } else {
                tick_label(first)
            },
            middle: midpoint.map_or_else(String::new, tick_label),
            middle_x: if range > 1 {
                ((range / 2) as f64 / range as f64) as f32
            } else {
                0.5
            },
            last: if range > 0 {
                tick_label(last)
            } else {
                String::new()
            },
        };
        if let Some((latest, bytes)) = self.latest {
            // Use automatic exponents for ticks so forced large units cannot
            // make distinct marks display the same rounded number.
            let axis_units = units.with_size_unit(0);
            timeline.size_ticks = [axis_max, axis_max / 2, 0]
                .map(|n| slint::SharedString::from(axis_units.format(n)))
                .into();
            timeline.latest_date = date(self.measures[latest].time);
            timeline.latest_size = units.format_file(bytes);
            if let Some((earlier, previous_bytes)) = self.earlier {
                timeline.earlier_date = date(self.measures[earlier].time);
                let change = i128::from(bytes) - i128::from(previous_bytes);
                timeline.exact_delta = exact_delta(change);
                timeline.display_delta = delta(units.with_size_unit(0), change);
                if let Some((m, start)) =
                    self.measures.iter().find_map(|m| Some((m, m.comparable?)))
                {
                    let net = i128::from(bytes) - i128::from(start);
                    timeline.period_start = date(m.time);
                    timeline.period_delta = delta(units.with_size_unit(0), net);
                    timeline.period_exact = exact_delta(net);
                }
            }
        }
        timeline
    }
}

fn axis_date(time: i64, first: i64, middle: Option<i64>, last: i64) -> String {
    let full = date(time);
    let Some((calendar, clock)) = full.rsplit_once(' ') else {
        return full;
    };
    const DAY: i64 = 86_400;
    let day = |t| crate::date_label::local_seconds(t).div_euclid(i128::from(DAY));
    if first != last && day(first) == day(last) {
        return clock.into();
    }
    let shares_day = [Some(first), middle, Some(last)]
        .into_iter()
        .flatten()
        .any(|t| t != time && day(t) == day(time));
    if i128::from(last) - i128::from(first) >= i128::from(DAY) && !shares_day {
        return calendar.into();
    }
    full
}

fn exact_delta(delta: i128) -> String {
    let magnitude = delta.unsigned_abs() as u64;
    format!(
        "{}{}",
        sign(delta),
        tr_count!("{n} byte", "{n} bytes", magnitude)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Calendar and clock of a displayed date.
    fn parts(time: i64) -> (String, String) {
        let full = date(time);
        let (calendar, clock) = full.rsplit_once(' ').unwrap();
        (calendar.into(), clock.into())
    }

    #[test]
    fn axis_omits_redundant_clocks_and_keeps_distinct_local_instants() {
        crate::test_gate::hold();
        let _scope = crate::presentation::Context {
            language: crate::locale::Language::French,
            ..Default::default()
        }
        .enter();
        let day = 86_400;
        // Local midnight, whatever the zone of the machine running the test.
        let midnight = (day - crate::date_label::local_seconds(day) as i64) + day;
        let (calendar, clock) = (|t| parts(t).0, |t| parts(t).1);
        assert_eq!(axis_date(midnight, midnight, Some(midnight + day), midnight + 2 * day), calendar(midnight));
        assert_eq!(axis_date(midnight + day, midnight, Some(midnight + day), midnight + 2 * day), calendar(midnight + day));
        assert_eq!(clock(midnight + 92), "00:01:32");
        assert_eq!(axis_date(midnight + 92, midnight, Some(midnight + 46), midnight + 92), "00:01:32");
        assert_eq!(axis_date(8, 8, None, 8), date(8));
        // One second apart, on two local days: only the full date tells them apart.
        assert_eq!(axis_date(midnight - 1, midnight - 1, None, midnight), date(midnight - 1));
        // A wide chart may show two ticks on the first day.
        assert_eq!(axis_date(midnight, midnight, Some(midnight + day / 2), midnight + day), date(midnight));
    }

    #[test]
    fn report_bars_compare_magnitudes_even_when_display_units_round_together() {
        crate::test_gate::hold();
        let units = Units::DecimalFixed(4);
        let small = entry("small", "", units, 1, 4, -1);
        let large = entry("large", "", units, 4, 4, -1);
        assert_eq!(small.value, large.value);
        assert_ne!(small.exact, large.exact);
        assert_eq!((small.fraction, large.fraction), (0.25, 1.0));
        assert_eq!(small.direction, -1);
        assert_eq!(entry("empty", "", units, 0, 0, 0).fraction, 0.0);
    }

    fn saved(id: u64, time: i64, logical: u64) -> Saved {
        Saved {
            directory: format!("inv-{id}").into(),
            context: AcquisitionContext {
                inventory: InventoryId(u128::from(id)),
                generation: GenerationId(1),
                source: SourceId(1),
                scan: ScanId(id),
                policy: PolicyId(1),
                mount: MountEpoch(1),
                run: RunEpoch(1),
                validation: ValidationEpoch(1),
            },
            root: "native-root".into(),
            started: time,
            measured: Some(time),
            coverage: ScopeCoverage::Complete,
            logical: Some(logical),
            unknown: 0,
            continuity: Some([2; 32]),
        }
    }

    #[test]
    fn timeline_uses_elapsed_time_and_breaks_at_partial_or_replaced_roots() {
        crate::test_gate::hold();
        let first = saved(1, 10, 1000);
        let mut partial = saved(2, 20, 700);
        partial.coverage = ScopeCoverage::Partial;
        let next = saved(3, 30, 7000);
        let mut replaced = saved(4, 40, 9000);
        replaced.continuity = Some([3; 32]);
        let later = saved(5, 50, 6000);
        let last = saved(6, 90, 8000);
        let mut automatic = saved(7, 100, 10000);
        automatic.directory = "auto-example.sqlite".into();
        let mut elsewhere = saved(8, 1, 10000);
        elsewhere.root = "another-root".into();
        let timeline = evolution(
            &first,
            &[
                last,
                next,
                later,
                first.clone(),
                first.clone(),
                partial,
                replaced,
                automatic,
                elsewhere,
            ],
        )
        .timeline(Units::Decimal);
        let points = timeline.rows;
        assert_eq!(points.len(), 6);
        assert_eq!(
            points.iter().map(|p| p.x).collect::<Vec<_>>(),
            [0., 0.125, 0.25, 0.375, 0.5, 1.]
        );
        assert_eq!(
            points.iter().map(|p| p.gap).collect::<Vec<_>>(),
            [false, true, false, true, false, false]
        );
        assert_eq!(
            points.iter().map(|p| p.connect).collect::<Vec<_>>(),
            [false, false, false, false, false, true]
        );
        assert_eq!(points[0].y, 0.875);
        assert_eq!(points[5].y, 0.);
    }

    #[test]
    fn old_inventory_without_native_proof_is_still_listed_without_a_curve() {
        crate::test_gate::hold();
        let mut legacy = saved(1, 10, 1000);
        legacy.continuity = None;
        let timeline = evolution(&legacy, std::slice::from_ref(&legacy)).timeline(Units::Binary);
        assert!(timeline.latest_size.is_empty());
        assert!(timeline.size_ticks.is_empty());
        assert_eq!(timeline.selected, 0);
        assert!(timeline.rows[0].gap);
    }

    #[test]
    fn period_and_folder_comparison_use_different_endpoints() {
        crate::test_gate::hold();
        let _scope = crate::presentation::Context {
            language: crate::locale::Language::English,
            ..Default::default()
        }
        .enter();
        let first = saved(1, 100, 35_000_000_000);
        let previous = saved(2, 200, 72_000_000_000);
        let latest = saved(3, 300, 84_000_000_000);
        let mut partial = saved(4, 400, 99_000_000_000);
        partial.coverage = ScopeCoverage::Partial;
        let mut before = saved(5, 10, 0);
        before.unknown = 3;
        let series = evolution(
            &first,
            &[
                before,
                latest.clone(),
                partial,
                first.clone(),
                previous.clone(),
            ],
        );
        let timeline = series.timeline(Units::Decimal);
        assert_eq!(timeline.period_start, date(100));
        assert_eq!(timeline.period_delta, "+49.0 GB");
        assert_eq!(timeline.period_exact, "+49,000,000,000 bytes");
        assert_eq!(timeline.display_delta, "+12.0 GB");
        assert_eq!(timeline.earlier_date, date(200));
        assert_eq!(timeline.latest_date, date(300));
        assert_eq!(
            series.pair.as_ref().map(|[a, b]| (a.context, b.context)),
            Some((previous.context, latest.context))
        );

        let mut snapshot = first.clone();
        snapshot.directory = "auto-test.sqlite".into();
        let mut current = [snapshot, latest, first, previous];
        assert_eq!(series.comparison_indices(&current), Some((3, 1)));
        current.swap(1, 3);
        assert_eq!(series.comparison_indices(&current), Some((1, 3)));
        current[1].logical = Some(0);
        assert_eq!(series.comparison_indices(&current), None);
        assert_eq!(series.comparison_indices(&current[..1]), None);
    }

    #[test]
    fn empty_single_and_coincident_measures_never_imply_a_period() {
        crate::test_gate::hold();
        let anchor = saved(1, 100, 0);
        let empty = evolution(&anchor, &[]).timeline(Units::Decimal);
        assert!(empty.rows.is_empty() && empty.first.is_empty() && empty.latest_size.is_empty());
        assert_eq!(empty.selected, -1);
        let single = evolution(&anchor, std::slice::from_ref(&anchor));
        let timeline = single.timeline(Units::Decimal);
        assert_eq!(timeline.latest_size, Units::Decimal.format_file(0));
        assert!(timeline.period_delta.is_empty() && timeline.display_delta.is_empty());
        assert!(single.pair.is_none());
        let same = evolution(&anchor, &[anchor.clone(), saved(2, 100, u64::MAX)]);
        assert!(same.pair.is_none());
        assert!(same.timeline(Units::Decimal).period_start.is_empty());
        let unchanged =
            evolution(&anchor, &[anchor.clone(), saved(3, 200, 0)]).timeline(Units::Decimal);
        assert_eq!(unchanged.period_delta, Units::Decimal.format_file(0));
        assert_eq!(unchanged.display_delta, unchanged.period_delta);
    }

    #[test]
    fn a_replaced_archive_cannot_explain_an_older_curve_with_the_same_ids() {
        crate::test_gate::hold();
        let old = saved(1, 50, 1000);
        let new = saved(2, 60, 3000);
        let source = [old.clone(), new.clone()];
        let series = evolution(&old, &source);
        let original = Report {
            compared: series.pair.clone(),
            ..Default::default()
        };
        assert!(series.matches_report(&original, series.comparison_indices(&source)));

        for replacement in [
            Saved {
                logical: Some(2000),
                ..new.clone()
            },
            Saved {
                unknown: 1,
                ..new.clone()
            },
            Saved {
                coverage: ScopeCoverage::Partial,
                ..new.clone()
            },
            Saved {
                continuity: Some([5; 32]),
                ..new.clone()
            },
            Saved {
                root: "another-root".into(),
                ..new.clone()
            },
        ] {
            let current = [old.clone(), replacement.clone()];
            assert!(!series.matches_report(&original, series.comparison_indices(&current)));
            // Even if the catalogue returns to its former state, reject a
            // report computed from the replacement in the intervening lease.
            let other = Report {
                compared: ArchivePoint::read(&old)
                    .zip(ArchivePoint::read(&replacement))
                    .map(|(a, b)| [a, b]),
                ..Default::default()
            };
            assert!(!series.matches_report(&other, series.comparison_indices(&source)));
        }
    }

    #[test]
    fn summary_uses_distinct_comparable_dates_and_exact_bytes_across_gaps() {
        crate::test_gate::hold();
        let _scope = crate::presentation::Context {
            language: crate::locale::Language::English,
            ..Default::default()
        }
        .enter();
        let old = saved(1, 10, u64::MAX);
        let mut unknown = saved(2, 20, 0);
        unknown.unknown = 1;
        let same_second = saved(3, 30, 1);
        let latest = saved(4, 30, 0);
        let mut other_policy = saved(5, 40, 1000);
        other_policy.context.policy = PolicyId(2);
        let mut partial_unknown = saved(6, 50, 0);
        partial_unknown.coverage = ScopeCoverage::Partial;
        partial_unknown.unknown = 3;
        let timeline = evolution(
            &old,
            &[
                old.clone(),
                unknown,
                same_second.clone(),
                latest.clone(),
                other_policy,
                partial_unknown,
            ],
        )
        .timeline(Units::BinaryFixed(4));
        assert_eq!(timeline.selected, 3);
        assert_eq!(timeline.latest_date, date(30));
        assert_eq!(timeline.earlier_date, date(10));
        assert_eq!(timeline.exact_delta, "−18,446,744,073,709,551,615 bytes");
        assert_eq!(timeline.rows[1].size, tr!("Unavailable"));
        assert_eq!(timeline.rows[5].size, tr!("Unavailable"));
        assert!(timeline.rows[1].gap && !timeline.rows[2].connect);
        assert!(!timeline.rows[3].connect && timeline.rows[4].gap);
        assert!(
            timeline.rows[4]
                .coverage
                .contains(tr!("Incomparable scope"))
        );
        assert!(
            evolution(&latest, &[same_second, latest.clone()])
                .timeline(Units::Binary)
                .exact_delta
                .is_empty()
        );
    }

    #[test]
    fn a_gap_sharing_an_instant_with_a_complete_measure_still_breaks_the_line() {
        crate::test_gate::hold();
        let first = saved(1, 10, 1000);
        let middle = saved(2, 20, 2000);
        let mut partial = saved(3, 20, 2000);
        partial.coverage = ScopeCoverage::Partial;
        let last = saved(4, 30, 3000);
        let timeline =
            evolution(&first, &[first.clone(), middle, partial, last]).timeline(Units::Binary);
        assert!(timeline.rows.iter().all(|row| !row.connect));
        assert!(!timeline.rows[1].gap && timeline.rows[2].gap);
    }
}
