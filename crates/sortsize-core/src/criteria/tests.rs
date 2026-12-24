use super::*;

fn at(s: i64) -> SystemTime {
    Timestamp { s, ns: 0 }.to_system().unwrap()
}

fn name(pattern: Pattern) -> Expr {
    Expr::Name(TextTest {
        pattern,
        case_sensitive: false,
    })
}

fn size(min: Option<u64>, max: Option<u64>) -> Expr {
    Expr::LogicalSize(SizeRange { min, max })
}

fn prepared(expr: &Expr) -> Prepared {
    Prepared::new(expr, Some(at(1_000_000))).unwrap()
}

fn file(path: &str) -> Subject<'_> {
    Subject::new(Path::new(path), Some(Path::new("/r")), InventoryKind::File)
}

#[test]
fn kleene_truth_tables() {
    let t = name(Pattern::Contains("a".into()));
    let f = name(Pattern::Contains("zzz".into()));
    let u = size(Some(1), None); // size not collected
    let s = file("/r/a.txt");
    let unknown = Truth::Unknown(Gap {
        property: Property::LogicalSize,
        reason: Reason::NotCollected,
    });
    let cases = [
        (Expr::All(vec![t.clone(), u.clone()]), unknown),
        (Expr::All(vec![u.clone(), f.clone()]), Truth::False),
        (Expr::All(vec![]), Truth::True),
        (Expr::Any(vec![u.clone(), t.clone()]), Truth::True),
        (Expr::Any(vec![f.clone(), u.clone()]), unknown),
        (Expr::Any(vec![]), Truth::False),
        (Expr::Not(Box::new(u.clone())), unknown),
        (Expr::Not(Box::new(f.clone())), Truth::True),
        (Expr::Not(Box::new(Expr::All(vec![t, u]))), unknown),
    ];
    for (expr, wanted) in cases {
        assert_eq!(prepared(&expr).evaluate(&s), wanted, "{expr:?}");
    }
}

#[test]
fn first_unknown_reason_is_kept_and_reasons_follow_metadata_states() {
    let expr = Expr::All(vec![
        Expr::Owner(Owner::Uid(1000)),
        Expr::WindowsAttributes(AttributeMask { set: 2, clear: 0 }),
    ]);
    let mut s = file("/r/a");
    s.owner = MetadataValue::AccessDenied;
    s.windows_attributes = MetadataValue::Unsupported;
    assert_eq!(
        prepared(&expr).evaluate(&s),
        Truth::Unknown(Gap {
            property: Property::Owner,
            reason: Reason::AccessDenied
        })
    );
    s.owner = known(OwnerKey::Uid(1000));
    assert_eq!(
        prepared(&expr).evaluate(&s),
        Truth::Unknown(Gap {
            property: Property::WindowsAttributes,
            reason: Reason::Unsupported
        })
    );
    s.windows_attributes = known(0x22);
    assert_eq!(prepared(&expr).evaluate(&s), Truth::True);
    s.owner = known(OwnerKey::Sid(&[1, 0, 0, 0, 0, 0, 0, 5]));
    assert_eq!(prepared(&expr).evaluate(&s), Truth::False);
}

#[test]
fn bounds_are_refused_not_truncated() {
    let leaf = || name(Pattern::Contains("x".into()));
    assert!(validate(&Expr::All(vec![leaf(); MAX_LEAVES])).is_ok());
    assert_eq!(
        validate(&Expr::All(vec![leaf(); MAX_LEAVES + 1])),
        Err(Error::TooManyLeaves)
    );
    let mut deep = leaf();
    for _ in 0..MAX_DEPTH {
        deep = Expr::Not(Box::new(deep));
    }
    assert!(validate(&deep).is_ok());
    assert_eq!(validate(&Expr::All(vec![deep])), Err(Error::TooDeep));
    assert_eq!(
        validate(&name(Pattern::Glob("a".repeat(MAX_TEXT_BYTES + 1)))),
        Err(Error::TextTooLong)
    );
    assert_eq!(validate(&size(Some(2), Some(1))), Err(Error::InvalidRange));
    assert_eq!(validate(&size(None, None)), Err(Error::EmptyCriterion));
    assert_eq!(validate(&Expr::Kind(vec![])), Err(Error::EmptyCriterion));
    assert_eq!(
        validate(&Expr::Extension(ExtensionTest {
            values: vec!["a".into(); MAX_EXTENSIONS + 1],
            case_sensitive: false
        })),
        Err(Error::TooManyValues)
    );
    assert_eq!(
        validate(&Expr::WindowsAttributes(AttributeMask { set: 1, clear: 1 })),
        Err(Error::ConflictingAttributes)
    );
    assert_eq!(
        validate(&Expr::Owner(Owner::Sid(vec![1, 1, 0, 0, 0, 0, 0, 5]))),
        Err(Error::InvalidOwner)
    );
    assert!(matches!(
        Prepared::new(&name(Pattern::Regex("(".into())), None),
        Err(Error::InvalidPattern(_))
    ));
    assert!(matches!(
        Prepared::new(&name(Pattern::Glob("[".into())), None),
        Err(Error::InvalidPattern(_))
    ));
}

#[test]
fn ages_use_the_measurement_date_not_the_clock() {
    let older = Expr::Modified(DateTest {
        min_age_s: Some(100),
        ..Default::default()
    });
    assert_eq!(
        Prepared::new(&older, None).err(),
        Some(Error::MissingReference)
    );
    let reference = at(1_000);
    let q = Prepared::new(&older, Some(reference)).unwrap();
    let mut s = file("/r/a");
    for (modified, wanted) in [
        (900, Truth::True),
        (901, Truth::False),
        (5_000, Truth::False), // future dates stay known dates
    ] {
        s.modified = known(at(modified));
        assert_eq!(q.evaluate(&s), wanted, "{modified}");
    }
    // Absolute and age bounds both apply; the tighter one wins.
    let window = Expr::Modified(DateTest {
        after: Some(Timestamp { s: 850, ns: 0 }),
        min_age_s: Some(100),
        max_age_s: Some(200),
        ..Default::default()
    });
    let q = Prepared::new(&window, Some(reference)).unwrap();
    for (modified, wanted) in [(849, false), (850, true), (900, true), (901, false)] {
        s.modified = known(at(modified));
        assert_eq!(q.evaluate(&s), Truth::of(wanted), "{modified}");
    }
    assert_eq!(
        validate(&Expr::Modified(DateTest {
            min_age_s: Some(2),
            max_age_s: Some(1),
            ..Default::default()
        })),
        Err(Error::InvalidRange)
    );
    s.modified = MetadataValue::Unknown;
    assert_eq!(
        q.evaluate(&s),
        Truth::Unknown(Gap {
            property: Property::Modified,
            reason: Reason::Unknown
        })
    );
}

#[test]
fn lower_bound_sizes_prove_minimums_only() {
    let mut s = file("/r/dir");
    s.logical_bytes = MetadataValue::Known {
        value: 100,
        accuracy: ValueAccuracy::LowerBound,
    };
    let unknown = Truth::Unknown(Gap {
        property: Property::LogicalSize,
        reason: Reason::Unknown,
    });
    for (min, max, wanted) in [
        (Some(50), None, Truth::True),
        (Some(150), None, unknown),
        (None, Some(50), Truth::False),
        (None, Some(150), unknown),
    ] {
        assert_eq!(prepared(&size(min, max)).evaluate(&s), wanted);
    }
}

#[cfg(unix)]
#[test]
fn native_names_match_by_bytes_but_not_as_unicode_text() {
    use std::os::unix::ffi::OsStrExt;
    let path = Path::new(std::ffi::OsStr::from_bytes(b"/r/\xff.bin"));
    let s = Subject::new(path, Some(Path::new("/r")), InventoryKind::File);
    assert_eq!(
        prepared(&name(Pattern::Contains("bin".into()))).evaluate(&s),
        Truth::Unknown(Gap {
            property: Property::Name,
            reason: Reason::NativeText
        })
    );
    assert_eq!(
        prepared(&name(Pattern::Glob("*.bin".into()))).evaluate(&s),
        Truth::True
    );
    assert_eq!(
        prepared(&name(Pattern::Regex(r"^\xFF".into()))).evaluate(&s),
        Truth::False
    );
    assert_eq!(
        prepared(&name(Pattern::Regex(r"(?-u)^\xFF\.BIN$".into()))).evaluate(&s),
        Truth::True
    );
    assert_eq!(native_path_length(path), 8);
}

#[test]
fn path_length_threshold_is_inclusive_and_native() {
    let s = file("/r/abc"); // 6 bytes
    let at_least = |min| prepared(&Expr::PathLength(LengthBound { min })).evaluate(&s);
    assert_eq!(at_least(6), Truth::True);
    assert_eq!(at_least(7), Truth::False);
    #[cfg(not(windows))]
    {
        assert_eq!(native_path_length(Path::new("/r/été")), 8);
        assert_eq!(default_long_path_threshold(), LONG_PATH_OTHER);
    }
}

#[cfg(windows)]
#[test]
fn windows_length_ignores_the_extended_prefix() {
    assert_eq!(default_long_path_threshold(), LONG_PATH_WINDOWS);
    assert_eq!(native_path_length(Path::new(r"C:\été")), 6);
    assert_eq!(native_path_length(Path::new(r"\\?\C:\été")), 6);
    assert_eq!(native_path_length(Path::new(r"\\?\unc\srv\share\a")), 13);
    assert_eq!(native_path_length(Path::new(r"\\srv\share\a")), 13);
    // A supplementary character is two UTF-16 units.
    assert_eq!(native_path_length(Path::new("C:\\🐇")), 5);
}

#[test]
fn json_round_trip_and_refusals() {
    let expr = Expr::All(vec![
        Expr::Any(vec![
            Expr::Extension(ExtensionTest {
                values: vec!["mp4".into(), "mov".into()],
                case_sensitive: false,
            }),
            Expr::Not(Box::new(Expr::Path(PathTest {
                pattern: Pattern::Glob("cache/**".into()),
                case_sensitive: true,
                scope: PathScope::Relative,
            }))),
        ]),
        size(Some(1 << 30), None),
        Expr::Accessed(DateTest {
            before: Some(Timestamp { s: -1, ns: 5 }),
            min_age_s: Some(86_400),
            ..Default::default()
        }),
        Expr::Owner(Owner::Sid(vec![1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0])),
        Expr::WindowsAttributes(AttributeMask { set: 2, clear: 4 }),
        Expr::Kind(vec![Kind::File, Kind::Symlink]),
        Expr::PathLength(LengthBound { min: 260 }),
    ]);
    let json = to_json(&expr);
    assert!(json.starts_with(r#"{"format":"bunny-criteria-v1","expression":{"all":["#));
    assert!(json.contains(r#""sid":"010100000000000512000000""#));
    assert_eq!(from_json(&json), Ok(expr));

    let other = json.replace("bunny-criteria-v1", "bunny-criteria-v2");
    assert_eq!(from_json(&other), Err(Error::UnknownFormat));
    for refused in [
        r#"{"format":"bunny-criteria-v1","expression":{"name":{"pattern":{"contains":"a"},"extra":1}}}"#,
        r#"{"format":"bunny-criteria-v1","expression":{"content":{"pattern":{"contains":"a"}}}}"#,
        r#"{"format":"bunny-criteria-v1","expression":{"all":[]},"note":"x"}"#,
        r#"{"format":"bunny-criteria-v1","expression":{"owner":{"sid":"0g"}}}"#,
    ] {
        assert!(
            matches!(from_json(refused), Err(Error::Json(_))),
            "{refused}"
        );
    }
    assert_eq!(
        from_json(r#"{"format":"bunny-criteria-v1","expression":{"logical_size":{}}}"#),
        Err(Error::EmptyCriterion)
    );
    assert_eq!(
        from_json(&" ".repeat(MAX_DOCUMENT_BYTES + 1)),
        Err(Error::DocumentTooLarge)
    );
}

#[test]
fn timestamps_round_trip_around_the_epoch() {
    // Multiples of 100 ns: Windows `SystemTime` has that resolution
    // (FILETIME), so finer values would not survive the round trip there.
    for (s, ns) in [(0, 0), (1, 500), (-1, 500), (-1, 0), (-86_400, 999_999_900)] {
        let t = Timestamp { s, ns };
        assert_eq!(Timestamp::from_system(t.to_system().unwrap()), Some(t));
    }
    assert_eq!(
        Timestamp {
            s: 0,
            ns: 1_000_000_000
        }
        .to_system(),
        None
    );
}

/// `PreparedQuery` evaluates the translated search: same truth values and
/// the same gap categories as the criteria model. Tranche 1 compared the
/// model with the historical predicate it replaced: same matches and
/// non-matches, with proven non-matches where a gap hid a false criterion.
#[cfg(unix)]
#[test]
fn prepared_query_is_the_translated_criteria_model() {
    use crate::analysis::{Evaluation, PreparedQuery};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    let root = Path::new("/r");
    let entries: Vec<(PathBuf, InventoryKind, Option<u64>, Option<SystemTime>)> = vec![
        (
            "/r".into(),
            InventoryKind::Directory,
            Some(5_000),
            Some(at(10)),
        ),
        (
            "/r/ascii.txt".into(),
            InventoryKind::File,
            Some(5),
            Some(at(20)),
        ),
        (
            "/r/ASCii.TXT".into(),
            InventoryKind::File,
            None,
            Some(at(30)),
        ),
        ("/r/Été.mov".into(), InventoryKind::File, Some(0), None),
        (
            PathBuf::from(std::ffi::OsStr::from_bytes(b"/r/\xff.txt")),
            InventoryKind::File,
            Some(7),
            Some(at(40)),
        ),
        ("/r/Docs".into(), InventoryKind::Directory, None, None),
        (
            "/r/Docs/README".into(),
            InventoryKind::File,
            Some(1_000),
            Some(at(50)),
        ),
        (
            "/r/a/b/c.txt".into(),
            InventoryKind::Symlink,
            None,
            Some(at(60)),
        ),
    ];
    let text = |s: &str| Some(s.to_owned());
    let mut queries = vec![SearchQuery::default()];
    for case_sensitive in [false, true] {
        let q = |q: SearchQuery| SearchQuery {
            case_sensitive,
            ..q
        };
        queries.extend([
            q(SearchQuery {
                name: text("asc"),
                ..Default::default()
            }),
            q(SearchQuery {
                name: text("ÉTÉ"),
                ..Default::default()
            }),
            q(SearchQuery {
                name: text(""),
                ..Default::default()
            }),
            q(SearchQuery {
                path: text("docs"),
                ..Default::default()
            }),
            q(SearchQuery {
                extension: text(".TXT"),
                ..Default::default()
            }),
            q(SearchQuery {
                glob: text("**/*.txt"),
                ..Default::default()
            }),
            q(SearchQuery {
                glob: text("a/*"),
                ..Default::default()
            }),
            q(SearchQuery {
                name: text("absent"),
                min_bytes: Some(1),
                ..Default::default()
            }),
            q(SearchQuery {
                extension: text("txt"),
                max_bytes: Some(6),
                modified_after: Some(at(15)),
                ..Default::default()
            }),
            q(SearchQuery {
                kind: Some(InventoryKind::File),
                modified_before: Some(at(45)),
                glob: text("*"),
                ..Default::default()
            }),
            q(SearchQuery {
                kind: Some(InventoryKind::Directory),
                min_bytes: Some(1),
                path: text("r"),
                ..Default::default()
            }),
        ]);
    }
    for query in &queries {
        let legacy = PreparedQuery::new(query).unwrap();
        let new = Prepared::new(&from_search_query(query), None).unwrap();
        for (path, kind, logical, modified) in &entries {
            let old = legacy.evaluate_path(path, *kind, *logical, *modified, Some(root));
            let mut subject = Subject::new(path, Some(root), *kind);
            subject.logical_bytes = known_or_unknown(*logical);
            subject.modified = known_or_unknown(*modified);
            let now = new.evaluate(&subject);
            let same_gap = |gap: &Gap| match old {
                Evaluation::UnknownSize => gap.property == Property::LogicalSize,
                Evaluation::UnknownDate => gap.property == Property::Modified,
                Evaluation::NativeText => gap.reason == Reason::NativeText,
                _ => false,
            };
            let context = format!("{query:?} {path:?}: {old:?} / {now:?}");
            match (old, now) {
                (Evaluation::Match, Truth::True) | (Evaluation::NoMatch, Truth::False) => {}
                (_, Truth::Unknown(gap)) if same_gap(&gap) => {}
                _ => panic!("{context}"),
            }
        }
    }
}

/// ADR 0096, tranche 4b: an ALL of extra criteria joins the translated ALL
/// in place, so the panel groups stay within the depth bound.
#[test]
fn extra_all_criteria_join_the_translated_all() {
    let a = name(Pattern::Contains("a".into()));
    let b = size(Some(1), None);
    let query = SearchQuery {
        min_bytes: Some(0),
        criteria: Some(Expr::All(vec![a.clone(), b.clone()])),
        ..Default::default()
    };
    assert_eq!(
        from_search_query(&query),
        Expr::All(vec![size(Some(0), None), a.clone(), b.clone()])
    );
    let any = Expr::Any(vec![a, b]);
    let query = SearchQuery {
        criteria: Some(any.clone()),
        ..Default::default()
    };
    assert_eq!(from_search_query(&query), Expr::All(vec![any]));
}

#[test]
fn owners_are_typed_as_uid_or_sid_text() {
    assert_eq!(Owner::parse(" 1000 "), Some(Owner::Uid(1000)));
    // S-1-5-32-544, the local Administrators group.
    assert_eq!(
        Owner::parse("S-1-5-32-544"),
        Some(Owner::Sid(vec![
            1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x20, 2, 0, 0
        ]))
    );
    assert_eq!(
        Owner::parse("S-1-1-0"),
        Some(Owner::Sid(vec![1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]))
    );
    for bad in [
        "",
        "root",
        "-1",
        "S-2-5",
        "S-1-x",
        "S-1-5-+3",
        "S-1-5-4294967296",
    ] {
        assert_eq!(Owner::parse(bad), None, "{bad}");
    }
    let sid = Owner::parse("S-1-5-21-1-2-3-1001").unwrap();
    assert!(Prepared::new(&Expr::Owner(sid), None).is_ok());
}
