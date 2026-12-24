//! Tablet search on the common criteria model (ADR 0096, tranche 4b).
//!
//! Android documents come from the Storage Access Framework: their
//! identifiers are opaque and no native path exists, so only the leaves that
//! keep a meaning there are offered: name, extensions, logical size and
//! modification age. The name alone stands for the path of the subject.
use sortsize_core::{
    InventoryKind, MetadataValue, ValueAccuracy,
    criteria::{
        self, DateTest, Expr, ExtensionTest, Pattern, Prepared, SizeRange, Subject, TextTest, Truth,
    },
};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Most conditions the tablet panel holds.
pub(crate) const MAX_CONDITIONS: usize = 8;
// The conditions and the name field stay within the model's leaf bound.
const _: () = assert!(MAX_CONDITIONS < criteria::MAX_LEAVES);
const DAY_S: u64 = 86_400;

/// One condition row of the tablet panel. Fields: 0 name contains,
/// 1 extensions, 2 minimum bytes, 3 maximum bytes, 4 modified at least and
/// 5 modified at most so many days before the measurement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Condition {
    pub field: i32,
    pub value: String,
    pub except: bool,
}

/// A value that is not a whole number for its field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Invalid {
    Bytes,
    Age,
}

/// The tablet query: the name typed in the search field, joined by AND to
/// the conditions, themselves joined by all (0) or at least one (1). Each
/// condition is negated by its Except toggle; an empty value leaves it out.
/// `None` when nothing is asked.
pub(crate) fn expression(
    name: &str,
    combine: i32,
    conditions: &[Condition],
) -> Result<Option<Expr>, Invalid> {
    let mut parts = Vec::new();
    for condition in conditions {
        let value = condition.value.trim();
        if value.is_empty() {
            continue;
        }
        let number = |error| value.parse::<u64>().map_err(|_| error);
        let days = || number(Invalid::Age)?.checked_mul(DAY_S).ok_or(Invalid::Age);
        let leaf = match condition.field {
            0 => contains(value),
            1 => Expr::Extension(ExtensionTest {
                values: value
                    .split(',')
                    .map(|value| value.trim().trim_start_matches('.'))
                    .filter(|value| !value.is_empty())
                    .map(Into::into)
                    .collect(),
                case_sensitive: false,
            }),
            2 => Expr::LogicalSize(SizeRange {
                min: Some(number(Invalid::Bytes)?),
                max: None,
            }),
            3 => Expr::LogicalSize(SizeRange {
                min: None,
                max: Some(number(Invalid::Bytes)?),
            }),
            4 => Expr::Modified(DateTest {
                min_age_s: Some(days()?),
                ..Default::default()
            }),
            5 => Expr::Modified(DateTest {
                max_age_s: Some(days()?),
                ..Default::default()
            }),
            _ => continue,
        };
        parts.push(if condition.except {
            Expr::Not(Box::new(leaf))
        } else {
            leaf
        });
    }
    let group = match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ if combine == 1 => Some(Expr::Any(parts)),
        _ => Some(Expr::All(parts)),
    };
    let name = name.trim();
    Ok(match (name.is_empty(), group) {
        (true, group) => group,
        (false, None) => Some(contains(name)),
        (false, Some(Expr::All(mut parts))) => {
            parts.insert(0, contains(name));
            Some(Expr::All(parts))
        }
        (false, Some(group)) => Some(Expr::All(vec![contains(name), group])),
    })
}

fn contains(text: &str) -> Expr {
    Expr::Name(TextTest {
        pattern: Pattern::Contains(text.into()),
        case_sensitive: false,
    })
}

/// Prepares `expr` with ages counted back from the measurement, in
/// milliseconds since the Unix epoch.
pub(crate) fn prepare(expr: &Expr, measured_ms: i64) -> Result<Prepared, criteria::Error> {
    Prepared::new(expr, Some(instant(measured_ms)))
}

fn instant(ms: i64) -> SystemTime {
    let magnitude = Duration::from_millis(ms.unsigned_abs());
    if ms >= 0 {
        UNIX_EPOCH + magnitude
    } else {
        UNIX_EPOCH - magnitude
    }
}

/// Evaluates one recorded document. A folder's size is the sum of the known
/// sizes below it, given with whether that sum is exact. Unless the measure
/// is complete it is a lower bound: it proves a minimum, never a maximum.
pub(crate) fn evaluate(
    prepared: &Prepared,
    name: &str,
    directory: bool,
    bytes: Option<u64>,
    subtree_bytes: Option<(u128, bool)>,
    modified_ms: Option<i64>,
) -> Truth {
    let path = Path::new(name);
    let kind = if directory {
        InventoryKind::Directory
    } else {
        InventoryKind::File
    };
    let mut subject = Subject::new(path, None, kind);
    subject.logical_bytes = if directory {
        subtree_bytes
            .and_then(|(bytes, exact)| Some((u64::try_from(bytes).ok()?, exact)))
            .map_or(MetadataValue::Unknown, |(value, exact)| {
                MetadataValue::Known {
                    value,
                    accuracy: if exact {
                        ValueAccuracy::Exact
                    } else {
                        ValueAccuracy::LowerBound
                    },
                }
            })
    } else {
        criteria::known_or_unknown(bytes)
    };
    subject.modified = criteria::known_or_unknown(modified_ms.map(instant));
    prepared.evaluate(&subject)
}

/// The status line after a search: matches, then the documents left
/// undecided for want of a known size or date. French counts 0 and 1 in the
/// singular, English 1 only.
pub(crate) fn notice(french: bool, matches: u64, unknown: u64) -> String {
    let found = match (french, matches) {
        (true, 0 | 1) => format!("{matches} résultat"),
        (true, _) => format!("{matches} résultats"),
        (false, 1) => "1 match".to_owned(),
        (false, _) => format!("{matches} matches"),
    };
    let undecided = match (french, unknown) {
        (_, 0) => return format!("{found}."),
        (true, 1) => "1 document non tranché faute de taille ou de date connue".to_owned(),
        (true, _) => format!("{unknown} documents non tranchés faute de taille ou de date connue"),
        (false, 1) => "1 document undecided for want of a known size or date".to_owned(),
        (false, _) => format!("{unknown} documents undecided for want of a known size or date"),
    };
    let partial = if french {
        " : résultat partiel."
    } else {
        ": partial result."
    };
    format!("{found} · {undecided}{partial}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn condition(field: i32, value: &str, except: bool) -> Condition {
        Condition {
            field,
            value: value.into(),
            except,
        }
    }

    const MEASURED_MS: i64 = 100 * DAY_S as i64 * 1000;

    fn truth(expr: &Expr, name: &str, bytes: Option<u64>, modified_days: Option<i64>) -> Truth {
        let prepared = prepare(expr, MEASURED_MS).unwrap();
        let modified = modified_days.map(|days| MEASURED_MS - days * DAY_S as i64 * 1000);
        evaluate(&prepared, name, false, bytes, None, modified)
    }

    #[test]
    fn tablet_conditions_build_the_common_model() {
        assert_eq!(expression(" ", 1, &[condition(0, "", false)]), Ok(None));
        assert_eq!(expression("Ab", 0, &[]), Ok(Some(contains("Ab"))));
        let photo = Expr::Extension(ExtensionTest {
            values: vec!["jpg".into(), "png".into()],
            case_sensitive: false,
        });
        let big = Expr::LogicalSize(SizeRange {
            min: Some(10),
            max: None,
        });
        assert_eq!(
            expression(
                "x",
                1,
                &[condition(1, ".jpg, png,", false), condition(2, "10", true)]
            ),
            Ok(Some(Expr::All(vec![
                contains("x"),
                Expr::Any(vec![photo.clone(), Expr::Not(Box::new(big.clone()))]),
            ])))
        );
        assert_eq!(
            expression(
                "x",
                0,
                &[condition(1, "jpg,png", false), condition(2, "10", false)]
            ),
            Ok(Some(Expr::All(vec![contains("x"), photo, big])))
        );
        assert_eq!(
            expression("", 0, &[condition(3, "x", false)]),
            Err(Invalid::Bytes)
        );
        assert_eq!(
            expression("", 0, &[condition(4, "1.5", false)]),
            Err(Invalid::Age)
        );
        assert_eq!(
            expression("", 0, &[condition(5, &u64::MAX.to_string(), false)]),
            Err(Invalid::Age)
        );
    }

    #[test]
    fn tablet_documents_are_judged_in_three_values() {
        let old = expression("", 0, &[condition(4, "30", false)])
            .unwrap()
            .unwrap();
        assert_eq!(truth(&old, "a.txt", Some(1), Some(31)), Truth::True);
        assert_eq!(truth(&old, "a.txt", Some(1), Some(29)), Truth::False);
        assert!(matches!(
            truth(&old, "a.txt", Some(1), None),
            Truth::Unknown(_)
        ));
        // OR: a proven branch decides despite an unknown date.
        let either = expression(
            "",
            1,
            &[condition(4, "30", false), condition(1, "txt", false)],
        )
        .unwrap()
        .unwrap();
        assert_eq!(truth(&either, "A.TXT", None, None), Truth::True);
        let small = expression("", 0, &[condition(3, "5", false)])
            .unwrap()
            .unwrap();
        assert!(matches!(
            truth(&small, "a", None, Some(1)),
            Truth::Unknown(_)
        ));
        assert_eq!(truth(&small, "a", Some(6), Some(1)), Truth::False);
        // A folder total is a lower bound: it proves a minimum only.
        let prepared = prepare(&small, MEASURED_MS).unwrap();
        assert_eq!(
            evaluate(&prepared, "dir", true, None, Some((9, false)), None),
            Truth::False
        );
        assert!(matches!(
            evaluate(&prepared, "dir", true, None, Some((1, false)), None),
            Truth::Unknown(_)
        ));
        // A complete measure makes the total exact: it proves a maximum too.
        assert_eq!(
            evaluate(&prepared, "dir", true, None, Some((1, true)), None),
            Truth::True
        );
        let large = expression("", 0, &[condition(2, "5", false)])
            .unwrap()
            .unwrap();
        let prepared = prepare(&large, MEASURED_MS).unwrap();
        assert_eq!(
            evaluate(&prepared, "dir", true, None, Some((9, false)), None),
            Truth::True
        );
        // Except reverses a proven result, never an unknown one.
        let not_txt = expression("", 0, &[condition(1, "txt", true)])
            .unwrap()
            .unwrap();
        assert_eq!(truth(&not_txt, "a.txt", None, None), Truth::False);
        assert_eq!(truth(&not_txt, "a.jpg", None, None), Truth::True);
        assert_eq!(instant(-1000), UNIX_EPOCH - Duration::from_secs(1));
    }

    #[test]
    fn tablet_notice_agrees_in_number() {
        assert_eq!(notice(true, 1, 0), "1 résultat.");
        assert_eq!(notice(true, 3, 0), "3 résultats.");
        assert_eq!(notice(false, 1, 0), "1 match.");
        assert_eq!(notice(false, 0, 0), "0 matches.");
        assert_eq!(
            notice(true, 1, 1),
            "1 résultat · 1 document non tranché faute de taille ou de date connue : résultat partiel."
        );
        assert_eq!(
            notice(false, 2, 3),
            "2 matches · 3 documents undecided for want of a known size or date: partial result."
        );
    }
}
