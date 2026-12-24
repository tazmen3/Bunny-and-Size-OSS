use sortsize_core::{CancellationToken, Coverage, InventoryKind, analysis::*};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
fn entry(path: &str, kind: InventoryKind, bytes: Option<u64>) -> AnalysisEntry {
    AnalysisEntry {
        path: Arc::new(PathBuf::from(path)),
        kind,
        logical_bytes: bytes,
        modified: Some(UNIX_EPOCH + Duration::from_secs(10)),
    }
}
fn corpus() -> AnalysisSnapshot {
    AnalysisSnapshot {
        entries: vec![
            entry("root", InventoryKind::Directory, Some(999)),
            entry("root/z.TXT", InventoryKind::File, Some(5)),
            entry("root/Été.txt", InventoryKind::File, Some(0)),
            entry("root/a.bin", InventoryKind::File, Some(1024)),
            entry("root/link", InventoryKind::Symlink, None),
        ],
        scan_coverage: Coverage::Complete,
        entries_omitted: 0,
    }
}
#[test]
fn conjunctive_filters_and_native_order() {
    let s = corpus();
    let c = CancellationToken::default();
    let r = search(
        &s,
        &SearchQuery {
            extension: Some(".txt".into()),
            min_bytes: Some(0),
            max_bytes: Some(5),
            kind: Some(InventoryKind::File),
            ..Default::default()
        },
        50,
        &c,
    )
    .unwrap();
    assert_eq!(r.indices, vec![1, 2]);
    assert_eq!(r.statistics.totals.files, 2);
    assert_eq!(r.statistics.totals.logical_bytes, 5);
    assert_eq!(r.statistics.size_classes[0].files, 1);
    let r = search(
        &s,
        &SearchQuery {
            name: Some("ÉTÉ".into()),
            glob: Some("*.txt".into()),
            ..Default::default()
        },
        50,
        &c,
    )
    .unwrap();
    assert_eq!(r.indices, vec![2]);
}
#[test]
fn unknowns_limits_and_cancellation_are_not_exhaustiveness() {
    let mut s = corpus();
    s.entries[1].modified = None;
    s.entries_omitted = 12;
    let r = search(
        &s,
        &SearchQuery::default(),
        1,
        &CancellationToken::default(),
    )
    .unwrap();
    assert_eq!(r.matching_entries, 5);
    assert_eq!(r.omitted_results, 4);
    assert!(!r.scope.exhaustive);
    assert_eq!(r.statistics.totals.logical_bytes, 1029);
    assert_eq!(r.statistics.totals.files, 3);
    let q = SearchQuery {
        modified_after: Some(UNIX_EPOCH),
        ..Default::default()
    };
    let r = search(&s, &q, 50, &CancellationToken::default()).unwrap();
    assert_eq!(r.unknown_dates, 1);
    assert!(!r.indices.contains(&1));
    let c = CancellationToken::default();
    c.cancel();
    assert!(search(&s, &q, 50, &c).unwrap().cancelled);
}
#[test]
fn rejects_invalid_queries_and_overflow_is_explicit() {
    let mut s = corpus();
    let c = CancellationToken::default();
    assert!(
        search(
            &s,
            &SearchQuery {
                min_bytes: Some(6),
                max_bytes: Some(5),
                ..Default::default()
            },
            50,
            &c
        )
        .is_err()
    );
    assert!(
        search(
            &s,
            &SearchQuery {
                glob: Some("[".into()),
                ..Default::default()
            },
            50,
            &c
        )
        .is_err()
    );
    assert!(
        search(
            &s,
            &SearchQuery {
                name: Some("x".repeat(MAX_QUERY_BYTES + 1)),
                ..Default::default()
            },
            50,
            &c
        )
        .is_err()
    );
    s.entries[1].logical_bytes = Some(u64::MAX);
    assert!(
        search(&s, &SearchQuery::default(), 50, &c)
            .unwrap()
            .statistics
            .totals
            .overflow
    );
}

#[test]
fn fifty_thousand_entries_statistics_do_not_depend_on_result_page_size() {
    let mut s = AnalysisSnapshot {
        entries: vec![entry("root", InventoryKind::Directory, Some(u64::MAX))],
        scan_coverage: Coverage::Partial,
        entries_omitted: 17,
    };
    for index in (0..MAX_ANALYSIS_ENTRIES - 1).rev() {
        s.entries.push(entry(
            &format!("root/sub/{index:05}.txt"),
            InventoryKind::File,
            Some(index as u64),
        ));
    }
    let query = SearchQuery {
        path: Some("root/sub".into()),
        extension: Some("TXT".into()),
        glob: Some("sub/*.txt".into()),
        kind: Some(InventoryKind::File),
        min_bytes: Some(1_000),
        max_bytes: Some(3_000),
        modified_after: Some(UNIX_EPOCH + Duration::from_secs(10)),
        modified_before: Some(UNIX_EPOCH + Duration::from_secs(10)),
        ..Default::default()
    };
    let cancel = CancellationToken::default();
    assert!(search(&s, &query, 0, &cancel).is_err());
    assert!(search(&s, &query, MAX_ANALYSIS_ENTRIES + 1, &cancel).is_err());
    for limit in [1, 2_000, MAX_ANALYSIS_ENTRIES] {
        let result = search(&s, &query, limit, &cancel).unwrap();
        assert_eq!(result.matching_entries, 2_001);
        assert_eq!(result.indices.len(), limit.min(2_001));
        assert_eq!(result.omitted_results, 2_001 - limit.min(2_001));
        assert_eq!(result.statistics.totals.files, 2_001);
        assert_eq!(
            result.statistics.totals.logical_bytes,
            (1_000..=3_000).sum::<u64>()
        );
        assert_eq!(
            result
                .statistics
                .extensions
                .iter()
                .map(|r| r.counts.files)
                .sum::<u64>(),
            2_001
        );
        assert!(!result.scope.exhaustive);
        assert!(!result.complete);
        assert_eq!(result.scope.omitted_inventory_entries, 17);
        assert!(
            result
                .indices
                .windows(2)
                .all(|pair| s.entries[pair[0]].path < s.entries[pair[1]].path)
        );
    }
}
#[cfg(unix)]
#[test]
fn invalid_native_names_remain_distinct_and_exportable() {
    use std::os::unix::ffi::OsStringExt;
    let mut s = corpus();
    s.entries[1].path = Arc::new(PathBuf::from(std::ffi::OsString::from_vec(
        b"root/\xff.txt".to_vec(),
    )));
    let c = CancellationToken::default();
    let all = search(&s, &SearchQuery::default(), 50, &c).unwrap();
    assert!(all.indices.contains(&1));
    let r = search(
        &s,
        &SearchQuery {
            path: Some("root".into()),
            ..Default::default()
        },
        50,
        &c,
    )
    .unwrap();
    assert_eq!(r.unsearchable_native_text, 1);
    assert!(!r.indices.contains(&1));
}

#[test]
fn borrowed_predicate_keeps_unicode_lowercase_and_unknown_precedence() {
    for (actual, expected, wanted) in [
        ("ascii.txt", "ASC", Evaluation::Match),
        ("ASCii.txt", "ascii", Evaluation::Match),
        ("ǅ.TXT", "ǆ", Evaluation::Match),
        ("İ.TXT", "i\u{307}", Evaluation::Match),
        ("Été.TXT", "été", Evaluation::Match),
        ("ascii.txt", "absent", Evaluation::NoMatch),
        ("ascii.txt", "", Evaluation::Match),
    ] {
        let q = PreparedQuery::new(&SearchQuery {
            name: Some(expected.into()),
            ..Default::default()
        })
        .unwrap();
        let e = entry(actual, InventoryKind::File, Some(1));
        assert_eq!(q.evaluate(&e, None), wanted, "{actual}");
        assert_eq!(
            q.evaluate_path(&e.path, e.kind, e.logical_bytes, e.modified, None),
            wanted
        );
    }
    // Three-valued logic (ADR 0096): an unknown size is reported only when
    // no other criterion is proven false.
    for (needle, wanted) in [
        ("absent", Evaluation::NoMatch),
        ("asc", Evaluation::UnknownSize),
    ] {
        let q = PreparedQuery::new(&SearchQuery {
            name: Some(needle.into()),
            min_bytes: Some(1),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            q.evaluate_path(
                std::path::Path::new("ascii"),
                InventoryKind::File,
                None,
                None,
                None
            ),
            wanted,
            "{needle}"
        );
    }
}

#[test]
fn path_length_criterion_joins_the_search() {
    use sortsize_core::criteria::{Expr, LengthBound};
    let s = corpus();
    let longest = s
        .entries
        .iter()
        .map(|e| sortsize_core::criteria::native_path_length(&e.path))
        .max()
        .unwrap();
    let query = |min| SearchQuery {
        criteria: Some(Expr::PathLength(LengthBound { min })),
        ..Default::default()
    };
    let c = CancellationToken::default();
    let r = search(&s, &query(longest), 50, &c).unwrap();
    assert!(r.matching_entries >= 1 && r.complete);
    assert!(
        r.indices.iter().all(|&i| {
            sortsize_core::criteria::native_path_length(&s.entries[i].path) >= longest
        })
    );
    assert_eq!(
        search(&s, &query(longest + 1), 50, &c)
            .unwrap()
            .matching_entries,
        0
    );
    // Windows attributes now have their own evidence counter (E08).
    assert!(
        PreparedQuery::new(&SearchQuery {
            criteria: Some(Expr::WindowsAttributes(
                sortsize_core::criteria::AttributeMask { set: 1, clear: 0 }
            )),
            ..Default::default()
        })
        .is_ok()
    );
}
/// ADR 0096, tranche 3: ages count back from the measurement date carried by
/// the query, never from the clock, and are refused without it.
#[test]
fn modification_age_counts_from_the_reference_date() {
    use sortsize_core::criteria::{DateTest, Expr};
    const DAY: u64 = 86_400;
    let s = corpus(); // Every entry was modified at 10 s.
    let measured = UNIX_EPOCH + Duration::from_secs(10 + 3 * DAY);
    let query = |min_age_s, max_age_s, reference| SearchQuery {
        kind: Some(InventoryKind::File),
        criteria: Some(Expr::Modified(DateTest {
            min_age_s,
            max_age_s,
            ..Default::default()
        })),
        reference,
        ..Default::default()
    };
    let c = CancellationToken::default();
    let matches = |q: &SearchQuery| search(&s, q, 50, &c).unwrap().matching_entries;
    assert_eq!(matches(&query(Some(2 * DAY), None, Some(measured))), 3);
    assert_eq!(matches(&query(Some(3 * DAY), None, Some(measured))), 3);
    assert_eq!(matches(&query(Some(4 * DAY), None, Some(measured))), 0);
    assert_eq!(matches(&query(None, Some(2 * DAY), Some(measured))), 0);
    assert_eq!(matches(&query(Some(DAY), Some(5 * DAY), Some(measured))), 3);
    // The same query on a later measurement sees older files.
    let later = measured + Duration::from_secs(2 * DAY);
    assert_eq!(matches(&query(Some(4 * DAY), None, Some(later))), 3);
    assert!(PreparedQuery::new(&query(Some(DAY), None, None)).is_err());
}

/// ADR 0096, tranche 3b: creation and access ages use the dates the source
/// recorded; a date it did not collect is a gap, never a non-match.
#[test]
fn creation_and_access_ages_read_recorded_dates_and_keep_gaps() {
    use sortsize_core::{
        MetadataValue, ValueAccuracy,
        criteria::{DateTest, Expr},
    };
    const DAY: u64 = 86_400;
    let measured = UNIX_EPOCH + Duration::from_secs(10 * DAY);
    let older = |days: u64| SearchQuery {
        criteria: Some(Expr::All(vec![
            Expr::Created(DateTest {
                min_age_s: Some(days * DAY),
                ..Default::default()
            }),
            Expr::Accessed(DateTest {
                max_age_s: Some(DAY),
                ..Default::default()
            }),
        ])),
        reference: Some(measured),
        ..Default::default()
    };
    let known = |days: u64| MetadataValue::Known {
        value: measured - Duration::from_secs(days * DAY),
        accuracy: ValueAccuracy::Exact,
    };
    let dates = OtherDates {
        created: known(5),
        accessed: known(0),
        ..Default::default()
    };
    let path = std::path::Path::new("root/a.bin");
    let evaluate = |q: &SearchQuery, other| {
        let q = PreparedQuery::new(q).unwrap();
        assert!(q.reads_other_dates());
        q.evaluate_dated(path, InventoryKind::File, Some(1), None, other, None)
    };
    assert_eq!(evaluate(&older(4), dates), Evaluation::Match);
    assert_eq!(evaluate(&older(6), dates), Evaluation::NoMatch);
    // Without the access date, a true creation criterion leaves a gap; a
    // false one is still a proven non-match.
    let no_access = OtherDates {
        accessed: MetadataValue::NotCollected,
        ..dates
    };
    assert_eq!(evaluate(&older(4), no_access), Evaluation::UnknownDate);
    assert_eq!(evaluate(&older(6), no_access), Evaluation::NoMatch);
    // The retained analysis records neither date: every entry is a gap.
    let r = search(&corpus(), &older(1), 50, &CancellationToken::default()).unwrap();
    assert_eq!((r.matching_entries, r.unknown_dates), (0, 5));
    assert!(!r.complete);
    assert!(
        !PreparedQuery::new(&SearchQuery::default())
            .unwrap()
            .reads_other_dates()
    );
}

/// E08: the owner is a native identity; one not collected is a gap.
#[test]
fn owner_criterion_matches_native_identities_and_counts_gaps() {
    use sortsize_core::{
        MetadataValue, ValueAccuracy,
        criteria::{Expr, Owner},
    };
    let query = SearchQuery {
        criteria: Some(Expr::Owner(Owner::Uid(1000))),
        ..Default::default()
    };
    let q = PreparedQuery::new(&query).unwrap();
    assert!(q.reads_other_dates());
    let path = std::path::Path::new("root/a.bin");
    let owner = |owner| OtherDates {
        owner,
        ..Default::default()
    };
    let uid = |uid| MetadataValue::Known {
        value: sortsize_core::NativeOwnerId::UnixUid(uid),
        accuracy: ValueAccuracy::Exact,
    };
    let run = |other| q.evaluate_dated(path, InventoryKind::File, Some(1), None, other, None);
    assert_eq!(run(owner(uid(1000))), Evaluation::Match);
    assert_eq!(run(owner(uid(0))), Evaluation::NoMatch);
    assert_eq!(
        run(owner(MetadataValue::NotCollected)),
        Evaluation::UnknownOwner
    );
    assert_eq!(
        run(owner(MetadataValue::AccessDenied)),
        Evaluation::UnknownOwner
    );
    // A retained analysis never collects owners: every entry is a gap.
    let r = search(&corpus(), &query, 50, &CancellationToken::default()).unwrap();
    assert_eq!((r.matching_entries, r.unknown_owners), (0, 5));
    assert!(!r.complete);
}

#[test]
fn allocated_size_and_windows_attributes_are_three_valued() {
    use sortsize_core::{MetadataValue, ValueAccuracy, criteria::*};
    let path = std::path::Path::new("/x/a.bin");
    let exact = |value| MetadataValue::Known {
        value,
        accuracy: ValueAccuracy::Exact,
    };
    let allocated = PreparedQuery::new(&SearchQuery {
        criteria: Some(Expr::AllocatedSize(SizeRange {
            min: Some(4096),
            max: None,
        })),
        ..Default::default()
    })
    .unwrap();
    assert!(
        allocated.reads_other_dates(),
        "sources fetch the allocation"
    );
    let run = |q: &PreparedQuery, other| {
        q.evaluate_dated(path, InventoryKind::File, Some(1), None, other, None)
    };
    let with_allocation = |value| OtherDates {
        allocated: value,
        ..Default::default()
    };
    assert_eq!(
        run(&allocated, with_allocation(exact(8192))),
        Evaluation::Match
    );
    assert_eq!(
        run(&allocated, with_allocation(exact(0))),
        Evaluation::NoMatch
    );
    assert_eq!(
        run(&allocated, with_allocation(MetadataValue::NotCollected)),
        Evaluation::UnknownSize
    );
    let hidden = PreparedQuery::new(&SearchQuery {
        criteria: Some(Expr::WindowsAttributes(AttributeMask {
            set: 0x2,
            clear: 0x4,
        })),
        ..Default::default()
    })
    .unwrap();
    let with_attributes = |value| OtherDates {
        windows_attributes: value,
        ..Default::default()
    };
    assert_eq!(
        run(&hidden, with_attributes(known(0x22u32))),
        Evaluation::Match
    );
    assert_eq!(
        run(&hidden, with_attributes(known(0x26u32))),
        Evaluation::NoMatch
    );
    assert_eq!(
        run(&hidden, with_attributes(MetadataValue::NotCollected)),
        Evaluation::UnknownAttributes
    );
    // A retained analysis records neither: every entry is a gap.
    let query = SearchQuery {
        criteria: Some(Expr::WindowsAttributes(AttributeMask {
            set: 0x2,
            clear: 0,
        })),
        ..Default::default()
    };
    let r = search(&corpus(), &query, 50, &CancellationToken::default()).unwrap();
    assert_eq!((r.matching_entries, r.unknown_attributes), (0, 5));
    assert!(!r.complete);
}
