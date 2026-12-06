use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crate::identity::ProviderFamily;
use crate::layout::{FrameLayout, PaneKind};
use crate::{
    data::{
        AgentRecord, CapabilityRecord, ControlObject, LibrarySnapshot, McpOutcome, OsPackage,
        PaneFacts, RegistrySnapshot, RuleRecord, RuntimeRecord, SignalState, SkillEntry,
        attach_agent_state,
    },
    input::PaletteItem,
    selection::{PreviewGrid, Selection},
    system_info::FooterSnapshot,
    theme::{
        AlertMode, ColorMode, CustomColors, Palette, Preferences, ResizePolicy, ResolvedPalette,
        RowLines, SessionOrder, TerminalProfile, Theme,
    },
};
use ratatui::layout::Rect;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum View {
    Sessions,
    Projects,
    Agents,
    Os,
    Mcp,
    Skills,
    Rules,
    /// Sessions `agk close` archived; hosted by the Sessions tab.
    Archive,
    /// Accounts, quotas and routes of every provider (STEP4-SPEC §7).
    Providers,
}

impl View {
    #[cfg(test)]
    pub const ALL: [Self; 9] = [
        Self::Sessions,
        Self::Projects,
        Self::Agents,
        Self::Os,
        Self::Mcp,
        Self::Skills,
        Self::Rules,
        Self::Archive,
        Self::Providers,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Projects => "Projects",
            Self::Agents => "Agents",
            Self::Os => "OS",
            Self::Mcp => "MCP",
            Self::Skills => "Skills",
            Self::Rules => "Rules",
            Self::Archive => "Archive",
            Self::Providers => "Providers",
        }
    }

    /// The four views named in the header. Library stands for its five
    /// sections; `App::library_view` remembers the last one used.
    pub const TABS: [TopView; 4] = [
        TopView::Sessions,
        TopView::Projects,
        TopView::Library,
        TopView::Providers,
    ];

    /// The sections hosted by Library, in the order of its section row.
    pub const LIBRARY: [Self; 5] = [Self::Agents, Self::Os, Self::Mcp, Self::Skills, Self::Rules];

    pub const fn is_library(self) -> bool {
        matches!(
            self,
            Self::Agents | Self::Os | Self::Mcp | Self::Skills | Self::Rules
        )
    }

    /// The header tab this view belongs to.
    pub const fn top(self) -> Option<TopView> {
        match self {
            Self::Sessions | Self::Archive => Some(TopView::Sessions),
            Self::Projects => Some(TopView::Projects),
            Self::Providers => Some(TopView::Providers),
            _ => Some(TopView::Library),
        }
    }
}

/// The four views of the header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TopView {
    Sessions,
    Projects,
    Library,
    Providers,
}

impl TopView {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Projects => "Projects",
            Self::Library => "Library",
            Self::Providers => "Providers",
        }
    }

    /// The header label when the full ones do not fit (48 columns).
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Sessions => "Ses",
            Self::Projects => "Proj",
            Self::Library => "Lib",
            Self::Providers => "Prov",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Focus {
    List,
    Detail,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Control,
    Terminal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Density {
    Compact,
    Standard,
    Wide,
}

pub fn density(width: u16, height: u16) -> Density {
    if width < 72 || height < 18 {
        Density::Compact
    } else if width < 120 || height < 28 {
        Density::Standard
    } else {
        Density::Wide
    }
}

/// The rows of the Settings overlay, in order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsRow {
    Theme,
    Rows,
    ColourDepth,
    ListOrder,
    Preview,
    WhileTyping,
    ResizeSession,
    /// Bell or notification when a session starts needing you (step 3).
    Alert,
    Agents,
}

impl SettingsRow {
    pub const ALL: [Self; 9] = [
        Self::Theme,
        Self::Rows,
        Self::ColourDepth,
        Self::ListOrder,
        Self::Preview,
        Self::WhileTyping,
        Self::ResizeSession,
        Self::Alert,
        Self::Agents,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::Rows => "Rows",
            Self::ColourDepth => "Colour depth",
            Self::ListOrder => "List order",
            Self::Preview => "Preview",
            Self::WhileTyping => "While typing",
            Self::ResizeSession => "Resize session",
            Self::Alert => "Alert on ◆",
            Self::Agents => "Agents",
        }
    }

    pub const fn group(self) -> &'static str {
        match self {
            Self::Theme | Self::Rows | Self::ColourDepth => "Appearance",
            Self::ListOrder
            | Self::Preview
            | Self::WhileTyping
            | Self::ResizeSession
            | Self::Alert => "Sessions",
            Self::Agents => "Agents",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|row| *row == self).unwrap_or(0)
    }

    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1).min(Self::ALL.len() - 1)]
    }

    pub fn previous(self) -> Self {
        Self::ALL[self.index().saturating_sub(1)]
    }
}

/// The Settings overlay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsState {
    pub row: SettingsRow,
    /// The chip on the Agents row, an index into `SessionKind::ALL`.
    pub agent: usize,
    /// First content line shown; `u16::MAX` asks the renderer to show the
    /// Health group (the `s` key).
    pub scroll: u16,
    /// Preferences at the last save; Esc reverts to them.
    pub original: Preferences,
}

/// The field of the launcher that has the focus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LauncherField {
    Agent,
    Folder,
    Name,
    Prompt,
}

impl LauncherField {
    pub const fn next(self) -> Self {
        match self {
            Self::Agent => Self::Folder,
            Self::Folder => Self::Name,
            Self::Name => Self::Prompt,
            Self::Prompt => Self::Agent,
        }
    }

    pub const fn previous(self) -> Self {
        match self {
            Self::Agent => Self::Prompt,
            Self::Folder => Self::Agent,
            Self::Name => Self::Folder,
            Self::Prompt => Self::Name,
        }
    }
}

/// A folder the launcher offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderChoice {
    /// Absolute path.
    pub path: String,
    /// Home-relative label.
    pub label: String,
    /// Project slug passed as `--project`.
    pub project: Option<String>,
}

/// The one-step launcher.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LauncherState {
    /// Index into `SessionKind::ALL`.
    pub kind: usize,
    pub field: LauncherField,
    /// Candidates, computed once on open.
    pub folders: Vec<FolderChoice>,
    /// Index into `folders`.
    pub folder: usize,
    pub folder_filter: String,
    /// ←→ picked a candidate after the last filter edit: the selection
    /// wins over a typed parent folder.
    pub folder_stepped: bool,
    pub name: String,
    pub name_edited: bool,
    pub prompt: String,
    /// Last validation or agk error, shown in the tail.
    pub error: Option<String>,
}

impl LauncherState {
    pub fn session_kind(&self) -> SessionKind {
        SessionKind::ALL[self.kind.min(SessionKind::ALL.len() - 1)]
    }

    /// Indices of the folders that match the typed filter.
    pub fn matching_folders(&self) -> Vec<usize> {
        let filter = self.folder_filter.trim().to_ascii_lowercase();
        self.folders
            .iter()
            .enumerate()
            .filter(|(_, folder)| {
                filter.is_empty()
                    || folder.label.to_ascii_lowercase().contains(&filter)
                    || folder.path.to_ascii_lowercase().contains(&filter)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Keeps the selected folder among the matching ones.
    pub fn settle_folder(&mut self) {
        self.folder_stepped = false;
        let matching = self.matching_folders();
        if !matching.contains(&self.folder)
            && let Some(first) = matching.first()
        {
            self.folder = *first;
        }
    }

    /// Next or previous matching candidate, no wrap.
    pub fn step_folder(&mut self, forwards: bool) {
        self.folder_stepped = true;
        let matching = self.matching_folders();
        let Some(position) = matching.iter().position(|index| *index == self.folder) else {
            if let Some(first) = matching.first() {
                self.folder = *first;
            }
            return;
        };
        let next = if forwards {
            (position + 1).min(matching.len() - 1)
        } else {
            position.saturating_sub(1)
        };
        self.folder = matching[next];
    }

    /// The typed filter as an absolute path, when it is one (`/…`, `~…`).
    fn typed_path(&self, home: &str) -> Option<String> {
        let filter = self.folder_filter.trim();
        let path = match filter.strip_prefix('~') {
            Some(rest) => format!("{home}{rest}"),
            None if filter.starts_with('/') => filter.to_owned(),
            None => return None,
        };
        let trimmed = path.trim_end_matches('/');
        Some(if trimmed.is_empty() {
            "/".to_owned()
        } else {
            trimmed.to_owned()
        })
    }

    /// The selected candidate among the matching ones.
    fn selected_candidate(&self) -> Option<&FolderChoice> {
        let matching = self.matching_folders();
        let index = if matching.contains(&self.folder) {
            self.folder
        } else {
            *matching.first()?
        };
        self.folders.get(index)
    }

    /// The typed path used as is: it matches no candidate, or it names a
    /// whole parent folder of the selected candidate (`~/Projects` while
    /// `~/Projects/AGK-TUI` is offered) and ←→ did not pick since. A typed
    /// path equal to a candidate is that candidate.
    fn custom_path(&self, home: &str) -> Option<String> {
        let path = self.typed_path(home)?;
        if self.folders.iter().any(|folder| folder.path == path) {
            return None;
        }
        match self.selected_candidate() {
            None => Some(path),
            Some(_) if self.folder_stepped => None,
            Some(candidate) => {
                let parent = if path == "/" {
                    path.clone()
                } else {
                    format!("{path}/")
                };
                candidate.path.starts_with(&parent).then_some(path)
            }
        }
    }

    /// The folder a create would use. A custom typed path is used as is
    /// (`agk new` checks it).
    pub fn chosen_folder(&self, home: &str) -> Option<FolderChoice> {
        if let Some(path) = self.custom_path(home) {
            return Some(FolderChoice {
                label: home_relative_label(&path, home),
                path,
                project: None,
            });
        }
        if let Some(path) = self.typed_path(home)
            && let Some(exact) = self.folders.iter().find(|folder| folder.path == path)
        {
            return Some(exact.clone());
        }
        self.selected_candidate().cloned()
    }

    /// True when the filter is a typed path used as is.
    pub fn custom_folder(&self, home: &str) -> bool {
        self.custom_path(home).is_some()
    }
}

/// `~/x` for a path under `home`.
pub fn home_relative_label(path: &str, home: &str) -> String {
    if !home.is_empty() {
        if path == home {
            return "~".to_owned();
        }
        if let Some(rest) = path.strip_prefix(home)
            && rest.starts_with('/')
        {
            return format!("~{rest}");
        }
    }
    path.to_owned()
}

/// A free session name: the base lowered to `[a-z0-9-]`, else the agent
/// key, then `base-2` … `base-99`.
pub fn suggest_name(base: &str, agent_key: &str, taken: &HashSet<String>) -> String {
    let mut clean = String::new();
    for character in base.chars() {
        if character.is_ascii_alphanumeric() {
            clean.push(character.to_ascii_lowercase());
        } else if !clean.is_empty() && !clean.ends_with('-') {
            clean.push('-');
        }
    }
    let mut clean = clean.trim_matches('-').to_owned();
    clean.truncate(70);
    let clean = clean.trim_end_matches('-');
    let base = if clean.len() < 3 { agent_key } else { clean };
    if !taken.contains(base) {
        return base.to_owned();
    }
    (2..100)
        .map(|index| format!("{base}-{index}"))
        .find(|name| !taken.contains(name))
        .unwrap_or_default()
}

/// How a MCP row reads (STEP3-SPEC §9.3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpState {
    Disabled,
    /// A Composio connection that needs a sign-in.
    SetupRequired,
    Failed,
    NeedsAuth,
    Connected,
    /// Composio signed in; not a connection result.
    SignedIn,
    NotChecked,
}

/// A report newer than this is shown; older ones read `not checked`.
pub const MCP_REPORT_SHOWN: f64 = crate::data::MCP_REPORT_MAX_AGE;

/// What a MCP row shows: its state kind, its word and its detail status.
/// AGK does not probe servers; only a connection outcome Claude Code
/// logged on this Mac produces `connected`, and only an explicit
/// "Successfully connected" line makes it green.
pub fn mcp_display(record: &CapabilityRecord, now: f64) -> (StateKind, String) {
    let (kind, word, _) = mcp_display_full(record, now);
    (kind, word)
}

/// `mcp_display` plus the detail's Status line.
pub fn mcp_display_full(record: &CapabilityRecord, now: f64) -> (StateKind, String, String) {
    let state = mcp_state(record, now);
    let age = record
        .report
        .as_ref()
        .map(|report| crate::ui::age(now, report.at))
        .unwrap_or_default();
    // `2m ago`, or `just now` (never `now ago`).
    let ago = record
        .report
        .as_ref()
        .map(|report| crate::ui::age_ago(now, report.at))
        .unwrap_or_default();
    let source = record
        .report
        .as_ref()
        .map(|report| report.source.clone())
        .unwrap_or_default();
    match state {
        McpState::Disabled => (StateKind::Ended, "disabled".into(), "disabled".into()),
        McpState::SetupRequired => (
            StateKind::Failed,
            "needs sign-in".into(),
            "needs sign-in".into(),
        ),
        McpState::Failed => (
            StateKind::Failed,
            format!("failed {age}"),
            format!("failed {ago} · reported by {source}"),
        ),
        McpState::NeedsAuth => (
            StateKind::Failed,
            "needs sign-in".into(),
            format!("needs sign-in · reported by {source} {ago}"),
        ),
        McpState::Connected => (
            StateKind::Working,
            format!("connected {age}"),
            format!("connected {ago} · reported by {source}"),
        ),
        McpState::SignedIn => (StateKind::Other, "signed in".into(), "signed in".into()),
        McpState::NotChecked => (StateKind::Other, "not checked".into(), "not checked".into()),
    }
}

pub fn mcp_state(record: &CapabilityRecord, now: f64) -> McpState {
    if record.status == "disabled" {
        return McpState::Disabled;
    }
    if record.status == "setup-required" {
        return McpState::SetupRequired;
    }
    if let Some(report) = record
        .report
        .as_ref()
        .filter(|report| now - report.at <= MCP_REPORT_SHOWN)
    {
        return match report.outcome {
            McpOutcome::Failed => McpState::Failed,
            McpOutcome::NeedsAuth => McpState::NeedsAuth,
            McpOutcome::Connected => McpState::Connected,
        };
    }
    if record.status == "connected" {
        McpState::SignedIn
    } else {
        McpState::NotChecked
    }
}

/// MCP order: failing first (failed, then needs sign-in), then by name,
/// disabled last.
fn mcp_rank(record: &CapabilityRecord, now: f64) -> u8 {
    match mcp_state(record, now) {
        McpState::Failed => 0,
        McpState::SetupRequired | McpState::NeedsAuth => 1,
        McpState::Disabled => 3,
        _ => 2,
    }
}

/// How long a Library read stays fresh when the Library is re-entered.
pub const LIBRARY_TTL: f64 = 60.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionKind {
    Hermes,
    Claude,
    Codex,
    OpenRouter,
    OpenCode,
    Shell,
    /// Hermes on the local `unlock-agent` profile (abliterated local model).
    Unlock,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionTarget {
    pub id: String,
    pub name: String,
    pub title: Option<String>,
    pub rmux_session: String,
    pub managed: bool,
    pub native_session: Option<String>,
    pub hermes_profile: Option<String>,
    pub cwd: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentConversationContext {
    pub agent_id: String,
    pub agent_name: String,
    pub runtime_prefix: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OsConversationContext {
    pub reference: String,
    pub agent_id: String,
    pub runtime_prefix: String,
}

impl From<&RuntimeRecord> for SessionTarget {
    fn from(runtime: &RuntimeRecord) -> Self {
        Self {
            id: runtime.id.clone(),
            name: runtime.name.clone(),
            title: runtime.title.clone(),
            rmux_session: runtime.rmux_session.clone(),
            managed: runtime.managed,
            native_session: runtime.native_session.clone(),
            hermes_profile: runtime.hermes_profile.clone(),
            cwd: runtime.cwd.clone(),
        }
    }
}

impl SessionKind {
    pub const ALL: [Self; 7] = [
        Self::Hermes,
        Self::Codex,
        Self::Claude,
        Self::OpenCode,
        Self::OpenRouter,
        Self::Shell,
        Self::Unlock,
    ];

    /// Hermes profile the session runs on, when the kind pins one.
    pub const fn hermes_profile(self) -> Option<&'static str> {
        match self {
            Self::Unlock => Some("unlock-agent"),
            _ => None,
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Hermes => "hermes",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenRouter => "openrouter",
            Self::OpenCode => "opencode",
            Self::Shell => "shell",
            // A Hermes session; `hermes_profile` selects the unlock profile.
            Self::Unlock => "hermes",
        }
    }

    /// Key in tui.conf and in the provider records. Unlike `slug`, it
    /// tells Unlock Agent and Terminal apart.
    pub const fn pref_key(self) -> &'static str {
        match self {
            Self::Hermes => "hermes",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenRouter => "openrouter",
            Self::OpenCode => "opencode",
            Self::Shell => "terminal",
            Self::Unlock => "unlock",
        }
    }

    pub fn from_pref_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.pref_key() == key)
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|kind| *kind == self).unwrap_or(0)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Hermes => "Hermes",
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::OpenRouter => "OpenRouter",
            Self::OpenCode => "OpenCode",
            Self::Shell => "Terminal",
            Self::Unlock => "Unlock Agent",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Overlay {
    None,
    Search {
        value: String,
        original: String,
    },
    Palette {
        query: String,
        selected: usize,
    },
    Launcher(Box<LauncherState>),
    Settings(Box<SettingsState>),
    NewAgentConversation {
        agent_id: String,
        runtime_prefix: String,
        value: String,
    },
    RenameSession {
        target: SessionTarget,
        value: String,
    },
    /// Free-text display title; the RMUX id is untouched.
    TitleSession {
        target: SessionTarget,
        value: String,
    },
    /// Closing stops a live agent, so it is never a single stray keypress.
    ConfirmClose {
        target: SessionTarget,
    },
    /// Resuming a Hermes CLI session still open in another terminal forks
    /// it, so Enter asks first (STEP4-SPEC §6.2).
    ConfirmResume {
        target: SessionTarget,
        note: String,
    },
    ConfirmQuit,
    /// The Providers action sheet for one account row (STEP4-SPEC §7.5).
    ProviderSheet {
        id: String,
        selected: usize,
    },
    /// The address claude-add-account signs in on AGK (pool domain only).
    AddClaudeAccount {
        value: String,
    },
    /// Disconnect asks for the short key typed back (§7.5).
    ConfirmDisconnect {
        short: String,
        value: String,
    },
    /// The key sheet generated from the keymap table.
    KeySheet {
        scroll: u16,
    },
    CustomTheme {
        original: CustomColors,
        working: CustomColors,
        selected: usize,
        value: String,
        fresh: bool,
        /// The Settings overlay the editor returns to.
        back: Option<Box<SettingsState>>,
    },
}

impl Overlay {
    pub const fn is_open(&self) -> bool {
        !matches!(self, Self::None)
    }
}

/// The state of one session row. Each kind has its own glyph shape, so a
/// 16-colour or monochrome terminal loses nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StateKind {
    /// Waiting on the user. Only a real `waiting` / `attention` status
    /// produces it; nothing writes those values before roadmap step 3.
    NeedsYou,
    Working,
    Idle,
    Ended,
    Failed,
    /// In-memory pending states: starting, titling, closing.
    Pending,
    /// Any other status, shown as its own word.
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowState {
    pub kind: StateKind,
    pub word: String,
}

impl RowState {
    pub const fn glyph(&self) -> &'static str {
        match self.kind {
            StateKind::NeedsYou => "◆",
            StateKind::Working => "●",
            StateKind::Idle | StateKind::Other => "○",
            StateKind::Ended => "⊘",
            StateKind::Failed => "✕",
            StateKind::Pending => "◌",
        }
    }
}

/// One classifier for header counts, row glyphs and the palette.
pub fn row_state(runtime: &RuntimeRecord) -> RowState {
    let status = runtime.status.to_ascii_lowercase();
    let (kind, word) = match status.as_str() {
        "waiting" | "attention" => (StateKind::NeedsYou, "waiting".to_owned()),
        "working" | "running" | "active" | "live" => (StateKind::Working, "working".to_owned()),
        "idle" | "ready" => (StateKind::Idle, "idle".to_owned()),
        // A Hermes messaging conversation; the channel is its source.
        "synced" => (StateKind::Idle, "synced".to_owned()),
        // A Hermes CLI or Pi session probably still open in another
        // terminal (STEP4-SPEC §6.2).
        "elsewhere" => (StateKind::Working, "elsewhere".to_owned()),
        "interrupted" => (StateKind::Ended, "interrupted".to_owned()),
        "exited" => (StateKind::Ended, "ended".to_owned()),
        "failed" | "error" => (StateKind::Failed, "failed".to_owned()),
        "starting" | "closing" | "titling" => (StateKind::Pending, status.clone()),
        "" => (StateKind::Other, "unknown".to_owned()),
        _ => (StateKind::Other, status.clone()),
    };
    RowState { kind, word }
}

/// The signal part of a row's state (STEP3-SPEC §3.3). `None` means the
/// row shows its RMUX status. A `waiting` signal is ◆ until answered; an
/// `attention` (turn end) signal is ◆ while unread, then `your turn`.
pub fn signal_state(runtime: &RuntimeRecord, seen_at: f64, input_at: f64) -> Option<RowState> {
    let signal = runtime.signal.as_ref()?;
    // A T3 thread has no RMUX pane, so it is never live; its pending
    // request is T3's own state, the documented exception (STEP4-SPEC §2.4).
    let t3 = runtime.source == crate::data::Source::T3;
    if (!runtime.live && !t3) || runtime.archived_at.is_some() {
        return None;
    }
    let (kind, word) = match signal.state {
        SignalState::Waiting if input_at > signal.at => return None,
        SignalState::Waiting => (StateKind::NeedsYou, format!("asks: {}", signal.reason)),
        SignalState::Attention => {
            let reason = if signal.reason.is_empty() {
                "done"
            } else {
                signal.reason.as_str()
            };
            let unread = signal.at > seen_at && signal.at > input_at;
            if unread {
                (StateKind::NeedsYou, format!("{reason}, unread"))
            } else if reason.starts_with("failed") {
                (StateKind::Failed, reason.to_owned())
            } else if let Some(rest) = reason.strip_prefix("done · ") {
                (StateKind::Idle, format!("your turn · {rest}"))
            } else {
                (StateKind::Idle, "your turn".to_owned())
            }
        }
    };
    Some(RowState { kind, word })
}

/// Where Space goes (STEP3-SPEC §5.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Jump {
    /// The list index of the next session that needs you.
    To(usize),
    NoneWaiting,
    /// No candidate in the filtered list; this many in the whole list.
    HiddenByFilter(usize),
}

/// The next row of the filtered Sessions list that needs you, after the
/// selection, wrapping. Pure.
pub fn next_needing_you(app: &App) -> Jump {
    let candidates = app
        .filtered_sessions()
        .enumerate()
        .filter(|(_, runtime)| app.row_state_of(runtime).kind == StateKind::NeedsYou)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if let Some(index) = candidates
        .iter()
        .find(|index| **index > app.selected)
        .or_else(|| candidates.first())
    {
        return Jump::To(*index);
    }
    let hidden = app
        .launching
        .iter()
        .chain(app.snapshot.runtimes.iter())
        .filter(|runtime| app.row_state_of(runtime).kind == StateKind::NeedsYou)
        .count();
    if hidden > 0 {
        Jump::HiddenByFilter(hidden)
    } else {
        Jump::NoneWaiting
    }
}

/// Where the shown registry rows come from (STEP3-SPEC §7.1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DataSource {
    /// Nothing read yet and no cache.
    #[default]
    None,
    /// The saved snapshot of an earlier run.
    Cached { saved_at: f64 },
    /// The last background refresh that finished.
    Fresh { at: Instant },
}

impl DataSource {
    pub const fn is_fresh(self) -> bool {
        matches!(self, Self::Fresh { .. })
    }
}

/// Data is late after this long without a finished refresh.
pub const DATA_LATE: Duration = Duration::from_secs(3);

/// `Ns` under a minute, else the row-age units.
pub fn short_age(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    if seconds < 60.0 {
        format!("{}s", seconds as u64)
    } else {
        crate::ui::age(seconds, 0.0)
    }
}

/// The age shown by the `data Ns` badge, or `None` while data is on time
/// (STEP3-SPEC §7.2).
pub fn data_age(data: DataSource, now: Instant, wall_now: f64) -> Option<String> {
    match data {
        DataSource::None => None,
        DataSource::Cached { saved_at } => Some(short_age(wall_now - saved_at)),
        DataSource::Fresh { at } => {
            let late = now.saturating_duration_since(at);
            (late >= DATA_LATE).then(|| short_age(late.as_secs_f64()))
        }
    }
}

/// Slowest-of-the-last-minute timings for Health (STEP3-SPEC §7.3).
#[derive(Clone, Debug, Default)]
pub struct LatencyWindow {
    samples: VecDeque<(Instant, Duration)>,
}

impl LatencyWindow {
    pub const CAPACITY: usize = 128;
    pub const SPAN: Duration = Duration::from_secs(60);

    pub fn push(&mut self, at: Instant, took: Duration) {
        while self
            .samples
            .front()
            .is_some_and(|(seen, _)| at.saturating_duration_since(*seen) > Self::SPAN)
        {
            self.samples.pop_front();
        }
        if self.samples.len() >= Self::CAPACITY {
            self.samples.pop_front();
        }
        self.samples.push_back((at, took));
    }

    pub fn slowest(&self, now: Instant) -> Option<Duration> {
        self.samples
            .iter()
            .filter(|(at, _)| now.saturating_duration_since(*at) <= Self::SPAN)
            .map(|(_, took)| *took)
            .max()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.samples.len()
    }
}

/// Counters Health shows. Updated on events, never sampled on a timer.
#[derive(Clone, Debug, Default)]
pub struct HealthCounters {
    /// Event read to `send_text` returned.
    pub key_to_pane: LatencyWindow,
    /// `terminal.draw` duration.
    pub frame: LatencyWindow,
    /// Keys AGK could not deliver.
    pub dropped_keys: u64,
    /// Consecutive failed registry refreshes.
    pub refresh_failures: u32,
    /// When AGK last recovered from a lost RMUX connection.
    pub recovered_at: Option<Instant>,
}

/// A new needs-you to ring for: the display names, in list order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Alert {
    pub names: Vec<String>,
}

/// Header counts, cached when a snapshot arrives and never recomputed per
/// draw.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Counts {
    pub needs_you: usize,
    pub working: usize,
    pub idle: usize,
}

/// A pending state AGK knows about before the registry does.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingMark {
    pub word: &'static str,
    /// The title when `a` was pressed; a new title ends `titling`.
    pub title_before: Option<String>,
    pub since: std::time::Instant,
}

/// A pending mark is dropped after this long even when the snapshot never
/// reflects it (for example a failed auto-title), so a row cannot stay
/// `titling` forever.
const PENDING_MARK_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug)]
pub struct App {
    /// RMUX session hosting this TUI, when AGK itself was opened from rmux.
    /// It remains visible in the session list but cannot be mirrored back into
    /// itself, which avoids recursion without hiding unrelated `*-control`
    /// workspaces.
    pub current_rmux_session: Option<String>,
    pub mode: Mode,
    pub view: View,
    pub focus: Focus,
    pub snapshot: RegistrySnapshot,
    pub selected: usize,
    pub query: String,
    pub overlay: Overlay,
    pub expanded: bool,
    /// The session the last successful entry typed into. Under the list
    /// focus it alone keeps following the pane size; a session merely
    /// previewed there is drawn cropped, never resized.
    pub typed_session: Option<String>,
    pub preferences: Preferences,
    pub theme: Theme,
    pub committed_theme: Theme,
    pub detail_scroll: u16,
    pub status: Option<String>,
    pub footer: FooterSnapshot,
    pub preview_width: u16,
    /// The previewed session's own size (`cols × rows` of its last
    /// snapshot, before the crop), when a live grid is held. The pane
    /// header compares it with the pane (STEP4-SPEC §3.3).
    pub preview_source: Option<(u16, u16)>,
    pub preview_height: u16,
    /// Lines above the live tail in the selected RMUX pane.
    pub preview_scroll: u16,
    /// Renderer-published clamp bound for `preview_scroll`.
    pub preview_max_scroll: u16,
    /// Active specialized-agent conversation browser.
    pub agent_conversations: Option<AgentConversationContext>,
    /// Active OS conversation browser. `None` means the normal OS registry.
    pub os_conversations: Option<OsConversationContext>,
    /// Real colors and capabilities of the host terminal.
    pub terminal: TerminalProfile,
    /// Screen cells of the mirrored pane, published by the renderer.
    pub preview_rect: Option<Rect>,
    /// In-progress or just-finished mouse selection inside the pane.
    pub selection: Option<Selection>,
    /// Characters of the last rendered pane, captured while selecting.
    pub preview_grid: Option<PreviewGrid>,
    /// What RMUX reports for each live session's primary pane.
    pub pane_facts: HashMap<String, PaneFacts>,
    /// The last Library section used; `3` and the header open it.
    pub library_view: View,
    /// The Library, read on a background job while it is shown.
    pub library: Option<LibrarySnapshot>,
    pub library_loading: bool,
    /// Archived sessions, read each time the Archive opens. `None` until
    /// read once.
    pub archived: Option<Vec<RuntimeRecord>>,
    pub archive_loading: bool,
    /// Names `agk new` refused as already registered; the launcher never
    /// suggests them again, even before the archive is read again.
    pub refused_names: HashSet<String>,
    /// Placeholder rows for sessions that are starting.
    pub launching: Vec<RuntimeRecord>,
    /// Bumped when data the palette searches changes.
    pub generation: u64,
    /// Palette rows by query, view, selection and generation.
    pub palette_cache: std::cell::RefCell<Option<(String, std::rc::Rc<Vec<PaletteItem>>)>>,
    /// The palette rows the selection index last referred to: query,
    /// index and rows. A rebuild keeps the selected item, not the index.
    pub palette_settled: Option<(String, usize, std::rc::Rc<Vec<PaletteItem>>)>,
    /// `$HOME`, read once.
    pub home: String,
    /// Session names with a job running, and its pending word.
    pub busy: HashMap<String, &'static str>,
    /// First Settings line drawn, published by the renderer.
    pub settings_scroll: std::cell::Cell<u16>,
    /// `RuntimeRecord.id` of the selected session. The selection follows
    /// it across refreshes, falling back to the session name.
    pub selected_id: Option<String>,
    /// First visible list item, written back by the renderer. Click-to-row
    /// mapping reads it.
    pub list_offset: std::cell::Cell<usize>,
    /// Largest scroll of the key sheet at the size last drawn, published
    /// by the renderer so ↓ stops at the end. `u16::MAX` until drawn.
    pub key_sheet_max_scroll: std::cell::Cell<u16>,
    /// Git branch by working directory, read in the background refresh.
    /// The pane header falls back to it when no project knows the branch.
    pub cwd_branches: HashMap<String, String>,
    /// Header counts, cached in `set_snapshot`.
    pub counts: Counts,
    /// In-memory pending states by session name (`starting`, `titling`).
    pub pending_marks: HashMap<String, PendingMark>,
    /// Name shown at the right of the header.
    pub host_label: String,
    /// Fixed clock (unix seconds) for tests; `None` reads the real time.
    pub clock: Option<f64>,
    /// Local seen marks by runtime id, applied at once (STEP3-SPEC §3.2).
    pub seen: HashMap<String, f64>,
    /// Last time AGK delivered a key to a session, by RMUX name.
    pub input_at: HashMap<String, f64>,
    /// Questions answered here (runtime id, answer time) whose runtime.db
    /// clear the event loop has not queued yet (§3.2).
    pub answered: Vec<(String, f64)>,
    /// `signal.at` already alerted, by runtime id (§6.3).
    pub alerted: HashMap<String, f64>,
    /// False until the first fresh snapshot seeded `alerted`.
    pub alerts_seeded: bool,
    /// Where the shown rows come from, for the `data Ns` badge (§7).
    pub data: DataSource,
    pub health: HealthCounters,
    /// Last key or mouse event that reached AGK: "the person is present".
    pub last_user_input: Option<Instant>,
    /// The selected session and since when, for the seen dwell (§5.2).
    pub dwell: Option<(String, Instant)>,
    /// The Providers view's last read (STEP4-SPEC §7), its job state and
    /// cadence, and the group row.
    pub providers: Option<crate::providers::ProvidersSnapshot>,
    pub providers_loading: bool,
    pub providers_requested_at: Option<f64>,
    /// Unix seconds before which no background read starts (the first
    /// read waits for the first frame and the registry).
    pub providers_first_due: f64,
    pub providers_forced: bool,
    pub providers_group: crate::providers::ProviderGroup,
    /// Clickable places of the Providers view, written by the renderer.
    pub provider_hits: std::cell::RefCell<Vec<ProviderHit>>,
    last_session: Option<String>,
}

/// A clickable place in the Providers view: a group label or an account
/// row (its index in `filtered_provider_rows`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderHit {
    Group {
        row: u16,
        columns: std::ops::Range<u16>,
        group: crate::providers::ProviderGroup,
    },
    Account {
        row: u16,
        index: usize,
    },
}

impl App {
    pub fn new(preferences: Preferences) -> Self {
        let theme = preferences.theme;
        let host_label = resolve_host_label(
            preferences.host_label.as_deref(),
            std::env::var("AGK_HOST_LABEL").ok().as_deref(),
            short_hostname().as_deref(),
        );
        Self {
            current_rmux_session: None,
            mode: Mode::Control,
            view: View::Sessions,
            focus: Focus::List,
            snapshot: RegistrySnapshot::default(),
            selected: 0,
            query: String::new(),
            overlay: Overlay::None,
            expanded: false,
            typed_session: None,
            preferences,
            theme,
            committed_theme: theme,
            detail_scroll: 0,
            status: None,
            footer: FooterSnapshot::default(),
            preview_width: 0,
            preview_source: None,
            preview_height: 0,
            preview_scroll: 0,
            preview_max_scroll: 0,
            agent_conversations: None,
            os_conversations: None,
            terminal: TerminalProfile::default(),
            preview_rect: None,
            selection: None,
            preview_grid: None,
            pane_facts: HashMap::new(),
            library_view: View::Agents,
            library: None,
            library_loading: false,
            archived: None,
            refused_names: HashSet::new(),
            archive_loading: false,
            launching: Vec::new(),
            generation: 0,
            palette_cache: std::cell::RefCell::new(None),
            palette_settled: None,
            home: std::env::var("HOME").unwrap_or_default(),
            busy: HashMap::new(),
            settings_scroll: std::cell::Cell::new(0),
            selected_id: None,
            list_offset: std::cell::Cell::new(0),
            key_sheet_max_scroll: std::cell::Cell::new(u16::MAX),
            cwd_branches: HashMap::new(),
            counts: Counts::default(),
            pending_marks: HashMap::new(),
            host_label,
            clock: None,
            seen: HashMap::new(),
            input_at: HashMap::new(),
            answered: Vec::new(),
            alerted: HashMap::new(),
            alerts_seeded: false,
            data: DataSource::None,
            health: HealthCounters::default(),
            last_user_input: None,
            dwell: None,
            providers: None,
            providers_loading: false,
            providers_requested_at: None,
            providers_first_due: 0.0,
            providers_forced: false,
            providers_group: crate::providers::ProviderGroup::All,
            provider_hits: std::cell::RefCell::new(Vec::new()),
            last_session: None,
        }
    }

    /// Unix seconds now, or the fixed test clock.
    pub fn now(&self) -> f64 {
        self.clock.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |elapsed| elapsed.as_secs_f64())
        })
    }

    /// The row state: in-memory pending states first, then a provider
    /// signal, then the RMUX status.
    pub fn row_state_of(&self, runtime: &RuntimeRecord) -> RowState {
        if let Some(mark) = self.pending_marks.get(&runtime.name) {
            return RowState {
                kind: StateKind::Pending,
                word: mark.word.to_owned(),
            };
        }
        self.signal_state_of(runtime)
            .unwrap_or_else(|| row_state(runtime))
    }

    /// `signal_state` with this instance's seen and input marks.
    pub fn signal_state_of(&self, runtime: &RuntimeRecord) -> Option<RowState> {
        runtime.signal.as_ref()?;
        signal_state(runtime, self.seen_at_of(runtime), self.input_at_of(runtime))
    }

    /// The newer of the shared and the local seen mark.
    pub fn seen_at_of(&self, runtime: &RuntimeRecord) -> f64 {
        runtime
            .seen_at
            .unwrap_or(0.0)
            .max(self.seen.get(&runtime.id).copied().unwrap_or(0.0))
    }

    pub fn input_at_of(&self, runtime: &RuntimeRecord) -> f64 {
        self.input_at
            .get(&runtime.rmux_session)
            .copied()
            .unwrap_or(0.0)
    }

    /// Header counts from the classifier, pending marks excluded. Cached
    /// in `counts`; drawing never recomputes them.
    pub fn recount(&self) -> Counts {
        let mut counts = Counts::default();
        for runtime in &self.snapshot.runtimes {
            let kind = self
                .signal_state_of(runtime)
                .map_or_else(|| row_state(runtime).kind, |state| state.kind);
            match kind {
                StateKind::NeedsYou => counts.needs_you += 1,
                StateKind::Working => counts.working += 1,
                StateKind::Idle => counts.idle += 1,
                _ => {}
            }
        }
        counts
    }

    /// Marks a session seen now (§5.2). Returns the mark to persist when it
    /// changes what the row shows: only a signal newer than the session's
    /// seen mark makes a write worth it.
    pub fn mark_seen(&mut self, id: &str) -> Option<(String, f64)> {
        let now = self.now();
        let runtime = self
            .snapshot
            .runtimes
            .iter()
            .find(|runtime| runtime.id == id)?;
        // T3 owns its threads' state; nothing is written for them.
        if runtime.source == crate::data::Source::T3 {
            return None;
        }
        let signal_at = runtime.signal.as_ref()?.at;
        if signal_at <= self.seen_at_of(runtime) {
            return None;
        }
        let at = now.max(signal_at);
        self.seen.insert(id.to_owned(), at);
        self.counts = self.recount();
        self.generation = self.generation.wrapping_add(1);
        Some((id.to_owned(), at))
    }

    /// Records that AGK delivered a key to `rmux_session` (§3.2). Returns
    /// true when that changes a row: an open question answered here. The
    /// first key after a `waiting` question also queues its runtime.db
    /// clear in `answered`, so the answer outlives this instance.
    pub fn note_input(&mut self, rmux_session: &str) -> bool {
        let now = self.now();
        let before = self.input_at.insert(rmux_session.to_owned(), now);
        let mut changes = false;
        for runtime in &self.snapshot.runtimes {
            if runtime.rmux_session != rmux_session {
                continue;
            }
            let Some(signal) = runtime.signal.as_ref() else {
                continue;
            };
            if signal.at < before.unwrap_or(0.0) {
                continue;
            }
            changes = true;
            if signal.state == SignalState::Waiting && runtime.live && signal.at <= now {
                self.answered.push((runtime.id.clone(), now));
            }
        }
        if changes {
            self.counts = self.recount();
            self.generation = self.generation.wrapping_add(1);
        }
        changes
    }

    /// Records new needs-you rows in `alerted` and returns the alert to
    /// give, if any (§6.3). The first fresh snapshot, and any snapshot
    /// before it, only seeds; the TYPING session never alerts; the mode
    /// only decides whether the result is used.
    pub fn collect_alerts(&mut self) -> Option<Alert> {
        let typing = self
            .typing_in_pane()
            .then(|| self.current_session().map(|runtime| runtime.id.clone()))
            .flatten();
        let mut names = Vec::new();
        let mut due = Vec::new();
        for runtime in &self.snapshot.runtimes {
            let Some(signal) = runtime.signal.as_ref() else {
                continue;
            };
            if self.row_state_of(runtime).kind != StateKind::NeedsYou {
                continue;
            }
            if self
                .alerted
                .get(&runtime.id)
                .is_some_and(|alerted| *alerted >= signal.at)
            {
                continue;
            }
            due.push((runtime.id.clone(), signal.at));
            if typing.as_deref() != Some(runtime.id.as_str()) {
                names.push(runtime.display_name().to_owned());
            }
        }
        self.alerted.extend(due);
        let seeding = !self.alerts_seeded || !self.data.is_fresh();
        if self.data.is_fresh() {
            self.alerts_seeded = true;
        }
        if seeding || names.is_empty() || self.preferences.alert == AlertMode::Off {
            return None;
        }
        Some(Alert { names })
    }

    /// Marks a session with an in-memory pending state.
    pub fn mark_pending(&mut self, name: &str, word: &'static str) {
        let title_before = self
            .snapshot
            .runtimes
            .iter()
            .find(|runtime| runtime.name == name)
            .and_then(|runtime| runtime.title.clone());
        self.pending_marks.insert(
            name.to_owned(),
            PendingMark {
                word,
                title_before,
                since: std::time::Instant::now(),
            },
        );
    }

    /// The themes the Appearance picker cycles through: Auto, Dark, Light,
    /// Custom, and the saved older theme as a fifth row.
    pub fn picker_themes(&self) -> Vec<Theme> {
        let mut themes = Theme::PICKER.to_vec();
        if self.committed_theme.is_legacy() {
            themes.push(self.committed_theme);
        }
        if self.theme.is_legacy() && !themes.contains(&self.theme) {
            themes.push(self.theme);
        }
        themes
    }

    /// Opens the Library at the last section used.
    pub fn open_library(&mut self) {
        let section = if self.library_view.is_library() {
            self.library_view
        } else {
            View::Agents
        };
        self.set_view(section);
    }

    /// Next or previous Library section, wrapping.
    pub fn cycle_library_section(&mut self, forwards: bool) {
        let index = View::LIBRARY
            .iter()
            .position(|view| *view == self.view)
            .unwrap_or(0);
        let len = View::LIBRARY.len();
        let next = if forwards {
            (index + 1) % len
        } else {
            (index + len - 1) % len
        };
        self.set_view(View::LIBRARY[next]);
    }

    pub fn set_view(&mut self, view: View) {
        if self.view == View::Sessions
            && let Some(id) = self.current_session().map(|item| item.id.clone())
        {
            self.last_session = Some(id);
        }
        if view.is_library() {
            self.library_view = view;
        }
        self.view = view;
        if view != View::Agents {
            self.agent_conversations = None;
        }
        if view != View::Os {
            self.os_conversations = None;
        }
        self.query.clear();
        self.selected = if view == View::Sessions {
            self.last_session
                .as_deref()
                .and_then(|id| self.filtered_sessions().position(|item| item.id == id))
                .unwrap_or_default()
        } else {
            0
        };
        self.list_offset.set(0);
        self.detail_scroll = 0;
        self.preview_scroll = 0;
        self.preview_max_scroll = 0;
        self.expanded = false;
        self.focus = Focus::List;
        self.remember_current_session();
    }

    /// Opens a header tab: Library opens at its last section.
    pub fn set_top_view(&mut self, top: TopView) {
        match top {
            TopView::Sessions => self.set_view(View::Sessions),
            TopView::Projects => self.set_view(View::Projects),
            TopView::Library => self.open_library(),
            TopView::Providers => self.set_view(View::Providers),
        }
    }

    fn current_top_index(&self) -> usize {
        let top = self.view.top().unwrap_or(TopView::Sessions);
        View::TABS.iter().position(|tab| *tab == top).unwrap_or(0)
    }

    /// Next of the three header views, wrapping.
    pub fn next_view(&mut self) {
        let index = self.current_top_index();
        self.set_top_view(View::TABS[(index + 1) % View::TABS.len()]);
    }

    pub fn previous_view(&mut self) {
        let index = self.current_top_index();
        let len = View::TABS.len();
        self.set_top_view(View::TABS[(index + len - 1) % len]);
    }

    /// Applies a registry snapshot. Returns false, touching nothing, when
    /// the snapshot is identical to the one already shown.
    pub fn set_snapshot(&mut self, mut snapshot: RegistrySnapshot) -> bool {
        order_runtimes(&mut snapshot.runtimes, self.preferences.session_order);
        let marks = self.pending_marks.len();
        self.expire_pending_marks(&snapshot);
        if snapshot == self.snapshot {
            // A dropped `starting` or `titling` mark changes a row even when
            // the registry did not.
            return self.pending_marks.len() != marks;
        }
        let identity = self.current_key();
        let mut selected_id = (self.view == View::Sessions)
            .then(|| self.selected_id.clone())
            .flatten();
        // A placeholder leaves as soon as its real row exists, and hands
        // over the highlight.
        let landed: Vec<(String, String)> = self
            .launching
            .iter()
            .filter_map(|placeholder| {
                snapshot
                    .runtimes
                    .iter()
                    .find(|runtime| runtime.name == placeholder.name)
                    .map(|runtime| (placeholder.id.clone(), runtime.id.clone()))
            })
            .collect();
        for (placeholder, real) in &landed {
            if selected_id.as_deref() == Some(placeholder.as_str()) {
                selected_id = Some(real.clone());
            }
        }
        self.launching
            .retain(|placeholder| !landed.iter().any(|(id, _)| *id == placeholder.id));
        self.snapshot = snapshot;
        self.counts = self.recount();
        if let Some(library) = self.library.as_mut() {
            attach_agent_state(&mut library.agents, &self.snapshot.runtimes);
        }
        self.generation = self.generation.wrapping_add(1);
        let by_id = selected_id.as_deref().and_then(|id| {
            self.filtered_sessions()
                .position(|runtime| runtime.id == id)
        });
        self.selected = by_id
            .or_else(|| {
                identity.as_ref().and_then(|key| {
                    self.visible_keys()
                        .iter()
                        .position(|candidate| candidate == key)
                })
            })
            .unwrap_or_else(|| self.selected.min(self.visible_len().saturating_sub(1)));
        if identity != self.current_key() {
            self.preview_scroll = 0;
            self.preview_max_scroll = 0;
        }
        self.remember_current_session();
        true
    }

    /// Drops pending marks the snapshot now reflects, and stale ones.
    fn expire_pending_marks(&mut self, snapshot: &RegistrySnapshot) {
        let now = std::time::Instant::now();
        self.pending_marks.retain(|name, mark| {
            if now.duration_since(mark.since) >= PENDING_MARK_LIMIT {
                return false;
            }
            let runtime = snapshot
                .runtimes
                .iter()
                .find(|runtime| &runtime.name == name);
            match mark.word {
                "starting" => !runtime.is_some_and(|runtime| runtime.live),
                "titling" => runtime.is_some_and(|runtime| runtime.title == mark.title_before),
                _ => runtime.is_some(),
            }
        });
    }

    /// Orders the Sessions list by the user's `session_order` preference.
    /// The registry delivers it by recent activity; a fixed order sorts by
    /// creation time so a session that moves keeps its place.
    fn order_sessions(&mut self) {
        order_runtimes(&mut self.snapshot.runtimes, self.preferences.session_order);
    }

    /// Switches the Sessions order and re-sorts now, keeping the selection.
    pub fn toggle_session_order(&mut self) {
        self.preferences.session_order = self.preferences.session_order.toggled();
        let identity = self.current_key();
        self.order_sessions();
        if let Some(position) = identity.as_ref().and_then(|key| {
            self.visible_keys()
                .iter()
                .position(|candidate| candidate == key)
        }) {
            self.selected = position;
        }
    }

    pub fn visible_len(&self) -> usize {
        match self.view {
            View::Sessions => self.filtered_sessions().count(),
            View::Projects => self.filtered_objects().count(),
            View::Agents if self.agent_conversations.is_some() => {
                self.filtered_agent_conversations().count()
            }
            View::Agents => self.filtered_agents().count(),
            View::Os if self.os_conversations.is_some() => self.filtered_os_conversations().count(),
            View::Os => self.filtered_os().count(),
            View::Mcp => self.filtered_mcp().count(),
            View::Skills => self.filtered_skills().count(),
            View::Rules => self.filtered_rules().count(),
            View::Archive => self.filtered_archived().count(),
            View::Providers => self.filtered_provider_rows().count(),
        }
    }

    pub fn select_next(&mut self) {
        let len = self.visible_len();
        if len > 0 {
            self.selected = (self.selected + 1).min(len - 1);
            self.detail_scroll = 0;
            self.preview_scroll = 0;
            self.preview_max_scroll = 0;
            self.remember_current_session();
        }
    }

    pub fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
        self.detail_scroll = 0;
        self.preview_scroll = 0;
        self.preview_max_scroll = 0;
        self.remember_current_session();
    }

    pub fn current_session(&self) -> Option<&RuntimeRecord> {
        self.filtered_sessions().nth(self.selected)
    }

    pub fn current_session_target(&self) -> Option<SessionTarget> {
        self.current_session().map(SessionTarget::from)
    }

    pub fn selected_session_name(&self) -> Option<&str> {
        if self.view == View::Sessions {
            self.current_session().map(|item| item.name.as_str())
        } else {
            // `last_session` holds the runtime id; the name is looked up so a
            // rename is followed.
            let id = self.last_session.as_deref()?;
            self.snapshot
                .runtimes
                .iter()
                .find(|runtime| runtime.id == id)
                .map(|runtime| runtime.name.as_str())
        }
    }

    pub fn selected_is_current_rmux_session(&self) -> bool {
        self.current_session().is_some_and(|runtime| {
            self.current_rmux_session.as_deref() == Some(runtime.rmux_session.as_str())
        })
    }

    /// Keys go to the provider: Terminal mode with the focus on the pane.
    /// Terminal mode with the focus on the list (one Tab while typing) keeps
    /// the terminal view and a live preview, but sends nothing.
    pub fn typing_in_pane(&self) -> bool {
        self.mode == Mode::Terminal && self.focus == Focus::Detail
    }

    /// Terminal mode with the focus on the list beside the pane.
    pub fn typing_list_focus(&self) -> bool {
        self.mode == Mode::Terminal && self.focus == Focus::List
    }

    /// The list is hidden while typing: the saved `z` preference, or a
    /// double Tab zoom that lasts until the next Tab or the end of typing.
    pub fn list_hidden_while_typing(&self) -> bool {
        self.preferences.hide_list_while_typing || self.expanded
    }

    /// The runtime typed into: the session the last entry typed into,
    /// while Terminal mode lasts.
    pub fn typed_runtime(&self) -> Option<&RuntimeRecord> {
        if self.mode != Mode::Terminal {
            return None;
        }
        let name = self.typed_session.as_deref()?;
        self.snapshot
            .runtimes
            .iter()
            .find(|runtime| runtime.name == name)
    }

    /// What the pane holds, for its width floor. In Terminal mode it is the
    /// session typed into, so moving the selection under the list focus
    /// never makes the pane jump; otherwise the selected session.
    pub fn pane_kind(&self) -> PaneKind {
        self.typed_runtime()
            .or_else(|| self.current_session())
            .map_or(PaneKind::Shell, |runtime| {
                ProviderFamily::of_runtime(runtime).pane_kind()
            })
    }

    /// The one frame for drawing, the PTY size and mouse hits.
    pub fn frame_layout(&self, size: ratatui::layout::Size) -> FrameLayout {
        crate::layout::frame_layout_for(
            size,
            self.view,
            self.mode,
            self.focus,
            self.preferences.split_preview,
            self.list_hidden_while_typing(),
            self.pane_kind(),
        )
    }

    /// True while a full-screen program (not RMUX) owns scrolling in the
    /// selected pane: less, top, vim. History keys and the wheel are its own.
    pub fn program_owns_screen(&self) -> bool {
        !self.selected_is_current_rmux_session()
            && self
                .current_session()
                .filter(|runtime| runtime.live)
                .and_then(|runtime| self.pane_facts.get(&runtime.rmux_session))
                .is_some_and(|facts| facts.alternate)
    }

    pub fn scroll_preview_up(&mut self, lines: u16) {
        self.preview_scroll = self.preview_scroll.saturating_add(lines.max(1));
        if self.preview_max_scroll > 0 {
            self.preview_scroll = self.preview_scroll.min(self.preview_max_scroll);
        }
    }

    pub fn scroll_preview_down(&mut self, lines: u16) {
        self.preview_scroll = self.preview_scroll.saturating_sub(lines.max(1));
    }

    pub fn scroll_preview_home(&mut self) {
        self.preview_scroll = if self.preview_max_scroll > 0 {
            self.preview_max_scroll
        } else {
            u16::MAX
        };
    }

    pub fn scroll_preview_live(&mut self) {
        self.preview_scroll = 0;
    }

    pub fn current_object(&self) -> Option<&ControlObject> {
        self.filtered_objects().nth(self.selected)
    }

    pub fn current_agent(&self) -> Option<&AgentRecord> {
        if let Some(context) = &self.agent_conversations {
            return self
                .agents()
                .iter()
                .find(|agent| agent.id == context.agent_id);
        }
        self.filtered_agents().nth(self.selected)
    }

    pub fn enter_agent_conversations(&mut self) -> bool {
        let Some(agent) = self.current_agent() else {
            return false;
        };
        self.agent_conversations = Some(AgentConversationContext {
            agent_id: agent.id.clone(),
            agent_name: agent.name.clone(),
            runtime_prefix: agent.runtime_name.clone(),
        });
        self.selected = 0;
        self.query.clear();
        self.focus = Focus::List;
        true
    }

    pub fn leave_agent_conversations(&mut self) -> bool {
        if self.agent_conversations.take().is_none() {
            return false;
        }
        self.selected = 0;
        self.query.clear();
        self.focus = Focus::List;
        true
    }

    pub fn filtered_agent_conversations(&self) -> impl Iterator<Item = &RuntimeRecord> {
        let prefix = self
            .agent_conversations
            .as_ref()
            .map(|context| context.runtime_prefix.as_str());
        self.snapshot.runtimes.iter().filter(move |runtime| {
            let Some(prefix) = prefix else { return false };
            (runtime.name == prefix || runtime.name.starts_with(&format!("{prefix}-")))
                && matches_query(
                    &self.query,
                    &[&runtime.name, &runtime.kind, &runtime.status],
                )
        })
    }

    pub fn current_agent_conversation(&self) -> Option<&RuntimeRecord> {
        self.filtered_agent_conversations().nth(self.selected)
    }

    pub fn current_agent_conversation_target(&self) -> Option<SessionTarget> {
        self.current_agent_conversation().map(SessionTarget::from)
    }

    pub fn current_os(&self) -> Option<&OsPackage> {
        self.filtered_os().nth(self.selected)
    }

    /// Resolve the catalog agent responsible for the selected OS. Explicit
    /// versioned `os` bindings win, then manifest agent IDs, with the bundled
    /// OS lifecycle agent as a compatibility owner for older packages.
    pub fn current_os_agent(&self) -> Option<&AgentRecord> {
        let package = self.current_os()?;
        let versioned = format!("{}@{}", package.id, package.version);
        self.agents()
            .iter()
            .find(|agent| {
                agent
                    .os
                    .iter()
                    .any(|reference| reference == &versioned || reference == &package.id)
            })
            .or_else(|| {
                self.agents().iter().find(|agent| {
                    package
                        .agents
                        .iter()
                        .any(|owner| owner == &agent.id || owner.replace('_', "-") == agent.id)
                })
            })
            .or_else(|| {
                self.agents()
                    .iter()
                    .find(|agent| agent.id == "master-os-builder")
            })
    }

    pub fn enter_os_conversations(&mut self) -> bool {
        let Some(package) = self.current_os() else {
            return false;
        };
        let reference = format!("{}@{}", package.id, package.version);
        let Some(agent) = self.current_os_agent() else {
            return false;
        };
        self.os_conversations = Some(OsConversationContext {
            reference,
            agent_id: agent.id.clone(),
            runtime_prefix: agent.runtime_name.clone(),
        });
        self.selected = 0;
        self.query.clear();
        self.focus = Focus::List;
        true
    }

    pub fn leave_os_conversations(&mut self) -> bool {
        if self.os_conversations.take().is_none() {
            return false;
        }
        self.selected = 0;
        self.query.clear();
        self.focus = Focus::List;
        true
    }

    pub fn filtered_os_conversations(&self) -> impl Iterator<Item = &RuntimeRecord> {
        let prefix = self
            .os_conversations
            .as_ref()
            .map(|context| context.runtime_prefix.as_str());
        self.snapshot.runtimes.iter().filter(move |runtime| {
            let Some(prefix) = prefix else { return false };
            (runtime.name == prefix || runtime.name.starts_with(&format!("{prefix}-")))
                && matches_query(
                    &self.query,
                    &[&runtime.name, &runtime.kind, &runtime.status],
                )
        })
    }

    pub fn current_os_conversation(&self) -> Option<&RuntimeRecord> {
        self.filtered_os_conversations().nth(self.selected)
    }

    pub fn current_os_conversation_target(&self) -> Option<SessionTarget> {
        self.current_os_conversation().map(SessionTarget::from)
    }

    pub fn os_context_package(&self) -> Option<&OsPackage> {
        let reference = &self.os_conversations.as_ref()?.reference;
        self.os_packages()
            .iter()
            .find(|package| format!("{}@{}", package.id, package.version) == *reference)
    }

    pub fn current_mcp(&self) -> Option<&CapabilityRecord> {
        self.filtered_mcp().nth(self.selected)
    }

    pub fn current_skill(&self) -> Option<&SkillEntry> {
        self.filtered_skills().nth(self.selected)
    }

    pub fn current_rule(&self) -> Option<&RuleRecord> {
        self.filtered_rules().nth(self.selected)
    }

    pub fn agents(&self) -> &[AgentRecord] {
        self.library.as_ref().map_or(&[], |library| &library.agents)
    }

    pub fn os_packages(&self) -> &[OsPackage] {
        self.library
            .as_ref()
            .map_or(&[], |library| &library.os_packages)
    }

    pub fn mcp_servers(&self) -> &[CapabilityRecord] {
        self.library
            .as_ref()
            .map_or(&[], |library| &library.mcp_servers)
    }

    pub fn skills(&self) -> &[SkillEntry] {
        self.library.as_ref().map_or(&[], |library| &library.skills)
    }

    pub fn rules(&self) -> &[RuleRecord] {
        self.library.as_ref().map_or(&[], |library| &library.rules)
    }

    /// Applies a Library read: agent state attached, MCP sorted, the
    /// selection kept by key.
    pub fn set_library(&mut self, mut library: LibrarySnapshot) {
        attach_agent_state(&mut library.agents, &self.snapshot.runtimes);
        let now = self.now();
        library.mcp_servers.sort_by(|left, right| {
            mcp_rank(left, now)
                .cmp(&mcp_rank(right, now))
                .then_with(|| left.name.cmp(&right.name))
        });
        let identity = self.current_key();
        self.library = Some(library);
        self.library_loading = false;
        self.generation = self.generation.wrapping_add(1);
        if self.view.is_library() {
            self.selected = identity
                .and_then(|key| self.visible_keys().iter().position(|item| *item == key))
                .unwrap_or_else(|| self.selected.min(self.visible_len().saturating_sub(1)));
        }
    }

    /// Applies an archive read.
    pub fn set_archived(&mut self, archived: Vec<RuntimeRecord>) {
        let identity = self.current_key();
        self.archived = Some(archived);
        self.archive_loading = false;
        self.generation = self.generation.wrapping_add(1);
        if self.view == View::Archive {
            self.selected = identity
                .and_then(|key| self.visible_keys().iter().position(|item| *item == key))
                .unwrap_or_else(|| self.selected.min(self.visible_len().saturating_sub(1)));
        }
    }

    pub fn filtered_archived(&self) -> impl Iterator<Item = &RuntimeRecord> {
        self.archived
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|item| session_matches(&self.query, item))
    }

    pub fn current_archived(&self) -> Option<&RuntimeRecord> {
        self.filtered_archived().nth(self.selected)
    }

    /// Adds the placeholder row of a session that is starting and selects
    /// it.
    pub fn add_launch_placeholder(
        &mut self,
        kind: SessionKind,
        name: &str,
        folder: &str,
        project: Option<&str>,
    ) {
        let now = self.now();
        self.launching.retain(|item| item.name != name);
        self.launching.insert(
            0,
            RuntimeRecord {
                id: format!("launch:{name}"),
                name: name.to_owned(),
                title: None,
                kind: kind.pref_key().to_owned(),
                environment: String::new(),
                client: None,
                project: project.map(str::to_owned),
                mission: None,
                native_session: None,
                hermes_profile: kind.hermes_profile().map(str::to_owned),
                rmux_session: name.to_owned(),
                cwd: folder.to_owned(),
                status: "starting".to_owned(),
                created_at: now,
                last_activity: now,
                archived_at: None,
                signal: None,
                seen_at: None,
                signal_stamp: None,
                external: None,
                source: Default::default(),
                tokens: 0,
                model_usage: Vec::new(),
                managed: false,
                live: false,
            },
        );
        self.generation = self.generation.wrapping_add(1);
        if self.view == View::Sessions {
            self.query.clear();
            self.selected = 0;
            self.selected_id = Some(format!("launch:{name}"));
            self.last_session = self.selected_id.clone();
        }
    }

    /// Removes a placeholder after a failed create.
    pub fn remove_launch_placeholder(&mut self, name: &str) {
        let before = self.launching.len();
        self.launching.retain(|item| item.name != name);
        if self.launching.len() != before {
            self.generation = self.generation.wrapping_add(1);
            self.selected = self.selected.min(self.visible_len().saturating_sub(1));
            self.remember_current_session();
        }
    }

    /// The pending word of a row that refuses a second action: a
    /// placeholder, or a session with a job running.
    pub fn busy_word(&self, name: &str) -> Option<&'static str> {
        if self.launching.iter().any(|item| item.name == name) {
            return Some("starting");
        }
        self.busy.get(name).copied()
    }

    /// True for a placeholder row.
    pub fn is_placeholder(runtime: &RuntimeRecord) -> bool {
        runtime.id.starts_with("launch:")
    }

    pub fn filtered_sessions(&self) -> impl Iterator<Item = &RuntimeRecord> {
        self.launching
            .iter()
            .chain(self.snapshot.runtimes.iter())
            .filter(|item| session_matches(&self.query, item))
    }

    /// Every session name a new session must not take: live, placeholder
    /// and archived.
    pub fn taken_names(&self) -> HashSet<String> {
        self.snapshot
            .runtimes
            .iter()
            .chain(self.launching.iter())
            .chain(self.archived.as_deref().unwrap_or(&[]).iter())
            .map(|runtime| runtime.name.clone())
            .chain(self.refused_names.iter().cloned())
            .collect()
    }

    /// The launcher for the current context: last agent, origin folder,
    /// suggested name.
    pub fn new_launcher(&self) -> LauncherState {
        let kind = self
            .preferences
            .last_agent
            .as_deref()
            .and_then(SessionKind::from_pref_key)
            .unwrap_or(SessionKind::Claude);
        let projects: Vec<&ControlObject> = {
            let mut projects: Vec<&ControlObject> = self
                .snapshot
                .objects
                .iter()
                .filter(|object| {
                    object.kind.eq_ignore_ascii_case("project")
                        && object.path.as_deref().is_some_and(|path| !path.is_empty())
                })
                .collect();
            projects.sort_by(|left, right| left.name.cmp(&right.name));
            projects
        };
        let project_of = |path: &str| {
            projects
                .iter()
                .find(|object| object.path.as_deref() == Some(path))
                .map(|object| object.slug.clone())
        };
        let origin = if self.view == View::Projects {
            self.current_object()
                .filter(|object| object.kind.eq_ignore_ascii_case("project"))
                .and_then(|object| object.path.clone())
                .filter(|path| !path.is_empty())
        } else if self.view == View::Sessions {
            self.current_session()
                .map(|runtime| runtime.cwd.clone())
                .filter(|cwd| cwd.starts_with('/'))
        } else {
            None
        };
        let mut paths: Vec<String> = Vec::new();
        paths.extend(origin);
        paths.extend(projects.iter().filter_map(|object| object.path.clone()));
        if !self.home.is_empty() {
            paths.push(self.home.clone());
        }
        let mut folders: Vec<FolderChoice> = Vec::new();
        for path in paths {
            if folders.iter().any(|folder| folder.path == path) {
                continue;
            }
            folders.push(FolderChoice {
                label: home_relative_label(&path, &self.home),
                project: project_of(&path),
                path,
            });
        }
        let mut state = LauncherState {
            kind: kind.index(),
            field: LauncherField::Agent,
            folders,
            folder: 0,
            folder_filter: String::new(),
            folder_stepped: false,
            name: String::new(),
            name_edited: false,
            prompt: String::new(),
            error: None,
        };
        self.refresh_launcher_name(&mut state);
        state
    }

    /// The launcher reopened after a failed create, with every value kept
    /// and the error in its tail (§3.7).
    pub fn launcher_with(
        &self,
        kind: SessionKind,
        name: &str,
        folder: &str,
        project: Option<&str>,
        prompt: Option<&str>,
        error: &str,
    ) -> LauncherState {
        let mut state = self.new_launcher();
        state.kind = kind.index();
        match state
            .folders
            .iter()
            .position(|choice| choice.path == folder)
        {
            Some(index) => state.folder = index,
            None => {
                state.folders.insert(
                    0,
                    FolderChoice {
                        path: folder.to_owned(),
                        label: home_relative_label(folder, &self.home),
                        project: project.map(str::to_owned),
                    },
                );
                state.folder = 0;
            }
        }
        state.name = name.to_owned();
        state.name_edited = true;
        state.prompt = prompt.unwrap_or_default().to_owned();
        state.field = if error.contains("folder") {
            LauncherField::Folder
        } else {
            LauncherField::Name
        };
        state.error = Some(error.to_owned());
        state
    }

    /// Recomputes the suggested name until the user types one.
    pub fn refresh_launcher_name(&self, state: &mut LauncherState) {
        if state.name_edited {
            return;
        }
        let base = state
            .chosen_folder(&self.home)
            .map(|folder| {
                folder.project.clone().unwrap_or_else(|| {
                    std::path::Path::new(&folder.path)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
            })
            .unwrap_or_default();
        state.name = suggest_name(&base, state.session_kind().pref_key(), &self.taken_names());
    }

    /// The choices of a Settings row, in order.
    pub fn settings_choices(&self, row: SettingsRow) -> Vec<String> {
        let words: &[&str] = match row {
            SettingsRow::Theme => {
                return self
                    .picker_themes()
                    .into_iter()
                    .map(|theme| {
                        if theme == Theme::Custom {
                            "Custom…".to_owned()
                        } else {
                            theme.picker_label().to_owned()
                        }
                    })
                    .collect();
            }
            SettingsRow::Agents => {
                return SessionKind::ALL
                    .iter()
                    .map(|kind| kind.label().to_owned())
                    .collect();
            }
            SettingsRow::Rows => &["Two lines", "One line"],
            SettingsRow::ColourDepth => &["Auto", "24-bit", "256", "16"],
            SettingsRow::ListOrder => &["Fixed", "By activity"],
            SettingsRow::Preview => &["Beside the list", "Off"],
            SettingsRow::WhileTyping => &["Keep the list", "Hide the list"],
            SettingsRow::ResizeSession => &["Only while I type", "Never"],
            SettingsRow::Alert => {
                return AlertMode::ALL
                    .iter()
                    .map(|mode| mode.label().to_owned())
                    .collect();
            }
        };
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    /// Index of the current choice of a row.
    pub fn settings_value(&self, state: &SettingsState, row: SettingsRow) -> usize {
        let preferences = &self.preferences;
        match row {
            SettingsRow::Theme => self
                .picker_themes()
                .iter()
                .position(|theme| *theme == self.theme)
                .unwrap_or(0),
            SettingsRow::Rows => usize::from(preferences.row_lines == RowLines::One),
            SettingsRow::ColourDepth => ColorMode::ALL
                .iter()
                .position(|mode| *mode == preferences.color_mode)
                .unwrap_or(0),
            SettingsRow::ListOrder => {
                usize::from(preferences.session_order == SessionOrder::Activity)
            }
            SettingsRow::Preview => usize::from(!preferences.split_preview),
            SettingsRow::WhileTyping => usize::from(preferences.hide_list_while_typing),
            SettingsRow::ResizeSession => {
                usize::from(preferences.resize_session == ResizePolicy::Never)
            }
            SettingsRow::Alert => preferences.alert.index(),
            SettingsRow::Agents => state.agent.min(SessionKind::ALL.len() - 1),
        }
    }

    /// Sets a row's choice, live.
    pub fn settings_set(&mut self, state: &mut SettingsState, row: SettingsRow, index: usize) {
        let count = self.settings_choices(row).len();
        if count == 0 {
            return;
        }
        let index = index.min(count - 1);
        match row {
            SettingsRow::Theme => self.theme = self.picker_themes()[index],
            SettingsRow::Rows => {
                self.preferences.row_lines = if index == 1 {
                    RowLines::One
                } else {
                    RowLines::Two
                };
            }
            SettingsRow::ColourDepth => self.preferences.color_mode = ColorMode::ALL[index],
            SettingsRow::ListOrder => {
                let wanted = if index == 1 {
                    SessionOrder::Activity
                } else {
                    SessionOrder::Created
                };
                if self.preferences.session_order != wanted {
                    self.toggle_session_order();
                }
            }
            SettingsRow::Preview => self.preferences.split_preview = index == 0,
            SettingsRow::WhileTyping => self.preferences.hide_list_while_typing = index == 1,
            SettingsRow::ResizeSession => {
                self.preferences.resize_session = if index == 1 {
                    ResizePolicy::Never
                } else {
                    ResizePolicy::Typing
                };
            }
            SettingsRow::Alert => self.preferences.alert = AlertMode::ALL[index],
            SettingsRow::Agents => state.agent = index,
        }
    }

    /// Moves a row's choice one step, no wrap.
    pub fn settings_step(&mut self, state: &mut SettingsState, forwards: bool) {
        let row = state.row;
        let current = self.settings_value(state, row);
        let next = if forwards {
            current + 1
        } else {
            current.saturating_sub(1)
        };
        self.settings_set(state, row, next);
    }

    /// True while the overlay holds changes that are not saved.
    pub fn settings_unsaved(&self, state: &SettingsState) -> bool {
        self.preferences != state.original || self.theme != self.committed_theme
    }

    /// Reverts every change since the last save.
    pub fn revert_settings(&mut self, state: &SettingsState) {
        if self.preferences.session_order != state.original.session_order {
            self.toggle_session_order();
        }
        self.preferences = state.original.clone();
        self.theme = self.committed_theme;
    }

    /// True while the Settings overlay is open (it gates the host metrics).
    pub fn settings_open(&self) -> bool {
        matches!(self.overlay, Overlay::Settings(_))
            || matches!(self.overlay, Overlay::CustomTheme { back: Some(_), .. })
    }

    pub fn filtered_objects(&self) -> impl Iterator<Item = &ControlObject> {
        self.snapshot.objects.iter().filter(|item| {
            matches_query(
                &self.query,
                &[
                    &item.id,
                    &item.kind,
                    &item.slug,
                    &item.name,
                    &item.status,
                    item.path.as_deref().unwrap_or(""),
                ],
            )
        })
    }

    pub fn filtered_agents(&self) -> impl Iterator<Item = &AgentRecord> {
        self.agents().iter().filter(|item| {
            matches_query(
                &self.query,
                &[
                    &item.id,
                    &item.name,
                    &item.description,
                    &item.status,
                    &item.runtime,
                ],
            )
        })
    }

    pub fn filtered_os(&self) -> impl Iterator<Item = &OsPackage> {
        self.os_packages().iter().filter(|item| {
            matches_query(
                &self.query,
                &[&item.id, &item.name, &item.version, &item.description],
            )
        })
    }

    pub fn filtered_mcp(&self) -> impl Iterator<Item = &CapabilityRecord> {
        self.mcp_servers().iter().filter(|item| {
            let sources = item.sources.join(" ");
            matches_query(
                &self.query,
                &[&item.name, &sources, &item.transport, &item.status],
            )
        })
    }

    pub fn filtered_skills(&self) -> impl Iterator<Item = &SkillEntry> {
        self.skills().iter().filter(|item| {
            let sources = item
                .sources
                .iter()
                .map(|source| source.source.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            matches_query(
                &self.query,
                &[
                    &item.name,
                    &sources,
                    item.description.as_deref().unwrap_or(""),
                ],
            )
        })
    }

    pub fn filtered_rules(&self) -> impl Iterator<Item = &RuleRecord> {
        self.rules().iter().filter(|item| {
            matches_query(
                &self.query,
                &[
                    &item.id,
                    &item.title,
                    &item.content,
                    &item.providers.join(" "),
                ],
            )
        })
    }

    pub fn current_key(&self) -> Option<String> {
        match self.view {
            View::Sessions => self
                .current_session()
                .map(|item| format!("runtime:{}", item.name)),
            View::Projects => self
                .current_object()
                .map(|item| format!("object:{}", item.id)),
            View::Agents if self.agent_conversations.is_some() => self
                .current_agent_conversation()
                .map(|item| format!("runtime:{}", item.name)),
            View::Agents => self
                .current_agent()
                .map(|item| format!("agent:{}", item.id)),
            View::Os if self.os_conversations.is_some() => self
                .current_os_conversation()
                .map(|item| format!("runtime:{}", item.name)),
            View::Os => self
                .current_os()
                .map(|item| format!("os:{}@{}", item.id, item.version)),
            View::Mcp => self.current_mcp().map(|item| format!("mcp:{}", item.name)),
            View::Skills => self
                .current_skill()
                .map(|item| format!("skill:{}", item.name)),
            View::Rules => self.current_rule().map(|item| format!("rule:{}", item.id)),
            View::Archive => self
                .current_archived()
                .map(|item| format!("archived:{}", item.id)),
            View::Providers => self
                .current_provider_row()
                .map(|row| format!("provider:{}", row.id)),
        }
    }

    pub fn visible_keys(&self) -> Vec<String> {
        match self.view {
            View::Sessions => self
                .filtered_sessions()
                .map(|item| format!("runtime:{}", item.name))
                .collect(),
            View::Projects => self
                .filtered_objects()
                .map(|item| format!("object:{}", item.id))
                .collect(),
            View::Agents if self.agent_conversations.is_some() => self
                .filtered_agent_conversations()
                .map(|item| format!("runtime:{}", item.name))
                .collect(),
            View::Agents => self
                .filtered_agents()
                .map(|item| format!("agent:{}", item.id))
                .collect(),
            View::Os if self.os_conversations.is_some() => self
                .filtered_os_conversations()
                .map(|item| format!("runtime:{}", item.name))
                .collect(),
            View::Os => self
                .filtered_os()
                .map(|item| format!("os:{}@{}", item.id, item.version))
                .collect(),
            View::Mcp => self
                .filtered_mcp()
                .map(|item| format!("mcp:{}", item.name))
                .collect(),
            View::Skills => self
                .filtered_skills()
                .map(|item| format!("skill:{}", item.name))
                .collect(),
            View::Rules => self
                .filtered_rules()
                .map(|item| format!("rule:{}", item.id))
                .collect(),
            View::Archive => self
                .filtered_archived()
                .map(|item| format!("archived:{}", item.id))
                .collect(),
            View::Providers => self
                .filtered_provider_rows()
                .map(|row| format!("provider:{}", row.id))
                .collect(),
        }
    }

    /// The Providers rows of the current group that match the filter, in
    /// display order (Claude, Codex, Local).
    pub fn filtered_provider_rows(&self) -> impl Iterator<Item = &crate::providers::AccountRow> {
        use crate::providers::ProviderGroup;
        let group = self.providers_group;
        self.providers
            .iter()
            .flat_map(|snapshot| snapshot.accounts.iter())
            .filter(move |row| group == ProviderGroup::All || row.kind.group() == group)
            .filter(|row| {
                matches_query(
                    &self.query,
                    &[
                        &row.short,
                        &row.masked,
                        row.state.short_word(),
                        &row.owner.word(),
                        &row.used_by.join(" "),
                    ],
                )
            })
    }

    pub fn current_provider_row(&self) -> Option<&crate::providers::AccountRow> {
        self.filtered_provider_rows().nth(self.selected)
    }

    /// Applies a Providers read; the selection follows the row id.
    pub fn set_providers(&mut self, snapshot: crate::providers::ProvidersSnapshot) {
        let selected = (self.view == View::Providers)
            .then(|| self.current_provider_row().map(|row| row.id.clone()))
            .flatten();
        self.providers = Some(snapshot);
        self.providers_loading = false;
        self.generation = self.generation.wrapping_add(1);
        if self.view == View::Providers {
            self.selected = selected
                .and_then(|id| self.filtered_provider_rows().position(|row| row.id == id))
                .unwrap_or_else(|| self.selected.min(self.visible_len().saturating_sub(1)));
        }
    }

    /// Tab and Shift-Tab in Providers: the next group, selection reset.
    pub fn cycle_provider_group(&mut self, forward: bool) {
        self.providers_group = self.providers_group.cycle(forward);
        self.selected = 0;
        self.list_offset.set(0);
        self.detail_scroll = 0;
    }

    /// The route cell of a session (`rmux · Claude · cc9*`), once read.
    pub fn session_route(&self, name: &str) -> Option<&crate::providers::SessionRoute> {
        self.providers.as_ref()?.routes.get(name)
    }

    pub fn tab(&mut self, detail_available: bool) {
        self.focus = match (self.view, self.focus, detail_available) {
            (_, Focus::List, true) => Focus::Detail,
            _ => Focus::List,
        };
    }

    pub fn back_tab(&mut self, detail_available: bool) {
        self.focus = match (self.view, self.focus, detail_available) {
            (_, Focus::Detail, _) => Focus::List,
            (_, _, true) => Focus::Detail,
            _ => Focus::List,
        };
    }

    /// The active theme adapted to the real terminal behind AGK.
    pub fn resolved_palette(&self) -> ResolvedPalette {
        self.theme.resolve(
            self.preferences.custom_colors,
            self.terminal,
            self.preferences.color_mode,
        )
    }

    pub fn palette(&self) -> Palette {
        self.resolved_palette().palette
    }

    /// True while the pointer is held down over the mirrored pane.
    pub fn selecting(&self) -> bool {
        self.selection.is_some()
    }

    pub fn commit_theme(&mut self) {
        self.committed_theme = self.theme;
        self.preferences.theme = self.theme;
        self.status = Some(format!("Theme saved: {}", self.theme.name()));
    }

    /// Selects the visible list row `index` (clamped), as a click does.
    pub fn select_index(&mut self, index: usize) {
        let len = self.visible_len();
        if len == 0 {
            return;
        }
        let index = index.min(len - 1);
        if index != self.selected {
            self.selected = index;
            self.detail_scroll = 0;
            self.preview_scroll = 0;
            self.preview_max_scroll = 0;
        }
        self.remember_current_session();
    }

    pub fn select_session_by_name(&mut self, name: &str) -> bool {
        self.query.clear();
        if self.view == View::Sessions {
            self.view = View::Sessions;
        } else {
            self.set_view(View::Sessions);
        }
        self.focus = Focus::List;
        self.expanded = false;
        let index = self.filtered_sessions().position(|item| item.name == name);
        if let Some(index) = index {
            self.selected = index;
            self.remember_current_session();
            true
        } else {
            self.selected = 0;
            false
        }
    }

    /// Moves the selection to the first row after the filter changed, and
    /// records it so the next snapshot keeps it.
    pub fn reset_selection(&mut self) {
        self.selected = 0;
        self.list_offset.set(0);
        self.remember_current_session();
    }

    fn remember_current_session(&mut self) {
        if self.view == View::Sessions
            && let Some(id) = self.current_session().map(|item| item.id.clone())
        {
            self.selected_id = Some(id.clone());
            self.last_session = Some(id);
        }
    }
}

/// Sorts the Sessions list by the user's `session_order` preference. The
/// registry delivers it by recent activity; a fixed order sorts by creation
/// time so a session that moves keeps its place.
fn order_runtimes(runtimes: &mut [RuntimeRecord], order: SessionOrder) {
    match order {
        SessionOrder::Activity => runtimes.sort_by(|left, right| {
            right
                .last_activity
                .total_cmp(&left.last_activity)
                .then_with(|| left.name.cmp(&right.name))
        }),
        SessionOrder::Created => runtimes.sort_by(|left, right| {
            right
                .created_at
                .total_cmp(&left.created_at)
                .then_with(|| left.name.cmp(&right.name))
        }),
    }
}

/// The header host label: tui.conf `host_label`, then `AGK_HOST_LABEL`,
/// then the short hostname.
pub fn resolve_host_label(
    configured: Option<&str>,
    environment: Option<&str>,
    hostname: Option<&str>,
) -> String {
    [configured, environment]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|label| !label.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            hostname
                .and_then(|name| name.split('.').next())
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

fn short_hostname() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its full length and gethostname writes
    // at most that many bytes.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if result != 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    let name = String::from_utf8_lossy(&buffer[..end]).into_owned();
    Some(name.split('.').next().unwrap_or_default().to_owned())
}

fn session_matches(query: &str, item: &RuntimeRecord) -> bool {
    matches_query(
        query,
        &[
            &crate::identity::identity_terms(item),
            &item.name,
            item.title.as_deref().unwrap_or(""),
            &item.kind,
            &item.status,
            item.project.as_deref().unwrap_or(""),
            item.client.as_deref().unwrap_or(""),
            item.mission.as_deref().unwrap_or(""),
            &item.cwd,
        ],
    )
}

pub fn matches_query(query: &str, values: &[&str]) -> bool {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return true;
    }
    let haystack = values.join(" ").to_ascii_lowercase();
    query.split_whitespace().all(|term| haystack.contains(term))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        App::new(Preferences::default())
    }

    fn runtime(name: &str) -> RuntimeRecord {
        RuntimeRecord {
            archived_at: None,
            signal: None,
            seen_at: None,
            signal_stamp: None,
            external: None,
            source: Default::default(),
            id: format!("runtime-{name}"),
            name: name.into(),
            title: None,
            kind: "hermes".into(),
            environment: "mission".into(),
            client: None,
            project: None,
            mission: None,
            native_session: None,
            hermes_profile: None,
            rmux_session: name.into(),
            cwd: "/work".into(),
            status: "active".into(),
            created_at: 1.0,
            last_activity: 2.0,
            tokens: 0,
            model_usage: Vec::new(),
            managed: true,
            live: true,
        }
    }

    fn agent(id: &str, os: &[&str]) -> AgentRecord {
        AgentRecord {
            id: id.into(),
            name: id.into(),
            version: "1.0.0".into(),
            description: String::new(),
            scope: vec!["mission".into()],
            runtime: "hermes".into(),
            profile: Some("mission-os".into()),
            os: os.iter().map(|value| (*value).into()).collect(),
            catalog_path: "/catalog".into(),
            runtime_name: format!("mission-{id}"),
            runtime_id: None,
            status: "available".into(),
            live: false,
            available: true,
        }
    }

    fn os_package(id: &str, version: &str) -> OsPackage {
        OsPackage {
            id: id.into(),
            name: id.into(),
            version: version.into(),
            description: String::new(),
            scope: vec!["mission".into()],
            dependencies: Vec::new(),
            capabilities: Vec::new(),
            skills: Vec::new(),
            workflows: Vec::new(),
            agents: Vec::new(),
            tools: Vec::new(),
            commands: Vec::new(),
            knowledge: Vec::new(),
            evals: Vec::new(),
            assignments: vec!["profile:mission".into()],
            available: true,
        }
    }

    fn signalled(name: &str, state: SignalState, reason: &str, at: f64) -> RuntimeRecord {
        let mut runtime = runtime(name);
        runtime.kind = "claude".into();
        runtime.signal = Some(crate::data::Signal {
            state,
            reason: reason.into(),
            at,
            source: "claude".into(),
        });
        runtime
    }

    /// STEP4-SPEC §2.4: a T3 thread is never live, yet its pending request
    /// shows ◆; a non-live AGK row's signal still does not.
    #[test]
    fn t3_pending_request_needs_you_without_live() {
        let mut t3 = signalled("t3-row", SignalState::Waiting, "approval", 100.0);
        t3.live = false;
        t3.source = crate::data::Source::T3;
        assert_eq!(
            signal_state(&t3, 0.0, 0.0).map(|state| (state.kind, state.word)),
            Some((StateKind::NeedsYou, "asks: approval".into()))
        );
        let mut agk = t3.clone();
        agk.source = crate::data::Source::Agk;
        assert_eq!(signal_state(&agk, 0.0, 0.0), None);
        let mut cli = t3.clone();
        cli.signal = None;
        cli.status = "elsewhere".into();
        assert_eq!(row_state(&cli).kind, StateKind::Working);
        assert_eq!(row_state(&cli).word, "elsewhere");
    }

    fn word(state: Option<RowState>) -> Option<(StateKind, String)> {
        state.map(|state| (state.kind, state.word))
    }

    #[test]
    fn waiting_needs_you_until_answered_here_or_cleared() {
        let ask = signalled("a", SignalState::Waiting, "allow Bash(git push)?", 100.0);
        let asks = Some((
            StateKind::NeedsYou,
            "asks: allow Bash(git push)?".to_owned(),
        ));
        // Seen does not answer a question; only input after it does.
        assert_eq!(word(signal_state(&ask, 0.0, 0.0)), asks);
        assert_eq!(word(signal_state(&ask, 500.0, 0.0)), asks);
        assert_eq!(word(signal_state(&ask, 0.0, 99.0)), asks);
        assert_eq!(word(signal_state(&ask, 0.0, 100.0)), asks);
        assert_eq!(signal_state(&ask, 0.0, 101.0), None);
        // Cleared by the hook: no signal, the RMUX status shows.
        let mut cleared = ask.clone();
        cleared.signal = None;
        assert_eq!(signal_state(&cleared, 0.0, 0.0), None);
        let mut app = app();
        app.snapshot.runtimes = vec![cleared];
        assert_eq!(
            app.row_state_of(&app.snapshot.runtimes[0]).kind,
            StateKind::Working
        );
    }

    #[test]
    fn the_first_key_after_a_question_queues_its_runtime_db_clear() {
        let mut app = app();
        app.clock = Some(150.0);
        let ask = signalled("a", SignalState::Waiting, "allow Bash(git push)?", 100.0);
        let done = signalled("b", SignalState::Attention, "done", 100.0);
        let (ask_session, done_session) = (ask.rmux_session.clone(), done.rmux_session.clone());
        let ask_id = ask.id.clone();
        app.snapshot.runtimes = vec![ask, done];
        assert!(app.note_input(&ask_session));
        assert_eq!(app.answered, vec![(ask_id, 150.0)]);
        // Later keys to the same question queue nothing more.
        app.answered.clear();
        app.clock = Some(160.0);
        app.note_input(&ask_session);
        assert!(app.answered.is_empty());
        // A turn end is read, not answered: no clear.
        app.note_input(&done_session);
        assert!(app.answered.is_empty());
    }

    #[test]
    fn attention_is_needs_you_until_seen_then_your_turn() {
        let done = signalled("a", SignalState::Attention, "done", 100.0);
        assert_eq!(
            word(signal_state(&done, 0.0, 0.0)),
            Some((StateKind::NeedsYou, "done, unread".into()))
        );
        assert_eq!(
            word(signal_state(&done, 100.0, 0.0)),
            Some((StateKind::Idle, "your turn".into()))
        );
        assert_eq!(
            word(signal_state(&done, 0.0, 150.0)),
            Some((StateKind::Idle, "your turn".into()))
        );
        let tasks = signalled("b", SignalState::Attention, "done · 2 tasks running", 100.0);
        assert_eq!(
            word(signal_state(&tasks, 0.0, 0.0)),
            Some((StateKind::NeedsYou, "done · 2 tasks running, unread".into()))
        );
        assert_eq!(
            word(signal_state(&tasks, 200.0, 0.0)),
            Some((StateKind::Idle, "your turn · 2 tasks running".into()))
        );
        let failed = signalled("c", SignalState::Attention, "failed: rate limit", 100.0);
        assert_eq!(
            word(signal_state(&failed, 0.0, 0.0)),
            Some((StateKind::NeedsYou, "failed: rate limit, unread".into()))
        );
        assert_eq!(
            word(signal_state(&failed, 300.0, 0.0)),
            Some((StateKind::Failed, "failed: rate limit".into()))
        );
        // An empty reason reads as done.
        let bare = signalled("d", SignalState::Attention, "", 100.0);
        assert_eq!(
            word(signal_state(&bare, 0.0, 0.0)),
            Some((StateKind::NeedsYou, "done, unread".into()))
        );
    }

    #[test]
    fn signals_on_sessions_that_are_not_live_are_ignored() {
        let mut dead = signalled("a", SignalState::Waiting, "allow a tool?", 100.0);
        dead.live = false;
        dead.status = "exited".into();
        assert_eq!(signal_state(&dead, 0.0, 0.0), None);
        let mut archived = signalled("b", SignalState::Attention, "done", 100.0);
        archived.archived_at = Some(200.0);
        assert_eq!(signal_state(&archived, 0.0, 0.0), None);
        let mut app = app();
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![dead, archived],
            ..RegistrySnapshot::default()
        });
        assert_eq!(app.counts.needs_you, 0);
        assert_eq!(
            app.row_state_of(&app.snapshot.runtimes[0]).kind,
            StateKind::Ended
        );
    }

    #[test]
    fn header_counts_follow_signals_seen_marks_and_input() {
        let mut app = app();
        app.clock = Some(1_000.0);
        let mut quiet = runtime("quiet");
        quiet.status = "idle".into();
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![
                signalled("ask", SignalState::Waiting, "allow a tool?", 900.0),
                signalled("done", SignalState::Attention, "done", 950.0),
                quiet,
            ],
            ..RegistrySnapshot::default()
        });
        assert_eq!(app.counts.needs_you, 2);
        assert_eq!(app.counts.idle, 1);

        // A seen mark reads the turn end: needs-you down, idle up.
        let generation = app.generation;
        assert_eq!(
            app.mark_seen("runtime-done"),
            Some(("runtime-done".into(), 1_000.0))
        );
        assert_eq!(app.counts.needs_you, 1);
        assert_eq!(app.counts.idle, 2);
        assert_ne!(app.generation, generation);
        // Marking again changes nothing and writes nothing.
        assert_eq!(app.mark_seen("runtime-done"), None);
        // A session without a signal never needs a write.
        assert_eq!(app.mark_seen("runtime-quiet"), None);

        // Input answers the question.
        app.clock = Some(1_001.0);
        assert!(app.note_input("ask"));
        assert_eq!(app.counts.needs_you, 0);
        // More input to the same session changes no row.
        app.clock = Some(1_002.0);
        assert!(!app.note_input("ask"));

        // A refresh with a newer question brings it back.
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![
                signalled("ask", SignalState::Waiting, "allow Bash(ls)?", 1_005.0),
                signalled("done", SignalState::Attention, "done", 950.0),
            ],
            ..RegistrySnapshot::default()
        });
        assert_eq!(app.counts.needs_you, 1);
        assert_eq!(app.counts, app.recount());
    }

    #[test]
    fn latency_windows_keep_the_slowest_of_the_last_minute() {
        let start = Instant::now();
        let mut window = LatencyWindow::default();
        assert_eq!(window.slowest(start), None);
        window.push(start, Duration::from_millis(40));
        window.push(start + Duration::from_secs(10), Duration::from_millis(4));
        assert_eq!(
            window.slowest(start + Duration::from_secs(20)),
            Some(Duration::from_millis(40))
        );
        // The slow sample expires after a minute.
        assert_eq!(
            window.slowest(start + Duration::from_secs(65)),
            Some(Duration::from_millis(4))
        );
        assert_eq!(window.slowest(start + Duration::from_secs(200)), None);
        // A push drops samples older than the span.
        window.push(start + Duration::from_secs(120), Duration::from_millis(9));
        assert_eq!(window.len(), 1);
        // Capacity is bounded.
        let later = start + Duration::from_secs(300);
        for index in 0..(LatencyWindow::CAPACITY as u64 + 50) {
            window.push(
                later + Duration::from_millis(index),
                Duration::from_millis(index),
            );
        }
        assert_eq!(window.len(), LatencyWindow::CAPACITY);
        assert_eq!(
            window.slowest(later + Duration::from_secs(1)),
            Some(Duration::from_millis(LatencyWindow::CAPACITY as u64 + 49))
        );
    }

    #[test]
    fn responsive_breakpoints_are_deterministic() {
        assert_eq!(density(60, 30), Density::Compact);
        assert_eq!(density(90, 24), Density::Standard);
        assert_eq!(density(140, 40), Density::Wide);
    }

    #[test]
    fn tab_toggles_list_with_detail() {
        let mut app = app();
        app.focus = Focus::List;
        app.tab(true);
        assert_eq!(app.focus, Focus::Detail);
        app.tab(true);
        assert_eq!(app.focus, Focus::List);
        app.back_tab(true);
        assert_eq!(app.focus, Focus::Detail);
    }

    #[test]
    fn navigation_and_theme_preview_have_cancel_commit_contracts() {
        let mut app = app();
        app.focus = Focus::Detail;
        app.next_view();
        assert_eq!(app.view, View::Projects);
        assert_eq!(app.focus, Focus::List);
        // A Settings theme change previews live; Esc reverts it.
        let original = app.theme;
        let mut state = SettingsState {
            row: SettingsRow::Theme,
            agent: 0,
            scroll: 0,
            original: app.preferences.clone(),
        };
        let next = app.settings_value(&state, SettingsRow::Theme) + 1;
        app.settings_set(&mut state, SettingsRow::Theme, next);
        assert_ne!(app.theme, original);
        assert!(app.settings_unsaved(&state));
        app.revert_settings(&state);
        assert_eq!(app.theme, original);
        app.settings_set(&mut state, SettingsRow::Theme, next);
        app.commit_theme();
        assert_eq!(app.preferences.theme, app.theme);
    }

    #[test]
    fn search_is_case_insensitive_and_requires_all_terms() {
        assert!(matches_query("MOON codex", &["moon-base", "Codex"]));
        assert!(!matches_query("moon hermes", &["moon-base", "Codex"]));
    }

    #[test]
    fn selected_session_survives_other_views_and_filters_do_not_leak() {
        let mut app = app();
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("alpha"), runtime("bravo")],
            ..RegistrySnapshot::default()
        });
        app.select_next();
        app.query = "bravo".into();
        app.set_view(View::Projects);
        assert_eq!(app.selected_session_name(), Some("bravo"));
        assert!(app.query.is_empty());
        app.set_view(View::Sessions);
        assert_eq!(
            app.current_session().map(|item| item.name.as_str()),
            Some("bravo")
        );
    }

    #[test]
    fn preview_scrollback_is_tail_relative_and_resets_on_selection_change() {
        let mut app = app();
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("alpha"), runtime("bravo")],
            ..RegistrySnapshot::default()
        });
        app.preview_max_scroll = 100;
        app.scroll_preview_up(12);
        assert_eq!(app.preview_scroll, 12);
        app.scroll_preview_down(5);
        assert_eq!(app.preview_scroll, 7);
        app.scroll_preview_home();
        assert_eq!(app.preview_scroll, 100);
        app.select_next();
        assert_eq!(app.preview_scroll, 0);
        app.scroll_preview_up(4);
        app.scroll_preview_live();
        assert_eq!(app.preview_scroll, 0);
    }

    #[test]
    fn selected_os_resolves_its_explicit_profile_agent_before_fallbacks() {
        let mut app = app();
        app.set_library(LibrarySnapshot {
            agents: vec![
                agent("master-os-builder", &[]),
                agent("mission-specialist", &["mission-os@2.1.0"]),
            ],
            os_packages: vec![os_package("mission-os", "2.1.0")],
            ..LibrarySnapshot::default()
        });
        app.set_view(View::Os);

        let owner = app.current_os_agent().expect("OS owner");
        assert_eq!(owner.id, "mission-specialist");
        assert_eq!(owner.profile.as_deref(), Some("mission-os"));
    }

    #[test]
    fn a_launch_placeholder_hands_its_selection_to_the_real_row() {
        for order in [SessionOrder::Created, SessionOrder::Activity] {
            let mut app = app();
            if app.preferences.session_order != order {
                app.toggle_session_order();
            }
            let mut older = runtime("older");
            older.created_at = 1.0;
            older.last_activity = 50.0;
            let mut newer = runtime("newer");
            newer.created_at = 2.0;
            newer.last_activity = 40.0;
            app.set_snapshot(RegistrySnapshot {
                runtimes: vec![older.clone(), newer.clone()],
                ..RegistrySnapshot::default()
            });
            app.add_launch_placeholder(SessionKind::Claude, "fresh", "/work", None);
            assert_eq!(app.selected_session_name(), Some("fresh"), "{order:?}");
            assert_eq!(app.visible_len(), 3);
            assert!(app.launching.iter().any(|row| row.name == "fresh"));
            // The real row lands with a registry id; the highlight follows.
            let mut fresh = runtime("fresh");
            fresh.created_at = 0.5;
            fresh.last_activity = 10.0;
            app.set_snapshot(RegistrySnapshot {
                runtimes: vec![older, newer, fresh],
                ..RegistrySnapshot::default()
            });
            assert!(app.launching.is_empty(), "{order:?}");
            assert_eq!(app.visible_len(), 3);
            assert_eq!(app.selected_session_name(), Some("fresh"), "{order:?}");
            assert_eq!(
                app.current_session().map(|row| row.id.as_str()),
                Some("runtime-fresh")
            );
        }
    }

    #[test]
    fn launcher_suggests_a_name_free_among_live_placeholder_and_archived_sessions() {
        let taken: HashSet<String> = ["agk-tui", "agk-tui-2"]
            .iter()
            .map(|name| (*name).into())
            .collect();
        assert_eq!(suggest_name("AGK-TUI", "claude", &taken), "agk-tui-3");
        assert_eq!(suggest_name("My Project!", "claude", &taken), "my-project");
        // Too short a folder name falls back to the agent's key.
        assert_eq!(suggest_name("x", "codex", &taken), "codex");
        assert_eq!(suggest_name("", "terminal", &HashSet::new()), "terminal");
        // Taken covers live rows, placeholders and the archive.
        let mut app = app();
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("live-one")],
            ..RegistrySnapshot::default()
        });
        app.add_launch_placeholder(SessionKind::Shell, "starting-one", "/work", None);
        let mut archived = runtime("archived-one");
        archived.archived_at = Some(1.0);
        app.set_archived(vec![archived]);
        let taken = app.taken_names();
        for name in ["live-one", "starting-one", "archived-one"] {
            assert!(taken.contains(name), "{name}");
        }
        assert_eq!(
            suggest_name("archived-one", "claude", &taken),
            "archived-one-2"
        );
    }
}

#[cfg(test)]
mod session_order_tests {
    use super::*;
    use crate::data::RuntimeRecord;

    fn timed(name: &str, created_at: f64, last_activity: f64) -> RuntimeRecord {
        RuntimeRecord {
            archived_at: None,
            signal: None,
            seen_at: None,
            signal_stamp: None,
            external: None,
            source: Default::default(),
            id: format!("runtime-{name}"),
            name: name.into(),
            title: None,
            kind: "claude".into(),
            environment: "mission".into(),
            client: None,
            project: None,
            mission: None,
            native_session: None,
            hermes_profile: None,
            rmux_session: name.into(),
            cwd: "/work".into(),
            status: "running".into(),
            created_at,
            last_activity,
            tokens: 0,
            model_usage: Vec::new(),
            managed: true,
            live: true,
        }
    }

    fn names(app: &App) -> Vec<&str> {
        app.filtered_sessions()
            .map(|run| run.name.as_str())
            .collect()
    }

    fn snapshot(runtimes: Vec<RuntimeRecord>) -> RegistrySnapshot {
        RegistrySnapshot {
            runtimes,
            ..RegistrySnapshot::default()
        }
    }

    #[test]
    fn activity_order_lifts_the_session_that_moved() {
        let mut app = App::new(Preferences {
            session_order: SessionOrder::Activity,
            ..Preferences::default()
        });
        app.set_snapshot(snapshot(vec![
            timed("old", 1.0, 50.0),
            timed("new", 3.0, 10.0),
            timed("mid", 2.0, 30.0),
        ]));
        assert_eq!(names(&app), ["old", "mid", "new"]);
    }

    #[test]
    fn fixed_order_keeps_places_when_a_session_moves() {
        // The fixed order is the default.
        let mut app = App::new(Preferences::default());
        app.set_snapshot(snapshot(vec![
            timed("old", 1.0, 50.0),
            timed("new", 3.0, 10.0),
            timed("mid", 2.0, 30.0),
        ]));
        assert_eq!(names(&app), ["new", "mid", "old"]);
        // "old" becomes the most active one: nothing moves.
        app.set_snapshot(snapshot(vec![
            timed("old", 1.0, 99.0),
            timed("new", 3.0, 10.0),
            timed("mid", 2.0, 30.0),
        ]));
        assert_eq!(names(&app), ["new", "mid", "old"]);
    }

    #[test]
    fn toggling_resorts_immediately_and_keeps_the_selected_session() {
        let mut app = App::new(Preferences {
            session_order: SessionOrder::Activity,
            ..Preferences::default()
        });
        app.set_snapshot(snapshot(vec![
            timed("old", 1.0, 50.0),
            timed("new", 3.0, 10.0),
        ]));
        assert_eq!(names(&app), ["old", "new"]);
        app.selected = 1; // "new"
        app.toggle_session_order();
        assert_eq!(app.preferences.session_order, SessionOrder::Created);
        assert_eq!(names(&app), ["new", "old"]);
        assert_eq!(app.selected_session_name(), Some("new"));
        app.toggle_session_order();
        assert_eq!(names(&app), ["old", "new"]);
        assert_eq!(app.selected_session_name(), Some("new"));
    }
    #[test]
    fn selection_follows_session_id_when_a_session_is_created() {
        // Fixed order, newest created first: a new session lands at index 0.
        let mut app = App::new(Preferences::default());
        app.set_snapshot(snapshot(vec![
            timed("old", 1.0, 50.0),
            timed("mid", 2.0, 30.0),
        ]));
        assert_eq!(names(&app), ["mid", "old"]);
        app.select_next();
        assert_eq!(app.selected_session_name(), Some("old"));
        assert_eq!(app.selected_id.as_deref(), Some("runtime-old"));
        app.set_snapshot(snapshot(vec![
            timed("old", 1.0, 50.0),
            timed("mid", 2.0, 30.0),
            timed("new", 3.0, 10.0),
        ]));
        assert_eq!(names(&app), ["new", "mid", "old"]);
        assert_eq!(app.selected, 2);
        assert_eq!(app.selected_session_name(), Some("old"));

        // An unmanaged row whose id changed keeps the highlight by name.
        let mut renamed = timed("old", 1.0, 50.0);
        renamed.id = "rmux:old-2".into();
        renamed.managed = false;
        app.set_snapshot(snapshot(vec![
            renamed,
            timed("mid", 2.0, 30.0),
            timed("new", 3.0, 10.0),
        ]));
        assert_eq!(app.selected_session_name(), Some("old"));

        // A row click records the id as well.
        app.select_index(0);
        assert_eq!(app.selected_id.as_deref(), Some("runtime-new"));
        app.set_snapshot(snapshot(vec![
            timed("old", 1.0, 50.0),
            timed("mid", 2.0, 30.0),
            timed("new", 3.0, 10.0),
            timed("newest", 4.0, 5.0),
        ]));
        assert_eq!(app.selected_session_name(), Some("new"));

        // A filter change moves to the first match and the next snapshot
        // keeps it there.
        app.query = "mid".into();
        app.reset_selection();
        app.set_snapshot(snapshot(vec![
            timed("old", 1.0, 51.0),
            timed("mid", 2.0, 30.0),
            timed("new", 3.0, 10.0),
            timed("newest", 4.0, 5.0),
        ]));
        assert_eq!(app.selected_session_name(), Some("mid"));
    }

    #[test]
    fn an_identical_snapshot_changes_nothing() {
        let mut app = App::new(Preferences::default());
        let first = snapshot(vec![timed("old", 1.0, 50.0), timed("new", 2.0, 30.0)]);
        assert!(app.set_snapshot(first.clone()));
        let counts = app.counts;
        assert_eq!(counts.working, 2);
        assert!(!app.set_snapshot(first));
        assert_eq!(app.counts, counts);
    }

    #[test]
    fn tabs_include_providers_right_of_library() {
        assert_eq!(
            View::TABS,
            [
                TopView::Sessions,
                TopView::Projects,
                TopView::Library,
                TopView::Providers
            ]
        );
        assert_eq!(View::Providers.top(), Some(TopView::Providers));
        assert_eq!(TopView::Providers.short_label(), "Prov");
        let mut app = App::new(Preferences::default());
        app.set_top_view(TopView::Providers);
        assert_eq!(app.view, View::Providers);
        assert_eq!(app.visible_len(), 0, "nothing before the first read");
        app.set_providers(crate::providers::fixtures::snapshot());
        assert!(app.visible_len() > 5);
        assert_eq!(app.current_key().as_deref(), Some("provider:claude:cc9"));
        app.query = "cc12".into();
        assert_eq!(app.visible_keys(), ["provider:claude:cc12"]);
    }
}
