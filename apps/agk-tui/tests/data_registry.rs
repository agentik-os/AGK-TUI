#[path = "../src/data.rs"]
mod data;

use data::{RegistryClient, RegistryPaths};
use pretty_assertions::assert_eq;
use rusqlite::{Connection, params};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// The per-second snapshot and the Library, with agent state attached as
/// the app does.
fn load_all(
    client: &RegistryClient,
    live: &[String],
) -> (data::RegistrySnapshot, data::LibrarySnapshot) {
    let snapshot = client.load(live);
    let mut library = client.load_library();
    data::attach_agent_state(&mut library.agents, &snapshot.runtimes);
    (snapshot, library)
}

fn paths(temp: &TempDir) -> RegistryPaths {
    RegistryPaths::for_home(
        temp.path(),
        temp.path().join("catalog"),
        temp.path().join("os-registry"),
    )
}

fn parent(path: &Path) {
    fs::create_dir_all(path.parent().expect("test path has a parent")).unwrap();
}

fn write(path: impl AsRef<Path>, contents: &str) {
    let path = path.as_ref();
    parent(path);
    fs::write(path, contents).unwrap();
}

#[test]
fn global_rules_are_loaded_with_provider_scope_and_safe_defaults() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        &paths.rules_config,
        "rules:\n  - id: verify-runtime\n    title: Verify runtime\n    content: Test the real flow.\n    providers: ['*']\n  - id: codex-only\n    title: Codex only\n    content: Keep Codex focused.\n    providers: [codex]\n    enabled: false\n",
    );
    let snapshot = RegistryClient::new("operator", paths).load_library();
    assert_eq!(snapshot.rules.len(), 2);
    assert_eq!(snapshot.rules[0].providers, vec!["*"]);
    assert!(snapshot.rules[0].enabled);
    assert!(!snapshot.rules[1].enabled);
    assert!(snapshot.rules[0].source.ends_with("rules.yaml"));
}

fn runtime_db(path: &Path, include_native_session: bool) -> Connection {
    parent(path);
    let connection = Connection::open(path).unwrap();
    let native = if include_native_session {
        ", native_session TEXT"
    } else {
        ""
    };
    connection
        .execute_batch(&format!(
            "CREATE TABLE runtime_sessions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                type TEXT NOT NULL,
                environment TEXT NOT NULL,
                client TEXT,
                project TEXT,
                mission TEXT,
                rmux_session TEXT NOT NULL,
                cwd TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at REAL NOT NULL,
                last_activity REAL NOT NULL,
                archived_at REAL
                {native}
            );"
        ))
        .unwrap();
    connection
}

#[allow(clippy::too_many_arguments)]
fn insert_runtime(
    connection: &Connection,
    id: &str,
    name: &str,
    kind: &str,
    environment: &str,
    client: Option<&str>,
    project: Option<&str>,
    mission: Option<&str>,
    status: &str,
    last_activity: f64,
    archived_at: Option<f64>,
    native_session: Option<&str>,
) {
    connection
        .execute(
            "INSERT INTO runtime_sessions(
                id,name,type,environment,client,project,mission,rmux_session,cwd,status,
                created_at,last_activity,archived_at,native_session
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?2,'/workspace',?8,1.0,?9,?10,?11)",
            params![
                id,
                name,
                kind,
                environment,
                client,
                project,
                mission,
                status,
                last_activity,
                archived_at,
                native_session
            ],
        )
        .unwrap();
}

fn hermes_db(path: &Path) -> Connection {
    parent(path);
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                input_tokens INTEGER DEFAULT 0,
                output_tokens INTEGER DEFAULT 0
            );",
        )
        .unwrap();
    connection
}

fn add_modern_hermes_usage_schema(connection: &Connection) {
    connection
        .execute_batch(
            "ALTER TABLE sessions ADD COLUMN model TEXT;
             ALTER TABLE sessions ADD COLUMN billing_provider TEXT;
             ALTER TABLE sessions ADD COLUMN cwd TEXT;
             ALTER TABLE sessions ADD COLUMN started_at REAL;
             ALTER TABLE sessions ADD COLUMN last_activity_at REAL;
             ALTER TABLE sessions ADD COLUMN cache_read_tokens INTEGER DEFAULT 0;
             ALTER TABLE sessions ADD COLUMN cache_write_tokens INTEGER DEFAULT 0;
             ALTER TABLE sessions ADD COLUMN reasoning_tokens INTEGER DEFAULT 0;
             ALTER TABLE sessions ADD COLUMN api_call_count INTEGER DEFAULT 0;
             CREATE TABLE session_model_usage (
                session_id TEXT NOT NULL,
                model TEXT NOT NULL,
                billing_provider TEXT,
                api_call_count INTEGER DEFAULT 0,
                input_tokens INTEGER DEFAULT 0,
                output_tokens INTEGER DEFAULT 0,
                cache_read_tokens INTEGER DEFAULT 0,
                cache_write_tokens INTEGER DEFAULT 0,
                reasoning_tokens INTEGER DEFAULT 0,
                last_seen REAL DEFAULT 0
             );",
        )
        .unwrap();
}

fn gateway_session_db(path: &Path) -> Connection {
    parent(path);
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                session_key TEXT,
                title TEXT,
                cwd TEXT,
                started_at REAL NOT NULL,
                last_activity_at REAL,
                ended_at REAL,
                archived INTEGER DEFAULT 0,
                hidden INTEGER DEFAULT 0,
                message_count INTEGER DEFAULT 0,
                model TEXT,
                billing_provider TEXT,
                input_tokens INTEGER DEFAULT 0,
                output_tokens INTEGER DEFAULT 0,
                cache_read_tokens INTEGER DEFAULT 0,
                cache_write_tokens INTEGER DEFAULT 0,
                reasoning_tokens INTEGER DEFAULT 0,
                api_call_count INTEGER DEFAULT 0
            );",
        )
        .unwrap();
    connection
}

#[test]
fn active_profile_chats_are_resumable_in_sessions_and_agent_views() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        paths.agent_catalog.join("research/agent.yaml"),
        "id: research-agent\nname: Research Agent\nversion: 1.0.0\ndescription: Researches\nscope: [operator]\nruntime: hermes\nprofile: research\nprompt: prompt.md\n",
    );
    write(
        paths.agent_catalog.join("research/prompt.md"),
        "instructions",
    );

    let main = gateway_session_db(&paths.hermes_state_db);
    main.execute(
        "INSERT INTO sessions(
            id,source,session_key,title,cwd,started_at,last_activity_at,message_count,
            model,billing_provider,input_tokens,output_tokens
         ) VALUES ('discord-main','discord','agent:main:discord:dm:1',
                   'Continue launch','',10,30,4,'gpt-5.6-sol','openai-codex',100,20)",
        [],
    )
    .unwrap();
    main.execute(
        "INSERT INTO sessions(id,source,session_key,title,started_at,last_activity_at,message_count)
         VALUES ('ended-chat','discord','agent:main:discord:dm:1','Old',1,2,1)",
        [],
    )
    .unwrap();
    main.execute("UPDATE sessions SET ended_at=3 WHERE id='ended-chat'", [])
        .unwrap();
    drop(main);

    let profile_db = paths
        .hermes_state_db
        .parent()
        .unwrap()
        .join("profiles/research/state.db");
    let research = gateway_session_db(&profile_db);
    research
        .execute(
            "INSERT INTO sessions(
            id,source,session_key,title,cwd,started_at,last_activity_at,message_count,
            model,billing_provider,input_tokens,output_tokens
         ) VALUES ('telegram-agent','telegram','agent:main:telegram:dm:2',
                   'Weekly synthesis','',20,40,5,'claude-sonnet-4-6','anthropic',50,10)",
            [],
        )
        .unwrap();
    drop(research);

    let (snapshot, library) = load_all(&RegistryClient::new("operator", paths), &[]);
    let main_chat = snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.native_session.as_deref() == Some("discord-main"))
        .unwrap();
    assert!(main_chat.name.starts_with("operator-chat-continue-launch-"));
    // A plain state word; the channel is the row's source (STEP4-SPEC §2).
    assert_eq!(main_chat.status, "synced");
    assert_eq!(main_chat.source, data::Source::HermesChat("discord".into()));
    assert!(!main_chat.managed && !main_chat.live);
    assert_eq!(main_chat.tokens, 120);

    let agent_chat = snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.native_session.as_deref() == Some("telegram-agent"))
        .unwrap();
    assert!(
        agent_chat
            .name
            .starts_with("operator-research-agent-chat-weekly-synthesis-")
    );
    assert_eq!(agent_chat.hermes_profile.as_deref(), Some("research"));
    assert_eq!(agent_chat.tokens, 60);
    assert_eq!(
        agent_chat.source,
        data::Source::HermesChat("telegram".into())
    );
    assert!(
        snapshot
            .runtimes
            .iter()
            .all(|runtime| runtime.native_session.as_deref() != Some("ended-chat"))
    );

    let agent = library
        .agents
        .iter()
        .find(|agent| agent.id == "research-agent")
        .unwrap();
    assert_eq!(agent.runtime_id.as_deref(), Some(agent_chat.id.as_str()));
    assert_eq!(agent.status, "telegram · synced");
    assert!(!agent.live);
    assert_eq!(snapshot.token_total, 180);
}

/// P0 (STEP4-SPEC §1): one profile store that cannot be read, or that has
/// no sessions table, never drops the other stores' synced rows.
#[test]
fn bad_profile_store_isolated() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let main = gateway_session_db(&paths.hermes_state_db);
    main.execute(
        "INSERT INTO sessions(id,source,session_key,title,started_at,last_activity_at,message_count)
         VALUES ('discord-main','discord','agent:main:discord:dm:1','Continue',10,30,4)",
        [],
    )
    .unwrap();
    drop(main);
    let profiles = paths.hermes_state_db.parent().unwrap().join("profiles");
    // Not a SQLite database at all.
    write(profiles.join("broken/state.db"), "this is not sqlite");
    // A database without the sessions table (a profile that never chatted).
    let empty = profiles.join("empty/state.db");
    fs::create_dir_all(empty.parent().unwrap()).unwrap();
    Connection::open(&empty)
        .unwrap()
        .execute_batch("CREATE TABLE other(x INTEGER);")
        .unwrap();

    let client = RegistryClient::new("operator", paths);
    for _ in 0..2 {
        // The second load uses the cached failure (same stamp).
        let snapshot = client.load(&[]);
        assert!(
            snapshot
                .runtimes
                .iter()
                .any(|runtime| runtime.native_session.as_deref() == Some("discord-main")),
            "{:?}",
            snapshot.warnings
        );
        let store_warnings = snapshot
            .warnings
            .iter()
            .filter(|warning| warning.starts_with("Hermes messaging conversations"))
            .collect::<Vec<_>>();
        assert_eq!(store_warnings.len(), 1, "{store_warnings:?}");
        assert!(store_warnings[0].contains("(broken)"), "{store_warnings:?}");
    }
}

#[test]
fn snapshot_rows_without_a_source_read_as_agk() {
    let json = r#"{"id":"a","name":"a","kind":"claude","environment":"x","client":null,
        "project":null,"mission":null,"native_session":null,"rmux_session":"a","cwd":"/",
        "status":"idle","created_at":0.0,"last_activity":0.0,"tokens":0,"managed":true,
        "live":true}"#;
    let runtime: data::RuntimeRecord = serde_json::from_str(json).unwrap();
    assert_eq!(runtime.source, data::Source::Agk);
    let chat = data::RuntimeRecord {
        source: data::Source::HermesChat("discord".into()),
        ..runtime
    };
    let text = serde_json::to_string(&chat).unwrap();
    let back: data::RuntimeRecord = serde_json::from_str(&text).unwrap();
    assert_eq!(back.source, data::Source::HermesChat("discord".into()));
    assert_eq!(back.source.word().as_deref(), Some("via discord"));
}

#[test]
fn missing_stores_are_empty_and_never_created() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let (snapshot, library) = load_all(
        &RegistryClient::new("operator", paths.clone()),
        &[
            "operator-control".into(),
            "loose-session".into(),
            "loose-session".into(),
        ],
    );

    assert_eq!(snapshot.runtimes.len(), 2);
    assert_eq!(snapshot.runtimes[0].name, "loose-session");
    assert_eq!(snapshot.runtimes[1].name, "operator-control");
    assert!(snapshot.runtimes.iter().all(|runtime| !runtime.managed));
    assert!(snapshot.runtimes.iter().all(|runtime| runtime.live));
    assert!(snapshot.objects.is_empty());
    assert!(library.agents.is_empty());
    assert!(library.os_packages.is_empty());
    assert!(library.mcp_servers.is_empty());
    assert!(library.skills.is_empty());
    assert_eq!(snapshot.token_total, 0);
    assert!(snapshot.warnings.is_empty());
    assert!(!paths.runtime_db.exists());
    assert!(!paths.control_db.exists());
    assert!(!paths.hermes_state_db.exists());
}

#[test]
fn runtimes_join_managed_and_live_sessions_including_control_workspaces() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let runtime = runtime_db(&paths.runtime_db, true);
    insert_runtime(
        &runtime,
        "RT-LIVE",
        "operator-live",
        "hermes",
        "operator",
        Some("CLI-1"),
        Some("PRJ-1"),
        Some("MIS-1"),
        "interrupted",
        50.0,
        None,
        Some("hermes-1"),
    );
    insert_runtime(
        &runtime,
        "RT-STALE",
        "operator-stale",
        "codex",
        "operator",
        None,
        Some("PRJ-2"),
        None,
        "working",
        40.0,
        None,
        Some("codex-native"),
    );
    insert_runtime(
        &runtime,
        "RT-COMPLETE",
        "operator-complete",
        "hermes",
        "operator",
        None,
        None,
        None,
        "complete",
        30.0,
        None,
        Some("hermes-1"),
    );
    insert_runtime(
        &runtime,
        "RT-CONTROL",
        "operator-control",
        "shell",
        "operator",
        None,
        None,
        None,
        "running",
        20.0,
        None,
        None,
    );
    insert_runtime(
        &runtime,
        "RT-ARCHIVED",
        "operator-archived",
        "shell",
        "operator",
        None,
        None,
        None,
        "archived",
        10.0,
        Some(99.0),
        None,
    );
    insert_runtime(
        &runtime,
        "RT-OTHER",
        "private-other",
        "shell",
        "private",
        None,
        None,
        None,
        "running",
        60.0,
        None,
        None,
    );
    drop(runtime);

    let hermes = hermes_db(&paths.hermes_state_db);
    hermes
        .execute(
            "INSERT INTO sessions(id,input_tokens,output_tokens) VALUES ('hermes-1',12,8)",
            [],
        )
        .unwrap();
    hermes
        .execute(
            "INSERT INTO sessions(id,input_tokens,output_tokens) VALUES ('unrelated',900,100)",
            [],
        )
        .unwrap();
    drop(hermes);

    let snapshot = RegistryClient::new("operator", paths).load(&[
        "operator-live".into(),
        "operator-control".into(),
        "unmanaged-work".into(),
    ]);
    let names: Vec<_> = snapshot
        .runtimes
        .iter()
        .map(|runtime| runtime.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "operator-live",
            "operator-stale",
            "operator-complete",
            "operator-control",
            "unmanaged-work"
        ]
    );

    let live = &snapshot.runtimes[0];
    assert_eq!(live.status, "running");
    assert!(live.managed && live.live);
    assert_eq!(live.client.as_deref(), Some("CLI-1"));
    assert_eq!(live.project.as_deref(), Some("PRJ-1"));
    assert_eq!(live.mission.as_deref(), Some("MIS-1"));
    assert_eq!(live.tokens, 20, "warnings: {:?}", snapshot.warnings);

    let stale = &snapshot.runtimes[1];
    assert_eq!(stale.status, "interrupted");
    assert!(stale.managed && !stale.live);
    assert_eq!(stale.tokens, 0);

    let complete = &snapshot.runtimes[2];
    assert_eq!(complete.status, "complete");
    assert_eq!(complete.tokens, 20);

    let control = &snapshot.runtimes[3];
    assert_eq!(control.id, "RT-CONTROL");
    assert!(control.managed && control.live);

    let unmanaged = &snapshot.runtimes[4];
    assert_eq!(unmanaged.id, "rmux:unmanaged-work");
    assert_eq!(unmanaged.kind, "unmanaged");
    assert!(!unmanaged.managed && unmanaged.live);

    // Both managed rows refer to one Hermes session, so the aggregate is not
    // double counted and unrelated Hermes sessions do not leak into it.
    assert_eq!(snapshot.token_total, 20);
    assert!(snapshot.warnings.is_empty());
}

#[test]
fn modern_hermes_usage_is_split_by_model_without_double_counting_cache() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let runtime = runtime_db(&paths.runtime_db, true);
    insert_runtime(
        &runtime,
        "RT-MODELS",
        "model-work",
        "hermes",
        "operator",
        None,
        None,
        None,
        "running",
        20.0,
        None,
        Some("session-modern"),
    );
    drop(runtime);

    let hermes = hermes_db(&paths.hermes_state_db);
    add_modern_hermes_usage_schema(&hermes);
    hermes
        .execute(
            "INSERT INTO sessions(id,input_tokens,output_tokens,model,billing_provider,cwd,started_at)
             VALUES ('session-modern',9999,9999,'fallback','fallback','/workspace',1)",
            [],
        )
        .unwrap();
    hermes
        .execute(
            "INSERT INTO session_model_usage(
                session_id,model,billing_provider,api_call_count,input_tokens,output_tokens,
                cache_read_tokens,cache_write_tokens,reasoning_tokens,last_seen
             ) VALUES ('session-modern','claude-sonnet-4-6','anthropic',2,100,20,5000,30,7,10)",
            [],
        )
        .unwrap();
    hermes
        .execute(
            "INSERT INTO session_model_usage(
                session_id,model,billing_provider,api_call_count,input_tokens,output_tokens,
                cache_read_tokens,cache_write_tokens,reasoning_tokens,last_seen
             ) VALUES ('session-modern','gpt-5.6-sol','openai-codex',3,300,40,9000,0,11,20)",
            [],
        )
        .unwrap();
    hermes
        .execute(
            "INSERT INTO session_model_usage(
                session_id,model,billing_provider,input_tokens,output_tokens,last_seen
             ) VALUES ('unrelated','stealth/ox-alpha','openrouter',50000,50000,30)",
            [],
        )
        .unwrap();
    drop(hermes);

    let snapshot = RegistryClient::new("operator", paths).load(&["model-work".into()]);
    let runtime = &snapshot.runtimes[0];
    assert_eq!(runtime.tokens, 460);
    assert_eq!(snapshot.token_total, 460);
    assert_eq!(runtime.model_usage.len(), 2);
    assert_eq!(runtime.model_usage[0].model, "gpt-5.6-sol");
    assert_eq!(runtime.model_usage[0].provider, "openai-codex");
    assert_eq!(runtime.model_usage[0].io_tokens(), 340);
    assert_eq!(runtime.model_usage[0].cache_read_tokens, 9000);
    assert_eq!(runtime.model_usage[1].model, "claude-sonnet-4-6");
    assert_eq!(snapshot.model_usage, runtime.model_usage);
}

#[test]
fn new_openrouter_runtime_gets_a_unique_read_only_session_match() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let runtime = runtime_db(&paths.runtime_db, true);
    insert_runtime(
        &runtime,
        "RT-ROUTER",
        "router-work",
        "openrouter",
        "operator",
        None,
        None,
        None,
        "running",
        101.0,
        None,
        None,
    );
    runtime
        .execute(
            "UPDATE runtime_sessions SET created_at=100 WHERE id='RT-ROUTER'",
            [],
        )
        .unwrap();
    drop(runtime);

    let hermes = hermes_db(&paths.hermes_state_db);
    add_modern_hermes_usage_schema(&hermes);
    hermes
        .execute(
            "INSERT INTO sessions(id,input_tokens,output_tokens,model,billing_provider,cwd,started_at)
             VALUES ('router-native',50,10,'stealth/ox-alpha','openrouter','/workspace',100.4)",
            [],
        )
        .unwrap();
    hermes
        .execute(
            "INSERT INTO session_model_usage(
                session_id,model,billing_provider,api_call_count,input_tokens,output_tokens,last_seen
             ) VALUES ('router-native','stealth/ox-alpha','openrouter',1,50,10,101)",
            [],
        )
        .unwrap();
    drop(hermes);

    let snapshot = RegistryClient::new("operator", paths).load(&["router-work".into()]);
    assert_eq!(snapshot.runtimes[0].native_session, None);
    assert_eq!(snapshot.runtimes[0].tokens, 60);
    assert_eq!(
        snapshot.runtimes[0].model_usage[0].model,
        "stealth/ox-alpha"
    );
    assert_eq!(snapshot.runtimes[0].model_usage[0].provider, "openrouter");
}

#[test]
fn legacy_runtime_schema_loads_without_mutation() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let runtime = runtime_db(&paths.runtime_db, false);
    runtime
        .execute(
            "INSERT INTO runtime_sessions(
                id,name,type,environment,rmux_session,cwd,status,created_at,last_activity
             ) VALUES ('RT-OLD','operator-old','shell','operator','operator-old','/tmp','running',1,2)",
            [],
        )
        .unwrap();
    drop(runtime);

    let snapshot = RegistryClient::new("operator", paths.clone()).load(&["operator-old".into()]);
    assert_eq!(snapshot.runtimes.len(), 1);
    assert_eq!(snapshot.runtimes[0].native_session, None);
    assert!(
        snapshot
            .warnings
            .iter()
            .any(|warning| warning.contains("legacy schema without native_session"))
    );

    let connection = Connection::open(paths.runtime_db).unwrap();
    let native_column_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('runtime_sessions') WHERE name='native_session'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(native_column_count, 0);
}

#[test]
fn control_objects_are_scoped_and_collective_maps_to_mission() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    parent(&paths.control_db);
    let connection = Connection::open(&paths.control_db).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE objects (
                id TEXT PRIMARY KEY, environment TEXT, kind TEXT, slug TEXT, name TEXT,
                parent_id TEXT, status TEXT, path TEXT, metadata_json TEXT,
                created_at REAL, updated_at REAL
            );",
        )
        .unwrap();
    let objects = [
        (
            "CLI-1",
            "mission",
            "client",
            "acme",
            "Acme",
            None,
            "active",
            None,
            "{\"tier\":\"gold\"}",
            1.0,
        ),
        (
            "PRJ-1",
            "mission",
            "project",
            "rocket",
            "Rocket",
            Some("CLI-1"),
            "active",
            Some("/clients/acme/rocket"),
            "{}",
            2.0,
        ),
        (
            "MIS-1",
            "mission",
            "mission",
            "launch",
            "Launch",
            Some("PRJ-1"),
            "paused",
            None,
            "not-json",
            3.0,
        ),
        (
            "TSK-1",
            "mission",
            "task",
            "task",
            "Task",
            Some("MIS-1"),
            "active",
            None,
            "{}",
            4.0,
        ),
        (
            "PRJ-X", "private", "project", "secret", "Secret", None, "active", None, "{}", 5.0,
        ),
    ];
    for (id, environment, kind, slug, name, parent_id, status, path, metadata, updated) in objects {
        connection
            .execute(
                "INSERT INTO objects VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,0,?10)",
                params![
                    id,
                    environment,
                    kind,
                    slug,
                    name,
                    parent_id,
                    status,
                    path,
                    metadata,
                    updated
                ],
            )
            .unwrap();
    }
    drop(connection);

    let snapshot = RegistryClient::new("collective", paths).load(&[]);
    let ids: Vec<_> = snapshot
        .objects
        .iter()
        .map(|object| object.id.as_str())
        .collect();
    assert_eq!(ids, vec!["MIS-1", "PRJ-1", "CLI-1"]);
    assert_eq!(snapshot.objects[0].parent_id.as_deref(), Some("PRJ-1"));
    assert_eq!(
        snapshot.objects[1].path.as_deref(),
        Some("/clients/acme/rocket")
    );
    assert_eq!(snapshot.objects[2].metadata["tier"], "gold");
    assert_eq!(snapshot.objects[0].metadata, serde_json::json!({}));
    assert!(
        snapshot
            .warnings
            .iter()
            .any(|warning| warning.contains("MIS-1 has invalid metadata JSON"))
    );
}

#[test]
fn agent_catalog_validates_prompts_scopes_and_runtime_status() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        paths.agent_catalog.join("builder/agent.yaml"),
        "id: master-builder\nname: Master Builder\nversion: 1.2.3\ndescription: Builds systems\nscope: [mission]\nruntime: hermes\nprofile: research\nos: [research-os@1.0.0]\nprompt: prompt.md\n",
    );
    write(
        paths.agent_catalog.join("builder/prompt.md"),
        "instructions",
    );
    write(
        paths.agent_catalog.join("private/agent.yaml"),
        "id: private-agent\nname: Private\nversion: 1.0.0\ndescription: Private only\nscope: [private]\nprompt: prompt.md\n",
    );
    write(
        paths.agent_catalog.join("private/prompt.md"),
        "instructions",
    );
    write(
        paths.agent_catalog.join("missing/agent.yaml"),
        "id: missing-prompt\nname: Missing\nversion: 1.0.0\nscope: [mission]\n",
    );
    write(
        paths.agent_catalog.join("invalid/agent.yaml"),
        "id: INVALID\nname: Invalid\nversion: 1.0.0\nscope: [mission]\nprompt: prompt.md\n",
    );
    write(
        paths.agent_catalog.join("invalid/prompt.md"),
        "instructions",
    );

    let runtime = runtime_db(&paths.runtime_db, true);
    insert_runtime(
        &runtime,
        "RT-AGENT",
        "collective-master-builder",
        "hermes",
        "collective",
        None,
        None,
        None,
        "running",
        1.0,
        None,
        None,
    );
    drop(runtime);

    let (_, library) = load_all(
        &RegistryClient::new("collective", paths),
        &["collective-master-builder".into()],
    );
    assert_eq!(library.agents.len(), 2);
    let builder = library
        .agents
        .iter()
        .find(|agent| agent.id == "master-builder")
        .unwrap();
    assert_eq!(builder.runtime, "hermes");
    assert_eq!(builder.status, "running");
    assert!(builder.live);
    assert!(builder.available);
    assert_eq!(builder.profile.as_deref(), Some("research"));
    assert_eq!(builder.os, ["research-os@1.0.0"]);
    assert_eq!(builder.runtime_id.as_deref(), Some("RT-AGENT"));
    let private = library
        .agents
        .iter()
        .find(|agent| agent.id == "private-agent")
        .unwrap();
    assert_eq!(private.status, "not-started");
    assert!(!private.live);
    assert!(!private.available);
    assert!(
        library
            .warnings
            .iter()
            .any(|warning| warning.contains("missing-prompt") && warning.contains("prompt"))
    );
    assert!(
        library
            .warnings
            .iter()
            .any(|warning| warning.contains("invalid id"))
    );
}

#[test]
fn unmanaged_rmux_name_does_not_impersonate_a_catalog_agent() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        paths.agent_catalog.join("helper/agent.yaml"),
        "id: helper-agent\nname: Helper\nversion: 1.0.0\ndescription: Helps\nscope: [operator]\nprompt: prompt.md\n",
    );
    write(paths.agent_catalog.join("helper/prompt.md"), "prompt");

    let (snapshot, library) = load_all(
        &RegistryClient::new("operator", paths),
        &["operator-helper-agent".into()],
    );
    assert_eq!(snapshot.runtimes.len(), 1);
    assert!(!snapshot.runtimes[0].managed);
    assert_eq!(library.agents[0].status, "not-started");
    assert!(!library.agents[0].live);
    assert_eq!(library.agents[0].runtime_id, None);
}

#[test]
fn os_registry_preserves_manifest_fields_and_attaches_assignments() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        paths.os_registry.join("state/index.json"),
        r#"{
          "schema_version": 1,
          "packages": [
            {
              "id": "mission-control", "name": "Mission Control", "version": "2.0.0",
              "description": "Coordinates missions", "scope": ["mission", "project"],
              "dependencies": ["base@1.0.0"], "capabilities": ["planning"],
              "skills": ["triage"], "workflows": ["launch"], "agents": ["builder"],
              "tools": ["terminal"], "commands": ["mission"], "knowledge": ["runbook"],
              "evals": ["smoke"]
            },
            {
              "id": "private-kit", "name": "Private Kit", "version": "1.0.0",
              "description": "Private", "scope": ["private"]
            },
            {"id": "broken"}
          ]
        }"#,
    );
    write(
        &paths.os_assignments,
        "schema_version: 1\nassignments:\n  - os: mission-control@2.0.0\n    scope: environment\n    target: mission\n  - os: mission-control@2.0.0\n    scope: project\n    target: PRJ-1\n  - private-kit@1.0.0\n",
    );

    let snapshot = RegistryClient::new("collective", paths).load_library();
    assert_eq!(snapshot.os_packages.len(), 2);
    let mission = snapshot
        .os_packages
        .iter()
        .find(|package| package.id == "mission-control")
        .unwrap();
    assert_eq!(mission.version, "2.0.0");
    assert_eq!(mission.dependencies, vec!["base@1.0.0"]);
    assert_eq!(mission.capabilities, vec!["planning"]);
    assert_eq!(
        mission.assignments,
        vec!["environment:mission", "project:PRJ-1"]
    );
    assert!(mission.available);
    let private = snapshot
        .os_packages
        .iter()
        .find(|package| package.id == "private-kit")
        .unwrap();
    assert_eq!(private.assignments, vec!["legacy:unscoped"]);
    assert!(!private.available);
    assert!(
        snapshot
            .warnings
            .iter()
            .any(|warning| warning.contains("invalid package"))
    );
}

#[test]
fn malformed_os_assignments_do_not_hide_valid_installed_packages() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        paths.os_registry.join("state/index.json"),
        r#"{"packages":[{"id":"base-os","name":"Base","version":"1.0.0","description":"Base OS","scope":["global"]}]}"#,
    );
    write(&paths.os_assignments, "assignments: [unterminated");

    let snapshot = RegistryClient::new("operator", paths).load_library();
    assert_eq!(snapshot.os_packages.len(), 1);
    assert_eq!(snapshot.os_packages[0].id, "base-os");
    assert!(
        snapshot
            .warnings
            .iter()
            .any(|warning| warning.starts_with("OS assignments:"))
    );
}

#[test]
fn mcp_inventory_is_redacted_and_reports_only_identity_transport_and_status() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        &paths.hermes_config,
        r#"mcp_servers:
  remote:
    url: https://secret.example.invalid/mcp?token=TOP_SECRET
    headers:
      Authorization: Bearer TOP_SECRET
  local:
    command: [secret-mcp, --password, TOP_SECRET]
    env:
      API_KEY: TOP_SECRET
    enabled: false
  placeholder: {}
"#,
    );

    let snapshot = RegistryClient::new("operator", paths).load_library();
    assert_eq!(snapshot.mcp_servers.len(), 3);
    assert_eq!(snapshot.mcp_servers[0].name, "local");
    assert_eq!(snapshot.mcp_servers[0].sources, vec!["Hermes"]);
    assert_eq!(snapshot.mcp_servers[0].transport, "stdio");
    assert_eq!(snapshot.mcp_servers[0].status, "disabled");
    assert_eq!(snapshot.mcp_servers[1].name, "placeholder");
    assert_eq!(snapshot.mcp_servers[1].transport, "unknown");
    assert_eq!(snapshot.mcp_servers[2].name, "remote");
    assert_eq!(snapshot.mcp_servers[2].transport, "http");

    let public_json = serde_json::to_string(&snapshot.mcp_servers).unwrap();
    assert!(!public_json.contains("TOP_SECRET"));
    assert!(!public_json.contains("secret.example"));
    assert!(!public_json.contains("secret-mcp"));
    assert!(!public_json.contains("Authorization"));
    assert!(!public_json.contains("API_KEY"));
}

#[test]
fn mcp_records_name_their_config_without_arguments() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        &paths.hermes_config,
        "mcp_servers:\n  local:\n    command: [secret-mcp, --password, TOP_SECRET]\n",
    );
    let library = RegistryClient::new("operator", paths).load_library();
    let local = &library.mcp_servers[0];
    assert_eq!(local.configs.len(), 1);
    assert_eq!(local.configs[0].source, "Hermes");
    assert!(
        local.configs[0].file.ends_with("config.yaml"),
        "{:?}",
        local.configs
    );
    assert_eq!(local.configs[0].key, "mcp_servers.local");
    let json = serde_json::to_string(&local.configs).unwrap();
    for secret in ["TOP_SECRET", "secret-mcp", "--password"] {
        assert!(!json.contains(secret), "leaked {secret}");
    }
}

#[test]
fn skill_descriptions_come_from_bounded_frontmatter_only() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        paths.claude_skills.join("framed/SKILL.md"),
        "---\nname: framed\ndescription: Writes   release notes\n---\nbody: description: not this\n",
    );
    write(
        paths.claude_skills.join("unframed/SKILL.md"),
        "description: outside the frontmatter\n",
    );
    write(
        paths.claude_skills.join("late/SKILL.md"),
        &format!(
            "---\n{}\ndescription: past the first 4 KiB\n---\n",
            "x: y\n".repeat(1000)
        ),
    );
    let library = RegistryClient::new("operator", paths).load_library();
    let description = |name: &str| {
        library
            .skills
            .iter()
            .find(|skill| skill.name == name)
            .unwrap()
            .description
            .clone()
    };
    assert_eq!(
        description("framed").as_deref(),
        Some("Writes release notes")
    );
    assert_eq!(description("unframed"), None);
    assert_eq!(description("late"), None);
}

#[test]
fn agent_state_is_attached_from_the_session_snapshot() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        paths.agent_catalog.join("builder/agent.yaml"),
        "id: builder\nname: Builder\nversion: 1.0.0\ndescription: Builds\nscope: [operator]\nprompt: prompt.md\n",
    );
    write(paths.agent_catalog.join("builder/prompt.md"), "prompt");
    let connection = runtime_db(&paths.runtime_db, true);
    insert_runtime(
        &connection,
        "rt-builder",
        "operator-builder",
        "hermes",
        "operator",
        None,
        None,
        None,
        "running",
        5.0,
        None,
        None,
    );
    drop(connection);
    let client = RegistryClient::new("operator", paths);
    let mut library = client.load_library();
    assert_eq!(library.agents.len(), 1);
    // The Library alone knows no runtime.
    assert!(!library.agents[0].live);
    let snapshot = client.load(&[library.agents[0].runtime_name.clone()]);
    data::attach_agent_state(&mut library.agents, &snapshot.runtimes);
    assert!(library.agents[0].live, "{:?}", library.agents[0]);
    assert_eq!(library.agents[0].runtime_id.as_deref(), Some("rt-builder"));
}

#[test]
fn archived_sessions_are_read_only_on_request() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let connection = runtime_db(&paths.runtime_db, true);
    insert_runtime(
        &connection,
        "live",
        "operator-live",
        "claude",
        "operator",
        None,
        None,
        None,
        "running",
        5.0,
        None,
        None,
    );
    insert_runtime(
        &connection,
        "old",
        "operator-old",
        "claude",
        "operator",
        None,
        None,
        None,
        "archived",
        3.0,
        Some(10.0),
        Some("abc"),
    );
    insert_runtime(
        &connection,
        "older",
        "operator-older",
        "shell",
        "operator",
        None,
        None,
        None,
        "archived",
        2.0,
        Some(5.0),
        None,
    );
    insert_runtime(
        &connection,
        "elsewhere",
        "mission-old",
        "claude",
        "mission",
        None,
        None,
        None,
        "archived",
        2.0,
        Some(20.0),
        None,
    );
    drop(connection);
    let client = RegistryClient::new("operator", paths.clone());
    let archived = client.load_archived().unwrap();
    assert_eq!(
        archived
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["operator-old", "operator-older"],
        "newest first, this environment only"
    );
    assert_eq!(archived[0].archived_at, Some(10.0));
    assert_eq!(archived[0].native_session.as_deref(), Some("abc"));
    assert!(archived.iter().all(|row| !row.live));
    let snapshot = client.load(&[]);
    assert!(
        snapshot
            .runtimes
            .iter()
            .all(|row| row.archived_at.is_none())
    );
    assert!(
        snapshot
            .runtimes
            .iter()
            .all(|row| row.name != "operator-old")
    );

    // A legacy schema without the column has an empty archive.
    let legacy = TempDir::new().unwrap();
    let legacy_paths = self::paths(&legacy);
    let connection = Connection::open({
        parent(&legacy_paths.runtime_db);
        &legacy_paths.runtime_db
    })
    .unwrap();
    connection
        .execute_batch(
            "CREATE TABLE runtime_sessions (id TEXT PRIMARY KEY, name TEXT NOT NULL, type TEXT NOT NULL, \
             environment TEXT NOT NULL, client TEXT, project TEXT, mission TEXT, rmux_session TEXT NOT NULL, \
             cwd TEXT NOT NULL, status TEXT NOT NULL, created_at REAL NOT NULL, last_activity REAL NOT NULL);",
        )
        .unwrap();
    drop(connection);
    let client = RegistryClient::new("operator", legacy_paths);
    assert!(client.load_archived().unwrap().is_empty());
}

#[test]
fn archived_count_comes_from_the_same_registry_read() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let connection = runtime_db(&paths.runtime_db, true);
    insert_runtime(
        &connection,
        "live",
        "operator-live",
        "claude",
        "operator",
        None,
        None,
        None,
        "running",
        5.0,
        None,
        None,
    );
    for index in 0..3 {
        insert_runtime(
            &connection,
            &format!("old-{index}"),
            &format!("operator-old-{index}"),
            "claude",
            "operator",
            None,
            None,
            None,
            "archived",
            1.0,
            Some(f64::from(index)),
            None,
        );
    }
    drop(connection);
    let client = RegistryClient::new("operator", paths);
    let snapshot = client.load(&[]);
    assert_eq!(snapshot.archived_count, 3);
    assert_eq!(
        snapshot.archived_count,
        client.load_archived().unwrap().len()
    );
}

#[test]
fn mcp_inventory_merges_current_provider_registries_without_secret_values() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        &paths.hermes_config,
        "mcp_servers:\n  shared:\n    command: [secret-hermes, TOP_SECRET]\n",
    );
    write(
        &paths.claude_config,
        r#"{
          "projects": {
            "/workspace/project": {
              "mcpServers": {
                "shared": {"command":"secret-claude","env":{"TOKEN":"TOP_SECRET"}},
                "claude-only": {"url":"https://secret.invalid/mcp?token=TOP_SECRET"}
              }
            }
          }
        }"#,
    );
    write(
        &paths.codex_config,
        r#"[mcp_servers.shared]
command = "secret-codex"
args = ["TOP_SECRET"]

[mcp_servers."codex-only"]
url = "https://secret.invalid/mcp?token=TOP_SECRET"
"#,
    );
    write(
        &paths.opencode_config,
        r#"{
          // OpenCode accepts JSONC comments and trailing commas.
          "mcp": {
            "shared": {"type":"local","command":["secret-opencode","TOP_SECRET"]},
            "disabled-one": {"type":"remote","url":"https://secret.invalid","enabled":false},
          },
        }"#,
    );

    let snapshot = RegistryClient::new("operator", paths).load_library();
    let shared = snapshot
        .mcp_servers
        .iter()
        .find(|record| record.name == "shared")
        .unwrap();
    assert_eq!(
        shared.sources,
        vec!["Claude", "Codex", "Hermes", "OpenCode"]
    );
    assert_eq!(shared.transport, "stdio");
    assert_eq!(shared.status, "configured");
    assert!(snapshot.mcp_servers.iter().any(|record| {
        record.name == "claude-only" && record.sources == ["Claude"] && record.transport == "http"
    }));
    assert!(snapshot.mcp_servers.iter().any(|record| {
        record.name == "codex-only" && record.sources == ["Codex"] && record.transport == "http"
    }));
    assert!(snapshot.mcp_servers.iter().any(|record| {
        record.name == "disabled-one"
            && record.sources == ["OpenCode"]
            && record.status == "disabled"
    }));

    let public_json = serde_json::to_string(&snapshot.mcp_servers).unwrap();
    for secret in [
        "TOP_SECRET",
        "secret.invalid",
        "secret-hermes",
        "secret-claude",
        "secret-codex",
        "secret-opencode",
    ] {
        assert!(!public_json.contains(secret), "leaked {secret}");
    }
}

#[test]
fn loading_again_reflects_replaced_mcp_configuration() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let client = RegistryClient::new("operator", paths.clone());
    write(
        &paths.hermes_config,
        "mcp_servers:\n  before-refresh:\n    command: [server]\n",
    );
    let first = client.load_library();
    assert_eq!(first.mcp_servers[0].name, "before-refresh");

    write(
        &paths.hermes_config,
        "mcp_servers:\n  after-refresh:\n    url: https://example.invalid/mcp\n",
    );
    let refreshed = client.load_library();
    assert_eq!(refreshed.mcp_servers[0].name, "after-refresh");
    assert_eq!(refreshed.mcp_servers[0].transport, "http");
    assert!(
        refreshed
            .mcp_servers
            .iter()
            .all(|record| record.name != "before-refresh")
    );
}

#[test]
fn malformed_provider_mcp_source_does_not_hide_healthy_sources() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(&paths.claude_config, "{broken json");
    write(
        &paths.hermes_config,
        "mcp_servers:\n  healthy:\n    command: [server]\n",
    );

    let snapshot = RegistryClient::new("operator", paths).load_library();
    assert_eq!(snapshot.mcp_servers[0].name, "healthy");
    assert!(
        snapshot
            .warnings
            .iter()
            .any(|warning| { warning.starts_with("MCP inventory (Claude):") })
    );
}

#[test]
fn skills_are_one_row_per_name_with_merged_sources() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(
        paths.hermes_skills.join("shared/SKILL.md"),
        "secret contents",
    );
    write(
        paths.hermes_skills.join("shared/DESCRIPTION.md"),
        "duplicate manifest",
    );
    write(paths.claude_skills.join("shared/SKILL.md"), "claude");
    write(paths.codex_skills.join("direct/DESCRIPTION.md"), "codex");
    write(
        paths.codex_skills.join("plugins/nested/SKILL.md"),
        "nested codex",
    );
    write(
        paths.codex_skills.join("plugins/deeper/ignored/SKILL.md"),
        "too deep",
    );

    let snapshot = RegistryClient::new("operator", paths).load_library();
    let identities: Vec<_> = snapshot
        .skills
        .iter()
        .map(|skill| {
            (
                skill.name.as_str(),
                skill
                    .sources
                    .iter()
                    .map(|source| source.letter)
                    .collect::<String>(),
            )
        })
        .collect();
    // One row per name; the letters are ordered C X H S.
    assert_eq!(
        identities,
        vec![
            ("direct", "X".into()),
            ("nested", "X".into()),
            ("shared", "CH".into())
        ]
    );
    // Only the frontmatter is read: a SKILL.md without one has no
    // description; a Hermes DESCRIPTION.md gives its first line.
    let description = |name: &str| {
        snapshot
            .skills
            .iter()
            .find(|skill| skill.name == name)
            .and_then(|skill| skill.description.clone())
    };
    assert_eq!(description("direct").as_deref(), Some("codex"));
    assert_eq!(description("nested"), None);
}

#[test]
fn malformed_present_sources_are_isolated_as_warnings() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    write(&paths.runtime_db, "not a sqlite database");
    write(&paths.hermes_config, "mcp_servers: [unterminated");
    write(
        paths.hermes_skills.join("healthy/SKILL.md"),
        "still discovered",
    );

    let (snapshot, library) = load_all(
        &RegistryClient::new("operator", paths),
        &["live-anyway".into()],
    );
    assert_eq!(snapshot.runtimes.len(), 1);
    assert_eq!(snapshot.runtimes[0].name, "live-anyway");
    assert_eq!(library.skills.len(), 1);
    assert_eq!(library.skills[0].name, "healthy");
    assert!(library.mcp_servers.is_empty());
    assert!(
        snapshot
            .warnings
            .iter()
            .any(|warning| warning.starts_with("runtime registry:"))
    );
    assert!(
        library
            .warnings
            .iter()
            .any(|warning| warning.starts_with("MCP inventory (Hermes):"))
    );
}

#[test]
fn injected_paths_are_used_instead_of_process_home() {
    let temp = TempDir::new().unwrap();
    let alternate = TempDir::new().unwrap();
    let mut injected = paths(&temp);
    injected.hermes_config = alternate.path().join("custom-hermes/config.yaml");
    injected.agent_catalog = alternate.path().join("custom-agents");
    write(
        &injected.hermes_config,
        "mcp_servers:\n  injected:\n    command: [server]\n",
    );
    write(
        injected.agent_catalog.join("custom/agent.yaml"),
        "id: custom-agent\nname: Custom\nversion: 1.0.0\ndescription: Injected\nscope: [operator]\nprompt: prompt.md\n",
    );
    write(injected.agent_catalog.join("custom/prompt.md"), "prompt");

    let (_, library) = load_all(&RegistryClient::new("operator", injected), &[]);
    assert_eq!(library.mcp_servers[0].name, "injected");
    assert_eq!(library.agents[0].id, "custom-agent");
}

#[test]
fn public_mcp_record_has_no_place_for_secret_configuration() {
    let fields = serde_json::to_value(data::CapabilityRecord {
        report: None,
        name: "example".into(),
        sources: vec!["Hermes".into()],
        transport: "stdio".into(),
        status: "configured".into(),
        toolkits: Vec::new(),
        configs: vec![data::McpConfig {
            source: "Hermes".into(),
            file: "~/.hermes/config.yaml".into(),
            key: "mcp_servers.example".into(),
        }],
    })
    .unwrap();
    let keys: Vec<_> = fields
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "configs",
            "name",
            "sources",
            "status",
            "toolkits",
            "transport"
        ]
    );
    let config: Vec<_> = fields["configs"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(config, vec!["file", "key", "source"]);
}

#[test]
fn path_builder_is_pure_and_predictable() {
    let home = PathBuf::from("/tmp/example-home");
    let paths = RegistryPaths::for_home(&home, "/catalog", "/registry");
    assert_eq!(paths.runtime_db, home.join(".agentik/runtime.db"));
    assert_eq!(paths.control_db, home.join(".agentik/control.db"));
    assert_eq!(paths.hermes_state_db, home.join(".hermes/state.db"));
    assert_eq!(paths.claude_config, home.join(".claude.json"));
    assert_eq!(paths.codex_config, home.join(".codex/config.toml"));
    assert_eq!(
        paths.opencode_config,
        home.join(".config/opencode/opencode.jsonc")
    );
    assert_eq!(
        paths.opencode_config_fallback,
        home.join(".config/opencode/opencode.json")
    );
    assert_eq!(
        paths.os_assignments,
        home.join(".agentik/os-assignments.yaml")
    );
    assert_eq!(paths.agent_catalog, PathBuf::from("/catalog"));
    assert_eq!(paths.os_registry, PathBuf::from("/registry"));
}

#[test]
fn discovery_builds_a_client_without_touching_the_filesystem() {
    let client = RegistryClient::discover("operator");
    assert_eq!(client.environment, "operator");
    assert_eq!(
        client
            .paths
            .runtime_db
            .file_name()
            .and_then(|name| name.to_str()),
        Some("runtime.db")
    );
    assert_eq!(
        client
            .paths
            .control_db
            .file_name()
            .and_then(|name| name.to_str()),
        Some("control.db")
    );
}

#[test]
fn provider_and_composio_readiness_use_injected_paths() {
    let temp = TempDir::new().unwrap();
    let mut paths = paths(&temp);
    let binaries = temp.path().join("bin");
    fs::create_dir_all(&binaries).unwrap();
    for name in ["hermes", "claude", "codex", "opencode", "composio"] {
        let executable = binaries.join(name);
        fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    }
    paths.executable_paths = vec![binaries];
    write(&paths.hermes_config, "mcp_servers: {}\n");
    write(&paths.hermes_env, "OPENROUTER_API_KEY=fake-test-value\n");
    write(
        &paths.claude_credentials,
        r#"{"claudeAiOauth":{"accessToken":"claude-test"}}"#,
    );
    write(
        &paths.codex_auth,
        r#"{"tokens":{"access_token":"codex-test"}}"#,
    );
    write(&paths.composio_auth, "{\"api_key\":\"test-key\"}\n");
    write(
        &paths.composio_inventory,
        "{\"schema_version\":1,\"authenticated\":true,\"toolkits\":[{\"name\":\"github\",\"status\":\"active\",\"connections\":1}]}\n",
    );

    let (snapshot, library) = load_all(&RegistryClient::new("operator", paths.clone()), &[]);
    // The unlock agent needs its Hermes profile, which this home lacks.
    assert!(
        snapshot
            .providers
            .iter()
            .filter(|provider| provider.id != "unlock")
            .all(|provider| provider.installed && provider.configured)
    );
    assert!(library.mcp_servers.iter().any(|record| {
        record.name == "Composio"
            && record.transport == "CLI · link/tools list"
            && record.status == "connected"
            && record.toolkits.len() == 1
            && record.toolkits[0].name == "github"
    }));

    write(&paths.composio_auth, "{\"api_key\":null,\"org_id\":null}\n");
    let (_, library) = load_all(&RegistryClient::new("mission", paths), &[]);
    assert!(
        library
            .mcp_servers
            .iter()
            .any(|record| { record.name == "Composio" && record.status == "setup-required" })
    );
}

#[test]
fn topology_snapshot_exposes_only_redacted_profile_health() {
    let temp = TempDir::new().unwrap();
    let mut paths = paths(&temp);
    paths.topology_status = temp.path().join("topology-status.json");
    write(
        &paths.topology_status,
        r#"{
          "schema_version": 1,
          "profiles": [{
            "profile_id": "mission",
            "display_name": "Mission",
            "runtime_driver": "linux-user",
            "linux_user": "mission",
            "workspace_exists": true,
            "hermes_state_exists": true,
            "rmux_sessions": 7,
            "gateway_state": "running",
            "discord_state": "connected",
            "runtime_identity_matches": true
          }]
        }"#,
    );
    let snapshot = RegistryClient::new("operator", paths).load(&[]);
    assert_eq!(snapshot.profiles.len(), 1);
    let profile = &snapshot.profiles[0];
    assert_eq!(profile.profile_id, "mission");
    assert_eq!(profile.rmux_sessions, Some(7));
    assert_eq!(profile.discord_state.as_deref(), Some("connected"));
}

#[test]
fn providers_distinguish_missing_installation_from_missing_setup() {
    let temp = TempDir::new().unwrap();
    let mut paths = paths(&temp);
    let binaries = temp.path().join("bin");
    fs::create_dir_all(&binaries).unwrap();
    let hermes = binaries.join("hermes");
    fs::write(&hermes, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&hermes, fs::Permissions::from_mode(0o755)).unwrap();
    paths.executable_paths = vec![binaries];

    let snapshot = RegistryClient::new("operator", paths).load(&[]);
    let hermes = snapshot
        .providers
        .iter()
        .find(|row| row.id == "hermes")
        .unwrap();
    let openrouter = snapshot
        .providers
        .iter()
        .find(|row| row.id == "openrouter")
        .unwrap();
    let codex = snapshot
        .providers
        .iter()
        .find(|row| row.id == "codex")
        .unwrap();
    assert!(hermes.installed && !hermes.configured);
    assert!(openrouter.installed && !openrouter.configured);
    assert!(!codex.installed && !codex.configured);
}

#[test]
fn provider_readiness_requires_real_claude_and_codex_credentials() {
    let temp = TempDir::new().unwrap();
    let mut paths = paths(&temp);
    let binaries = temp.path().join("bin");
    fs::create_dir_all(&binaries).unwrap();
    for name in ["claude", "codex"] {
        let binary = binaries.join(name);
        fs::write(&binary, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    }
    paths.executable_paths = vec![binaries];

    let snapshot = RegistryClient::new("operator", paths.clone()).load(&[]);
    assert!(
        snapshot
            .providers
            .iter()
            .find(|row| row.id == "claude")
            .unwrap()
            .installed
    );
    assert!(
        !snapshot
            .providers
            .iter()
            .find(|row| row.id == "claude")
            .unwrap()
            .configured
    );
    assert!(
        snapshot
            .providers
            .iter()
            .find(|row| row.id == "codex")
            .unwrap()
            .installed
    );
    assert!(
        !snapshot
            .providers
            .iter()
            .find(|row| row.id == "codex")
            .unwrap()
            .configured
    );

    write(
        &paths.claude_credentials,
        r#"{"claudeAiOauth":{"accessToken":"claude-test"}}"#,
    );
    write(
        &paths.codex_auth,
        r#"{"tokens":{"access_token":"codex-test"}}"#,
    );
    let snapshot = RegistryClient::new("operator", paths).load(&[]);
    assert!(
        snapshot
            .providers
            .iter()
            .find(|row| row.id == "claude")
            .unwrap()
            .configured
    );
    assert!(
        snapshot
            .providers
            .iter()
            .find(|row| row.id == "codex")
            .unwrap()
            .configured
    );
}

#[test]
fn live_pane_facts_identify_unmanaged_sessions_and_replace_stale_status() {
    use data::{PANE_FACTS_FORMAT, apply_pane_facts, infer_session_kind, parse_pane_facts};

    assert_eq!(PANE_FACTS_FORMAT.split('\t').count(), 11);
    // Current listings carry the pane id; it survives a start command with tabs.
    let current =
        parse_pane_facts("fresh\t0\t10\t9\t/tmp\tclaude\t0\t0\t0\t%42\t\"claude\targ\"\n");
    assert_eq!(current["fresh"].pane_id, "%42");
    assert_eq!(current["fresh"].start_command, "claude\targ");
    let listing = concat!(
        "work\t0\t1000\t900\t/srv/app\t2.1.3\t1\t1\t1\t\"/usr/bin/env X=1 /home/a/.local/bin/claude --flag\"\n",
        "work\t0\t1090\t900\t/srv/app\tzsh\t0\t0\t0\t\"\"\n",
        "scratch\t0\t500\t400\t/tmp\t-zsh\t0\t0\t0\t\"\"\n",
        "gone\t1\t700\t600\t/tmp\t\t0\t0\t0\t\"hermes --provider openrouter\"\n",
        "broken line\n",
        "old\t0\t1\t1\t/tmp\tzsh\t\"seven fields only\"\n",
    );
    let facts = parse_pane_facts(listing);
    assert_eq!(facts.len(), 3);
    // Screen ownership comes from the primary pane, like identity.
    assert!(facts["work"].alternate && facts["work"].mouse && facts["work"].mouse_sgr);
    assert!(!facts["work"].runs_shell());
    assert!(facts["scratch"].runs_shell() && !facts["scratch"].alternate);
    assert_eq!(facts["work"].activity, 1090.0);
    assert!(!facts["work"].dead && facts["gone"].dead);

    let temp = TempDir::new().unwrap();
    let client = RegistryClient::new(
        "agentik",
        RegistryPaths::for_home(
            temp.path(),
            temp.path().join("agents"),
            temp.path().join("os"),
        ),
    );
    let live = ["work", "scratch", "gone"].map(String::from);
    let mut snapshot = client.load(&live);
    assert!(
        snapshot
            .runtimes
            .iter()
            .all(|runtime| runtime.kind == "unmanaged")
    );

    apply_pane_facts(&mut snapshot, &facts, 1100.0);
    let by_name = |name: &str| {
        snapshot
            .runtimes
            .iter()
            .find(|runtime| runtime.name == name)
            .unwrap()
    };
    assert_eq!(by_name("work").kind, "claude");
    assert_eq!(by_name("work").status, "working");
    assert_eq!(by_name("work").cwd, "/srv/app");
    assert_eq!(by_name("scratch").kind, "shell");
    assert_eq!(by_name("scratch").status, "idle");
    assert_eq!(by_name("gone").kind, "openrouter");
    assert_eq!(by_name("gone").status, "exited");
    // Newest session first, and the order does not depend on output activity.
    assert_eq!(snapshot.runtimes[0].name, "work");

    assert_eq!(
        infer_session_kind("/opt/bin/codex resume abc", "node"),
        "codex"
    );
    assert_eq!(infer_session_kind("", "-zsh"), "shell");
    assert_eq!(infer_session_kind("htop", "htop"), "htop");
    // Claude Code's version-number process name: a probable agent, also
    // under a shell start (STEP4-SPEC §2.3).
    assert_eq!(infer_session_kind("/x/run-thing", "2.1.3"), "agent");
    assert_eq!(infer_session_kind("-zsh", "2.1.31"), "agent");
    assert_eq!(infer_session_kind("/x/run-thing", "@!"), "terminal");
    // Pi is a provider; pip is not.
    assert_eq!(infer_session_kind("pi", "pi"), "pi");
    assert_eq!(
        infer_session_kind("/usr/local/bin/pi --resume", "node"),
        "pi"
    );
    assert_eq!(infer_session_kind("pip install x", "pip"), "pip");
    // External sessions say so.
    assert_eq!(by_name("work").source, data::Source::External);
}

fn project_names(snapshot: &data::RegistrySnapshot) -> Vec<&str> {
    let mut names = snapshot
        .objects
        .iter()
        .map(|object| object.name.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names
}

#[test]
fn project_folders_are_detected_without_any_registration() {
    use data::{DETECTED_STATUS, apply_pane_facts, parse_pane_facts, project_roots};

    let temp = TempDir::new().unwrap();
    let home = temp.path();
    let root = home.join("projects");
    // A git repository with two stacks; its inner package is not a project.
    write(root.join("alpha/.git/HEAD"), "ref: refs/heads/feature/x\n");
    write(root.join("alpha/Cargo.toml"), "[package]\n");
    write(root.join("alpha/package.json"), "{}");
    write(root.join("alpha/packages/inner/package.json"), "{}");
    write(root.join("beta/pyproject.toml"), "");
    // A grouping folder: its children are checked once, no deeper.
    write(root.join("clients/gamma/go.mod"), "");
    write(root.join("clients/loose/deep/package.json"), "{}");
    // Never projects: hidden folders, dependency folders, plain files.
    write(root.join(".cache/.git/HEAD"), "ref: refs/heads/main\n");
    write(root.join("node_modules/pkg/package.json"), "{}");
    write(root.join("notes.txt"), "not a folder");
    // A worktree points at its git directory through a `.git` file.
    write(
        root.join("alpha/.git/worktrees/wt/HEAD"),
        "0123456789abcdef\n",
    );
    write(
        root.join("wt/.git"),
        &format!(
            "gitdir: {}\n",
            root.join("alpha/.git/worktrees/wt").display()
        ),
    );
    std::os::unix::fs::symlink(root.join("beta"), root.join("beta-link")).unwrap();

    assert_eq!(project_roots(None, home), vec![root.clone()]);
    let mut paths = paths(&temp);
    paths.project_roots = project_roots(None, home);
    let client = RegistryClient::new("agentik", paths);
    let live = ["in-alpha", "elsewhere"].map(String::from);
    let mut snapshot = client.load(&live);

    assert_eq!(
        project_names(&snapshot),
        ["alpha", "beta", "clients/gamma", "wt"]
    );
    let alpha = snapshot
        .objects
        .iter()
        .find(|object| object.name == "alpha")
        .unwrap();
    assert_eq!(alpha.kind, "project");
    assert_eq!(alpha.status, DETECTED_STATUS);
    assert_eq!(alpha.metadata["stack"], serde_json::json!(["Rust", "Node"]));
    assert_eq!(alpha.metadata["branch"], "feature/x");
    assert_eq!(
        alpha.path.as_deref(),
        Some(root.join("alpha").to_str().unwrap())
    );
    let by_name = |name: &str| {
        snapshot
            .objects
            .iter()
            .find(|object| object.name == name)
            .unwrap()
            .metadata
            .clone()
    };
    assert_eq!(by_name("wt")["branch"], "detached 0123456");
    assert_eq!(by_name("beta")["git"], false);
    assert_eq!(by_name("beta")["branch"], serde_json::Value::Null);

    // Sessions join the deepest project that contains their directory.
    let listing = format!(
        "in-alpha\t0\t10\t5\t{}\tnode\t0\t0\t0\t\"claude\"\n\
         elsewhere\t0\t10\t5\t{}\tzsh\t0\t0\t0\t\"\"\n",
        root.join("alpha/packages/inner").display(),
        home.display(),
    );
    apply_pane_facts(&mut snapshot, &parse_pane_facts(&listing), 20.0);
    let project = |name: &str| {
        snapshot
            .runtimes
            .iter()
            .find(|runtime| runtime.name == name)
            .unwrap()
            .project
            .clone()
    };
    assert_eq!(project("in-alpha").as_deref(), Some("alpha"));
    assert_eq!(project("elsewhere"), None);

    // The scan is cached between refreshes and redone on demand.
    write(root.join("delta/Gemfile"), "");
    assert!(!project_names(&client.load(&[])).contains(&"delta"));
    client.forget_detected_projects();
    assert!(project_names(&client.load(&[])).contains(&"delta"));
}

#[test]
fn configured_project_roots_replace_the_conventional_ones() {
    use data::{merge_detected_projects, project_roots};

    let temp = TempDir::new().unwrap();
    let home = temp.path();
    for folder in ["projects", "work/clients", "lab", "elsewhere"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    let config = format!(
        "environment: agentik\nprojects_root: ~/work/clients\nproject_roots:\n  - ~/lab\n  - {}\n  - ~/missing\n  - ~/lab\n",
        home.join("elsewhere").display()
    );
    assert_eq!(
        project_roots(Some(&config), home),
        [
            home.join("work/clients"),
            home.join("lab"),
            home.join("elsewhere")
        ]
    );
    // An unreadable config falls back to the conventional folders.
    assert_eq!(
        project_roots(Some(": not yaml ["), home),
        vec![home.join("projects")]
    );
    assert!(project_roots(None, &home.join("nobody")).is_empty());

    // A project registered in control.db is not listed a second time.
    write(home.join("lab/kept/.git/HEAD"), "ref: refs/heads/main\n");
    write(home.join("lab/fresh/.git/HEAD"), "ref: refs/heads/main\n");
    let detected = data::discover_projects(&[home.join("lab")], "agentik");
    assert_eq!(detected.len(), 2);
    let mut registered = detected
        .iter()
        .find(|object| object.name == "kept")
        .unwrap()
        .clone();
    registered.id = "project-1".into();
    registered.status = "active".into();
    registered.metadata = serde_json::json!({});
    let mut objects = vec![registered];
    merge_detected_projects(&mut objects, detected);
    assert_eq!(
        objects
            .iter()
            .map(|object| (object.name.as_str(), object.status.as_str()))
            .collect::<Vec<_>>(),
        [("kept", "active"), ("fresh", "detected")]
    );
}

#[test]
fn hermes_skill_categories_and_linked_skills_are_listed_as_skills() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    // Hermes: category/skill/SKILL.md, with a description per category.
    write(paths.hermes_skills.join("apple/DESCRIPTION.md"), "Apple");
    write(paths.hermes_skills.join("apple/notes/SKILL.md"), "notes");
    write(paths.hermes_skills.join("apple/mail/SKILL.md"), "mail");
    write(paths.hermes_skills.join("devops/deploy/SKILL.md"), "deploy");
    write(
        paths.hermes_skills.join("legacy/DESCRIPTION.md"),
        "flat skill",
    );
    // A skill shared between CLIs is usually a symlink.
    write(temp.path().join("store/browser/SKILL.md"), "browser");
    fs::create_dir_all(&paths.shared_skills).unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("store/browser"),
        paths.shared_skills.join("browser"),
    )
    .unwrap();

    let snapshot = RegistryClient::new("agentik", paths).load_library();
    let skills = snapshot
        .skills
        .iter()
        .map(|skill| (skill.name.as_str(), skill.sources[0].source.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        skills,
        [
            ("browser", "shared"),
            ("deploy", "hermes"),
            ("legacy", "hermes"),
            ("mail", "hermes"),
            ("notes", "hermes"),
        ]
    );
}

#[test]
fn claude_code_signed_in_through_the_macos_keychain_is_ready() {
    let temp = TempDir::new().unwrap();
    let mut paths = paths(&temp);
    let bin = temp.path().join("bin");
    write(bin.join("claude"), "#!/bin/sh\n");
    fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    paths.executable_paths = vec![bin];
    let ready = |paths: &RegistryPaths| {
        RegistryClient::new("agentik", paths.clone())
            .load(&[])
            .providers
            .into_iter()
            .find(|provider| provider.id == "claude")
            .unwrap()
            .configured
    };
    assert!(!ready(&paths));
    // No credentials file on macOS: the signed-in account is the evidence.
    write(
        &paths.claude_config,
        r#"{"oauthAccount":{"accountUuid":"0000"}}"#,
    );
    assert!(ready(&paths));
}

#[test]
fn session_titles_are_read_when_the_registry_has_them() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let runtime = runtime_db(&paths.runtime_db, true);
    for (id, name) in [("RT-T", "operator-titled"), ("RT-U", "operator-plain")] {
        insert_runtime(
            &runtime, id, name, "claude", "operator", None, None, None, "running", 10.0, None, None,
        );
    }
    // A legacy registry without the column still loads, untitled.
    let snapshot = RegistryClient::new("operator", paths.clone()).load(&[]);
    assert!(snapshot.runtimes.iter().all(|item| item.title.is_none()));

    runtime
        .execute_batch(
            "ALTER TABLE runtime_sessions ADD COLUMN title TEXT;
             UPDATE runtime_sessions SET title='Ship the release' WHERE id='RT-T';
             UPDATE runtime_sessions SET title='   ' WHERE id='RT-U';",
        )
        .unwrap();
    let snapshot = RegistryClient::new("operator", paths).load(&[]);
    let titled = snapshot
        .runtimes
        .iter()
        .find(|item| item.id == "RT-T")
        .unwrap();
    assert_eq!(titled.title.as_deref(), Some("Ship the release"));
    assert_eq!(titled.display_name(), "Ship the release");
    assert_eq!(titled.name, "operator-titled");
    let plain = snapshot
        .runtimes
        .iter()
        .find(|item| item.id == "RT-U")
        .unwrap();
    assert_eq!(plain.title, None);
    assert_eq!(plain.display_name(), "operator-plain");
}

#[test]
fn session_branches_are_read_from_the_repository_containing_the_cwd() {
    let temp = TempDir::new().unwrap();
    write(
        temp.path().join("repo/.git/HEAD"),
        "ref: refs/heads/feature/y\n",
    );
    fs::create_dir_all(temp.path().join("repo/src/deep")).unwrap();
    fs::create_dir_all(temp.path().join("plain")).unwrap();
    let runtime = |name: &str, cwd: PathBuf, live: bool, native: Option<&str>| {
        serde_json::from_value::<data::RuntimeRecord>(serde_json::json!({
            "id": name, "name": name, "kind": "claude", "environment": "operator",
            "client": null, "project": null, "mission": null,
            "native_session": native, "rmux_session": name,
            "cwd": cwd.display().to_string(), "status": "interrupted",
            "created_at": 1.0, "last_activity": 1.0, "tokens": 0,
            "managed": true, "live": live,
        }))
        .unwrap()
    };
    let deep = temp.path().join("repo/src/deep");
    let runtimes = vec![
        runtime("in-repo", deep.clone(), false, Some("native-1")),
        runtime("outside", temp.path().join("plain"), true, None),
    ];
    let branches = data::cwd_branches(&runtimes);
    assert_eq!(
        branches
            .get(&deep.display().to_string())
            .map(String::as_str),
        Some("feature/y")
    );
    assert_eq!(branches.len(), 1);
    // Enter resumes only a session that is not live and has a provider session.
    assert!(runtimes[0].resumable());
    assert!(!runtimes[1].resumable());
}

// ------------------------------------------------------------ step 3 signals

fn add_signal_columns(connection: &Connection) {
    connection
        .execute_batch(
            "ALTER TABLE runtime_sessions ADD COLUMN signal TEXT;
             ALTER TABLE runtime_sessions ADD COLUMN signal_reason TEXT;
             ALTER TABLE runtime_sessions ADD COLUMN signal_at REAL;
             ALTER TABLE runtime_sessions ADD COLUMN signal_source TEXT;
             ALTER TABLE runtime_sessions ADD COLUMN seen_at REAL;",
        )
        .unwrap();
}

fn set_signal(connection: &Connection, id: &str, state: &str, reason: &str, at: f64, source: &str) {
    connection
        .execute(
            "UPDATE runtime_sessions SET signal=?1, signal_reason=?2, signal_at=?3, signal_source=?4 WHERE id=?5",
            params![state, reason, at, source, id],
        )
        .unwrap();
}

#[test]
fn signal_columns_are_read_when_present_and_absent_on_a_legacy_schema() {
    // A legacy schema: no columns, no signals, and it says so.
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let connection = runtime_db(&paths.runtime_db, true);
    insert_runtime(
        &connection,
        "RT-A",
        "operator-a",
        "claude",
        "operator",
        None,
        None,
        None,
        "running",
        5.0,
        None,
        None,
    );
    drop(connection);
    let snapshot = RegistryClient::new("operator", paths).load(&["operator-a".into()]);
    assert!(!snapshot.signal_columns);
    assert_eq!(snapshot.runtimes[0].signal, None);
    assert_eq!(snapshot.runtimes[0].seen_at, None);
    assert_eq!(snapshot.runtimes[0].signal_stamp, None);

    // The step-3 schema.
    let temp = TempDir::new().unwrap();
    let paths = self::paths(&temp);
    let connection = runtime_db(&paths.runtime_db, true);
    add_signal_columns(&connection);
    for (id, activity) in [("RT-W", 9.0), ("RT-D", 8.0), ("RT-X", 7.0)] {
        insert_runtime(
            &connection,
            id,
            &format!("operator-{id}"),
            "claude",
            "operator",
            None,
            None,
            None,
            "running",
            activity,
            None,
            None,
        );
    }
    insert_runtime(
        &connection,
        "RT-OLD",
        "operator-old",
        "claude",
        "operator",
        None,
        None,
        None,
        "archived",
        3.0,
        Some(10.0),
        None,
    );
    set_signal(
        &connection,
        "RT-W",
        "waiting",
        "allow Bash(git push)?",
        100.0,
        "claude",
    );
    set_signal(&connection, "RT-D", "attention", "done", 90.0, "codex");
    set_signal(&connection, "RT-X", "thinking", "whatever", 80.0, "hermes");
    set_signal(&connection, "RT-OLD", "waiting", "stale", 70.0, "claude");
    connection
        .execute(
            "UPDATE runtime_sessions SET seen_at=95.0 WHERE id='RT-D'",
            [],
        )
        .unwrap();
    drop(connection);

    let client = RegistryClient::new("operator", paths);
    let live = ["operator-RT-W", "operator-RT-D", "operator-RT-X"].map(String::from);
    let snapshot = client.load(&live);
    assert!(snapshot.signal_columns);
    let by_id = |id: &str| {
        snapshot
            .runtimes
            .iter()
            .find(|runtime| runtime.id == id)
            .unwrap()
    };
    let waiting = by_id("RT-W").signal.clone().expect("waiting signal");
    assert_eq!(waiting.state, data::SignalState::Waiting);
    assert_eq!(waiting.reason, "allow Bash(git push)?");
    assert_eq!(waiting.at, 100.0);
    assert_eq!(waiting.source, "claude");
    // RMUX truth is untouched by the signal.
    assert_eq!(by_id("RT-W").status, "running");
    let done = by_id("RT-D").signal.clone().expect("attention signal");
    assert_eq!(done.state, data::SignalState::Attention);
    assert_eq!(by_id("RT-D").seen_at, Some(95.0));
    assert_eq!(by_id("RT-D").signal_stamp, Some(("codex".into(), 90.0)));
    // An unknown value is not a signal, but the hook still ran.
    assert_eq!(by_id("RT-X").signal, None);
    assert_eq!(by_id("RT-X").signal_stamp, Some(("hermes".into(), 80.0)));
    // Archived rows carry none.
    let archived = client.load_archived().unwrap();
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].signal, None);
}

#[test]
fn seen_marks_are_written_with_a_busy_timeout_and_never_block() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let connection = runtime_db(&paths.runtime_db, true);
    add_signal_columns(&connection);
    insert_runtime(
        &connection,
        "RT-A",
        "operator-a",
        "claude",
        "operator",
        None,
        None,
        None,
        "running",
        5.0,
        None,
        None,
    );
    drop(connection);
    let seen = |db: &Path| -> Option<f64> {
        Connection::open(db)
            .unwrap()
            .query_row(
                "SELECT seen_at FROM runtime_sessions WHERE id='RT-A'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };

    data::write_seen(&paths.runtime_db, "RT-A", 200.0).unwrap();
    assert_eq!(seen(&paths.runtime_db), Some(200.0));
    // MAX keeps the newer mark.
    data::write_seen(&paths.runtime_db, "RT-A", 150.0).unwrap();
    assert_eq!(seen(&paths.runtime_db), Some(200.0));
    data::write_seen(&paths.runtime_db, "RT-A", 250.0).unwrap();
    assert_eq!(seen(&paths.runtime_db), Some(250.0));

    // A locked database: an error within 300 ms, never a wait.
    let holder = Connection::open(&paths.runtime_db).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    let started = std::time::Instant::now();
    let result = data::write_seen(&paths.runtime_db, "RT-A", 300.0);
    assert!(result.is_err());
    assert!(
        started.elapsed() < std::time::Duration::from_millis(300),
        "{:?}",
        started.elapsed()
    );
    holder.execute_batch("ROLLBACK;").unwrap();
    drop(holder);
    assert_eq!(seen(&paths.runtime_db), Some(250.0));

    // A legacy schema is a quiet no-op, and nothing is added to it.
    let legacy = TempDir::new().unwrap();
    let legacy_paths = self::paths(&legacy);
    let connection = runtime_db(&legacy_paths.runtime_db, true);
    insert_runtime(
        &connection,
        "RT-A",
        "operator-a",
        "claude",
        "operator",
        None,
        None,
        None,
        "running",
        5.0,
        None,
        None,
    );
    drop(connection);
    data::write_seen(&legacy_paths.runtime_db, "RT-A", 200.0).unwrap();
    let columns: i64 = Connection::open(&legacy_paths.runtime_db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('runtime_sessions') WHERE name='seen_at'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(columns, 0);
    // A missing database is an error, and is never created.
    let missing = legacy.path().join("absent/runtime.db");
    assert!(data::write_seen(&missing, "RT-A", 1.0).is_err());
    assert!(!missing.exists());
}

#[test]
fn an_answer_typed_through_agk_clears_only_an_older_waiting_signal() {
    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let connection = runtime_db(&paths.runtime_db, true);
    add_signal_columns(&connection);
    insert_runtime(
        &connection,
        "RT-A",
        "operator-a",
        "claude",
        "operator",
        None,
        None,
        None,
        "running",
        5.0,
        None,
        None,
    );
    let read = |db: &Path| -> (Option<String>, Option<f64>, Option<String>) {
        Connection::open(db)
            .unwrap()
            .query_row(
                "SELECT signal, signal_at, signal_source FROM runtime_sessions WHERE id='RT-A'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    };
    // An older question is cleared and stamped `agk`.
    set_signal(
        &connection,
        "RT-A",
        "waiting",
        "allow Bash(make)?",
        100.0,
        "claude",
    );
    data::clear_answered(&paths.runtime_db, "RT-A", 150.0).unwrap();
    assert_eq!(
        read(&paths.runtime_db),
        (None, Some(150.0), Some("agk".into()))
    );
    // A newer question, or a turn end, is kept.
    set_signal(
        &connection,
        "RT-A",
        "waiting",
        "allow Bash(ls)?",
        200.0,
        "claude",
    );
    data::clear_answered(&paths.runtime_db, "RT-A", 150.0).unwrap();
    assert_eq!(read(&paths.runtime_db).0.as_deref(), Some("waiting"));
    set_signal(&connection, "RT-A", "attention", "done", 210.0, "claude");
    data::clear_answered(&paths.runtime_db, "RT-A", 300.0).unwrap();
    assert_eq!(read(&paths.runtime_db).0.as_deref(), Some("attention"));
    drop(connection);
    // A locked database fails fast, like write_seen.
    let holder = Connection::open(&paths.runtime_db).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    let started = std::time::Instant::now();
    assert!(data::clear_answered(&paths.runtime_db, "RT-A", 400.0).is_err());
    assert!(started.elapsed() < std::time::Duration::from_millis(300));
    holder.execute_batch("ROLLBACK;").unwrap();
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn mcp_log(root: &Path, project: &str, server: &str, file: &str, lines: &[&str]) -> PathBuf {
    let path = root
        .join(project)
        .join(format!("mcp-logs-{server}"))
        .join(file);
    write(&path, &(lines.join("\n") + "\n"));
    path
}

#[test]
fn mcp_reports_come_from_the_newest_claude_log_per_server() {
    use data::{McpOutcome, classify_mcp_log_line, load_mcp_reports, mcp_log_name};

    assert_eq!(mcp_log_name("claude.ai Gmail"), "claude-ai-Gmail");
    assert_eq!(mcp_log_name("chrome-devtools"), "chrome-devtools");
    let connected = r#"{"debug":"Successfully connected to stdio server in 412ms","timestamp":"2026-12-06T10:00:00.000Z","sessionId":"s","cwd":"/x"}"#;
    let (outcome, at) = classify_mcp_log_line(connected).unwrap();
    assert_eq!(outcome, McpOutcome::Connected);
    assert_eq!(at, Some(1_796_551_200.0));
    for (line, expected) in [
        (
            r#"{"debug":"Authentication required for HTTP server"}"#,
            McpOutcome::NeedsAuth,
        ),
        (
            r#"{"debug":"Skipping connection (cached needs-auth)"}"#,
            McpOutcome::NeedsAuth,
        ),
        (
            r#"{"error":"McpClientRegistrationDeferredError: later"}"#,
            McpOutcome::NeedsAuth,
        ),
        (
            r#"{"debug":"Connection failed: spawn ENOENT"}"#,
            McpOutcome::Failed,
        ),
        (
            r#"{"debug":"Connection timeout triggered after 30000ms"}"#,
            McpOutcome::Failed,
        ),
    ] {
        assert_eq!(
            classify_mcp_log_line(line).map(|(outcome, _)| outcome),
            Some(expected),
            "{line}"
        );
    }
    for line in [
        r#"{"debug":"Server stderr: Successfully connected (not a lifecycle line)"}"#,
        r#"{"debug":"Calling tool search"}"#,
        r#"{"error":"Server stderr: boom"}"#,
        "not json",
        "",
    ] {
        assert_eq!(classify_mcp_log_line(line), None, "{line}");
    }

    let temp = TempDir::new().unwrap();
    let root = temp.path().join("claude-cli-nodejs");
    // Two projects log the same server; the newest file name wins.
    mcp_log(
        &root,
        "-Users-a-one",
        "chrome-devtools",
        "2026-12-05T09-00-00-000Z.jsonl",
        &[
            r#"{"debug":"Successfully connected to stdio server","timestamp":"2026-12-05T09:00:01.000Z"}"#,
        ],
    );
    mcp_log(
        &root,
        "-Users-a-two",
        "chrome-devtools",
        "2026-12-06T09-00-00-000Z.jsonl",
        &[
            r#"{"debug":"Successfully connected to stdio server","timestamp":"2026-12-06T09:00:01.000Z"}"#,
            r#"{"debug":"Server stderr: Connection failed is only noise"}"#,
            r#"{"debug":"Connection failed: closed","timestamp":"2026-12-06T09:05:00.000Z"}"#,
            r#"{"debug":"Calling tool list_pages"}"#,
        ],
    );
    mcp_log(
        &root,
        "-Users-a-one",
        "chrome-devtools",
        "2026-12-04T09-00-00-000Z.jsonl",
        &[r#"{"debug":"Authentication required"}"#],
    );
    mcp_log(
        &root,
        "-Users-a-two",
        "claude-ai-Gmail",
        "2026-12-06T08-00-00-000Z.jsonl",
        &[
            r#"{"debug":"Authentication required for HTTP server","timestamp":"2026-12-06T08:00:00.000Z"}"#,
        ],
    );
    // A server whose log holds no lifecycle line has no report.
    mcp_log(
        &root,
        "-Users-a-two",
        "quiet",
        "2026-12-06T08-00-00-000Z.jsonl",
        &[r#"{"debug":"Server stderr: hello"}"#],
    );

    let (reports, warning) = load_mcp_reports(&root, now_secs(), std::time::Duration::from_secs(5));
    assert_eq!(warning, None);
    assert_eq!(reports.len(), 2, "{reports:?}");
    let devtools = &reports["chrome-devtools"];
    assert_eq!(devtools.outcome, McpOutcome::Failed);
    assert_eq!(devtools.source, "Claude Code");
    assert!(!reports.contains_key("quiet"));

    // Both name forms match a record.
    let mut records = vec![
        record("claude.ai Gmail"),
        record("chrome-devtools"),
        record("filesystem"),
    ];
    data::attach_mcp_reports(&mut records, &reports);
    assert_eq!(
        records[0].report.as_ref().map(|r| r.outcome),
        Some(McpOutcome::NeedsAuth)
    );
    assert_eq!(
        records[1].report.as_ref().map(|r| r.outcome),
        Some(McpOutcome::Failed)
    );
    assert_eq!(records[2].report, None);

    // A missing cache is no reports and no warning.
    let (reports, warning) = load_mcp_reports(
        &temp.path().join("absent"),
        now_secs(),
        std::time::Duration::from_secs(5),
    );
    assert!(reports.is_empty() && warning.is_none());
}

fn record(name: &str) -> data::CapabilityRecord {
    data::CapabilityRecord {
        name: name.to_owned(),
        sources: vec!["Claude".into()],
        transport: "stdio".into(),
        status: "configured".into(),
        toolkits: Vec::new(),
        configs: Vec::new(),
        report: None,
    }
}

#[test]
fn mcp_report_reader_is_bounded_and_skips_old_projects() {
    use data::{
        MCP_REPORT_CUT_SHORT, MCP_REPORT_MAX_AGE, MCP_REPORT_TAIL, McpOutcome, load_mcp_reports,
    };

    let temp = TempDir::new().unwrap();
    let root = temp.path().join("claude-cli-nodejs");
    mcp_log(
        &root,
        "-old-project",
        "stale",
        "2026-11-01T00-00-00-000Z.jsonl",
        &[r#"{"debug":"Successfully connected"}"#],
    );
    // Seen from 8 days later, the project folder is past the 7-day skip.
    let later = now_secs() + MCP_REPORT_MAX_AGE + 86_400.0;
    let (reports, _) = load_mcp_reports(&root, later, std::time::Duration::from_secs(5));
    assert!(reports.is_empty(), "{reports:?}");
    let (reports, _) = load_mcp_reports(&root, now_secs(), std::time::Duration::from_secs(5));
    assert_eq!(reports.len(), 1);

    // Only the last 32 KiB is read: a lifecycle line before it is not seen.
    let filler = format!(r#"{{"debug":"Calling tool {}"}}"#, "x".repeat(200));
    let mut lines = vec![r#"{"debug":"Connection failed: early"}"#.to_owned()];
    let needed = (MCP_REPORT_TAIL as usize) / filler.len() + 2;
    lines.extend(std::iter::repeat_n(filler, needed));
    let borrowed = lines.iter().map(String::as_str).collect::<Vec<_>>();
    mcp_log(
        &root,
        "-tail",
        "long",
        "2026-12-06T00-00-00-000Z.jsonl",
        &borrowed,
    );
    let (reports, _) = load_mcp_reports(&root, now_secs(), std::time::Duration::from_secs(5));
    assert!(!reports.contains_key("long"), "{reports:?}");
    let mut lines = borrowed.clone();
    lines.push(r#"{"debug":"Successfully connected late"}"#);
    mcp_log(
        &root,
        "-tail",
        "long",
        "2026-12-06T01-00-00-000Z.jsonl",
        &lines,
    );
    let (reports, _) = load_mcp_reports(&root, now_secs(), std::time::Duration::from_secs(5));
    assert_eq!(reports["long"].outcome, McpOutcome::Connected);

    // At most 300 folders are listed.
    let crowd = temp.path().join("crowd");
    for index in 0..320 {
        fs::create_dir_all(crowd.join(format!("p{index:03}"))).unwrap();
    }
    for index in 0..320 {
        mcp_log(
            &crowd,
            &format!("p{index:03}"),
            &format!("s{index:03}"),
            "2026-12-06T00-00-00-000Z.jsonl",
            &[r#"{"debug":"Successfully connected"}"#],
        );
    }
    let (reports, _) = load_mcp_reports(&crowd, now_secs(), std::time::Duration::from_secs(5));
    assert_eq!(reports.len(), 300);

    // An exhausted budget stops with what it has and a warning.
    let (reports, warning) = load_mcp_reports(&root, now_secs(), std::time::Duration::ZERO);
    assert!(reports.is_empty());
    assert_eq!(warning.as_deref(), Some(MCP_REPORT_CUT_SHORT));
}

#[test]
fn mcp_reports_hold_no_log_text() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("claude-cli-nodejs");
    mcp_log(
        &root,
        "-Users-a",
        "remote",
        "2026-12-06T00-00-00-000Z.jsonl",
        &[
            r#"{"debug":"Connection failed: https://secret.example.invalid/?token=TOP_SECRET","timestamp":"2026-12-06T00:00:00.000Z","cwd":"/Users/a/private"}"#,
        ],
    );
    let (reports, _) = data::load_mcp_reports(&root, now_secs(), std::time::Duration::from_secs(5));
    let mut records = vec![record("remote")];
    data::attach_mcp_reports(&mut records, &reports);
    let json = serde_json::to_value(&records[0]).unwrap();
    let report = json["report"].as_object().expect("report");
    let mut keys = report.keys().cloned().collect::<Vec<_>>();
    keys.sort();
    assert_eq!(keys, ["at", "outcome", "source"]);
    let text = json.to_string();
    for secret in [
        "TOP_SECRET",
        "secret.example",
        "private",
        "Connection failed",
    ] {
        assert!(!text.contains(secret), "{secret}: {text}");
    }
}

#[test]
fn pane_facts_never_overwrite_a_signal() {
    use data::{apply_pane_facts, parse_pane_facts};

    let temp = TempDir::new().unwrap();
    let paths = paths(&temp);
    let connection = runtime_db(&paths.runtime_db, true);
    add_signal_columns(&connection);
    insert_runtime(
        &connection,
        "RT-A",
        "operator-a",
        "claude",
        "operator",
        None,
        None,
        None,
        "running",
        5.0,
        None,
        None,
    );
    set_signal(
        &connection,
        "RT-A",
        "waiting",
        "allow Bash(git push)?",
        100.0,
        "claude",
    );
    drop(connection);
    let mut snapshot = RegistryClient::new("operator", paths).load(&["operator-a".into()]);
    let before = snapshot.runtimes[0].signal.clone();
    assert!(before.is_some());

    // The pane is busy: status follows it, the signal stays.
    let facts =
        parse_pane_facts("operator-a\t0\t1095\t1000\t/srv\tclaude\t0\t0\t0\t%1\t\"claude\"\n");
    apply_pane_facts(&mut snapshot, &facts, 1100.0);
    assert_eq!(snapshot.runtimes[0].status, "working");
    assert_eq!(snapshot.runtimes[0].signal, before);
    // Quiet, then dead: still the same signal (the classifier ignores it on
    // a dead row, the data keeps it).
    apply_pane_facts(&mut snapshot, &facts, 5000.0);
    assert_eq!(snapshot.runtimes[0].signal, before);
    let dead =
        parse_pane_facts("operator-a\t1\t1095\t1000\t/srv\tclaude\t0\t0\t0\t%1\t\"claude\"\n");
    apply_pane_facts(&mut snapshot, &dead, 5000.0);
    assert_eq!(snapshot.runtimes[0].status, "exited");
    assert_eq!(snapshot.runtimes[0].signal, before);
}
