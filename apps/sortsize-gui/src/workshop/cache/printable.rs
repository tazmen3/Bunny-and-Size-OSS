//! Offline reports use only the immutable publication or the verified archive
//! comparison. Source paths are escaped text, never browser navigation targets.
use super::super::xlsx::{Book, Cell};
use super::*;
use std::fmt::Write as _;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const MAX_HTML: usize = 2 * 1024 * 1024;
const MAX_PDF: u64 = 32 * 1024 * 1024;
static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
pub(super) struct Document {
    title: String,
    scope: String,
    facts: Vec<(String, String)>,
    sections: Vec<Table>,
    chart: Option<Chart>,
}
#[cfg(test)]
impl Document {
    pub(super) fn byte_sums(&self) -> Vec<(String, i128)> {
        self.sections
            .iter()
            .flat_map(|section| &section.bytes)
            .map(|column| (column.heading.clone(), column.values.iter().flatten().sum()))
            .collect()
    }
}
struct Table {
    title: String,
    note: String,
    headings: Vec<String>,
    rows: Vec<Vec<String>>,
    /// Exact sizes, for the Excel file only: its text columns round them.
    bytes: Vec<ByteColumn>,
    /// Text columns whose plain digits are numbers in the Excel file.
    counts: Vec<usize>,
}
/// Numeric column written just after text column `after`; one value per row,
/// empty when the size is unknown.
struct ByteColumn {
    after: usize,
    heading: String,
    values: Vec<Option<i128>>,
}
impl ByteColumn {
    fn new(after: usize, name: &str, values: Vec<Option<i128>>) -> Self {
        Self {
            after,
            heading: tr_format!("{} (bytes)", name),
            values,
        }
    }
}
struct Chart {
    points: Vec<(f32, f32, bool, bool)>,
    ticks: Vec<String>,
    first: String,
    last: String,
}

fn history_table(title: &str, note: &str, rows: impl Iterator<Item = crate::HistoryRow>) -> Table {
    let rows = rows.collect::<Vec<_>>();
    let bytes = rows.iter().map(|r| r.bytes.parse().ok()).collect();
    Table {
        title: title.into(),
        note: note.into(),
        headings: vec![],
        counts: vec![],
        bytes: vec![ByteColumn::new(3, tr_in!("ui", "Logical size"), bytes)],
        rows: rows
            .iter()
            .map(|r| {
                vec![
                    r.title.to_string(),
                    r.state.to_string(),
                    r.value.to_string(),
                    r.exact.to_string(),
                ]
            })
            .collect(),
    }
}

pub(super) fn saved(report: &history::Report, summary: &str) -> Document {
    Document {
        title: report.heading.clone(),
        scope: report.scope.clone(),
        sections: vec![history_table("", summary, report.rows.iter().cloned())],
        ..Document::default()
    }
}

pub(super) fn observed(
    bytes: Option<u64>,
    unknown: u64,
    lower_bound: bool,
    units: Units,
) -> String {
    let Some(n) = bytes.filter(|&n| n != 0 || unknown == 0) else {
        return tr!("Unavailable").into();
    };
    let sign = if lower_bound || unknown > 0 {
        "≥ "
    } else {
        ""
    };
    format!(
        "{sign}{} ({})",
        units.format_file(n),
        tr_count!("{n} byte", "{n} bytes", n)
    )
}

// Keep this projection the same width as the persisted column schema. Changing
// the number of preference columns requires choosing the printed value as well.
fn detail_cells(row: &DetailRow) -> [&str; crate::display_preferences::COLUMN_IDS.len()] {
    [
        &row.name,
        &row.size,
        &row.allocated,
        &row.owner,
        &row.proportion,
        &row.files,
        &row.directories,
        &row.note,
        &row.modified,
        &row.accessed,
        &row.path,
        &row.created,
        &row.windows_attributes,
        &row.compression,
        &row.average,
        &row.activity,
        &row.parent_path,
        &row.native_path_length,
        &row.relative_depth,
        &row.iso_size,
        &row.subtree_accessed,
        &row.live_permissions,
        &row.live_file_version,
        &row.live_author,
        &row.live_last_saved,
        &row.live_description,
        &row.live_ntfs_external,
    ]
}

fn folder_page(w: &SortSizeWindow, p: &service::Prepared) -> Table {
    let columns = w
        .get_column_settings()
        .iter()
        .enumerate()
        .filter(|(_, c)| c.shown)
        .collect::<Vec<_>>();
    let details = w.get_details();
    let mut notes = vec![
        p.path.clone(),
        tr_format!(
            "Displayed page: {} entries.",
            crate::number_format::integer(details.row_count() as u128)
        ),
    ];
    if p.previous {
        notes.push(tr!("Earlier entries are on the previous page.").into());
    }
    if p.frame.more {
        notes.push(tr!("More entries are on the next page.").into());
    }
    let rows = details
        .iter()
        .map(|row| {
            let cells = detail_cells(&row);
            let source = usize::try_from(row.node_id)
                .ok()
                .and_then(|index| p.frame.rows.get(index));
            columns
                .iter()
                .map(|(i, _)| {
                    if *i == 10
                        && let Some(source) = source
                    {
                        return label(&source.path);
                    }
                    let v = cells.get(*i).copied().unwrap_or("");
                    if v.is_empty() {
                        tr!("Unavailable").into()
                    } else {
                        v.to_owned()
                    }
                })
                .collect()
        })
        .collect();
    // The numbers behind the displayed logical and allocated sizes.
    let bytes = columns
        .iter()
        .enumerate()
        .filter_map(|(position, (id, column))| {
            let measure = id.checked_sub(1).filter(|m| *m < 2)?;
            let values = details
                .iter()
                .map(|row| {
                    let index = usize::try_from(row.node_id).ok()?;
                    p.exact_sizes.get(index)?[measure].map(i128::from)
                })
                .collect();
            Some(ByteColumn::new(position, &column.label, values))
        })
        .collect();
    // Recursive files and folders, path length and depth. A lower bound
    // ("≥ 12") or an unknown value stays a text.
    let counts = columns
        .iter()
        .enumerate()
        .filter(|(_, (id, _))| matches!(id, 5 | 6 | 17 | 18))
        .map(|(position, _)| position)
        .collect();
    Table {
        bytes,
        counts,
        title: tr_in!("ui", "Current folder").into(),
        note: notes.join("\n"),
        headings: columns
            .iter()
            .map(|(i, c)| {
                if *i == 0 {
                    tr_in!("ui", "Name").into()
                } else {
                    c.label.to_string()
                }
            })
            .collect(),
        rows,
    }
}

pub(super) fn occupation(root: &Path, p: &service::Prepared, w: &SortSizeWindow) -> Document {
    let incomplete = p.root_provisional || p.frame.coverage != ScopeCoverage::Complete;
    let coverage = if p.frame.coverage == ScopeCoverage::Unknown {
        tr!("Unknown")
    } else if incomplete {
        tr!("Partial")
    } else {
        tr!("Complete")
    };
    let mut facts = vec![
        (tr!("Acquisition date").into(), date_label(p.report_time)),
        (tr_in!("ui", "Coverage").into(), coverage.into()),
    ];
    let units = p.units;
    let measure = p.root_measure;
    facts.extend([
        (
            tr_in!("ui", "Logical size").into(),
            measure.map_or_else(
                || tr!("Unavailable").into(),
                |m| observed(m.logical, m.unknown, incomplete, units),
            ),
        ),
        (
            tr_in!("ui", "Allocated size").into(),
            measure.map_or_else(
                || tr!("Unavailable").into(),
                |m| {
                    observed(
                        m.allocated,
                        m.allocation_unknown,
                        incomplete || m.allocation_lower_bound,
                        units,
                    )
                },
            ),
        ),
        (
            tr!("Files").into(),
            measure.map_or_else(
                || tr!("Unavailable").into(),
                |m| crate::number_format::integer(m.files.into()),
            ),
        ),
        (
            tr_in!("ui", "Folders").into(),
            measure.map_or_else(
                || tr!("Unavailable").into(),
                |m| crate::number_format::integer(m.directories.into()),
            ),
        ),
    ]);
    let table = Table {
        title: tr_in!("ui", "Top 100 files").into(),
        note: p
            .top_scope
            .as_deref()
            .map_or_else(|| label(root), |path| label(path)),
        headings: vec![
            tr_in!("ui", "Full path").into(),
            tr_in!("ui", "Logical size").into(),
        ],
        counts: vec![],
        bytes: vec![ByteColumn::new(
            1,
            tr_in!("ui", "Logical size"),
            p.top
                .rows
                .iter()
                .take(100)
                .map(|row| row.logical.map(i128::from))
                .collect(),
        )],
        rows: p
            .top
            .rows
            .iter()
            .take(100)
            .map(|row| {
                vec![
                    label(&row.path),
                    row.logical
                        .map_or_else(|| tr!("Unavailable").into(), |n| units.format_file(n)),
                ]
            })
            .collect(),
    };
    Document {
        title: tr_in!("ui", "Occupancy report").into(),
        scope: [label(root), p.scope_detail.clone(), p.status.clone()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        facts,
        sections: vec![folder_page(w, p), table],
        chart: None,
    }
}

fn interval(start: &str, end: &str, value: &str, exact: &str) -> String {
    if start.is_empty() || end.is_empty() || exact.is_empty() {
        return tr!("Unavailable").into();
    }
    format!("{start} → {end}\n{value} ({exact})")
}

fn evolution(w: &HistoryEvolutionWindow) -> Document {
    let rows = w.get_rows();
    let dates = Table {
        title: tr_in!("ui", "Saved measures").into(),
        note: String::new(),
        headings: vec![
            tr_in!("ui", "Date").into(),
            tr_in!("ui", "Logical size").into(),
            tr_in!("ui", "Coverage").into(),
        ],
        counts: vec![],
        bytes: vec![ByteColumn::new(
            1,
            tr_in!("ui", "Logical size"),
            rows.iter().map(|r| r.bytes.parse().ok()).collect(),
        )],
        rows: rows
            .iter()
            .map(|r| {
                vec![
                    r.date.to_string(),
                    r.size.to_string(),
                    r.coverage.to_string(),
                ]
            })
            .collect(),
    };
    let note = w.get_comparison_note();
    let folders = history_table(
        tr_in!("ui", "Folder changes"),
        if note.is_empty() {
            tr!("Unavailable")
        } else {
            note.as_str()
        },
        w.get_folder_rows().iter(),
    );
    Document {
        title: tr_in!("ui", "Storage evolution").into(),
        scope: w.get_scope_path().to_string(),
        facts: vec![
            (
                tr_in!("ui", "Latest comparable measure").into(),
                if w.get_latest_date().is_empty() {
                    tr_in!("ui", "No complete comparable measure.").into()
                } else {
                    format!("{} · {}", w.get_latest_date(), w.get_latest_size())
                },
            ),
            (
                tr_in!("ui", "Change over the period").into(),
                interval(
                    &w.get_period_start(),
                    &w.get_latest_date(),
                    &w.get_period_delta(),
                    &w.get_period_exact(),
                ),
            ),
            (
                tr_in!("ui", "Latest interval").into(),
                interval(
                    &w.get_earlier_date(),
                    &w.get_latest_date(),
                    &w.get_display_delta(),
                    &w.get_exact_delta(),
                ),
            ),
        ],
        chart: Some(Chart {
            points: rows.iter().map(|m| (m.x, m.y, m.gap, m.connect)).collect(),
            ticks: w.get_size_ticks().iter().map(|v| v.to_string()).collect(),
            first: w.get_first_date().to_string(),
            last: w.get_last_date().to_string(),
        }),
        sections: vec![folders, dates],
    }
}

/// Report destination chosen in the interface: 0 PDF, 1 printer, 2 HTML (E05).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Output {
    Pdf,
    Print,
    Html,
    /// E05, ADR 0102.
    Xlsx,
}
impl Output {
    pub fn from_ui(mode: i32) -> Self {
        match mode {
            1 => Self::Print,
            2 => Self::Html,
            3 => Self::Xlsx,
            _ => Self::Pdf,
        }
    }
}

pub(super) fn output_evolution(w: &HistoryEvolutionWindow, mode: Output) {
    output(
        evolution(w),
        mode,
        rfd::FileDialog::new().set_parent(&w.window().window_handle()),
    );
}

// Escaping is mandatory for every localized string and every filesystem label.
fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

fn chart_html(chart: &Chart, html: &mut String) {
    let title = escape(tr_in!("ui", "Logical size over time"));
    write!(html, "<section class=chart><h2>{title}</h2><svg role=img aria-label=\"{title}\" viewBox='0 0 680 178'>").unwrap();
    let (left, top, width, height) = (86., 10., 580., 136.);
    for (i, label) in chart.ticks.iter().take(3).enumerate() {
        let y = top + height * i as f32 / 2.;
        write!(html,"<path d='M{left} {y}h{width}' stroke='#ccdad7'/><text x='78' y='{}' text-anchor='end'>{}</text>", y + 4., escape(label)).unwrap();
    }
    let mut previous = None;
    for &(x, y, gap, connect) in &chart.points {
        let (x, y) = (
            left + width * x.clamp(0., 1.),
            top + height * y.clamp(0., 1.),
        );
        if gap {
            write!(
                html,
                "<path d='M{} 151l3 -4 3 4 -3 4z' fill='#9a5917'/>",
                x - 3.
            )
            .unwrap();
            previous = None;
        } else {
            if connect && let Some((px, py)) = previous {
                write!(
                    html,
                    "<path d='M{px:.2} {py:.2}L{x:.2} {y:.2}' stroke='#13695f' stroke-width='2'/>"
                )
                .unwrap();
            }
            write!(
                html,
                "<circle cx='{x:.2}' cy='{y:.2}' r='3' fill='#13695f'/>"
            )
            .unwrap();
            previous = Some((x, y));
        }
    }
    write!(html,"<text x='{left}' y='174'>{}</text><text x='666' y='174' text-anchor='end'>{}</text></svg></section>",escape(&chart.first),escape(&chart.last)).unwrap();
}

fn html(doc: &Document, print: bool) -> Result<String, String> {
    let mut h = format!(
        "<!doctype html><html lang='{}'><meta charset=utf-8><meta http-equiv='Content-Security-Policy' content=\"default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\"><title>{}</title>",
        crate::presentation::Context::current().language.as_str(),
        escape(&doc.title)
    );
    h.push_str(include_str!("report.css.html"));
    write!(
        h,
        "<header>Bunny and Size</header><h1>{}</h1><p>{}</p>",
        escape(&doc.title),
        escape(&doc.scope)
    )
    .unwrap();
    write!(
        h,
        "<div class=fact><b>{}</b><span>{}</span></div>",
        escape(tr!("Report generated")),
        escape(&date_label(SystemTime::now()))
    )
    .unwrap();
    for (k, v) in &doc.facts {
        write!(
            h,
            "<div class=fact><b>{}</b><span>{}</span></div>",
            escape(k),
            escape(v)
        )
        .unwrap();
    }
    if let Some(chart) = &doc.chart {
        chart_html(chart, &mut h);
    }
    for t in &doc.sections {
        if !t.title.is_empty() {
            write!(h, "<h2>{}</h2>", escape(&t.title)).unwrap();
        }
        if !t.note.is_empty() {
            write!(h, "<p>{}</p>", escape(&t.note)).unwrap();
        }
        // Repeat column names per entry when a conventional table would force
        // narrow columns. The name remains the entry heading on each card.
        if t.headings.len() > 5 {
            for row in &t.rows {
                h.push_str("<article><h3>");
                h.push_str(&escape(row.first().map_or("", String::as_str)));
                h.push_str("</h3><dl>");
                for (heading, value) in t.headings.iter().zip(row).skip(1) {
                    write!(
                        h,
                        "<div><dt>{}</dt><dd>{}</dd></div>",
                        escape(heading),
                        escape(value)
                    )
                    .unwrap();
                }
                h.push_str("</dl></article>");
                if h.len() > MAX_HTML {
                    return Err(tr!("This report exceeds the size limit.").into());
                }
            }
            continue;
        }
        h.push_str("<table>");
        if !t.headings.is_empty() {
            h.push_str("<thead><tr>");
            for k in &t.headings {
                write!(h, "<th>{}</th>", escape(k)).unwrap();
            }
            h.push_str("</tr></thead>");
        }
        h.push_str("<tbody>");
        for row in &t.rows {
            h.push_str("<tr>");
            for col in row {
                write!(h, "<td>{}</td>", escape(col)).unwrap();
            }
            h.push_str("</tr>");
            if h.len() > MAX_HTML {
                return Err(tr!("This report exceeds the size limit.").into());
            }
        }
        h.push_str("</tbody></table>");
    }
    if print {
        h.push_str(
            "<script>addEventListener('load',()=>setTimeout(()=>window.print(),100));</script>",
        );
    }
    h.push_str("</body></html>");
    if h.len() > MAX_HTML {
        return Err(tr!("This report exceeds the size limit.").into());
    }
    Ok(h)
}

/// A Chromium-compatible browser and, when it runs in a snap or Flatpak
/// sandbox, the folder it shares with the host for the report's files.
struct Browser {
    binary: PathBuf,
    staging: Option<PathBuf>,
}

/// Explicit choice first: `BUNNY_AND_SIZE_BROWSER` names any Chromium-based
/// executable, for example a headless shell or an AppImage.
fn browser() -> Option<Browser> {
    let explicit = std::env::var_os("BUNNY_AND_SIZE_BROWSER").map(PathBuf::from);
    #[cfg(windows)]
    let paths: Vec<PathBuf> = ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .flat_map(|base| {
            [
                "Microsoft/Edge/Application/msedge.exe",
                "Google/Chrome/Application/chrome.exe",
                "Chromium/Application/chrome.exe",
            ]
            .map(|p| Path::new(&base).join(p))
        })
        .collect();
    #[cfg(target_os = "linux")]
    let paths = linux_browsers(std::env::var_os("HOME").map(PathBuf::from).as_deref());
    let binary = explicit.into_iter().chain(paths).find(|p| p.is_file())?;
    #[cfg(target_os = "linux")]
    let staging =
        std::env::var_os("HOME").and_then(|home| sandbox_staging(&binary, Path::new(&home)));
    #[cfg(windows)]
    let staging = None;
    Some(Browser { binary, staging })
}

/// Native packages first. On Ubuntu, `/usr/bin/chromium-browser` only starts
/// the Chromium snap, so the snap itself comes before it.
#[cfg(target_os = "linux")]
fn linux_browsers(home: Option<&Path>) -> Vec<PathBuf> {
    const FLATPAKS: [&str; 3] = [
        "org.chromium.Chromium",
        "com.google.Chrome",
        "com.microsoft.Edge",
    ];
    let native = [
        "/usr/bin/chromium",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/google-chrome",
        "/opt/google/chrome/chrome",
        "/usr/bin/microsoft-edge-stable",
        "/usr/bin/microsoft-edge",
        "/opt/microsoft/msedge/msedge",
        "/snap/bin/chromium",
        "/usr/bin/chromium-browser",
    ]
    .map(PathBuf::from);
    let system = FLATPAKS.map(|id| Path::new("/var/lib/flatpak/exports/bin").join(id));
    let user = home
        .into_iter()
        .flat_map(|home| FLATPAKS.map(|id| home.join(".local/share/flatpak/exports/bin").join(id)));
    native.into_iter().chain(system).chain(user).collect()
}

/// A snap or Flatpak browser cannot read the hidden working folder in `$HOME`
/// nor the host's `/tmp`. Each sandbox has a host folder of its own that both
/// sides can use: `~/snap/<name>/common` and `~/.var/app/<id>/cache`.
#[cfg(target_os = "linux")]
fn sandbox_staging(binary: &Path, home: &Path) -> Option<PathBuf> {
    let name = binary.file_name()?;
    let parent = binary.parent()?;
    if parent == Path::new("/snap/bin") {
        Some(home.join("snap").join(name).join("common"))
    } else if parent.ends_with("flatpak/exports/bin") {
        Some(home.join(".var/app").join(name).join("cache"))
    } else {
        None
    }
}

fn io_text(e: io::Error) -> String {
    e.to_string()
}

// Chromium accepts extended Windows paths for its profile/output flags, but
// opening an extended document path as a browser argument prints a blank page.
// The verified workspace is local; remove only a verbatim drive prefix.
#[cfg(windows)]
fn browser_directory(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut parts = path.components();
    if let Some(Component::Prefix(prefix)) = parts.next()
        && let Prefix::VerbatimDisk(letter) = prefix.kind()
        && parts.next() == Some(Component::RootDir)
    {
        let mut disk = PathBuf::from(format!("{}:\\", char::from(letter)));
        disk.push(parts.as_path());
        disk
    } else {
        path.to_owned()
    }
}

fn find_browser() -> Result<Browser, String> {
    browser()
        .ok_or_else(|| tr!("Install Edge, Chromium or Chrome to render local reports.").to_owned())
}

fn run_browser(binary: &Path, dir: &Path, print: bool) -> Result<(), String> {
    #[cfg(windows)]
    let dir = browser_directory(dir);
    let profile = dir.join("profile");
    if print {
        // The print preview otherwise adds the temporary file URL, including
        // the account's directory, to every page. Only seed this report's profile.
        let defaults = profile.join("Default");
        std::fs::create_dir_all(&defaults).map_err(io_text)?;
        std::fs::write(
            defaults.join("Preferences"),
            r#"{"printing":{"print_header_footer":false,"print_preview_sticky_settings":{"appState":"{\"version\":2,\"isHeaderFooterEnabled\":false}"}}}"#,
        )
        .map_err(io_text)?;
    }
    let mut profile_arg = std::ffi::OsString::from("--user-data-dir=");
    profile_arg.push(profile);
    let mut cmd = Command::new(binary);
    cmd.arg(profile_arg)
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-mode",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--disable-extensions",
            "--disable-crash-reporter",
            "--disk-cache-size=1048576",
            "--host-resolver-rules=MAP * ~NOTFOUND",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW, applies to the console only.
    }
    if print {
        cmd.arg("--new-window");
    } else {
        let mut pdf_arg = std::ffi::OsString::from("--print-to-pdf=");
        pdf_arg.push(dir.join("report.pdf"));
        cmd.args(["--headless", "--no-pdf-header-footer"])
            .arg(pdf_arg);
    }
    let mut child = cmd.arg(dir.join("report.html")).spawn().map_err(io_text)?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(io_text)? {
            return if status.success() {
                Ok(())
            } else {
                Err(tr!("Could not render the report.").into())
            };
        }
        // The visible printer picker belongs to the user. Its profile and source
        // live until that browser exits; PDF conversion has a strict deadline.
        if !print && start.elapsed() > Duration::from_secs(90) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(tr!("Could not render the report.").into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A count shown without grouping, below the exact range of an Excel number.
fn count(text: &str) -> Option<u64> {
    let plain = (1..=15).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    plain.then(|| text.parse().ok()).flatten()
}

/// Headings and rows of a section's sheet: its text columns, each followed by
/// its numeric column if it has one.
fn sheet(section: &Table) -> (Vec<&str>, Vec<Vec<Cell<'_>>>) {
    let texts = section
        .rows
        .iter()
        .map(Vec::len)
        .chain([section.headings.len()])
        .max()
        .unwrap_or(0);
    let mut columns = Vec::new();
    for text in 0..texts {
        columns.push((text, None));
        columns.extend(
            section
                .bytes
                .iter()
                .filter(|column| column.after == text)
                .map(|column| (text, Some(column))),
        );
    }
    let headings = if section.headings.is_empty() && section.bytes.is_empty() {
        Vec::new()
    } else {
        columns
            .iter()
            .map(|(text, bytes)| match bytes {
                Some(column) => column.heading.as_str(),
                None => section.headings.get(*text).map_or("", String::as_str),
            })
            .collect()
    };
    let rows = section
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            columns
                .iter()
                .map(|(text, bytes)| match bytes {
                    Some(column) => match column.values.get(index) {
                        Some(Some(n)) => Cell::Bytes(*n),
                        _ => Cell::Empty,
                    },
                    None => row.get(*text).map_or(Cell::Empty, |v| {
                        section
                            .counts
                            .contains(text)
                            .then(|| count(v))
                            .flatten()
                            .map_or(Cell::Text(v), Cell::Number)
                    }),
                })
                .collect()
        })
        .collect();
    (headings, rows)
}

/// One sheet for the summary (scope, facts), one per report section; the
/// texts are those of the report, written as text (E05, ADR 0102). Each size
/// is followed by its exact number of bytes, as a number Excel can add up.
pub(super) fn save_xlsx(doc: &Document, destination: &Path) -> std::io::Result<()> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::Builder::new()
        .prefix(".bunny-report-")
        .tempfile_in(parent)?;
    let mut book = Book::new(parent)?;
    book.table(tr!("Summary"), &[], &[32.0, 60.0])?;
    book.row(&[Cell::Text(&doc.title)])?;
    book.row(&[Cell::Text(&doc.scope)])?;
    let generated = date_label(SystemTime::now());
    book.row(&[Cell::Text(tr!("Report generated")), Cell::Text(&generated)])?;
    for (key, value) in &doc.facts {
        book.row(&[Cell::Text(key), Cell::Text(value)])?;
    }
    for (index, section) in doc.sections.iter().enumerate() {
        let name = if section.title.is_empty() {
            format!("{} {}", tr!("Section"), index + 1)
        } else {
            section.title.clone()
        };
        let (headings, rows) = sheet(section);
        let columns = rows.iter().map(Vec::len).chain([headings.len()]).max();
        let widths: Vec<f64> = (0..columns.unwrap_or(0))
            .map(|i| if i == 0 { 48.0 } else { 18.0 })
            .collect();
        book.table(&name, &headings, &widths)?;
        if !section.note.is_empty() {
            book.row(&[Cell::Text(&section.note)])?;
        }
        for row in &rows {
            book.row(row)?;
        }
    }
    book.save(stage.path())?;
    stage.as_file().sync_all()?;
    stage.persist(destination).map_err(|e| e.error)?;
    Ok(())
}

/// Written beside the destination, then renamed: never a truncated page.
fn save_html(page: &str, destination: &Path) -> Result<(), String> {
    use std::io::Write;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut stage = tempfile::Builder::new()
        .prefix(".bunny-report-")
        .tempfile_in(parent)
        .map_err(io_text)?;
    stage.write_all(page.as_bytes()).map_err(io_text)?;
    stage.as_file().sync_all().map_err(io_text)?;
    stage.persist(destination).map_err(|e| io_text(e.error))?;
    Ok(())
}

fn save_pdf(source: &Path, destination: &Path) -> Result<(), String> {
    // Prepare the complete PDF beside its destination and publish without
    // clobbering. A failed conversion or interrupted copy leaves no partial file.
    let input = std::fs::File::open(source).map_err(io_text)?;
    let length = input.metadata().map_err(io_text)?.len();
    if !(20..=MAX_PDF).contains(&length) {
        return Err(tr!("Could not render the report.").into());
    }
    let mut reader = std::io::BufReader::new(input);
    let tail_bytes = length.min(1024);
    reader
        .seek(SeekFrom::End(-(tail_bytes as i64)))
        .map_err(io_text)?;
    let mut tail = [0; 1024];
    reader
        .read_exact(&mut tail[..tail_bytes as usize])
        .map_err(io_text)?;
    if !tail[..tail_bytes as usize]
        .trim_ascii_end()
        .ends_with(b"%%EOF")
    {
        return Err(tr!("Could not render the report.").into());
    }
    reader.rewind().map_err(io_text)?;
    let mut signature = [0; 5];
    reader.read_exact(&mut signature).map_err(io_text)?;
    if &signature != b"%PDF-" {
        return Err(tr!("Could not render the report.").into());
    }
    let parent = destination
        .parent()
        .ok_or_else(|| tr!("Could not render the report.").to_owned())?;
    let mut out = tempfile::NamedTempFile::new_in(parent).map_err(io_text)?;
    out.write_all(&signature).map_err(io_text)?;
    let n = io::copy(&mut reader.take(MAX_PDF), &mut out).map_err(io_text)?;
    if n + 5 != length {
        return Err(tr!("Could not render the report.").into());
    }
    out.as_file().sync_all().map_err(io_text)?;
    out.persist_noclobber(destination)
        .map_err(|e| io_text(e.error))?;
    Ok(())
}

pub(super) fn error(message: String) {
    rfd::MessageDialog::new()
        .set_title("Bunny and Size")
        .set_description(message)
        .set_level(rfd::MessageLevel::Error)
        .show();
}

pub(super) fn output(doc: Document, mode: Output, dialog: rfd::FileDialog) {
    let print = mode == Output::Print;
    if RUNNING.swap(true, Ordering::AcqRel) {
        error(tr!("Close the current report window before starting another report.").into());
        return;
    }
    let context = crate::presentation::Context::current();
    let result = std::thread::Builder::new()
        .name("bunny-local-report".into())
        .spawn(move || {
            struct Running;
            impl Drop for Running {
                fn drop(&mut self) {
                    RUNNING.store(false, Ordering::Release);
                }
            }
            let _running = Running;
            let _presentation = context.enter();
            let process = || -> Result<(), String> {
                if mode == Output::Xlsx {
                    let Some(path) = dialog
                        .set_title(tr_in!("ui", "Export Excel…"))
                        .set_file_name("Bunny-and-Size.xlsx")
                        .add_filter(tr!("Excel workbook"), &["xlsx"])
                        .save_file()
                    else {
                        return Ok(());
                    };
                    return save_xlsx(&doc, &path).map_err(io_text);
                }
                if mode == Output::Html {
                    // E05: the same self-contained page, saved as is; no
                    // browser is needed and nothing is fetched when it opens.
                    let Some(path) = dialog
                        .set_title(tr_in!("ui", "Export HTML…"))
                        .set_file_name("Bunny-and-Size.html")
                        .add_filter("HTML", &["html", "htm"])
                        .save_file()
                    else {
                        return Ok(());
                    };
                    return save_html(&html(&doc, false)?, &path);
                }
                let destination = if print {
                    None
                } else {
                    let Some(path) = dialog
                        .set_title(tr_in!("ui", "Export PDF…"))
                        .set_file_name("Bunny-and-Size.pdf")
                        .add_filter("PDF", &["pdf"])
                        .save_file()
                    else {
                        return Ok(());
                    };
                    Some(path)
                };
                let browser = find_browser()?;
                let dir = match &browser.staging {
                    // Private to the account (0700) and removed on drop.
                    Some(staging) => std::fs::create_dir_all(staging)
                        .and_then(|()| {
                            tempfile::Builder::new()
                                .prefix("bunny-report-")
                                .tempdir_in(staging)
                        })
                        .map_err(io_text)?,
                    None => service::work_location()
                        .and_then(|location| location.temporary("bunny-report-"))
                        .map_err(|error| error.to_string())?,
                };
                std::fs::write(dir.path().join("report.html"), html(&doc, print)?)
                    .map_err(io_text)?;
                run_browser(&browser.binary, dir.path(), print)?;
                if let Some(path) = destination {
                    save_pdf(&dir.path().join("report.pdf"), &path)?;
                }
                Ok(())
            };
            if let Err(message) = process() {
                error(message)
            }
        });
    if let Err(e) = result {
        RUNNING.store(false, Ordering::Release);
        error(e.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_export_is_the_self_contained_report_saved_atomically() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("report.html");
        let page = html(&example(), false).unwrap();
        assert!(!page.contains("<script"), "no print script in the saved page");
        assert!(!page.contains("src=") && !page.contains("<link"), "nothing fetched");
        save_html(&page, &path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), page);
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
        assert_eq!(Output::from_ui(2), Output::Html);
        assert_eq!(Output::from_ui(3), Output::Xlsx);
        let book = t.path().join("report.xlsx");
        save_xlsx(&example(), &book).unwrap();
        assert_eq!(&std::fs::read(&book).unwrap()[..2], b"PK");
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 2, "no stage left");
        assert_eq!(Output::from_ui(1), Output::Print);
        assert_eq!(Output::from_ui(0), Output::Pdf);
    }
    fn example() -> Document {
        Document {
            title: "Évolution du stockage".into(),
            scope: "Studio Orion / <Export> & Rushes".into(),
            facts: vec![
                (
                    "Variation sur la période".into(),
                    "2026-11-01 → 2026-11-23\n+49 Go (+49 000 000 000 octets)".into(),
                ),
                (
                    "Dernier intervalle".into(),
                    "2026-11-17 → 2026-11-23\n+12 Go (+12 000 000 000 octets)".into(),
                ),
            ],
            chart: Some(Chart {
                points: vec![
                    (0., 0.6, false, false),
                    (0.15, 0.5, false, true),
                    (0.3, 1., true, false),
                    (0.75, 0.2, false, false),
                    (1., 0.05, false, true),
                ],
                ticks: vec!["90 Go".into(), "45 Go".into(), "0 octet".into()],
                first: "2026-11-01".into(),
                last: "2026-11-23".into(),
            }),
            sections: vec![Table {
                title: "Variation par dossier".into(),
                note: "Dernier intervalle".into(),
                headings: vec![],
                bytes: vec![],
                counts: vec![],
                rows: vec![
                    vec!["Rushes".into(), "+12 Go".into()],
                    vec!["Montages".into(), "+1 Go".into()],
                    vec!["Exports".into(), "−1 Go".into()],
                ],
            }],
        }
    }

    /// 0.6.0 acceptance, B10: the sizes were text only, impossible to add up,
    /// and the report time had nine decimals.
    #[test]
    fn excel_sheets_follow_each_size_with_its_number_of_bytes() {
        crate::test_gate::hold();
        let _scope = crate::presentation::Context {
            language: crate::locale::Language::English,
            generation: 0,
        }
        .enter();
        let table = Table {
            title: "Folder".into(),
            note: String::new(),
            headings: ["Name", "Logical size", "Type", "Recursive files"].map(Into::into).into(),
            rows: vec![
                vec!["a".into(), "1.5 KiB".into(), "7".into(), "19644".into()],
                vec!["b".into(), "\u{2014}".into(), "Folder".into(), "\u{2265} 12".into()],
                vec!["c".into(), "\u{2014}".into(), "Folder".into(), "\u{2014}".into()],
            ],
            bytes: vec![ByteColumn::new(1, "Logical size", vec![Some(1_536), None])],
            counts: vec![3],
        };
        let (headings, rows) = sheet(&table);
        assert_eq!(
            headings,
            ["Name", "Logical size", "Logical size (bytes)", "Type", "Recursive files"]
        );
        assert_eq!(rows[0][1], Cell::Text("1.5 KiB"));
        assert_eq!(rows[0][2], Cell::Bytes(1_536));
        assert_eq!(rows[1][2], Cell::Empty, "an unknown size is not zero");
        assert_eq!(rows[1][3], Cell::Text("Folder"));
        assert_eq!(rows[0][3], Cell::Text("7"), "only the count columns");
        assert_eq!(rows[0][4], Cell::Number(19_644));
        assert_eq!(rows[1][4], Cell::Text("\u{2265} 12"), "a bound is not a value");
        assert_eq!(rows[2][4], Cell::Text("\u{2014}"));
        // Variations keep their sign; the page shown in a browser is unchanged.
        let changes = history_table(
            "Changes",
            "",
            [("+1.0 KiB", "1024"), ("\u{2212}2.0 KiB", "-2048")]
                .into_iter()
                .map(|(value, bytes)| crate::HistoryRow {
                    value: value.into(),
                    bytes: bytes.into(),
                    ..Default::default()
                }),
        );
        let (_, rows) = sheet(&changes);
        assert_eq!(rows[0][4], Cell::Bytes(1_024));
        assert_eq!(rows[1][4], Cell::Bytes(-2_048));
        let mut doc = example();
        doc.sections = vec![table];
        assert!(!html(&doc, false).unwrap().contains("(bytes)"));
        let instant = std::time::UNIX_EPOCH + Duration::from_nanos(1_500_000_000);
        assert_eq!(
            date_label(instant),
            format!("{} {}", date(1), crate::date_label::zone_label(1))
        );
    }

    #[test]
    fn report_escapes_paths_and_preserves_chart_breaks_and_signed_values() {
        crate::test_gate::hold();
        let mut doc = example();
        doc.scope.push_str("\n</p><script>window.close()</script>");
        let h = html(&doc, false).unwrap();
        assert!(h.contains("&lt;/p&gt;&lt;script&gt;") && !h.contains("<script>"));
        assert_eq!(h.matches("stroke-width='2'").count(), 2);
        assert!(h.contains("−1 Go") && h.contains("+49 Go") && h.contains("Évolution"));
        assert!(html(&doc, true).unwrap().contains("window.print()"));
        doc.scope = "a".repeat(MAX_HTML);
        assert!(html(&doc, false).is_err());
    }

    #[test]
    fn wide_folder_pages_keep_visible_labels_and_values_readable_per_entry() {
        crate::test_gate::hold();
        let row = DetailRow {
            name: "Été".into(),
            windows_attributes: "A".into(),
            iso_size: "2048".into(),
            live_author: "Agnès".into(),
            live_ntfs_external: "4096".into(),
            subtree_accessed: "2026-11-23".into(),
            ..Default::default()
        };
        let visible = [0, 1, 3, 12, 19, 20, 23, 26];
        let cells = detail_cells(&row);
        let mut doc = example();
        doc.sections = vec![Table {
            title: "Dossier".into(),
            note: "Suite".into(),
            bytes: vec![],
            counts: vec![],
            headings: visible
                .iter()
                .map(|&i| crate::display_preferences::COLUMN_IDS[i].to_owned())
                .collect(),
            rows: vec![visible.iter().map(|&i| cells[i].to_owned()).collect()],
        }];
        let h = html(&doc, false).unwrap();
        assert!(h.contains("<article><h3>Été</h3>"));
        assert!(h.contains("<dt>windows_attributes</dt><dd>A</dd>"));
        assert!(h.contains("<dt>subtree_accessed</dt><dd>2026-11-23</dd>"));
        assert!(h.contains("Agnès") && h.contains("<dd>4096</dd>"));
        assert!(!h.contains("ntfs_compression"));
    }

    #[test]
    fn report_preserves_unknown_and_partial_sizes_and_existing_output() {
        crate::test_gate::hold();
        assert_ne!(
            observed(Some(0), 1, true, Units::Binary),
            observed(Some(0), 0, false, Units::Binary)
        );
        assert!(observed(Some(12), 0, true, Units::Binary).starts_with('≥'));
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("generated.pdf");
        std::fs::write(&src, b"%PDF-1.7\n...abcde\n%%EOF").unwrap();
        let dest = dir.path().join("out.pdf");
        std::fs::write(&dest, b"preserve").unwrap();
        assert!(save_pdf(&src, &dest).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"preserve");
        let incomplete = dir.path().join("incomplete.pdf");
        std::fs::write(&src, b"%PDF-1.7\ntruncated object content").unwrap();
        assert!(save_pdf(&src, &incomplete).is_err());
        assert!(!incomplete.exists());
    }

    /// Ubuntu 0.6 acceptance, U7: Ubuntu ships Chromium as a snap, and its
    /// `/usr/bin/chromium-browser` only starts that snap.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_browsers_include_sandboxed_chromium_and_share_a_host_folder() {
        crate::test_gate::hold();
        let home = Path::new("/home/me");
        let paths = linux_browsers(Some(home));
        let at = |p: &str| paths.iter().position(|x| x == Path::new(p)).unwrap();
        assert!(at("/usr/bin/chromium") < at("/snap/bin/chromium"));
        assert!(at("/snap/bin/chromium") < at("/usr/bin/chromium-browser"));
        at("/var/lib/flatpak/exports/bin/org.chromium.Chromium");
        at("/home/me/.local/share/flatpak/exports/bin/com.google.Chrome");
        assert_eq!(
            sandbox_staging(Path::new("/snap/bin/chromium"), home).unwrap(),
            Path::new("/home/me/snap/chromium/common")
        );
        assert_eq!(
            sandbox_staging(
                Path::new("/var/lib/flatpak/exports/bin/org.chromium.Chromium"),
                home
            )
            .unwrap(),
            Path::new("/home/me/.var/app/org.chromium.Chromium/cache")
        );
        assert_eq!(sandbox_staging(Path::new("/usr/bin/chromium"), home), None);
        assert!(!linux_browsers(None).iter().any(|p| p.starts_with("/home")));
    }

    #[test]
    #[ignore = "native local browser, PDF and optional external rendering tools"]
    fn native_report_pdf() {
        crate::test_gate::hold();
        let work = tempfile::tempdir().unwrap();
        std::fs::write(
            work.path().join("report.html"),
            html(&example(), false).unwrap(),
        )
        .unwrap();
        let browser = find_browser().unwrap();
        run_browser(
            &browser.binary,
            &std::fs::canonicalize(work.path()).unwrap(),
            false,
        )
        .unwrap();
        let output = std::env::var_os("BUNNY_REPORT_TEST_PDF")
            .map(PathBuf::from)
            .unwrap_or_else(|| work.path().join("export.pdf"));
        save_pdf(&work.path().join("report.pdf"), &output).unwrap();
        assert!(std::fs::metadata(output).unwrap().len() > 1024);
    }
}
