//! Sessions other apps own (STEP4-SPEC §6): Hermes CLI sessions, T3 Code
//! threads and Pi coding agent sessions. Every reader runs on the
//! background refresh, opens its store read-only, selects ids, titles,
//! timestamps, counts and native ids only (never message text or request
//! payloads), and degrades per source: a missing store is `Absent`, an
//! unknown schema is `SchemaDrift` with no rows, an open failure is `Error`.

use super::{ExternalRef, RuntimeRecord, Signal, SignalState, Source, open_read_only};
use super::{optional_table_columns, session_title_slug};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Sessions older than this are not listed (Hermes CLI, Pi).
pub const SOURCE_WINDOW_SECS: f64 = 14.0 * 86_400.0;
/// At most this many Hermes CLI rows across every profile, newest first:
/// 37 profiles of 50 rows each would flood the Sessions list.
pub const CLI_ROW_CAP: usize = 30;
/// At most this many Pi rows.
pub const PI_ROW_CAP: usize = 30;
/// A Hermes CLI session active this recently is probably still open in
/// another terminal; Enter asks before resuming it.
pub const ELSEWHERE_SECS: f64 = 600.0;
/// A Pi session file written this recently is probably still open.
pub const PI_ELSEWHERE_SECS: f64 = 60.0;
/// A Hermes CLI session started this close to an unlinked AGK Hermes
/// runtime in the same profile and folder is that runtime (the launch race
/// `link_hermes_sessions` resolves a little later).
pub const LAUNCH_RACE_SECS: f64 = 30.0;
/// While T3 writes (its WAL changes on every streamed token), the threads
/// are queried again at most this often.
pub const T3_REQUERY: Duration = Duration::from_secs(2);
/// Only the first line of a Pi session file is read, and at most this much.
pub const PI_HEADER_MAX: usize = 4096;
/// The newest Pi session files looked at.
pub const PI_FILES_MAX: usize = 50;

/// How one source read went, for Settings › Health.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    /// Not installed here: no store, or no binary.
    #[default]
    Absent,
    Ok,
    /// The store exists but its tables are not the ones AGK knows.
    SchemaDrift,
    /// The store exists and could not be read.
    Error,
}

/// One source's state and row count.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceHealth {
    /// `t3`, `cli`, `chat` or `pi`.
    pub name: String,
    pub state: SourceState,
    pub rows: usize,
}

impl SourceHealth {
    pub fn new(name: &str, state: SourceState, rows: usize) -> Self {
        Self {
            name: name.into(),
            state,
            rows,
        }
    }

    /// `t3 4`, `pi absent`, `t3 schema?`, `cli error`.
    pub fn word(&self) -> String {
        match self.state {
            SourceState::Absent => format!("{} absent", self.name),
            SourceState::Ok => format!("{} {}", self.name, self.rows),
            SourceState::SchemaDrift => format!("{} schema?", self.name),
            SourceState::Error => format!("{} error", self.name),
        }
    }
}

/// The last eight alphanumerics of an id, lowercase: a stable name suffix.
pub fn id_suffix(id: &str) -> String {
    let tail = id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<Vec<_>>();
    tail[tail.len().saturating_sub(8)..]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase()
}

/// `base` cut to 80 characters, with `-2`, `-3`… until no row has it.
pub fn unique_name(base: &str, names: &mut HashSet<String>) -> String {
    let mut name = base.chars().take(80).collect::<String>();
    let mut discriminator = 2;
    while names.contains(&name) {
        let tail = format!("-{discriminator}");
        let keep = 80usize.saturating_sub(tail.len());
        name = format!("{}{}", base.chars().take(keep).collect::<String>(), tail);
        discriminator += 1;
    }
    names.insert(name.clone());
    name
}

/// A read-only row: not managed, not live, no RMUX session of its own.
#[allow(clippy::too_many_arguments)]
pub fn store_record(
    id: String,
    name: String,
    kind: &str,
    environment: &str,
    cwd: String,
    status: &str,
    (created_at, last_activity): (f64, f64),
    native_session: Option<String>,
    hermes_profile: Option<String>,
    source: Source,
    external: Option<ExternalRef>,
) -> RuntimeRecord {
    RuntimeRecord {
        id,
        rmux_session: name.clone(),
        name,
        title: None,
        kind: kind.into(),
        environment: environment.into(),
        client: None,
        project: None,
        mission: None,
        native_session,
        hermes_profile,
        cwd,
        status: status.into(),
        created_at,
        last_activity,
        tokens: 0,
        model_usage: Vec::new(),
        managed: false,
        live: false,
        archived_at: None,
        signal: None,
        seen_at: None,
        signal_stamp: None,
        source,
        external,
    }
}

pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

// ------------------------------------------------------------ Hermes CLI

/// One Hermes session started from a terminal outside AGK.
#[derive(Clone, Debug, PartialEq)]
pub struct CliRow {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub started_at: f64,
    pub last_activity: f64,
    pub ended: bool,
}

/// The CLI select for one Hermes `sessions` table, or `None` when the
/// table lacks the columns it needs. `cli`, `local` and `tui` sessions with
/// messages, not archived or hidden; `oneshot` (scripted runs) and ACP
/// (editor and T3 sessions) are left out; compression parents too.
pub fn cli_sql(columns: &HashSet<String>) -> Option<String> {
    if !["id", "source", "started_at"]
        .iter()
        .all(|column| columns.contains(*column))
    {
        return None;
    }
    let expression = |column: &str, fallback: &str| {
        if columns.contains(column) {
            format!("COALESCE({column},{fallback})")
        } else {
            fallback.to_owned()
        }
    };
    let mut clauses = vec!["LOWER(COALESCE(source,'')) IN ('cli','local','tui')".to_owned()];
    if columns.contains("created_source") {
        clauses.push("LOWER(COALESCE(created_source,'')) NOT IN ('acp','oneshot')".into());
    }
    if columns.contains("archived") {
        clauses.push("COALESCE(archived,0)=0".into());
    }
    if columns.contains("hidden") {
        clauses.push("COALESCE(hidden,0)=0".into());
    }
    if columns.contains("message_count") {
        clauses.push("COALESCE(message_count,0)>0".into());
    }
    if columns.contains("end_reason") {
        clauses.push("COALESCE(end_reason,'') NOT IN ('compression','compressed')".into());
    }
    let last_activity = expression("last_activity_at", "started_at");
    let ended = if columns.contains("ended_at") {
        "ended_at IS NOT NULL"
    } else {
        "0"
    };
    Some(format!(
        "SELECT id,{},{},started_at,{last_activity},{ended} FROM sessions \
         WHERE {} ORDER BY {last_activity} DESC LIMIT 50",
        expression("title", "''"),
        expression("cwd", "''"),
        clauses.join(" AND "),
    ))
}

/// Runs `cli_sql` on an open Hermes store.
pub fn read_cli_rows(
    connection: &rusqlite::Connection,
    columns: &HashSet<String>,
) -> Result<Vec<CliRow>> {
    let Some(sql) = cli_sql(columns) else {
        return Ok(Vec::new());
    };
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map([], |row| {
        Ok(CliRow {
            id: row.get(0)?,
            title: row.get(1)?,
            cwd: row.get(2)?,
            started_at: row.get(3)?,
            last_activity: row.get(4)?,
            ended: row.get::<_, i64>(5)? != 0,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// True when an unlinked AGK Hermes runtime of the same profile and folder
/// started within `LAUNCH_RACE_SECS` of `row`: the row is that runtime.
pub fn launch_race(row: &CliRow, profile: Option<&str>, runtimes: &[RuntimeRecord]) -> bool {
    runtimes.iter().any(|runtime| {
        runtime.source == Source::Agk
            && runtime.native_session.is_none()
            && matches!(runtime.kind.as_str(), "hermes" | "openrouter" | "unlock")
            && runtime.hermes_profile.as_deref() == profile
            && (row.cwd.is_empty() || runtime.cwd == row.cwd)
            && (runtime.created_at - row.started_at).abs() <= LAUNCH_RACE_SECS
    })
}

/// The status word of a CLI row: `elsewhere` while probably open in
/// another terminal, else `exited` (Enter resumes it).
pub fn cli_status(row: &CliRow, now: f64) -> (&'static str, bool) {
    let elsewhere = !row.ended && now - row.last_activity < ELSEWHERE_SECS;
    (if elsewhere { "elsewhere" } else { "exited" }, elsewhere)
}

// -------------------------------------------------------------------- T3

/// One user-visible T3 thread: ids, title, timestamps, counts and native
/// ids. Never a message, a request payload or a URL.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct T3Row {
    pub thread_id: String,
    pub title: String,
    pub provider: String,
    pub created_at: f64,
    pub updated_at: f64,
    pub cwd: String,
    pub project: String,
    pub run_status: Option<String>,
    pub approvals: u32,
    pub inputs: u32,
    pub oldest_pending: Option<f64>,
    /// (driver, native id) of each provider thread, for the dedupe.
    pub natives: Vec<(String, String)>,
}

/// One read of T3's store.
#[derive(Clone, Debug, PartialEq)]
pub enum T3Read {
    Absent,
    Rows(Vec<T3Row>),
    SchemaDrift,
    Error(String),
}

/// Which optional parts of T3's schema are there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct T3Schema {
    pub payload: bool,
    pub default_provider: bool,
    pub projects: bool,
    pub runs: bool,
    pub requests: bool,
    pub provider_threads: bool,
    pub provider_driver: bool,
}

const T3_THREADS: &str = "orchestration_v2_projection_threads";
const T3_REQUIRED: &[&str] = &[
    "thread_id",
    "project_id",
    "title",
    "created_at",
    "updated_at",
    "archived_at",
    "deleted_at",
];

fn iso_seconds(column: &str) -> String {
    format!("COALESCE((julianday({column})-2440587.5)*86400.0,0.0)")
}

/// The thread select. Columns come only from the threads, projects, runs
/// (status), runtime requests (kind, status, created_at: counts, never the
/// payload) and provider threads (native ref ids).
pub fn t3_threads_sql(schema: &T3Schema) -> String {
    let provider = if schema.default_provider {
        "COALESCE(t.default_provider,'')"
    } else {
        "''"
    };
    let (cwd, project, join) = match (schema.payload, schema.projects) {
        (true, true) => (
            "COALESCE(json_extract(t.payload_json,'$.worktreePath'),p.workspace_root,'')",
            "COALESCE(p.title,'')",
            " LEFT JOIN projection_projects p ON p.project_id=t.project_id",
        ),
        (false, true) => (
            "COALESCE(p.workspace_root,'')",
            "COALESCE(p.title,'')",
            " LEFT JOIN projection_projects p ON p.project_id=t.project_id",
        ),
        (true, false) => (
            "COALESCE(json_extract(t.payload_json,'$.worktreePath'),'')",
            "''",
            "",
        ),
        (false, false) => ("''", "''", ""),
    };
    let run = if schema.runs {
        "(SELECT r.status FROM orchestration_v2_projection_runs r \
          WHERE r.thread_id=t.thread_id ORDER BY r.ordinal DESC LIMIT 1)"
            .to_owned()
    } else {
        "NULL".to_owned()
    };
    let (approvals, inputs, oldest) = if schema.requests {
        let pending = "FROM orchestration_v2_projection_runtime_requests q \
                       WHERE q.thread_id=t.thread_id AND q.status='pending'";
        (
            format!("(SELECT count(*) {pending} AND q.kind<>'user_input')"),
            format!("(SELECT count(*) {pending} AND q.kind='user_input')"),
            format!("(SELECT min({}) {pending})", iso_seconds("q.created_at")),
        )
    } else {
        ("0".into(), "0".into(), "NULL".into())
    };
    let natives = if schema.provider_threads {
        let driver = if schema.provider_driver {
            "COALESCE(pt.driver,json_extract(pt.payload_json,'$.nativeThreadRef.driver'),'')"
        } else {
            "COALESCE(json_extract(pt.payload_json,'$.nativeThreadRef.driver'),'')"
        };
        format!(
            "(SELECT group_concat({driver}||char(31)||\
             json_extract(pt.payload_json,'$.nativeThreadRef.nativeId'),char(30)) \
             FROM orchestration_v2_projection_provider_threads pt \
             WHERE pt.thread_id=t.thread_id \
             AND json_extract(pt.payload_json,'$.nativeThreadRef.nativeId') IS NOT NULL)"
        )
    } else {
        "NULL".to_owned()
    };
    format!(
        "SELECT t.thread_id,COALESCE(t.title,''),{provider},{},{},{cwd},{project},\
         {run},{approvals},{inputs},{oldest},{natives} \
         FROM {T3_THREADS} t{join} \
         WHERE t.deleted_at IS NULL AND t.archived_at IS NULL \
         AND t.thread_id NOT LIKE 'thread:subagent:%' \
         AND COALESCE(t.title,'') NOT LIKE 'system:%' \
         ORDER BY t.updated_at DESC LIMIT 200",
        iso_seconds("t.created_at"),
        iso_seconds("t.updated_at"),
    )
}

fn has(columns: &Option<HashSet<String>>, wanted: &[&str]) -> bool {
    columns
        .as_ref()
        .is_some_and(|columns| wanted.iter().all(|column| columns.contains(*column)))
}

/// Reads T3's threads. The connection is closed before returning, so the
/// WAL is never pinned between refreshes.
pub fn read_t3_threads(database: &Path) -> T3Read {
    match read_t3_inner(database) {
        Ok(read) => read,
        Err(error) => T3Read::Error(format!("{error:#}")),
    }
}

fn read_t3_inner(database: &Path) -> Result<T3Read> {
    let Some(connection) = open_read_only(database)? else {
        return Ok(T3Read::Absent);
    };
    let threads = optional_table_columns(&connection, T3_THREADS)?;
    let Some(thread_columns) = threads else {
        return Ok(T3Read::SchemaDrift);
    };
    if !T3_REQUIRED
        .iter()
        .all(|column| thread_columns.contains(*column))
    {
        return Ok(T3Read::SchemaDrift);
    }
    let projects = optional_table_columns(&connection, "projection_projects")?;
    let runs = optional_table_columns(&connection, "orchestration_v2_projection_runs")?;
    let requests =
        optional_table_columns(&connection, "orchestration_v2_projection_runtime_requests")?;
    let provider_threads =
        optional_table_columns(&connection, "orchestration_v2_projection_provider_threads")?;
    let schema = T3Schema {
        payload: thread_columns.contains("payload_json"),
        default_provider: thread_columns.contains("default_provider"),
        projects: has(&projects, &["project_id", "title", "workspace_root"]),
        runs: has(&runs, &["thread_id", "ordinal", "status"]),
        requests: has(&requests, &["thread_id", "kind", "status", "created_at"]),
        provider_threads: has(&provider_threads, &["thread_id", "payload_json"]),
        provider_driver: has(&provider_threads, &["driver"]),
    };
    let mut statement = connection.prepare(&t3_threads_sql(&schema))?;
    let rows = statement.query_map([], |row| {
        let natives = row
            .get::<_, Option<String>>(11)?
            .unwrap_or_default()
            .split('\u{1e}')
            .filter_map(|pair| {
                let (driver, id) = pair.split_once('\u{1f}')?;
                (!id.trim().is_empty()).then(|| (driver.to_owned(), id.to_owned()))
            })
            .collect();
        Ok(T3Row {
            thread_id: row.get(0)?,
            title: row.get(1)?,
            provider: row.get(2)?,
            created_at: row.get(3)?,
            updated_at: row.get(4)?,
            cwd: row.get(5)?,
            project: row.get(6)?,
            run_status: row.get(7)?,
            approvals: row.get::<_, i64>(8)?.clamp(0, i64::from(u32::MAX)) as u32,
            inputs: row.get::<_, i64>(9)?.clamp(0, i64::from(u32::MAX)) as u32,
            oldest_pending: row.get(10)?,
            natives,
        })
    })?;
    Ok(T3Read::Rows(rows.collect::<rusqlite::Result<Vec<_>>>()?))
}

/// The AGK kind of a T3 thread, from its provider thread's driver, else
/// its default provider: T3 rows carry the underlying provider's tag.
pub fn t3_kind(row: &T3Row) -> &'static str {
    let driver = row
        .natives
        .last()
        .map(|(driver, _)| driver.as_str())
        .unwrap_or_default();
    let provider = row.provider.to_ascii_lowercase();
    if provider == "hermes-unlock" {
        return "unlock";
    }
    for word in [driver.to_ascii_lowercase(), provider] {
        if word.starts_with("claude") {
            return "claude";
        }
        if word.starts_with("codex") {
            return "codex";
        }
        if word.starts_with("hermes") || word == "acpregistry" {
            return "hermes";
        }
        if word.starts_with("opencode") {
            return "opencode";
        }
    }
    "agent"
}

/// A plain state word for the row classifier.
pub fn t3_status(row: &T3Row) -> &'static str {
    match row.run_status.as_deref() {
        Some("running" | "starting" | "queued") => "running",
        Some("failed") => "failed",
        _ => "idle",
    }
}

/// The row of one T3 thread. `native_session` stays `None`, which blocks
/// every resume path: Enter opens the thread in T3 instead.
pub fn t3_record(row: &T3Row, environment: &str, names: &mut HashSet<String>) -> RuntimeRecord {
    let slug = session_title_slug(&row.title, "t3");
    let name = unique_name(
        &format!("{environment}-t3-{slug}-{}", id_suffix(&row.thread_id)),
        names,
    );
    let status = t3_status(row);
    let mut record = store_record(
        format!("t3:{}", row.thread_id),
        name,
        t3_kind(row),
        environment,
        row.cwd.clone(),
        status,
        (row.created_at, row.updated_at.max(row.created_at)),
        None,
        None,
        Source::T3,
        Some(ExternalRef {
            external_id: row.thread_id.clone(),
            elsewhere: status == "running",
            pending_approvals: row.approvals,
            pending_inputs: row.inputs,
            also_in: None,
        }),
    );
    let title = row.title.trim();
    if !title.is_empty() {
        record.title = Some(cut(title, 60));
    }
    if !row.project.trim().is_empty() {
        record.project = Some(row.project.trim().to_owned());
    }
    // A pending approval or input is T3's own authoritative state: the
    // documented exception that lets a T3 row show ◆ (STEP4-SPEC §2.4).
    if row.approvals + row.inputs > 0 {
        record.signal = Some(Signal {
            state: SignalState::Waiting,
            reason: if row.approvals > 0 {
                "approval".into()
            } else {
                "input".into()
            },
            at: row.oldest_pending.unwrap_or(row.updated_at),
            source: "t3".into(),
        });
    }
    record
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head = text.chars().take(max - 1).collect::<String>();
    format!("{}…", head.trim_end())
}

/// Where T3 serves its threads: `T3S_URL` from `t3s.env`, else the local
/// server. Built inside the open job only, never stored or shown.
pub fn t3_open_url(env_file: &Path, environment_id_file: &Path, thread_id: &str) -> String {
    let env_text = fs::read_to_string(env_file).unwrap_or_default();
    let value = |key: &str| {
        env_text.lines().find_map(|line| {
            let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
            let (name, value) = line.split_once('=')?;
            (name.trim() == key).then(|| {
                value
                    .trim()
                    .trim_matches(|character| character == '"' || character == '\'')
                    .to_owned()
            })
        })
    };
    let base = value("T3S_URL")
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| {
            let port = value("T3CODE_PORT")
                .filter(|port| port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty())
                .unwrap_or_else(|| "3773".into());
            format!("http://127.0.0.1:{port}")
        });
    let mut url = base.trim_end_matches('/').to_owned();
    let environment = fs::read_to_string(environment_id_file).unwrap_or_default();
    let environment = environment.trim();
    if !environment.is_empty() {
        url.push('/');
        url.push_str(&percent_encode(environment));
    }
    url.push('/');
    url.push_str(&percent_encode(thread_id));
    url
}

/// RFC 3986 unreserved characters kept, everything else `%XX`.
pub fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// -------------------------------------------------------------------- Pi

/// The first line of a Pi session file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiHeader {
    pub id: String,
    pub cwd: String,
}

/// Reads the header line only (at most `PI_HEADER_MAX` bytes). `None` when
/// it is not a Pi session header; message lines are never read.
pub fn read_pi_header(path: &Path) -> Option<PiHeader> {
    let mut file = fs::File::open(path).ok()?;
    let mut buffer = vec![0_u8; PI_HEADER_MAX];
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(_) => return None,
        }
        if buffer[..filled].contains(&b'\n') {
            break;
        }
    }
    let head = &buffer[..filled];
    let line = match head.iter().position(|byte| *byte == b'\n') {
        Some(end) => &head[..end],
        // A header longer than the cap is not one AGK knows.
        None if filled == PI_HEADER_MAX => return None,
        None => head,
    };
    let value = serde_json::from_slice::<serde_json::Value>(line).ok()?;
    if value["type"].as_str() != Some("session") {
        return None;
    }
    Some(PiHeader {
        id: value["id"].as_str()?.to_owned(),
        cwd: value["cwd"].as_str().unwrap_or_default().to_owned(),
    })
}

/// A Pi session file and its modification time.
#[derive(Clone, Debug, PartialEq)]
pub struct PiFile {
    pub path: PathBuf,
    pub modified: f64,
    pub len: u64,
}

/// The newest `PI_FILES_MAX` `.jsonl` files under `sessions/<folder>/`
/// written within the window. Only `stat` calls.
pub fn pi_session_files(sessions: &Path, now: f64) -> Vec<PiFile> {
    let mut files = Vec::new();
    let Ok(folders) = fs::read_dir(sessions) else {
        return files;
    };
    for folder in folders.filter_map(Result::ok) {
        if !folder.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(folder.path()) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path
                .extension()
                .is_none_or(|extension| extension != "jsonl")
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0.0, |elapsed| elapsed.as_secs_f64());
            if now - modified > SOURCE_WINDOW_SECS {
                continue;
            }
            files.push(PiFile {
                path,
                modified,
                len: meta.len(),
            });
        }
    }
    files.sort_by(|left, right| right.modified.total_cmp(&left.modified));
    files.truncate(PI_FILES_MAX);
    files
}

/// Parsed headers keyed by (path, length, mtime): a file is read again only
/// once it changes.
pub type PiCache = HashMap<PathBuf, (u64, u64, Option<PiHeader>)>;

/// The Pi rows and the source's health.
pub fn pi_records(
    sessions: &Path,
    present: bool,
    environment: &str,
    names: &mut HashSet<String>,
    cache: &mut PiCache,
    now: f64,
) -> (Vec<RuntimeRecord>, SourceHealth) {
    if !present {
        cache.clear();
        return (Vec::new(), SourceHealth::new("pi", SourceState::Absent, 0));
    }
    let files = pi_session_files(sessions, now);
    cache.retain(|path, _| files.iter().any(|file| &file.path == path));
    let mut records = Vec::new();
    let mut drift = 0;
    for file in &files {
        let stamp = (file.len, file.modified.to_bits());
        let header = match cache.get(&file.path) {
            Some((len, modified, header)) if (*len, *modified) == stamp => header.clone(),
            _ => {
                let header = read_pi_header(&file.path);
                cache.insert(file.path.clone(), (stamp.0, stamp.1, header.clone()));
                header
            }
        };
        let Some(header) = header else {
            drift += 1;
            continue;
        };
        if records.len() >= PI_ROW_CAP {
            break;
        }
        let folder = Path::new(&header.cwd)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let slug = session_title_slug(&folder, "pi");
        let name = unique_name(
            &format!("{environment}-pi-{slug}-{}", id_suffix(&header.id)),
            names,
        );
        let elsewhere = now - file.modified < PI_ELSEWHERE_SECS;
        let path = file.path.to_string_lossy().into_owned();
        records.push(store_record(
            format!("pi:{}", header.id),
            name,
            "pi",
            environment,
            header.cwd.clone(),
            if elsewhere { "elsewhere" } else { "exited" },
            (file.modified, file.modified),
            Some(path.clone()),
            None,
            Source::Pi,
            Some(ExternalRef {
                external_id: path,
                elsewhere,
                ..ExternalRef::default()
            }),
        ));
    }
    let state = if drift > 0 && records.is_empty() {
        SourceState::SchemaDrift
    } else {
        SourceState::Ok
    };
    let rows = records.len();
    (records, SourceHealth::new("pi", state, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn t3_sql_never_selects_payloads_or_messages() {
        let full = T3Schema {
            payload: true,
            default_provider: true,
            projects: true,
            runs: true,
            requests: true,
            provider_threads: true,
            provider_driver: true,
        };
        for schema in [full, T3Schema::default()] {
            let sql = t3_threads_sql(&schema).to_ascii_lowercase();
            for banned in ["q.payload_json", "message", "turn_item", "r.payload_json"] {
                assert!(!sql.contains(banned), "{banned} in {sql}");
            }
            // Payloads are only read through json_extract of named keys.
            assert_eq!(
                sql.matches("payload_json").count(),
                sql.matches("json_extract(").count(),
                "{sql}"
            );
            assert!(!sql.contains("select *"), "{sql}");
        }
        let sql = t3_threads_sql(&full);
        assert!(sql.contains("$.worktreePath") && sql.contains("$.nativeThreadRef.nativeId"));
        assert!(!sql.contains("SELECT t.payload_json"));
    }

    #[test]
    fn t3_kind_follows_the_underlying_provider() {
        let row = |provider: &str, driver: Option<&str>| T3Row {
            provider: provider.into(),
            natives: driver
                .map(|driver| vec![(driver.to_owned(), "n".to_owned())])
                .unwrap_or_default(),
            ..T3Row::default()
        };
        assert_eq!(t3_kind(&row("claudeAgent", None)), "claude");
        assert_eq!(t3_kind(&row("claude-cc7", None)), "claude");
        assert_eq!(t3_kind(&row("codex", Some("codex"))), "codex");
        assert_eq!(t3_kind(&row("", Some("acpRegistry"))), "hermes");
        assert_eq!(
            t3_kind(&row("hermes-unlock", Some("acpRegistry"))),
            "unlock"
        );
        assert_eq!(t3_kind(&row("mystery", None)), "agent");
    }

    #[test]
    fn t3_url_is_built_from_the_env_file_and_encoded() {
        let home = tempfile::tempdir().unwrap();
        let env = home.path().join("t3s.env");
        let id = home.path().join("environment-id");
        assert_eq!(
            t3_open_url(&env, &id, "mcp:abc"),
            "http://127.0.0.1:3773/mcp%3Aabc"
        );
        fs::write(&env, "# t3\nexport T3S_URL=\"https://t3.example.test/\"\n").unwrap();
        fs::write(&id, "env-1\n").unwrap();
        assert_eq!(
            t3_open_url(&env, &id, "mcp:abc"),
            "https://t3.example.test/env-1/mcp%3Aabc"
        );
    }

    #[test]
    fn cli_sql_needs_its_columns_and_excludes_scripted_and_acp_runs() {
        assert_eq!(cli_sql(&columns(&["id", "source"])), None);
        let sql = cli_sql(&columns(&[
            "id",
            "source",
            "started_at",
            "created_source",
            "message_count",
            "ended_at",
        ]))
        .unwrap();
        assert!(sql.contains("IN ('cli','local','tui')"), "{sql}");
        assert!(sql.contains("NOT IN ('acp','oneshot')"), "{sql}");
        assert!(sql.contains("message_count"), "{sql}");
        assert!(sql.contains("ended_at IS NOT NULL"), "{sql}");
    }

    #[test]
    fn pi_header_is_read_alone_and_bounded() {
        let home = tempfile::tempdir().unwrap();
        let good = home.path().join("good.jsonl");
        fs::write(
            &good,
            "{\"type\":\"session\",\"version\":3,\"id\":\"u-1\",\"cwd\":\"/w/proj\"}\n\
             {\"type\":\"message\",\"text\":\"SENTINEL\"}\n",
        )
        .unwrap();
        assert_eq!(
            read_pi_header(&good),
            Some(PiHeader {
                id: "u-1".into(),
                cwd: "/w/proj".into()
            })
        );
        let long = home.path().join("long.jsonl");
        fs::write(&long, "x".repeat(PI_HEADER_MAX + 10)).unwrap();
        assert_eq!(read_pi_header(&long), None);
        let other = home.path().join("other.jsonl");
        fs::write(&other, "{\"type\":\"message\"}\n").unwrap();
        assert_eq!(read_pi_header(&other), None);
    }

    #[test]
    fn source_words_for_health() {
        assert_eq!(SourceHealth::new("t3", SourceState::Ok, 4).word(), "t3 4");
        assert_eq!(
            SourceHealth::new("pi", SourceState::Absent, 0).word(),
            "pi absent"
        );
        assert_eq!(
            SourceHealth::new("t3", SourceState::SchemaDrift, 0).word(),
            "t3 schema?"
        );
    }

    #[test]
    fn suffixes_and_unique_names() {
        assert_eq!(id_suffix("thread:abc-123-DEF-45"), "123def45");
        let mut names = HashSet::from(["x-t3-a-1".to_owned()]);
        assert_eq!(unique_name("x-t3-a-1", &mut names), "x-t3-a-1-2");
    }
}
