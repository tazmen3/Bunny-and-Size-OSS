//! E11 (ADR 0101) : analyses et exports planifiés par le planificateur natif.
//!
//! `run` enchaîne les commandes existantes en sous-processus du même binaire ;
//! `install` et `remove` préparent la tâche système et ne l'appliquent qu'avec
//! `--apply`.
use clap::{Args, Subcommand, ValueEnum};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Code de sortie quand une exécution du même nom est déjà en cours.
const BUSY: u8 = 75;
const SCHEMA: &str = "schedule_schema";
/// Première ligne des fichiers d'unité écrits par Bunny and Size.
const UNIT_MARK: &str = "# Bunny and Size : tâche planifiée (ADR 0101)";

#[derive(Args)]
pub(crate) struct Arguments {
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Une exécution : mesure, statistiques, export et comparaison.
    Run(RunArguments),
    /// Préparer la tâche système ; rien n'est modifié sans --apply.
    Install(InstallArguments),
    /// Retirer la tâche système ; rien n'est modifié sans --apply.
    Remove {
        #[arg(long)]
        name: String,
        /// Appliquer réellement ; sinon, afficher seulement le plan.
        #[arg(long)]
        apply: bool,
    },
}

#[derive(Args, Clone)]
struct RunArguments {
    /// Dossier mesuré, en lecture seule.
    root: PathBuf,
    /// Nom de la tâche : lettres, chiffres, tiret et soulignement (40 au plus).
    #[arg(long)]
    name: String,
    /// Dossier des statistiques, exports, comparaisons et du journal.
    #[arg(long)]
    output_dir: PathBuf,
    /// Recherche enregistrée de l'Atelier à exporter à chaque exécution.
    #[arg(long)]
    template: Option<String>,
    /// Fichier des recherches enregistrées ; par défaut celui du profil.
    #[arg(long, requires = "template")]
    templates_file: Option<PathBuf>,
    /// Comparer avec la mesure de l'exécution réussie précédente.
    #[arg(long)]
    compare: bool,
    /// Dossier des mesures enregistrées ; par défaut celui du profil.
    #[arg(long)]
    directory: Option<PathBuf>,
    /// Durée de conservation de chaque mesure, en jours.
    #[arg(long, default_value_t = 30)]
    days: u32,
    /// Disque de travail de chaque étape (requête, comparaison), en octets ;
    /// les regroupements en reçoivent le quart.
    #[arg(long, default_value_t = 1024 * 1024 * 1024)]
    work_disk_bytes: u64,
}

#[derive(Args)]
struct InstallArguments {
    #[arg(long, value_enum)]
    every: Every,
    /// Heure locale HH:MM (minute seule pour hourly).
    #[arg(long, default_value = "03:00")]
    at: String,
    /// Jour de la semaine pour weekly.
    #[arg(long, value_enum, default_value = "mon")]
    weekday: Weekday,
    /// Appliquer réellement ; sinon, afficher seulement le plan.
    #[arg(long)]
    apply: bool,
    #[command(flatten)]
    run: RunArguments,
}

#[derive(Clone, Copy, ValueEnum, Debug, PartialEq, Eq)]
enum Every {
    Hourly,
    Daily,
    Weekly,
}

#[derive(Clone, Copy, ValueEnum, Debug, PartialEq, Eq)]
enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}
impl Weekday {
    fn systemd(self) -> &'static str {
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][self as usize]
    }
    fn task_scheduler(self) -> &'static str {
        [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ][self as usize]
    }
}

pub(crate) fn schedule(a: Arguments) -> Result<u8> {
    match a.operation {
        Operation::Run(run_arguments) => run(run_arguments),
        Operation::Install(install_arguments) => install(install_arguments),
        Operation::Remove { name, apply } => remove(&name, apply),
    }
}

fn check_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if valid {
        Ok(())
    } else {
        Err("nom de tâche invalide : lettres, chiffres, '-' et '_' seulement, 40 au plus".into())
    }
}

/// `20261216T081500Z` : triable, sans caractère interdit sous Windows.
fn stamp(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let rest = unix % 86_400;
    // Days to civil date (Howard Hinnant's algorithm), proleptic Gregorian.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A step of the run: the same binary, its stdout kept when asked.
fn step(arguments: &[std::ffi::OsString], capture: bool) -> Result<(i32, Vec<u8>)> {
    let output = Command::new(std::env::current_exe()?)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::inherit())
        .output()?;
    Ok((output.status.code().unwrap_or(1), output.stdout))
}

fn os(values: &[&dyn AsRef<std::ffi::OsStr>]) -> Vec<std::ffi::OsString> {
    values.iter().map(|v| v.as_ref().to_owned()).collect()
}

/// A path printed by `cache measure` as `NativePath`: usable only when it was
/// valid Unicode (no raw units).
fn printed_path(value: &serde_json::Value) -> Option<PathBuf> {
    if value.get("raw").is_some_and(|raw| !raw.is_null()) {
        return None;
    }
    value.get("display")?.as_str().map(PathBuf::from)
}

fn run(a: RunArguments) -> Result<u8> {
    check_name(&a.name)?;
    fs::create_dir_all(&a.output_dir)?;
    let output_dir = fs::canonicalize(&a.output_dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(output_dir.join(format!(".bunny-schedule-{}.lock", a.name)))?;
    if lock.try_lock().is_err() {
        eprintln!(
            "Bunny and Size : une exécution « {} » est déjà en cours.",
            a.name
        );
        return Ok(BUSY);
    }
    let started = unix_now();
    let prefix = format!("{}-{}", a.name, stamp(started));
    let mut files = Vec::new();
    let mut record = serde_json::json!({
        SCHEMA: 1, "record": "run", "name": a.name,
        "started_unix": started, "root": sortsize_core::NativePath::from(a.root.as_path()),
    });
    let result = run_steps(&a, &output_dir, &prefix, &mut files, &mut record);
    let (status, code) = match &result {
        Ok(()) => ("ok", 0u8),
        Err((_, code)) => ("failed", *code),
    };
    record["status"] = status.into();
    record["finished_unix"] = unix_now().into();
    record["files"] = files
        .iter()
        .map(|f: &PathBuf| serde_json::to_value(sortsize_core::NativePath::from(f.as_path())))
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into();
    if let Err((failed, _)) = &result {
        record["failed_step"] = (*failed).into();
    }
    let line = serde_json::to_string(&record)?;
    let mut journal = OpenOptions::new()
        .create(true)
        .append(true)
        .open(output_dir.join(format!("{}-runs.jsonl", a.name)))?;
    writeln!(journal, "{line}")?;
    println!("{line}");
    drop(lock);
    Ok(code)
}

/// `Err((étape, code))` : the first step that failed and its exit code.
fn run_steps(
    a: &RunArguments,
    output_dir: &Path,
    prefix: &str,
    files: &mut Vec<PathBuf>,
    record: &mut serde_json::Value,
) -> std::result::Result<(), (&'static str, u8)> {
    let code = |c: i32| u8::try_from(c).ok().filter(|c| *c != 0).unwrap_or(1);
    let fail = |name: &'static str| {
        move |error: Box<dyn std::error::Error>| {
            eprintln!("Bunny and Size : étape {name} : {error}");
            (name, 1u8)
        }
    };
    let temporary = tempfile::Builder::new()
        .prefix(".bunny-schedule-tmp-")
        .tempdir_in(output_dir)
        .map_err(|e| fail("preparation")(e.into()))?;
    // 1. Measure.
    let mut measure = os(&[
        &"cache",
        &"measure",
        &a.root,
        &"--days",
        &a.days.to_string(),
    ]);
    if let Some(directory) = &a.directory {
        measure.extend(os(&[&"--directory", directory]));
    }
    let (status, stdout) = step(&measure, true).map_err(fail("measure"))?;
    if status != 0 {
        return Err(("measure", code(status)));
    }
    let descriptor: serde_json::Value = String::from_utf8_lossy(&stdout)
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str(l).ok())
        .ok_or_else(|| fail("measure")("mesure sans descripteur".into()))?;
    let store = printed_path(&descriptor["store"])
        .ok_or_else(|| fail("measure")("chemin de mesure non Unicode".into()))?;
    let root = printed_path(&descriptor["root"]).unwrap_or_else(|| a.root.clone());
    record["store"] = descriptor["store"].clone();
    record["measured_unix"] = descriptor["measured_unix"].clone();
    record["coverage"] = descriptor["coverage"].clone();
    let inventory = |operation: &str| {
        os(&[
            &"inventory",
            &store,
            &"--root",
            &root,
            &"--operation",
            &operation,
            &"--temporary-directory",
            &temporary.path(),
            &"--query-disk-bytes",
            &a.work_disk_bytes.to_string(),
            &"--groups-disk-bytes",
            &(a.work_disk_bytes / 4).max(1).to_string(),
        ])
    };
    // 2. Statistics.
    let (status, stdout) = step(&inventory("statistics"), true).map_err(fail("statistics"))?;
    if status != 0 {
        return Err(("statistics", code(status)));
    }
    let statistics = output_dir.join(format!("{prefix}-statistics.json"));
    write_new(&statistics, &stdout).map_err(fail("statistics"))?;
    files.push(statistics);
    // 3. Export of a saved search.
    if let Some(template) = &a.template {
        let export = output_dir.join(format!("{prefix}-export.jsonl"));
        let mut arguments = inventory("export");
        arguments.extend(os(&[&"--template", template, &"--output", &export]));
        if let Some(file) = &a.templates_file {
            arguments.extend(os(&[&"--templates-file", file]));
        }
        let (status, _) = step(&arguments, false).map_err(fail("export"))?;
        if status != 0 {
            return Err(("export", code(status)));
        }
        files.push(export);
    }
    // 4. Comparison with the previous successful run.
    let state = output_dir.join(format!(".bunny-schedule-{}.json", a.name));
    if a.compare {
        let previous = fs::read(&state)
            .ok()
            .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
            .and_then(|v| printed_path(&v["store"]))
            .filter(|p| p.exists());
        match previous {
            Some(old) => {
                let diff = output_dir.join(format!("{prefix}-diff.jsonl"));
                let arguments = os(&[
                    &"diff",
                    &old,
                    &store,
                    &"--temporary-directory",
                    &temporary.path(),
                    &"--output",
                    &diff,
                    &"--disk-bytes",
                    &a.work_disk_bytes.to_string(),
                ]);
                let (status, _) = step(&arguments, false).map_err(fail("compare"))?;
                if status != 0 {
                    return Err(("compare", code(status)));
                }
                files.push(diff);
            }
            None => record["compare"] = "no_previous_measure".into(),
        }
    }
    // The reference of the next comparison moves only after a full success.
    let next = serde_json::json!({SCHEMA: 1, "record": "state", "store": descriptor["store"]});
    write_replace(&state, serde_json::to_string(&next).unwrap().as_bytes())
        .map_err(fail("state"))?;
    Ok(())
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn write_replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    stage.write_all(bytes)?;
    stage.as_file().sync_all()?;
    stage.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Absolute, Unicode arguments of `schedule run` for the system task.
fn run_command_line(a: &RunArguments) -> Result<Vec<String>> {
    let absolute = |p: &Path| -> Result<String> {
        let p = std::path::absolute(p)?;
        p.to_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("chemin non Unicode refusé : {}", p.display()).into())
    };
    let exe = absolute(&std::env::current_exe()?)?;
    let mut line = vec![
        exe,
        "schedule".into(),
        "run".into(),
        absolute(&a.root)?,
        "--name".into(),
        a.name.clone(),
        "--output-dir".into(),
        absolute(&a.output_dir)?,
        "--days".into(),
        a.days.to_string(),
        "--work-disk-bytes".into(),
        a.work_disk_bytes.to_string(),
    ];
    if let Some(t) = &a.template {
        line.extend(["--template".into(), t.clone()]);
    }
    if let Some(f) = &a.templates_file {
        line.extend(["--templates-file".into(), absolute(f)?]);
    }
    if a.compare {
        line.push("--compare".into());
    }
    if let Some(d) = &a.directory {
        line.extend(["--directory".into(), absolute(d)?]);
    }
    Ok(line)
}

fn parse_at(at: &str, every: Every) -> Result<(u8, u8)> {
    let bad = || format!("heure invalide : « {at} », attendu HH:MM");
    let (h, m) = at.split_once(':').ok_or_else(bad)?;
    let (h, m): (u8, u8) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
    // For hourly, only the minute is used.
    let _ = every;
    if h > 23 || m > 59 {
        return Err(bad().into());
    }
    Ok((h, m))
}

/// One systemd ExecStart word: quoted, with `\`, `"`, `%` and `$` escaped.
fn systemd_word(word: &str) -> String {
    let mut out = String::from("\"");
    for c in word.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn systemd_units(
    name: &str,
    line: &[String],
    every: Every,
    at: (u8, u8),
    weekday: Weekday,
) -> (String, String) {
    let exec = line
        .iter()
        .map(|w| systemd_word(w))
        .collect::<Vec<_>>()
        .join(" ");
    let service = format!(
        "{UNIT_MARK}\n[Unit]\nDescription=Bunny and Size : {name}\n\n[Service]\nType=oneshot\nExecStart={exec}\nNice=10\nIOSchedulingClass=idle\n"
    );
    let calendar = match every {
        Every::Hourly => format!("*-*-* *:{:02}:00", at.1),
        Every::Daily => format!("*-*-* {:02}:{:02}:00", at.0, at.1),
        Every::Weekly => format!("{} *-*-* {:02}:{:02}:00", weekday.systemd(), at.0, at.1),
    };
    let timer = format!(
        "{UNIT_MARK}\n[Unit]\nDescription=Bunny and Size : {name}\n\n[Timer]\nOnCalendar={calendar}\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n"
    );
    (service, timer)
}

/// One Windows command-line argument (CommandLineToArgvW rules).
fn windows_word(word: &str) -> String {
    if !word.is_empty() && !word.contains([' ', '\t', '"']) {
        return word.to_owned();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in word.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            c => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// Program and argument string of the Windows task action.
fn windows_action(line: &[String]) -> (String, String) {
    let arguments = line[1..]
        .iter()
        .map(|w| windows_word(w))
        .collect::<Vec<_>>()
        .join(" ");
    (line[0].clone(), arguments)
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Task Scheduler definition, registered by `schtasks /Create /XML`: unlike
/// `/TR` (261 characters at most, sometimes cut silently), the command and
/// its arguments are separate fields without that limit. `date` is the first
/// day (`YYYY-MM-DD`); times are local, like `schtasks /ST`.
fn task_xml(
    name: &str,
    line: &[String],
    every: Every,
    at: (u8, u8),
    weekday: Weekday,
    date: &str,
) -> String {
    let (hour, minute) = match every {
        Every::Hourly => (0, at.1),
        _ => at,
    };
    let start = format!("<StartBoundary>{date}T{hour:02}:{minute:02}:00</StartBoundary>");
    let trigger = match every {
        Every::Hourly => format!(
            "<TimeTrigger><Repetition><Interval>PT1H</Interval><StopAtDurationEnd>false</StopAtDurationEnd></Repetition>{start}<Enabled>true</Enabled></TimeTrigger>"
        ),
        Every::Daily => format!(
            "<CalendarTrigger>{start}<Enabled>true</Enabled><ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay></CalendarTrigger>"
        ),
        Every::Weekly => format!(
            "<CalendarTrigger>{start}<Enabled>true</Enabled><ScheduleByWeek><WeeksInterval>1</WeeksInterval><DaysOfWeek><{0} /></DaysOfWeek></ScheduleByWeek></CalendarTrigger>",
            weekday.task_scheduler()
        ),
    };
    let (command, arguments) = windows_action(line);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
  <RegistrationInfo><Description>{description}</Description></RegistrationInfo>\r\n\
  <Triggers>{trigger}</Triggers>\r\n\
  <Principals><Principal id=\"Author\"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>\r\n\
  <Settings>\r\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\r\n\
    <DisallowStartIfOnBatteries>true</DisallowStartIfOnBatteries>\r\n\
    <StopIfGoingOnBatteries>true</StopIfGoingOnBatteries>\r\n\
    <StartWhenAvailable>true</StartWhenAvailable>\r\n\
    <ExecutionTimeLimit>PT72H</ExecutionTimeLimit>\r\n\
    <Priority>7</Priority>\r\n\
    <Enabled>true</Enabled>\r\n\
  </Settings>\r\n\
  <Actions Context=\"Author\"><Exec><Command>{command}</Command><Arguments>{arguments}</Arguments></Exec></Actions>\r\n\
</Task>\r\n",
        description = xml_escape(&format!("Bunny and Size : {name} (ADR 0101)")),
        command = xml_escape(&command),
        arguments = xml_escape(&arguments),
    )
}

/// UTF-16 LE with a byte order mark, as declared in the XML.
fn utf16_file(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend(unit.to_le_bytes());
    }
    bytes
}

fn unit_directory() -> Result<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|c| c.join("systemd").join("user"))
        .ok_or_else(|| "dossier de configuration utilisateur inconnu".into())
}

fn system(program: &str, args: &[String]) -> Result<()> {
    let status = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} {} a échoué ({status})", args.join(" ")).into())
    }
}

fn system_output(program: &str, args: &[String]) -> Result<Vec<u8>> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!("{program} {} a échoué ({})", args.join(" "), output.status).into())
    }
}

/// Text of the first `<tag>…</tag>` of the task XML, entities decoded.
fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    Some(
        xml[start..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// ASCII outline of a command line. `schtasks /Query /XML` writes in the
/// console code page: characters outside ASCII may come back changed or as
/// `?`, but never as other ASCII characters, and quotes may move between
/// `<Command>` and `<Arguments>`. A truncation removes the (ASCII) options
/// at the end of the line, so it always shows in this outline.
fn ascii_outline(line: &str) -> String {
    line.chars()
        .filter(|c| c.is_ascii() && *c != '?' && *c != '"')
        .collect::<String>()
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the task registered by `schtasks /Create` runs `tr` unchanged:
/// schtasks may silently cut `/TR` below its documented 261 characters.
fn stored_action_matches(xml: &str, tr: &str) -> bool {
    let Some(command) = xml_text(xml, "Command") else {
        return false;
    };
    let arguments = xml_text(xml, "Arguments").unwrap_or_default();
    ascii_outline(&format!("{command} {arguments}")) == ascii_outline(tr)
}

fn command_words(args: &[String]) -> Vec<String> {
    std::iter::once("schtasks".to_owned())
        .chain(args.iter().cloned())
        .collect()
}

fn print(value: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn install(a: InstallArguments) -> Result<u8> {
    check_name(&a.run.name)?;
    let at = parse_at(&a.at, a.every)?;
    let line = run_command_line(&a.run)?;
    let name = &a.run.name;
    if cfg!(target_os = "linux") {
        let (service, timer) = systemd_units(name, &line, a.every, at, a.weekday);
        let directory = unit_directory()?;
        let unit = format!("bunny-and-size-{name}");
        let service_path = directory.join(format!("{unit}.service"));
        let timer_path = directory.join(format!("{unit}.timer"));
        let commands = [
            vec!["--user".to_owned(), "daemon-reload".into()],
            vec![
                "--user".into(),
                "enable".into(),
                "--now".into(),
                format!("{unit}.timer"),
            ],
        ];
        print(&serde_json::json!({
            SCHEMA: 1, "record": "install_plan", "system": "systemd-user", "applied": a.apply,
            "files": [
                {"path": service_path.to_string_lossy(), "content": service},
                {"path": timer_path.to_string_lossy(), "content": timer},
            ],
            "commands": commands.iter().map(|c| format!("systemctl {}", c.join(" "))).collect::<Vec<_>>(),
        }))?;
        if a.apply {
            fs::create_dir_all(&directory)?;
            write_new(&service_path, service.as_bytes())?;
            if let Err(error) = write_new(&timer_path, timer.as_bytes()) {
                let _ = fs::remove_file(&service_path);
                return Err(error);
            }
            for command in &commands {
                system("systemctl", command)?;
            }
        }
        Ok(0)
    } else if cfg!(windows) {
        let date = stamp(unix_now());
        let date = format!("{}-{}-{}", &date[..4], &date[4..6], &date[6..8]);
        let xml = task_xml(name, &line, a.every, at, a.weekday, &date);
        let task = format!("Bunny and Size\\{name}");
        let create = |file: &str| -> Vec<String> {
            vec![
                "/Create".to_owned(),
                "/TN".into(),
                task.clone(),
                "/XML".into(),
                file.to_owned(),
            ]
        };
        print(&serde_json::json!({
            SCHEMA: 1, "record": "install_plan", "system": "windows-task-scheduler",
            "applied": a.apply, "command": command_words(&create("<task_xml>")),
            "task_xml": xml,
        }))?;
        if a.apply {
            // Closed before schtasks reads it (Windows refuses a file held
            // open), deleted when dropped, whatever schtasks did with it.
            let file = tempfile::Builder::new()
                .prefix("bunny-schedule-")
                .suffix(".xml")
                .tempfile()?
                .into_temp_path();
            fs::write(&file, utf16_file(&xml))?;
            let path = file
                .to_str()
                .ok_or("dossier temporaire non Unicode")?
                .to_owned();
            let created = system("schtasks", &create(&path));
            drop(file);
            created?;
            let (command, arguments) = windows_action(&line);
            let expected = format!("{} {arguments}", windows_word(&command));
            let query = [
                "/Query".to_owned(),
                "/TN".into(),
                task.clone(),
                "/XML".into(),
            ];
            let stored = system_output("schtasks", &query)
                .map(|xml| stored_action_matches(&String::from_utf8_lossy(&xml), &expected));
            if !matches!(stored, Ok(true)) {
                let delete = ["/Delete".to_owned(), "/TN".into(), task, "/F".into()];
                let removed = system("schtasks", &delete).is_ok();
                let reason = match stored {
                    Ok(_) => "schtasks a enregistré une commande différente".to_owned(),
                    Err(error) => format!("vérification de la tâche impossible : {error}"),
                };
                let after = if removed {
                    "tâche retirée"
                } else {
                    "la retirer avec « schedule remove --apply »"
                };
                return Err(format!("{reason} ; {after}").into());
            }
        }
        Ok(0)
    } else {
        Err("planification non prise en charge sur ce système (ADR 0101)".into())
    }
}

fn remove(name: &str, apply: bool) -> Result<u8> {
    check_name(name)?;
    if cfg!(target_os = "linux") {
        let directory = unit_directory()?;
        let unit = format!("bunny-and-size-{name}");
        let paths = [
            directory.join(format!("{unit}.timer")),
            directory.join(format!("{unit}.service")),
        ];
        // Only files that carry our header are ever removed.
        let ours: Vec<&PathBuf> = paths
            .iter()
            .filter(|p| fs::read_to_string(p).is_ok_and(|text| text.starts_with(UNIT_MARK)))
            .collect();
        let commands = [
            vec![
                "--user".to_owned(),
                "disable".into(),
                "--now".into(),
                format!("{unit}.timer"),
            ],
            vec!["--user".into(), "daemon-reload".into()],
        ];
        print(&serde_json::json!({
            SCHEMA: 1, "record": "remove_plan", "system": "systemd-user", "applied": apply,
            "files": ours.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
            "commands": commands.iter().map(|c| format!("systemctl {}", c.join(" "))).collect::<Vec<_>>(),
        }))?;
        if ours.is_empty() {
            return Err(format!("aucune tâche « {name} » de Bunny and Size").into());
        }
        if apply {
            let _ = system("systemctl", &commands[0]);
            for path in ours {
                fs::remove_file(path)?;
            }
            system("systemctl", &commands[1])?;
        }
        Ok(0)
    } else if cfg!(windows) {
        let args = vec![
            "/Delete".to_owned(),
            "/TN".into(),
            format!("Bunny and Size\\{name}"),
            "/F".into(),
        ];
        print(&serde_json::json!({
            SCHEMA: 1, "record": "remove_plan", "system": "windows-task-scheduler", "applied": apply,
            "command": command_words(&args),
        }))?;
        if apply {
            system("schtasks", &args)?;
        }
        Ok(0)
    } else {
        Err("planification non prise en charge sur ce système (ADR 0101)".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stamps_and_hours_are_checked() {
        assert!(check_name("home-weekly_1").is_ok());
        for bad in ["", "a b", "a/b", "../x", &"x".repeat(41)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert_eq!(stamp(0), "19700101T000000Z");
        assert_eq!(stamp(1_797_405_300), "20261216T071500Z");
        assert_eq!(stamp(951_782_400), "20000229T000000Z");
        assert_eq!(parse_at("03:05", Every::Daily).unwrap(), (3, 5));
        assert!(parse_at("24:00", Every::Daily).is_err());
        assert!(parse_at("3h", Every::Daily).is_err());
    }

    #[test]
    fn systemd_units_quote_every_word_and_catch_up_missed_runs() {
        let line = vec![
            "/opt/b&s/bunny-and-size-cli".to_owned(),
            "schedule".into(),
            "run".into(),
            "/home/me/My \"Docs\" 100%".into(),
            "--name".into(),
            "docs".into(),
        ];
        let (service, timer) = systemd_units("docs", &line, Every::Weekly, (3, 15), Weekday::Sun);
        assert!(service.starts_with(UNIT_MARK));
        assert!(service.contains(
            "ExecStart=\"/opt/b&s/bunny-and-size-cli\" \"schedule\" \"run\" \"/home/me/My \\\"Docs\\\" 100%%\" \"--name\" \"docs\"\n"
        ));
        assert!(service.contains("Type=oneshot\n"));
        assert!(timer.contains("OnCalendar=Sun *-*-* 03:15:00\n"));
        assert!(timer.contains("Persistent=true\n"));
        let (_, hourly) = systemd_units("docs", &line, Every::Hourly, (0, 7), Weekday::Mon);
        assert!(hourly.contains("OnCalendar=*-*-* *:07:00\n"));
    }

    #[test]
    fn task_xml_quotes_arguments_escapes_text_and_has_no_line_limit() {
        let line = vec![
            "C:\\Program Files\\B&S\\bunny-and-size-cli.exe".to_owned(),
            "schedule".into(),
            "run".into(),
            "D:\\My Data\\".into(),
            "--name".into(),
            "data".into(),
        ];
        let (command, arguments) = windows_action(&line);
        assert_eq!(command, line[0]);
        assert_eq!(arguments, "schedule run \"D:\\My Data\\\\\" --name data");
        assert_eq!(windows_word("a b\\"), "\"a b\\\\\"");
        assert_eq!(windows_word("say \"hi\""), "\"say \\\"hi\\\"\"");

        let xml = task_xml(
            "data",
            &line,
            Every::Daily,
            (2, 30),
            Weekday::Mon,
            "2026-12-17",
        );
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-16\"?>"));
        assert!(
            xml.contains("<Command>C:\\Program Files\\B&amp;S\\bunny-and-size-cli.exe</Command>")
        );
        assert!(xml.contains(
            "<Arguments>schedule run &quot;D:\\My Data\\\\&quot; --name data</Arguments>"
        ));
        assert!(xml.contains("<StartBoundary>2026-12-17T02:30:00</StartBoundary>"));
        assert!(xml.contains("<ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay>"));
        assert!(xml.contains("<StartWhenAvailable>true</StartWhenAvailable>"));
        // What the task stores is what was asked, read back as schtasks does.
        assert!(stored_action_matches(
            &xml,
            &format!("{} {arguments}", windows_word(&command))
        ));

        let weekly = task_xml(
            "data",
            &line,
            Every::Weekly,
            (3, 15),
            Weekday::Sun,
            "2026-12-17",
        );
        assert!(weekly.contains(
            "<ScheduleByWeek><WeeksInterval>1</WeeksInterval><DaysOfWeek><Sunday /></DaysOfWeek></ScheduleByWeek>"
        ));
        let hourly = task_xml(
            "data",
            &line,
            Every::Hourly,
            (0, 7),
            Weekday::Mon,
            "2026-12-17",
        );
        assert!(hourly.contains("<Interval>PT1H</Interval>"));
        assert!(hourly.contains("<StartBoundary>2026-12-17T00:07:00</StartBoundary>"));

        // No 261-character limit: the arguments are a field of their own.
        let mut long = line.clone();
        long.push("C:\\".to_owned() + &"x".repeat(300));
        assert!(
            task_xml(
                "data",
                &long,
                Every::Daily,
                (2, 30),
                Weekday::Mon,
                "2026-12-17"
            )
            .contains(&"x".repeat(300))
        );

        let bytes = utf16_file("<a/>");
        assert_eq!(bytes, [0xFF, 0xFE, b'<', 0, b'a', 0, b'/', 0, b'>', 0]);
    }

    #[test]
    fn stored_schtasks_action_must_be_the_requested_line() {
        let tr =
            "\"C:\\Program Files\\B&S\\cli.exe\" schedule run D:\\Données --name data --compare";
        let xml = |command: &str, arguments: &str| {
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n<Task>\r\n  <Actions Context=\"Author\">\r\n    <Exec>\r\n      <Command>{command}</Command>\r\n      <Arguments>{arguments}</Arguments>\r\n    </Exec>\r\n  </Actions>\r\n</Task>\r\n"
            )
        };
        let same = xml(
            "\"C:\\Program Files\\B&amp;S\\cli.exe\"",
            "schedule run D:\\Données --name data --compare",
        );
        assert!(stored_action_matches(&same, tr));
        // Console code page: accented letters lost, quotes dropped.
        let cp850 = xml(
            "C:\\Program Files\\B&amp;S\\cli.exe",
            "schedule run D:\\Donn\u{FFFD}es --name data --compare",
        );
        assert!(stored_action_matches(&cp850, tr));
        // Seen on Windows 11: 260 characters accepted, 253 stored.
        let cut = xml(
            "\"C:\\Program Files\\B&amp;S\\cli.exe\"",
            "schedule run D:\\Données --name data --",
        );
        assert!(!stored_action_matches(&cut, tr));
        assert!(!stored_action_matches("<Task></Task>", tr));
    }
}
