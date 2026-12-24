//! Search criteria shared by the desktop search panels (ADR 0096).
use sortsize_core::{
    InventoryKind,
    criteria::{self, DateTest, Expr, LengthBound},
};
use std::path::{Component, Path};

/// Proposed threshold for abnormally long paths, in native units.
pub(crate) fn long_path_threshold() -> slint::SharedString {
    criteria::default_long_path_threshold().to_string().into()
}

/// The optional path length criterion of a search panel.
pub(crate) fn path_length(min: Option<u64>) -> Option<Expr> {
    min.map(|min| Expr::PathLength(LengthBound { min }))
}

/// Entry type chosen in a search panel (ADR 0096, tranche 3); 0 is any type.
pub(crate) fn kind(index: i32) -> Option<InventoryKind> {
    match index {
        1 => Some(InventoryKind::File),
        2 => Some(InventoryKind::Directory),
        3 => Some(InventoryKind::Symlink),
        4 => Some(InventoryKind::Special),
        _ => None,
    }
}

const DAY_S: u64 = 86_400;

/// Age criterion from whole days typed in the Atelier panel, counted back
/// from the measurement date, on the chosen date: 0 modification, 1 creation,
/// 2 access (ADR 0096, tranches 3a and 3b). `Err` for a value that is not a
/// whole number of days or does not fit in seconds.
pub(crate) fn age(date: i32, min_days: &str, max_days: &str) -> Result<Option<Expr>, ()> {
    let seconds = |days: &str| {
        let days = days.trim();
        if days.is_empty() {
            return Ok(None);
        }
        days.parse::<u64>()
            .ok()
            .and_then(|days| days.checked_mul(DAY_S))
            .map(Some)
            .ok_or(())
    };
    let (min_age_s, max_age_s) = (seconds(min_days)?, seconds(max_days)?);
    Ok((min_age_s.is_some() || max_age_s.is_some()).then(|| {
        let test = DateTest {
            min_age_s,
            max_age_s,
            ..Default::default()
        };
        match date {
            1 => Expr::Created(test),
            2 => Expr::Accessed(test),
            _ => Expr::Modified(test),
        }
    }))
}

/// Size units of the search panel, in the order of its lists: bytes, KiB,
/// MiB, GiB, TiB (RC4: sizes typed with a unit, not in bytes).
pub(crate) const SIZE_UNITS: [u64; 5] = [1, 1 << 10, 1 << 20, 1 << 30, 1 << 40];
/// Unit proposed for a new size field: MiB.
pub(crate) const DEFAULT_SIZE_UNIT: i32 = 2;

/// Bytes of a size typed with its unit, such as `1.5` or `1,5` MiB, rounded
/// to the nearest byte. `Ok(None)` for an empty field, `Err` for anything
/// else than a non-negative decimal number that fits in 64 bits.
pub(crate) fn size_bytes(text: &str, unit: i32) -> Result<Option<u64>, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let unit = usize::try_from(unit)
        .ok()
        .and_then(|i| SIZE_UNITS.get(i))
        .copied()
        .unwrap_or(1);
    let (whole, fraction) = match text.find(['.', ',']) {
        Some(at) => (&text[..at], &text[at + 1..]),
        None => (text, ""),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty())
        || !digits(whole)
        || !digits(fraction)
        || fraction.len() > 9
    {
        return Err(());
    }
    let whole: u128 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| ())?
    };
    let scale = 10u128.pow(fraction.len() as u32);
    let fraction: u128 = if fraction.is_empty() {
        0
    } else {
        fraction.parse().map_err(|_| ())?
    };
    let numerator = whole
        .checked_mul(scale)
        .and_then(|n| n.checked_add(fraction))
        .and_then(|n| n.checked_mul(u128::from(unit)))
        .ok_or(())?;
    u64::try_from((numerator + scale / 2) / scale)
        .map(Some)
        .map_err(|_| ())
}

/// A byte count shown in the largest unit that expresses it exactly. Text
/// that is not a byte count is shown as it is, in bytes.
pub(crate) fn size_field(bytes: &str) -> (String, i32) {
    let text = bytes.trim();
    if text.is_empty() {
        return (String::new(), DEFAULT_SIZE_UNIT);
    }
    let Ok(value) = text.parse::<u64>() else {
        return (text.to_owned(), 0);
    };
    if value == 0 {
        return ("0".into(), DEFAULT_SIZE_UNIT);
    }
    let unit = (0..SIZE_UNITS.len())
        .rev()
        .find(|&i| value.is_multiple_of(SIZE_UNITS[i]))
        .unwrap_or(0);
    ((value / SIZE_UNITS[unit]).to_string(), unit as i32)
}

/// The byte form of a size field kept by a saved search; text that is not
/// a size stays as typed, so the search reports it.
pub(crate) fn size_value(text: &str, unit: i32) -> String {
    match size_bytes(text, unit) {
        Ok(Some(bytes)) => bytes.to_string(),
        Ok(None) => String::new(),
        Err(()) => text.trim().to_owned(),
    }
}

/// A calendar date typed or picked in the panel: `2026-03-01`, or the day
/// first, `01/03/2026`, `01.03.2026`, `01-03-2026`.
pub(crate) fn parse_date(text: &str) -> Option<(i32, u32, u32)> {
    let text = text.trim();
    let parts: Vec<&str> = text.split(['-', '/', '.']).collect();
    let [a, b, c] = parts[..] else {
        return None;
    };
    let number = |s: &str| {
        (!s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    let (year, month, day) = if a.len() == 4 {
        (number(a)?, number(b)?, number(c)?)
    } else if c.len() == 4 {
        (number(c)?, number(b)?, number(a)?)
    } else {
        return None;
    };
    let year = i32::try_from(year).ok().filter(|y| *y >= 1601)?;
    ((1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month))
        .then_some((year, month, day))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to a proleptic Gregorian date.
#[cfg(test)]
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5
        + i64::from(day)
        - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date of a Unix time, in UTC.
#[cfg(test)]
fn civil_from_unix(seconds: i64) -> (i32, u32, u32) {
    let days = seconds.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * march_month + 2) / 5 + 1) as u32;
    let month = if march_month < 10 {
        march_month + 3
    } else {
        march_month - 9
    } as u32;
    let year = (year_of_era + era * 400 + i64::from(month <= 2)) as i32;
    (year, month, day)
}

/// The ISO form a picked or typed date is shown and saved in.
pub(crate) fn date_text(year: i32, month: u32, day: u32) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

/// A typed date in its ISO form; text that is not a date stays as typed,
/// so the search reports it.
pub(crate) fn date_value(text: &str) -> String {
    match parse_date(text) {
        Some((y, m, d)) => date_text(y, m, d),
        None => text.trim().to_owned(),
    }
}

/// Today in local time, where the calendar opens.
pub(crate) fn today() -> (i32, u32, u32) {
    use chrono::Datelike as _;
    let now = chrono::Local::now();
    (now.year(), now.month(), now.day())
}

/// First second of a local day. A day whose midnight is skipped by a clock
/// change starts when the clock resumes.
fn local_day_start<Z: chrono::TimeZone>(zone: &Z, day: chrono::NaiveDate) -> Option<i64> {
    (0..24 * 4).find_map(|quarter| {
        let time = day.and_hms_opt(quarter / 4, quarter % 4 * 15, 0)?;
        zone.from_local_datetime(&time).earliest().map(|t| t.timestamp())
    })
}

/// Inclusive bounds of whole local days, as the results show them: from the
/// start of `after`, to the end of `before`. `Err` for a date that cannot be
/// read.
fn date_bounds(
    after: &str,
    before: &str,
) -> Result<(Option<criteria::Timestamp>, Option<criteria::Timestamp>), ()> {
    let day = |text: &str| -> Result<Option<chrono::NaiveDate>, ()> {
        if text.trim().is_empty() {
            return Ok(None);
        }
        let (y, m, d) = parse_date(text).ok_or(())?;
        chrono::NaiveDate::from_ymd_opt(y, m, d).map(Some).ok_or(())
    };
    let start = |day: chrono::NaiveDate| local_day_start(&chrono::Local, day).ok_or(());
    Ok((
        day(after)?
            .map(|d| start(d).map(|s| criteria::Timestamp { s, ns: 0 }))
            .transpose()?,
        day(before)?
            .map(|d| {
                // The next day, not 24 hours: a clock change makes 23 or 25.
                start(d.succ_opt().ok_or(())?).map(|s| criteria::Timestamp {
                    s: s - 1,
                    ns: 999_999_999,
                })
            })
            .transpose()?,
    ))
}

/// Periods of the date list (RC4): any date, between two dates, then ready
/// ages counted back from the measurement date, then ages typed in days.
/// The presets are (at least, at most) days.
pub(crate) const PERIOD_ANY: i32 = 0;
pub(crate) const PERIOD_DATES: i32 = 1;
pub(crate) const PERIOD_PRESETS: [(&str, &str); 6] = [
    ("", "7"),
    ("", "30"),
    ("", "365"),
    ("30", ""),
    ("365", ""),
    ("1095", ""),
];
pub(crate) const PERIOD_DAYS: i32 = 2 + PERIOD_PRESETS.len() as i32;

/// The period a saved form shows: its dates, a preset or typed days.
pub(crate) fn period_of(panel: &Panel) -> i32 {
    let (least, most) = (panel.min_age_days.trim(), panel.max_age_days.trim());
    if !panel.after.trim().is_empty() || !panel.before.trim().is_empty() {
        PERIOD_DATES
    } else if least.is_empty() && most.is_empty() {
        PERIOD_ANY
    } else {
        PERIOD_PRESETS
            .iter()
            .position(|preset| *preset == (least, most))
            .map_or(PERIOD_DAYS, |i| 2 + i as i32)
    }
}

/// Windows attributes offered as choices in the panel, in their order:
/// hidden, system, read-only, archive, compressed, encrypted.
pub(crate) const ATTRIBUTE_CHOICES: [char; 6] = ['H', 'S', 'R', 'A', 'C', 'E'];

/// Letters for the attribute choices: 0 either, 1 required, 2 excluded.
pub(crate) fn attribute_letters(choices: &[i32]) -> String {
    ATTRIBUTE_CHOICES
        .iter()
        .zip(choices)
        .filter_map(|(letter, choice)| match choice {
            1 => Some(letter.to_string()),
            2 => Some(format!("-{letter}")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Choices shown for saved attribute letters; letters outside the choices
/// are not shown.
pub(crate) fn attribute_choices(letters: &str) -> [i32; 6] {
    let mut choices = [0; 6];
    if let Some(mask) = attribute_mask(letters) {
        for (choice, letter) in choices.iter_mut().zip(ATTRIBUTE_CHOICES) {
            let bit = ATTRIBUTE_LETTERS
                .iter()
                .find(|(l, _)| *l == letter)
                .map_or(0, |(_, bit)| *bit);
            *choice = if mask.set & bit != 0 {
                1
            } else if mask.clear & bit != 0 {
                2
            } else {
                0
            };
        }
    }
    choices
}

/// Most additional conditions a panel holds, groups aside; the model allows
/// 32 leaves.
pub(crate) const MAX_CONDITIONS: usize = 8;
/// Most groups among the additional conditions (ADR 0096, tranche 4b).
pub(crate) const MAX_GROUPS: usize = 3;

/// Why an additional condition cannot become a criterion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConditionError {
    Bytes,
    PathLength,
    Age,
    Owner,
    Attributes,
}

/// Windows attribute letters accepted in a condition, as Explorer and
/// `attrib` name them (E08).
const ATTRIBUTE_LETTERS: [(char, u32); 10] = [
    ('R', 0x1),
    ('H', 0x2),
    ('S', 0x4),
    ('A', 0x20),
    ('T', 0x100),
    ('P', 0x200),
    ('L', 0x400),
    ('C', 0x800),
    ('O', 0x1000),
    ('E', 0x4000),
];

/// "H, S, -R": letters required, or forbidden with a leading minus. Spaces
/// and commas separate them; a repeated or contradictory letter is refused.
pub(crate) fn attribute_mask(text: &str) -> Option<criteria::AttributeMask> {
    let mut mask = criteria::AttributeMask::default();
    let mut forbid = false;
    for c in text.chars() {
        match c {
            ' ' | ',' | ';' => forbid = false,
            '-' | '!' => forbid = true,
            c => {
                let bit = ATTRIBUTE_LETTERS
                    .iter()
                    .find(|(l, _)| *l == c.to_ascii_uppercase())?
                    .1;
                if (mask.set | mask.clear) & bit != 0 {
                    return None;
                }
                if forbid {
                    mask.clear |= bit;
                } else {
                    mask.set |= bit;
                }
                forbid = false;
            }
        }
    }
    (mask.set | mask.clear != 0).then_some(mask)
}

/// Additional conditions of the Atelier panel (ADR 0096, tranche 4): joined
/// by all (0) or at least one (1), each negated by its "Except" box. A group
/// row (tranche 4b) joins the nested rows after it by its own choice, and its
/// box negates the whole group; groups do not nest. Fields follow the panel
/// list: name, path, extensions, glob, minimum and maximum bytes, path length,
/// then the least and most age of the modification, creation and access
/// dates, the owner (E08: UID, or SID text on Windows), the least and most
/// allocated bytes, and Windows attributes (`H, S, -R`). An empty value leaves its condition out, an empty group too.
pub(crate) fn conditions(
    combine: i32,
    rows: impl IntoIterator<Item = crate::SearchCondition>,
    case_sensitive: bool,
) -> Result<Option<Expr>, ConditionError> {
    let rows: Vec<_> = rows.into_iter().collect();
    let mut parts = Vec::new();
    let mut index = 0;
    while index < rows.len() {
        let row = &rows[index];
        index += 1;
        if row.group {
            let mut children = Vec::new();
            while let Some(nested) = rows.get(index).filter(|row| row.nested) {
                children.extend(leaf(nested, case_sensitive)?);
                index += 1;
            }
            if let Some(group) = join(row.combine, children) {
                parts.push(if row.except { negate(group) } else { group });
            }
        } else {
            parts.extend(leaf(row, case_sensitive)?);
        }
    }
    Ok(join(combine, parts))
}

fn join(combine: i32, mut parts: Vec<Expr>) -> Option<Expr> {
    match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ if combine == 1 => Some(Expr::Any(parts)),
        _ => Some(Expr::All(parts)),
    }
}

/// Negation carried down to the leaves. Kleene logic keeps De Morgan's laws,
/// so the truth and the gaps are unchanged, and a negated group costs no
/// level under the depth bound of the model.
fn negate(expr: Expr) -> Expr {
    match expr {
        Expr::Not(inner) => *inner,
        Expr::All(parts) => Expr::Any(parts.into_iter().map(negate).collect()),
        Expr::Any(parts) => Expr::All(parts.into_iter().map(negate).collect()),
        leaf => Expr::Not(Box::new(leaf)),
    }
}

fn leaf(row: &crate::SearchCondition, case_sensitive: bool) -> Result<Option<Expr>, ConditionError> {
    use criteria::{ExtensionTest, PathScope, PathTest, Pattern, SizeRange, TextTest};
    let value = row.value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let number = |error| value.parse::<u64>().map_err(|_| error);
    let path = |pattern, scope| {
        Expr::Path(PathTest {
            pattern,
            case_sensitive,
            scope,
        })
    };
    let leaf = match row.field {
        0 => Expr::Name(TextTest {
            pattern: Pattern::Contains(value.into()),
            case_sensitive,
        }),
        1 => path(Pattern::Contains(value.into()), PathScope::Full),
        2 => Expr::Extension(ExtensionTest {
            values: value
                .split(',')
                .map(|value| value.trim().trim_start_matches('.'))
                .filter(|value| !value.is_empty())
                .map(Into::into)
                .collect(),
            case_sensitive,
        }),
        3 => path(Pattern::Glob(value.into()), PathScope::Relative),
        4 => Expr::LogicalSize(SizeRange {
            min: Some(number(ConditionError::Bytes)?),
            max: None,
        }),
        5 => Expr::LogicalSize(SizeRange {
            min: None,
            max: Some(number(ConditionError::Bytes)?),
        }),
        6 => Expr::PathLength(LengthBound {
            min: number(ConditionError::PathLength)?,
        }),
        field @ 7..=12 => {
            let (least, most) = if field % 2 == 1 {
                (value, "")
            } else {
                ("", value)
            };
            age((field - 7) / 2, least, most)
                .map_err(|_| ConditionError::Age)?
                .expect("a non-empty age")
        }
        13 => Expr::Owner(criteria::Owner::parse(value).ok_or(ConditionError::Owner)?),
        14 => Expr::AllocatedSize(SizeRange {
            min: Some(number(ConditionError::Bytes)?),
            max: None,
        }),
        15 => Expr::AllocatedSize(SizeRange {
            min: None,
            max: Some(number(ConditionError::Bytes)?),
        }),
        16 => Expr::WindowsAttributes(attribute_mask(value).ok_or(ConditionError::Attributes)?),
        _ => return Ok(None),
    };
    Ok(Some(if row.except { negate(leaf) } else { leaf }))
}

/// Room left for a condition and for a group in the panel rows.
pub(crate) fn condition_room(rows: &[crate::SearchCondition]) -> (bool, bool) {
    let groups = rows.iter().filter(|row| row.group).count();
    let conditions = rows.len() - groups;
    (
        conditions < MAX_CONDITIONS,
        groups < MAX_GROUPS && conditions < MAX_CONDITIONS,
    )
}

/// Adds an empty condition at the end, or at the end of the group whose row
/// is `group`. False when the panel is full or `group` is not a group row.
pub(crate) fn add_condition(rows: &mut Vec<crate::SearchCondition>, group: Option<usize>) -> bool {
    if !condition_room(rows).0 {
        return false;
    }
    match group {
        None => rows.push(Default::default()),
        Some(group) if rows.get(group).is_some_and(|row| row.group) => {
            let end = group + 1 + rows[group + 1..].iter().take_while(|row| row.nested).count();
            rows.insert(
                end,
                crate::SearchCondition {
                    nested: true,
                    ..Default::default()
                },
            );
        }
        Some(_) => return false,
    }
    true
}

/// Adds a group, joined by at least one by default, with one empty
/// condition inside.
pub(crate) fn add_group(rows: &mut Vec<crate::SearchCondition>) -> bool {
    if !condition_room(rows).1 {
        return false;
    }
    rows.push(crate::SearchCondition {
        group: true,
        combine: 1,
        ..Default::default()
    });
    add_condition(rows, Some(rows.len() - 1))
}

/// Removes a condition, or a group with the conditions it holds.
pub(crate) fn remove_condition(rows: &mut Vec<crate::SearchCondition>, index: usize) {
    let Some(row) = rows.get(index) else {
        return;
    };
    let end = if row.group {
        index + 1 + rows[index + 1..].iter().take_while(|row| row.nested).count()
    } else {
        index + 1
    };
    rows.drain(index..end);
}

/// Label of the date the shown results counted ages from (ADR 0096, point
/// 4). Empty without results: the panel then names the measurement date.
pub(crate) fn age_reference(reference: Option<std::time::SystemTime>) -> slint::SharedString {
    reference.map_or_else(Default::default, |value| {
        tr_format!(
            "Ages from {}",
            crate::date_label::format_local_minute(sortsize_core::MetadataValue::Known {
                value,
                accuracy: sortsize_core::ValueAccuracy::Exact,
            })
        )
        .into()
    })
}

/// Joins the optional criteria of a panel; `None` when none is set.
pub(crate) fn all_of(parts: impl IntoIterator<Item = Option<Expr>>) -> Option<Expr> {
    // Nested ALL parts join in place: one group level fewer for the model.
    let mut parts: Vec<Expr> = parts
        .into_iter()
        .flatten()
        .flat_map(|part| match part {
            Expr::All(inner) => inner,
            other => vec![other],
        })
        .collect();
    match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(Expr::All(parts)),
    }
}

/// The Atelier search panel as typed, the form a saved search keeps
/// (ADR 0097). Choices are named, never stored as list positions.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Panel {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub extension: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub glob: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub min_bytes: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub max_bytes: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path_length: String,
    #[serde(default)]
    pub kind: KindChoice,
    #[serde(default)]
    pub date: DateChoice,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub min_age_days: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub max_age_days: String,
    /// RC4: whole local days, `YYYY-MM-DD`, inclusive, on the chosen date.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub after: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub before: String,
    /// RC4: allocated bytes, like the logical bounds.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub min_allocated: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub max_allocated: String,
    /// RC4: the native owner chosen in the list, a UID or `S-1-…`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    /// RC4: Windows attributes chosen in the panel, as `H, -S`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub attributes: String,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub combine: Combine,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Row>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum KindChoice {
    #[default]
    Any,
    File,
    Directory,
    Symlink,
    Special,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DateChoice {
    #[default]
    Modified,
    Created,
    Accessed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Combine {
    #[default]
    All,
    Any,
}

/// Fields of a condition row, in the order of the panel list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Field {
    NameContains,
    PathContains,
    Extensions,
    RelativeGlob,
    MinBytes,
    MaxBytes,
    PathLengthMin,
    ModifiedMinDays,
    ModifiedMaxDays,
    CreatedMinDays,
    CreatedMaxDays,
    AccessedMinDays,
    AccessedMaxDays,
    Owner,
    AllocatedMinBytes,
    AllocatedMaxBytes,
    WindowsAttributes,
}

const FIELDS: [Field; 17] = [
    Field::NameContains,
    Field::PathContains,
    Field::Extensions,
    Field::RelativeGlob,
    Field::MinBytes,
    Field::MaxBytes,
    Field::PathLengthMin,
    Field::ModifiedMinDays,
    Field::ModifiedMaxDays,
    Field::CreatedMinDays,
    Field::CreatedMaxDays,
    Field::AccessedMinDays,
    Field::AccessedMaxDays,
    Field::Owner,
    Field::AllocatedMinBytes,
    Field::AllocatedMaxBytes,
    Field::WindowsAttributes,
];

/// One row of additional conditions: a group (`group` set, joined by its
/// own choice) or a condition (`field` set), nested when it belongs to the
/// group above it.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Row {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Combine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<Field>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub except: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nested: bool,
}

fn combine_index(combine: Combine) -> i32 {
    match combine {
        Combine::All => 0,
        Combine::Any => 1,
    }
}

fn combine_of(index: i32) -> Combine {
    if index == 1 { Combine::Any } else { Combine::All }
}

impl Row {
    pub(crate) fn from_panel(row: &crate::SearchCondition) -> Self {
        let field = usize::try_from(row.field)
            .ok()
            .and_then(|index| FIELDS.get(index))
            .copied()
            .unwrap_or(Field::NameContains);
        Self {
            group: row.group.then(|| combine_of(row.combine)),
            field: (!row.group).then_some(field),
            value: if row.group { String::new() } else { row.value.to_string() },
            except: row.except,
            nested: row.nested,
        }
    }

    pub(crate) fn to_panel(&self) -> crate::SearchCondition {
        let field = self
            .field
            .and_then(|field| FIELDS.iter().position(|known| *known == field))
            .unwrap_or(0);
        crate::SearchCondition {
            field: field as i32,
            value: self.value.as_str().into(),
            except: self.except,
            group: self.group.is_some(),
            nested: self.nested,
            // A new group proposes at least one (tranche 4b).
            combine: self.group.map_or(1, combine_index),
        }
    }
}

impl KindChoice {
    pub(crate) fn of(index: i32) -> Self {
        match index {
            1 => Self::File,
            2 => Self::Directory,
            3 => Self::Symlink,
            4 => Self::Special,
            _ => Self::Any,
        }
    }
    pub(crate) fn index(self) -> i32 {
        self as i32
    }
}

impl DateChoice {
    pub(crate) fn of(index: i32) -> Self {
        match index {
            1 => Self::Created,
            2 => Self::Accessed,
            _ => Self::Modified,
        }
    }
    pub(crate) fn index(self) -> i32 {
        self as i32
    }
}

impl Combine {
    pub(crate) fn of(index: i32) -> Self {
        combine_of(index)
    }
    pub(crate) fn index(self) -> i32 {
        combine_index(self)
    }
}

/// Why the panel cannot become a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanelError {
    Bytes,
    SizeRange,
    PathLength,
    Age,
    /// RC4: a date that cannot be read, or an empty range.
    Date,
    DateRange,
    Owner,
    Attributes,
    /// The criteria break a bound of the model, or a pattern is invalid.
    Query,
}

impl From<ConditionError> for PanelError {
    fn from(error: ConditionError) -> Self {
        match error {
            ConditionError::Bytes => Self::Bytes,
            ConditionError::PathLength => Self::PathLength,
            ConditionError::Age => Self::Age,
            ConditionError::Owner => Self::Owner,
            ConditionError::Attributes => Self::Attributes,
        }
    }
}

impl Panel {
    /// The search the panel describes, checked against the model's bounds.
    pub(crate) fn query(&self) -> Result<sortsize_core::analysis::SearchQuery, PanelError> {
        use sortsize_core::analysis::{PreparedQuery, SearchQuery};
        let number = |text: &str| {
            let text = text.trim();
            if text.is_empty() {
                Ok(None)
            } else {
                text.parse::<u64>().map(Some).map_err(|_| ())
            }
        };
        let (Ok(min_bytes), Ok(max_bytes)) = (number(&self.min_bytes), number(&self.max_bytes))
        else {
            return Err(PanelError::Bytes);
        };
        if min_bytes.zip(max_bytes).is_some_and(|(a, b)| a > b) {
            return Err(PanelError::SizeRange);
        }
        let path_length = number(&self.path_length).map_err(|_| PanelError::PathLength)?;
        let age = age(self.date.index(), &self.min_age_days, &self.max_age_days)
            .map_err(|_| PanelError::Age)?;
        let (after, before) =
            date_bounds(&self.after, &self.before).map_err(|_| PanelError::Date)?;
        if after.zip(before).is_some_and(|(a, b)| a > b) {
            return Err(PanelError::DateRange);
        }
        let dates = (after.is_some() || before.is_some()).then(|| {
            let test = DateTest {
                after,
                before,
                ..Default::default()
            };
            match self.date {
                DateChoice::Created => Expr::Created(test),
                DateChoice::Accessed => Expr::Accessed(test),
                DateChoice::Modified => Expr::Modified(test),
            }
        });
        let (Ok(min_allocated), Ok(max_allocated)) =
            (number(&self.min_allocated), number(&self.max_allocated))
        else {
            return Err(PanelError::Bytes);
        };
        if min_allocated
            .zip(max_allocated)
            .is_some_and(|(a, b)| a > b)
        {
            return Err(PanelError::SizeRange);
        }
        let allocated = (min_allocated.is_some() || max_allocated.is_some()).then_some(
            Expr::AllocatedSize(criteria::SizeRange {
                min: min_allocated,
                max: max_allocated,
            }),
        );
        let owner = match self.owner.trim() {
            "" => None,
            text => Some(Expr::Owner(
                criteria::Owner::parse(text).ok_or(PanelError::Owner)?,
            )),
        };
        let attributes = match self.attributes.trim() {
            "" => None,
            text => Some(Expr::WindowsAttributes(
                attribute_mask(text).ok_or(PanelError::Attributes)?,
            )),
        };
        let conditions = conditions(
            self.combine.index(),
            self.conditions.iter().map(Row::to_panel),
            self.case_sensitive,
        )?;
        let text = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        let query = SearchQuery {
            name: text(&self.name),
            path: text(&self.path),
            extension: text(&self.extension),
            glob: text(&self.glob),
            min_bytes,
            max_bytes,
            kind: kind(self.kind.index()),
            case_sensitive: self.case_sensitive,
            criteria: all_of([
                crate::search_criteria::path_length(path_length),
                age,
                dates,
                allocated,
                owner,
                attributes,
                conditions,
            ]),
            ..Default::default()
        };
        // The measurement date is set by the service when the inventory is
        // frozen; any date checks the form of the ages here.
        let checked = SearchQuery {
            reference: Some(std::time::SystemTime::now()),
            ..query.clone()
        };
        PreparedQuery::new(&checked).map_err(|_| PanelError::Query)?;
        Ok(query)
    }

    /// Room checks of a form read back from a file: same limits as the
    /// panel, groups only at the top, nested rows right after a group.
    pub(crate) fn is_well_formed(&self) -> bool {
        let texts = [
            &self.name,
            &self.path,
            &self.extension,
            &self.glob,
            &self.min_bytes,
            &self.max_bytes,
            &self.path_length,
            &self.min_age_days,
            &self.max_age_days,
            &self.after,
            &self.before,
            &self.min_allocated,
            &self.max_allocated,
            &self.owner,
            &self.attributes,
        ];
        let long = |text: &String| text.len() > criteria::MAX_TEXT_BYTES;
        if texts.into_iter().any(long) || self.conditions.iter().any(|row| long(&row.value)) {
            return false;
        }
        let mut in_group = false;
        for row in &self.conditions {
            let shape = match (row.group, row.field) {
                (Some(_), None) => !row.nested && row.value.is_empty(),
                (None, Some(_)) => !row.nested || in_group,
                _ => false,
            };
            if !shape {
                return false;
            }
            in_group = row.group.is_some() || (row.nested && in_group);
        }
        let rows: Vec<_> = self.conditions.iter().map(Row::to_panel).collect();
        let groups = rows.iter().filter(|row| row.group).count();
        groups <= MAX_GROUPS && rows.len() - groups <= MAX_CONDITIONS
    }
}

/// Relative glob selecting the descendants of `folder` below the analysed
/// `root`. An empty glob is the whole inventory. `None` when the folder is
/// outside the root or a component is not Unicode: a glob cannot name it.
pub(crate) fn folder_glob(root: &Path, folder: &Path) -> Option<String> {
    let relative = folder.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        parts.push(criteria::glob_literal(name.to_str()?));
    }
    Some(if parts.is_empty() {
        String::new()
    } else {
        format!("{}/**", parts.join("/"))
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn allocated_size_and_attribute_conditions_become_criteria() {
        let row = |field, value: &str| crate::SearchCondition {
            field,
            value: value.into(),
            ..Default::default()
        };
        let one = |field, value| conditions(0, [row(field, value)], false);
        assert_eq!(
            one(14, "4096"),
            Ok(Some(Expr::AllocatedSize(criteria::SizeRange {
                min: Some(4096),
                max: None
            })))
        );
        assert_eq!(
            one(16, "h, -S"),
            Ok(Some(Expr::WindowsAttributes(criteria::AttributeMask {
                set: 0x2,
                clear: 0x4
            })))
        );
        assert_eq!(one(16, "H -H"), Err(ConditionError::Attributes));
        assert_eq!(one(16, "X"), Err(ConditionError::Attributes));
        assert_eq!(one(16, "-"), Err(ConditionError::Attributes));
        assert_eq!(one(15, "abc"), Err(ConditionError::Bytes));
    }
    use super::*;

    #[test]
    fn every_panel_field_survives_the_row() {
        // The panel list has 17 entries (ui/main.slint); a missing one fell
        // back to "Name contains" without a word (recette Windows, 18 Dec. 2026).
        for index in 0..17 {
            let panel = crate::SearchCondition {
                field: index,
                value: "H".into(),
                ..Default::default()
            };
            let row = Row::from_panel(&panel);
            assert_eq!(row.field, Some(FIELDS[index as usize]));
            assert_eq!(row.to_panel().field, index);
        }
        let attributes = Panel {
            conditions: vec![Row::from_panel(&crate::SearchCondition {
                field: 16,
                value: "H".into(),
                ..Default::default()
            })],
            ..Default::default()
        };
        assert_eq!(
            attributes.query().unwrap().criteria,
            Some(Expr::WindowsAttributes(criteria::AttributeMask {
                set: 0x2,
                clear: 0
            }))
        );
    }

    #[test]
    fn folder_glob_is_literal_and_relative() {
        let root = Path::new("/data");
        assert_eq!(folder_glob(root, root).as_deref(), Some(""));
        assert_eq!(
            folder_glob(root, &root.join("a").join("b")).as_deref(),
            Some("a/b/**")
        );
        assert_eq!(
            folder_glob(root, &root.join("[x]*?{y}")).as_deref(),
            Some("[[]x[]][*][?][{]y[}]/**")
        );
        assert_eq!(folder_glob(root, Path::new("/other/a")), None);
        assert_eq!(path_length(None), None);
        assert_eq!(
            path_length(Some(260)),
            Some(Expr::PathLength(LengthBound { min: 260 }))
        );
    }

    #[test]
    fn kind_and_ages_become_criteria() {
        assert_eq!(kind(0), None);
        assert_eq!(kind(2), Some(InventoryKind::Directory));
        assert_eq!(kind(4), Some(InventoryKind::Special));
        assert_eq!(age(0, "", " "), Ok(None));
        assert_eq!(
            age(0, " 2 ", ""),
            Ok(Some(Expr::Modified(DateTest {
                min_age_s: Some(2 * DAY_S),
                ..Default::default()
            })))
        );
        for invalid in ["-1", "1.5", "x", &u64::MAX.to_string()] {
            assert_eq!(age(0, invalid, ""), Err(()), "{invalid}");
        }
        // Tranche 3b: the same days apply to the chosen date.
        let week = DateTest {
            max_age_s: Some(7 * DAY_S),
            ..Default::default()
        };
        assert_eq!(age(1, "", "7"), Ok(Some(Expr::Created(week))));
        assert_eq!(age(2, "", "7"), Ok(Some(Expr::Accessed(week))));
        assert_eq!(all_of([None, None]), None);
        let length = path_length(Some(260));
        assert_eq!(all_of([None, length.clone()]), length);
        let recent = age(0, "", "7").unwrap();
        assert_eq!(
            all_of([length.clone(), recent.clone()]),
            Some(Expr::All(vec![length.unwrap(), recent.unwrap()]))
        );
    }

    #[test]
    fn additional_conditions_combine_and_negate() {
        let row = |field, value: &str, except| crate::SearchCondition {
            field,
            value: value.into(),
            except,
            ..Default::default()
        };
        assert_eq!(conditions(1, [row(0, " ", false)], false), Ok(None));
        let name = Expr::Name(criteria::TextTest {
            pattern: criteria::Pattern::Contains("a".into()),
            case_sensitive: true,
        });
        assert_eq!(
            conditions(1, [row(0, " a ", true)], true),
            Ok(Some(Expr::Not(Box::new(name.clone()))))
        );
        let extensions = Expr::Extension(criteria::ExtensionTest {
            values: vec!["txt".into(), "md".into()],
            case_sensitive: true,
        });
        let old = Expr::Accessed(DateTest {
            min_age_s: Some(30 * DAY_S),
            ..Default::default()
        });
        let rows = [row(0, "a", false), row(2, ".txt, md,", false), row(11, "30", false)];
        assert_eq!(
            conditions(1, rows.clone(), true),
            Ok(Some(Expr::Any(vec![name.clone(), extensions.clone(), old.clone()])))
        );
        assert_eq!(
            conditions(0, rows, true),
            Ok(Some(Expr::All(vec![name, extensions, old])))
        );
        assert_eq!(
            conditions(0, [row(10, "7", false), row(4, "5", false)], false),
            Ok(Some(Expr::All(vec![
                Expr::Created(DateTest {
                    max_age_s: Some(7 * DAY_S),
                    ..Default::default()
                }),
                Expr::LogicalSize(criteria::SizeRange {
                    min: Some(5),
                    max: None
                }),
            ])))
        );
        for (field, error) in [
            (5, ConditionError::Bytes),
            (6, ConditionError::PathLength),
            (8, ConditionError::Age),
            (13, ConditionError::Owner),
        ] {
            assert_eq!(conditions(0, [row(field, "x", false)], false), Err(error));
        }
        // E08: the owner is a native identity, never an account name.
        assert_eq!(
            conditions(0, [row(13, "1000", true)], false),
            Ok(Some(Expr::Not(Box::new(Expr::Owner(criteria::Owner::Uid(1000))))))
        );
    }

    /// Tranche 4b: one level of groups, negation carried to the leaves.
    #[test]
    fn condition_groups_nest_once_and_stay_within_the_depth_bound() {
        use crate::SearchCondition;
        let name = |value: &str| {
            Expr::Name(criteria::TextTest {
                pattern: criteria::Pattern::Contains(value.into()),
                case_sensitive: false,
            })
        };
        let not = |expr| Expr::Not(Box::new(expr));
        let mut rows = Vec::new();
        assert!(add_condition(&mut rows, None));
        assert!(add_group(&mut rows));
        assert!(add_condition(&mut rows, Some(1)));
        assert!(!add_condition(&mut rows, Some(0)), "not a group row");
        assert_eq!(
            rows.iter().map(|r| (r.group, r.nested)).collect::<Vec<_>>(),
            [(false, false), (true, false), (false, true), (false, true)]
        );
        assert_eq!(rows[1].combine, 1);
        for (index, value) in [(0, "a"), (2, "b"), (3, "c")] {
            rows[index].value = value.into();
        }
        rows[3].except = true;
        // a AND (b OR NOT c)
        let group = Expr::Any(vec![name("b"), not(name("c"))]);
        assert_eq!(
            conditions(0, rows.clone(), false),
            Ok(Some(Expr::All(vec![name("a"), group])))
        );
        // Except on the group: NOT (b OR NOT c) = NOT b AND c.
        rows[1].except = true;
        let negated = Expr::All(vec![not(name("b")), name("c")]);
        let any = Expr::Any(vec![name("a"), negated]);
        assert_eq!(conditions(1, rows.clone(), false), Ok(Some(any.clone())));
        // The deepest form the panel builds passes the model's bounds.
        let query = sortsize_core::analysis::SearchQuery {
            name: Some("x".into()),
            criteria: all_of([path_length(Some(1)), Some(any)]),
            ..Default::default()
        };
        assert!(sortsize_core::analysis::PreparedQuery::new(&query).is_ok());
        // An empty group is left out; removing a group drops its rows.
        let empty = vec![SearchCondition {
            group: true,
            ..Default::default()
        }];
        assert_eq!(conditions(0, empty, false), Ok(None));
        remove_condition(&mut rows, 1);
        assert_eq!(rows.len(), 1);
        remove_condition(&mut rows, 5);
        assert_eq!(rows.len(), 1);
        // At most three groups, and eight conditions besides them.
        while add_group(&mut rows) {}
        assert_eq!(rows.iter().filter(|r| r.group).count(), MAX_GROUPS);
        while add_condition(&mut rows, None) {}
        assert_eq!(rows.iter().filter(|r| !r.group).count(), MAX_CONDITIONS);
        assert_eq!(condition_room(&rows), (false, false));
    }

    /// RC4: sizes with units, whole days, owner and attributes of the
    /// panel become criteria; an old form keeps its relative ages.
    #[test]
    fn rc4_panel_fields_become_criteria() {
        assert_eq!(size_bytes("", 2), Ok(None));
        assert_eq!(size_bytes(" 10 ", 2), Ok(Some(10 << 20)));
        assert_eq!(size_bytes("1.5", 3), Ok(Some(3 << 29)));
        assert_eq!(size_bytes("1,5", 1), Ok(Some(1536)));
        assert_eq!(size_bytes(".5", 1), Ok(Some(512)));
        assert_eq!(size_bytes("999", 0), Ok(Some(999)));
        for bad in ["x", "-1", "1.2.3", ".", "1e3", "99999999999999999999"] {
            assert_eq!(size_bytes(bad, 2), Err(()), "{bad}");
        }
        assert_eq!(size_field("1048576"), ("1".into(), 2));
        assert_eq!(size_field("1572864"), ("1536".into(), 1));
        assert_eq!(size_field("999"), ("999".into(), 0));
        assert_eq!(size_field(""), (String::new(), DEFAULT_SIZE_UNIT));
        assert_eq!(size_value("2", 3), (2u64 << 30).to_string());
        assert_eq!(size_value("abc", 3), "abc");

        assert_eq!(parse_date("2026-03-01"), Some((2026, 3, 1)));
        assert_eq!(parse_date("01/03/2026"), Some((2026, 3, 1)));
        assert_eq!(parse_date("29.02.2024"), Some((2024, 2, 29)));
        for bad in ["29/02/2026", "2026-13-01", "2026-3", "", "abc", "31/04/2026"] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
        assert_eq!(date_value("1/3/2026"), "2026-03-01");
        assert_eq!(civil_from_unix(0), (1970, 1, 1));
        assert_eq!(civil_from_unix(days_from_civil(2026, 12, 19) * 86_400 + 5), (2026, 12, 19));
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);

        let panel = Panel {
            date: DateChoice::Accessed,
            after: "2026-03-01".into(),
            before: "2026-03-31".into(),
            min_bytes: (10u64 << 20).to_string(),
            min_allocated: "4096".into(),
            owner: "S-1-5-18".into(),
            attributes: attribute_letters(&[1, 2, 0, 0, 0, 0]),
            ..Default::default()
        };
        let query = panel.query().unwrap();
        assert_eq!(query.min_bytes, Some(10 << 20));
        let local = |y, m, d| {
            local_day_start(&chrono::Local, chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap())
                .unwrap()
        };
        let start = local(2026, 3, 1);
        let end = local(2026, 4, 1) - 1;
        // Days follow the zone: two hours east, midnight is 22:00 UTC.
        let east = chrono::FixedOffset::east_opt(7_200).unwrap();
        assert_eq!(
            local_day_start(&east, chrono::NaiveDate::from_ymd_opt(2026, 3, 1).unwrap()),
            Some(days_from_civil(2026, 3, 1) * 86_400 - 7_200)
        );
        let Some(Expr::All(parts)) = query.criteria else {
            panic!("{:?}", query.criteria);
        };
        assert_eq!(
            parts[0],
            Expr::Accessed(DateTest {
                after: Some(criteria::Timestamp { s: start, ns: 0 }),
                before: Some(criteria::Timestamp {
                    s: end,
                    ns: 999_999_999
                }),
                ..Default::default()
            })
        );
        assert_eq!(
            parts[1],
            Expr::AllocatedSize(criteria::SizeRange {
                min: Some(4096),
                max: None
            })
        );
        assert_eq!(parts[2], Expr::Owner(criteria::Owner::parse("S-1-5-18").unwrap()));
        assert_eq!(
            parts[3],
            Expr::WindowsAttributes(criteria::AttributeMask {
                set: 0x2,
                clear: 0x4
            })
        );
        assert_eq!(attribute_choices(&panel.attributes), [1, 2, 0, 0, 0, 0]);
        assert_eq!(attribute_letters(&[0; 6]), "");
        // Errors of the new fields.
        for (bad, error) in [
            (
                Panel {
                    after: "31/02/2026".into(),
                    ..Default::default()
                },
                PanelError::Date,
            ),
            (
                Panel {
                    after: "2026-04-01".into(),
                    before: "2026-03-01".into(),
                    ..Default::default()
                },
                PanelError::DateRange,
            ),
            (
                Panel {
                    min_allocated: "5".into(),
                    max_allocated: "4".into(),
                    ..Default::default()
                },
                PanelError::SizeRange,
            ),
            (
                Panel {
                    owner: "Administrator".into(),
                    ..Default::default()
                },
                PanelError::Owner,
            ),
        ] {
            assert_eq!(bad.query().err(), Some(error), "{bad:?}");
        }
        // Periods: dates, presets, typed days.
        assert_eq!(period_of(&panel), PERIOD_DATES);
        assert_eq!(period_of(&Panel::default()), PERIOD_ANY);
        let preset = Panel {
            min_age_days: "365".into(),
            ..Default::default()
        };
        assert_eq!(period_of(&preset), 6);
        let typed = Panel {
            min_age_days: "45".into(),
            ..Default::default()
        };
        assert_eq!(period_of(&typed), PERIOD_DAYS);
    }

    /// A form saved before the RC4 reads back unchanged and saves without
    /// the new fields.
    #[test]
    fn rc3_saved_form_reads_back_without_loss() {
        let old = r#"{"name":"rapport","min_bytes":"1048576","date":"accessed","min_age_days":"45","conditions":[{"field":"owner","value":"S-1-5-18"},{"field":"windows_attributes","value":"H, -S"}]}"#;
        let panel: Panel = serde_json::from_str(old).unwrap();
        assert!(panel.is_well_formed());
        assert_eq!(panel.min_age_days, "45");
        assert_eq!(period_of(&panel), PERIOD_DAYS);
        assert!(panel.query().is_ok());
        let again = serde_json::to_value(&panel).unwrap();
        for key in ["after", "before", "min_allocated", "max_allocated", "owner", "attributes"] {
            assert!(again.get(key).is_none(), "{key}");
        }
        assert_eq!(serde_json::from_value::<Panel>(again).unwrap(), panel);
    }

    #[cfg(unix)]
    #[test]
    fn folder_glob_refuses_non_unicode_names() {
        use std::os::unix::ffi::OsStrExt;
        let folder = Path::new("/data").join(std::ffi::OsStr::from_bytes(b"\xff"));
        assert_eq!(folder_glob(Path::new("/data"), &folder), None);
    }

    /// The escaped folder glob selects exactly the folder's descendants.
    #[test]
    fn folder_glob_matches_descendants_only() {
        let root = Path::new("/data");
        let glob = folder_glob(root, &root.join("a*")).unwrap();
        let query = sortsize_core::analysis::PreparedQuery::new(
            &sortsize_core::analysis::SearchQuery {
                glob: Some(glob),
                case_sensitive: true,
                ..Default::default()
            },
        )
        .unwrap();
        let matches = |path: &str| {
            query.evaluate_path(
                &root.join(path),
                sortsize_core::InventoryKind::File,
                Some(1),
                None,
                Some(root),
            ) == sortsize_core::analysis::Evaluation::Match
        };
        assert!(matches("a*/f"));
        assert!(matches("a*/b/f"));
        assert!(!matches("ab/f"));
        assert!(!matches("a*"));
    }
}
