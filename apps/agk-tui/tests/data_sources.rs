//! Step 4b sources (STEP4-SPEC §6): T3 threads, Hermes CLI sessions and Pi,
//! each from a temp-home fixture. Nothing here reads a real user store.

// Most of the registry is exercised by data_registry.rs.
#[allow(dead_code)]
#[path = "../src/data.rs"]
mod data;

use data::sources::SourceState;
use data::{RegistryClient, RegistryPaths, Source};
use rusqlite::{Connection, params};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

fn paths(temp: &TempDir) -> RegistryPaths {
    RegistryPaths::for_home(
        temp.path(),
        temp.path().join("catalog"),
        temp.path().join("os-registry"),
    )
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn iso(seconds: f64) -> String {
    chrono::DateTime::from_timestamp(seconds as i64, 0)
        .unwrap()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn parent(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
}

fn health(snapshot: &data::RegistrySnapshot, name: &str) -> (SourceState, usize) {
    let source = snapshot
        .sources
        .iter()
        .find(|source| source.name == name)
        .unwrap_or_else(|| panic!("{name} in {:?}", snapshot.sources));
    (source.state, source.rows)
}

/// T3's v2 projection tables, with the columns T3 0.1.13 has.
fn t3_db(path: &Path) -> Connection {
    parent(path);
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE orchestration_v2_projection_threads (
                thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT,
                default_provider TEXT, runtime_mode TEXT, interaction_mode TEXT,
                active_provider_thread_id TEXT, created_at TEXT, updated_at TEXT,
                archived_at TEXT, deleted_at TEXT, payload_json TEXT,
                provider_instance_id TEXT);
             CREATE TABLE projection_projects (
                project_id TEXT PRIMARY KEY, title TEXT, workspace_root TEXT,
                deleted_at TEXT, archived_at TEXT);
             CREATE TABLE orchestration_v2_projection_runs (
                run_id TEXT PRIMARY KEY, thread_id TEXT, ordinal INTEGER,
                status TEXT, payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_runtime_requests (
                runtime_request_id TEXT PRIMARY KEY, thread_id TEXT, kind TEXT,
                status TEXT, created_at TEXT, resolved_at TEXT, payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_provider_threads (
                provider_thread_id TEXT PRIMARY KEY, thread_id TEXT, driver TEXT,
                payload_json TEXT);
             CREATE TABLE messages (thread_id TEXT, text TEXT);",
        )
        .unwrap();
    connection
}

fn add_thread(
    connection: &Connection,
    id: &str,
    title: &str,
    provider: &str,
    updated: f64,
    archived: bool,
) {
    connection
        .execute(
            "INSERT INTO orchestration_v2_projection_threads(
                thread_id,project_id,title,default_provider,created_at,updated_at,
                archived_at,deleted_at,payload_json)
             VALUES (?1,'p1',?2,?3,?4,?5,?6,NULL,'{\"creationSource\":\"web\"}')",
            params![
                id,
                title,
                provider,
                iso(updated - 60.0),
                iso(updated),
                archived.then(|| iso(updated))
            ],
        )
        .unwrap();
}

fn add_native(connection: &Connection, thread: &str, driver: &str, native: &str) {
    connection
        .execute(
            "INSERT INTO orchestration_v2_projection_provider_threads(
                provider_thread_id,thread_id,driver,payload_json)
             VALUES (?1,?2,?3,json_object('nativeThreadRef',
                json_object('driver',?3,'nativeId',?4)))",
            params![format!("pt-{thread}-{native}"), thread, driver, native],
        )
        .unwrap();
}

const SECRET: &str = "SECRET-PAYLOAD-sk-test-123";

fn t3_fixture(paths: &RegistryPaths) -> Connection {
    let t3 = t3_db(&paths.t3_state_db);
    let at = now() - 120.0;
    t3.execute(
        "INSERT INTO projection_projects VALUES ('p1','Dusty','/w/dusty',NULL,NULL)",
        [],
    )
    .unwrap();
    add_thread(
        &t3,
        "mcp:abc",
        "Fix the release notes",
        "claudeAgent",
        at,
        false,
    );
    add_native(&t3, "mcp:abc", "claudeAgent", "claude-native-1");
    add_thread(
        &t3,
        "thread:subagent:x",
        "Subagent",
        "claudeAgent",
        at,
        false,
    );
    add_thread(&t3, "web:sys", "system: compact", "claudeAgent", at, false);
    add_thread(&t3, "web:old", "Archived thread", "codex", at, true);
    add_thread(
        &t3,
        "web:hermes",
        "Hermes in T3",
        "hermes",
        at - 10.0,
        false,
    );
    add_native(&t3, "web:hermes", "acpRegistry", "hermes-owned-by-t3");
    // A pending approval whose payload holds a secret-looking string.
    t3.execute(
        "INSERT INTO orchestration_v2_projection_runtime_requests
         VALUES ('rq1','mcp:abc','approval','pending',?1,NULL,?2)",
        params![iso(at), format!("{{\"command\":\"{SECRET}\"}}")],
    )
    .unwrap();
    t3.execute(
        "INSERT INTO orchestration_v2_projection_runtime_requests
         VALUES ('rq0','mcp:abc','user_input','resolved',?1,?1,'{}')",
        params![iso(at - 600.0)],
    )
    .unwrap();
    t3.execute(
        "INSERT INTO messages VALUES ('mcp:abc', ?1)",
        params![SECRET],
    )
    .unwrap();
    t3
}

#[test]
fn t3_threads_are_listed_with_project_and_never_resumable() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    drop(t3_fixture(&paths));
    let client = RegistryClient::new("operator", paths);
    let snapshot = client.load(&[]);
    let t3 = snapshot
        .runtimes
        .iter()
        .filter(|runtime| runtime.source == Source::T3)
        .collect::<Vec<_>>();
    assert_eq!(t3.len(), 2, "{t3:?}");
    let thread = t3.iter().find(|row| row.id == "t3:mcp:abc").unwrap();
    assert_eq!(thread.kind, "claude");
    assert_eq!(thread.native_session, None);
    assert!(!thread.resumable() && !thread.managed && !thread.live);
    assert_eq!(thread.cwd, "/w/dusty");
    assert_eq!(thread.project.as_deref(), Some("Dusty"));
    assert_eq!(thread.title.as_deref(), Some("Fix the release notes"));
    assert!(
        thread
            .name
            .starts_with("operator-t3-fix-the-release-notes-")
    );
    let external = thread.external.as_ref().unwrap();
    assert_eq!(external.external_id, "mcp:abc");
    assert_eq!(
        (external.pending_approvals, external.pending_inputs),
        (1, 0)
    );
    let signal = thread.signal.as_ref().unwrap();
    assert_eq!(signal.state, data::SignalState::Waiting);
    assert_eq!(signal.reason, "approval");
    let hermes = t3.iter().find(|row| row.id == "t3:web:hermes").unwrap();
    assert_eq!(hermes.kind, "hermes");
    assert_eq!(hermes.signal, None);
    assert_eq!(health(&snapshot, "t3"), (SourceState::Ok, 2));

    // Privacy: the snapshot cache never holds a payload, a message, a URL,
    // a host or an environment id.
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(!json.contains(SECRET), "payload leaked");
    assert!(!json.contains("http"), "{json}");
    assert!(!json.contains("environment-id"));
}

#[test]
fn t3_cache_requeries_only_on_change() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    drop(t3_fixture(&paths));
    let client = RegistryClient::new("operator", paths.clone());
    client.load(&[]);
    client.load(&[]);
    assert_eq!(
        client.t3_query_count(),
        1,
        "an unchanged store is not reopened"
    );
    // A write inside the throttle window keeps the cached rows.
    let t3 = Connection::open(&paths.t3_state_db).unwrap();
    add_thread(&t3, "web:new", "Brand new", "codex", now(), false);
    drop(t3);
    let snapshot = client.load(&[]);
    assert_eq!(client.t3_query_count(), 1);
    assert!(snapshot.runtimes.iter().all(|row| row.id != "t3:web:new"));
}

#[test]
fn t3_threads_sharing_an_agk_native_session_are_deduped() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    drop(t3_fixture(&paths));
    let runtime = Connection::open({
        parent(&paths.runtime_db);
        &paths.runtime_db
    })
    .unwrap();
    runtime
        .execute_batch(
            "CREATE TABLE runtime_sessions (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, type TEXT NOT NULL,
                environment TEXT NOT NULL, client TEXT, project TEXT, mission TEXT,
                rmux_session TEXT NOT NULL, cwd TEXT NOT NULL, status TEXT NOT NULL,
                created_at REAL NOT NULL, last_activity REAL NOT NULL,
                archived_at REAL, native_session TEXT);
             INSERT INTO runtime_sessions VALUES ('RT-1','claude-fix','claude','operator',
                NULL,NULL,NULL,'claude-fix','/w/dusty','exited',1.0,2.0,NULL,'claude-native-1');",
        )
        .unwrap();
    drop(runtime);
    let snapshot = RegistryClient::new("operator", paths).load(&[]);
    assert!(snapshot.runtimes.iter().all(|row| row.id != "t3:mcp:abc"));
    let agk = snapshot
        .runtimes
        .iter()
        .find(|row| row.id == "RT-1")
        .unwrap();
    assert_eq!(
        agk.external.as_ref().and_then(|e| e.also_in.as_deref()),
        Some("T3")
    );
    assert_eq!(agk.source, Source::Agk);
    assert!(
        !agk.status.contains("T3"),
        "status stays a plain state word"
    );
}

#[test]
fn t3_schema_drift_and_errors_degrade_silently() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    // No T3 at all.
    let snapshot = RegistryClient::new("operator", paths.clone()).load(&[]);
    assert_eq!(health(&snapshot, "t3"), (SourceState::Absent, 0));
    assert_eq!(health(&snapshot, "pi"), (SourceState::Absent, 0));

    // The threads table without a required column.
    parent(&paths.t3_state_db);
    Connection::open(&paths.t3_state_db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT, title TEXT);",
        )
        .unwrap();
    let snapshot = RegistryClient::new("operator", paths.clone()).load(&[]);
    assert_eq!(health(&snapshot, "t3"), (SourceState::SchemaDrift, 0));
    assert!(snapshot.runtimes.iter().all(|row| row.source != Source::T3));
    assert!(
        snapshot
            .warnings
            .iter()
            .all(|warning| !warning.contains("T3")),
        "no warning spam: {:?}",
        snapshot.warnings
    );

    // Not SQLite: an error for T3 only; Hermes still loads.
    fs::remove_file(&paths.t3_state_db).unwrap();
    fs::write(&paths.t3_state_db, "not a database").unwrap();
    let hermes = hermes_db(&paths.hermes_state_db);
    add_cli(&hermes, "cli-1", "cli", "cli", now() - 3_600.0, true, 3);
    drop(hermes);
    let snapshot = RegistryClient::new("operator", paths).load(&[]);
    assert_eq!(health(&snapshot, "t3"), (SourceState::Error, 0));
    assert!(
        snapshot
            .runtimes
            .iter()
            .any(|row| row.id == "hermes-cli:main:cli-1")
    );
}

fn hermes_db(path: &Path) -> Connection {
    parent(path);
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY, source TEXT NOT NULL, created_source TEXT,
                session_key TEXT, parent_session_id TEXT, title TEXT, cwd TEXT,
                started_at REAL NOT NULL, last_activity_at REAL, ended_at REAL,
                end_reason TEXT, archived INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0,
                message_count INTEGER DEFAULT 0);",
        )
        .unwrap();
    connection
}

fn add_cli(
    connection: &Connection,
    id: &str,
    source: &str,
    created: &str,
    last: f64,
    ended: bool,
    messages: i64,
) {
    connection
        .execute(
            "INSERT INTO sessions(id,source,created_source,title,cwd,started_at,
                last_activity_at,ended_at,message_count)
             VALUES (?1,?2,?3,?4,'/w/proj',?5,?5,?6,?7)",
            params![
                id,
                source,
                created,
                format!("Session {id}"),
                last,
                ended.then_some(last),
                messages
            ],
        )
        .unwrap();
}

#[test]
fn hermes_cli_sessions_exclude_linked_t3_owned_oneshot_and_launch_race() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    drop(t3_fixture(&paths));
    let at = now() - 3_600.0;
    let hermes = hermes_db(&paths.hermes_state_db);
    add_cli(&hermes, "cli-ended", "cli", "cli", at, true, 4);
    add_cli(&hermes, "local-cli", "local", "cli", at - 5.0, true, 2);
    add_cli(&hermes, "oneshot-1", "oneshot", "oneshot", at, true, 2);
    add_cli(&hermes, "acp-editor", "acp", "acp", at, true, 0);
    add_cli(&hermes, "hermes-owned-by-t3", "cli", "cli", at, true, 5);
    add_cli(&hermes, "empty", "cli", "cli", at, true, 0);
    add_cli(
        &hermes,
        "too-old",
        "cli",
        "cli",
        now() - 15.0 * 86_400.0,
        true,
        3,
    );
    add_cli(&hermes, "linked", "cli", "cli", at, true, 3);
    add_cli(&hermes, "racing", "cli", "cli", now(), false, 3);
    add_cli(&hermes, "open-now", "cli", "cli", now() - 120.0, false, 3);
    drop(hermes);
    // `racing` started 5 s after an unlinked AGK hermes runtime in the same
    // folder; `linked` is an AGK runtime's own native session.
    let racing_start = now() - 7_200.0;
    let hermes = Connection::open(&paths.hermes_state_db).unwrap();
    hermes
        .execute(
            "UPDATE sessions SET started_at=?1,last_activity_at=?1,ended_at=?1 WHERE id='racing'",
            params![racing_start],
        )
        .unwrap();
    drop(hermes);
    parent(&paths.runtime_db);
    let runtime = Connection::open(&paths.runtime_db).unwrap();
    runtime
        .execute_batch(
            "CREATE TABLE runtime_sessions (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, type TEXT NOT NULL,
                environment TEXT NOT NULL, client TEXT, project TEXT, mission TEXT,
                rmux_session TEXT NOT NULL, cwd TEXT NOT NULL, status TEXT NOT NULL,
                created_at REAL NOT NULL, last_activity REAL NOT NULL,
                archived_at REAL, native_session TEXT);",
        )
        .unwrap();
    runtime
        .execute(
            "INSERT INTO runtime_sessions VALUES ('RT-L','hermes-linked','hermes','operator',
                NULL,NULL,NULL,'hermes-linked','/w/proj','exited',1.0,2.0,NULL,'linked')",
            [],
        )
        .unwrap();
    runtime
        .execute(
            "INSERT INTO runtime_sessions VALUES ('RT-R','hermes-race','hermes','operator',
                NULL,NULL,NULL,'hermes-race','/w/proj','exited',?1,?1,NULL,NULL)",
            params![racing_start - 5.0],
        )
        .unwrap();
    drop(runtime);

    let snapshot = RegistryClient::new("operator", paths).load(&[]);
    let cli = snapshot
        .runtimes
        .iter()
        .filter(|row| row.source == Source::HermesCli)
        .map(|row| row.native_session.clone().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cli, ["open-now", "cli-ended", "local-cli"], "{cli:?}");
    let ended = snapshot
        .runtimes
        .iter()
        .find(|row| row.id == "hermes-cli:main:cli-ended")
        .unwrap();
    assert!(ended.resumable());
    assert_eq!(ended.status, "exited");
    assert_eq!(ended.kind, "hermes");
    assert!(ended.name.starts_with("operator-cli-session-cli-ended-"));
    assert_eq!(ended.title.as_deref(), Some("Session cli-ended"));
    let open = snapshot
        .runtimes
        .iter()
        .find(|row| row.id == "hermes-cli:main:open-now")
        .unwrap();
    assert_eq!(open.status, "elsewhere");
    assert!(open.external.as_ref().unwrap().elsewhere);
    assert_eq!(health(&snapshot, "cli"), (SourceState::Ok, 3));
}

#[test]
fn hermes_cli_rows_are_capped_across_profiles() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let at = now() - 3_600.0;
    let root = paths.hermes_state_db.parent().unwrap().to_path_buf();
    for profile in 0..4 {
        let database = root.join(format!("profiles/p{profile}/state.db"));
        let hermes = hermes_db(&database);
        for index in 0..12 {
            add_cli(
                &hermes,
                &format!("s{profile}-{index}"),
                "cli",
                "cli",
                at - f64::from(profile * 12 + index),
                true,
                1,
            );
        }
    }
    let snapshot = RegistryClient::new("operator", paths).load(&[]);
    let cli = snapshot
        .runtimes
        .iter()
        .filter(|row| row.source == Source::HermesCli)
        .count();
    assert_eq!(cli, data::sources::CLI_ROW_CAP);
    assert_eq!(health(&snapshot, "cli"), (SourceState::Ok, 30));
}

#[test]
fn pi_sessions_detected_only_with_binary_and_header_only_read() {
    let temp = TempDir::new().unwrap();
    let mut paths = paths(&temp);
    let folder = paths.pi_sessions.join("--w-proj--");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("2026-12-06T10-00-00_u-1.jsonl"),
        "{\"type\":\"session\",\"version\":3,\"id\":\"pi-uuid-0001\",\"cwd\":\"/w/proj\"}\n\
         {\"type\":\"message\",\"role\":\"user\",\"text\":\"SENTINEL-MESSAGE\"}\n",
    )
    .unwrap();
    fs::write(folder.join("broken.jsonl"), "not json\n").unwrap();

    // Without `pi` on PATH the source is absent.
    let snapshot = RegistryClient::new("operator", paths.clone()).load(&[]);
    assert_eq!(health(&snapshot, "pi"), (SourceState::Absent, 0));
    assert!(snapshot.runtimes.iter().all(|row| row.source != Source::Pi));

    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("pi"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(bin.join("pi"), fs::Permissions::from_mode(0o755)).unwrap();
    paths.executable_paths = vec![bin];
    let snapshot = RegistryClient::new("operator", paths).load(&[]);
    let pi = snapshot
        .runtimes
        .iter()
        .filter(|row| row.source == Source::Pi)
        .collect::<Vec<_>>();
    assert_eq!(pi.len(), 1, "{pi:?}");
    assert_eq!(pi[0].kind, "pi");
    assert_eq!(pi[0].cwd, "/w/proj");
    assert!(!pi[0].resumable(), "AGK has no Pi resume yet");
    assert!(pi[0].name.starts_with("operator-pi-proj-"));
    assert_eq!(health(&snapshot, "pi"), (SourceState::Ok, 1));
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(!json.contains("SENTINEL-MESSAGE"));
}
