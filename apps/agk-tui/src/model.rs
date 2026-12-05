use std::collections::HashMap;

use crate::{
    data::{
        AgentRecord, CapabilityRecord, ControlObject, OsPackage, PaneFacts, ProviderRecord,
        RegistrySnapshot, RuleRecord, RuntimeRecord, SkillRecord,
    },
    selection::{PreviewGrid, Selection},
    system_info::FooterSnapshot,
    theme::{
        CustomColors, Palette, Preferences, ResolvedPalette, SessionOrder, TerminalProfile, Theme,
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
    Settings,
}

impl View {
    #[cfg(test)]
    pub const ALL: [Self; 8] = [
        Self::Sessions,
        Self::Projects,
        Self::Agents,
        Self::Os,
        Self::Mcp,
        Self::Skills,
        Self::Rules,
        Self::Settings,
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
            Self::Settings => "Settings",
        }
    }

    /// The three views named in the header. Library stands for its five
    /// sections; `App::library_view` remembers the last one used.
    pub const TABS: [TopView; 3] = [TopView::Sessions, TopView::Projects, TopView::Library];

    /// The sections hosted by Library, in the order of its section row.
    pub const LIBRARY: [Self; 5] = [Self::Agents, Self::Os, Self::Mcp, Self::Skills, Self::Rules];

    pub const fn is_library(self) -> bool {
        matches!(
            self,
            Self::Agents | Self::Os | Self::Mcp | Self::Skills | Self::Rules
        )
    }

    /// The header tab this view belongs to; Settings has none.
    pub const fn top(self) -> Option<TopView> {
        match self {
            Self::Sessions => Some(TopView::Sessions),
            Self::Projects => Some(TopView::Projects),
            Self::Settings => None,
            _ => Some(TopView::Library),
        }
    }
}

/// The three views of the header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TopView {
    Sessions,
    Projects,
    Library,
}

impl TopView {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Projects => "Projects",
            Self::Library => "Library",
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

/// The rows of Settings › Sessions, in order. ↑↓ move between them; ⏎,
/// space and ←→ change the focused one.
pub const SESSIONS_ROWS: [&str; 3] = ["Live preview", "List order", "While typing"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsSection {
    Appearance,
    Providers,
    Sessions,
    Runtime,
    System,
    Help,
    About,
}

impl SettingsSection {
    pub const ALL: [Self; 7] = [
        Self::Appearance,
        Self::Providers,
        Self::Sessions,
        Self::Runtime,
        Self::System,
        Self::Help,
        Self::About,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Providers => "Providers",
            Self::Sessions => "Sessions",
            Self::Runtime => "Runtime",
            Self::System => "System",
            Self::Help => "Help",
            Self::About => "About",
        }
    }
}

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

/// The project a new session is being created in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionOrigin {
    pub project: String,
    pub cwd: String,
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
    NewKind {
        selected: usize,
    },
    NewName {
        kind: SessionKind,
        value: String,
    },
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
    ConfirmQuit,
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
        "interrupted" => (StateKind::Ended, "interrupted".to_owned()),
        "exited" => (StateKind::Ended, "ended".to_owned()),
        "failed" | "error" => (StateKind::Failed, "failed".to_owned()),
        "starting" | "closing" | "titling" => (StateKind::Pending, status.clone()),
        "" => (StateKind::Other, "unknown".to_owned()),
        _ => (StateKind::Other, status.clone()),
    };
    RowState { kind, word }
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
    pub preferences: Preferences,
    pub theme: Theme,
    pub committed_theme: Theme,
    pub settings_section: usize,
    pub provider_selected: usize,
    /// Focused row of Settings › Sessions: see `SESSIONS_ROWS`.
    pub sessions_row: usize,
    pub detail_scroll: u16,
    pub status: Option<String>,
    pub footer: FooterSnapshot,
    pub preview_width: u16,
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
    /// Set while the new-session dialog was opened from a project.
    pub session_origin: Option<SessionOrigin>,
    /// The last Library section used; `3` and the header open it.
    pub library_view: View,
    /// The view Settings returns to when it closes.
    pub view_before_settings: View,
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
    last_session: Option<String>,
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
            preferences,
            theme,
            committed_theme: theme,
            settings_section: 0,
            provider_selected: 0,
            sessions_row: 0,
            detail_scroll: 0,
            status: None,
            footer: FooterSnapshot::default(),
            preview_width: 0,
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
            session_origin: None,
            library_view: View::Agents,
            view_before_settings: View::Sessions,
            selected_id: None,
            list_offset: std::cell::Cell::new(0),
            key_sheet_max_scroll: std::cell::Cell::new(u16::MAX),
            cwd_branches: HashMap::new(),
            counts: Counts::default(),
            pending_marks: HashMap::new(),
            host_label,
            clock: None,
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

    /// The row state, with in-memory pending states taking precedence.
    pub fn row_state_of(&self, runtime: &RuntimeRecord) -> RowState {
        if let Some(mark) = self.pending_marks.get(&runtime.name) {
            return RowState {
                kind: StateKind::Pending,
                word: mark.word.to_owned(),
            };
        }
        row_state(runtime)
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

    /// Closes Settings and returns to the view it was opened from.
    pub fn close_settings(&mut self) {
        let back = self.view_before_settings;
        self.set_view(if back == View::Settings {
            View::Sessions
        } else {
            back
        });
    }

    pub fn set_view(&mut self, view: View) {
        if self.view == View::Sessions
            && let Some(id) = self.current_session().map(|item| item.id.clone())
        {
            self.last_session = Some(id);
        }
        if self.view == View::Settings && view != View::Settings {
            self.cancel_theme_preview();
        }
        if view == View::Settings && self.view != View::Settings {
            self.view_before_settings = self.view;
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
                .and_then(|id| self.snapshot.runtimes.iter().position(|item| item.id == id))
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
        }
    }

    fn current_top_index(&self) -> usize {
        let view = if self.view == View::Settings {
            self.view_before_settings
        } else {
            self.view
        };
        let top = view.top().unwrap_or(TopView::Sessions);
        View::TABS.iter().position(|tab| *tab == top).unwrap_or(0)
    }

    /// Next of the three header views, wrapping. From Settings it moves
    /// relative to the view Settings was opened from.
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
        let selected_id = (self.view == View::Sessions)
            .then(|| self.selected_id.clone())
            .flatten();
        self.snapshot = snapshot;
        self.counts = count_states(&self.snapshot.runtimes);
        self.provider_selected = self
            .provider_selected
            .min(self.snapshot.providers.len().saturating_sub(1));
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
            View::Settings => SettingsSection::ALL.len(),
        }
    }

    pub fn select_next(&mut self) {
        if self.view == View::Settings && self.focus == Focus::List {
            self.settings_section =
                (self.settings_section + 1).min(SettingsSection::ALL.len().saturating_sub(1));
            return;
        }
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
        if self.view == View::Settings && self.focus == Focus::List {
            self.settings_section = self.settings_section.saturating_sub(1);
            return;
        }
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
                .snapshot
                .agents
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
        self.snapshot
            .agents
            .iter()
            .find(|agent| {
                agent
                    .os
                    .iter()
                    .any(|reference| reference == &versioned || reference == &package.id)
            })
            .or_else(|| {
                self.snapshot.agents.iter().find(|agent| {
                    package
                        .agents
                        .iter()
                        .any(|owner| owner == &agent.id || owner.replace('_', "-") == agent.id)
                })
            })
            .or_else(|| {
                self.snapshot
                    .agents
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
        self.snapshot
            .os_packages
            .iter()
            .find(|package| format!("{}@{}", package.id, package.version) == *reference)
    }

    pub fn current_mcp(&self) -> Option<&CapabilityRecord> {
        self.filtered_mcp().nth(self.selected)
    }

    pub fn current_skill(&self) -> Option<&SkillRecord> {
        self.filtered_skills().nth(self.selected)
    }

    pub fn current_rule(&self) -> Option<&RuleRecord> {
        self.filtered_rules().nth(self.selected)
    }

    pub fn current_provider(&self) -> Option<&ProviderRecord> {
        self.snapshot.providers.get(self.provider_selected)
    }

    pub fn select_next_provider(&mut self) {
        self.provider_selected =
            (self.provider_selected + 1).min(self.snapshot.providers.len().saturating_sub(1));
    }

    pub fn select_previous_provider(&mut self) {
        self.provider_selected = self.provider_selected.saturating_sub(1);
    }

    pub fn filtered_sessions(&self) -> impl Iterator<Item = &RuntimeRecord> {
        self.snapshot.runtimes.iter().filter(|item| {
            matches_query(
                &self.query,
                &[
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
        })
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
        self.snapshot.agents.iter().filter(|item| {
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
        self.snapshot.os_packages.iter().filter(|item| {
            matches_query(
                &self.query,
                &[&item.id, &item.name, &item.version, &item.description],
            )
        })
    }

    pub fn filtered_mcp(&self) -> impl Iterator<Item = &CapabilityRecord> {
        self.snapshot.mcp_servers.iter().filter(|item| {
            let sources = item.sources.join(" ");
            matches_query(
                &self.query,
                &[&item.name, &sources, &item.transport, &item.status],
            )
        })
    }

    pub fn filtered_skills(&self) -> impl Iterator<Item = &SkillRecord> {
        self.snapshot
            .skills
            .iter()
            .filter(|item| matches_query(&self.query, &[&item.name, &item.source, &item.status]))
    }

    pub fn filtered_rules(&self) -> impl Iterator<Item = &RuleRecord> {
        self.snapshot.rules.iter().filter(|item| {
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
            _ => None,
        }
    }

    fn visible_keys(&self) -> Vec<String> {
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
            _ => Vec::new(),
        }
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

    pub fn settings_section(&self) -> SettingsSection {
        SettingsSection::ALL[self.settings_section.min(SettingsSection::ALL.len() - 1)]
    }

    /// Previews the next row of the Appearance picker, wrapping.
    pub fn preview_next_theme(&mut self) {
        self.step_picker_theme(true);
    }
    pub fn preview_previous_theme(&mut self) {
        self.step_picker_theme(false);
    }

    fn step_picker_theme(&mut self, forwards: bool) {
        let themes = self.picker_themes();
        let len = themes.len();
        let index = themes.iter().position(|theme| *theme == self.theme);
        let next = match (index, forwards) {
            (Some(index), true) => (index + 1) % len,
            (Some(index), false) => (index + len - 1) % len,
            (None, true) => 0,
            (None, false) => len - 1,
        };
        self.theme = themes[next];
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

    pub fn cancel_theme_preview(&mut self) {
        self.theme = self.committed_theme;
    }

    /// The selected project, when a new session should start inside it.
    pub fn project_origin(&self) -> Option<SessionOrigin> {
        if self.view != View::Projects {
            return None;
        }
        let object = self
            .current_object()
            .filter(|object| object.kind.eq_ignore_ascii_case("project"))?;
        Some(SessionOrigin {
            project: object.slug.clone(),
            cwd: object.path.clone().filter(|path| !path.is_empty())?,
        })
    }

    /// A free session name derived from the project being opened.
    pub fn suggested_session_name(&self) -> String {
        let Some(origin) = &self.session_origin else {
            return String::new();
        };
        let mut base = String::new();
        for character in origin.project.chars() {
            if character.is_ascii_alphanumeric() {
                base.push(character.to_ascii_lowercase());
            } else if !base.is_empty() && !base.ends_with('-') {
                base.push('-');
            }
        }
        let base = base.trim_end_matches('-');
        if base.len() < 3 {
            return String::new();
        }
        let base = &base[..base.len().min(70)];
        let taken = |name: &str| self.snapshot.runtimes.iter().any(|item| item.name == name);
        if !taken(base) {
            return base.to_owned();
        }
        (2..100)
            .map(|index| format!("{base}-{index}"))
            .find(|name| !taken(name))
            .unwrap_or_default()
    }

    /// Selects the visible list row `index` (clamped), as a click does.
    pub fn select_index(&mut self, index: usize) {
        if self.view == View::Settings {
            self.settings_section = index.min(SettingsSection::ALL.len() - 1);
            return;
        }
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
        if self.view == View::Settings {
            self.cancel_theme_preview();
        }
        self.view = View::Sessions;
        self.focus = Focus::List;
        self.expanded = false;
        if let Some(index) = self
            .snapshot
            .runtimes
            .iter()
            .position(|item| item.name == name)
        {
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

fn count_states(runtimes: &[RuntimeRecord]) -> Counts {
    let mut counts = Counts::default();
    for runtime in runtimes {
        match row_state(runtime).kind {
            StateKind::NeedsYou => counts.needs_you += 1,
            StateKind::Working => counts.working += 1,
            StateKind::Idle => counts.idle += 1,
            _ => {}
        }
    }
    counts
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

fn matches_query(query: &str, values: &[&str]) -> bool {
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
        app.set_view(View::Settings);
        let original = app.theme;
        app.preview_next_theme();
        assert_ne!(app.theme, original);
        app.cancel_theme_preview();
        assert_eq!(app.theme, original);
        app.preview_next_theme();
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
        app.set_snapshot(RegistrySnapshot {
            agents: vec![
                agent("master-os-builder", &[]),
                agent("mission-specialist", &["mission-os@2.1.0"]),
            ],
            os_packages: vec![os_package("mission-os", "2.1.0")],
            ..RegistrySnapshot::default()
        });
        app.set_view(View::Os);

        let owner = app.current_os_agent().expect("OS owner");
        assert_eq!(owner.id, "mission-specialist");
        assert_eq!(owner.profile.as_deref(), Some("mission-os"));
    }
}

#[cfg(test)]
mod session_order_tests {
    use super::*;
    use crate::data::RuntimeRecord;

    fn timed(name: &str, created_at: f64, last_activity: f64) -> RuntimeRecord {
        RuntimeRecord {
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
}
