//! Common search criteria (ADR 0096): a bounded ALL/ANY/NOT expression over
//! recorded metadata, evaluated with three-valued (Kleene) logic.
//!
//! Matching never opens the filesystem. A leaf whose property is missing is
//! neither a match nor a non-match: it yields `Truth::Unknown` with the
//! property and the reason, following the META-006 states of
//! [`MetadataValue`]. `false AND unknown` is false, `true OR unknown` is true
//! and `NOT unknown` stays unknown.
use crate::{InventoryKind, MetadataValue, ValueAccuracy, analysis::SearchQuery};
use regex_automata::{meta::Regex, util::syntax};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fmt,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Identifier of the saved JSON format. Another value is refused.
pub const FORMAT: &str = "bunny-criteria-v1";
pub const MAX_LEAVES: usize = 32;
/// Nested ALL/ANY/NOT nodes between the root and any leaf, root included.
pub const MAX_DEPTH: usize = 4;
pub const MAX_TEXT_BYTES: usize = crate::analysis::MAX_QUERY_BYTES;
pub const MAX_EXTENSIONS: usize = 64;
/// 32 leaves of 4 096 bytes, with room for the JSON structure.
pub const MAX_DOCUMENT_BYTES: usize = 256 * 1024;
/// Proposed thresholds for abnormally long paths, in native units (ADR 0096).
pub const LONG_PATH_WINDOWS: u64 = 260;
pub const LONG_PATH_OTHER: u64 = 1024;

pub const fn default_long_path_threshold() -> u64 {
    if cfg!(windows) {
        LONG_PATH_WINDOWS
    } else {
        LONG_PATH_OTHER
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expr {
    All(Vec<Expr>),
    Any(Vec<Expr>),
    Not(Box<Expr>),
    Name(TextTest),
    Path(PathTest),
    Extension(ExtensionTest),
    Kind(Vec<Kind>),
    LogicalSize(SizeRange),
    AllocatedSize(SizeRange),
    Modified(DateTest),
    Created(DateTest),
    Accessed(DateTest),
    Owner(Owner),
    WindowsAttributes(AttributeMask),
    PathLength(LengthBound),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pattern {
    /// Unicode substring; the compared text must be valid Unicode.
    Contains(String),
    /// Native glob over bytes, Windows separators recognized for paths.
    Glob(String),
    /// Bounded linear-time regular expression over native bytes.
    Regex(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextTest {
    pub pattern: Pattern,
    #[serde(default)]
    pub case_sensitive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathScope {
    /// Path relative to the analysed root.
    Relative,
    /// Complete recorded path.
    #[default]
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathTest {
    pub pattern: Pattern,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub scope: PathScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionTest {
    /// Equal to one of these values, without the leading dot.
    pub values: Vec<String>,
    #[serde(default)]
    pub case_sensitive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    File,
    Directory,
    Symlink,
    Special,
}

/// Inclusive bounds in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizeRange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
}

/// A point in time, in seconds and nanoseconds from the Unix epoch (UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timestamp {
    pub s: i64,
    #[serde(default)]
    pub ns: u32,
}

impl Timestamp {
    pub fn from_system(time: SystemTime) -> Option<Self> {
        Some(match time.duration_since(UNIX_EPOCH) {
            Ok(after) => Self {
                s: i64::try_from(after.as_secs()).ok()?,
                ns: after.subsec_nanos(),
            },
            Err(before) => {
                let before = before.duration();
                let mut s = -i64::try_from(before.as_secs()).ok()?;
                let mut ns = before.subsec_nanos();
                if ns > 0 {
                    s = s.checked_sub(1)?;
                    ns = 1_000_000_000 - ns;
                }
                Self { s, ns }
            }
        })
    }

    pub fn to_system(self) -> Option<SystemTime> {
        if self.ns >= 1_000_000_000 {
            return None;
        }
        let base = if self.s >= 0 {
            UNIX_EPOCH.checked_add(Duration::from_secs(self.s as u64))?
        } else {
            UNIX_EPOCH.checked_sub(Duration::from_secs(self.s.unsigned_abs()))?
        };
        base.checked_add(Duration::from_nanos(u64::from(self.ns)))
    }
}

/// Inclusive absolute bounds and ages. Ages are measured from the reference
/// date given at preparation, the measurement date of the inventory, never
/// from the current clock (ADR 0096, point 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DateTest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Timestamp>,
    /// At least this old, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_s: Option<u64>,
    /// At most this old, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_s: Option<u64>,
}

/// Native owner identity. A display name is never a criterion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    Uid(u32),
    /// Binary Windows SID, written as lowercase hexadecimal.
    Sid(#[serde(with = "hex")] Vec<u8>),
}

impl Owner {
    /// The native identity typed by a person: a decimal UID, or a Windows
    /// SID in its `S-1-…` text form. Account names are never resolved here.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Ok(uid) = text.parse::<u32>() {
            return Some(Self::Uid(uid));
        }
        let rest = text
            .strip_prefix("S-")
            .or_else(|| text.strip_prefix("s-"))?;
        let mut parts = rest.split('-');
        if parts.next()? != "1" {
            return None;
        }
        let authority: u64 = parts.next()?.parse().ok()?;
        if authority >= 1 << 48 {
            return None;
        }
        let subs = parts
            .map(|p| {
                (!p.starts_with('+'))
                    .then(|| p.parse::<u32>().ok())
                    .flatten()
            })
            .collect::<Option<Vec<_>>>()?;
        if subs.len() > 15 {
            return None;
        }
        let mut bytes = vec![1, subs.len() as u8];
        bytes.extend(&authority.to_be_bytes()[2..]);
        for sub in subs {
            bytes.extend(sub.to_le_bytes());
        }
        Some(Self::Sid(bytes))
    }
}

/// Windows attribute bits required (`set`) and forbidden (`clear`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttributeMask {
    #[serde(default)]
    pub set: u32,
    #[serde(default)]
    pub clear: u32,
}

/// Complete path length at least `min` native units: UTF-16 code units on
/// Windows, bytes elsewhere. See [`native_path_length`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LengthBound {
    pub min: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document<'a> {
    format: Cow<'a, str>,
    expression: Cow<'a, Expr>,
}

/// Saved form of a valid expression.
pub fn to_json(expr: &Expr) -> String {
    serde_json::to_string(&Document {
        format: Cow::Borrowed(FORMAT),
        expression: Cow::Borrowed(expr),
    })
    .expect("criteria serialization cannot fail")
}

/// Read a saved expression. Unknown formats, fields and criteria are refused,
/// never interpreted. The structure bounds are checked; patterns are checked
/// when the expression is prepared.
pub fn from_json(text: &str) -> Result<Expr, Error> {
    if text.len() > MAX_DOCUMENT_BYTES {
        return Err(Error::DocumentTooLarge);
    }
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| Error::Json(e.to_string()))?;
    if value.get("format").and_then(|f| f.as_str()) != Some(FORMAT) {
        return Err(Error::UnknownFormat);
    }
    let document: Document<'static> =
        serde_json::from_value(value).map_err(|e| Error::Json(e.to_string()))?;
    let expr = document.expression.into_owned();
    validate(&expr)?;
    Ok(expr)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    TooManyLeaves,
    TooDeep,
    TextTooLong,
    TooManyValues,
    /// A criterion without any bound or value.
    EmptyCriterion,
    InvalidRange,
    InvalidPattern(String),
    InvalidOwner,
    ConflictingAttributes,
    /// Ages need the measurement date of the inventory.
    MissingReference,
    AgeOutOfRange,
    UnknownFormat,
    DocumentTooLarge,
    Json(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyLeaves => write!(f, "more than {MAX_LEAVES} criteria"),
            Self::TooDeep => write!(f, "more than {MAX_DEPTH} nested groups"),
            Self::TextTooLong => write!(f, "text exceeds {MAX_TEXT_BYTES} bytes"),
            Self::TooManyValues => write!(f, "more than {MAX_EXTENSIONS} values"),
            Self::EmptyCriterion => write!(f, "criterion without value"),
            Self::InvalidRange => write!(f, "invalid inclusive range"),
            Self::InvalidPattern(e) => write!(f, "invalid pattern: {e}"),
            Self::InvalidOwner => write!(f, "invalid owner identity"),
            Self::ConflictingAttributes => write!(f, "attribute both required and forbidden"),
            Self::MissingReference => write!(f, "ages need the measurement date"),
            Self::AgeOutOfRange => write!(f, "age out of range"),
            Self::UnknownFormat => write!(f, "unknown criteria format"),
            Self::DocumentTooLarge => write!(f, "criteria document too large"),
            Self::Json(e) => write!(f, "invalid criteria document: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Structure bounds: leaves, depth, text sizes, ranges and value lists.
pub fn validate(expr: &Expr) -> Result<(), Error> {
    let mut leaves = 0;
    validate_node(expr, 0, &mut leaves)
}

fn text(s: &str) -> Result<(), Error> {
    if s.len() > MAX_TEXT_BYTES {
        Err(Error::TextTooLong)
    } else {
        Ok(())
    }
}

fn pattern_text(p: &Pattern) -> Result<(), Error> {
    match p {
        Pattern::Contains(s) | Pattern::Glob(s) | Pattern::Regex(s) => text(s),
    }
}

fn range<T: PartialOrd>(min: Option<T>, max: Option<T>) -> Result<(), Error> {
    match (min, max) {
        (None, None) => Err(Error::EmptyCriterion),
        (Some(a), Some(b)) if a > b => Err(Error::InvalidRange),
        _ => Ok(()),
    }
}

fn validate_node(expr: &Expr, depth: usize, leaves: &mut usize) -> Result<(), Error> {
    let group = |children: &[Expr], leaves: &mut usize| {
        if depth + 1 > MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        children
            .iter()
            .try_for_each(|child| validate_node(child, depth + 1, leaves))
    };
    match expr {
        Expr::All(children) | Expr::Any(children) => return group(children, leaves),
        Expr::Not(child) => return group(std::slice::from_ref(child), leaves),
        _ => {}
    }
    *leaves += 1;
    if *leaves > MAX_LEAVES {
        return Err(Error::TooManyLeaves);
    }
    match expr {
        Expr::Name(t) => pattern_text(&t.pattern),
        Expr::Path(t) => pattern_text(&t.pattern),
        Expr::Extension(t) => {
            if t.values.is_empty() {
                return Err(Error::EmptyCriterion);
            }
            if t.values.len() > MAX_EXTENSIONS {
                return Err(Error::TooManyValues);
            }
            t.values.iter().try_for_each(|v| text(v))
        }
        Expr::Kind(kinds) if kinds.is_empty() => Err(Error::EmptyCriterion),
        Expr::Kind(_) => Ok(()),
        Expr::LogicalSize(r) | Expr::AllocatedSize(r) => range(r.min, r.max),
        Expr::Modified(d) | Expr::Created(d) | Expr::Accessed(d) => {
            if d.after.is_none()
                && d.before.is_none()
                && d.min_age_s.is_none()
                && d.max_age_s.is_none()
            {
                return Err(Error::EmptyCriterion);
            }
            if d.after.zip(d.before).is_some_and(|(a, b)| a > b)
                || d.max_age_s.zip(d.min_age_s).is_some_and(|(a, b)| a < b)
                || [d.after, d.before]
                    .into_iter()
                    .flatten()
                    .any(|t| t.to_system().is_none())
            {
                return Err(Error::InvalidRange);
            }
            Ok(())
        }
        Expr::Owner(Owner::Uid(_)) => Ok(()),
        Expr::Owner(Owner::Sid(bytes)) => {
            if bytes.len() < 8
                || bytes[0] != 1
                || bytes[1] > 15
                || bytes.len() != 8 + usize::from(bytes[1]) * 4
            {
                Err(Error::InvalidOwner)
            } else {
                Ok(())
            }
        }
        Expr::WindowsAttributes(m) => {
            if m.set == 0 && m.clear == 0 {
                Err(Error::EmptyCriterion)
            } else if m.set & m.clear != 0 {
                Err(Error::ConflictingAttributes)
            } else {
                Ok(())
            }
        }
        Expr::PathLength(_) => Ok(()),
        Expr::All(_) | Expr::Any(_) | Expr::Not(_) => unreachable!(),
    }
}

/// The current search (ADR 0042) as an ALL of its criteria, in the order of
/// its historical evaluation so that the first unknown reason is the same.
/// Its optional expression comes last.
pub fn from_search_query(query: &SearchQuery) -> Expr {
    let mut all = Vec::new();
    if let Some(kind) = query.kind {
        all.push(Expr::Kind(vec![Kind::from(kind)]));
    }
    if query.min_bytes.is_some() || query.max_bytes.is_some() {
        all.push(Expr::LogicalSize(SizeRange {
            min: query.min_bytes,
            max: query.max_bytes,
        }));
    }
    if query.modified_after.is_some() || query.modified_before.is_some() {
        all.push(Expr::Modified(DateTest {
            after: query.modified_after.and_then(Timestamp::from_system),
            before: query.modified_before.and_then(Timestamp::from_system),
            ..Default::default()
        }));
    }
    let case_sensitive = query.case_sensitive;
    if let Some(name) = &query.name {
        all.push(Expr::Name(TextTest {
            pattern: Pattern::Contains(name.clone()),
            case_sensitive,
        }));
    }
    if let Some(path) = &query.path {
        all.push(Expr::Path(PathTest {
            pattern: Pattern::Contains(path.clone()),
            case_sensitive,
            scope: PathScope::Full,
        }));
    }
    if let Some(extension) = &query.extension {
        all.push(Expr::Extension(ExtensionTest {
            values: vec![extension.clone()],
            case_sensitive,
        }));
    }
    if let Some(glob) = &query.glob {
        all.push(Expr::Path(PathTest {
            pattern: Pattern::Glob(glob.clone()),
            case_sensitive,
            scope: PathScope::Relative,
        }));
    }
    // An ALL of extra criteria joins this one in place: same truth and first
    // gap, one group level fewer under the depth bound.
    match &query.criteria {
        Some(Expr::All(extra)) => all.extend(extra.iter().cloned()),
        Some(extra) => all.push(extra.clone()),
        None => {}
    }
    Expr::All(all)
}

/// A glob matching `text` literally: metacharacters become one-character
/// classes, which also holds where a backslash separates path components.
pub fn glob_literal(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '?' | '*' | '[' | ']' | '{' | '}') {
            escaped.extend(['[', c, ']']);
        } else {
            escaped.push(c);
        }
    }
    escaped
}

impl From<InventoryKind> for Kind {
    fn from(kind: InventoryKind) -> Self {
        match kind {
            InventoryKind::File => Self::File,
            InventoryKind::Directory => Self::Directory,
            InventoryKind::Symlink => Self::Symlink,
            InventoryKind::Special => Self::Special,
        }
    }
}

/// Recorded properties of one entry. Properties default to `NotCollected`.
#[derive(Debug, Clone, Copy)]
pub struct Subject<'a> {
    /// Complete recorded path, never reconstructed from a display string.
    pub path: &'a Path,
    pub root: Option<&'a Path>,
    pub kind: MetadataValue<InventoryKind>,
    pub logical_bytes: MetadataValue<u64>,
    pub allocated_bytes: MetadataValue<u64>,
    pub modified: MetadataValue<SystemTime>,
    pub created: MetadataValue<SystemTime>,
    pub accessed: MetadataValue<SystemTime>,
    pub owner: MetadataValue<OwnerKey<'a>>,
    pub windows_attributes: MetadataValue<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerKey<'a> {
    Uid(u32),
    Sid(&'a [u8]),
}

/// An exactly known value.
pub fn known<T>(value: T) -> MetadataValue<T> {
    MetadataValue::Known {
        value,
        accuracy: ValueAccuracy::Exact,
    }
}

/// `None` alone cannot say why a value is missing: it becomes `Unknown`.
pub fn known_or_unknown<T>(value: Option<T>) -> MetadataValue<T> {
    value.map_or(MetadataValue::Unknown, known)
}

impl<'a> Subject<'a> {
    pub fn new(path: &'a Path, root: Option<&'a Path>, kind: InventoryKind) -> Self {
        Self {
            path,
            root,
            kind: known(kind),
            logical_bytes: MetadataValue::NotCollected,
            allocated_bytes: MetadataValue::NotCollected,
            modified: MetadataValue::NotCollected,
            created: MetadataValue::NotCollected,
            accessed: MetadataValue::NotCollected,
            owner: MetadataValue::NotCollected,
            windows_attributes: MetadataValue::NotCollected,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Property {
    Kind,
    Name,
    Path,
    Extension,
    LogicalSize,
    AllocatedSize,
    Modified,
    Created,
    Accessed,
    Owner,
    WindowsAttributes,
    PathLength,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Unknown,
    Unsupported,
    AccessDenied,
    NotCollected,
    /// Native text that is not valid Unicode, for a Unicode substring.
    NativeText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    pub property: Property,
    pub reason: Reason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    True,
    False,
    Unknown(Gap),
}

impl Truth {
    fn of(value: bool) -> Self {
        if value { Self::True } else { Self::False }
    }

    fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            unknown => unknown,
        }
    }
}

/// A validated expression with compiled patterns and resolved ages.
pub struct Prepared {
    node: Node,
    properties: Vec<Property>,
}

enum Node {
    All(Vec<Node>),
    Any(Vec<Node>),
    Not(Box<Node>),
    Leaf(Leaf),
}

enum Target {
    Name,
    Path(PathScope),
}

enum Matcher {
    /// Folded needle when the comparison ignores case.
    Contains {
        needle: String,
        case_sensitive: bool,
    },
    Bytes(Regex),
}

enum Leaf {
    Text {
        target: Target,
        matcher: Matcher,
    },
    Extension {
        values: Vec<String>,
        case_sensitive: bool,
    },
    Kind(Vec<InventoryKind>),
    Size {
        property: Property,
        min: Option<u64>,
        max: Option<u64>,
    },
    Date {
        property: Property,
        after: Option<SystemTime>,
        before: Option<SystemTime>,
    },
    Owner(Owner),
    Attributes(AttributeMask),
    PathLength(u64),
}

impl Prepared {
    /// `reference` is the measurement date of the inventory, required only
    /// when an age is used.
    pub fn new(expr: &Expr, reference: Option<SystemTime>) -> Result<Self, Error> {
        validate(expr)?;
        let mut properties = Vec::new();
        let node = prepare(expr, reference, &mut properties)?;
        properties.sort_unstable();
        properties.dedup();
        Ok(Self { node, properties })
    }

    /// Properties read by the expression, for warnings before a launch when
    /// an inventory did not collect one of them.
    pub fn properties(&self) -> &[Property] {
        &self.properties
    }

    pub fn evaluate(&self, subject: &Subject<'_>) -> Truth {
        evaluate(&self.node, subject)
    }
}

fn prepare(
    expr: &Expr,
    reference: Option<SystemTime>,
    properties: &mut Vec<Property>,
) -> Result<Node, Error> {
    let children = |list: &[Expr], properties: &mut Vec<Property>| {
        list.iter()
            .map(|e| prepare(e, reference, properties))
            .collect::<Result<Vec<_>, _>>()
    };
    let leaf = match expr {
        Expr::All(list) => return Ok(Node::All(children(list, properties)?)),
        Expr::Any(list) => return Ok(Node::Any(children(list, properties)?)),
        Expr::Not(e) => return Ok(Node::Not(Box::new(prepare(e, reference, properties)?))),
        Expr::Name(t) => {
            properties.push(Property::Name);
            Leaf::Text {
                target: Target::Name,
                matcher: matcher(&t.pattern, t.case_sensitive, false)?,
            }
        }
        Expr::Path(t) => {
            properties.push(Property::Path);
            Leaf::Text {
                target: Target::Path(t.scope),
                matcher: matcher(&t.pattern, t.case_sensitive, true)?,
            }
        }
        Expr::Extension(t) => {
            properties.push(Property::Extension);
            Leaf::Extension {
                values: t
                    .values
                    .iter()
                    .map(|v| fold(v.trim_start_matches('.'), t.case_sensitive).into_owned())
                    .collect(),
                case_sensitive: t.case_sensitive,
            }
        }
        Expr::Kind(kinds) => {
            properties.push(Property::Kind);
            Leaf::Kind(
                kinds
                    .iter()
                    .map(|k| match k {
                        Kind::File => InventoryKind::File,
                        Kind::Directory => InventoryKind::Directory,
                        Kind::Symlink => InventoryKind::Symlink,
                        Kind::Special => InventoryKind::Special,
                    })
                    .collect(),
            )
        }
        Expr::LogicalSize(r) | Expr::AllocatedSize(r) => {
            let property = if matches!(expr, Expr::LogicalSize(_)) {
                Property::LogicalSize
            } else {
                Property::AllocatedSize
            };
            properties.push(property);
            Leaf::Size {
                property,
                min: r.min,
                max: r.max,
            }
        }
        Expr::Modified(d) | Expr::Created(d) | Expr::Accessed(d) => {
            let property = match expr {
                Expr::Modified(_) => Property::Modified,
                Expr::Created(_) => Property::Created,
                _ => Property::Accessed,
            };
            properties.push(property);
            let (after, before) = date_bounds(d, reference)?;
            Leaf::Date {
                property,
                after,
                before,
            }
        }
        Expr::Owner(o) => {
            properties.push(Property::Owner);
            Leaf::Owner(o.clone())
        }
        Expr::WindowsAttributes(m) => {
            properties.push(Property::WindowsAttributes);
            Leaf::Attributes(*m)
        }
        Expr::PathLength(b) => {
            properties.push(Property::PathLength);
            Leaf::PathLength(b.min)
        }
    };
    Ok(Node::Leaf(leaf))
}

/// Absolute and age bounds together, the tighter one applying on each side.
fn date_bounds(
    d: &DateTest,
    reference: Option<SystemTime>,
) -> Result<(Option<SystemTime>, Option<SystemTime>), Error> {
    let absolute = |t: Option<Timestamp>| {
        t.map(|t| t.to_system().ok_or(Error::InvalidRange))
            .transpose()
    };
    let age = |seconds: Option<u64>| -> Result<Option<SystemTime>, Error> {
        let Some(seconds) = seconds else {
            return Ok(None);
        };
        reference
            .ok_or(Error::MissingReference)?
            .checked_sub(Duration::from_secs(seconds))
            .map(Some)
            .ok_or(Error::AgeOutOfRange)
    };
    // At least N old: on or before reference - N. At most N old: on or after.
    let after = [absolute(d.after)?, age(d.max_age_s)?]
        .into_iter()
        .flatten()
        .max();
    let before = [absolute(d.before)?, age(d.min_age_s)?]
        .into_iter()
        .flatten()
        .min();
    Ok((after, before))
}

fn fold(s: &str, case_sensitive: bool) -> Cow<'_, str> {
    if case_sensitive || (s.is_ascii() && !s.bytes().any(|b| b.is_ascii_uppercase())) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.to_lowercase())
    }
}

fn matcher(pattern: &Pattern, case_sensitive: bool, path: bool) -> Result<Matcher, Error> {
    let glob;
    let expression = match pattern {
        Pattern::Contains(needle) => {
            return Ok(Matcher::Contains {
                needle: fold(needle, case_sensitive).into_owned(),
                case_sensitive,
            });
        }
        Pattern::Glob(source) => {
            // In a Windows path glob a backslash separates components.
            let windows_path = cfg!(windows) && path;
            let source = if windows_path {
                Cow::Owned(source.replace('\\', "/"))
            } else {
                Cow::Borrowed(source.as_str())
            };
            glob = globset::GlobBuilder::new(&source)
                .literal_separator(true)
                .backslash_escape(!windows_path)
                .case_insensitive(!case_sensitive)
                .build()
                .map_err(|e| Error::InvalidPattern(e.to_string()))?;
            glob.regex()
        }
        Pattern::Regex(source) => source.as_str(),
    };
    let regex_case = matches!(pattern, Pattern::Regex(_)) && !case_sensitive;
    Regex::builder()
        .configure(
            Regex::config()
                .nfa_size_limit(Some(512 * 1024))
                .dfa_size_limit(Some(128 * 1024))
                .hybrid_cache_capacity(128 * 1024),
        )
        .syntax(
            syntax::Config::new()
                .utf8(false)
                .case_insensitive(regex_case),
        )
        .build(expression)
        .map(Matcher::Bytes)
        .map_err(|e| Error::InvalidPattern(e.to_string()))
}

fn evaluate(node: &Node, subject: &Subject<'_>) -> Truth {
    match node {
        Node::All(children) => {
            let mut first_gap = None;
            for child in children {
                match evaluate(child, subject) {
                    Truth::False => return Truth::False,
                    Truth::Unknown(gap) => {
                        first_gap.get_or_insert(gap);
                    }
                    Truth::True => {}
                }
            }
            first_gap.map_or(Truth::True, Truth::Unknown)
        }
        Node::Any(children) => {
            let mut first_gap = None;
            for child in children {
                match evaluate(child, subject) {
                    Truth::True => return Truth::True,
                    Truth::Unknown(gap) => {
                        first_gap.get_or_insert(gap);
                    }
                    Truth::False => {}
                }
            }
            first_gap.map_or(Truth::False, Truth::Unknown)
        }
        Node::Not(child) => evaluate(child, subject).not(),
        Node::Leaf(leaf) => evaluate_leaf(leaf, subject),
    }
}

fn gap(property: Property, reason: Reason) -> Truth {
    Truth::Unknown(Gap { property, reason })
}

/// The value, or the reason it is missing.
fn value<T: Copy>(v: &MetadataValue<T>, property: Property) -> Result<(T, bool), Truth> {
    match *v {
        MetadataValue::Known { value, accuracy } => {
            Ok((value, accuracy == ValueAccuracy::LowerBound))
        }
        MetadataValue::Unsupported => Err(gap(property, Reason::Unsupported)),
        MetadataValue::AccessDenied => Err(gap(property, Reason::AccessDenied)),
        MetadataValue::NotCollected => Err(gap(property, Reason::NotCollected)),
        _ => Err(gap(property, Reason::Unknown)),
    }
}

fn evaluate_leaf(leaf: &Leaf, s: &Subject<'_>) -> Truth {
    let check = |r: Result<Truth, Truth>| r.unwrap_or_else(|missing| missing);
    match leaf {
        Leaf::Text { target, matcher } => {
            let (property, native) = match target {
                Target::Name => (
                    Property::Name,
                    s.path.file_name().unwrap_or(s.path.as_os_str()),
                ),
                Target::Path(PathScope::Full) => (Property::Path, s.path.as_os_str()),
                Target::Path(PathScope::Relative) => (
                    Property::Path,
                    s.root
                        .and_then(|r| s.path.strip_prefix(r).ok())
                        .unwrap_or(s.path)
                        .as_os_str(),
                ),
            };
            match matcher {
                Matcher::Contains {
                    needle,
                    case_sensitive,
                } => match native.to_str() {
                    Some(actual) => {
                        Truth::of(fold(actual, *case_sensitive).contains(needle.as_str()))
                    }
                    None => gap(property, Reason::NativeText),
                },
                Matcher::Bytes(regex) => {
                    let bytes = native.as_encoded_bytes();
                    if matches!(target, Target::Path(_)) {
                        let portable = crate::view_filter::portable_spelling(bytes);
                        Truth::of(
                            regex.is_match(portable.as_ref())
                                || cfg!(windows) && regex.is_match(bytes),
                        )
                    } else {
                        Truth::of(regex.is_match(bytes))
                    }
                }
            }
        }
        Leaf::Extension {
            values,
            case_sensitive,
        } => match s.path.extension().unwrap_or_default().to_str() {
            Some(actual) => {
                let actual = fold(actual, *case_sensitive);
                Truth::of(values.iter().any(|v| v.as_str() == actual.as_ref()))
            }
            None => gap(Property::Extension, Reason::NativeText),
        },
        Leaf::Kind(kinds) => {
            check(value(&s.kind, Property::Kind).map(|(kind, _)| Truth::of(kinds.contains(&kind))))
        }
        Leaf::Size { property, min, max } => {
            let v = if *property == Property::LogicalSize {
                &s.logical_bytes
            } else {
                &s.allocated_bytes
            };
            check(value(v, *property).map(|(bytes, lower_bound)| {
                if min.is_some_and(|m| bytes < m) && !lower_bound {
                    return Truth::False;
                }
                if max.is_some_and(|m| bytes > m) {
                    return Truth::False;
                }
                // A lower bound proves `min` but cannot prove `max`.
                if lower_bound && (max.is_some() || min.is_some_and(|m| bytes < m)) {
                    return gap(*property, Reason::Unknown);
                }
                Truth::True
            }))
        }
        Leaf::Date {
            property,
            after,
            before,
        } => {
            let v = match property {
                Property::Modified => &s.modified,
                Property::Created => &s.created,
                _ => &s.accessed,
            };
            check(value(v, *property).map(|(time, _)| {
                Truth::of(after.is_none_or(|a| time >= a) && before.is_none_or(|b| time <= b))
            }))
        }
        Leaf::Owner(expected) => check(value(&s.owner, Property::Owner).map(|(owner, _)| {
            Truth::of(match (expected, owner) {
                (Owner::Uid(a), OwnerKey::Uid(b)) => *a == b,
                (Owner::Sid(a), OwnerKey::Sid(b)) => a.as_slice() == b,
                _ => false,
            })
        })),
        Leaf::Attributes(mask) => check(
            value(&s.windows_attributes, Property::WindowsAttributes)
                .map(|(bits, _)| Truth::of(bits & mask.set == mask.set && bits & mask.clear == 0)),
        ),
        Leaf::PathLength(min) => Truth::of(native_path_length(s.path) >= *min),
    }
}

/// Length of the complete path as the source sees it: UTF-16 code units on
/// Windows, without the `\\?\` or `\\?\UNC\` prefix to which the classic
/// 260-unit limit does not apply; encoded bytes elsewhere.
pub fn native_path_length(path: &Path) -> u64 {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        // ASCII-only, case-insensitive prefix comparison; other units differ.
        let starts = |prefix: &str| {
            prefix.len() <= wide.len()
                && prefix
                    .bytes()
                    .zip(&wide)
                    .all(|(p, &w)| u8::try_from(w).is_ok_and(|w| w.eq_ignore_ascii_case(&p)))
        };
        let length = wide.len() as u64;
        if starts(r"\\?\UNC\") {
            // \\?\UNC\server\share is \\server\share in its ordinary form.
            length - 8 + 2
        } else if starts(r"\\?\") {
            length - 4
        } else {
            length
        }
    }
    #[cfg(not(windows))]
    {
        path.as_os_str().as_encoded_bytes().len() as u64
    }
}

mod hex {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        if text.len() % 2 != 0 || text.len() > 136 {
            return Err(D::Error::custom("invalid hexadecimal identity"));
        }
        (0..text.len())
            .step_by(2)
            .map(|i| {
                text.get(i..i + 2)
                    .filter(|pair| pair.bytes().all(|b| b.is_ascii_hexdigit()))
                    .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                    .ok_or_else(|| D::Error::custom("invalid hexadecimal identity"))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
