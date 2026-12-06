//! Read-only adapters for Agentik, RMUX, and Hermes state.
//!
//! The native TUI owns presentation and RMUX owns process state.  This module
//! only joins those live RMUX session names with the durable Agentik/Hermes
//! registries; it never creates, migrates, or mutates their files.

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use serde_yaml::Value as YamlValue;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

#[path = "data_sources.rs"]
pub mod sources;

use sources::{SourceHealth, SourceState};

const PROJECT_SCAN_TTL: Duration = Duration::from_secs(15);
const MAX_DETECTED_PROJECTS: usize = 500;
/// Status of a project found on disk rather than registered in control.db.
pub const DETECTED_STATUS: &str = "detected";
/// Files that make a folder a project, and the stack each one reveals.
const PROJECT_MARKERS: &[(&str, &str)] = &[
    (".git", ""),
    ("Cargo.toml", "Rust"),
    ("package.json", "Node"),
    ("deno.json", "Deno"),
    ("pyproject.toml", "Python"),
    ("requirements.txt", "Python"),
    ("go.mod", "Go"),
    ("Package.swift", "Swift"),
    ("pom.xml", "Java"),
    ("build.gradle", "Java"),
    ("build.gradle.kts", "Kotlin"),
    ("Gemfile", "Ruby"),
    ("composer.json", "PHP"),
    ("wrangler.toml", "Cloudflare"),
    ("wrangler.jsonc", "Cloudflare"),
    ("Dockerfile", "Docker"),
    ("PROJECT.md", ""),
    ("AGENTS.md", ""),
    ("CLAUDE.md", ""),
];
/// Folders that are never projects themselves and are never descended into.
const PROJECT_SKIP: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "venv",
    "vendor",
    "__pycache__",
];
/// Where projects usually live when environment.yaml names no root.
const DEFAULT_PROJECT_ROOTS: &[&str] = &[
    "workspace/projects",
    "projects",
    "Projects",
    "code",
    "Code",
    "dev",
    "src",
    "repos",
    "Developer",
];

const TERMINAL_RUNTIME_STATES: &[&str] = &["complete", "failed", "archived"];
const MAX_SKILLS_PER_SOURCE: usize = 500;

/// A durable Agentik runtime enriched with current RMUX and Hermes state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeRecord {
    pub id: String,
    pub name: String,
    /// Human display title set with `agk title` or `agk autotitle`. The RMUX
    /// name stays the address; the title only changes what people read.
    #[serde(default)]
    pub title: Option<String>,
    pub kind: String,
    pub environment: String,
    pub client: Option<String>,
    pub project: Option<String>,
    pub mission: Option<String>,
    pub native_session: Option<String>,
    /// Named Hermes profile that owns `native_session`; `None` is the main
    /// profile in this Linux user's trust boundary.
    #[serde(default)]
    pub hermes_profile: Option<String>,
    pub rmux_session: String,
    pub cwd: String,
    pub status: String,
    pub created_at: f64,
    pub last_activity: f64,
    /// Input + output tokens across every attributed model in this runtime.
    pub tokens: u64,
    /// Exact Hermes accounting rows, ordered by most recently used model.
    #[serde(default)]
    pub model_usage: Vec<ModelUsageRecord>,
    /// False for a live RMUX session that has no Agentik registry row.
    pub managed: bool,
    /// Current process truth supplied by RMUX, independent of stored status.
    pub live: bool,
    /// When `agk close` archived the row; `None` for every active session.
    #[serde(default)]
    pub archived_at: Option<f64>,
    /// The needs-you signal a provider hook wrote (STEP3-SPEC §3.1).
    #[serde(default)]
    pub signal: Option<Signal>,
    /// Last time a person looked at the session in AGK, shared through
    /// runtime.db by every AGK instance on the Mac.
    #[serde(default)]
    pub seen_at: Option<f64>,
    /// `signal_source` and `signal_at` of the last hook write, set or clear;
    /// Health uses it to say when each provider last reported.
    #[serde(default)]
    pub signal_stamp: Option<(String, f64)>,
    /// Where the session lives, beside what runs in it (STEP4-SPEC §2).
    /// Snapshots saved before step 4 have no field and read as AGK.
    #[serde(default)]
    pub source: Source,
    /// What AGK knows of a session another app owns (STEP4-SPEC §6): its id
    /// there, pending counts, whether it runs elsewhere. Never a URL, a host
    /// or message text, so the snapshot cache holds nothing private.
    #[serde(default)]
    pub external: Option<ExternalRef>,
}

/// Facts about a session owned outside AGK, or an AGK row that another app
/// also holds. Built by the background refresh from read-only stores.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalRef {
    /// The T3 thread id, the Hermes session id or the Pi session file.
    pub external_id: String,
    /// Probably open in another frontend right now (recent activity).
    #[serde(default)]
    pub elsewhere: bool,
    #[serde(default)]
    pub pending_approvals: u32,
    #[serde(default)]
    pub pending_inputs: u32,
    /// `T3` on an AGK row whose provider session a T3 thread also holds.
    #[serde(default)]
    pub also_in: Option<String>,
}

/// Where a session lives: started by AGK, found running in RMUX, or a
/// Hermes messaging conversation synced from a channel. The provider (what
/// runs) is `kind`; this is the other half of a row's identity.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "channel", rename_all = "snake_case")]
pub enum Source {
    #[default]
    Agk,
    /// A live RMUX session with no AGK registry row.
    External,
    /// A Hermes gateway conversation; the channel is lowercase (`discord`).
    HermesChat(String),
    /// A Hermes CLI session started outside AGK (step 4b).
    HermesCli,
    /// A T3 Code thread, read-only; T3 owns it (step 4b).
    T3,
    /// A Pi coding agent session file (step 4b).
    Pi,
}

impl Source {
    /// The word a row, the pane header and the window title show; `None`
    /// for a session AGK started.
    pub fn word(&self) -> Option<String> {
        match self {
            Self::Agk => None,
            Self::External => Some("external".into()),
            Self::HermesChat(channel) => Some(format!("via {channel}")),
            Self::HermesCli | Self::Pi => Some("cli".into()),
            Self::T3 => Some("via T3".into()),
        }
    }

    /// True for rows read from another app's store: they have no RMUX
    /// session, so the preview makes no RMUX call for them. (Used by the
    /// TUI, not by the registry tests that include this file.)
    #[allow(dead_code)]
    pub const fn store_only(&self) -> bool {
        matches!(
            self,
            Self::HermesChat(_) | Self::HermesCli | Self::T3 | Self::Pi
        )
    }
}

/// What a provider hook reported: blocked on a person, or turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignalState {
    Waiting,
    Attention,
}

/// A needs-you signal from runtime.db.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    pub state: SignalState,
    /// Already redacted by the hook; cut again to 60 characters on read.
    pub reason: String,
    /// Unix seconds.
    pub at: f64,
    /// `claude`, `claude/<agent>`, `codex`, `hermes`, `agk`.
    pub source: String,
}

/// The longest signal reason AGK draws.
pub const SIGNAL_REASON_MAX: usize = 60;

/// Builds a signal from the runtime.db columns. Only `waiting` and
/// `attention` with a time are signals; any other value is ignored.
pub fn signal_from_columns(
    state: Option<&str>,
    reason: Option<&str>,
    at: Option<f64>,
    source: Option<&str>,
) -> Option<Signal> {
    let state = match state? {
        "waiting" => SignalState::Waiting,
        "attention" => SignalState::Attention,
        _ => return None,
    };
    let at = at.filter(|at| at.is_finite() && *at > 0.0)?;
    let reason = reason
        .unwrap_or_default()
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>();
    let reason = if reason.chars().count() > SIGNAL_REASON_MAX {
        let cut = reason
            .chars()
            .take(SIGNAL_REASON_MAX - 1)
            .collect::<String>();
        format!("{}…", cut.trim_end())
    } else {
        reason
    };
    Some(Signal {
        state,
        reason,
        at,
        source: source.unwrap_or_default().to_owned(),
    })
}

impl RuntimeRecord {
    /// What people read for this session: its title, else its RMUX name.
    pub fn display_name(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// True when Enter resumes this session: it is not live and it has a
    /// provider session to resume. The row, the pane line and Enter all use
    /// this one rule, so a hint never promises what Enter refuses.
    /// A T3 thread opens in T3 and a Pi session has no AGK resume yet, so
    /// neither is resumable.
    pub fn resumable(&self) -> bool {
        !self.live
            && self.native_session.is_some()
            && !matches!(self.source, Source::T3 | Source::Pi)
    }
}

/// Token accounting for one model/provider pair. Cache and reasoning tokens
/// stay separate because adding them to input/output would double count on
/// providers that already include cached context in their input accounting.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelUsageRecord {
    pub model: String,
    pub provider: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub api_calls: u64,
    pub last_used_at: f64,
}

impl ModelUsageRecord {
    pub fn io_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// A project hierarchy object from the Agentik control registry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlObject {
    pub id: String,
    pub environment: String,
    pub kind: String,
    pub slug: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub status: String,
    pub path: Option<String>,
    pub metadata: JsonValue,
    pub created_at: f64,
    pub updated_at: f64,
}

/// A bundled or overridden specialized-agent definition and its runtime state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub scope: Vec<String>,
    pub runtime: String,
    /// Optional isolated Hermes profile declared by the agent catalog.
    pub profile: Option<String>,
    /// Versioned OS references owned by this specialized agent.
    pub os: Vec<String>,
    pub catalog_path: String,
    pub runtime_name: String,
    pub runtime_id: Option<String>,
    pub status: String,
    pub live: bool,
    pub available: bool,
}

/// An installed Agentik operative-system package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsPackage {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub scope: Vec<String>,
    pub dependencies: Vec<String>,
    pub capabilities: Vec<String>,
    pub skills: Vec<String>,
    pub workflows: Vec<String>,
    pub agents: Vec<String>,
    pub tools: Vec<String>,
    pub commands: Vec<String>,
    pub knowledge: Vec<String>,
    pub evals: Vec<String>,
    /// Stable `scope:target` strings from `os-assignments.yaml`.
    pub assignments: Vec<String>,
    pub available: bool,
}

/// A deliberately redacted capability identity.  MCP command lines, URLs,
/// headers, environment variables, and credentials are never represented.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapabilityRecord {
    pub name: String,
    /// Provider registries that currently declare this MCP server. The list
    /// contains identities only; provider configuration stays redacted.
    #[serde(default)]
    pub sources: Vec<String>,
    pub transport: String,
    pub status: String,
    #[serde(default)]
    pub toolkits: Vec<CapabilityToolkitRecord>,
    /// Where each provider declares the server: file and key only. Commands,
    /// arguments, URLs, headers and environment never leave the config.
    #[serde(default)]
    pub configs: Vec<McpConfig>,
    /// The last connection outcome Claude Code logged for this server
    /// (STEP3-SPEC §9). Outcome, time and reporter only: no log text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<McpReport>,
}

/// What a client logged about one MCP server's last connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum McpOutcome {
    Connected,
    NeedsAuth,
    Failed,
}

/// A reported MCP status: the outcome, when, and who reported it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpReport {
    pub outcome: McpOutcome,
    /// Unix seconds of the logged line.
    pub at: f64,
    /// The client that logged it: `Claude Code`.
    pub source: String,
}

/// One declaration of an MCP server: `Claude`, `~/.claude.json`,
/// `mcpServers.dashlane`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfig {
    pub source: String,
    /// Home-relative path of the config file.
    pub file: String,
    pub key: String,
}

/// A redacted Composio toolkit connection summary nested under its MCP entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityToolkitRecord {
    pub name: String,
    pub status: String,
    pub connections: u64,
}

/// An installed skill, one row per name. Only the frontmatter description is
/// read; the rest of the skill stays unread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    /// Ordered C X H S.
    pub sources: Vec<SkillSource>,
    pub description: Option<String>,
}

/// One folder that provides a skill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSource {
    /// `C` claude, `X` codex, `H` hermes, `S` shared.
    pub letter: char,
    pub source: String,
    /// Path of the skill's manifest.
    pub path: String,
}

/// A skill manifest found in one source folder.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SkillRecord {
    name: String,
    manifest: PathBuf,
}

/// One operator rule projected into every supported provider runtime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleRecord {
    pub id: String,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default)]
    pub source: String,
}

const fn enabled_by_default() -> bool {
    true
}

/// Local provider readiness without exposing credentials or account data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRecord {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub configured: bool,
    pub command: String,
}

/// Redacted multi-user runtime health published by the root topology broker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRecord {
    pub profile_id: String,
    pub display_name: String,
    pub runtime_driver: String,
    pub linux_user: String,
    pub workspace_exists: bool,
    pub hermes_state_exists: bool,
    pub rmux_sessions: Option<u64>,
    pub gateway_state: Option<String>,
    pub discord_state: Option<String>,
    pub runtime_identity_matches: bool,
}

/// One coherent, read-only view of the registries used by the native TUI.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RegistrySnapshot {
    pub runtimes: Vec<RuntimeRecord>,
    pub objects: Vec<ControlObject>,
    pub providers: Vec<ProviderRecord>,
    pub profiles: Vec<ProfileRecord>,
    /// Sum of input + output tokens from unique attributed Hermes sessions.
    pub token_total: u64,
    /// Exact per-model accounting, aggregated across unique attributed
    /// sessions and ordered by most recently used model.
    pub model_usage: Vec<ModelUsageRecord>,
    pub warnings: Vec<String>,
    /// Rows `agk close` archived; read with one COUNT on the refresh.
    pub archived_count: usize,
    /// True when runtime.db has the step-3 signal columns; Health says
    /// `not checked` for the provider hooks until it does.
    #[serde(default)]
    pub signal_columns: bool,
    /// Each outside source's state and row count (STEP4-SPEC §6.5).
    #[serde(default)]
    pub sources: Vec<SourceHealth>,
}

/// The Library: catalog data read only while a Library screen or the palette
/// needs it, never by the per-second refresh.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LibrarySnapshot {
    /// Catalog only; runtime fields are filled by `attach_agent_state`.
    pub agents: Vec<AgentRecord>,
    pub os_packages: Vec<OsPackage>,
    pub mcp_servers: Vec<CapabilityRecord>,
    pub skills: Vec<SkillEntry>,
    pub rules: Vec<RuleRecord>,
    pub warnings: Vec<String>,
    /// Unix seconds.
    pub read_at: f64,
}

/// All filesystem inputs.  Keeping them explicit makes the adapters hermetic
/// in tests and usable for non-default homes without changing process state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryPaths {
    pub runtime_db: PathBuf,
    pub control_db: PathBuf,
    pub hermes_state_db: PathBuf,
    pub hermes_config: PathBuf,
    pub hermes_env: PathBuf,
    pub claude_config: PathBuf,
    pub claude_credentials: PathBuf,
    pub codex_config: PathBuf,
    pub codex_auth: PathBuf,
    pub opencode_config: PathBuf,
    pub opencode_config_fallback: PathBuf,
    pub agent_catalog: PathBuf,
    pub os_registry: PathBuf,
    pub os_assignments: PathBuf,
    pub hermes_skills: PathBuf,
    pub claude_skills: PathBuf,
    pub codex_skills: PathBuf,
    /// Skills shared by every agent CLI that follows the `~/.agents` layout.
    pub shared_skills: PathBuf,
    pub rules_config: PathBuf,
    pub composio_auth: PathBuf,
    pub composio_inventory: PathBuf,
    pub topology_status: PathBuf,
    /// Claude Code's per-project cache, which holds `mcp-logs-{server}`
    /// folders (STEP3-SPEC §9.1).
    pub claude_mcp_logs: PathBuf,
    pub executable_paths: Vec<PathBuf>,
    /// Folders whose children are detected as projects.
    pub project_roots: Vec<PathBuf>,
    /// T3 Code's store, opened read-only (`~/.t3/userdata/statev2.sqlite`).
    pub t3_state_db: PathBuf,
    /// T3's environment id, the first path segment of a thread link.
    pub t3_environment_id: PathBuf,
    /// `~/.agentik/t3s.env`, which holds `T3S_URL`.
    pub t3_env_file: PathBuf,
    /// Pi coding agent sessions (`~/.pi/agent/sessions`).
    pub pi_sessions: PathBuf,
}

impl RegistryPaths {
    /// Build default paths beneath a supplied home, while injecting the two
    /// roots that may be bundled outside that home.
    pub fn for_home(
        home: impl AsRef<Path>,
        agent_catalog: impl Into<PathBuf>,
        os_registry: impl Into<PathBuf>,
    ) -> Self {
        let home = home.as_ref();
        let agentik = home.join(".agentik");
        let hermes = home.join(".hermes");
        Self {
            runtime_db: agentik.join("runtime.db"),
            control_db: agentik.join("control.db"),
            hermes_state_db: hermes.join("state.db"),
            hermes_config: hermes.join("config.yaml"),
            hermes_env: hermes.join(".env"),
            claude_config: home.join(".claude.json"),
            claude_credentials: home.join(".claude/.credentials.json"),
            codex_config: home.join(".codex/config.toml"),
            codex_auth: home.join(".codex/auth.json"),
            opencode_config: home.join(".config/opencode/opencode.jsonc"),
            opencode_config_fallback: home.join(".config/opencode/opencode.json"),
            agent_catalog: agent_catalog.into(),
            os_registry: os_registry.into(),
            os_assignments: agentik.join("os-assignments.yaml"),
            hermes_skills: hermes.join("skills"),
            claude_skills: home.join(".claude/skills"),
            codex_skills: home.join(".codex/skills"),
            shared_skills: home.join(".agents/skills"),
            rules_config: agentik.join("rules.yaml"),
            composio_auth: home.join(".composio/user_data.json"),
            composio_inventory: agentik.join("composio-connections.json"),
            topology_status: home.join(".agentik/topology-status.json"),
            claude_mcp_logs: claude_cache_root(home, None),
            executable_paths: Vec::new(),
            project_roots: Vec::new(),
            t3_state_db: home.join(".t3/userdata/statev2.sqlite"),
            t3_environment_id: home.join(".t3/userdata/environment-id"),
            t3_env_file: agentik.join("t3s.env"),
            pi_sessions: home.join(".pi/agent/sessions"),
        }
    }

    pub fn discover() -> Self {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let hermes_home = env::var_os("HERMES_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".hermes"));
        let catalog = env::var_os("AGK_AGENT_CATALOG")
            .map(PathBuf::from)
            .unwrap_or_else(discover_bundled_catalog);
        let os_registry = env::var_os("AGK_OS_REGISTRY")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let system = PathBuf::from("/opt/agentik/os-registry");
                if system.is_dir() {
                    system
                } else {
                    home.join(".local/share/agk/os-registry")
                }
            });
        let mut paths = Self::for_home(&home, catalog, os_registry);
        paths.claude_mcp_logs =
            claude_cache_root(&home, env::var_os("XDG_CACHE_HOME").map(PathBuf::from));
        paths.hermes_state_db = hermes_home.join("state.db");
        paths.hermes_config = hermes_home.join("config.yaml");
        paths.hermes_env = hermes_home.join(".env");
        paths.hermes_skills = hermes_home.join("skills");
        paths.rules_config = env::var_os("AGK_RULES_CONFIG")
            .map(PathBuf::from)
            .or_else(|| {
                let user = home.join(".agentik/rules.yaml");
                user.is_file().then_some(user)
            })
            .or_else(|| {
                let system = PathBuf::from("/etc/agk-terminal/rules.yaml");
                system.is_file().then_some(system)
            })
            .or_else(|| {
                env::var_os("AGK_TERMINAL_ROOT")
                    .map(PathBuf::from)
                    .map(|root| root.join("config/rules.yaml"))
            })
            .unwrap_or_else(|| home.join(".local/lib/agk-terminal/config/rules.yaml"));
        paths.executable_paths = env::var_os("PATH")
            .map(|value| env::split_paths(&value).collect())
            .unwrap_or_default();
        paths.topology_status = env::var_os("AGK_TOPOLOGY_STATUS")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/var/lib/agk-terminal/topology-status.json"));
        let environment_config = env::var_os("AGK_ENV_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config/agk/environment.yaml"));
        paths.project_roots = project_roots(
            fs::read_to_string(environment_config).ok().as_deref(),
            &home,
        );
        if let Some(t3_home) = env::var_os("T3CODE_HOME").map(PathBuf::from) {
            paths.t3_state_db = t3_home.join("userdata/statev2.sqlite");
            paths.t3_environment_id = t3_home.join("userdata/environment-id");
        }
        if let Some(pi_home) = env::var_os("PI_CODING_AGENT_DIR").map(PathBuf::from) {
            paths.pi_sessions = pi_home.join("sessions");
        }
        paths
    }
}

/// Read-only registry facade used by the native TUI.
#[derive(Clone, Debug)]
pub struct RegistryClient {
    pub environment: String,
    pub paths: RegistryPaths,
    /// Detected projects and when they were scanned; folders rarely change,
    /// so the scan does not run on every registry refresh.
    detected_projects: Arc<Mutex<ProjectScan>>,
    /// Rows read from each Hermes state database, keyed by the database's
    /// file stamp. A refresh reopens only the databases that changed, so 40
    /// profiles cost 40 `stat` calls instead of 40 SQLite opens and scans.
    gateway_rows: Arc<Mutex<GatewayCache>>,
    /// The MCP inventory parses several config files and probes Composio; it
    /// changes rarely, so it is reused for a few seconds.
    mcp_inventory: Arc<Mutex<Option<McpInventoryCache>>>,
    /// T3's threads with the store's file stamp and when they were read.
    t3_threads: Arc<Mutex<Option<T3Cache>>>,
    /// Parsed Pi session headers, keyed by path, length and mtime.
    pi_headers: Arc<Mutex<sources::PiCache>>,
    /// How many times T3's store was queried; the cache test reads it.
    t3_queries: Arc<std::sync::atomic::AtomicUsize>,
}

/// The last T3 read: file stamp, when it ran, result.
type T3Cache = (FileStamp, Instant, sources::T3Read);

type McpInventoryCache = (Instant, Vec<FileStamp>, Vec<CapabilityRecord>, Vec<String>);

/// The last project scan and when it ran.
type ProjectScan = Option<(Instant, Vec<ControlObject>)>;

/// One open messaging conversation as stored by Hermes:
/// (session id, source, title, cwd, started_at, last activity).
type GatewayRow = (String, String, String, String, f64, f64);

/// What one Hermes state database holds for AGK: open messaging
/// conversations and CLI sessions started outside AGK.
#[derive(Clone, Debug, Default, PartialEq)]
struct HermesRows {
    gateway: Vec<GatewayRow>,
    cli: Vec<sources::CliRow>,
}

/// Cached rows (or the read error) per Hermes state database.
type GatewayCache = HashMap<PathBuf, (FileStamp, std::result::Result<HermesRows, String>)>;

/// How long the MCP inventory is reused before it is read again.
const MCP_INVENTORY_TTL: std::time::Duration = std::time::Duration::from_secs(15);

/// Size and modification time of a SQLite database and its WAL. Any write by
/// Hermes changes one of them, so an equal stamp means equal rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    db: Option<(u64, std::time::SystemTime)>,
    wal: Option<(u64, std::time::SystemTime)>,
}

impl FileStamp {
    fn of(path: &Path) -> Self {
        let stamp = |path: &Path| {
            fs::metadata(path)
                .ok()
                .and_then(|meta| Some((meta.len(), meta.modified().ok()?)))
        };
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        Self {
            db: stamp(path),
            wal: stamp(Path::new(&wal)),
        }
    }
}

impl RegistryClient {
    /// Discover the current user's canonical registry locations.
    pub fn discover(environment: impl Into<String>) -> Self {
        Self::new(environment, RegistryPaths::discover())
    }

    /// Construct a client with fully injectable paths.
    pub fn new(environment: impl Into<String>, paths: RegistryPaths) -> Self {
        Self {
            environment: environment.into(),
            paths,
            detected_projects: Arc::default(),
            gateway_rows: Arc::default(),
            mcp_inventory: Arc::default(),
            t3_threads: Arc::default(),
            pi_headers: Arc::default(),
            t3_queries: Arc::default(),
        }
    }

    /// Makes the next load scan the project folders again.
    pub fn forget_detected_projects(&self) {
        if let Ok(mut cache) = self.detected_projects.lock() {
            *cache = None;
        }
        if let Ok(mut cache) = self.mcp_inventory.lock() {
            *cache = None;
        }
    }

    fn detected_projects(&self) -> Vec<ControlObject> {
        if self.paths.project_roots.is_empty() {
            return Vec::new();
        }
        let Ok(mut cache) = self.detected_projects.lock() else {
            return discover_projects(&self.paths.project_roots, &self.data_environment());
        };
        match cache.as_ref() {
            Some((scanned, projects)) if scanned.elapsed() < PROJECT_SCAN_TTL => projects.clone(),
            _ => {
                let projects =
                    discover_projects(&self.paths.project_roots, &self.data_environment());
                *cache = Some((Instant::now(), projects.clone()));
                projects
            }
        }
    }

    /// Load a coherent snapshot.  Missing optional stores are empty; a store
    /// that exists but cannot be parsed is isolated and described in warnings.
    pub fn load(&self, live_rmux_names: &[String]) -> RegistrySnapshot {
        let mut snapshot = RegistrySnapshot::default();

        snapshot.runtimes = match self.load_runtimes(
            live_rmux_names,
            &mut snapshot.warnings,
            &mut snapshot.archived_count,
            &mut snapshot.signal_columns,
        ) {
            Ok(records) => records,
            Err(error) => {
                warn(&mut snapshot.warnings, "runtime registry", error);
                unmanaged_runtimes(live_rmux_names, &self.environment)
            }
        };

        // T3 first: the natives its threads hold keep the same Hermes
        // session from showing twice (STEP4-SPEC §6.3).
        let (t3_records, t3_natives, t3_health) = self.load_t3_threads(&mut snapshot.runtimes);
        snapshot.runtimes.extend(t3_records);
        match self.load_synced_gateway_conversations(
            &snapshot.runtimes,
            &t3_natives,
            &mut snapshot.warnings,
        ) {
            Ok((records, chat, cli)) => {
                snapshot.runtimes.extend(records);
                snapshot.sources.push(chat);
                snapshot.sources.push(cli);
            }
            Err(error) => {
                warn(
                    &mut snapshot.warnings,
                    "Hermes messaging conversations",
                    error,
                );
                snapshot
                    .sources
                    .push(SourceHealth::new("chat", SourceState::Error, 0));
                snapshot
                    .sources
                    .push(SourceHealth::new("cli", SourceState::Error, 0));
            }
        }
        snapshot.sources.push(t3_health);
        let (pi_records, pi_health) = self.load_pi_sessions(&snapshot.runtimes);
        snapshot.runtimes.extend(pi_records);
        snapshot.sources.push(pi_health);
        snapshot.runtimes.sort_by(|left, right| {
            right
                .last_activity
                .total_cmp(&left.last_activity)
                .then_with(|| left.name.cmp(&right.name))
        });

        match self.load_hermes_usage(&snapshot.runtimes) {
            Ok((runtime_usage, aggregate)) => {
                for (runtime, usage) in snapshot.runtimes.iter_mut().zip(runtime_usage) {
                    runtime.tokens = usage
                        .iter()
                        .map(ModelUsageRecord::io_tokens)
                        .fold(0_u64, u64::saturating_add);
                    runtime.model_usage = usage;
                }
                snapshot.token_total = aggregate
                    .iter()
                    .map(ModelUsageRecord::io_tokens)
                    .fold(0_u64, u64::saturating_add);
                snapshot.model_usage = aggregate;
            }
            Err(error) => warn(&mut snapshot.warnings, "Hermes token registry", error),
        }

        snapshot.objects = match self.load_control_objects(&mut snapshot.warnings) {
            Ok(records) => records,
            Err(error) => {
                warn(&mut snapshot.warnings, "control registry", error);
                Vec::new()
            }
        };
        merge_detected_projects(&mut snapshot.objects, self.detected_projects());
        snapshot.providers = self.load_providers();
        snapshot.profiles = match self.load_profiles() {
            Ok(records) => records,
            Err(error) => {
                warn(&mut snapshot.warnings, "topology snapshot", error);
                Vec::new()
            }
        };

        snapshot.warnings.sort();
        snapshot.warnings.dedup();
        snapshot
    }

    /// Read the Library: agent catalog, OS packages, MCP servers, skills and
    /// rules. Runs on a background job only while the Library is shown.
    pub fn load_library(&self) -> LibrarySnapshot {
        let mut library = LibrarySnapshot {
            read_at: std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs_f64())
                .unwrap_or_default(),
            ..LibrarySnapshot::default()
        };
        library.agents = match self.load_agents(&[], &mut library.warnings) {
            Ok(records) => records,
            Err(error) => {
                warn(&mut library.warnings, "agent catalog", error);
                Vec::new()
            }
        };
        library.os_packages = match self.load_os_packages(&mut library.warnings) {
            Ok(records) => records,
            Err(error) => {
                warn(&mut library.warnings, "OS registry", error);
                Vec::new()
            }
        };
        library.mcp_servers = self.load_mcp_servers(&mut library.warnings);
        let (reports, cut_short) = load_mcp_reports(
            &self.paths.claude_mcp_logs,
            library.read_at,
            MCP_REPORT_BUDGET,
        );
        attach_mcp_reports(&mut library.mcp_servers, &reports);
        if let Some(warning) = cut_short {
            library.warnings.push(warning);
        }
        library.skills = match self.load_skills(&mut library.warnings) {
            Ok(records) => records,
            Err(error) => {
                warn(&mut library.warnings, "skill inventory", error);
                Vec::new()
            }
        };
        library.rules = match self.load_rules() {
            Ok(records) => records,
            Err(error) => {
                warn(&mut library.warnings, "rules registry", error);
                Vec::new()
            }
        };
        library.warnings.sort();
        library.warnings.dedup();
        library
    }

    /// Archived rows (`archived_at IS NOT NULL`), newest first. A legacy
    /// schema without `archived_at` has an empty archive.
    pub fn load_archived(&self) -> Result<Vec<RuntimeRecord>> {
        let Some(connection) = open_read_only(&self.paths.runtime_db)? else {
            return Ok(Vec::new());
        };
        let columns = table_columns(&connection, "runtime_sessions")?;
        if !columns.contains("archived_at") {
            return Ok(Vec::new());
        }
        let optional = |name: &str| {
            if columns.contains(name) {
                name.to_owned()
            } else {
                format!("NULL AS {name}")
            }
        };
        let sql = format!(
            "SELECT id,name,type,environment,client,project,mission,{},{},rmux_session,cwd,\
             status,created_at,last_activity,{},archived_at FROM runtime_sessions \
             WHERE environment=?1 AND archived_at IS NOT NULL ORDER BY archived_at DESC,name",
            optional("native_session"),
            optional("hermes_profile"),
            optional("title"),
        );
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map([&self.environment], |row| {
            Ok(RuntimeRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                environment: row.get(3)?,
                client: row.get(4)?,
                project: row.get(5)?,
                mission: row.get(6)?,
                native_session: row.get(7)?,
                hermes_profile: row.get(8)?,
                rmux_session: row.get(9)?,
                cwd: row.get(10)?,
                status: row.get(11)?,
                created_at: row.get(12)?,
                last_activity: row.get(13)?,
                title: row
                    .get::<_, Option<String>>(14)?
                    .filter(|title| !title.trim().is_empty()),
                archived_at: row.get(15)?,
                signal: None,
                seen_at: None,
                signal_stamp: None,
                external: None,
                source: Source::Agk,
                tokens: 0,
                model_usage: Vec::new(),
                managed: true,
                live: false,
            })
        })?;
        let mut records = Vec::new();
        for row in rows {
            let row = row?;
            if visible_rmux_name(&row.name) {
                records.push(row);
            }
        }
        Ok(records)
    }

    fn load_runtimes(
        &self,
        live_rmux_names: &[String],
        warnings: &mut Vec<String>,
        archived_count: &mut usize,
        signal_columns: &mut bool,
    ) -> Result<Vec<RuntimeRecord>> {
        let live: BTreeSet<String> = live_rmux_names
            .iter()
            .filter(|name| visible_rmux_name(name))
            .cloned()
            .collect();
        let Some(connection) = open_read_only(&self.paths.runtime_db)? else {
            return Ok(unmanaged_runtimes(live_rmux_names, &self.environment));
        };
        let columns = table_columns(&connection, "runtime_sessions")?;
        require_columns(
            &columns,
            &[
                "id",
                "name",
                "type",
                "environment",
                "client",
                "project",
                "mission",
                "rmux_session",
                "cwd",
                "status",
                "created_at",
                "last_activity",
            ],
            "runtime_sessions",
        )?;
        let native_column = if columns.contains("native_session") {
            "native_session"
        } else {
            "NULL AS native_session"
        };
        let profile_column = if columns.contains("hermes_profile") {
            "hermes_profile"
        } else {
            "NULL AS hermes_profile"
        };
        let title_column = if columns.contains("title") {
            "title"
        } else {
            "NULL AS title"
        };
        let optional = |name: &str| {
            if columns.contains(name) {
                name.to_owned()
            } else {
                format!("NULL AS {name}")
            }
        };
        *signal_columns = columns.contains("signal") && columns.contains("signal_at");
        let signal_select = [
            "signal",
            "signal_reason",
            "signal_at",
            "signal_source",
            "seen_at",
        ]
        .map(optional)
        .join(",");
        let archive_clause = if columns.contains("archived_at") {
            *archived_count = connection
                .query_row(
                    "SELECT COUNT(*) FROM runtime_sessions \
                     WHERE environment=?1 AND archived_at IS NOT NULL",
                    [&self.environment],
                    |row| row.get::<_, i64>(0),
                )
                .map(|count| usize::try_from(count).unwrap_or_default())
                .unwrap_or_default();
            " AND archived_at IS NULL"
        } else {
            ""
        };
        let sql = format!(
            "SELECT id,name,type,environment,client,project,mission,{native_column},\
             {profile_column},rmux_session,cwd,status,created_at,last_activity,{title_column},\
             {signal_select} FROM runtime_sessions WHERE environment=?1{archive_clause} \
             ORDER BY last_activity DESC,name"
        );
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map([&self.environment], |row| {
            Ok(RawRuntime {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                environment: row.get(3)?,
                client: row.get(4)?,
                project: row.get(5)?,
                mission: row.get(6)?,
                native_session: row.get(7)?,
                hermes_profile: row.get(8)?,
                rmux_session: row.get(9)?,
                cwd: row.get(10)?,
                status: row.get(11)?,
                created_at: row.get(12)?,
                last_activity: row.get(13)?,
                title: row.get(14)?,
                signal: row.get(15).ok().flatten(),
                signal_reason: row.get(16).ok().flatten(),
                signal_at: row.get(17).ok().flatten(),
                signal_source: row.get(18).ok().flatten(),
                seen_at: row.get(19).ok().flatten(),
            })
        })?;

        let mut records = Vec::new();
        let mut managed_rmux = HashSet::new();
        for row in rows {
            let row = row?;
            if !visible_rmux_name(&row.name) || !visible_rmux_name(&row.rmux_session) {
                continue;
            }
            let is_live = live.contains(&row.rmux_session);
            managed_rmux.insert(row.rmux_session.clone());
            let status = projected_runtime_status(&row.status, is_live);
            let signal = signal_from_columns(
                row.signal.as_deref(),
                row.signal_reason.as_deref(),
                row.signal_at,
                row.signal_source.as_deref(),
            );
            let signal_stamp = row
                .signal_at
                .filter(|at| at.is_finite() && *at > 0.0)
                .map(|at| (row.signal_source.clone().unwrap_or_default(), at));
            let seen_at = row.seen_at.filter(|at| at.is_finite());
            records.push(RuntimeRecord {
                id: row.id,
                name: row.name,
                title: row.title.filter(|title| !title.trim().is_empty()),
                kind: row.kind,
                environment: row.environment,
                client: row.client,
                project: row.project,
                mission: row.mission,
                native_session: row.native_session,
                hermes_profile: row.hermes_profile,
                rmux_session: row.rmux_session,
                cwd: row.cwd,
                status,
                created_at: row.created_at,
                last_activity: row.last_activity,
                tokens: 0,
                model_usage: Vec::new(),
                managed: true,
                live: is_live,
                archived_at: None,
                signal,
                seen_at,
                signal_stamp,
                external: None,
                source: Source::Agk,
            });
        }

        for name in live {
            if !managed_rmux.contains(&name) {
                records.push(unmanaged_runtime(name, &self.environment));
            }
        }
        if !columns.contains("native_session") {
            warnings.push("runtime registry uses a legacy schema without native_session".into());
        }
        Ok(records)
    }

    /// Surface active messaging conversations as resumable, read-only rows.
    /// Hermes keeps the transcript authoritative; pressing Enter in the TUI
    /// later creates a normal AGK/RMUX frontend around this exact session ID.
    /// One store that cannot be read is a warning for that store only: the
    /// other profiles' conversations still load (STEP4-SPEC §1).
    fn load_synced_gateway_conversations(
        &self,
        runtimes: &[RuntimeRecord],
        t3_natives: &HashSet<String>,
        warnings: &mut Vec<String>,
    ) -> Result<(Vec<RuntimeRecord>, SourceHealth, SourceHealth)> {
        let mut stores = vec![(None, self.paths.hermes_state_db.clone())];
        if let Some(hermes_root) = self.paths.hermes_state_db.parent()
            && hermes_root
                .file_name()
                .is_some_and(|name| name == ".hermes")
        {
            let profiles_root = hermes_root.join("profiles");
            if profiles_root.is_dir() {
                let mut entries =
                    fs::read_dir(&profiles_root)?.collect::<std::io::Result<Vec<_>>>()?;
                entries.sort_by_key(|entry| entry.file_name());
                for entry in entries {
                    if !entry.file_type()?.is_dir() {
                        continue;
                    }
                    let profile = entry.file_name().to_string_lossy().into_owned();
                    if valid_kebab_id(&profile) {
                        stores.push((Some(profile), entry.path().join("state.db")));
                    }
                }
            }
        }

        let profile_prefixes =
            agent_profile_runtime_prefixes(&self.paths.agent_catalog, &self.environment);
        let mut linked = runtimes
            .iter()
            .filter_map(|runtime| {
                runtime
                    .native_session
                    .as_ref()
                    .map(|session| (runtime.hermes_profile.clone(), session.clone()))
            })
            .collect::<HashSet<_>>();
        let mut names = runtimes
            .iter()
            .map(|runtime| runtime.name.clone())
            .collect::<HashSet<_>>();
        let mut records = Vec::new();

        let mut cache = self
            .gateway_rows
            .lock()
            .map_err(|_| anyhow::anyhow!("Hermes conversation cache is poisoned"))?;
        cache.retain(|path, _| stores.iter().any(|(_, database)| database == path));
        let now = sources::unix_now();
        let mut store_errors = 0usize;
        let mut readable = 0usize;
        let mut cli_candidates = Vec::new();
        for (profile, database) in stores {
            let stamp = FileStamp::of(&database);
            // A failure is cached with its stamp too: a broken database is
            // not reopened on every refresh, only once it changes.
            let read = match cache.get(&database) {
                Some((cached, read)) if *cached == stamp => read.clone(),
                _ => {
                    let read = read_hermes_rows(&database).map_err(|error| format!("{error:#}"));
                    cache.insert(database.clone(), (stamp, read.clone()));
                    read
                }
            };
            let rows = match read {
                Ok(rows) => rows,
                Err(error) => {
                    store_errors += 1;
                    warnings.push(format!(
                        "Hermes messaging conversations ({}): {error}",
                        profile.as_deref().unwrap_or("main")
                    ));
                    continue;
                }
            };
            if database.is_file() {
                readable += 1;
            }
            let workspace = hermes_workspace_for_state_db(&database);
            for row in rows.cli {
                // Linked to an AGK runtime, held by a T3 thread, past the
                // window, or the AGK runtime of a launch still linking.
                if linked.contains(&(profile.clone(), row.id.clone()))
                    || t3_natives.contains(&row.id)
                    || now - row.last_activity > sources::SOURCE_WINDOW_SECS
                    || sources::launch_race(&row, profile.as_deref(), runtimes)
                {
                    continue;
                }
                cli_candidates.push((profile.clone(), workspace.clone(), row));
            }
            for row in rows.gateway {
                let (session_id, source, title, cwd, created_at, last_activity) = row;
                let link = (profile.clone(), session_id.clone());
                if linked.contains(&link) {
                    continue;
                }
                let prefix = profile
                    .as_ref()
                    .and_then(|profile| profile_prefixes.get(profile))
                    .cloned()
                    .unwrap_or_else(|| match &profile {
                        Some(profile) => format!("{}-{profile}", self.environment),
                        None => self.environment.clone(),
                    });
                let title_slug = session_title_slug(&title, &source);
                let suffix = sources::id_suffix(&session_id);
                let name = sources::unique_name(
                    &format!("{prefix}-chat-{title_slug}-{suffix}"),
                    &mut names,
                );
                linked.insert(link);
                records.push(RuntimeRecord {
                    id: format!(
                        "hermes:{}:{session_id}",
                        profile.as_deref().unwrap_or("main")
                    ),
                    name: name.clone(),
                    title: None,
                    kind: "hermes".into(),
                    environment: self.environment.clone(),
                    client: None,
                    project: None,
                    mission: None,
                    native_session: Some(session_id),
                    hermes_profile: profile.clone(),
                    rmux_session: name,
                    cwd: if cwd.trim().is_empty() {
                        workspace.to_string_lossy().into_owned()
                    } else {
                        cwd
                    },
                    // A plain state word: the channel is the row's source.
                    status: "synced".into(),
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
                    source: Source::HermesChat(source.to_ascii_lowercase()),
                    external: None,
                });
            }
        }
        let chat_rows = records.len();
        // Hermes CLI sessions: newest first, at most CLI_ROW_CAP across every
        // profile, so 37 profiles never flood the list (STEP4-SPEC §6.2).
        cli_candidates
            .sort_by(|left, right| right.2.last_activity.total_cmp(&left.2.last_activity));
        let mut cli_rows = 0usize;
        for (profile, workspace, row) in cli_candidates {
            if cli_rows >= sources::CLI_ROW_CAP {
                break;
            }
            let link = (profile.clone(), row.id.clone());
            if !linked.insert(link) {
                continue;
            }
            let prefix = profile
                .as_ref()
                .and_then(|profile| profile_prefixes.get(profile))
                .cloned()
                .unwrap_or_else(|| match &profile {
                    Some(profile) => format!("{}-{profile}", self.environment),
                    None => self.environment.clone(),
                });
            let slug = session_title_slug(&row.title, "cli");
            let name = sources::unique_name(
                &format!("{prefix}-cli-{slug}-{}", sources::id_suffix(&row.id)),
                &mut names,
            );
            let (status, elsewhere) = sources::cli_status(&row, now);
            let mut record = sources::store_record(
                format!(
                    "hermes-cli:{}:{}",
                    profile.as_deref().unwrap_or("main"),
                    row.id
                ),
                name,
                "hermes",
                &self.environment,
                if row.cwd.trim().is_empty() {
                    workspace.to_string_lossy().into_owned()
                } else {
                    row.cwd.clone()
                },
                status,
                (row.started_at, row.last_activity),
                Some(row.id.clone()),
                profile.clone(),
                Source::HermesCli,
                Some(ExternalRef {
                    external_id: row.id.clone(),
                    elsewhere,
                    ..ExternalRef::default()
                }),
            );
            let title = row.title.trim();
            if !title.is_empty() {
                record.title = Some(title.chars().take(60).collect());
            }
            records.push(record);
            cli_rows += 1;
        }
        let state = |rows: usize| {
            if store_errors > 0 && rows == 0 {
                SourceState::Error
            } else if readable == 0 {
                SourceState::Absent
            } else {
                SourceState::Ok
            }
        };
        let chat = SourceHealth::new("chat", state(chat_rows), chat_rows);
        let cli = SourceHealth::new("cli", state(cli_rows), cli_rows);
        Ok((records, chat, cli))
    }

    /// T3 Code threads, read-only (STEP4-SPEC §6.3). Returns the rows, the
    /// provider natives T3 holds (for the Hermes CLI dedupe) and the health.
    /// A thread whose provider session an AGK runtime also holds is not
    /// listed: the AGK row wins and says `also in T3`.
    fn load_t3_threads(
        &self,
        runtimes: &mut [RuntimeRecord],
    ) -> (Vec<RuntimeRecord>, HashSet<String>, SourceHealth) {
        let read = self.read_t3_cached();
        let rows = match read {
            sources::T3Read::Absent => {
                return (
                    Vec::new(),
                    HashSet::new(),
                    SourceHealth::new("t3", SourceState::Absent, 0),
                );
            }
            sources::T3Read::SchemaDrift => {
                return (
                    Vec::new(),
                    HashSet::new(),
                    SourceHealth::new("t3", SourceState::SchemaDrift, 0),
                );
            }
            sources::T3Read::Error(_) => {
                return (
                    Vec::new(),
                    HashSet::new(),
                    SourceHealth::new("t3", SourceState::Error, 0),
                );
            }
            sources::T3Read::Rows(rows) => rows,
        };
        let agk_natives = runtimes
            .iter()
            .filter(|runtime| runtime.source == Source::Agk)
            .filter_map(|runtime| runtime.native_session.clone())
            .collect::<HashSet<_>>();
        let mut names = runtimes
            .iter()
            .map(|runtime| runtime.name.clone())
            .collect::<HashSet<_>>();
        let mut natives = HashSet::new();
        let mut shared = HashSet::new();
        let mut records = Vec::new();
        for row in &rows {
            natives.extend(row.natives.iter().map(|(_, id)| id.clone()));
            let held = row
                .natives
                .iter()
                .filter(|(_, id)| agk_natives.contains(id))
                .map(|(_, id)| id.clone())
                .collect::<Vec<_>>();
            if !held.is_empty() {
                shared.extend(held);
                continue;
            }
            records.push(sources::t3_record(row, &self.environment, &mut names));
        }
        for runtime in runtimes.iter_mut() {
            if runtime.source == Source::Agk
                && runtime
                    .native_session
                    .as_ref()
                    .is_some_and(|native| shared.contains(native))
            {
                runtime
                    .external
                    .get_or_insert_with(ExternalRef::default)
                    .also_in = Some("T3".into());
            }
        }
        let count = records.len();
        (
            records,
            natives,
            SourceHealth::new("t3", SourceState::Ok, count),
        )
    }

    /// T3's threads from the cache while the store is unchanged; while T3
    /// writes, a new query at most every `T3_REQUERY`.
    fn read_t3_cached(&self) -> sources::T3Read {
        let database = &self.paths.t3_state_db;
        let stamp = FileStamp::of(database);
        if stamp.db.is_none() {
            if let Ok(mut cache) = self.t3_threads.lock() {
                *cache = None;
            }
            return sources::T3Read::Absent;
        }
        let Ok(mut cache) = self.t3_threads.lock() else {
            return sources::T3Read::Error("T3 cache is poisoned".into());
        };
        if let Some((cached, queried, read)) = cache.as_ref()
            && (*cached == stamp || queried.elapsed() < sources::T3_REQUERY)
        {
            return read.clone();
        }
        self.t3_queries
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let read = sources::read_t3_threads(database);
        *cache = Some((stamp, Instant::now(), read.clone()));
        read
    }

    /// How many times T3's store was queried (cache tests).
    #[allow(dead_code)]
    pub fn t3_query_count(&self) -> usize {
        self.t3_queries.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Pi sessions, only when Pi is installed: its sessions folder exists
    /// and `pi` is on PATH (STEP4-SPEC §6.4).
    fn load_pi_sessions(&self, runtimes: &[RuntimeRecord]) -> (Vec<RuntimeRecord>, SourceHealth) {
        let present = self.paths.pi_sessions.is_dir()
            && executable_in_paths(&self.paths.executable_paths, "pi");
        let mut names = runtimes
            .iter()
            .map(|runtime| runtime.name.clone())
            .collect::<HashSet<_>>();
        let Ok(mut cache) = self.pi_headers.lock() else {
            return (Vec::new(), SourceHealth::new("pi", SourceState::Error, 0));
        };
        sources::pi_records(
            &self.paths.pi_sessions,
            present,
            &self.environment,
            &mut names,
            &mut cache,
            sources::unix_now(),
        )
    }

    fn load_hermes_usage(
        &self,
        runtimes: &[RuntimeRecord],
    ) -> Result<(Vec<Vec<ModelUsageRecord>>, Vec<ModelUsageRecord>)> {
        let mut runtime_usage = vec![Vec::new(); runtimes.len()];
        let mut groups: BTreeMap<Option<String>, Vec<usize>> = BTreeMap::new();
        for (index, runtime) in runtimes.iter().enumerate() {
            groups
                .entry(runtime.hermes_profile.clone())
                .or_default()
                .push(index);
        }
        let mut aggregate_rows = Vec::new();
        for (profile, indices) in groups {
            let database = match profile.as_deref() {
                None => self.paths.hermes_state_db.clone(),
                Some(profile) => self
                    .paths
                    .hermes_state_db
                    .parent()
                    .unwrap_or_else(|| Path::new("/"))
                    .join("profiles")
                    .join(profile)
                    .join("state.db"),
            };
            let Some(connection) = open_read_only(&database)? else {
                continue;
            };
            let subset = indices
                .iter()
                .map(|index| runtimes[*index].clone())
                .collect::<Vec<_>>();
            let links = resolve_hermes_session_links(&connection, &subset)?;
            let session_ids = links.iter().flatten().cloned().collect::<BTreeSet<_>>();
            if session_ids.is_empty() {
                continue;
            }
            let by_session = load_session_model_usage(&connection, &session_ids)?;
            for (position, session_id) in links.iter().enumerate() {
                runtime_usage[indices[position]] = session_id
                    .as_ref()
                    .and_then(|id| by_session.get(id))
                    .cloned()
                    .unwrap_or_default();
            }
            for session_id in session_ids {
                if let Some(rows) = by_session.get(&session_id) {
                    aggregate_rows.extend(rows.iter().cloned());
                }
            }
        }
        let aggregate = aggregate_model_usage(aggregate_rows.iter());
        Ok((runtime_usage, aggregate))
    }

    fn load_control_objects(&self, warnings: &mut Vec<String>) -> Result<Vec<ControlObject>> {
        let Some(connection) = open_read_only(&self.paths.control_db)? else {
            return Ok(Vec::new());
        };
        let columns = table_columns(&connection, "objects")?;
        require_columns(
            &columns,
            &[
                "id",
                "environment",
                "kind",
                "slug",
                "name",
                "parent_id",
                "status",
                "path",
                "metadata_json",
                "created_at",
                "updated_at",
            ],
            "objects",
        )?;
        let mut statement = connection.prepare(
            "SELECT id,environment,kind,slug,name,parent_id,status,path,metadata_json,created_at,updated_at \
             FROM objects WHERE environment=?1 AND kind IN ('client','project','mission') \
             ORDER BY updated_at DESC,name",
        )?;
        let data_environment = self.data_environment();
        let rows = statement.query_map([&data_environment], |row| {
            Ok(RawControlObject {
                id: row.get(0)?,
                environment: row.get(1)?,
                kind: row.get(2)?,
                slug: row.get(3)?,
                name: row.get(4)?,
                parent_id: row.get(5)?,
                status: row.get(6)?,
                path: row.get(7)?,
                metadata_json: row.get(8)?,
                created_at: row.get(9)?,
                updated_at: row.get(10)?,
            })
        })?;
        let mut objects = Vec::new();
        for row in rows {
            let row = row?;
            let metadata = match serde_json::from_str(&row.metadata_json) {
                Ok(metadata) => metadata,
                Err(error) => {
                    warnings.push(format!(
                        "control object {} has invalid metadata JSON: {error}",
                        row.id
                    ));
                    JsonValue::Object(Default::default())
                }
            };
            objects.push(ControlObject {
                id: row.id,
                environment: row.environment,
                kind: row.kind,
                slug: row.slug,
                name: row.name,
                parent_id: row.parent_id,
                status: row.status,
                path: row.path,
                metadata,
                created_at: row.created_at,
                updated_at: row.updated_at,
            });
        }
        Ok(objects)
    }

    fn load_agents(
        &self,
        runtimes: &[RuntimeRecord],
        warnings: &mut Vec<String>,
    ) -> Result<Vec<AgentRecord>> {
        let root = &self.paths.agent_catalog;
        if !path_is_file_or_directory(root, false)? {
            return Ok(Vec::new());
        }
        let mut manifests = Vec::new();
        for entry in
            fs::read_dir(root).with_context(|| format!("cannot read {}", root.display()))?
        {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                let manifest = entry.path().join("agent.yaml");
                if manifest.is_file() {
                    manifests.push(manifest);
                }
            }
        }
        manifests.sort();
        let data_environment = self.data_environment();
        let mut agents = Vec::new();
        for manifest_path in manifests {
            let text = match fs::read_to_string(&manifest_path) {
                Ok(text) => text,
                Err(error) => {
                    warnings.push(format!(
                        "agent manifest {} cannot be read: {error}",
                        manifest_path.display()
                    ));
                    continue;
                }
            };
            let manifest: AgentManifest = match serde_yaml::from_str(&text) {
                Ok(manifest) => manifest,
                Err(error) => {
                    warnings.push(format!(
                        "agent manifest {} is invalid: {error}",
                        manifest_path.display()
                    ));
                    continue;
                }
            };
            if !valid_agent_id(&manifest.id) {
                warnings.push(format!(
                    "agent manifest {} has an invalid id",
                    manifest_path.display()
                ));
                continue;
            }
            let prompt = manifest_path
                .parent()
                .expect("agent manifest always has a parent")
                .join(&manifest.prompt);
            if !prompt.is_file() {
                warnings.push(format!(
                    "agent {} is missing its prompt file {}",
                    manifest.id,
                    prompt.display()
                ));
                continue;
            }
            let runtime_name = format!("{}-{}", self.environment, manifest.id);
            agents.push(AgentRecord {
                id: manifest.id,
                name: manifest.name,
                version: manifest.version,
                description: manifest.description,
                profile: manifest.profile,
                os: manifest.os,
                available: manifest
                    .scope
                    .iter()
                    .any(|scope| scope == &data_environment),
                scope: manifest.scope,
                runtime: manifest.runtime,
                catalog_path: manifest_path
                    .parent()
                    .expect("agent manifest always has a parent")
                    .to_string_lossy()
                    .into_owned(),
                runtime_name,
                runtime_id: None,
                status: "not-started".into(),
                live: false,
            });
        }
        agents.sort_by(|left, right| left.id.cmp(&right.id));
        attach_agent_state(&mut agents, runtimes);
        Ok(agents)
    }

    fn load_os_packages(&self, warnings: &mut Vec<String>) -> Result<Vec<OsPackage>> {
        let index_path = self.paths.os_registry.join("state/index.json");
        let assignments = match self.load_os_assignments(warnings) {
            Ok(assignments) => assignments,
            Err(error) => {
                warnings.push(format!("OS assignments: {error:#}"));
                Vec::new()
            }
        };
        if !path_is_file_or_directory(&index_path, true)? {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&index_path)
            .with_context(|| format!("cannot read {}", index_path.display()))?;
        let index: JsonValue = serde_json::from_str(&text)
            .with_context(|| format!("cannot parse {}", index_path.display()))?;
        let package_values = index
            .as_object()
            .and_then(|object| object.get("packages"))
            .and_then(JsonValue::as_array)
            .ok_or_else(|| anyhow!("{} does not contain a packages array", index_path.display()))?;
        let data_environment = self.data_environment();
        let mut packages = Vec::new();
        for value in package_values {
            let raw: OsManifest = match serde_json::from_value(value.clone()) {
                Ok(raw) => raw,
                Err(error) => {
                    warnings.push(format!("OS registry contains an invalid package: {error}"));
                    continue;
                }
            };
            if !valid_kebab_id(&raw.id)
                || raw.name.trim().is_empty()
                || raw.version.trim().is_empty()
                || raw.scope.is_empty()
            {
                warnings.push(format!(
                    "OS registry contains an incomplete package {}@{}",
                    raw.id, raw.version
                ));
                continue;
            }
            let reference = format!("{}@{}", raw.id, raw.version);
            let mut package_assignments: Vec<String> = assignments
                .iter()
                .filter(|assignment| assignment.reference == reference)
                .map(|assignment| format!("{}:{}", assignment.scope, assignment.target))
                .collect();
            package_assignments.sort();
            package_assignments.dedup();
            packages.push(OsPackage {
                id: raw.id,
                name: raw.name,
                version: raw.version,
                description: raw.description,
                available: raw.scope.iter().any(|scope| {
                    scope == "global" || scope == &data_environment || scope == "environment"
                }),
                scope: raw.scope,
                dependencies: raw.dependencies,
                capabilities: raw.capabilities,
                skills: raw.skills,
                workflows: raw.workflows,
                agents: raw.agents,
                tools: raw.tools,
                commands: raw.commands,
                knowledge: raw.knowledge,
                evals: raw.evals,
                assignments: package_assignments,
            });
        }
        let installed: HashSet<String> = packages
            .iter()
            .map(|package| format!("{}@{}", package.id, package.version))
            .collect();
        for assignment in &assignments {
            if !installed.contains(&assignment.reference) {
                warnings.push(format!(
                    "OS assignment references an uninstalled package: {}",
                    assignment.reference
                ));
            }
        }
        packages.sort_by(|left, right| (&left.id, &left.version).cmp(&(&right.id, &right.version)));
        Ok(packages)
    }

    fn load_os_assignments(&self, warnings: &mut Vec<String>) -> Result<Vec<OsAssignment>> {
        if !path_is_file_or_directory(&self.paths.os_assignments, true)? {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&self.paths.os_assignments)
            .with_context(|| format!("cannot read {}", self.paths.os_assignments.display()))?;
        let document: YamlValue = serde_yaml::from_str(&text)
            .with_context(|| format!("cannot parse {}", self.paths.os_assignments.display()))?;
        let Some(records) =
            yaml_mapping_get(&document, "assignments").and_then(YamlValue::as_sequence)
        else {
            bail!(
                "{} does not contain an assignments list",
                self.paths.os_assignments.display()
            );
        };
        let mut assignments = Vec::new();
        for record in records {
            if let Some(reference) = record.as_str() {
                assignments.push(OsAssignment {
                    reference: reference.to_owned(),
                    scope: "legacy".into(),
                    target: "unscoped".into(),
                });
                continue;
            }
            let Some(mapping) = record.as_mapping() else {
                warnings.push("OS assignment is neither a reference nor a mapping".into());
                continue;
            };
            let string = |key: &str| {
                mapping
                    .get(YamlValue::String(key.into()))
                    .and_then(YamlValue::as_str)
                    .map(str::to_owned)
            };
            let (Some(reference), Some(scope), Some(target)) =
                (string("os"), string("scope"), string("target"))
            else {
                warnings.push("OS assignment is missing os, scope, or target".into());
                continue;
            };
            assignments.push(OsAssignment {
                reference,
                scope,
                target,
            });
        }
        Ok(assignments)
    }

    fn load_mcp_servers(&self, warnings: &mut Vec<String>) -> Vec<CapabilityRecord> {
        // Keep the expensive parsing cached, but reflect config replacement,
        // deletion and authentication changes on the very next refresh.
        let stamps = [
            &self.paths.hermes_config,
            &self.paths.claude_config,
            &self.paths.codex_config,
            &self.paths.opencode_config,
            &self.paths.opencode_config_fallback,
            &self.paths.composio_auth,
            &self.paths.composio_inventory,
        ]
        .map(|path| FileStamp::of(path))
        .to_vec();
        if let Ok(cache) = self.mcp_inventory.lock()
            && let Some((read_at, cached_stamps, records, cached_warnings)) = cache.as_ref()
            && read_at.elapsed() < MCP_INVENTORY_TTL
            && *cached_stamps == stamps
        {
            warnings.extend(cached_warnings.iter().cloned());
            return records.clone();
        }
        let mut fresh_warnings = Vec::new();
        let records = self.read_mcp_servers(&mut fresh_warnings);
        if let Ok(mut cache) = self.mcp_inventory.lock() {
            *cache = Some((
                Instant::now(),
                stamps,
                records.clone(),
                fresh_warnings.clone(),
            ));
        }
        warnings.extend(fresh_warnings);
        records
    }

    fn read_mcp_servers(&self, warnings: &mut Vec<String>) -> Vec<CapabilityRecord> {
        let mut records = BTreeMap::new();
        let home = env::var_os("HOME").map(PathBuf::from);
        let home_relative = |path: &Path| match home
            .as_deref()
            .and_then(|home| path.strip_prefix(home).ok())
        {
            Some(rest) => format!("~/{}", rest.display()),
            None => path.display().to_string(),
        };
        for (source, file, section, result) in [
            (
                "Hermes",
                &self.paths.hermes_config,
                "mcp_servers",
                load_hermes_mcp_servers(&self.paths.hermes_config),
            ),
            (
                "Claude",
                &self.paths.claude_config,
                "mcpServers",
                load_claude_mcp_servers(&self.paths.claude_config),
            ),
            (
                "Codex",
                &self.paths.codex_config,
                "mcp_servers",
                load_codex_mcp_servers(&self.paths.codex_config),
            ),
            (
                "OpenCode",
                &self.paths.opencode_config,
                "mcp",
                load_json_mcp_servers(&self.paths.opencode_config, "OpenCode", "mcp"),
            ),
            (
                "OpenCode",
                &self.paths.opencode_config_fallback,
                "mcp",
                load_json_mcp_servers(&self.paths.opencode_config_fallback, "OpenCode", "mcp"),
            ),
        ] {
            match result {
                Ok(source_records) => {
                    for mut record in source_records {
                        record.configs = vec![McpConfig {
                            source: source.into(),
                            file: home_relative(file),
                            key: format!("{section}.{}", record.name),
                        }];
                        merge_mcp_record(&mut records, record);
                    }
                }
                Err(error) => warn(warnings, &format!("MCP inventory ({source})"), error),
            }
        }

        if executable_in_paths(&self.paths.executable_paths, "composio") {
            match composio_authenticated(&self.paths.composio_auth) {
                Ok(connected) => {
                    let toolkits = if connected {
                        match composio_toolkits(&self.paths.composio_inventory) {
                            Ok(toolkits) => toolkits,
                            Err(error) => {
                                warn(warnings, "MCP inventory (Composio)", error);
                                Vec::new()
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    merge_mcp_record(
                        &mut records,
                        CapabilityRecord {
                            report: None,
                            name: "Composio".into(),
                            sources: vec!["Composio".into()],
                            transport: "CLI · link/tools list".into(),
                            status: if connected {
                                "connected"
                            } else {
                                "setup-required"
                            }
                            .into(),
                            toolkits,
                            configs: Vec::new(),
                        },
                    );
                }
                Err(error) => warn(warnings, "MCP inventory (Composio)", error),
            }
        }
        records.into_values().collect()
    }

    fn load_providers(&self) -> Vec<ProviderRecord> {
        let hermes = executable_in_paths(&self.paths.executable_paths, "hermes");
        let claude = executable_in_paths(&self.paths.executable_paths, "claude");
        let codex = executable_in_paths(&self.paths.executable_paths, "codex");
        let openrouter = configured_env_key(&self.paths.hermes_env, "OPENROUTER_API_KEY")
            || env::var_os("OPENROUTER_API_KEY").is_some_and(|value| !value.is_empty());
        // Linux keeps the Claude Code login in a credentials file; macOS
        // keeps it in the Keychain and records the signed-in account in the
        // main config instead.
        let claude_ready =
            configured_json_path(
                &self.paths.claude_credentials,
                &["claudeAiOauth", "accessToken"],
            ) || configured_json_path(&self.paths.claude_config, &["oauthAccount", "accountUuid"]);
        let codex_ready = configured_json_path(&self.paths.codex_auth, &["OPENAI_API_KEY"])
            || configured_json_path(&self.paths.codex_auth, &["tokens", "access_token"]);
        [
            (
                "hermes",
                "Hermes",
                hermes,
                self.paths.hermes_config.is_file(),
                "hermes",
            ),
            ("claude", "Claude Code", claude, claude_ready, "claude"),
            ("codex", "Codex", codex, codex_ready, "codex"),
            (
                "openrouter",
                "Hermes · OpenRouter",
                hermes,
                openrouter,
                "hermes --provider openrouter",
            ),
            (
                "opencode",
                "OpenCode",
                executable_in_paths(&self.paths.executable_paths, "opencode"),
                true,
                "opencode",
            ),
            ("terminal", "Terminal", login_shell_exists(), true, "$SHELL"),
            (
                "unlock",
                "Unlock Agent",
                hermes,
                self.paths
                    .hermes_config
                    .parent()
                    .is_some_and(|root| root.join("profiles/unlock-agent").is_dir()),
                "unlock-agent",
            ),
        ]
        .into_iter()
        .map(
            |(id, name, installed, configured, command)| ProviderRecord {
                id: id.into(),
                name: name.into(),
                installed,
                configured: installed && configured,
                command: command.into(),
            },
        )
        .collect()
    }

    fn load_profiles(&self) -> Result<Vec<ProfileRecord>> {
        if !path_is_file_or_directory(&self.paths.topology_status, true)? {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&self.paths.topology_status)
            .with_context(|| format!("cannot read {}", self.paths.topology_status.display()))?;
        let value: JsonValue = serde_json::from_str(&text)
            .with_context(|| format!("cannot parse {}", self.paths.topology_status.display()))?;
        let profiles = value
            .get("profiles")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| anyhow!("topology snapshot has no profiles array"))?;
        let mut records = Vec::new();
        for profile in profiles {
            match serde_json::from_value::<ProfileRecord>(profile.clone()) {
                Ok(record) => records.push(record),
                Err(error) => bail!("topology snapshot contains an invalid profile: {error}"),
            }
        }
        records.sort_by_key(|record| {
            ["operator", "agentik", "mission", "private"]
                .iter()
                .position(|profile| profile == &record.profile_id)
                .unwrap_or(usize::MAX)
        });
        Ok(records)
    }

    fn load_skills(&self, warnings: &mut Vec<String>) -> Result<Vec<SkillEntry>> {
        // Ordered C X H S: the letters column reads the same everywhere.
        let roots = [
            (&self.paths.claude_skills, 'C', "claude", false),
            (&self.paths.codex_skills, 'X', "codex", true),
            // Hermes groups its skills in category folders.
            (&self.paths.hermes_skills, 'H', "hermes", true),
            (&self.paths.shared_skills, 'S', "shared", false),
        ];
        let mut found: BTreeMap<String, SkillEntry> = BTreeMap::new();
        for (root, letter, source, nested) in roots {
            match scan_skill_root(root, nested) {
                Ok(records) => {
                    for record in records {
                        let entry =
                            found
                                .entry(record.name.clone())
                                .or_insert_with(|| SkillEntry {
                                    name: record.name.clone(),
                                    sources: Vec::new(),
                                    description: None,
                                });
                        if entry.description.is_none() {
                            entry.description = skill_description(&record.manifest);
                        }
                        entry.sources.push(SkillSource {
                            letter,
                            source: source.into(),
                            path: record.manifest.to_string_lossy().into_owned(),
                        });
                    }
                }
                Err(error) => warnings.push(format!(
                    "skill source {} at {} cannot be read: {error:#}",
                    source,
                    root.display()
                )),
            }
        }
        Ok(found.into_values().collect())
    }

    fn load_rules(&self) -> Result<Vec<RuleRecord>> {
        if !self.paths.rules_config.is_file() {
            return Ok(Vec::new());
        }
        let contents = fs::read_to_string(&self.paths.rules_config)
            .with_context(|| format!("cannot read {}", self.paths.rules_config.display()))?;
        let document: RuleDocument = serde_yaml::from_str(&contents)
            .with_context(|| format!("cannot parse {}", self.paths.rules_config.display()))?;
        let source = self.paths.rules_config.to_string_lossy().into_owned();
        let mut records = Vec::new();
        let mut ids = HashSet::new();
        for mut rule in document.rules {
            rule.id = rule.id.trim().to_ascii_lowercase();
            rule.title = rule.title.trim().to_owned();
            rule.content = rule.content.trim().to_owned();
            if !valid_kebab_id(&rule.id) || rule.title.is_empty() || rule.content.is_empty() {
                bail!("rules registry contains an incomplete rule {}", rule.id);
            }
            if !ids.insert(rule.id.clone()) {
                bail!("rules registry contains duplicate rule {}", rule.id);
            }
            if rule.providers.is_empty() {
                rule.providers.push("*".into());
            }
            rule.providers.sort();
            rule.providers.dedup();
            rule.source.clone_from(&source);
            records.push(rule);
        }
        Ok(records)
    }

    fn data_environment(&self) -> String {
        if self.environment == "collective" {
            "mission".into()
        } else {
            self.environment.clone()
        }
    }
}

#[derive(Debug, Deserialize)]
struct RuleDocument {
    #[serde(default)]
    rules: Vec<RuleRecord>,
}

/// Fill each agent's runtime fields from the current sessions: the newest
/// managed (or synced) conversation gives `runtime_id`, `status` and `live`.
/// Pure and in memory, so it runs on every refresh without reading the catalog.
pub fn attach_agent_state(agents: &mut [AgentRecord], runtimes: &[RuntimeRecord]) {
    for agent in agents {
        let prefix = format!("{}-", agent.runtime_name);
        let mut conversations = runtimes
            .iter()
            .filter(|record| record.name == agent.runtime_name || record.name.starts_with(&prefix))
            .collect::<Vec<_>>();
        conversations.sort_by(|left, right| {
            right
                .live
                .cmp(&left.live)
                .then_with(|| right.last_activity.total_cmp(&left.last_activity))
        });
        // An unmanaged RMUX name must not impersonate an installed agent.
        // Synced Hermes conversations are allowed only when they carry a
        // canonical native_session.
        let running = conversations
            .iter()
            .copied()
            .find(|record| record.managed || record.native_session.is_some());
        let synced = conversations
            .iter()
            .filter(|record| record.native_session.is_some())
            .count();
        agent.runtime_id = running.map(|record| record.id.clone());
        agent.status = running
            .map(|record| match &record.source {
                // The Library has no source column: the channel stays in
                // the agent's status word.
                Source::HermesChat(channel) => format!("{channel} · {}", record.status),
                Source::HermesCli => format!("cli · {}", record.status),
                _ => record.status.clone(),
            })
            .unwrap_or_else(|| {
                if synced > 0 {
                    format!("{synced} synced")
                } else {
                    "not-started".into()
                }
            });
        agent.live = running.is_some_and(|record| record.live);
    }
}

fn executable_in_paths(paths: &[PathBuf], name: &str) -> bool {
    paths.iter().any(|directory| {
        let Ok(metadata) = fs::metadata(directory.join(name)) else {
            return false;
        };
        #[cfg(unix)]
        return metadata.is_file() && metadata.permissions().mode() & 0o111 != 0;
        #[cfg(not(unix))]
        return metadata.is_file();
    })
}

/// True when `$SHELL` (else `/bin/zsh`, then `/bin/bash`) is an executable
/// file: the Terminal launch target can start a login shell.
fn login_shell_exists() -> bool {
    let executable = |path: &Path| {
        fs::metadata(path).is_ok_and(|meta| {
            #[cfg(unix)]
            {
                meta.is_file() && meta.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                meta.is_file()
            }
        })
    };
    env::var_os("SHELL")
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from("/bin/zsh"), PathBuf::from("/bin/bash")])
        .any(|path| executable(&path))
}

fn configured_env_key(path: &Path, key: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|contents| {
        contents.lines().any(|line| {
            line.trim_start()
                .strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('='))
                .is_some_and(|value| !value.trim().trim_matches(['\'', '"']).is_empty())
        })
    })
}

fn configured_json_path(path: &Path, keys: &[&str]) -> bool {
    let Ok(contents) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(mut value) = serde_json::from_str::<JsonValue>(&contents) else {
        return false;
    };
    for key in keys {
        let Some(next) = value.get(*key).cloned() else {
            return false;
        };
        value = next;
    }
    match value {
        JsonValue::String(value) => !value.trim().is_empty(),
        JsonValue::Null => false,
        value => !matches!(value, JsonValue::Bool(false)),
    }
}

#[derive(Debug)]
struct RawRuntime {
    id: String,
    name: String,
    title: Option<String>,
    kind: String,
    environment: String,
    client: Option<String>,
    project: Option<String>,
    mission: Option<String>,
    native_session: Option<String>,
    hermes_profile: Option<String>,
    rmux_session: String,
    cwd: String,
    status: String,
    created_at: f64,
    last_activity: f64,
    signal: Option<String>,
    signal_reason: Option<String>,
    signal_at: Option<f64>,
    signal_source: Option<String>,
    seen_at: Option<f64>,
}

#[derive(Debug)]
struct RawControlObject {
    id: String,
    environment: String,
    kind: String,
    slug: String,
    name: String,
    parent_id: Option<String>,
    status: String,
    path: Option<String>,
    metadata_json: String,
    created_at: f64,
    updated_at: f64,
}

#[derive(Debug, Deserialize)]
struct AgentManifest {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    scope: Vec<String>,
    #[serde(default = "default_agent_runtime")]
    runtime: String,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    os: Vec<String>,
    #[serde(default = "default_agent_prompt")]
    prompt: String,
}

#[derive(Debug, Deserialize)]
struct OsManifest {
    id: String,
    name: String,
    version: String,
    description: String,
    scope: Vec<String>,
    #[serde(default)]
    dependencies: Vec<String>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    workflows: Vec<String>,
    #[serde(default)]
    agents: Vec<String>,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    commands: Vec<String>,
    #[serde(default)]
    knowledge: Vec<String>,
    #[serde(default)]
    evals: Vec<String>,
}

#[derive(Clone, Debug)]
struct OsAssignment {
    reference: String,
    scope: String,
    target: String,
}

fn discover_bundled_catalog() -> PathBuf {
    let mut candidates = Vec::new();
    if let Some(home) = std::env::var_os("HERMES_HOME") {
        candidates.push(PathBuf::from(home).join("agents"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        candidates.push(home.join(".hermes/agents"));
        candidates.push(home.join(".local/share/agk/agents"));
    }
    if let Some(root) = std::env::var_os("AGK_TERMINAL_ROOT") {
        candidates.push(PathBuf::from(root).join("agents"));
    }
    if let Some(root) = std::env::var_os("AGK_INSTALL_ROOT") {
        candidates.push(PathBuf::from(root).join("agents"));
    }
    // Last-resort compatibility for machines that have not migrated yet.
    candidates.push(PathBuf::from("/opt/agentik/hermes/current/agents"));
    candidates
        .into_iter()
        .find(|path| path.is_dir())
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../hermes/agents"))
}

fn default_agent_runtime() -> String {
    "hermes".into()
}

fn default_agent_prompt() -> String {
    "prompt.md".into()
}

/// Reads the open messaging conversations of one Hermes state database.
/// The messaging conversations and the CLI sessions of one Hermes store,
/// on one read-only connection.
fn read_hermes_rows(database: &Path) -> Result<HermesRows> {
    let Some(connection) = open_read_only(database)? else {
        return Ok(HermesRows::default());
    };
    // A profile that never chatted may have no sessions table yet.
    let Some(columns) = optional_table_columns(&connection, "sessions")? else {
        return Ok(HermesRows::default());
    };
    Ok(HermesRows {
        gateway: read_gateway_rows(&connection, &columns)?,
        cli: sources::read_cli_rows(&connection, &columns)?,
    })
}

fn read_gateway_rows(
    connection: &Connection,
    columns: &HashSet<String>,
) -> Result<Vec<GatewayRow>> {
    if !["id", "source", "session_key", "started_at"]
        .iter()
        .all(|column| columns.contains(*column))
    {
        return Ok(Vec::new());
    }
    let expression = |column: &str, fallback: &str| {
        if columns.contains(column) {
            format!("COALESCE({column},{fallback})")
        } else {
            fallback.to_owned()
        }
    };
    let mut clauses = vec![
                "session_key IS NOT NULL".to_owned(),
                "TRIM(session_key) <> ''".to_owned(),
                "LOWER(source) IN ('discord','telegram','slack','whatsapp','matrix','signal','google_chat','mattermost','feishu')".to_owned(),
            ];
    if columns.contains("ended_at") {
        clauses.push("ended_at IS NULL".into());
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
    let last_activity = expression("last_activity_at", "started_at");
    let sql = format!(
        "SELECT id,COALESCE(source,'hermes'),{}, {},started_at,{} \
                 FROM sessions WHERE {} ORDER BY {} DESC LIMIT 100",
        expression("title", "''"),
        expression("cwd", "''"),
        last_activity,
        clauses.join(" AND "),
        last_activity,
    );
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, f64>(4)?,
            row.get::<_, f64>(5)?,
        ))
    })?;
    let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn open_read_only(path: &Path) -> Result<Option<Connection>> {
    match fs::metadata(path) {
        Ok(metadata) if !metadata.is_file() => bail!("{} is not a regular file", path.display()),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", path.display()));
        }
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("cannot open {} read-only", path.display()))?;
    // runtime.db uses the rollback journal: a hook's commit briefly blocks
    // readers. Waiting a little (on the blocking worker, never the input
    // loop) keeps a refresh from falling back to unmanaged rows.
    connection.busy_handler(Some(bounded_busy))?;
    Ok(Some(connection))
}

/// The longest a TUI read or write waits for one SQLite lock (STEP3-SPEC
/// §5.3). Kept well under the 300 ms the spec allows for a failed write.
pub const LOCK_WAIT: Duration = Duration::from_millis(200);

/// SQLite busy handler bounded by the clock. SQLite's own handler adds up
/// its planned sleeps, and each sleep overshoots on a loaded Mac, so
/// `busy_timeout(250 ms)` measured about 315 ms. This one stops once
/// `LOCK_WAIT` has really passed since the first try of this lock.
fn bounded_busy(count: i32) -> bool {
    thread_local! {
        static FIRST_TRY: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    let now = Instant::now();
    let first = FIRST_TRY.with(|cell| {
        let first = match cell.get() {
            Some(first) if count > 0 => first,
            _ => now,
        };
        cell.set(Some(first));
        first
    });
    let waited = now.saturating_duration_since(first);
    if waited >= LOCK_WAIT {
        return false;
    }
    std::thread::sleep((LOCK_WAIT - waited).min(Duration::from_millis(5)));
    true
}

/// runtime.db opened read-write, never created, with the bounded wait.
fn open_runtime_for_write(runtime_db: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(
        runtime_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open {}", runtime_db.display()))?;
    connection.busy_handler(Some(bounded_busy))?;
    Ok(connection)
}

fn table_columns(connection: &Connection, table: &str) -> Result<HashSet<String>> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
    let columns = rows.collect::<rusqlite::Result<HashSet<_>>>()?;
    if columns.is_empty() {
        bail!("required SQLite table {table} is missing");
    }
    Ok(columns)
}

fn optional_table_columns(connection: &Connection, table: &str) -> Result<Option<HashSet<String>>> {
    let exists = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |row| row.get::<_, bool>(0),
    )?;
    if !exists {
        return Ok(None);
    }
    table_columns(connection, table).map(Some)
}

fn require_columns(columns: &HashSet<String>, required: &[&str], table: &str) -> Result<()> {
    let missing: Vec<_> = required
        .iter()
        .filter(|column| !columns.contains(**column))
        .copied()
        .collect();
    if !missing.is_empty() {
        bail!(
            "SQLite table {table} is missing columns: {}",
            missing.join(", ")
        );
    }
    Ok(())
}

fn path_is_file_or_directory(path: &Path, file: bool) -> Result<bool> {
    match fs::metadata(path) {
        Ok(metadata) if file && metadata.is_file() => Ok(true),
        Ok(metadata) if !file && metadata.is_dir() => Ok(true),
        Ok(_) => bail!(
            "{} is not a {}",
            path.display(),
            if file { "regular file" } else { "directory" }
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("cannot inspect {}", path.display())),
    }
}

fn composio_authenticated(path: &Path) -> Result<bool> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", path.display()));
        }
    };
    let value: JsonValue = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    Ok(value
        .get("api_key")
        .and_then(JsonValue::as_str)
        .is_some_and(|key| !key.trim().is_empty()))
}

fn composio_toolkits(path: &Path) -> Result<Vec<CapabilityToolkitRecord>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", path.display()));
        }
    };
    let document: JsonValue = match serde_json::from_str(&text) {
        Ok(document) => document,
        Err(_) => return Ok(Vec::new()),
    };
    if document.get("schema_version").and_then(JsonValue::as_u64) != Some(1) {
        return Ok(Vec::new());
    }
    let Some(toolkits) = document.get("toolkits").and_then(JsonValue::as_array) else {
        return Ok(Vec::new());
    };
    let mut records = toolkits
        .iter()
        .filter_map(|item| serde_json::from_value::<CapabilityToolkitRecord>(item.clone()).ok())
        .filter(|item| !item.name.trim().is_empty())
        .collect::<Vec<_>>();
    records.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(records)
}

fn projected_runtime_status(stored: &str, live: bool) -> String {
    if !live && !TERMINAL_RUNTIME_STATES.contains(&stored) {
        "interrupted".into()
    } else if live && stored == "interrupted" {
        "running".into()
    } else {
        stored.into()
    }
}

fn visible_rmux_name(name: &str) -> bool {
    // Session names describe work, not UI ownership.  A blanket `-control`
    // filter hid legitimate long-lived workspaces such as `operator-control`.
    // Recursion prevention belongs to the TUI instance that knows which pane
    // it is running inside; see `App::current_rmux_session`.
    !name.is_empty()
}

fn agent_profile_runtime_prefixes(root: &Path, environment: &str) -> HashMap<String, String> {
    let Ok(entries) = fs::read_dir(root) else {
        return HashMap::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let manifest = entry.path().join("agent.yaml");
            let text = fs::read_to_string(manifest).ok()?;
            let definition = serde_yaml::from_str::<AgentManifest>(&text).ok()?;
            let profile = definition.profile?;
            (valid_kebab_id(&profile) && valid_agent_id(&definition.id))
                .then(|| (profile, format!("{environment}-{}", definition.id)))
        })
        .collect()
}

fn hermes_workspace_for_state_db(database: &Path) -> PathBuf {
    let home = database.parent().unwrap_or_else(|| Path::new("/"));
    let workspace = home.join("workspace");
    if workspace.is_dir() {
        return workspace;
    }
    if home.file_name().is_some_and(|name| name == ".hermes") {
        return home
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.to_path_buf());
    }
    // Named profiles always have their own existing Hermes directory, while
    // `workspace/` is optional.  RMUX requires an existing cwd, so fall back
    // to the profile root instead of inventing a path here.
    home.to_path_buf()
}

fn session_title_slug(title: &str, source: &str) -> String {
    let mut slug = String::new();
    let mut separator = false;
    for character in title.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            if separator && !slug.is_empty() && slug.len() < 34 {
                slug.push('-');
            }
            separator = false;
            if slug.len() < 34 {
                slug.push(character);
            }
        } else {
            separator = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.len() < 3 {
        slug = source
            .chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .take(20)
            .collect::<String>()
            .to_ascii_lowercase();
    }
    if slug.len() < 3 {
        "conversation".into()
    } else {
        slug
    }
}

fn unmanaged_runtimes(names: &[String], environment: &str) -> Vec<RuntimeRecord> {
    names
        .iter()
        .filter(|name| visible_rmux_name(name))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|name| unmanaged_runtime(name, environment))
        .collect()
}

fn unmanaged_runtime(name: String, environment: &str) -> RuntimeRecord {
    RuntimeRecord {
        id: format!("rmux:{name}"),
        name: name.clone(),
        title: None,
        kind: "unmanaged".into(),
        environment: environment.into(),
        client: None,
        project: None,
        mission: None,
        native_session: None,
        hermes_profile: None,
        rmux_session: name,
        cwd: String::new(),
        status: "running".into(),
        created_at: 0.0,
        last_activity: 0.0,
        tokens: 0,
        model_usage: Vec::new(),
        managed: false,
        live: true,
        archived_at: None,
        signal: None,
        seen_at: None,
        signal_stamp: None,
        external: None,
        source: Source::External,
    }
}

/// Live process facts for one RMUX session, read from its primary pane.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaneFacts {
    /// True when every pane's process has exited.
    pub dead: bool,
    /// Unix time of the last output in the session.
    pub activity: f64,
    pub created: f64,
    pub path: String,
    pub command: String,
    /// The program owns the whole screen (a full-screen TUI, a pager): RMUX
    /// keeps no scrollback for it, so scrolling belongs to the program.
    pub alternate: bool,
    /// The program asked for mouse events.
    pub mouse: bool,
    /// The program asked for SGR mouse coordinates rather than legacy ones.
    pub mouse_sgr: bool,
    pub start_command: String,
    /// `%N` id of the primary pane; empty from a legacy listing. A recreated
    /// session gets a new id even within the same second.
    pub pane_id: String,
}

impl PaneFacts {
    /// True when a plain shell owns the prompt instead of an agent CLI.
    pub fn runs_shell(&self) -> bool {
        const SHELLS: [&str; 9] = [
            "zsh", "bash", "sh", "fish", "dash", "ksh", "tcsh", "nu", "pwsh",
        ];
        SHELLS.contains(&self.command.trim_start_matches('-'))
    }
}

/// `rmux list-panes -a -F` template understood by [`parse_pane_facts`].
/// The start command stays last because it is the only free-form field.
pub const PANE_FACTS_FORMAT: &str = "#{session_name}\t#{pane_dead}\t#{pane_activity}\t#{session_created}\t#{pane_current_path}\t#{pane_current_command}\t#{alternate_on}\t#{mouse_any_flag}\t#{mouse_sgr_flag}\t#{pane_id}\t#{pane_start_command}";

pub fn parse_pane_facts(listing: &str) -> HashMap<String, PaneFacts> {
    let mut facts: HashMap<String, PaneFacts> = HashMap::new();
    for line in listing.lines() {
        // Current listings carry the pane id before the start command;
        // legacy ten-field lines are still accepted.
        let mut fields = line.splitn(11, '\t').collect::<Vec<_>>();
        let pane_id = if fields.len() == 11 && fields[9].starts_with('%') {
            fields.remove(9).to_owned()
        } else {
            fields = line.splitn(10, '\t').collect::<Vec<_>>();
            String::new()
        };
        if fields.len() != 10 || fields[0].is_empty() {
            continue;
        }
        let dead = fields[1] == "1";
        let activity = fields[2].parse::<f64>().unwrap_or(0.0);
        match facts.get_mut(fields[0]) {
            // Additional panes only refine liveness and recency; identity
            // comes from the primary pane that launched the provider.
            Some(existing) => {
                existing.dead &= dead;
                existing.activity = existing.activity.max(activity);
            }
            None => {
                facts.insert(
                    fields[0].to_owned(),
                    PaneFacts {
                        dead,
                        activity,
                        created: fields[3].parse::<f64>().unwrap_or(0.0),
                        path: fields[4].to_owned(),
                        command: fields[5].to_owned(),
                        alternate: fields[6] == "1",
                        mouse: fields[7] == "1",
                        mouse_sgr: fields[8] == "1",
                        start_command: fields[9].trim_matches('"').to_owned(),
                        pane_id,
                    },
                );
            }
        }
    }
    facts
}

/// Names what is really running in a pane, for sessions AGK did not create.
pub fn infer_session_kind(start_command: &str, current_command: &str) -> String {
    let words = start_command
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|character| character == '"' || character == '\'')
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .trim_start_matches('-')
                .to_ascii_lowercase()
        })
        .collect::<Vec<_>>();
    let has = |name: &str| words.iter().any(|word| word == name);
    if has("hermes") {
        return if has("openrouter") {
            "openrouter".into()
        } else {
            "hermes".into()
        };
    }
    for provider in ["claude", "codex", "opencode", "pi"] {
        if has(provider) {
            return provider.into();
        }
    }
    let current = current_command
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .trim_start_matches('-')
        .to_ascii_lowercase();
    const SHELLS: [&str; 7] = ["zsh", "bash", "fish", "sh", "dash", "nu", "login"];
    for provider in ["hermes", "claude", "codex", "opencode", "pi"] {
        if current == provider {
            return provider.into();
        }
    }
    // Claude Code names its process after its version (`2.1.31`), also
    // when it was started by hand in a shell: a probable agent, never
    // classed by what it prints.
    if version_like(&current) {
        return "agent".into();
    }
    if SHELLS.contains(&current.as_str())
        || words.is_empty()
        || words.iter().any(|word| SHELLS.contains(&word.as_str()))
    {
        return "shell".into();
    }
    if current.is_empty() || !current.chars().any(char::is_alphabetic) {
        "terminal".into()
    } else {
        current
    }
}

/// `2.1.31`: digits separated by dots, at least one dot.
fn version_like(command: &str) -> bool {
    command.contains('.')
        && command.split('.').all(|part| {
            !part.is_empty() && part.chars().all(|character| character.is_ascii_digit())
        })
}

/// Replaces stored guesses with what RMUX reports right now.
///
/// The registry only learns a session's status when a CLI command happens to
/// reconcile it, so a mirrored agent could read "idle" while streaming.
/// Sessions started outside AGK additionally get their real provider,
/// working directory and age instead of an opaque "unmanaged" row.
pub fn apply_pane_facts(
    snapshot: &mut RegistrySnapshot,
    facts: &HashMap<String, PaneFacts>,
    now: f64,
) {
    for runtime in snapshot.runtimes.iter_mut().filter(|runtime| runtime.live) {
        let Some(pane) = facts.get(&runtime.rmux_session) else {
            continue;
        };
        // Where the program is now, not where the session was launched.
        if !pane.path.is_empty() {
            runtime.cwd.clone_from(&pane.path);
        }
        if !runtime.managed {
            if runtime.kind == "unmanaged" {
                runtime.kind = infer_session_kind(&pane.start_command, &pane.command);
            }
            if runtime.created_at <= 0.0 {
                runtime.created_at = pane.created;
                // A stable sort key: creation never changes, so the list
                // does not reshuffle while agents produce output.
                runtime.last_activity = pane.created;
            }
        }
        if pane.dead {
            runtime.status = "exited".into();
        } else if !TERMINAL_RUNTIME_STATES.contains(&runtime.status.as_str()) && pane.activity > 0.0
        {
            let quiet = now - pane.activity;
            runtime.status = if quiet < 15.0 {
                "working"
            } else if quiet < 300.0 {
                "running"
            } else {
                "idle"
            }
            .into();
        }
    }
    snapshot.runtimes.sort_by(|left, right| {
        right
            .last_activity
            .total_cmp(&left.last_activity)
            .then_with(|| left.name.cmp(&right.name))
    });
    attach_projects(snapshot);
}

#[derive(Debug)]
struct HermesSessionCandidate {
    id: String,
    cwd: String,
    started_at: f64,
    provider: String,
    title: String,
}

/// Join new Hermes terminals read-only when their durable runtime row predates
/// Hermes' own generated session id. A tight time/cwd match avoids presenting
/// another terminal's usage; ambiguous matches deliberately remain unknown.
fn resolve_hermes_session_links(
    connection: &Connection,
    runtimes: &[RuntimeRecord],
) -> Result<Vec<Option<String>>> {
    const MATCH_WINDOW_SECONDS: f64 = 30.0;
    const AMBIGUITY_MARGIN_SECONDS: f64 = 1.0;

    let mut links = runtimes
        .iter()
        .map(|runtime| runtime.native_session.clone())
        .collect::<Vec<_>>();
    let candidates_for_runtime = runtimes
        .iter()
        .enumerate()
        .filter(|(_, runtime)| {
            runtime.native_session.is_none()
                && runtime.managed
                && runtime.live
                && runtime.created_at > 0.0
                && !runtime.cwd.is_empty()
                && matches!(
                    runtime.kind.to_ascii_lowercase().as_str(),
                    "hermes" | "openrouter"
                )
        })
        .collect::<Vec<_>>();
    if candidates_for_runtime.is_empty() {
        return Ok(links);
    }

    let columns = table_columns(connection, "sessions")?;
    if !["id", "cwd", "started_at"]
        .iter()
        .all(|column| columns.contains(*column))
    {
        return Ok(links);
    }
    let lower = candidates_for_runtime
        .iter()
        .map(|(_, runtime)| runtime.created_at)
        .fold(f64::INFINITY, f64::min)
        - MATCH_WINDOW_SECONDS;
    let upper = candidates_for_runtime
        .iter()
        .map(|(_, runtime)| runtime.created_at)
        .fold(f64::NEG_INFINITY, f64::max)
        + MATCH_WINDOW_SECONDS;
    let provider_column = if columns.contains("billing_provider") {
        "COALESCE(billing_provider,'')"
    } else {
        "''"
    };
    let title_column = if columns.contains("title") {
        "COALESCE(title,'')"
    } else {
        "''"
    };
    let sql = format!(
        "SELECT id,COALESCE(cwd,''),started_at,{provider_column},{title_column} \
         FROM sessions WHERE started_at BETWEEN ?1 AND ?2"
    );
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map([lower, upper], |row| {
        Ok(HermesSessionCandidate {
            id: row.get(0)?,
            cwd: row.get(1)?,
            started_at: row.get(2)?,
            provider: row.get(3)?,
            title: row.get(4)?,
        })
    })?;
    let candidates = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut reserved = links.iter().flatten().cloned().collect::<HashSet<_>>();

    for (index, runtime) in candidates_for_runtime {
        // AGK names the Hermes conversation after the terminal at launch,
        // which identifies it exactly and before it records a directory.
        if let Some(named) = candidates.iter().find(|candidate| {
            candidate.title == runtime.name
                && !reserved.contains(&candidate.id)
                && (candidate.started_at - runtime.created_at).abs() <= MATCH_WINDOW_SECONDS
        }) {
            links[index] = Some(named.id.clone());
            reserved.insert(named.id.clone());
            continue;
        }
        let mut matches = candidates
            .iter()
            .filter(|candidate| {
                !reserved.contains(&candidate.id)
                    && candidate.cwd == runtime.cwd
                    && (candidate.started_at - runtime.created_at).abs() <= MATCH_WINDOW_SECONDS
                    && (!runtime.kind.eq_ignore_ascii_case("openrouter")
                        || candidate.provider.eq_ignore_ascii_case("openrouter"))
            })
            .map(|candidate| ((candidate.started_at - runtime.created_at).abs(), candidate))
            .collect::<Vec<_>>();
        matches.sort_by(|left, right| {
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.id.cmp(&right.1.id))
        });
        let Some((best_distance, best)) = matches.first() else {
            continue;
        };
        if matches.get(1).is_some_and(|(next_distance, _)| {
            next_distance - best_distance < AMBIGUITY_MARGIN_SECONDS
        }) {
            continue;
        }
        links[index] = Some(best.id.clone());
        reserved.insert(best.id.clone());
    }
    Ok(links)
}

fn load_session_model_usage(
    connection: &Connection,
    session_ids: &BTreeSet<String>,
) -> Result<HashMap<String, Vec<ModelUsageRecord>>> {
    let placeholders = std::iter::repeat_n("?", session_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let usage_columns =
        optional_table_columns(connection, "session_model_usage")?.unwrap_or_default();
    let mut by_session: HashMap<String, Vec<ModelUsageRecord>> = HashMap::new();

    if ["session_id", "model", "input_tokens", "output_tokens"]
        .iter()
        .all(|column| usage_columns.contains(*column))
    {
        let expression = |column: &str, fallback: &str| {
            if usage_columns.contains(column) {
                format!("COALESCE({column},{fallback})")
            } else {
                fallback.to_owned()
            }
        };
        let sql = format!(
            "SELECT session_id,COALESCE(model,''),{},COALESCE(input_tokens,0),\
             COALESCE(output_tokens,0),{},{},{},{},{} \
             FROM session_model_usage WHERE session_id IN ({placeholders})",
            expression("billing_provider", "''"),
            expression("cache_read_tokens", "0"),
            expression("cache_write_tokens", "0"),
            expression("reasoning_tokens", "0"),
            expression("api_call_count", "0"),
            expression("last_seen", "0.0")
        );
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(session_ids.iter()), |row| {
            Ok((row.get::<_, String>(0)?, usage_from_row(row, 1)?))
        })?;
        for row in rows {
            let (session_id, usage) = row?;
            by_session.entry(session_id).or_default().push(usage);
        }
        for usage in by_session.values_mut() {
            *usage = aggregate_model_usage(usage.iter());
        }
    }

    let missing = session_ids
        .iter()
        .filter(|session_id| !by_session.contains_key(*session_id))
        .cloned()
        .collect::<BTreeSet<_>>();
    if missing.is_empty() {
        return Ok(by_session);
    }

    let columns = table_columns(connection, "sessions")?;
    require_columns(
        &columns,
        &["id", "input_tokens", "output_tokens"],
        "sessions",
    )?;
    let expression = |column: &str, fallback: &str| {
        if columns.contains(column) {
            format!("COALESCE({column},{fallback})")
        } else {
            fallback.to_owned()
        }
    };
    let fallback_placeholders = std::iter::repeat_n("?", missing.len())
        .collect::<Vec<_>>()
        .join(",");
    let last_used_expression = if columns.contains("last_activity_at") {
        "COALESCE(last_activity_at,0.0)".to_owned()
    } else {
        expression("started_at", "0.0")
    };
    let sql = format!(
        "SELECT id,{}, {},COALESCE(input_tokens,0),COALESCE(output_tokens,0),\
         {},{},{},{},{} FROM sessions WHERE id IN ({fallback_placeholders})",
        expression("model", "''"),
        expression("billing_provider", "''"),
        expression("cache_read_tokens", "0"),
        expression("cache_write_tokens", "0"),
        expression("reasoning_tokens", "0"),
        expression("api_call_count", "0"),
        last_used_expression,
    );
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map(params_from_iter(missing.iter()), |row| {
        Ok((row.get::<_, String>(0)?, usage_from_row(row, 1)?))
    })?;
    for row in rows {
        let (session_id, usage) = row?;
        by_session.insert(session_id, vec![usage]);
    }
    Ok(by_session)
}

fn usage_from_row(row: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<ModelUsageRecord> {
    let text = |index: usize, fallback: &str| -> rusqlite::Result<String> {
        let value = row.get::<_, String>(index)?;
        Ok(if value.trim().is_empty() {
            fallback.to_owned()
        } else {
            value
        })
    };
    Ok(ModelUsageRecord {
        model: text(offset, "Unattributed")?,
        provider: text(offset + 1, "Hermes")?,
        input_tokens: nonnegative(row.get(offset + 2)?),
        output_tokens: nonnegative(row.get(offset + 3)?),
        cache_read_tokens: nonnegative(row.get(offset + 4)?),
        cache_write_tokens: nonnegative(row.get(offset + 5)?),
        reasoning_tokens: nonnegative(row.get(offset + 6)?),
        api_calls: nonnegative(row.get(offset + 7)?),
        last_used_at: row.get(offset + 8)?,
    })
}

fn aggregate_model_usage<'a>(
    rows: impl IntoIterator<Item = &'a ModelUsageRecord>,
) -> Vec<ModelUsageRecord> {
    let mut aggregate: BTreeMap<(String, String), ModelUsageRecord> = BTreeMap::new();
    for row in rows {
        let entry = aggregate
            .entry((row.model.clone(), row.provider.clone()))
            .or_insert_with(|| ModelUsageRecord {
                model: row.model.clone(),
                provider: row.provider.clone(),
                ..ModelUsageRecord::default()
            });
        entry.input_tokens = entry.input_tokens.saturating_add(row.input_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(row.output_tokens);
        entry.cache_read_tokens = entry
            .cache_read_tokens
            .saturating_add(row.cache_read_tokens);
        entry.cache_write_tokens = entry
            .cache_write_tokens
            .saturating_add(row.cache_write_tokens);
        entry.reasoning_tokens = entry.reasoning_tokens.saturating_add(row.reasoning_tokens);
        entry.api_calls = entry.api_calls.saturating_add(row.api_calls);
        entry.last_used_at = entry.last_used_at.max(row.last_used_at);
    }
    let mut aggregate = aggregate.into_values().collect::<Vec<_>>();
    aggregate.sort_by(|left, right| {
        right
            .last_used_at
            .total_cmp(&left.last_used_at)
            .then_with(|| left.model.cmp(&right.model))
            .then_with(|| left.provider.cmp(&right.provider))
    });
    aggregate
}

fn nonnegative(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn valid_agent_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    (3..=80).contains(&value.len())
        && matches!(bytes.next(), Some(b'a'..=b'z' | b'0'..=b'9'))
        && bytes.all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

fn valid_kebab_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'0'..=b'9'))
        && bytes.all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        && !value.ends_with('-')
        && !value.contains("--")
}

fn load_hermes_mcp_servers(path: &Path) -> Result<Vec<CapabilityRecord>> {
    let Some(text) = read_optional_text(path)? else {
        return Ok(Vec::new());
    };
    let config: YamlValue =
        serde_yaml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
    let Some(servers) = yaml_mapping_get(&config, "mcp_servers").and_then(YamlValue::as_mapping)
    else {
        return Ok(Vec::new());
    };
    Ok(servers
        .iter()
        .filter_map(|(name, raw)| {
            let name = name.as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            let mapping = raw.as_mapping();
            let configured = |key: &str| {
                mapping
                    .and_then(|mapping| mapping.get(YamlValue::String(key.into())))
                    .is_some_and(yaml_value_is_configured)
            };
            let transport = if configured("url") {
                "http"
            } else if configured("command") {
                "stdio"
            } else {
                "unknown"
            };
            let disabled = mapping
                .and_then(|mapping| mapping.get(YamlValue::String("enabled".into())))
                .is_some_and(|value| value == &YamlValue::Bool(false));
            Some(mcp_declaration(name, "Hermes", transport, disabled))
        })
        .collect())
}

fn load_json_mcp_servers(
    path: &Path,
    source: &str,
    registry_key: &str,
) -> Result<Vec<CapabilityRecord>> {
    let Some(text) = read_optional_text(path)? else {
        return Ok(Vec::new());
    };
    let document: JsonValue = serde_json::from_str(&strip_jsonc(&text))
        .with_context(|| format!("cannot parse {}", path.display()))?;
    let Some(servers) = document.get(registry_key).and_then(JsonValue::as_object) else {
        return Ok(Vec::new());
    };
    Ok(json_mcp_declarations(servers, source))
}

fn load_claude_mcp_servers(path: &Path) -> Result<Vec<CapabilityRecord>> {
    let Some(text) = read_optional_text(path)? else {
        return Ok(Vec::new());
    };
    let document: JsonValue = serde_json::from_str(&strip_jsonc(&text))
        .with_context(|| format!("cannot parse {}", path.display()))?;
    let mut records = BTreeMap::new();
    if let Some(servers) = document.get("mcpServers").and_then(JsonValue::as_object) {
        for record in json_mcp_declarations(servers, "Claude") {
            merge_mcp_record(&mut records, record);
        }
    }
    if let Some(projects) = document.get("projects").and_then(JsonValue::as_object) {
        for project in projects.values() {
            let Some(servers) = project.get("mcpServers").and_then(JsonValue::as_object) else {
                continue;
            };
            for record in json_mcp_declarations(servers, "Claude") {
                merge_mcp_record(&mut records, record);
            }
        }
    }
    Ok(records.into_values().collect())
}

fn json_mcp_declarations(
    servers: &serde_json::Map<String, JsonValue>,
    source: &str,
) -> Vec<CapabilityRecord> {
    servers
        .iter()
        .filter_map(|(name, raw)| {
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            let raw = raw.as_object();
            let configured = |key: &str| {
                raw.and_then(|mapping| mapping.get(key))
                    .is_some_and(json_value_is_configured)
            };
            let declared_type = raw
                .and_then(|mapping| mapping.get("type"))
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            let transport =
                if configured("url") || matches!(declared_type, "remote" | "http" | "sse") {
                    "http"
                } else if configured("command") || matches!(declared_type, "local" | "stdio") {
                    "stdio"
                } else {
                    "unknown"
                };
            let disabled = raw.is_some_and(|mapping| {
                mapping.get("enabled") == Some(&JsonValue::Bool(false))
                    || mapping.get("disabled") == Some(&JsonValue::Bool(true))
            });
            Some(mcp_declaration(name, source, transport, disabled))
        })
        .collect()
}

fn load_codex_mcp_servers(path: &Path) -> Result<Vec<CapabilityRecord>> {
    let Some(text) = read_optional_text(path)? else {
        return Ok(Vec::new());
    };
    #[derive(Default)]
    struct Declaration {
        command: bool,
        url: bool,
        disabled: bool,
    }

    let mut declarations: BTreeMap<String, Declaration> = BTreeMap::new();
    let mut current = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|remainder| remainder.split_once(']').map(|(section, _)| section))
        {
            current = codex_mcp_section_name(section);
            if let Some(name) = &current {
                declarations.entry(name.clone()).or_default();
            }
            continue;
        }
        let Some(name) = current.as_ref() else {
            continue;
        };
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let declaration = declarations
            .get_mut(name)
            .expect("current MCP section always has a declaration");
        match key.trim() {
            "command" => declaration.command = !value.trim().is_empty(),
            "url" => declaration.url = !value.trim().is_empty(),
            "enabled" => declaration.disabled = toml_boolean(value) == Some(false),
            "disabled" => declaration.disabled = toml_boolean(value) == Some(true),
            _ => {}
        }
    }
    Ok(declarations
        .into_iter()
        .map(|(name, declaration)| {
            let transport = if declaration.url {
                "http"
            } else if declaration.command {
                "stdio"
            } else {
                "unknown"
            };
            mcp_declaration(&name, "Codex", transport, declaration.disabled)
        })
        .collect())
}

fn codex_mcp_section_name(section: &str) -> Option<String> {
    let remainder = section.strip_prefix("mcp_servers.")?;
    let name = if let Some(quoted) = remainder.strip_prefix('"') {
        quoted.split('"').next()?
    } else {
        remainder.split('.').next()?
    };
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn mcp_declaration(name: &str, source: &str, transport: &str, disabled: bool) -> CapabilityRecord {
    CapabilityRecord {
        report: None,
        name: name.to_owned(),
        sources: vec![source.to_owned()],
        transport: transport.to_owned(),
        status: if disabled { "disabled" } else { "configured" }.into(),
        toolkits: Vec::new(),
        configs: Vec::new(),
    }
}

fn merge_mcp_record(
    records: &mut BTreeMap<String, CapabilityRecord>,
    mut incoming: CapabilityRecord,
) {
    incoming.sources.sort();
    incoming.sources.dedup();
    let key = incoming.name.to_ascii_lowercase();
    let Some(existing) = records.get_mut(&key) else {
        records.insert(key, incoming);
        return;
    };
    existing.sources.extend(incoming.sources);
    existing.sources.sort();
    existing.sources.dedup();
    existing.transport = merge_mcp_label(&existing.transport, &incoming.transport, "mixed");
    existing.status = merge_mcp_label(&existing.status, &incoming.status, "mixed");
    existing.toolkits.extend(incoming.toolkits);
    existing
        .toolkits
        .sort_by(|left, right| left.name.cmp(&right.name));
    existing
        .toolkits
        .dedup_by(|left, right| left.name == right.name);
    for config in incoming.configs {
        if !existing.configs.contains(&config) {
            existing.configs.push(config);
        }
    }
}

fn merge_mcp_label(existing: &str, incoming: &str, mixed: &str) -> String {
    if existing == incoming {
        existing.to_owned()
    } else if existing == "unknown" {
        incoming.to_owned()
    } else if incoming == "unknown" {
        existing.to_owned()
    } else {
        mixed.to_owned()
    }
}

fn read_optional_text(path: &Path) -> Result<Option<String>> {
    if !path_is_file_or_directory(path, true)? {
        return Ok(None);
    }
    fs::read_to_string(path)
        .map(Some)
        .with_context(|| format!("cannot read {}", path.display()))
}

fn json_value_is_configured(value: &JsonValue) -> bool {
    match value {
        JsonValue::Null => false,
        JsonValue::Bool(value) => *value,
        JsonValue::String(value) => !value.is_empty(),
        JsonValue::Array(value) => !value.is_empty(),
        JsonValue::Object(value) => !value.is_empty(),
        JsonValue::Number(_) => true,
    }
}

fn toml_boolean(value: &str) -> Option<bool> {
    match value.split('#').next()?.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Remove JSONC comments and trailing commas before handing the document to
/// serde_json. String contents, including URL `//`, remain unchanged.
fn strip_jsonc(input: &str) -> String {
    let characters = input.chars().collect::<Vec<_>>();
    let mut output = String::with_capacity(input.len());
    let mut index = 0;
    let mut in_string = false;
    let mut escaped = false;
    while index < characters.len() {
        let character = characters[index];
        if in_string {
            output.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if character == '"' {
            in_string = true;
            output.push(character);
            index += 1;
            continue;
        }
        if character == '/' && characters.get(index + 1) == Some(&'/') {
            index += 2;
            while index < characters.len() && characters[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if character == '/' && characters.get(index + 1) == Some(&'*') {
            index += 2;
            while index + 1 < characters.len()
                && !(characters[index] == '*' && characters[index + 1] == '/')
            {
                if characters[index] == '\n' {
                    output.push('\n');
                }
                index += 1;
            }
            index = (index + 2).min(characters.len());
            continue;
        }
        if character == ',' {
            let next = characters[index + 1..]
                .iter()
                .copied()
                .find(|candidate| !candidate.is_whitespace());
            if matches!(next, Some('}' | ']')) {
                index += 1;
                continue;
            }
        }
        output.push(character);
        index += 1;
    }
    output
}

fn yaml_mapping_get<'a>(value: &'a YamlValue, key: &str) -> Option<&'a YamlValue> {
    value.as_mapping()?.get(YamlValue::String(key.to_owned()))
}

fn yaml_value_is_configured(value: &YamlValue) -> bool {
    match value {
        YamlValue::Null => false,
        YamlValue::Bool(value) => *value,
        YamlValue::String(value) => !value.is_empty(),
        YamlValue::Sequence(value) => !value.is_empty(),
        YamlValue::Mapping(value) => !value.is_empty(),
        _ => true,
    }
}

/// The `description:` of a skill's leading frontmatter, read from the first
/// 4 KiB only; a Hermes `DESCRIPTION.md` gives its first non-empty line.
/// Single line, cut at 200 characters.
pub fn skill_description(manifest: &Path) -> Option<String> {
    use std::io::Read;
    let mut buffer = Vec::with_capacity(4096);
    fs::File::open(manifest)
        .ok()?
        .take(4096)
        .read_to_end(&mut buffer)
        .ok()?;
    let text = String::from_utf8_lossy(&buffer);
    let found = if manifest
        .file_name()
        .is_some_and(|name| name == "DESCRIPTION.md")
    {
        text.lines()
            .map(|line| line.trim().trim_start_matches('#').trim())
            .find(|line| !line.is_empty())
            .map(str::to_owned)
    } else {
        frontmatter_description(&text)
    }?;
    let single = found.split_whitespace().collect::<Vec<_>>().join(" ");
    (!single.is_empty()).then(|| single.chars().take(200).collect())
}

fn frontmatter_description(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut lines = lines.take_while(|line| line.trim() != "---").peekable();
    while let Some(line) = lines.next() {
        let Some(value) = line.strip_prefix("description:") else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() || value == "|" || value == ">" || value == ">-" || value == "|-" {
            // A folded or literal block: the indented lines that follow.
            let mut parts = Vec::new();
            while let Some(next) = lines.peek() {
                if next.starts_with(' ') || next.starts_with('\t') {
                    parts.push(next.trim().to_owned());
                    lines.next();
                } else {
                    break;
                }
            }
            return (!parts.is_empty()).then(|| parts.join(" "));
        }
        return Some(value.trim_matches('"').trim_matches('\'').to_owned());
    }
    None
}

fn scan_skill_root(root: &Path, nested: bool) -> Result<Vec<SkillRecord>> {
    if !path_is_file_or_directory(root, false)? {
        return Ok(Vec::new());
    }
    let mut manifests = BTreeSet::new();
    let mut children = fs::read_dir(root)
        .with_context(|| format!("cannot read {}", root.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        // `is_dir` follows symlinks: linked skills are skills too.
        let child_path = child.path();
        if !child_path.is_dir() {
            continue;
        }
        let skill = child_path.join("SKILL.md");
        if skill.is_file() {
            manifests.insert(skill);
            continue;
        }
        let mut grouped = false;
        if nested {
            let mut grandchildren =
                fs::read_dir(&child_path)?.collect::<std::io::Result<Vec<_>>>()?;
            grandchildren.sort_by_key(|entry| entry.file_name());
            for grandchild in grandchildren {
                let manifest = grandchild.path().join("SKILL.md");
                if manifest.is_file() {
                    manifests.insert(manifest);
                    grouped = true;
                }
            }
        }
        // A folder that only groups skills is a category, not a skill; its
        // DESCRIPTION.md describes the category.
        let description = child_path.join("DESCRIPTION.md");
        if !grouped && description.is_file() {
            manifests.insert(description);
        }
    }
    let mut records = BTreeMap::new();
    for manifest in manifests.into_iter().take(MAX_SKILLS_PER_SOURCE) {
        let Some(name) = manifest.parent().and_then(Path::file_name) else {
            continue;
        };
        let name = name.to_string_lossy().into_owned();
        records.entry(name.clone()).or_insert_with(|| SkillRecord {
            name,
            manifest: manifest.clone(),
        });
    }
    Ok(records.into_values().collect())
}

/// Resolves the folders to scan for projects.
///
/// `projects_root` and `project_roots` in environment.yaml are authoritative
/// when present; otherwise every conventional folder that exists is used, so
/// a fresh install lists the user's repositories without any setup.
pub fn project_roots(environment_config: Option<&str>, home: &Path) -> Vec<PathBuf> {
    let expand = |value: &str| match value.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if value == "~" => home.to_path_buf(),
        None => PathBuf::from(value),
    };
    let config = environment_config
        .and_then(|text| serde_yaml::from_str::<YamlValue>(text).ok())
        .unwrap_or(YamlValue::Null);
    let mut configured = Vec::new();
    if let Some(root) = config.get("projects_root").and_then(YamlValue::as_str) {
        configured.push(expand(root.trim()));
    }
    if let Some(roots) = config.get("project_roots").and_then(YamlValue::as_sequence) {
        configured.extend(
            roots
                .iter()
                .filter_map(YamlValue::as_str)
                .map(|root| expand(root.trim())),
        );
    }
    let candidates = if configured.is_empty() {
        DEFAULT_PROJECT_ROOTS
            .iter()
            .map(|name| home.join(name))
            .collect()
    } else {
        configured
    };
    // Case-insensitive filesystems report `projects` and `Projects` as two
    // existing folders; the canonical path keeps one of them.
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|root| root.is_dir())
        .filter(|root| seen.insert(fs::canonicalize(root).unwrap_or_else(|_| root.clone())))
        .collect()
}

/// Lists the project folders beneath `roots`.
///
/// A direct child with a marker file is a project and is not descended
/// into, so a monorepo is one project. A child without any marker is treated
/// as a grouping folder and its own children are checked once.
pub fn discover_projects(roots: &[PathBuf], environment: &str) -> Vec<ControlObject> {
    let mut projects = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        for (name, path) in project_candidates(root) {
            if let Some(stack) = project_stack(&path) {
                push_project(&mut projects, &mut seen, environment, name, &path, stack);
                continue;
            }
            for (child, nested) in project_candidates(&path) {
                if let Some(stack) = project_stack(&nested) {
                    let name = format!("{name}/{child}");
                    push_project(&mut projects, &mut seen, environment, name, &nested, stack);
                }
            }
        }
    }
    projects.sort_by(|left, right| {
        right
            .updated_at
            .total_cmp(&left.updated_at)
            .then_with(|| left.name.cmp(&right.name))
    });
    projects.truncate(MAX_DETECTED_PROJECTS);
    projects
}

/// Visible sub-folders of `folder`, by name. Symlinked folders count.
fn project_candidates(folder: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut candidates = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            (!name.starts_with('.') && !PROJECT_SKIP.contains(&name.as_str()))
                .then(|| (name, entry.path()))
        })
        .filter(|(_, path)| path.is_dir())
        .collect::<Vec<_>>();
    candidates.sort();
    candidates
}

/// The stacks revealed by a folder's marker files, or `None` when the
/// folder has no marker and is therefore not a project.
fn project_stack(path: &Path) -> Option<Vec<&'static str>> {
    let mut found = false;
    let mut stack = Vec::new();
    for (marker, label) in PROJECT_MARKERS {
        if path.join(marker).exists() {
            found = true;
            if !label.is_empty() && !stack.contains(label) {
                stack.push(*label);
            }
        }
    }
    found.then_some(stack)
}

fn push_project(
    projects: &mut Vec<ControlObject>,
    seen: &mut HashSet<PathBuf>,
    environment: &str,
    name: String,
    path: &Path,
    stack: Vec<&'static str>,
) {
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert(real.clone()) {
        return;
    }
    let git = git_directory(path);
    let modified = [
        git.as_ref().map(|git| git.join("index")),
        git.as_ref().map(|git| git.join("HEAD")),
        Some(path.to_path_buf()),
    ]
    .into_iter()
    .flatten()
    .find_map(|candidate| fs::metadata(candidate).ok()?.modified().ok())
    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
    .map_or(0.0, |elapsed| elapsed.as_secs_f64());
    projects.push(ControlObject {
        id: format!("detected:{}", real.display()),
        environment: environment.to_owned(),
        kind: "project".into(),
        slug: name.clone(),
        name,
        parent_id: None,
        status: DETECTED_STATUS.into(),
        path: Some(path.display().to_string()),
        metadata: serde_json::json!({
            "detected": true,
            "real_path": real.display().to_string(),
            "stack": stack,
            "git": git.is_some(),
            "branch": git.as_deref().and_then(git_branch),
        }),
        created_at: modified,
        updated_at: modified,
    });
}

/// The repository's git directory; a worktree's `.git` is a pointer file.
fn git_directory(project: &Path) -> Option<PathBuf> {
    let dot_git = project.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let pointer = fs::read_to_string(&dot_git).ok()?;
    let target = Path::new(pointer.trim().strip_prefix("gitdir:")?.trim());
    let target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        project.join(target)
    };
    target.is_dir().then_some(target)
}

/// The checked-out branch, read from `HEAD` without starting git.
fn git_branch(git: &Path) -> Option<String> {
    let head = fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => Some(branch.to_owned()),
        None => Some(format!("detached {}", head.get(..7)?)),
    }
}

/// The branch checked out in the repository that contains `directory`,
/// read from the nearest `.git` up the tree without starting git.
pub fn branch_containing(directory: &Path) -> Option<String> {
    directory
        .ancestors()
        .find_map(git_directory)
        .and_then(|git| git_branch(&git))
}

/// The branch of every distinct working directory in `runtimes`. Runs in
/// the background refresh; directories outside a repository are left out.
pub fn cwd_branches(runtimes: &[RuntimeRecord]) -> HashMap<String, String> {
    let mut branches = HashMap::new();
    for runtime in runtimes {
        let cwd = runtime.cwd.trim();
        if cwd.is_empty() || branches.contains_key(cwd) {
            continue;
        }
        if let Some(branch) = branch_containing(Path::new(cwd)) {
            branches.insert(cwd.to_owned(), branch);
        }
    }
    branches
}

/// Adds detected projects that the control registry does not already own.
pub fn merge_detected_projects(objects: &mut Vec<ControlObject>, detected: Vec<ControlObject>) {
    let registered = objects
        .iter()
        .filter_map(|object| object.path.as_deref())
        .map(|path| fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path)))
        .collect::<HashSet<_>>();
    objects.extend(detected.into_iter().filter(|project| {
        let real = project.metadata["real_path"].as_str().unwrap_or_default();
        !registered.contains(Path::new(real))
    }));
}

/// Links every session that has no project to the project it works in.
///
/// The deepest project folder containing the session's directory wins, so
/// sessions started with plain `rmux` or by `cd` are attributed as well.
pub fn attach_projects(snapshot: &mut RegistrySnapshot) {
    let projects = snapshot
        .objects
        .iter()
        .filter(|object| object.kind == "project")
        .flat_map(|object| {
            let real = object.metadata["real_path"].as_str();
            [object.path.as_deref(), real]
                .into_iter()
                .flatten()
                .filter(|path| !path.is_empty())
                .map(|path| (PathBuf::from(path), object.slug.as_str()))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    if projects.is_empty() {
        return;
    }
    for runtime in &mut snapshot.runtimes {
        if runtime.project.is_some() || runtime.cwd.is_empty() {
            continue;
        }
        let cwd = Path::new(&runtime.cwd);
        runtime.project = projects
            .iter()
            .filter(|(path, _)| cwd.starts_with(path))
            .max_by_key(|(path, _)| path.components().count())
            .map(|(_, slug)| (*slug).to_owned());
    }
}

fn warn(warnings: &mut Vec<String>, source: &str, error: anyhow::Error) {
    warnings.push(format!("{source}: {error:#}"));
}

// ------------------------------------------------------------ step 3 signals

/// Where Claude Code keeps its per-project cache: `~/Library/Caches` on
/// macOS, `$XDG_CACHE_HOME` (or `~/.cache`) elsewhere.
pub fn claude_cache_root(home: &Path, xdg_cache: Option<PathBuf>) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Caches/claude-cli-nodejs")
    } else {
        xdg_cache
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".cache"))
            .join("claude-cli-nodejs")
    }
}

/// The MCP status read gives up after this long (STEP3-SPEC §9.2).
pub const MCP_REPORT_BUDGET: Duration = Duration::from_millis(400);
/// Project folders untouched for longer are skipped; reports older than
/// this are not shown either.
pub const MCP_REPORT_MAX_AGE: f64 = 7.0 * 86_400.0;
/// At most this many project folders are listed.
pub const MCP_REPORT_MAX_FOLDERS: usize = 300;
/// Only the end of the newest log of each server is read.
pub const MCP_REPORT_TAIL: u64 = 32 * 1024;
/// The warning when the budget ran out.
pub const MCP_REPORT_CUT_SHORT: &str = "MCP status read was cut short";

/// The folder-name form of a server name: every character outside
/// `[A-Za-z0-9_-]` becomes `-` (`claude.ai Gmail` → `claude-ai-Gmail`).
pub fn mcp_log_name(server: &str) -> String {
    server
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '-'
            }
        })
        .collect()
}

/// Classifies one MCP log line. Only lifecycle lines count; `Server
/// stderr:` and everything else is `None`.
pub fn classify_mcp_log_line(line: &str) -> Option<(McpOutcome, Option<f64>)> {
    let value: JsonValue = serde_json::from_str(line.trim()).ok()?;
    let object = value.as_object()?;
    let debug = object.get("debug").and_then(JsonValue::as_str);
    let error = object.get("error").and_then(JsonValue::as_str);
    let outcome = if let Some(debug) = debug {
        if debug.starts_with("Successfully connected") {
            McpOutcome::Connected
        } else if debug.starts_with("Authentication required")
            || debug.starts_with("Skipping connection (cached needs-auth)")
        {
            McpOutcome::NeedsAuth
        } else if debug.starts_with("Connection failed")
            || debug.starts_with("Connection timeout")
            || debug.starts_with("Failed to connect")
        {
            McpOutcome::Failed
        } else {
            return None;
        }
    } else if error.is_some_and(|error| error.starts_with("McpClientRegistrationDeferredError")) {
        McpOutcome::NeedsAuth
    } else {
        return None;
    };
    let at = object
        .get("timestamp")
        .and_then(JsonValue::as_str)
        .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
        .map(|time| time.timestamp_millis() as f64 / 1000.0);
    Some((outcome, at))
}

/// Reads the last connection outcome per MCP server from Claude Code's log
/// cache. Bounded: projects older than 7 days are skipped, at most 300
/// folders are listed, the newest file per server is chosen by name (the
/// names are timestamps), only its last 32 KiB is read, and the whole read
/// stops at `budget` with the reports found so far and a warning.
pub fn load_mcp_reports(
    cache_root: &Path,
    now: f64,
    budget: Duration,
) -> (HashMap<String, McpReport>, Option<String>) {
    let started = Instant::now();
    let mut reports = HashMap::new();
    let Ok(projects) = fs::read_dir(cache_root) else {
        return (reports, None);
    };
    // Newest log file per server: (file name, path).
    let mut newest: HashMap<String, (String, PathBuf)> = HashMap::new();
    let mut cut_short = false;
    for (listed, project) in projects.flatten().enumerate() {
        if listed >= MCP_REPORT_MAX_FOLDERS {
            break;
        }
        if started.elapsed() >= budget {
            cut_short = true;
            break;
        }
        let Ok(metadata) = project.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0.0, |elapsed| elapsed.as_secs_f64());
        if now - modified > MCP_REPORT_MAX_AGE {
            continue;
        }
        let Ok(entries) = fs::read_dir(project.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(server) = name.strip_prefix("mcp-logs-") else {
                continue;
            };
            let Ok(files) = fs::read_dir(entry.path()) else {
                continue;
            };
            let Some(file) = files
                .flatten()
                .map(|file| file.file_name().to_string_lossy().into_owned())
                .filter(|file| file.ends_with(".jsonl") || file.ends_with(".txt"))
                .max()
            else {
                continue;
            };
            let path = entry.path().join(&file);
            match newest.get(server) {
                Some((known, _)) if *known >= file => {}
                _ => {
                    newest.insert(server.to_owned(), (file, path));
                }
            }
        }
    }
    for (server, (_, path)) in newest {
        if started.elapsed() >= budget {
            cut_short = true;
            break;
        }
        let Some(tail) = read_tail(&path, MCP_REPORT_TAIL) else {
            continue;
        };
        let mut last = None;
        for line in tail.lines() {
            if let Some(found) = classify_mcp_log_line(line) {
                last = Some(found);
            }
        }
        if let Some((outcome, at)) = last {
            let at = at.unwrap_or_else(|| {
                fs::metadata(&path)
                    .ok()
                    .and_then(|meta| meta.modified().ok())
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or(0.0, |elapsed| elapsed.as_secs_f64())
            });
            reports.insert(
                server,
                McpReport {
                    outcome,
                    at,
                    source: "Claude Code".to_owned(),
                },
            );
        }
    }
    (reports, cut_short.then(|| MCP_REPORT_CUT_SHORT.to_owned()))
}

/// The last `limit` bytes of a file, as lossy text.
fn read_tail(path: &Path, limit: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    if length > limit {
        file.seek(SeekFrom::Start(length - limit)).ok()?;
    }
    let mut bytes = Vec::with_capacity(limit.min(length) as usize);
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Gives each MCP record the report logged under its name, either form.
pub fn attach_mcp_reports(records: &mut [CapabilityRecord], reports: &HashMap<String, McpReport>) {
    for record in records {
        record.report = reports
            .get(&record.name)
            .or_else(|| reports.get(&mcp_log_name(&record.name)))
            .cloned();
    }
}

/// Records that a person looked at a session (STEP3-SPEC §5.3). Opens
/// runtime.db read-write without creating it, waits at most `LOCK_WAIT`
/// for a lock, and keeps the newer mark. A schema without `seen_at` (the
/// Python migration has not run yet) is a quiet no-op.
pub fn write_seen(runtime_db: &Path, id: &str, at: f64) -> Result<()> {
    let connection = open_runtime_for_write(runtime_db)?;
    match connection.execute(
        "UPDATE runtime_sessions SET seen_at=MAX(COALESCE(seen_at,0), ?1) WHERE id=?2",
        rusqlite::params![at, id],
    ) {
        Ok(_) => Ok(()),
        Err(error) if error.to_string().contains("no such column") => Ok(()),
        Err(error) => Err(error).context("write seen_at"),
    }
}

/// Clears a question the person answered by typing into the session
/// through AGK (STEP3-SPEC §3.2). Only a `waiting` signal no newer than the
/// answer is cleared, stamped `agk`, so every instance and the next start
/// agree; a newer question from the provider is kept. Same bounded wait as
/// `write_seen`; an old schema is a quiet no-op.
pub fn clear_answered(runtime_db: &Path, id: &str, at: f64) -> Result<()> {
    let connection = open_runtime_for_write(runtime_db)?;
    match connection.execute(
        "UPDATE runtime_sessions SET signal=NULL, signal_reason=NULL, signal_at=?1, \
         signal_source='agk' WHERE id=?2 AND signal='waiting' AND COALESCE(signal_at,0) <= ?1",
        rusqlite::params![at, id],
    ) {
        Ok(_) => Ok(()),
        Err(error) if error.to_string().contains("no such column") => Ok(()),
        Err(error) => Err(error).context("clear answered question"),
    }
}
