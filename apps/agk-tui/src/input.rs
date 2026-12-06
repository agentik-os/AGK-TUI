use std::rc::Rc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    data::Source,
    keymap::{self, Cmd},
    model::{
        App, DataSource, Focus, Jump, LauncherField, LauncherState, Overlay, SessionKind,
        SessionTarget, SettingsRow, SettingsState, StateKind, View, matches_query,
        next_needing_you,
    },
    providers::{self, ProviderAction, ProviderCommand, ProviderGroup},
    theme::{CustomColors, RgbColor, Theme},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    None,
    Quit,
    Reload,
    Refresh,
    PersistPreferences,
    EnterTerminal,
    InstallProvider {
        id: String,
    },
    OpenAgent {
        id: String,
        session: String,
    },
    ResumeConversation {
        target: SessionTarget,
    },
    CreateSession {
        kind: SessionKind,
        name: String,
        /// Absolute folder, always passed as `--cwd`.
        folder: String,
        project: Option<String>,
        /// Sent once when the pane is ready (§3.6).
        prompt: Option<String>,
    },
    RenameSession {
        target: SessionTarget,
        name: String,
    },
    /// Set (or clear, when empty) the display title; the RMUX id is kept.
    SetTitle {
        target: SessionTarget,
        title: String,
    },
    /// Ask `agk autotitle` for a fresh title from what the session is doing.
    AutoTitle {
        target: SessionTarget,
    },
    CloseSession {
        target: SessionTarget,
    },
    /// `agk restore` for an archived session, then open it.
    RestoreSession {
        target: SessionTarget,
    },
    /// Copy text to the clipboard (native or OSC 52).
    Copy {
        text: String,
    },
    /// Open a T3 thread in T3. The link is built inside the job, from the
    /// thread id; it is never stored or shown (STEP4-SPEC §6.3).
    OpenExternal {
        name: String,
        thread_id: String,
    },
    /// A delegated provider command in a visible session (STEP4-SPEC §7.4):
    /// claude-add-account on AGK, `codex login`/`logout`.
    ProviderSession {
        command: ProviderCommand,
    },
    /// A delegated provider command without a session (open LLM Usage; the
    /// switch then the sync, once LLM Usage has `--switch-claude`).
    ProviderRun {
        command: ProviderCommand,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaletteCommand {
    Open(View),
    OpenLibrary,
    /// Settings scrolled to Health.
    Health,
    Keys,
    Title,
    AutoTitle,
    RenameId,
    Close,
    OpenSession,
    NewSession,
    TogglePreview,
    HideList,
    ListOrder,
    Theme(Theme),
    ColorDepth,
    Refresh,
    Reload,
    Quit,
    /// A session by runtime id.
    Session(String),
    /// A project by object id.
    Project(String),
    /// A Library row: its section and `current_key`.
    Library(View, String),
    Setting(SettingsRow),
    Archive,
    RestoreArchived,
    CopyText(String),
    LaunchWith(SessionKind),
    /// Providers: an account row by id (opens its action sheet).
    ProviderRow(String),
    AddClaudeAccount,
    OpenLlmUsage,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaletteItem {
    /// The group label drawn above the first row of a group.
    pub group: String,
    pub label: String,
    /// Right column: the key of an action, or faint facts for a result.
    pub hint: String,
    /// `None` for a note row that cannot be selected.
    pub command: Option<PaletteCommand>,
}

impl PaletteItem {
    pub const fn selectable(&self) -> bool {
        self.command.is_some()
    }
}

fn item(
    group: &str,
    label: impl Into<String>,
    cmd: Option<Cmd>,
    command: PaletteCommand,
) -> PaletteItem {
    PaletteItem {
        group: group.to_owned(),
        label: label.into(),
        hint: cmd.and_then(keymap::key_for).unwrap_or("").to_owned(),
        command: Some(command),
    }
}

fn note(group: &str, label: impl Into<String>) -> PaletteItem {
    PaletteItem {
        group: group.to_owned(),
        label: label.into(),
        hint: String::new(),
        command: None,
    }
}

/// Results shown per searched group before a "more" row.
const PALETTE_GROUP_LIMIT: usize = 6;

/// Palette rows for `query`, cached per query, view, selection and data
/// generation, because the renderer and the mouse ask on every event.
pub fn palette_items(app: &App, query: &str) -> Rc<Vec<PaletteItem>> {
    let key = format!(
        "{query}\u{0}{:?}\u{0}{}\u{0}{}\u{0}{:?}\u{0}{:?}\u{0}{}",
        app.view, app.selected, app.generation, app.theme, app.preferences, app.library_loading
    );
    if let Some((cached, items)) = app.palette_cache.borrow().as_ref()
        && *cached == key
    {
        return Rc::clone(items);
    }
    let items = Rc::new(build_palette_items(app, query));
    *app.palette_cache.borrow_mut() = Some((key, Rc::clone(&items)));
    items
}

/// Keeps the palette selection on the same item when its rows are rebuilt
/// under an unchanged query (a refresh adds, drops or moves a session), and
/// clamps it when the list gets shorter. Called before each draw and key.
pub fn settle_palette(app: &mut App) {
    let Overlay::Palette { query, selected } = &app.overlay else {
        app.palette_settled = None;
        return;
    };
    let items = palette_items(app, query);
    let selectable = palette_selectable(&items);
    let mut index = *selected;
    if let Some((old_query, old_index, old_items)) = &app.palette_settled
        && old_query == query
        && *old_index == index
        && !Rc::ptr_eq(old_items, &items)
    {
        let picked = palette_selectable(old_items)
            .get(index)
            .and_then(|item| item.command.clone());
        if let Some(found) = picked.and_then(|command| {
            selectable
                .iter()
                .position(|item| item.command.as_ref() == Some(&command))
        }) {
            index = found;
        }
    }
    index = index.min(selectable.len().saturating_sub(1));
    let query = query.clone();
    if let Overlay::Palette { selected, .. } = &mut app.overlay {
        *selected = index;
    }
    app.palette_settled = Some((query, index, items));
}

/// The selectable rows only; `selected` indexes this list.
pub fn palette_selectable(items: &[PaletteItem]) -> Vec<&PaletteItem> {
    items.iter().filter(|item| item.selectable()).collect()
}

/// The action groups: This session, This archived session, Create, Go to,
/// View, System.
fn palette_actions(app: &App) -> Vec<PaletteItem> {
    let mut items = Vec::new();
    if app.view == View::Sessions
        && let Some(runtime) = app.current_session()
        && !App::is_placeholder(runtime)
    {
        let group = format!("This session · {}", runtime.display_name());
        items.extend([
            item(
                &group,
                "Set title…",
                Some(Cmd::Title),
                PaletteCommand::Title,
            ),
            item(
                &group,
                "Auto-title with the local model",
                Some(Cmd::AutoTitle),
                PaletteCommand::AutoTitle,
            ),
            item(
                &group,
                "Rename session id…",
                Some(Cmd::RenameId),
                PaletteCommand::RenameId,
            ),
            item(
                &group,
                "Close and archive…",
                Some(Cmd::Close),
                PaletteCommand::Close,
            ),
            item(
                &group,
                "Copy session id",
                None,
                PaletteCommand::CopyText(runtime.rmux_session.clone()),
            ),
            item(
                &group,
                if runtime.resumable() {
                    "Resume"
                } else {
                    "Open and type"
                },
                Some(Cmd::Open),
                PaletteCommand::OpenSession,
            ),
        ]);
    }
    if app.view == View::Archive
        && let Some(runtime) = app.current_archived()
    {
        let group = format!("This archived session · {}", runtime.display_name());
        let mut resume = item(&group, "Resume", None, PaletteCommand::RestoreArchived);
        resume.hint = "⏎".to_owned();
        items.extend([
            resume,
            item(
                &group,
                "Copy session id",
                None,
                PaletteCommand::CopyText(runtime.rmux_session.clone()),
            ),
        ]);
    }
    let project = (app.view == View::Projects)
        .then(|| app.current_object())
        .flatten()
        .filter(|object| object.kind.eq_ignore_ascii_case("project"));
    let create = match project {
        Some(object) => format!("New session in {}…", object.slug),
        None => "New session…".to_owned(),
    };
    items.push(item(
        "Create",
        create,
        Some(Cmd::New),
        PaletteCommand::NewSession,
    ));
    if let Some(kind) = app
        .preferences
        .last_agent
        .as_deref()
        .and_then(SessionKind::from_pref_key)
    {
        let launcher = app.new_launcher();
        let folder = launcher
            .chosen_folder(&app.home)
            .map(|folder| {
                std::path::Path::new(&folder.path).file_name().map_or_else(
                    || folder.label.clone(),
                    |name| name.to_string_lossy().into(),
                )
            })
            .unwrap_or_else(|| "~".to_owned());
        items.push(item(
            "Create",
            format!("New {} session in {folder}", kind.label()),
            None,
            PaletteCommand::LaunchWith(kind),
        ));
    }
    items.extend([
        item(
            "Go to",
            "Sessions",
            Some(Cmd::ViewSessions),
            PaletteCommand::Open(View::Sessions),
        ),
        item(
            "Go to",
            "Projects",
            Some(Cmd::ViewProjects),
            PaletteCommand::Open(View::Projects),
        ),
        item(
            "Go to",
            "Library",
            Some(Cmd::ViewLibrary),
            PaletteCommand::OpenLibrary,
        ),
        item(
            "Go to",
            "Providers",
            Some(Cmd::ViewProviders),
            PaletteCommand::Open(View::Providers),
        ),
    ]);
    // The Providers actions show in Providers, and for any query.
    if app.view == View::Providers {
        items.extend(provider_palette_actions());
    }
    if app.snapshot.archived_count > 0 {
        items.push(item(
            "Go to",
            match app.snapshot.archived_count {
                1 => "Archive · 1 session".to_owned(),
                count => format!("Archive · {count} sessions"),
            },
            Some(Cmd::Archive),
            PaletteCommand::Archive,
        ));
    }
    items.extend([
        item(
            "Go to",
            "Settings",
            Some(Cmd::Settings),
            PaletteCommand::Setting(SettingsRow::Theme),
        ),
        item("Go to", "Health", Some(Cmd::Health), PaletteCommand::Health),
        item("Go to", "Keys", Some(Cmd::Keys), PaletteCommand::Keys),
        item(
            "View",
            "Toggle preview",
            Some(Cmd::TogglePreview),
            PaletteCommand::TogglePreview,
        ),
        item(
            "View",
            "Hide list while typing",
            Some(Cmd::HideList),
            PaletteCommand::HideList,
        ),
        item(
            "View",
            format!(
                "List order: {}",
                match app.preferences.session_order.toggled() {
                    crate::theme::SessionOrder::Created => "fixed",
                    crate::theme::SessionOrder::Activity => "by activity",
                }
            ),
            None,
            PaletteCommand::ListOrder,
        ),
        item(
            "System",
            format!("Colour depth: {}", app.preferences.color_mode.name()),
            Some(Cmd::ColorDepth),
            PaletteCommand::ColorDepth,
        ),
        item(
            "System",
            "Rescan",
            Some(Cmd::Rescan),
            PaletteCommand::Refresh,
        ),
        item(
            "System",
            "Reload AGK",
            Some(Cmd::Reload),
            PaletteCommand::Reload,
        ),
        item("System", "Quit AGK", Some(Cmd::Quit), PaletteCommand::Quit),
    ]);
    items
}

fn provider_palette_actions() -> [PaletteItem; 2] {
    [
        item(
            "Providers",
            "Add Claude account…",
            None,
            PaletteCommand::AddClaudeAccount,
        ),
        item(
            "Providers",
            "Open LLM Usage",
            None,
            PaletteCommand::OpenLlmUsage,
        ),
    ]
}

/// Every palette row for `query`. Built from memory only; nothing is read.
fn build_palette_items(app: &App, query: &str) -> Vec<PaletteItem> {
    let terms = query
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    if terms.is_empty() {
        let mut items = Vec::new();
        // Sessions that need you, the longest wait first (§4.3). Built from
        // the classifier, so local seen and input marks apply.
        let now = app.now();
        let mut waiting = app
            .snapshot
            .runtimes
            .iter()
            .filter_map(|runtime| {
                let state = app.row_state_of(runtime);
                (state.kind == StateKind::NeedsYou).then_some((runtime, state))
            })
            .collect::<Vec<_>>();
        let since = |runtime: &crate::data::RuntimeRecord| {
            runtime
                .signal
                .as_ref()
                .map_or(runtime.last_activity, |signal| signal.at)
        };
        waiting.sort_by(|left, right| since(left.0).total_cmp(&since(right.0)));
        for (runtime, state) in waiting {
            items.push(PaletteItem {
                group: "Needs you".to_owned(),
                label: format!(
                    "{} {} · {}",
                    state.glyph(),
                    runtime.display_name(),
                    state.word
                ),
                hint: crate::ui::age(now, since(runtime)),
                command: Some(PaletteCommand::Session(runtime.id.clone())),
            });
        }
        items.extend(palette_actions(app));
        return items;
    }
    let first = terms[0].as_str();
    let matches = |values: &[&str]| matches_query(query, values);
    // Within a group, rows whose label starts with the first term come first.
    let lead = |rows: &mut Vec<PaletteItem>| {
        rows.sort_by_key(|row| {
            let label = row
                .label
                .trim_start_matches(|character: char| !character.is_alphanumeric())
                .to_ascii_lowercase();
            !label.starts_with(first)
        });
    };
    let cap = |group: &str, mut rows: Vec<PaletteItem>, out: &mut Vec<PaletteItem>| {
        lead(&mut rows);
        let more = rows.len().saturating_sub(PALETTE_GROUP_LIMIT);
        rows.truncate(PALETTE_GROUP_LIMIT);
        out.extend(rows);
        if more > 0 {
            out.push(note(group, format!("{more} more · type more to narrow")));
        }
    };
    let mut items = Vec::new();
    let now = app.now();

    let sessions = app
        .launching
        .iter()
        .chain(app.snapshot.runtimes.iter())
        .filter(|runtime| {
            matches(&[
                &crate::identity::identity_terms(runtime),
                runtime.display_name(),
                &runtime.name,
                &runtime.kind,
                runtime.project.as_deref().unwrap_or(""),
                runtime.client.as_deref().unwrap_or(""),
                &runtime.cwd,
            ])
        })
        .map(|runtime| {
            let state = app.row_state_of(runtime);
            PaletteItem {
                group: "Sessions".to_owned(),
                label: format!("{} {}", state.glyph(), runtime.display_name()),
                hint: format!(
                    "{}{} · {}   {}",
                    crate::identity::provider_tag(runtime),
                    crate::identity::source_word(runtime)
                        .map(|source| format!(" {source}"))
                        .unwrap_or_default(),
                    state.word,
                    crate::ui::age(now, runtime.last_activity)
                ),
                command: Some(PaletteCommand::Session(runtime.id.clone())),
            }
        })
        .collect::<Vec<_>>();
    cap("Sessions", sessions, &mut items);

    // Provider accounts by short key (never the full address).
    let accounts = app
        .providers
        .iter()
        .flat_map(|snapshot| snapshot.accounts.iter())
        .filter(|row| matches(&[&row.short, row.state.short_word(), "provider account"]))
        .map(|row| PaletteItem {
            group: "Providers".to_owned(),
            label: format!("{} · {}", row.short, row.state.short_word()),
            hint: row.owner.word(),
            command: Some(PaletteCommand::ProviderRow(row.id.clone())),
        })
        .collect::<Vec<_>>();
    cap("Providers", accounts, &mut items);

    let mut actions = palette_actions(app);
    if app.view != View::Providers {
        actions.extend(provider_palette_actions());
    }
    actions.retain(|item| {
        // The group names the session, so it is left out of the match.
        let haystack = format!("{} {}", item.label, item.hint).to_ascii_lowercase();
        terms.iter().all(|term| haystack.contains(term))
    });
    items.extend(actions);

    let projects = app
        .snapshot
        .objects
        .iter()
        .filter(|object| {
            matches(&[
                &object.name,
                &object.slug,
                object.path.as_deref().unwrap_or(""),
            ])
        })
        .map(|object| {
            let live = app
                .snapshot
                .runtimes
                .iter()
                .filter(|runtime| {
                    runtime.live
                        && (runtime.project.as_deref() == Some(object.slug.as_str())
                            || object.path.as_deref() == Some(runtime.cwd.as_str()))
                })
                .count();
            PaletteItem {
                group: "Projects".to_owned(),
                label: format!("▫ {}", object.name),
                hint: format!("{} · {live} live", object.kind.to_ascii_lowercase()),
                command: Some(PaletteCommand::Project(object.id.clone())),
            }
        })
        .collect::<Vec<_>>();
    cap("Projects", projects, &mut items);

    if app.library.is_none() {
        items.push(note("Library", "Reading the library…"));
    } else {
        let mut library = Vec::new();
        let mut push = |view: View, section: &str, name: &str, key: String| {
            library.push(PaletteItem {
                group: "Library".to_owned(),
                label: name.to_owned(),
                hint: section.to_owned(),
                command: Some(PaletteCommand::Library(view, key)),
            });
        };
        for agent in app.agents() {
            if matches(&[&agent.name, &agent.id, "agent"]) {
                push(
                    View::Agents,
                    "agent",
                    &agent.name,
                    format!("agent:{}", agent.id),
                );
            }
        }
        for package in app.os_packages() {
            if matches(&[&package.name, &package.id, "os"]) {
                push(
                    View::Os,
                    "OS",
                    &package.name,
                    format!("os:{}@{}", package.id, package.version),
                );
            }
        }
        for server in app.mcp_servers() {
            if matches(&[&server.name, "mcp"]) {
                push(
                    View::Mcp,
                    "MCP",
                    &server.name,
                    format!("mcp:{}", server.name),
                );
            }
        }
        for skill in app.skills() {
            if matches(&[&skill.name, "skill"]) {
                push(
                    View::Skills,
                    "skill",
                    &skill.name,
                    format!("skill:{}", skill.name),
                );
            }
        }
        for rule in app.rules() {
            if matches(&[&rule.title, &rule.id, "rule"]) {
                push(
                    View::Rules,
                    "rule",
                    &rule.title,
                    format!("rule:{}", rule.id),
                );
            }
        }
        cap("Library", library, &mut items);
    }

    let probe = SettingsState {
        row: SettingsRow::Theme,
        agent: settings_agent(app),
        scroll: 0,
        original: app.preferences.clone(),
    };
    for row in SettingsRow::ALL {
        let choices = app.settings_choices(row);
        let current = choices
            .get(app.settings_value(&probe, row))
            .cloned()
            .unwrap_or_default();
        let label = format!("{} › {}: {current}", row.group(), row.label());
        let mut haystack = vec![row.label(), row.group(), "settings"];
        haystack.extend(choices.iter().map(String::as_str));
        if matches(&haystack) {
            items.push(PaletteItem {
                group: "Settings".to_owned(),
                label,
                hint: String::new(),
                command: Some(PaletteCommand::Setting(row)),
            });
        }
    }
    for theme in Theme::ALL {
        if matches(&[theme.name(), theme.slug(), "theme"]) {
            items.push(item(
                "Themes",
                format!("Theme: {}", theme.name()),
                None,
                PaletteCommand::Theme(theme),
            ));
        }
    }
    items
}

/// The Agents chip starts on the last agent used.
fn settings_agent(app: &App) -> usize {
    app.preferences
        .last_agent
        .as_deref()
        .and_then(SessionKind::from_pref_key)
        .map_or(SessionKind::Claude.index(), SessionKind::index)
}

#[cfg(test)]
fn handle_key(app: &mut App, key: KeyEvent, detail_available: bool) -> Action {
    handle_key_for_layout(app, key, detail_available, false)
}

pub fn handle_key_for_layout(
    app: &mut App,
    key: KeyEvent,
    detail_available: bool,
    compact: bool,
) -> Action {
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('r') {
        app.status = Some("Reloading AGK…".into());
        return Action::Reload;
    }

    if app.overlay.is_open() {
        return handle_overlay_key(app, key, compact);
    }

    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('p') {
        app.overlay = Overlay::Palette {
            query: String::new(),
            selected: 0,
        };
        return Action::None;
    }
    let plain = !key.modifiers.intersects(
        KeyModifiers::CONTROL
            | KeyModifiers::ALT
            | KeyModifiers::SUPER
            | KeyModifiers::HYPER
            | KeyModifiers::META,
    );
    if !plain {
        return Action::None;
    }
    let archive = app.view == View::Archive;

    match key.code {
        KeyCode::Char('q') => {
            // A stray `q` typed toward a provider must not drop the user out
            // of AGK; a second `q` (or Enter) confirms.
            app.overlay = Overlay::ConfirmQuit;
            Action::None
        }
        // Digits only switch views; `n` opens the launcher.
        KeyCode::Char('1') => set_view(app, View::Sessions),
        KeyCode::Char('2') => set_view(app, View::Projects),
        KeyCode::Char('3') => {
            app.open_library();
            Action::None
        }
        KeyCode::Char('4') => set_view(app, View::Os),
        KeyCode::Char('5') => set_view(app, View::Mcp),
        KeyCode::Char('6') => set_view(app, View::Skills),
        KeyCode::Char('7') => set_view(app, View::Rules),
        KeyCode::Char('8' | ',') => open_settings(app, SettingsRow::Theme, false),
        KeyCode::Char('p') => set_view(app, View::Providers),
        KeyCode::Char('s') => open_settings(app, SettingsRow::Agents, true),
        KeyCode::Char('?') => {
            app.overlay = Overlay::KeySheet { scroll: 0 };
            Action::None
        }
        KeyCode::Char('/') => {
            app.overlay = Overlay::Search {
                value: app.query.clone(),
                original: app.query.clone(),
            };
            Action::None
        }
        KeyCode::Char(' ') => jump_to_needs_you(app),
        KeyCode::Char('A') if app.view == View::Sessions => set_view(app, View::Archive),
        KeyCode::Char('A') if archive => set_view(app, View::Sessions),
        KeyCode::Char('x') if archive => {
            app.status = Some("Already archived".into());
            Action::None
        }
        KeyCode::Char('r' | 'a' | 'R') if archive => {
            app.status = Some("Restore the session first (⏎)".into());
            Action::None
        }
        KeyCode::Char('y') if archive || app.view.is_library() => copy_selected_name(app),
        KeyCode::Char('y') if app.view == View::Providers => {
            provider_act(app, |row, _| Ok(ProviderAction::Copy(row.short.clone())))
        }
        KeyCode::Char('a') if app.view == View::Providers => add_provider_account(app),
        KeyCode::Char('c') if app.view == View::Providers => {
            provider_act(app, |row, _| providers::reconnect(row))
        }
        KeyCode::Char('d') if app.view == View::Providers => {
            provider_act(app, |row, _| providers::disconnect(row))
        }
        KeyCode::Char('u') if app.view == View::Providers => {
            provider_act(app, providers::use_on_oled)
        }
        KeyCode::Enter if app.view == View::Providers => open_provider_sheet(app),
        KeyCode::F(5) if app.view == View::Providers => {
            app.providers_forced = true;
            app.status = Some("Reading providers…".into());
            Action::Refresh
        }
        KeyCode::Char('n') if app.view == View::Os && app.os_conversations.is_some() => {
            let context = app
                .os_conversations
                .as_ref()
                .expect("OS conversation context")
                .clone();
            app.overlay = Overlay::NewAgentConversation {
                agent_id: context.agent_id,
                runtime_prefix: context.runtime_prefix,
                value: String::new(),
            };
            Action::None
        }
        KeyCode::Char('n') if app.view == View::Agents && app.agent_conversations.is_some() => {
            let context = app
                .agent_conversations
                .as_ref()
                .expect("agent conversation context")
                .clone();
            app.overlay = Overlay::NewAgentConversation {
                agent_id: context.agent_id,
                runtime_prefix: context.runtime_prefix,
                value: String::new(),
            };
            Action::None
        }
        KeyCode::Char('n') => open_launcher(app),
        KeyCode::Char('x') if app.view == View::Os && app.os_conversations.is_some() => {
            close_conversation_target(app, app.current_os_conversation_target())
        }
        KeyCode::Char('x') if app.view == View::Agents && app.agent_conversations.is_some() => {
            close_conversation_target(app, app.current_agent_conversation_target())
        }
        KeyCode::Char('x') if app.view == View::Sessions => close_selected_session(app),
        KeyCode::Char('r') if app.view == View::Sessions => title_selected_session(app),
        KeyCode::Char('R') if app.view == View::Sessions => rename_selected_session(app),
        KeyCode::Char('a') if app.view == View::Sessions => auto_title_selected_session(app),
        KeyCode::Char('r') => {
            app.status = Some("r sets a session title · F5 rescans".into());
            Action::None
        }
        KeyCode::F(5) => Action::Refresh,
        KeyCode::Char('z') if app.view == View::Sessions => toggle_hide_list(app),
        KeyCode::Tab if app.view.is_library() => {
            app.cycle_library_section(true);
            Action::None
        }
        KeyCode::Tab if app.view == View::Providers => {
            app.cycle_provider_group(true);
            Action::None
        }
        KeyCode::BackTab if app.view == View::Providers => {
            app.cycle_provider_group(false);
            Action::None
        }
        KeyCode::BackTab if app.view.is_library() => {
            app.cycle_library_section(false);
            Action::None
        }
        KeyCode::Tab => {
            app.tab(detail_available);
            Action::None
        }
        KeyCode::BackTab => {
            app.back_tab(detail_available);
            Action::None
        }
        KeyCode::Left => {
            app.previous_view();
            Action::None
        }
        KeyCode::Right => {
            app.next_view();
            Action::None
        }
        KeyCode::Up | KeyCode::Char('k') if app.focus == Focus::List => {
            app.select_previous();
            Action::None
        }
        KeyCode::Down | KeyCode::Char('j') if app.focus == Focus::List => {
            app.select_next();
            Action::None
        }
        KeyCode::PageUp if archive && app.focus == Focus::List => {
            app.select_index(app.selected.saturating_sub(8));
            Action::None
        }
        KeyCode::PageDown if archive && app.focus == Focus::List => {
            app.select_index(app.selected + 8);
            Action::None
        }
        KeyCode::Up | KeyCode::Char('k') if app.focus == Focus::Detail => {
            if app.view == View::Sessions {
                app.scroll_preview_up(1);
            } else {
                app.detail_scroll = app.detail_scroll.saturating_sub(1);
            }
            Action::None
        }
        KeyCode::Down | KeyCode::Char('j') if app.focus == Focus::Detail => {
            if app.view == View::Sessions {
                app.scroll_preview_down(1);
            } else {
                app.detail_scroll = app.detail_scroll.saturating_add(1);
            }
            Action::None
        }
        // In the Library the list keeps the focus; these keys reach the
        // detail without leaving it.
        KeyCode::PageUp if app.focus == Focus::Detail || app.view.is_library() => {
            if app.view == View::Sessions {
                app.scroll_preview_up(app.preview_height.max(8));
            } else {
                app.detail_scroll = app.detail_scroll.saturating_sub(8);
            }
            Action::None
        }
        KeyCode::PageDown if app.focus == Focus::Detail || app.view.is_library() => {
            if app.view == View::Sessions {
                app.scroll_preview_down(app.preview_height.max(8));
            } else {
                app.detail_scroll = app.detail_scroll.saturating_add(8);
            }
            Action::None
        }
        KeyCode::Home if app.focus == Focus::Detail || app.view.is_library() => {
            if app.view == View::Sessions {
                app.scroll_preview_home();
            } else {
                app.detail_scroll = 0;
            }
            Action::None
        }
        KeyCode::End if app.view == View::Sessions && app.focus == Focus::Detail => {
            app.scroll_preview_live();
            Action::None
        }
        KeyCode::Char('g') if app.view == View::Sessions && app.focus == Focus::Detail => {
            app.scroll_preview_home();
            Action::None
        }
        KeyCode::Char('G') if app.view == View::Sessions && app.focus == Focus::Detail => {
            app.scroll_preview_live();
            Action::None
        }
        KeyCode::Char('v') if app.view == View::Sessions => toggle_preview(app),
        KeyCode::Enter if archive => restore_selected(app),
        KeyCode::Enter if app.view == View::Sessions => {
            open_conversation_target(app, app.current_session().map(SessionTarget::from))
        }
        KeyCode::Enter if app.view == View::Projects => open_project_session(app),
        KeyCode::Enter if app.view == View::Agents => {
            if app.agent_conversations.is_none() {
                if app.enter_agent_conversations() {
                    app.status = Some(
                        "Agent conversations · Enter resumes · n creates · Esc returns".into(),
                    );
                } else {
                    app.status = Some("No agent selected".into());
                }
                Action::None
            } else {
                open_conversation_target(app, app.current_agent_conversation_target())
            }
        }
        KeyCode::Enter if app.view == View::Os => {
            if app.os_conversations.is_none() {
                if app.enter_os_conversations() {
                    app.status =
                        Some("OS conversations · Enter open · n new · x delete · Esc back".into());
                } else {
                    app.status = Some("No responsible catalog agent is assigned".into());
                }
                Action::None
            } else if let Some(runtime) = app.current_os_conversation() {
                open_conversation_target(app, Some(SessionTarget::from(runtime)))
            } else {
                app.status = Some("No conversation yet · press n to create one".into());
                Action::None
            }
        }
        KeyCode::Enter => {
            app.focus = Focus::Detail;
            Action::None
        }
        // The Esc chain: the overlay (handled above), then the filter, then
        // the Archive or a conversation list, then the list focus. It never
        // quits.
        KeyCode::Esc => {
            if app.expanded {
                app.expanded = false;
            } else if !app.query.is_empty() {
                app.query.clear();
                app.reset_selection();
            } else if archive {
                app.set_view(View::Sessions);
            } else if app.view == View::Os && app.os_conversations.is_some() {
                app.leave_os_conversations();
                app.status = Some("Returned to OS registry".into());
            } else if app.view == View::Agents && app.agent_conversations.is_some() {
                app.leave_agent_conversations();
                app.status = Some("Returned to agent registry".into());
            } else {
                app.focus = Focus::List;
            }
            Action::None
        }
        _ => Action::None,
    }
}

/// `⏎` on a project: the newest live session there, in Sessions.
fn open_project_session(app: &mut App) -> Action {
    let Some(object) = app.current_object().cloned() else {
        app.focus = Focus::Detail;
        return Action::None;
    };
    let session = app
        .snapshot
        .runtimes
        .iter()
        .filter(|runtime| {
            runtime.live
                && (object.path.as_deref() == Some(runtime.cwd.as_str())
                    || runtime.project.as_deref() == Some(object.slug.as_str()))
        })
        .max_by(|left, right| left.last_activity.total_cmp(&right.last_activity))
        .map(|runtime| runtime.name.clone());
    match session {
        Some(name) => {
            app.select_session_by_name(&name);
            Action::None
        }
        None => {
            app.status = Some(format!("No live session in {} · n starts one", object.name));
            app.focus = Focus::Detail;
            Action::None
        }
    }
}

/// `y`: the selected name, as §4.5 lists it.
fn copy_selected_name(app: &mut App) -> Action {
    let text = match app.view {
        View::Archive => app.current_archived().map(|item| item.rmux_session.clone()),
        View::Agents if app.agent_conversations.is_some() => app
            .current_agent_conversation()
            .map(|item| item.rmux_session.clone()),
        View::Agents => app.current_agent().map(|item| item.id.clone()),
        View::Os if app.os_conversations.is_some() => app
            .current_os_conversation()
            .map(|item| item.rmux_session.clone()),
        View::Os => app
            .current_os()
            .map(|item| format!("{}@{}", item.id, item.version)),
        View::Mcp => app.current_mcp().map(|item| item.name.clone()),
        View::Skills => app.current_skill().map(|item| item.name.clone()),
        View::Rules => app.current_rule().map(|item| item.id.clone()),
        _ => None,
    };
    match text {
        Some(text) => {
            app.status = Some(format!("Copied {text}"));
            Action::Copy { text }
        }
        None => {
            app.status = Some("Nothing selected".into());
            Action::None
        }
    }
}

/// ⏎ in the Archive.
fn restore_selected(app: &mut App) -> Action {
    let Some(runtime) = app.current_archived() else {
        app.status = Some("No archived session selected".into());
        return Action::None;
    };
    let target = SessionTarget::from(runtime);
    if refuse_busy(app, &target.name) {
        return Action::None;
    }
    Action::RestoreSession { target }
}

/// Refuses a second action on a row that has a job running or is still a
/// placeholder.
/// The status while the rows on screen are the saved snapshot (§8.3).
pub const STILL_READING: &str = "Still reading sessions…";

/// True, with a status, while the rows come from the saved snapshot:
/// actions that depend on live truth wait for the first fresh read.
fn refuse_until_fresh(app: &mut App) -> bool {
    if matches!(app.data, DataSource::Cached { .. }) {
        app.status = Some(STILL_READING.into());
        return true;
    }
    false
}

/// Space (§5.1): selects the next session that needs you, wrapping. It
/// only selects; it never enters typing, so a jump sends no keys.
fn jump_to_needs_you(app: &mut App) -> Action {
    if refuse_until_fresh(app) {
        return Action::None;
    }
    if app.counts.needs_you == 0
        && !app
            .launching
            .iter()
            .chain(app.snapshot.runtimes.iter())
            .any(|runtime| app.row_state_of(runtime).kind == StateKind::NeedsYou)
    {
        app.status = Some("No session needs you".into());
        return Action::None;
    }
    if app.view != View::Sessions {
        app.set_view(View::Sessions);
    }
    match next_needing_you(app) {
        Jump::To(index) => {
            let only = index == app.selected;
            app.select_index(index);
            app.focus = Focus::List;
            if only && let Some(runtime) = app.current_session() {
                app.status = Some(format!("{} is the only one", runtime.display_name()));
            }
        }
        Jump::NoneWaiting => app.status = Some("No session needs you".into()),
        Jump::HiddenByFilter(count) => {
            app.status = Some(format!(
                "{count} need{} you outside the filter · esc clears it",
                if count == 1 { "s" } else { "" }
            ));
        }
    }
    Action::None
}

fn refuse_busy(app: &mut App, name: &str) -> bool {
    if refuse_until_fresh(app) {
        return true;
    }
    if let Some(word) = app.busy_word(name) {
        app.status = Some(format!("{name} is still {word}"));
        return true;
    }
    false
}

/// Opens the launcher with the last agent, the origin folder and a free
/// name.
fn open_launcher(app: &mut App) -> Action {
    let state = app.new_launcher();
    app.overlay = Overlay::Launcher(Box::new(state));
    Action::None
}

fn toggle_hide_list(app: &mut App) -> Action {
    app.preferences.hide_list_while_typing = !app.preferences.hide_list_while_typing;
    app.status = Some(
        if app.preferences.hide_list_while_typing {
            "While typing: hide the list"
        } else {
            "While typing: keep the list"
        }
        .into(),
    );
    Action::PersistPreferences
}

fn cycle_color_depth(app: &mut App) -> Action {
    app.preferences.color_mode = app.preferences.color_mode.next();
    app.status = Some(format!(
        "Colour depth: {}",
        app.preferences.color_mode.name()
    ));
    Action::PersistPreferences
}

fn name_filter(text: &str, room: usize) -> impl Iterator<Item = char> + '_ {
    text.chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
        .map(|character| character.to_ascii_lowercase())
        .take(room)
}

/// Longest launcher prompt.
const PROMPT_MAX: usize = 4000;

pub fn handle_paste(app: &mut App, text: &str) -> Action {
    let mut launcher_changed = false;
    match &mut app.overlay {
        Overlay::Search { value, .. } => {
            value.extend(text.chars().filter(|character| !character.is_control()));
            app.query.clone_from(value);
            app.reset_selection();
            app.scroll_preview_live();
        }
        Overlay::Palette { query, selected } => {
            query.extend(text.chars().filter(|character| !character.is_control()));
            *selected = 0;
        }
        Overlay::NewAgentConversation { value, .. } | Overlay::RenameSession { value, .. } => {
            let room = 80usize.saturating_sub(value.len());
            value.extend(name_filter(text, room).collect::<Vec<_>>());
        }
        Overlay::Launcher(state) => match state.field {
            LauncherField::Agent => {}
            LauncherField::Folder => {
                state
                    .folder_filter
                    .extend(text.chars().filter(|character| !character.is_control()));
                state.settle_folder();
                launcher_changed = true;
            }
            LauncherField::Name => {
                let room = 80usize.saturating_sub(state.name.len());
                state
                    .name
                    .extend(name_filter(text, room).collect::<Vec<_>>());
                state.name_edited = true;
            }
            LauncherField::Prompt => {
                let room = PROMPT_MAX.saturating_sub(state.prompt.chars().count());
                state.prompt.extend(
                    text.chars()
                        .filter(|character| *character == '\n' || !character.is_control())
                        .take(room),
                );
            }
        },
        Overlay::TitleSession { value, .. } => {
            let room = TITLE_MAX.saturating_sub(value.chars().count());
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            value.extend(
                text.chars()
                    .filter(|character| !character.is_control())
                    .take(room),
            );
        }
        Overlay::CustomTheme {
            working,
            selected,
            value,
            fresh,
            ..
        } => {
            let pasted = text
                .trim()
                .chars()
                .filter(|character| *character == '#' || character.is_ascii_hexdigit())
                .take(7)
                .collect::<String>();
            if !pasted.is_empty() {
                *value = pasted;
                *fresh = false;
                if let Some(color) = RgbColor::from_hex(value) {
                    working.set(*selected, color);
                    app.preferences.custom_colors = *working;
                }
            }
        }
        Overlay::AddClaudeAccount { value } | Overlay::ConfirmDisconnect { value, .. } => {
            let room = 80usize.saturating_sub(value.chars().count());
            value.extend(
                text.trim()
                    .chars()
                    .filter(|character| !character.is_whitespace() && !character.is_control())
                    .take(room),
            );
        }
        Overlay::Settings(_)
        | Overlay::ProviderSheet { .. }
        | Overlay::KeySheet { .. }
        | Overlay::ConfirmClose { .. }
        | Overlay::ConfirmResume { .. }
        | Overlay::ConfirmQuit
        | Overlay::None => {}
    }
    if launcher_changed {
        refresh_launcher_overlay(app);
    }
    Action::None
}

/// Recomputes the launcher's suggested name in place.
fn refresh_launcher_overlay(app: &mut App) {
    if let Overlay::Launcher(mut state) = std::mem::replace(&mut app.overlay, Overlay::None) {
        app.refresh_launcher_name(&mut state);
        app.overlay = Overlay::Launcher(state);
    }
}

fn close_selected_session(app: &mut App) -> Action {
    close_conversation_target(app, app.current_session_target())
}

/// What a row read from another app's store says when AGK cannot act on
/// it, per source (STEP4-SPEC §6). `None` for AGK and live RMUX rows.
fn store_owner_refusal(source: &Source, verb: &str) -> Option<String> {
    match source {
        Source::T3 => Some("Owned by T3 · manage it there".into()),
        Source::HermesCli => Some(format!(
            "Hermes CLI history is kept by Hermes · ⏎ resumes it in AGK, then {verb} it there"
        )),
        Source::Pi => Some("Pi keeps this session · AGK only lists it".into()),
        Source::HermesChat(_) => Some(format!(
            "Synced Hermes history is preserved; resume it to {verb} it, or archive it from Hermes Sessions"
        )),
        Source::Agk | Source::External => None,
    }
}

/// Refuses x, r, a and R on a row another app owns, with its message.
fn refuse_store_only(app: &mut App, target: &SessionTarget, verb: &str) -> bool {
    let refusal = app
        .snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.id == target.id)
        .filter(|runtime| !runtime.live)
        .and_then(|runtime| store_owner_refusal(&runtime.source, verb));
    match refusal {
        Some(message) => {
            app.status = Some(message);
            true
        }
        None => false,
    }
}

fn open_conversation_target(app: &mut App, target: Option<SessionTarget>) -> Action {
    let Some(target) = target else {
        app.status = Some("No conversation selected".into());
        return Action::None;
    };
    if refuse_busy(app, &target.name) {
        return Action::None;
    }
    // The source decides first: a T3 row opens in T3 and never reaches the
    // resume path; a Pi row has no AGK resume yet; a Hermes CLI session
    // still open in another terminal asks first (STEP4-SPEC §6).
    let external = app
        .snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.id == target.id)
        .filter(|runtime| !runtime.live)
        .map(|runtime| {
            (
                runtime.source.clone(),
                runtime.external.clone().unwrap_or_default(),
                runtime.last_activity,
            )
        });
    match external {
        Some((Source::T3, external, _)) => {
            let thread_id = if external.external_id.is_empty() {
                target.id.trim_start_matches("t3:").to_owned()
            } else {
                external.external_id
            };
            return Action::OpenExternal {
                name: target.name,
                thread_id,
            };
        }
        Some((Source::Pi, _, _)) => {
            app.status =
                Some("Pi sessions resume in Pi (pi --session); AGK only lists them".into());
            return Action::None;
        }
        Some((Source::HermesCli, external, last_activity))
            if external.elsewhere && target.native_session.is_some() =>
        {
            let ago = crate::ui::age(app.now(), last_activity);
            app.overlay = Overlay::ConfirmResume {
                target,
                note: format!("Running in another terminal (active {ago} ago)."),
            };
            return Action::None;
        }
        _ => {}
    }
    let live = app
        .snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.id == target.id)
        .is_some_and(|runtime| runtime.live);
    if live {
        if app.select_session_by_name(&target.name) {
            return Action::EnterTerminal;
        }
        app.status = Some("Conversation is no longer available".into());
        return Action::None;
    }
    if target.native_session.is_some() {
        app.set_view(View::Sessions);
        app.select_session_by_name(&target.name);
        return Action::ResumeConversation { target };
    }
    app.status = Some("This terminal is offline and has no resumable provider session".into());
    Action::None
}

fn close_conversation_target(app: &mut App, target: Option<SessionTarget>) -> Action {
    let Some(target) = target else {
        app.status = Some("No conversation selected".into());
        return Action::None;
    };
    if refuse_busy(app, &target.name) {
        return Action::None;
    }
    let live = app
        .snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.id == target.id)
        .is_some_and(|runtime| runtime.live);
    // A row read from another app's store is that app's history; each
    // source says where to manage it. A live RMUX session started outside
    // AGK is a real process and can be closed.
    if refuse_store_only(app, &target, "close") {
        return Action::None;
    }
    if !target.managed && !live {
        app.status = Some(
            "Synced Hermes history is preserved; resume it or archive it from Hermes Sessions"
                .into(),
        );
        return Action::None;
    }
    if app.current_rmux_session.as_deref() == Some(target.rmux_session.as_str()) {
        app.status = Some("AGK cannot close the conversation running this interface".into());
        return Action::None;
    }
    app.overlay = Overlay::ConfirmClose { target };
    Action::None
}

fn rename_selected_session(app: &mut App) -> Action {
    let Some(target) = app.current_session_target() else {
        app.status = Some("No session selected".into());
        return Action::None;
    };
    if refuse_busy(app, &target.name) || refuse_store_only(app, &target, "rename") {
        return Action::None;
    }
    app.overlay = Overlay::RenameSession {
        value: target.name.clone(),
        target,
    };
    Action::None
}

/// Same bound as TITLE_MAX in scripts/agk_control.py.
const TITLE_MAX: usize = 60;

fn title_selected_session(app: &mut App) -> Action {
    let Some(target) = app.current_session_target() else {
        app.status = Some("No session selected".into());
        return Action::None;
    };
    if refuse_busy(app, &target.name) || refuse_store_only(app, &target, "title") {
        return Action::None;
    }
    if !target.managed {
        app.status = Some(format!(
            "{} is not in the AGK registry; only registered sessions keep a title",
            target.name
        ));
        return Action::None;
    }
    app.overlay = Overlay::TitleSession {
        value: target.title.clone().unwrap_or_default(),
        target,
    };
    Action::None
}

fn auto_title_selected_session(app: &mut App) -> Action {
    let Some(target) = app.current_session_target() else {
        app.status = Some("No session selected".into());
        return Action::None;
    };
    if refuse_busy(app, &target.name) || refuse_store_only(app, &target, "title") {
        return Action::None;
    }
    if !target.managed {
        app.status = Some(format!("{} is not in the AGK registry", target.name));
        return Action::None;
    }
    Action::AutoTitle { target }
}

pub fn valid_session_name(name: &str) -> bool {
    (3..=80).contains(&name.len())
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The launcher's name rule, shown when a name is refused.
pub const NAME_RULE: &str = "a-z 0-9 - · 3 to 80 characters";

/// ⏎ on Name or Prompt: validate, then return the create action.
fn launcher_create(app: &mut App, mut state: Box<LauncherState>) -> Action {
    if !valid_session_name(&state.name) {
        state.error = Some(NAME_RULE.to_owned());
        state.field = LauncherField::Name;
        app.overlay = Overlay::Launcher(state);
        return Action::None;
    }
    if app.taken_names().contains(&state.name) {
        state.error = Some(format!("{} is already used; pick another name", state.name));
        state.field = LauncherField::Name;
        app.overlay = Overlay::Launcher(state);
        return Action::None;
    }
    let Some(folder) = state.chosen_folder(&app.home) else {
        state.error = Some("No folder matches; type a path starting with / or ~".into());
        state.field = LauncherField::Folder;
        app.overlay = Overlay::Launcher(state);
        return Action::None;
    };
    let prompt = (!state.prompt.trim().is_empty()).then(|| state.prompt.clone());
    Action::CreateSession {
        kind: state.session_kind(),
        name: state.name.clone(),
        folder: folder.path,
        project: folder.project,
        prompt,
    }
}

/// Picks an agent in the launcher.
fn launcher_pick(app: &App, state: &mut LauncherState, kind: usize, to_name: bool) {
    state.kind = kind.min(SessionKind::ALL.len() - 1);
    state.error = None;
    app.refresh_launcher_name(state);
    if to_name {
        state.field = LauncherField::Name;
    }
}

fn handle_launcher_key(
    app: &mut App,
    mut state: Box<LauncherState>,
    key: KeyEvent,
    compact: bool,
) -> Action {
    let typing = printable(key.modifiers);
    match (state.field, key.code) {
        (_, KeyCode::Esc) => return Action::None,
        (_, KeyCode::Tab) => state.field = state.field.next(),
        (_, KeyCode::BackTab) => state.field = state.field.previous(),
        (LauncherField::Agent, KeyCode::Up) => {
            let kind = state.kind.saturating_sub(1);
            launcher_pick(app, &mut state, kind, false);
        }
        (LauncherField::Agent, KeyCode::Down) => {
            let kind = state.kind + 1;
            launcher_pick(app, &mut state, kind, false);
        }
        (LauncherField::Agent, KeyCode::Char(choice @ '1'..='7')) if typing && !compact => {
            let kind = choice as usize - '1' as usize;
            launcher_pick(app, &mut state, kind, true);
        }
        (LauncherField::Agent, KeyCode::Char(letter))
            if typing && kind_for_letter(letter).is_some() =>
        {
            let kind = kind_for_letter(letter).map_or(0, SessionKind::index);
            launcher_pick(app, &mut state, kind, true);
        }
        (LauncherField::Agent | LauncherField::Folder, KeyCode::Enter) => {
            state.field = LauncherField::Name;
        }
        (LauncherField::Folder, KeyCode::Left) => {
            state.step_folder(false);
            app.refresh_launcher_name(&mut state);
        }
        (LauncherField::Folder, KeyCode::Right) => {
            state.step_folder(true);
            app.refresh_launcher_name(&mut state);
        }
        (LauncherField::Folder, KeyCode::Backspace) => {
            state.folder_filter.pop();
            state.settle_folder();
            app.refresh_launcher_name(&mut state);
        }
        (LauncherField::Folder, KeyCode::Char(character)) if typing => {
            state.folder_filter.push(character);
            state.settle_folder();
            app.refresh_launcher_name(&mut state);
        }
        (LauncherField::Name, KeyCode::Backspace) => {
            state.name.pop();
            state.name_edited = true;
        }
        (LauncherField::Name, KeyCode::Char(character))
            if typing
                && (character.is_ascii_alphanumeric() || character == '-')
                && state.name.len() < 80 =>
        {
            state.name.push(character.to_ascii_lowercase());
            state.name_edited = true;
            state.error = None;
        }
        (LauncherField::Name | LauncherField::Prompt, KeyCode::Enter) => {
            return launcher_create(app, state);
        }
        (LauncherField::Prompt, KeyCode::Backspace) => {
            state.prompt.pop();
        }
        (LauncherField::Prompt, KeyCode::Char(character))
            if typing && state.prompt.chars().count() < PROMPT_MAX =>
        {
            state.prompt.push(character);
        }
        _ => {}
    }
    app.overlay = Overlay::Launcher(state);
    Action::None
}

/// Opens the Settings overlay with the cursor on `row`; `health` scrolls
/// it to the Health group.
pub fn open_settings(app: &mut App, row: SettingsRow, health: bool) -> Action {
    app.overlay = Overlay::Settings(Box::new(SettingsState {
        row,
        agent: settings_agent(app),
        scroll: if health { u16::MAX } else { 0 },
        original: app.preferences.clone(),
    }));
    Action::None
}

/// Where the config lives, for the saved status.
pub const PREFERENCES_LABEL: &str = "~/.config/agk/tui.conf";

/// ⏎ on Agents: set up the chosen agent.
fn settings_setup(app: &mut App, state: &SettingsState) -> Action {
    let kind = SessionKind::ALL[state.agent.min(SessionKind::ALL.len() - 1)];
    match kind {
        SessionKind::Shell => {
            app.status = Some("Terminal needs no setup".into());
            Action::None
        }
        SessionKind::Unlock => {
            let ready = app
                .snapshot
                .providers
                .iter()
                .find(|provider| provider.id == "unlock")
                .is_some_and(|provider| provider.installed && provider.configured);
            app.status = Some(if ready {
                "Unlock Agent is ready".into()
            } else {
                "Set up Unlock Agent with scripts/install-unlock-agent.sh".into()
            });
            Action::None
        }
        _ => Action::InstallProvider {
            id: kind.pref_key().to_owned(),
        },
    }
}

fn handle_settings_key(app: &mut App, mut state: Box<SettingsState>, key: KeyEvent) -> Action {
    let typing = printable(key.modifiers);
    let mut action = Action::None;
    match key.code {
        KeyCode::Esc | KeyCode::Char(',') => {
            if app.settings_unsaved(&state) {
                app.revert_settings(&state);
                app.status = Some("Settings reverted".into());
            }
            return Action::None;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            state.scroll = app.settings_scroll.get();
            state.row = state.row.previous();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let health_shown = state.scroll == u16::MAX;
            state.scroll = app.settings_scroll.get();
            if state.row == SettingsRow::Agents {
                // ↓ on the last row brings the Health group into view, then
                // scrolls on through it on a short terminal.
                state.scroll = if health_shown {
                    state.scroll.saturating_add(3)
                } else {
                    u16::MAX
                };
            }
            state.row = state.row.next();
        }
        KeyCode::Left | KeyCode::Char('h') => app.settings_step(&mut state, false),
        KeyCode::Right | KeyCode::Char('l') => app.settings_step(&mut state, true),
        KeyCode::PageUp => state.scroll = app.settings_scroll.get().saturating_sub(8),
        KeyCode::PageDown => state.scroll = app.settings_scroll.get().saturating_add(8),
        KeyCode::Enter | KeyCode::Char(' ') if state.row == SettingsRow::Agents => {
            action = settings_setup(app, &state);
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            app.commit_theme();
            state.original = app.preferences.clone();
            app.status = Some(format!("Saved to {PREFERENCES_LABEL}"));
            action = Action::PersistPreferences;
        }
        KeyCode::Char('c' | 'C') if typing && state.row == SettingsRow::Theme => {
            return customize_current_theme(app, Some(state));
        }
        KeyCode::Char('e' | 'E')
            if typing && state.row == SettingsRow::Theme && app.theme == Theme::Custom =>
        {
            return open_custom_theme_editor(app, Some(state));
        }
        KeyCode::Char('d' | 'D') if typing => {
            app.preferences.color_mode = app.preferences.color_mode.next();
        }
        KeyCode::Char('z') if typing => {
            app.preferences.hide_list_while_typing = !app.preferences.hide_list_while_typing;
        }
        _ => {}
    }
    app.overlay = Overlay::Settings(state);
    action
}

fn handle_overlay_key(app: &mut App, key: KeyEvent, compact: bool) -> Action {
    let overlay = std::mem::replace(&mut app.overlay, Overlay::None);
    match overlay {
        Overlay::Search {
            mut value,
            original,
        } => match key.code {
            KeyCode::Esc => {
                app.query = original;
                app.reset_selection();
                app.scroll_preview_live();
                Action::None
            }
            KeyCode::Enter => {
                app.query = value;
                app.reset_selection();
                app.scroll_preview_live();
                Action::None
            }
            KeyCode::Backspace => {
                value.pop();
                app.query.clone_from(&value);
                app.reset_selection();
                app.scroll_preview_live();
                app.overlay = Overlay::Search { value, original };
                Action::None
            }
            KeyCode::Char(character) if printable(key.modifiers) => {
                value.push(character);
                app.query.clone_from(&value);
                app.reset_selection();
                app.scroll_preview_live();
                app.overlay = Overlay::Search { value, original };
                Action::None
            }
            _ => {
                app.overlay = Overlay::Search { value, original };
                Action::None
            }
        },
        Overlay::Palette { query, selected } => {
            // The index must refer to the rows the user sees now.
            app.overlay = Overlay::Palette { query, selected };
            settle_palette(app);
            let Overlay::Palette {
                mut query,
                mut selected,
            } = std::mem::replace(&mut app.overlay, Overlay::None)
            else {
                unreachable!("settle_palette keeps the palette open");
            };
            let count = || palette_selectable(&palette_items(app, &query)).len();
            match key.code {
                KeyCode::Esc => return Action::None,
                KeyCode::Up => selected = selected.saturating_sub(1),
                KeyCode::Down => selected = (selected + 1).min(count().saturating_sub(1)),
                KeyCode::PageUp => selected = selected.saturating_sub(8),
                KeyCode::PageDown => selected = (selected + 8).min(count().saturating_sub(1)),
                KeyCode::Backspace => {
                    query.pop();
                    selected = 0;
                }
                KeyCode::Char(character) if printable(key.modifiers) => {
                    query.push(character);
                    selected = 0;
                }
                KeyCode::Enter => {
                    let items = palette_items(app, &query);
                    let command = palette_selectable(&items)
                        .get(selected)
                        .and_then(|item| item.command.clone());
                    return command.map_or(Action::None, |command| execute_palette(app, command));
                }
                _ => {}
            }
            app.overlay = Overlay::Palette { query, selected };
            Action::None
        }
        Overlay::Launcher(state) => handle_launcher_key(app, state, key, compact),
        Overlay::Settings(state) => handle_settings_key(app, state, key),
        Overlay::NewAgentConversation {
            agent_id,
            runtime_prefix,
            mut value,
        } => match key.code {
            KeyCode::Esc => Action::None,
            KeyCode::Backspace => {
                value.pop();
                app.overlay = Overlay::NewAgentConversation {
                    agent_id,
                    runtime_prefix,
                    value,
                };
                Action::None
            }
            KeyCode::Char(character)
                if printable(key.modifiers)
                    && (character.is_ascii_alphanumeric() || character == '-')
                    && value.len() < 40 =>
            {
                value.push(character.to_ascii_lowercase());
                app.overlay = Overlay::NewAgentConversation {
                    agent_id,
                    runtime_prefix,
                    value,
                };
                Action::None
            }
            KeyCode::Enter => {
                let session = format!("{runtime_prefix}-{value}");
                if value.len() >= 3 && valid_session_name(&session) {
                    Action::OpenAgent {
                        id: agent_id,
                        session,
                    }
                } else {
                    app.status = Some(
                        "Conversation name must be 3+ lowercase letters, numbers or hyphens".into(),
                    );
                    app.overlay = Overlay::NewAgentConversation {
                        agent_id,
                        runtime_prefix,
                        value,
                    };
                    Action::None
                }
            }
            _ => {
                app.overlay = Overlay::NewAgentConversation {
                    agent_id,
                    runtime_prefix,
                    value,
                };
                Action::None
            }
        },
        Overlay::ConfirmClose { target } => match key.code {
            KeyCode::Enter | KeyCode::Char('y' | 'Y') => Action::CloseSession { target },
            _ => {
                app.status = Some(format!("Kept {} running", target.name));
                Action::None
            }
        },
        Overlay::ConfirmResume { target, .. } => match key.code {
            KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                app.set_view(View::Sessions);
                app.select_session_by_name(&target.name);
                Action::ResumeConversation { target }
            }
            _ => {
                app.status = Some(format!(
                    "Left {} in its terminal",
                    target.title.as_deref().unwrap_or(&target.name)
                ));
                Action::None
            }
        },
        Overlay::KeySheet { scroll } => {
            // The renderer publishes the last useful scroll for the size on
            // screen, so extra ↓ presses never pile up past the end.
            let max = app.key_sheet_max_scroll.get();
            let next = match key.code {
                KeyCode::Esc | KeyCode::Char('?') => return Action::None,
                KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => scroll.saturating_add(1),
                KeyCode::PageUp => scroll.saturating_sub(8),
                KeyCode::PageDown => scroll.saturating_add(8),
                _ => scroll,
            };
            app.overlay = Overlay::KeySheet {
                scroll: next.min(max),
            };
            Action::None
        }
        Overlay::ConfirmQuit => match key.code {
            KeyCode::Enter | KeyCode::Char('q' | 'y' | 'Y') => Action::Quit,
            _ => Action::None,
        },
        Overlay::ProviderSheet { id, selected } => {
            let items = app
                .providers
                .as_ref()
                .and_then(|snapshot| {
                    snapshot
                        .account(&id)
                        .map(|row| providers::sheet(row, &snapshot.policy))
                })
                .unwrap_or_default();
            let last = items.len().saturating_sub(1);
            match key.code {
                KeyCode::Esc => Action::None,
                KeyCode::Up | KeyCode::Char('k') => {
                    app.overlay = Overlay::ProviderSheet {
                        id,
                        selected: selected.saturating_sub(1),
                    };
                    Action::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    app.overlay = Overlay::ProviderSheet {
                        id,
                        selected: (selected + 1).min(last),
                    };
                    Action::None
                }
                KeyCode::Enter => match items.get(selected) {
                    Some(item) => match &item.action {
                        Some(action) => run_provider_action(app, action.clone()),
                        None => {
                            app.status = item.reason.clone();
                            app.overlay = Overlay::ProviderSheet { id, selected };
                            Action::None
                        }
                    },
                    None => Action::None,
                },
                _ => {
                    app.overlay = Overlay::ProviderSheet { id, selected };
                    Action::None
                }
            }
        }
        Overlay::AddClaudeAccount { mut value } => match key.code {
            KeyCode::Esc => Action::None,
            KeyCode::Backspace => {
                value.pop();
                app.overlay = Overlay::AddClaudeAccount { value };
                Action::None
            }
            KeyCode::Char(character)
                if printable(key.modifiers)
                    && !character.is_whitespace()
                    && value.chars().count() < 80 =>
            {
                value.push(character);
                app.overlay = Overlay::AddClaudeAccount { value };
                Action::None
            }
            KeyCode::Enter => {
                let email = value.trim().to_ascii_lowercase();
                let command = ProviderCommand::ClaudeAdd {
                    email: email.clone(),
                };
                match command.argv(std::path::Path::new(&app.home)) {
                    Ok(_) => {
                        app.status = Some(format!(
                            "Adding {} on AGK · open the sign-in link in Dia (Agentik) and paste the code in the pane",
                            providers::mask_email(&email)
                        ));
                        Action::ProviderSession { command }
                    }
                    Err(error) => {
                        app.status = Some(error);
                        app.overlay = Overlay::AddClaudeAccount { value };
                        Action::None
                    }
                }
            }
            _ => {
                app.overlay = Overlay::AddClaudeAccount { value };
                Action::None
            }
        },
        Overlay::ConfirmDisconnect { short, mut value } => match key.code {
            KeyCode::Esc => {
                app.status = Some(format!("Kept {short}"));
                Action::None
            }
            KeyCode::Backspace => {
                value.pop();
                app.overlay = Overlay::ConfirmDisconnect { short, value };
                Action::None
            }
            KeyCode::Char(character) if printable(key.modifiers) && value.chars().count() < 16 => {
                value.push(character);
                app.overlay = Overlay::ConfirmDisconnect { short, value };
                Action::None
            }
            KeyCode::Enter if value.trim() == short => {
                let text = format!("/accounts remove {short}");
                app.status = Some(format!(
                    "Copied {text} · removal runs on AGK through the accounts bot in Discord #claude-accounts"
                ));
                Action::Copy { text }
            }
            KeyCode::Enter => {
                app.status = Some(format!("Type {short} to confirm"));
                app.overlay = Overlay::ConfirmDisconnect { short, value };
                Action::None
            }
            _ => {
                app.overlay = Overlay::ConfirmDisconnect { short, value };
                Action::None
            }
        },
        Overlay::RenameSession { target, mut value } => match key.code {
            KeyCode::Esc => Action::None,
            KeyCode::Backspace => {
                value.pop();
                app.overlay = Overlay::RenameSession { target, value };
                Action::None
            }
            KeyCode::Char(character)
                if printable(key.modifiers)
                    && (character.is_ascii_alphanumeric() || character == '-')
                    && value.len() < 80 =>
            {
                value.push(character.to_ascii_lowercase());
                app.overlay = Overlay::RenameSession { target, value };
                Action::None
            }
            KeyCode::Enter if valid_session_name(&value) && value != target.name => {
                Action::RenameSession {
                    target,
                    name: value,
                }
            }
            _ => {
                app.overlay = Overlay::RenameSession { target, value };
                Action::None
            }
        },
        Overlay::TitleSession { target, mut value } => match key.code {
            KeyCode::Esc => Action::None,
            KeyCode::Backspace => {
                value.pop();
                app.overlay = Overlay::TitleSession { target, value };
                Action::None
            }
            KeyCode::Char(character)
                if printable(key.modifiers)
                    && !character.is_control()
                    && value.chars().count() < TITLE_MAX =>
            {
                value.push(character);
                app.overlay = Overlay::TitleSession { target, value };
                Action::None
            }
            KeyCode::Enter => {
                let title = value.trim().to_owned();
                // Saving an unchanged title still makes it manual, so an auto
                // title the user accepts is never replaced afterwards.
                if title.is_empty() && target.title.is_none() {
                    Action::None
                } else {
                    Action::SetTitle { target, title }
                }
            }
            _ => {
                app.overlay = Overlay::TitleSession { target, value };
                Action::None
            }
        },
        Overlay::CustomTheme {
            original,
            mut working,
            mut selected,
            mut value,
            mut fresh,
            back,
        } => match key.code {
            KeyCode::Esc => {
                app.preferences.custom_colors = original;
                if let Some(state) = back {
                    app.overlay = Overlay::Settings(state);
                }
                Action::None
            }
            KeyCode::Up | KeyCode::Down => {
                let Some(color) = RgbColor::from_hex(&value) else {
                    app.status = Some("Custom colors use #RRGGBB".into());
                    app.overlay = Overlay::CustomTheme {
                        original,
                        working,
                        selected,
                        value,
                        fresh,
                        back,
                    };
                    return Action::None;
                };
                working.set(selected, color);
                selected = if key.code == KeyCode::Up {
                    (selected + CustomColors::LEN - 1) % CustomColors::LEN
                } else {
                    (selected + 1) % CustomColors::LEN
                };
                value = working.get(selected).hex();
                fresh = true;
                app.preferences.custom_colors = working;
                app.overlay = Overlay::CustomTheme {
                    original,
                    working,
                    selected,
                    value,
                    fresh,
                    back,
                };
                Action::None
            }
            KeyCode::Backspace => {
                if fresh {
                    value.clear();
                    fresh = false;
                } else {
                    value.pop();
                }
                app.overlay = Overlay::CustomTheme {
                    original,
                    working,
                    selected,
                    value,
                    fresh,
                    back,
                };
                Action::None
            }
            KeyCode::Char(character)
                if printable(key.modifiers)
                    && (character == '#' || character.is_ascii_hexdigit()) =>
            {
                if fresh {
                    value.clear();
                    fresh = false;
                }
                if value.len() < 7 {
                    value.push(character.to_ascii_uppercase());
                }
                if let Some(color) = RgbColor::from_hex(&value) {
                    working.set(selected, color);
                    app.preferences.custom_colors = working;
                }
                app.overlay = Overlay::CustomTheme {
                    original,
                    working,
                    selected,
                    value,
                    fresh,
                    back,
                };
                Action::None
            }
            KeyCode::Enter => {
                let Some(color) = RgbColor::from_hex(&value) else {
                    app.status = Some("Custom colors use #RRGGBB".into());
                    app.overlay = Overlay::CustomTheme {
                        original,
                        working,
                        selected,
                        value,
                        fresh,
                        back,
                    };
                    return Action::None;
                };
                working.set(selected, color);
                app.preferences.custom_colors = working;
                app.theme = Theme::Custom;
                app.commit_theme();
                if let Some(mut state) = back {
                    state.original = app.preferences.clone();
                    app.overlay = Overlay::Settings(state);
                }
                Action::PersistPreferences
            }
            _ => {
                app.overlay = Overlay::CustomTheme {
                    original,
                    working,
                    selected,
                    value,
                    fresh,
                    back,
                };
                Action::None
            }
        },
        Overlay::None => Action::None,
    }
}

fn execute_palette(app: &mut App, command: PaletteCommand) -> Action {
    match command {
        PaletteCommand::Open(view) => set_view(app, view),
        PaletteCommand::ProviderRow(id) => {
            app.set_view(View::Providers);
            app.providers_group = ProviderGroup::All;
            let found = app.filtered_provider_rows().position(|row| row.id == id);
            if let Some(index) = found {
                app.select_index(index);
            }
            open_provider_sheet(app)
        }
        PaletteCommand::AddClaudeAccount => {
            app.set_view(View::Providers);
            app.providers_group = ProviderGroup::Claude;
            add_provider_account(app)
        }
        PaletteCommand::OpenLlmUsage => Action::ProviderRun {
            command: ProviderCommand::OpenLlmUsage,
        },
        PaletteCommand::OpenLibrary => {
            app.open_library();
            Action::None
        }
        PaletteCommand::Health => open_settings(app, SettingsRow::Agents, true),
        PaletteCommand::Setting(row) => open_settings(app, row, false),
        PaletteCommand::Keys => {
            app.overlay = Overlay::KeySheet { scroll: 0 };
            Action::None
        }
        PaletteCommand::Title => title_selected_session(app),
        PaletteCommand::AutoTitle => auto_title_selected_session(app),
        PaletteCommand::RenameId => rename_selected_session(app),
        PaletteCommand::Close => close_selected_session(app),
        PaletteCommand::OpenSession => {
            open_conversation_target(app, app.current_session().map(SessionTarget::from))
        }
        PaletteCommand::NewSession => open_launcher(app),
        PaletteCommand::LaunchWith(kind) => {
            let mut state = app.new_launcher();
            launcher_pick(app, &mut state, kind.index(), true);
            app.overlay = Overlay::Launcher(Box::new(state));
            Action::None
        }
        PaletteCommand::TogglePreview => toggle_preview(app),
        PaletteCommand::HideList => toggle_hide_list(app),
        PaletteCommand::ListOrder => toggle_session_order(app),
        PaletteCommand::Theme(theme) => {
            app.theme = theme;
            app.commit_theme();
            Action::PersistPreferences
        }
        PaletteCommand::ColorDepth => cycle_color_depth(app),
        PaletteCommand::Refresh => Action::Refresh,
        PaletteCommand::Reload => {
            app.status = Some("Reloading AGK…".into());
            Action::Reload
        }
        // Quit asks first, exactly like `q`.
        PaletteCommand::Quit => {
            app.overlay = Overlay::ConfirmQuit;
            Action::None
        }
        PaletteCommand::Session(id) => {
            if app.view != View::Sessions {
                app.set_view(View::Sessions);
            }
            app.query.clear();
            let index = app.filtered_sessions().position(|item| item.id == id);
            if let Some(index) = index {
                app.select_index(index);
            }
            open_conversation_target(app, app.current_session().map(SessionTarget::from))
        }
        PaletteCommand::Project(id) => {
            app.set_view(View::Projects);
            let index = app.filtered_objects().position(|item| item.id == id);
            if let Some(index) = index {
                app.select_index(index);
            }
            Action::None
        }
        PaletteCommand::Library(view, key) => {
            app.set_view(view);
            if let Some(index) = app.visible_keys().iter().position(|item| *item == key) {
                app.select_index(index);
            }
            Action::None
        }
        PaletteCommand::Archive => set_view(app, View::Archive),
        PaletteCommand::RestoreArchived => restore_selected(app),
        PaletteCommand::CopyText(text) => {
            app.status = Some(format!("Copied {text}"));
            Action::Copy { text }
        }
    }
}

/// The launcher letters, in `SessionKind::ALL` order.
pub const LAUNCHER_LETTERS: [char; 7] = ['h', 'x', 'c', 'o', 'r', 't', 'u'];

fn kind_for_letter(letter: char) -> Option<SessionKind> {
    LAUNCHER_LETTERS
        .iter()
        .position(|candidate| *candidate == letter)
        .map(|index| SessionKind::ALL[index])
}

fn set_view(app: &mut App, view: View) -> Action {
    app.set_view(view);
    Action::None
}

/// ⏎ in Providers: the action sheet of the selected account row.
fn open_provider_sheet(app: &mut App) -> Action {
    match app.current_provider_row() {
        Some(row) => {
            app.overlay = Overlay::ProviderSheet {
                id: row.id.clone(),
                selected: 0,
            };
        }
        None => {
            app.status = Some(if app.providers.is_none() {
                "Providers not read yet · F5 reads them".into()
            } else {
                "No account in this group · Tab changes group".into()
            });
        }
    }
    Action::None
}

/// `a` in Providers: add to the group's provider (Claude: an address for
/// claude-add-account on AGK; Codex: `codex login`).
fn add_provider_account(app: &mut App) -> Action {
    match app.providers_group {
        ProviderGroup::All | ProviderGroup::Claude => {
            app.overlay = Overlay::AddClaudeAccount {
                value: String::new(),
            };
            Action::None
        }
        ProviderGroup::Codex => {
            run_provider_action(app, ProviderAction::Session(ProviderCommand::CodexLogin))
        }
        group => {
            app.status = Some(format!(
                "{} has no accounts to add · Settings › Agents sets providers up",
                group.label()
            ));
            Action::None
        }
    }
}

/// A row key (`c`, `d`, `u`, `y`): the rule says what to do or why not.
fn provider_act(
    app: &mut App,
    rule: impl Fn(&providers::AccountRow, &providers::Policy) -> Result<ProviderAction, String>,
) -> Action {
    let Some(snapshot) = app.providers.as_ref() else {
        app.status = Some("Providers not read yet · F5 reads them".into());
        return Action::None;
    };
    let Some(row) = app.current_provider_row() else {
        app.status = Some("No account selected".into());
        return Action::None;
    };
    match rule(row, &snapshot.policy) {
        Ok(action) => run_provider_action(app, action),
        Err(reason) => {
            app.status = Some(reason);
            Action::None
        }
    }
}

/// Turns a sheet or key action into what the event loop runs.
fn run_provider_action(app: &mut App, action: ProviderAction) -> Action {
    match action {
        ProviderAction::Session(command) => {
            app.status = Some(match &command {
                ProviderCommand::ClaudeReconnect { short, .. } => format!(
                    "Reconnecting {short} on AGK · open the sign-in link in Dia (Agentik) and paste the code in the pane"
                ),
                ProviderCommand::CodexLogin => "Starting codex login in a session…".into(),
                ProviderCommand::CodexLogout => "Starting codex logout in a session…".into(),
                _ => "Starting…".into(),
            });
            Action::ProviderSession { command }
        }
        ProviderAction::Run(command) => {
            if command == ProviderCommand::OpenLlmUsage {
                app.status =
                    Some("Opening LLM Usage · pick the account, then Use in Claude Code".into());
            }
            Action::ProviderRun { command }
        }
        ProviderAction::Disconnect { short } => {
            app.overlay = Overlay::ConfirmDisconnect {
                short,
                value: String::new(),
            };
            Action::None
        }
        ProviderAction::Copy(text) => {
            app.status = Some(format!("Copied {text}"));
            Action::Copy { text }
        }
        ProviderAction::Say(text) => {
            app.status = Some(text);
            Action::None
        }
    }
}

fn toggle_preview(app: &mut App) -> Action {
    app.preferences.split_preview = !app.preferences.split_preview;
    app.status = Some(
        if app.preferences.split_preview {
            "Live preview enabled"
        } else {
            "Live preview hidden"
        }
        .into(),
    );
    Action::PersistPreferences
}

fn toggle_session_order(app: &mut App) -> Action {
    app.toggle_session_order();
    app.status = Some(format!(
        "Session order: {}",
        app.preferences.session_order.name()
    ));
    Action::PersistPreferences
}

/// Copies the theme on screen into Custom and opens the editor, so tuning
/// starts from a palette the user already likes.
fn customize_current_theme(app: &mut App, back: Option<Box<SettingsState>>) -> Action {
    let base = app
        .theme
        .base_palette(app.preferences.custom_colors, app.terminal);
    // Auto seeds Custom from the colours the terminal reported, so tuning
    // starts from the terminal's own look.
    let seed = match (app.theme, app.terminal.background) {
        (Theme::Auto, Some(background)) => Some(CustomColors::from_terminal(
            background,
            app.terminal.foreground,
        )),
        _ => CustomColors::from_palette(base),
    };
    let Some(seed) = seed else {
        app.status =
            Some("This terminal did not report its colors; pick a fixed theme to customize".into());
        if let Some(state) = back {
            app.overlay = Overlay::Settings(state);
        }
        return Action::None;
    };
    let original = app.preferences.custom_colors;
    app.preferences.custom_colors = seed;
    app.theme = Theme::Custom;
    app.overlay = Overlay::CustomTheme {
        original,
        working: seed,
        selected: 0,
        value: seed.get(0).hex(),
        fresh: true,
        back,
    };
    Action::None
}

pub fn open_custom_theme_editor(app: &mut App, back: Option<Box<SettingsState>>) -> Action {
    let colors = app.preferences.custom_colors;
    app.overlay = Overlay::CustomTheme {
        original: colors,
        working: colors,
        selected: 0,
        value: colors.get(0).hex(),
        fresh: true,
        back,
    };
    Action::None
}

fn printable(modifiers: KeyModifiers) -> bool {
    !modifiers.intersects(
        KeyModifiers::CONTROL
            | KeyModifiers::ALT
            | KeyModifiers::SUPER
            | KeyModifiers::HYPER
            | KeyModifiers::META,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{
        AgentRecord, LibrarySnapshot, OsPackage, ProviderRecord, RegistrySnapshot, RuntimeRecord,
    };
    use crate::theme::Preferences;

    fn app() -> App {
        App::new(Preferences::default())
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn add_session(app: &mut App) {
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![RuntimeRecord {
                archived_at: None,
                signal: None,
                seen_at: None,
                signal_stamp: None,
                external: None,
                source: Default::default(),
                id: "runtime-moon".into(),
                name: "moon".into(),
                title: None,
                kind: "hermes".into(),
                environment: "mission".into(),
                client: None,
                project: None,
                mission: None,
                native_session: None,
                hermes_profile: None,
                rmux_session: "mission-moon-hermes".into(),
                cwd: "/work".into(),
                status: "active".into(),
                created_at: 1.0,
                last_activity: 2.0,
                tokens: 0,
                model_usage: Vec::new(),
                managed: true,
                live: true,
            }],
            ..RegistrySnapshot::default()
        });
    }

    /// One store-only row of `source` in place of the AGK session.
    fn external_session(app: &mut App, source: crate::data::Source, elsewhere: bool) {
        add_session(app);
        let mut runtime = app.snapshot.runtimes[0].clone();
        runtime.id = "ext-1".into();
        runtime.name = "operator-ext-1".into();
        runtime.rmux_session = "operator-ext-1".into();
        runtime.managed = false;
        runtime.live = false;
        runtime.status = if elsewhere { "elsewhere" } else { "exited" }.into();
        runtime.native_session = match source {
            crate::data::Source::T3 => None,
            _ => Some("native-1".into()),
        };
        runtime.external = Some(crate::data::ExternalRef {
            external_id: "mcp:abc".into(),
            elsewhere,
            ..Default::default()
        });
        runtime.source = source;
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime],
            ..RegistrySnapshot::default()
        });
        app.focus = Focus::List;
    }

    /// STEP4-SPEC §6.3: Enter on a T3 row opens the thread in T3 and never
    /// resumes; x, r, a and R say who owns it.
    #[test]
    fn t3_enter_opens_external() {
        let mut app = app();
        external_session(&mut app, crate::data::Source::T3, false);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::OpenExternal {
                name: "operator-ext-1".into(),
                thread_id: "mcp:abc".into()
            }
        );
        for character in ['x', 'r', 'a', 'R'] {
            app.status = None;
            assert_eq!(
                handle_key(&mut app, key(KeyCode::Char(character)), true),
                Action::None,
                "{character}"
            );
            assert_eq!(app.overlay, Overlay::None, "{character}");
            assert_eq!(
                app.status.as_deref(),
                Some("Owned by T3 · manage it there"),
                "{character}"
            );
        }
    }

    /// STEP4-SPEC §6.2: an ended Hermes CLI session resumes; one still open
    /// in another terminal asks first; close says where its history lives.
    #[test]
    fn hermes_cli_enter_resumes_and_asks_when_elsewhere() {
        let mut app = app();
        external_session(&mut app, crate::data::Source::HermesCli, false);
        let target = app.current_session_target().unwrap();
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::ResumeConversation {
                target: target.clone()
            }
        );
        handle_key(&mut app, key(KeyCode::Char('x')), true);
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .starts_with("Hermes CLI history"),
            "{:?}",
            app.status
        );

        let mut app = self::app();
        external_session(&mut app, crate::data::Source::HermesCli, true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert!(matches!(app.overlay, Overlay::ConfirmResume { .. }));
        // Any other key leaves it running there.
        assert_eq!(handle_key(&mut app, key(KeyCode::Esc), true), Action::None);
        assert_eq!(app.overlay, Overlay::None);
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('y')), true),
            Action::ResumeConversation { target }
        );
    }

    /// STEP4-SPEC §6.4: a Pi row is listed, not resumed by AGK.
    #[test]
    fn pi_enter_is_refused_with_the_pi_command() {
        let mut app = app();
        external_session(&mut app, crate::data::Source::Pi, false);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert!(app.status.as_deref().unwrap().contains("pi --session"));
        handle_key(&mut app, key(KeyCode::Char('x')), true);
        assert_eq!(
            app.status.as_deref(),
            Some("Pi keeps this session · AGK only lists it")
        );
    }

    /// STEP4-SPEC §2: the palette and the list filter find a session by
    /// what its row shows: tag, label and source.
    #[test]
    fn palette_matches_identity() {
        let mut app = app();
        add_session(&mut app);
        let base = app.snapshot.runtimes[0].clone();
        let mut unlock = base.clone();
        unlock.id = "u".into();
        unlock.name = "u-local".into();
        unlock.hermes_profile = Some("unlock-agent".into());
        let mut synced = base.clone();
        synced.id = "s".into();
        synced.name = "x-chat-launch".into();
        synced.status = "synced".into();
        synced.source = crate::data::Source::HermesChat("discord".into());
        let mut external = base.clone();
        external.id = "e".into();
        external.name = "zz-probe".into();
        external.kind = "shell".into();
        external.source = crate::data::Source::External;
        let mut snapshot = app.snapshot.clone();
        snapshot.runtimes = vec![base, unlock, synced, external];
        app.set_snapshot(snapshot);
        let sessions = |query: &str| {
            palette_items(&app, query)
                .iter()
                .filter(|item| item.group == "Sessions")
                .map(|item| item.label.clone())
                .collect::<Vec<_>>()
        };
        for (query, name) in [
            ("unlock", "u-local"),
            ("discord", "x-chat-launch"),
            ("external", "zz-probe"),
            ("shell", "zz-probe"),
        ] {
            let found = sessions(query);
            assert!(
                found.iter().any(|label| label.ends_with(name)),
                "{query}: {found:?}"
            );
        }
        let hint = palette_items(&app, "discord")
            .iter()
            .find(|item| item.label.ends_with("x-chat-launch"))
            .unwrap()
            .hint
            .clone();
        assert!(hint.starts_with("HERMES via discord · synced"), "{hint}");
        // The list filter matches the same words.
        app.query = "external".into();
        assert_eq!(app.filtered_sessions().count(), 1);
    }

    fn add_os_agent(app: &mut App) {
        let read_at = app.now();
        app.set_library(LibrarySnapshot {
            agents: vec![AgentRecord {
                id: "research-agent".into(),
                name: "Research Agent".into(),
                version: "1.0.0".into(),
                description: String::new(),
                scope: vec!["operator".into()],
                runtime: "hermes".into(),
                profile: Some("research".into()),
                os: vec!["research-os@1.0.0".into()],
                catalog_path: "/catalog/research-agent".into(),
                runtime_name: "operator-research-agent".into(),
                runtime_id: None,
                status: "not-started".into(),
                live: false,
                available: true,
            }],
            os_packages: vec![OsPackage {
                id: "research-os".into(),
                name: "Research OS".into(),
                version: "1.0.0".into(),
                description: String::new(),
                scope: vec!["operator".into()],
                dependencies: Vec::new(),
                capabilities: Vec::new(),
                skills: Vec::new(),
                workflows: Vec::new(),
                agents: Vec::new(),
                tools: Vec::new(),
                commands: Vec::new(),
                knowledge: Vec::new(),
                evals: Vec::new(),
                assignments: vec!["profile:operator".into()],
                available: true,
            }],
            read_at,
            ..LibrarySnapshot::default()
        });
    }

    fn project(name: &str, path: &str) -> crate::data::ControlObject {
        crate::data::ControlObject {
            id: format!("project-{name}"),
            environment: "mission".into(),
            kind: "project".into(),
            slug: name.into(),
            name: name.into(),
            parent_id: None,
            status: "active".into(),
            path: Some(path.into()),
            metadata: serde_json::json!({}),
            created_at: 0.0,
            updated_at: 0.0,
        }
    }

    fn launcher(app: &App) -> &LauncherState {
        match &app.overlay {
            Overlay::Launcher(state) => state,
            other => panic!("the launcher is not open: {other:?}"),
        }
    }

    fn settings(app: &App) -> &SettingsState {
        match &app.overlay {
            Overlay::Settings(state) => state,
            other => panic!("Settings is not open: {other:?}"),
        }
    }

    fn mcp(name: &str, status: &str) -> crate::data::CapabilityRecord {
        crate::data::CapabilityRecord {
            report: None,
            name: name.into(),
            sources: vec!["Claude".into()],
            transport: "stdio".into(),
            status: status.into(),
            toolkits: Vec::new(),
            configs: Vec::new(),
        }
    }

    #[test]
    fn every_advertised_view_shortcut_opens_its_view() {
        let cases = [
            ('1', View::Sessions),
            ('2', View::Projects),
            ('3', View::Agents),
            ('4', View::Os),
            ('5', View::Mcp),
            ('6', View::Skills),
            ('7', View::Rules),
        ];
        for (character, view) in cases {
            let mut app = app();
            app.focus = Focus::List;
            handle_key(&mut app, key(KeyCode::Char(character)), true);
            assert_eq!(app.view, view);
        }
    }

    #[test]
    fn comma_8_and_s_open_the_settings_overlay() {
        for view in [View::Sessions, View::Projects, View::Mcp, View::Archive] {
            for opener in [',', '8'] {
                let mut app = app();
                app.set_view(view);
                handle_key(&mut app, key(KeyCode::Char(opener)), true);
                assert_eq!(app.view, view, "Settings is an overlay over {view:?}");
                assert_eq!(settings(&app).row, SettingsRow::Theme, "{opener}");
                assert!(app.settings_open());
            }
            let mut app = app();
            app.set_view(view);
            handle_key(&mut app, key(KeyCode::Char('s')), true);
            assert_eq!(settings(&app).row, SettingsRow::Agents);
            assert_eq!(settings(&app).scroll, u16::MAX, "s lands on Health");
            // `,` closes it again.
            handle_key(&mut app, key(KeyCode::Char(',')), true);
            assert!(!app.overlay.is_open());
        }
    }

    #[test]
    fn control_r_requests_a_full_agk_process_reload() {
        let mut app = app();
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                true,
            ),
            Action::Reload
        );
        assert!(
            app.status
                .as_deref()
                .is_some_and(|value| value.contains("Reloading"))
        );
    }

    #[test]
    fn control_r_can_reload_from_an_open_control_overlay() {
        let mut app = app();
        app.overlay = Overlay::Search {
            value: "mcp".into(),
            original: String::new(),
        };
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                true,
            ),
            Action::Reload
        );
        assert!(matches!(app.overlay, Overlay::Search { .. }));
    }

    #[test]
    fn custom_editor_returns_to_the_settings_overlay() {
        let mut app = app();
        open_settings(&mut app, SettingsRow::Theme, false);
        app.theme = Theme::Custom;

        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('e')), true),
            Action::None
        );
        assert!(matches!(app.overlay, Overlay::CustomTheme { .. }));
        assert!(app.settings_open(), "the editor keeps the host metrics");
        for character in "#112233".chars() {
            handle_key(&mut app, key(KeyCode::Char(character)), true);
        }
        assert_eq!(
            app.preferences.custom_colors.background,
            RgbColor(0x11, 0x22, 0x33)
        );
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
        assert_eq!(app.preferences.theme, Theme::Custom);
        assert_eq!(settings(&app).row, SettingsRow::Theme, "Enter goes back");

        handle_key(&mut app, key(KeyCode::Char('e')), true);
        handle_key(&mut app, key(KeyCode::Char('#')), true);
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(settings(&app).row, SettingsRow::Theme, "Esc goes back");
        assert_eq!(
            app.preferences.custom_colors.background,
            RgbColor(0x11, 0x22, 0x33)
        );
    }

    #[test]
    fn overlay_captures_q_and_search_escape_restores_original_filter() {
        let mut app = app();
        app.query = "old".into();
        handle_key(&mut app, key(KeyCode::Char('/')), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('q')), true),
            Action::None
        );
        assert_eq!(app.query, "oldq");
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.query, "old");
        assert!(!app.overlay.is_open());
    }

    #[test]
    fn palette_filters_and_executes_without_leaking_shortcuts() {
        let mut app = app();
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
            true,
        );
        for character in "health".chars() {
            handle_key(&mut app, key(KeyCode::Char(character)), true);
        }
        assert_eq!(app.view, View::Sessions, "h never switches views");
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert_eq!(settings(&app).scroll, u16::MAX);
    }

    #[test]
    fn bracketed_paste_populates_active_overlays_without_control_characters() {
        let mut app = app();
        handle_key(&mut app, key(KeyCode::Char('/')), true);
        assert_eq!(handle_paste(&mut app, "operator\n-control"), Action::None);
        assert_eq!(app.query, "operator-control");
    }

    #[test]
    fn launcher_paste_keeps_each_field_filter() {
        let mut app = app();
        handle_key(&mut app, key(KeyCode::Char('n')), true);
        if let Overlay::Launcher(state) = &mut app.overlay {
            state.field = LauncherField::Name;
            state.name.clear();
        }
        handle_paste(&mut app, "Fast SESSION ! 42");
        assert_eq!(launcher(&app).name, "fastsession42");
        assert!(launcher(&app).name_edited);
        if let Overlay::Launcher(state) = &mut app.overlay {
            state.field = LauncherField::Prompt;
        }
        handle_paste(&mut app, "line one\nline two");
        assert_eq!(launcher(&app).prompt, "line one\nline two");
    }

    #[test]
    fn n_enter_enter_repeats_the_last_agent_with_a_free_name() {
        let mut app = app();
        app.home = "/home/a".into();
        app.preferences.last_agent = Some("codex".into());
        add_session(&mut app);
        handle_key(&mut app, key(KeyCode::Char('n')), true);
        assert_eq!(launcher(&app).session_kind(), SessionKind::Codex);
        assert_eq!(launcher(&app).field, LauncherField::Agent);
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert_eq!(launcher(&app).field, LauncherField::Name);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::CreateSession {
                kind: SessionKind::Codex,
                name: "work".into(),
                folder: "/work".into(),
                project: None,
                prompt: None,
            }
        );
    }

    #[test]
    fn launcher_fields_cycle_with_tab_and_folder_arrows_cycle_candidates() {
        let mut app = app();
        app.home = "/home/a".into();
        app.set_snapshot(RegistrySnapshot {
            objects: vec![
                project("alpha", "/home/a/alpha"),
                project("beta", "/home/a/beta"),
            ],
            ..RegistrySnapshot::default()
        });
        handle_key(&mut app, key(KeyCode::Char('n')), true);
        let order = [
            LauncherField::Folder,
            LauncherField::Name,
            LauncherField::Prompt,
            LauncherField::Agent,
        ];
        for field in order {
            handle_key(&mut app, key(KeyCode::Tab), true);
            assert_eq!(launcher(&app).field, field);
        }
        handle_key(&mut app, key(KeyCode::BackTab), true);
        assert_eq!(launcher(&app).field, LauncherField::Prompt);
        handle_key(&mut app, key(KeyCode::Tab), true);
        handle_key(&mut app, key(KeyCode::Tab), true);
        assert_eq!(launcher(&app).field, LauncherField::Folder);
        let folder = |app: &App| launcher(app).chosen_folder("/home/a").unwrap().path;
        assert_eq!(folder(&app), "/home/a/alpha");
        assert_eq!(launcher(&app).name, "alpha");
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(folder(&app), "/home/a/beta");
        assert_eq!(launcher(&app).name, "beta", "the suggestion follows");
        handle_key(&mut app, key(KeyCode::Right), true);
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(folder(&app), "/home/a", "no wrap past home");
        handle_key(&mut app, key(KeyCode::Left), true);
        assert_eq!(folder(&app), "/home/a/beta");
        // A typed path no candidate matches is used as is.
        for character in "~/x".chars() {
            handle_key(&mut app, key(KeyCode::Char(character)), true);
        }
        assert!(launcher(&app).custom_folder("/home/a"));
        assert_eq!(folder(&app), "/home/a/x");
        handle_key(&mut app, key(KeyCode::Enter), true);
        let Action::CreateSession {
            folder, project, ..
        } = handle_key(&mut app, key(KeyCode::Enter), true)
        else {
            panic!("⏎ on Name creates");
        };
        assert_eq!(folder, "/home/a/x");
        assert_eq!(project, None);
    }

    #[test]
    fn invalid_launcher_name_keeps_the_overlay_open() {
        let mut app = app();
        app.home = "/home/a".into();
        add_session(&mut app);
        handle_key(&mut app, key(KeyCode::Char('n')), true);
        if let Overlay::Launcher(state) = &mut app.overlay {
            state.field = LauncherField::Name;
            state.name = "ab".into();
            state.name_edited = true;
        }
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert_eq!(launcher(&app).name, "ab");
        assert_eq!(launcher(&app).error.as_deref(), Some(NAME_RULE));
        // A name already used is refused the same way.
        if let Overlay::Launcher(state) = &mut app.overlay {
            state.name = "moon".into();
        }
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert!(
            launcher(&app)
                .error
                .as_deref()
                .is_some_and(|error| error.contains("already used"))
        );
        // Typing clears the error.
        handle_key(&mut app, key(KeyCode::Char('x')), true);
        assert_eq!(launcher(&app).error, None);
    }

    #[test]
    fn settings_rows_change_live_save_on_enter_and_revert_on_esc() {
        for row in SettingsRow::ALL {
            if row == SettingsRow::Agents {
                continue;
            }
            let mut app = app();
            let preferences = app.preferences.clone();
            let theme = app.theme;
            open_settings(&mut app, row, false);
            handle_key(&mut app, key(KeyCode::Right), true);
            if app.preferences == preferences && app.theme == theme {
                handle_key(&mut app, key(KeyCode::Left), true);
            }
            assert!(
                app.preferences != preferences || app.theme != theme,
                "{row:?} changes live"
            );
            assert!(app.settings_unsaved(settings(&app)));
            assert_eq!(handle_key(&mut app, key(KeyCode::Esc), true), Action::None);
            assert!(!app.overlay.is_open());
            assert_eq!(app.preferences, preferences, "{row:?} reverts");
            assert_eq!(app.theme, theme, "{row:?} reverts");
        }
        // ⏎ saves and keeps the overlay open; Esc then has nothing to revert.
        let mut app = app();
        open_settings(&mut app, SettingsRow::Theme, false);
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
        assert_eq!(app.committed_theme, app.theme);
        assert_eq!(app.preferences.theme, app.theme);
        assert!(!app.settings_unsaved(settings(&app)));
        let saved = app.theme;
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.theme, saved);
        // ↑↓ move between rows.
        open_settings(&mut app, SettingsRow::Theme, false);
        handle_key(&mut app, key(KeyCode::Down), true);
        assert_eq!(settings(&app).row, SettingsRow::Rows);
        handle_key(&mut app, key(KeyCode::Up), true);
        assert_eq!(settings(&app).row, SettingsRow::Theme);
    }

    #[test]
    fn saved_midnight_is_a_fifth_theme_choice_and_survives_a_save() {
        let preferences = Preferences {
            theme: Theme::Midnight,
            ..Preferences::default()
        };
        let mut app = App::new(preferences);
        let choices = app.settings_choices(SettingsRow::Theme);
        assert_eq!(choices.len(), 5, "{choices:?}");
        assert_eq!(choices[4], "Midnight");
        open_settings(&mut app, SettingsRow::Theme, false);
        assert_eq!(app.settings_value(settings(&app), SettingsRow::Theme), 4);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
        assert_eq!(app.preferences.theme, Theme::Midnight);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("tui.conf");
        app.preferences.save_to(&path).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("theme=midnight"), "{written}");
    }

    #[test]
    fn settings_agents_enter_sets_up_only_installable_agents() {
        let mut app = app();
        app.set_snapshot(RegistrySnapshot {
            providers: vec![ProviderRecord {
                id: "claude".into(),
                name: "Claude Code".into(),
                installed: false,
                configured: false,
                command: "claude".into(),
            }],
            ..RegistrySnapshot::default()
        });
        for (index, kind) in SessionKind::ALL.iter().enumerate() {
            open_settings(&mut app, SettingsRow::Agents, false);
            if let Overlay::Settings(state) = &mut app.overlay {
                state.agent = index;
            }
            app.status = None;
            let action = handle_key(&mut app, key(KeyCode::Enter), true);
            match kind {
                SessionKind::Shell | SessionKind::Unlock => {
                    assert_eq!(action, Action::None, "{kind:?}");
                    assert!(app.status.is_some(), "{kind:?} explains itself");
                }
                _ => assert_eq!(
                    action,
                    Action::InstallProvider {
                        id: kind.pref_key().into()
                    },
                    "{kind:?}"
                ),
            }
        }
        // ←→ on Agents move the chip.
        open_settings(&mut app, SettingsRow::Agents, false);
        if let Overlay::Settings(state) = &mut app.overlay {
            state.agent = 0;
        }
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(settings(&app).agent, 1);
    }

    #[test]
    fn session_shortcuts_toggle_preview_and_enter_terminal() {
        let mut app = app();
        add_session(&mut app);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('v')), true),
            Action::PersistPreferences
        );
        assert!(!app.preferences.split_preview);
        handle_key(&mut app, key(KeyCode::Tab), true);
        assert!(!app.expanded);
        assert_eq!(app.focus, Focus::Detail);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::EnterTerminal
        );
    }

    #[test]
    fn compact_layout_reserves_numbers_for_the_main_menu() {
        let mut app = app();
        app.focus = Focus::List;
        handle_key_for_layout(&mut app, key(KeyCode::Char('3')), true, true);
        assert_eq!(app.view, View::Agents);
        assert_eq!(app.overlay, Overlay::None);

        app.set_view(View::Sessions);
        handle_key_for_layout(&mut app, key(KeyCode::Char('n')), true, true);
        let before = launcher(&app).kind;
        handle_key_for_layout(&mut app, key(KeyCode::Char('2')), true, true);
        assert_eq!(
            launcher(&app).kind,
            before,
            "digits never pick when compact"
        );
        assert_eq!(launcher(&app).field, LauncherField::Agent);
        handle_key_for_layout(&mut app, key(KeyCode::Char('x')), true, true);
        assert_eq!(launcher(&app).session_kind(), SessionKind::Codex);
        assert_eq!(launcher(&app).field, LauncherField::Name);
    }

    #[test]
    fn content_arrows_never_require_a_top_menu_focus_step() {
        let mut app = app();
        add_session(&mut app);
        app.focus = Focus::List;

        handle_key(&mut app, key(KeyCode::Up), true);
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.selected, 0);

        handle_key(&mut app, key(KeyCode::Down), true);
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn close_asks_first_and_rename_still_uses_a_validated_dialog() {
        let mut app = app();
        add_session(&mut app);
        let target = app.current_session_target().unwrap();

        // Closing stops a live agent: it asks first, and any other key
        // (such as text typed toward the provider) keeps the session.
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('x')), true),
            Action::None
        );
        assert_eq!(
            app.overlay,
            Overlay::ConfirmClose {
                target: target.clone()
            }
        );
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('a')), true),
            Action::None
        );
        assert_eq!(app.overlay, Overlay::None);
        handle_key(&mut app, key(KeyCode::Char('x')), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::CloseSession {
                target: target.clone()
            }
        );
        assert_eq!(app.overlay, Overlay::None);

        // R renames the RMUX id itself (r now sets a title).
        handle_key(&mut app, key(KeyCode::Char('R')), true);
        assert_eq!(
            app.overlay,
            Overlay::RenameSession {
                target: target.clone(),
                value: "moon".into()
            }
        );
        for _ in 0..4 {
            handle_key(&mut app, key(KeyCode::Backspace), true);
        }
        for character in "renamed-session".chars() {
            handle_key(&mut app, key(KeyCode::Char(character)), true);
        }
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::RenameSession {
                target,
                name: "renamed-session".into()
            }
        );
    }

    #[test]
    fn r_sets_a_free_text_title_and_a_asks_for_an_auto_title() {
        let mut app = app();
        add_session(&mut app);
        let target = app.current_session_target().unwrap();

        handle_key(&mut app, key(KeyCode::Char('r')), true);
        assert_eq!(
            app.overlay,
            Overlay::TitleSession {
                target: target.clone(),
                value: String::new()
            }
        );
        // Titles take spaces, capitals and punctuation, unlike RMUX ids.
        for character in "Ship AGK: v2!".chars() {
            handle_key(&mut app, key(KeyCode::Char(character)), true);
        }
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::SetTitle {
                target: target.clone(),
                title: "Ship AGK: v2!".into()
            }
        );
        assert_eq!(app.overlay, Overlay::None);

        // Pasted text is flattened to one line and capped.
        handle_key(&mut app, key(KeyCode::Char('r')), true);
        handle_paste(&mut app, &format!("line one\nline two {}", "x".repeat(80)));
        let Overlay::TitleSession { value, .. } = &app.overlay else {
            panic!("title dialog closed on paste");
        };
        assert!(value.starts_with("line one line two") && value.chars().count() == TITLE_MAX);
        handle_key(&mut app, key(KeyCode::Esc), true);

        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('a')), true),
            Action::AutoTitle { target }
        );
    }

    #[test]
    fn accepting_an_unchanged_title_saves_it_as_manual() {
        let mut app = app();
        add_session(&mut app);
        let mut target = app.current_session_target().unwrap();

        // Nothing to save: no title, and none typed.
        handle_key(&mut app, key(KeyCode::Char('r')), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );

        // An automatic title kept as is is still saved, so it becomes manual.
        target.title = Some("Auto Picked Title".into());
        app.overlay = Overlay::TitleSession {
            value: "Auto Picked Title".into(),
            target: target.clone(),
        };
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::SetTitle {
                target,
                title: "Auto Picked Title".into()
            }
        );
    }

    #[test]
    fn sessions_enter_and_horizontal_arrows_are_direct() {
        let mut app = app();
        add_session(&mut app);

        app.focus = Focus::List;
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::EnterTerminal
        );

        // Left and right walk the four header views (Providers last).
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(app.view, View::Projects);
        assert_eq!(app.focus, Focus::List);

        app.set_view(View::Sessions);
        handle_key(&mut app, key(KeyCode::Left), true);
        assert_eq!(app.view, View::Providers);
        assert_eq!(app.focus, Focus::List);
        handle_key(&mut app, key(KeyCode::Left), true);
        assert_eq!(app.view, View::Agents);

        // In the Settings overlay they change the value instead.
        open_settings(&mut app, SettingsRow::Theme, false);
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(app.view, View::Agents);
        assert!(app.settings_open());
    }

    #[test]
    fn os_enter_lists_conversations_then_supports_new_open_and_delete() {
        let mut app = app();
        add_os_agent(&mut app);
        app.set_view(View::Os);

        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert_eq!(
            app.os_conversations
                .as_ref()
                .map(|context| context.agent_id.as_str()),
            Some("research-agent")
        );

        handle_key(&mut app, key(KeyCode::Char('n')), true);
        for character in "weekly".chars() {
            handle_key(&mut app, key(KeyCode::Char(character)), true);
        }
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::OpenAgent {
                id: "research-agent".into(),
                session: "operator-research-agent-weekly".into(),
            }
        );

        app.overlay = Overlay::None;
        app.snapshot.runtimes.push(RuntimeRecord {
            archived_at: None,
            signal: None,
            seen_at: None,
            signal_stamp: None,
            external: None,
            source: Default::default(),
            id: "runtime-weekly".into(),
            name: "operator-research-agent-weekly".into(),
            title: None,
            kind: "hermes".into(),
            environment: "operator".into(),
            client: None,
            project: None,
            mission: None,
            native_session: None,
            hermes_profile: None,
            rmux_session: "operator-research-agent-weekly".into(),
            cwd: "/work".into(),
            status: "running".into(),
            created_at: 1.0,
            last_activity: 2.0,
            tokens: 0,
            model_usage: Vec::new(),
            managed: true,
            live: true,
        });
        let target = app
            .current_os_conversation_target()
            .expect("OS conversation");
        handle_key(&mut app, key(KeyCode::Char('x')), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('y')), true),
            Action::CloseSession { target }
        );

        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::EnterTerminal
        );
        assert_eq!(app.view, View::Sessions);
    }

    #[test]
    fn enter_resumes_only_what_the_row_and_pane_promise() {
        let mut app = app();
        add_session(&mut app);
        let mut snapshot = app.snapshot.clone();
        snapshot.runtimes[0].live = false;
        snapshot.runtimes[0].managed = true;
        snapshot.runtimes[0].native_session = None;
        snapshot.runtimes[0].status = "interrupted".into();
        app.set_snapshot(snapshot.clone());
        assert!(!app.current_session().unwrap().resumable());
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        snapshot.runtimes[0].native_session = Some("native-1".into());
        app.set_snapshot(snapshot);
        assert!(app.current_session().unwrap().resumable());
        assert!(matches!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::ResumeConversation { .. }
        ));
    }

    #[test]
    fn quitting_needs_a_second_key_so_stray_typing_cannot_drop_agk() {
        let mut app = app();
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('q')), true),
            Action::None
        );
        assert_eq!(app.overlay, Overlay::ConfirmQuit);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('u')), true),
            Action::None
        );
        assert_eq!(app.overlay, Overlay::None);

        handle_key(&mut app, key(KeyCode::Char('q')), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('q')), true),
            Action::Quit
        );
    }

    #[test]
    fn appearance_can_customize_the_theme_on_screen_and_cycle_color_depth() {
        let mut app = app();
        app.theme = Theme::ClaudeDark;
        app.committed_theme = Theme::ClaudeDark;
        open_settings(&mut app, SettingsRow::Theme, false);

        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('c')), true),
            Action::None
        );
        assert_eq!(app.theme, Theme::Custom);
        assert!(matches!(app.overlay, Overlay::CustomTheme { .. }));
        assert_eq!(
            app.preferences.custom_colors.accent.color(),
            Theme::ClaudeDark.palette().accent
        );

        open_settings(&mut app, SettingsRow::Theme, false);
        let before = app.preferences.color_mode;
        handle_key(&mut app, key(KeyCode::Char('d')), true);
        assert_ne!(app.preferences.color_mode, before, "d changes live");
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
    }

    #[test]
    fn live_sessions_started_outside_agk_can_be_closed_but_synced_history_cannot() {
        let mut app = app();
        add_session(&mut app);
        app.snapshot.runtimes[0].managed = false;
        let target = app.current_session_target().unwrap();
        handle_key(&mut app, key(KeyCode::Char('x')), true);
        assert_eq!(app.overlay, Overlay::ConfirmClose { target });

        app.overlay = Overlay::None;
        app.snapshot.runtimes[0].live = false;
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('x')), true),
            Action::None
        );
        assert_eq!(app.overlay, Overlay::None);
        assert!(
            app.status
                .as_deref()
                .is_some_and(|status| status.contains("preserved"))
        );
    }
    #[test]
    fn launcher_letters_and_digits_pick_the_same_kinds_and_move_to_name() {
        for (index, expected) in SessionKind::ALL.iter().enumerate() {
            let digit = char::from(b'1' + index as u8);
            for choice in [digit, LAUNCHER_LETTERS[index]] {
                let mut app = app();
                handle_key(&mut app, key(KeyCode::Char('n')), true);
                handle_key(&mut app, key(KeyCode::Char(choice)), true);
                assert_eq!(launcher(&app).session_kind(), *expected, "{choice}");
                assert_eq!(launcher(&app).field, LauncherField::Name, "{choice}");
            }
        }
        // On the Name field letters type.
        let mut app = app();
        handle_key(&mut app, key(KeyCode::Char('n')), true);
        handle_key(&mut app, key(KeyCode::Char('h')), true);
        let name = launcher(&app).name.clone();
        handle_key(&mut app, key(KeyCode::Char('c')), true);
        assert_eq!(launcher(&app).session_kind(), SessionKind::Hermes);
        assert_eq!(launcher(&app).name, format!("{name}c"));
    }

    #[test]
    fn digits_switch_views_and_never_create_sessions() {
        let cases = [
            ('1', View::Sessions),
            ('2', View::Projects),
            ('3', View::Agents),
            ('4', View::Os),
            ('5', View::Mcp),
            ('6', View::Skills),
            ('7', View::Rules),
        ];
        for compact in [false, true] {
            for (character, view) in cases {
                let mut app = app();
                add_session(&mut app);
                app.focus = Focus::List;
                handle_key_for_layout(&mut app, key(KeyCode::Char(character)), true, compact);
                assert_eq!(app.view, view, "{character} compact={compact}");
                assert_eq!(app.overlay, Overlay::None, "{character} compact={compact}");
            }
        }
        // `3` reopens the Library at the last section used.
        let mut app = app();
        app.set_view(View::Rules);
        app.set_view(View::Sessions);
        handle_key(&mut app, key(KeyCode::Char('3')), true);
        assert_eq!(app.view, View::Rules);
    }

    #[test]
    fn z_hides_the_list_while_typing_and_persists() {
        let mut app = app();
        add_session(&mut app);
        assert!(!app.preferences.hide_list_while_typing);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('z')), true),
            Action::PersistPreferences
        );
        assert!(app.preferences.hide_list_while_typing);
        let size = ratatui::layout::Size::new(120, 30);
        let typing = crate::layout::frame_layout(
            size,
            View::Sessions,
            crate::model::Mode::Terminal,
            Focus::Detail,
            true,
            app.preferences.hide_list_while_typing,
        );
        assert_eq!((typing.pane.x, typing.pane.width), (1, 118));
        let listing = crate::layout::frame_layout(
            size,
            View::Sessions,
            crate::model::Mode::Control,
            Focus::List,
            true,
            app.preferences.hide_list_while_typing,
        );
        assert_eq!(listing.list.width, 48, "the list stays in LIST mode");
        // Settings toggles it back live; ⏎ saves.
        open_settings(&mut app, SettingsRow::WhileTyping, false);
        handle_key(&mut app, key(KeyCode::Char('z')), true);
        assert!(!app.preferences.hide_list_while_typing);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
    }

    #[test]
    fn r_is_title_everywhere_and_f5_is_the_only_rescan() {
        for view in [View::Projects, View::Agents, View::Mcp] {
            let mut app = app();
            app.set_view(view);
            assert_eq!(
                handle_key(&mut app, key(KeyCode::Char('r')), true),
                Action::None
            );
            assert_eq!(
                app.status.as_deref(),
                Some("r sets a session title · F5 rescans")
            );
        }
        for view in [
            View::Sessions,
            View::Projects,
            View::Agents,
            View::Os,
            View::Mcp,
            View::Skills,
            View::Rules,
        ] {
            let mut app = app();
            app.set_view(view);
            assert_eq!(
                handle_key(&mut app, key(KeyCode::F(5)), true),
                Action::Refresh
            );
        }
    }

    #[test]
    fn appearance_letters_work_in_both_cases() {
        for letter in ['c', 'C'] {
            let mut app = app();
            app.theme = Theme::AgentikDark;
            open_settings(&mut app, SettingsRow::Theme, false);
            handle_key(&mut app, key(KeyCode::Char(letter)), true);
            assert!(
                matches!(app.overlay, Overlay::CustomTheme { .. }),
                "{letter}"
            );
        }
        for letter in ['e', 'E'] {
            let mut app = app();
            open_settings(&mut app, SettingsRow::Theme, false);
            app.theme = Theme::Custom;
            handle_key(&mut app, key(KeyCode::Char(letter)), true);
            assert!(
                matches!(app.overlay, Overlay::CustomTheme { .. }),
                "{letter}"
            );
        }
        for letter in ['d', 'D'] {
            let mut app = app();
            open_settings(&mut app, SettingsRow::Theme, false);
            let before = app.preferences.color_mode;
            handle_key(&mut app, key(KeyCode::Char(letter)), true);
            assert_ne!(app.preferences.color_mode, before, "{letter}");
        }
    }

    #[test]
    fn library_tab_cycles_sections_and_keeps_conversation_flows() {
        let mut app = app();
        add_os_agent(&mut app);
        handle_key(&mut app, key(KeyCode::Char('3')), true);
        let mut seen = vec![app.view];
        for _ in 0..5 {
            handle_key(&mut app, key(KeyCode::Tab), true);
            seen.push(app.view);
        }
        assert_eq!(
            seen,
            [
                View::Agents,
                View::Os,
                View::Mcp,
                View::Skills,
                View::Rules,
                View::Agents
            ]
        );
        handle_key(&mut app, key(KeyCode::BackTab), true);
        assert_eq!(app.view, View::Rules);
        assert_eq!(app.focus, Focus::List);
        // PgDn reaches the detail without leaving the list.
        handle_key(&mut app, key(KeyCode::PageDown), true);
        assert_eq!(app.detail_scroll, 8);
        assert_eq!(app.focus, Focus::List);
        // Enter in Agents still lists conversations; n, x and Esc still work.
        app.set_view(View::Agents);
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert!(app.agent_conversations.is_some());
        handle_key(&mut app, key(KeyCode::Char('n')), true);
        assert!(matches!(app.overlay, Overlay::NewAgentConversation { .. }));
        handle_key(&mut app, key(KeyCode::Esc), true);
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert!(app.agent_conversations.is_none());
        // Tab inside a conversation list leaves it, exactly as Esc would.
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert!(app.agent_conversations.is_some());
        handle_key(&mut app, key(KeyCode::Tab), true);
        assert_eq!(app.view, View::Os);
        assert!(app.agent_conversations.is_none());
    }

    #[test]
    fn settings_esc_reverts_a_preview_then_closes() {
        let mut app = app();
        app.set_view(View::Projects);
        handle_key(&mut app, key(KeyCode::Char(',')), true);
        assert!(app.settings_open());
        let committed = app.committed_theme;
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_ne!(app.theme, committed);
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.theme, committed);
        assert_eq!(app.view, View::Projects);
        assert!(!app.overlay.is_open());
        assert_eq!(app.status.as_deref(), Some("Settings reverted"));
    }

    #[test]
    fn palette_quit_asks_like_q() {
        let mut app = app();
        app.overlay = Overlay::Palette {
            query: "quit".into(),
            selected: 0,
        };
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert_eq!(app.overlay, Overlay::ConfirmQuit);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('q')), true),
            Action::Quit
        );
        let items = palette_items(&app, "quit");
        assert_eq!(items[0].hint, "q q");
    }

    fn run_palette(app: &mut App, label: &str) -> Action {
        let items = palette_items(app, "");
        let selected = items
            .iter()
            .position(|item| item.label == label)
            .unwrap_or_else(|| panic!("{label}"));
        app.overlay = Overlay::Palette {
            query: String::new(),
            selected,
        };
        handle_key(app, key(KeyCode::Enter), true)
    }

    #[test]
    fn palette_session_actions_call_the_same_paths_as_keys() {
        for (label, letter) in [
            ("Set title…", 'r'),
            ("Rename session id…", 'R'),
            ("Close and archive…", 'x'),
            ("Auto-title with the local model", 'a'),
            ("Open and type", '\n'),
        ] {
            let mut by_key = app();
            add_session(&mut by_key);
            let code = if letter == '\n' {
                KeyCode::Enter
            } else {
                KeyCode::Char(letter)
            };
            let key_action = handle_key(&mut by_key, key(code), true);
            let mut by_palette = app();
            add_session(&mut by_palette);
            let palette_action = run_palette(&mut by_palette, label);
            assert_eq!(palette_action, key_action, "{label}");
            assert_eq!(by_palette.overlay, by_key.overlay, "{label}");
        }
        // Hints come from the keymap table.
        let mut app = app();
        add_session(&mut app);
        let items = palette_items(&app, "");
        let hint = |label: &str| {
            items
                .iter()
                .find(|item| item.label == label)
                .unwrap()
                .hint
                .clone()
        };
        assert_eq!(hint("Set title…"), "r");
        assert_eq!(hint("Rescan"), "F5");
        assert_eq!(hint("Keys"), "?");
        // Themes are not listed for an empty query; "theme" lists them all.
        assert!(items.iter().all(|item| item.group != "Themes"));
        let themes = palette_items(&app, "theme");
        assert_eq!(
            themes.iter().filter(|item| item.group == "Themes").count(),
            Theme::ALL.len()
        );
        // A theme entry commits like ⏎ in Settings.
        let query = "agentik light";
        let selected = palette_selectable(&palette_items(&app, query))
            .iter()
            .position(|item| item.label == "Theme: Agentik Light")
            .unwrap();
        app.overlay = Overlay::Palette {
            query: query.into(),
            selected,
        };
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
        assert_eq!(app.committed_theme, Theme::AgentikLight);
    }

    /// The fixture app for a keymap context, or `None` for contexts handled
    /// outside input.rs (typing, mouse).
    fn context_app(ctx: u32) -> Option<App> {
        let mut app = app();
        app.home = "/home/test".into();
        add_two_sessions(&mut app);
        app.theme = Theme::AgentikDark;
        app.committed_theme = Theme::AgentikDark;
        match ctx {
            keymap::SESSIONS => {}
            keymap::PROJECTS => app.set_view(View::Projects),
            keymap::LIBRARY => app.set_view(View::Mcp),
            keymap::ARCHIVE => {
                let mut rows = app.snapshot.runtimes.clone();
                for row in &mut rows {
                    row.live = false;
                    row.archived_at = Some(1.0);
                    row.name = format!("old-{}", row.name);
                }
                app.set_archived(rows);
                app.set_view(View::Archive);
            }
            keymap::SETTINGS => {
                open_settings(&mut app, SettingsRow::Theme, false);
            }
            keymap::LAUNCHER => {
                open_launcher(&mut app);
            }
            keymap::PALETTE => {
                app.overlay = Overlay::Palette {
                    query: String::new(),
                    selected: 0,
                }
            }
            keymap::SEARCH => {
                app.overlay = Overlay::Search {
                    value: "moon".into(),
                    original: String::new(),
                }
            }
            keymap::CONFIRM => app.overlay = Overlay::ConfirmQuit,
            keymap::FIELD => {
                app.overlay = Overlay::TitleSession {
                    target: app.current_session_target().unwrap(),
                    value: "Moon".into(),
                }
            }
            keymap::KEYSHEET => app.overlay = Overlay::KeySheet { scroll: 0 },
            keymap::EDITOR => {
                let colors = app.preferences.custom_colors;
                app.overlay = Overlay::CustomTheme {
                    original: colors,
                    working: colors,
                    selected: 0,
                    value: colors.get(0).hex(),
                    fresh: true,
                    back: None,
                };
            }
            _ => return None,
        }
        Some(app)
    }

    fn add_two_sessions(app: &mut App) {
        add_session(app);
        let mut snapshot = app.snapshot.clone();
        let mut second = snapshot.runtimes[0].clone();
        second.id = "runtime-sun".into();
        second.name = "sun".into();
        second.created_at = 0.5;
        snapshot.runtimes.push(second);
        snapshot.providers = vec![crate::data::ProviderRecord {
            id: "codex".into(),
            name: "Codex".into(),
            installed: true,
            configured: false,
            command: "codex".into(),
        }];
        app.set_snapshot(snapshot);
        app.set_library(LibrarySnapshot {
            mcp_servers: (0..3)
                .map(|index| mcp(&format!("server-{index}"), "configured"))
                .collect(),
            read_at: app.now(),
            ..LibrarySnapshot::default()
        });
    }

    #[test]
    fn keymap_matches_dispatch() {
        use keymap::Cmd;
        let contexts = [
            keymap::SESSIONS,
            keymap::PROJECTS,
            keymap::LIBRARY,
            keymap::ARCHIVE,
            keymap::SETTINGS,
            keymap::LAUNCHER,
            keymap::PALETTE,
            keymap::SEARCH,
            keymap::CONFIRM,
            keymap::FIELD,
            keymap::KEYSHEET,
            keymap::EDITOR,
        ];
        let mut checked = 0;
        let mut seen = std::collections::HashSet::new();
        for binding in keymap::KEYMAP {
            for ctx in contexts
                .iter()
                .copied()
                .filter(|ctx| binding.ctx & ctx != 0)
            {
                for sequence in keymap::parse_keys(binding.keys) {
                    let Some(mut app) = context_app(ctx) else {
                        continue;
                    };
                    if binding.cmd == Cmd::ThemeEdit {
                        app.theme = Theme::Custom;
                    }
                    if ctx == keymap::SETTINGS && binding.cmd == Cmd::Install {
                        open_settings(&mut app, SettingsRow::Agents, false);
                    }
                    if ctx == keymap::SETTINGS && binding.cmd == Cmd::HideList {
                        open_settings(&mut app, SettingsRow::WhileTyping, false);
                    }
                    if ctx == keymap::LAUNCHER
                        && let Overlay::Launcher(state) = &mut app.overlay
                    {
                        state.field = match binding.cmd {
                            Cmd::FolderPick => LauncherField::Folder,
                            _ => LauncherField::Agent,
                        };
                    }
                    if binding.cmd == Cmd::Back && ctx & keymap::CONTROL != 0 {
                        app.query = "moon".into();
                    }
                    let before_view = app.view;
                    let before_selected = app.selected;
                    let before_theme = app.theme;
                    let before_overlay = app.overlay.clone();
                    let before_split = app.preferences.split_preview;
                    let before_hide = app.preferences.hide_list_while_typing;
                    let before_depth = app.preferences.color_mode;
                    let mut action = Action::None;
                    for key in &sequence {
                        action = handle_key(&mut app, *key, true);
                    }
                    let label = format!("{:?} {:?} ctx {ctx}", binding.cmd, binding.keys);
                    let settings_row = match &app.overlay {
                        Overlay::Settings(state) => Some((state.row, state.scroll)),
                        _ => None,
                    };
                    let launcher = match &app.overlay {
                        Overlay::Launcher(state) => Some(state.as_ref().clone()),
                        _ => None,
                    };
                    let ok = match binding.cmd {
                        Cmd::Open if ctx == keymap::SESSIONS => action == Action::EnterTerminal,
                        Cmd::Open if ctx == keymap::PROJECTS => {
                            app.focus == Focus::Detail || app.view == View::Sessions
                        }
                        Cmd::Open => app.focus == Focus::Detail,
                        Cmd::NextSection => app.view == View::Skills,
                        Cmd::Select if ctx == keymap::SETTINGS => {
                            settings_row.is_some_and(|(row, _)| row == SettingsRow::Rows)
                        }
                        Cmd::Select if ctx == keymap::PALETTE || ctx == keymap::EDITOR => {
                            app.overlay != before_overlay
                        }
                        Cmd::Select if ctx & keymap::CONTROL != 0 => {
                            app.selected != before_selected || app.visible_len() < 2
                        }
                        Cmd::PickAgent => launcher.is_some() && app.overlay != before_overlay,
                        Cmd::FolderPick => launcher.is_some_and(|state| state.folder == 1),
                        Cmd::Field => {
                            launcher.is_some_and(|state| state.field == LauncherField::Folder)
                        }
                        Cmd::Scroll => app.overlay != before_overlay,
                        Cmd::Install => matches!(action, Action::InstallProvider { .. }),
                        Cmd::New => matches!(app.overlay, Overlay::Launcher(_)),
                        Cmd::Title => matches!(app.overlay, Overlay::TitleSession { .. }),
                        Cmd::AutoTitle => matches!(action, Action::AutoTitle { .. }),
                        Cmd::RenameId => matches!(app.overlay, Overlay::RenameSession { .. }),
                        Cmd::Close => matches!(app.overlay, Overlay::ConfirmClose { .. }),
                        Cmd::Filter => matches!(app.overlay, Overlay::Search { .. }),
                        Cmd::Rescan => action == Action::Refresh,
                        Cmd::Palette => matches!(app.overlay, Overlay::Palette { .. }),
                        Cmd::Keys => matches!(app.overlay, Overlay::KeySheet { .. }),
                        Cmd::TogglePreview => app.preferences.split_preview != before_split,
                        Cmd::HideList => app.preferences.hide_list_while_typing != before_hide,
                        Cmd::ViewSessions => app.view == View::Sessions,
                        Cmd::ViewProjects => app.view == View::Projects,
                        Cmd::ViewLibrary => app.view.is_library(),
                        Cmd::ViewProviders => app.view == View::Providers,
                        Cmd::ViewSection => app.view.is_library() && app.view != View::Agents,
                        Cmd::PrevNextView => app.view != before_view,
                        Cmd::Settings => {
                            settings_row.is_some_and(|(row, _)| row == SettingsRow::Theme)
                        }
                        Cmd::Health => settings_row.is_some_and(|(_, scroll)| scroll == u16::MAX),
                        Cmd::Archive if ctx == keymap::ARCHIVE => app.view == View::Sessions,
                        Cmd::Archive => app.view == View::Archive,
                        Cmd::Copy => matches!(action, Action::Copy { .. }),
                        Cmd::Restore => matches!(action, Action::RestoreSession { .. }),
                        Cmd::Back if ctx == keymap::SETTINGS => app.overlay == Overlay::None,
                        Cmd::Back => app.query.is_empty(),
                        Cmd::Reload => action == Action::Reload,
                        Cmd::Quit => action == Action::Quit,
                        Cmd::Change => app.theme != before_theme,
                        Cmd::Save => action == Action::PersistPreferences,
                        Cmd::ThemeCustomize | Cmd::ThemeEdit => {
                            matches!(app.overlay, Overlay::CustomTheme { .. })
                        }
                        Cmd::ColorDepth => app.preferences.color_mode != before_depth,
                        Cmd::Confirm => app.overlay != before_overlay || action != Action::None,
                        Cmd::Cancel => app.overlay == Overlay::None,
                        // Nobody needs you in the fixture: it only says so.
                        Cmd::NextNeedsYou => {
                            app.status.as_deref() == Some("No session needs you")
                                && app.selected == before_selected
                        }
                        _ => true,
                    };
                    assert!(ok, "{label}: action {action:?}, overlay {:?}", app.overlay);
                    seen.insert(format!("{:?}", binding.cmd));
                    checked += 1;
                }
            }
        }
        // Every step-2 command is driven at least once.
        for cmd in [
            "Archive",
            "Copy",
            "Restore",
            "Field",
            "FolderPick",
            "Health",
            "Settings",
            "NextNeedsYou",
        ] {
            assert!(seen.contains(cmd), "{cmd} was never driven");
        }
        assert!(checked > 70, "only {checked} bindings checked");
    }

    // ------------------------------------------------------- step 3

    fn ask(app: &mut App, name: &str, state: crate::data::SignalState, reason: &str, at: f64) {
        let mut snapshot = app.snapshot.clone();
        for runtime in &mut snapshot.runtimes {
            if runtime.name == name {
                runtime.signal = Some(crate::data::Signal {
                    state,
                    reason: reason.into(),
                    at,
                    source: "claude".into(),
                });
            }
        }
        app.set_snapshot(snapshot);
    }

    /// Four live sessions, in list order a b c d.
    fn four_sessions() -> App {
        let mut app = app();
        app.clock = Some(1_000.0);
        add_session(&mut app);
        let mut snapshot = app.snapshot.clone();
        let template = snapshot.runtimes[0].clone();
        snapshot.runtimes = ["a", "b", "c", "d"]
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let mut runtime = template.clone();
                runtime.id = format!("runtime-{name}");
                runtime.name = (*name).into();
                runtime.rmux_session = (*name).into();
                runtime.created_at = 10.0 - index as f64;
                runtime
            })
            .collect();
        app.set_snapshot(snapshot);
        app
    }

    fn selected_name(app: &App) -> String {
        app.current_session().unwrap().name.clone()
    }

    #[test]
    fn palette_needs_you_group_lists_the_longest_waiting_first() {
        use crate::data::SignalState;
        let mut app = four_sessions();
        ask(&mut app, "b", SignalState::Attention, "done", 990.0);
        ask(
            &mut app,
            "d",
            SignalState::Waiting,
            "allow Bash(git push)?",
            880.0,
        );
        let items = palette_items(&app, "");
        let needs = items
            .iter()
            .filter(|item| item.group == "Needs you")
            .collect::<Vec<_>>();
        assert_eq!(needs.len(), 2);
        assert_eq!(needs[0].label, "◆ d · asks: allow Bash(git push)?");
        assert_eq!(needs[0].hint, "2m");
        assert_eq!(needs[1].label, "◆ b · done, unread");
        assert_eq!(needs[1].hint, "now");
        assert_eq!(items[0].group, "Needs you");
        assert!(items[2].group.starts_with("This session · "));
        // A read turn end leaves the group.
        app.mark_seen("runtime-b");
        let items = palette_items(&app, "");
        assert_eq!(
            items
                .iter()
                .filter(|item| item.group == "Needs you")
                .count(),
            1
        );
    }

    #[test]
    fn space_jumps_to_the_next_session_needing_you_and_wraps() {
        use crate::data::SignalState;
        let mut app = four_sessions();
        ask(&mut app, "b", SignalState::Waiting, "allow a tool?", 900.0);
        ask(&mut app, "d", SignalState::Attention, "done", 950.0);
        app.select_index(0);
        let space = key(KeyCode::Char(' '));
        assert_eq!(handle_key(&mut app, space, true), Action::None);
        assert_eq!(selected_name(&app), "b");
        handle_key(&mut app, space, true);
        assert_eq!(selected_name(&app), "d");
        // Wraps.
        handle_key(&mut app, space, true);
        assert_eq!(selected_name(&app), "b");
        assert_eq!(
            app.mode,
            crate::model::Mode::Control,
            "a jump never enters typing"
        );
        // From Projects and the Library, Space comes back to Sessions.
        for view in [View::Projects, View::Mcp] {
            app.set_view(view);
            handle_key(&mut app, space, true);
            assert_eq!(app.view, View::Sessions);
            assert!(["b", "d"].contains(&selected_name(&app).as_str()));
        }
        // The single candidate: it says so.
        let mut app = four_sessions();
        ask(&mut app, "c", SignalState::Waiting, "allow a tool?", 900.0);
        app.select_index(2);
        app.status = None;
        handle_key(&mut app, space, true);
        assert_eq!(selected_name(&app), "c");
        assert_eq!(app.status.as_deref(), Some("c is the only one"));
    }

    #[test]
    fn space_with_nobody_waiting_only_says_so() {
        let mut app = four_sessions();
        app.select_index(1);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char(' ')), true),
            Action::None
        );
        assert_eq!(app.status.as_deref(), Some("No session needs you"));
        assert_eq!(selected_name(&app), "b");
        assert_eq!(app.overlay, Overlay::None);
    }

    #[test]
    fn space_reports_sessions_hidden_by_the_filter() {
        use crate::data::SignalState;
        let mut app = four_sessions();
        ask(&mut app, "d", SignalState::Waiting, "allow a tool?", 900.0);
        let mut snapshot = app.snapshot.clone();
        snapshot.runtimes[0].title = Some("Apollo".into());
        app.set_snapshot(snapshot);
        app.query = "apollo".into();
        assert_eq!(app.visible_len(), 1);
        handle_key(&mut app, key(KeyCode::Char(' ')), true);
        assert_eq!(
            app.status.as_deref(),
            Some("1 needs you outside the filter · esc clears it")
        );
        assert_eq!(selected_name(&app), "a");
        ask(&mut app, "c", SignalState::Waiting, "allow a tool?", 910.0);
        handle_key(&mut app, key(KeyCode::Char(' ')), true);
        assert_eq!(
            app.status.as_deref(),
            Some("2 need you outside the filter · esc clears it")
        );
    }

    #[test]
    fn space_types_inside_overlays_and_typing() {
        use crate::data::SignalState;
        let mut app = four_sessions();
        ask(&mut app, "d", SignalState::Waiting, "allow a tool?", 900.0);
        app.select_index(0);
        let space = key(KeyCode::Char(' '));
        // The palette query.
        app.overlay = Overlay::Palette {
            query: "ab".into(),
            selected: 0,
        };
        handle_key(&mut app, space, true);
        assert!(
            matches!(&app.overlay, Overlay::Palette { query, .. } if query == "ab "),
            "{:?}",
            app.overlay
        );
        assert_eq!(selected_name(&app), "a");
        // The launcher Name field.
        app.overlay = Overlay::None;
        open_launcher(&mut app);
        if let Overlay::Launcher(state) = &mut app.overlay {
            state.field = LauncherField::Name;
            state.name = "my".into();
        }
        handle_key(&mut app, space, true);
        assert!(
            matches!(app.overlay, Overlay::Launcher(_)),
            "{:?}",
            app.overlay
        );
        assert_eq!(launcher(&app).field, LauncherField::Name);
        assert_ne!(app.status.as_deref(), Some("No session needs you"));
        assert_eq!(selected_name(&app), "a");
        // TYPING never reaches this dispatcher: main.rs forwards every key
        // but ctrl-g to the agent (pinned by `space_in_typing_goes_to_the_agent`).
    }

    #[test]
    fn settings_alert_row_changes_live_and_reverts() {
        use crate::theme::AlertMode;
        let mut app = app();
        assert_eq!(app.preferences.alert, AlertMode::Off);
        open_settings(&mut app, SettingsRow::Alert, false);
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(app.preferences.alert, AlertMode::Bell, "live");
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.preferences.alert, AlertMode::Off, "esc reverts");
        assert_eq!(app.overlay, Overlay::None);

        open_settings(&mut app, SettingsRow::Alert, false);
        handle_key(&mut app, key(KeyCode::Right), true);
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(app.preferences.alert, AlertMode::Notification);
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(
            app.preferences.alert,
            AlertMode::Notification,
            "no wrap past the end"
        );
        handle_key(&mut app, key(KeyCode::Left), true);
        assert_eq!(app.preferences.alert, AlertMode::Bell);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
        assert_eq!(app.preferences.alert, AlertMode::Bell);
        // The row sits between Resize session and Agents.
        let rows = SettingsRow::ALL;
        let at = rows
            .iter()
            .position(|row| *row == SettingsRow::Alert)
            .unwrap();
        assert_eq!(rows[at - 1], SettingsRow::ResizeSession);
        assert_eq!(rows[at + 1], SettingsRow::Agents);
    }

    #[test]
    fn session_actions_wait_for_the_first_fresh_snapshot() {
        use crate::data::SignalState;
        let mut app = four_sessions();
        ask(&mut app, "d", SignalState::Waiting, "allow a tool?", 900.0);
        app.select_index(0);
        app.data = crate::model::DataSource::Cached { saved_at: 900.0 };
        for code in [
            KeyCode::Enter,
            KeyCode::Char('x'),
            KeyCode::Char('r'),
            KeyCode::Char('a'),
            KeyCode::Char('R'),
            KeyCode::Char(' '),
        ] {
            app.status = None;
            assert_eq!(
                handle_key(&mut app, key(code), true),
                Action::None,
                "{code:?}"
            );
            assert_eq!(app.overlay, Overlay::None, "{code:?}");
            assert_eq!(app.status.as_deref(), Some(STILL_READING), "{code:?}");
            assert_eq!(selected_name(&app), "a", "{code:?}");
        }
        // A palette session row.
        let items = palette_items(&app, "");
        let row = items
            .iter()
            .position(|item| matches!(item.command, Some(PaletteCommand::Session(_))))
            .unwrap();
        app.status = None;
        app.overlay = Overlay::Palette {
            query: String::new(),
            selected: row,
        };
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert_eq!(app.status.as_deref(), Some(STILL_READING));
        // Fresh data: the same keys work.
        app.overlay = Overlay::None;
        app.data = crate::model::DataSource::Fresh {
            at: std::time::Instant::now(),
        };
        app.select_index(0);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::EnterTerminal
        );
    }

    #[test]
    fn busy_rows_refuse_a_second_action() {
        let mut app = app();
        add_session(&mut app);
        app.busy.insert("moon".into(), "closing");
        for code in [
            KeyCode::Char('x'),
            KeyCode::Char('r'),
            KeyCode::Char('a'),
            KeyCode::Char('R'),
            KeyCode::Enter,
        ] {
            app.status = None;
            app.overlay = Overlay::None;
            assert_eq!(
                handle_key(&mut app, key(code), true),
                Action::None,
                "{code:?}"
            );
            assert_eq!(app.overlay, Overlay::None, "{code:?}");
            assert_eq!(
                app.status.as_deref(),
                Some("moon is still closing"),
                "{code:?}"
            );
        }
        assert_eq!(run_palette(&mut app, "Set title…"), Action::None);
        assert_eq!(app.status.as_deref(), Some("moon is still closing"));
        // A launch placeholder is busy until the real row lands.
        let mut app = super::tests::app();
        app.add_launch_placeholder(SessionKind::Shell, "fresh", "/work", None);
        assert_eq!(app.selected_session_name(), Some("fresh"));
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('x')), true),
            Action::None
        );
        assert_eq!(app.status.as_deref(), Some("fresh is still starting"));
    }

    fn archived_app() -> App {
        let mut app = app();
        add_two_sessions(&mut app);
        let mut first = app.snapshot.runtimes[0].clone();
        first.id = "runtime-old".into();
        first.name = "old".into();
        first.rmux_session = "mission-old-claude".into();
        first.native_session = Some("abc".into());
        first.live = false;
        first.archived_at = Some(10.0);
        let mut second = first.clone();
        second.id = "runtime-older".into();
        second.name = "older".into();
        second.rmux_session = "mission-older".into();
        second.native_session = None;
        app.snapshot.archived_count = 2;
        app.set_archived(vec![first, second]);
        app
    }

    #[test]
    fn capital_a_toggles_the_archive_and_esc_leaves_it() {
        let mut app = archived_app();
        app.select_index(1);
        let selected = app.selected_session_name().map(str::to_owned);
        handle_key(&mut app, key(KeyCode::Char('A')), true);
        assert_eq!(app.view, View::Archive);
        handle_key(&mut app, key(KeyCode::Char('A')), true);
        assert_eq!(app.view, View::Sessions);
        assert_eq!(app.selected_session_name().map(str::to_owned), selected);
        // Esc clears a filter first, then leaves.
        handle_key(&mut app, key(KeyCode::Char('A')), true);
        app.query = "old".into();
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.view, View::Archive);
        assert!(app.query.is_empty());
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.view, View::Sessions);
        assert_eq!(app.selected_session_name().map(str::to_owned), selected);
    }

    #[test]
    fn archive_refuses_actions_that_need_a_live_row() {
        let mut app = archived_app();
        app.set_view(View::Archive);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('x')), true),
            Action::None
        );
        assert_eq!(app.status.as_deref(), Some("Already archived"));
        for letter in ['r', 'a', 'R'] {
            app.status = None;
            assert_eq!(
                handle_key(&mut app, key(KeyCode::Char(letter)), true),
                Action::None
            );
            assert_eq!(
                app.status.as_deref(),
                Some("Restore the session first (⏎)"),
                "{letter}"
            );
            assert_eq!(app.overlay, Overlay::None);
        }
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('y')), true),
            Action::Copy {
                text: "mission-old-claude".into()
            }
        );
        let Action::RestoreSession { target } = handle_key(&mut app, key(KeyCode::Enter), true)
        else {
            panic!("⏎ restores");
        };
        assert_eq!(target.name, "old");
        assert_eq!(target.id, "runtime-old");
    }

    #[test]
    fn y_copies_the_selected_library_name() {
        let mut app = app();
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('3')), true),
            Action::None
        );
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('y')), true),
            Action::None
        );
        assert_eq!(app.status.as_deref(), Some("Nothing selected"));
        add_os_agent(&mut app);
        let mut library = app.library.clone().unwrap();
        library.mcp_servers = vec![mcp("dashlane", "configured")];
        library.skills = vec![crate::data::SkillEntry {
            name: "triage".into(),
            sources: Vec::new(),
            description: None,
        }];
        library.rules = vec![crate::data::RuleRecord {
            id: "no-force-push".into(),
            title: "No force push".into(),
            content: String::new(),
            providers: Vec::new(),
            enabled: true,
            source: String::new(),
        }];
        app.set_library(library);
        for (view, text) in [
            (View::Agents, "research-agent"),
            (View::Os, "research-os@1.0.0"),
            (View::Mcp, "dashlane"),
            (View::Skills, "triage"),
            (View::Rules, "no-force-push"),
        ] {
            app.set_view(view);
            for focus in [Focus::List, Focus::Detail] {
                app.focus = focus;
                assert_eq!(
                    handle_key(&mut app, key(KeyCode::Char('y')), true),
                    Action::Copy { text: text.into() },
                    "{view:?}"
                );
                assert_eq!(app.status, Some(format!("Copied {text}")));
            }
        }
    }

    #[test]
    fn projects_enter_goes_to_the_live_session() {
        let mut app = app();
        add_session(&mut app);
        let mut snapshot = app.snapshot.clone();
        snapshot.objects = vec![project("work", "/work"), project("idle", "/idle")];
        app.set_snapshot(snapshot);
        app.set_view(View::Projects);
        let index = app
            .filtered_objects()
            .position(|object| object.name == "work")
            .unwrap();
        app.select_index(index);
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert_eq!(app.view, View::Sessions);
        assert_eq!(app.selected_session_name(), Some("moon"));
        // No live session there: the detail, and a hint to start one.
        app.set_view(View::Projects);
        let index = app
            .filtered_objects()
            .position(|object| object.name == "idle")
            .unwrap();
        app.select_index(index);
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert_eq!(app.view, View::Projects);
        assert_eq!(app.focus, Focus::Detail);
        assert_eq!(
            app.status.as_deref(),
            Some("No live session in idle · n starts one")
        );
    }

    #[test]
    fn palette_empty_query_never_invents_a_needs_you_group() {
        let mut app = app();
        add_session(&mut app);
        let items = palette_items(&app, "");
        assert!(items.iter().all(|item| item.group != "Needs you"));
        assert!(items[0].group.starts_with("This session · "));
    }

    #[test]
    fn palette_searches_sessions_projects_library_settings_and_themes() {
        let mut app = app();
        add_session(&mut app);
        let mut snapshot = app.snapshot.clone();
        snapshot.objects = vec![project("moon-site", "/moon-site")];
        app.set_snapshot(snapshot);
        app.set_library(LibrarySnapshot {
            mcp_servers: (0..10)
                .map(|index| mcp(&format!("moon-{index}"), "configured"))
                .collect(),
            read_at: app.now(),
            ..LibrarySnapshot::default()
        });
        let items = palette_items(&app, "moon");
        let mut groups: Vec<&str> = Vec::new();
        for item in items.iter() {
            if groups.last() != Some(&item.group.as_str()) {
                groups.push(&item.group);
            }
        }
        let position = |group: &str| groups.iter().position(|seen| *seen == group);
        assert!(position("Sessions") < position("Projects"), "{groups:?}");
        assert!(position("Projects") < position("Library"), "{groups:?}");
        let library: Vec<_> = items
            .iter()
            .filter(|item| item.group == "Library")
            .collect();
        assert_eq!(library.len(), 7, "six rows and a more note");
        assert!(library[6].command.is_none());
        assert!(library[6].label.starts_with("4 more"));
        // Settings rows and themes answer their own words.
        let items = palette_items(&app, "theme");
        assert!(items.iter().any(|item| item.group == "Settings"));
        assert!(items.iter().any(|item| item.group == "Themes"));
        // The Library is read before it can be searched.
        app.library = None;
        let items = palette_items(&app, "moon");
        assert!(
            items
                .iter()
                .any(|item| item.group == "Library" && item.command.is_none())
        );
    }

    #[test]
    fn palette_session_entries_open_resume_or_select() {
        let mut app = app();
        add_two_sessions(&mut app);
        let run = |app: &mut App, name: &str| {
            let items = palette_items(app, name);
            let selected = palette_selectable(&items)
                .iter()
                .position(|item| item.group == "Sessions")
                .unwrap();
            app.overlay = Overlay::Palette {
                query: name.into(),
                selected,
            };
            handle_key(app, key(KeyCode::Enter), true)
        };
        assert_eq!(run(&mut app, "moon"), Action::EnterTerminal);
        let mut snapshot = app.snapshot.clone();
        snapshot.runtimes[1].live = false;
        snapshot.runtimes[1].kind = "claude".into();
        snapshot.runtimes[1].native_session = Some("abc".into());
        app.set_snapshot(snapshot);
        assert!(matches!(
            run(&mut app, "sun"),
            Action::ResumeConversation { .. }
        ));
        let mut snapshot = app.snapshot.clone();
        snapshot.runtimes[1].native_session = None;
        snapshot.runtimes[1].kind = "shell".into();
        app.set_snapshot(snapshot);
        assert_eq!(run(&mut app, "sun"), Action::None);
        assert_eq!(app.selected_session_name(), Some("sun"));
    }

    #[test]
    fn palette_results_are_cached_per_query_and_generation() {
        let mut app = app();
        add_session(&mut app);
        let first = palette_items(&app, "moon");
        let second = palette_items(&app, "moon");
        assert!(std::rc::Rc::ptr_eq(&first, &second));
        let other = palette_items(&app, "mo");
        assert!(!std::rc::Rc::ptr_eq(&first, &other));
        let mut snapshot = app.snapshot.clone();
        snapshot.runtimes[0].title = Some("Moon landing".into());
        app.set_snapshot(snapshot);
        let third = palette_items(&app, "moon");
        assert!(!std::rc::Rc::ptr_eq(&first, &third));
    }

    #[test]
    fn a_refresh_under_the_palette_keeps_the_selected_item() {
        let mut app = app();
        add_two_sessions(&mut app);
        let query = "n";
        let items = palette_items(&app, query);
        let selected = palette_selectable(&items)
            .iter()
            .position(|item| item.command == Some(PaletteCommand::Session("runtime-sun".into())))
            .expect("sun is listed");
        assert!(selected > 0);
        app.overlay = Overlay::Palette {
            query: query.into(),
            selected,
        };
        settle_palette(&mut app);
        // moon leaves while the palette is open: every index after it moves.
        let mut snapshot = app.snapshot.clone();
        snapshot.runtimes.retain(|runtime| runtime.name != "moon");
        app.set_snapshot(snapshot);
        settle_palette(&mut app);
        let Overlay::Palette { selected, .. } = &app.overlay else {
            panic!("open");
        };
        let items = palette_items(&app, query);
        assert_eq!(
            palette_selectable(&items)[*selected].command,
            Some(PaletteCommand::Session("runtime-sun".into()))
        );
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert_eq!(app.selected_session_name(), Some("sun"));
        // A shorter list clamps the index.
        app.overlay = Overlay::Palette {
            query: "zzqx-nothing".into(),
            selected: 40,
        };
        settle_palette(&mut app);
        assert!(matches!(app.overlay, Overlay::Palette { selected: 0, .. }));
    }

    #[test]
    fn a_typed_parent_folder_is_used_as_is() {
        let mut state = LauncherState {
            kind: 0,
            field: LauncherField::Folder,
            folders: vec![
                crate::model::FolderChoice {
                    path: "/home/a/Projects/agk".into(),
                    label: "~/Projects/agk".into(),
                    project: Some("agk".into()),
                },
                crate::model::FolderChoice {
                    path: "/home/a".into(),
                    label: "~".into(),
                    project: None,
                },
            ],
            folder: 0,
            folder_filter: String::new(),
            folder_stepped: false,
            name: String::new(),
            name_edited: false,
            prompt: String::new(),
            error: None,
        };
        let chosen = |state: &LauncherState| state.chosen_folder("/home/a").unwrap().path;
        state.folder_filter = "~/Projects".into();
        state.settle_folder();
        assert_eq!(chosen(&state), "/home/a/Projects");
        assert!(state.custom_folder("/home/a"));
        state.folder_filter = "~/Projects/".into();
        state.settle_folder();
        assert_eq!(chosen(&state), "/home/a/Projects");
        // A partial word still filters the candidates.
        state.folder_filter = "~/Proj".into();
        state.settle_folder();
        assert_eq!(chosen(&state), "/home/a/Projects/agk");
        // An exact candidate path is that candidate.
        state.folder_filter = "~".into();
        state.settle_folder();
        assert_eq!(chosen(&state), "/home/a");
        state.folder_filter = "/home/a/Projects/agk".into();
        state.settle_folder();
        assert_eq!(chosen(&state), "/home/a/Projects/agk");
        assert!(!state.custom_folder("/home/a"));
        // ←→ after typing picks a candidate.
        state.folder_filter = "~/Projects".into();
        state.settle_folder();
        state.step_folder(true);
        assert_eq!(chosen(&state), "/home/a/Projects/agk");
    }

    // ------------------------------------------------------- step 4c

    fn providers_app() -> App {
        let mut app = app();
        app.home = "/home/test".into();
        app.set_providers(crate::providers::fixtures::snapshot());
        app.set_view(View::Providers);
        app
    }

    fn select_row(app: &mut App, id: &str) {
        let index = app
            .filtered_provider_rows()
            .position(|row| row.id == id)
            .unwrap_or_else(|| panic!("{id}"));
        app.select_index(index);
    }

    #[test]
    fn p_opens_providers_and_ctrl_p_still_opens_the_palette() {
        let mut app = app();
        app.set_providers(crate::providers::fixtures::snapshot());
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('p')), true),
            Action::None
        );
        assert_eq!(app.view, View::Providers);
        let control_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
        handle_key(&mut app, control_p, true);
        assert!(matches!(app.overlay, Overlay::Palette { .. }));
        // The palette offers the view, and the Providers actions there.
        let items = palette_items(&app, "");
        assert!(
            items
                .iter()
                .any(|item| item.label == "Providers" && item.hint == "p")
        );
        assert!(items.iter().any(|item| item.label == "Add Claude account…"));
        // An account is found by its short key, never by its address.
        let found = palette_items(&app, "cc12");
        let row = found
            .iter()
            .find(|item| item.group == "Providers")
            .expect("cc12 is listed");
        assert_eq!(
            row.command,
            Some(PaletteCommand::ProviderRow("claude:cc12".into()))
        );
        assert!(
            palette_items(&app, "agentik-os.com")
                .iter()
                .all(|item| item.group != "Providers")
        );
    }

    #[test]
    fn providers_tab_cycles_groups_and_selection_follows_account_id_across_refresh() {
        let mut app = providers_app();
        assert_eq!(app.providers_group, ProviderGroup::All);
        handle_key(&mut app, key(KeyCode::Tab), true);
        assert_eq!(app.providers_group, ProviderGroup::Claude);
        assert!(
            app.filtered_provider_rows()
                .all(|row| row.kind == crate::providers::AccountKind::Claude)
        );
        handle_key(&mut app, key(KeyCode::Tab), true);
        assert_eq!(app.providers_group, ProviderGroup::Codex);
        assert_eq!(app.visible_len(), 1);
        handle_key(&mut app, key(KeyCode::BackTab), true);
        assert_eq!(app.providers_group, ProviderGroup::Claude);
        select_row(&mut app, "claude:cc4");
        // A refresh that moves rows keeps the same account selected.
        let mut next = crate::providers::fixtures::snapshot();
        next.accounts.reverse();
        app.set_providers(next);
        assert_eq!(app.current_provider_row().unwrap().id, "claude:cc4");
        // The arrows move it.
        handle_key(&mut app, key(KeyCode::Down), true);
        assert_ne!(app.current_provider_row().unwrap().id, "claude:cc4");
    }

    #[test]
    fn providers_r_keeps_the_title_meaning_status() {
        let mut app = providers_app();
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('r')), true),
            Action::None
        );
        assert_eq!(
            app.status.as_deref(),
            Some("r sets a session title · F5 rescans")
        );
        assert_eq!(app.overlay, Overlay::None);
        // F5 asks for a forced read.
        assert_eq!(
            handle_key(&mut app, key(KeyCode::F(5)), true),
            Action::Refresh
        );
        assert!(app.providers_forced);
    }

    #[test]
    fn disconnect_requires_typing_the_short_key_and_refuses_x_and_the_live_sign_in() {
        let mut app = providers_app();
        for refused in ["claude:x", "claude:cc9"] {
            select_row(&mut app, refused);
            assert_eq!(
                handle_key(&mut app, key(KeyCode::Char('d')), true),
                Action::None
            );
            assert_eq!(app.overlay, Overlay::None, "{refused}");
            assert!(app.status.is_some());
        }
        select_row(&mut app, "claude:cc12");
        handle_key(&mut app, key(KeyCode::Char('d')), true);
        assert!(matches!(app.overlay, Overlay::ConfirmDisconnect { .. }));
        // Enter before typing the key does nothing.
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert_eq!(app.status.as_deref(), Some("Type cc12 to confirm"));
        for character in "cc1".chars() {
            handle_key(&mut app, key(KeyCode::Char(character)), true);
        }
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        handle_key(&mut app, key(KeyCode::Char('2')), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::Copy {
                text: "/accounts remove cc12".into()
            }
        );
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .contains("Discord #claude-accounts")
        );
        assert_eq!(app.overlay, Overlay::None);
    }

    #[test]
    fn use_on_oled_is_refused_for_studio_role_seats_with_a_reason() {
        let mut app = providers_app();
        select_row(&mut app, "claude:cc12");
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('u')), true),
            Action::None
        );
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .contains("Studio seat (role missions)"),
            "{:?}",
            app.status
        );
        // An OLED LLM Usage account outside the Studio roles: LLM Usage
        // opens (no --switch-claude in the fixture).
        select_row(&mut app, "claude:cc20");
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('u')), true),
            Action::ProviderRun {
                command: ProviderCommand::OpenLlmUsage
            }
        );
    }

    #[test]
    fn add_account_accepts_only_pool_addresses_and_starts_a_visible_session() {
        let mut app = providers_app();
        handle_key(&mut app, key(KeyCode::Char('a')), true);
        assert!(matches!(app.overlay, Overlay::AddClaudeAccount { .. }));
        handle_paste(&mut app, "someone@gmail.com");
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert!(matches!(app.overlay, Overlay::AddClaudeAccount { .. }));
        assert!(app.status.as_deref().unwrap().contains("agentik-os.com"));
        app.overlay = Overlay::AddClaudeAccount {
            value: String::new(),
        };
        handle_paste(&mut app, " cc13@agentik-os.com\n");
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::ProviderSession {
                command: ProviderCommand::ClaudeAdd {
                    email: "cc13@agentik-os.com".into()
                }
            }
        );
        // The status masks the address.
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .contains("c***@agentik-os.com")
        );
        // In the Codex group, `a` is a codex login session.
        app.providers_group = ProviderGroup::Codex;
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('a')), true),
            Action::ProviderSession {
                command: ProviderCommand::CodexLogin
            }
        );
    }

    #[test]
    fn enter_opens_the_action_sheet_with_reasons() {
        let mut app = providers_app();
        select_row(&mut app, "claude:cc5");
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert_eq!(
            app.overlay,
            Overlay::ProviderSheet {
                id: "claude:cc5".into(),
                selected: 0
            }
        );
        // ⏎ on the first item: the reconnect session.
        assert!(matches!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::ProviderSession {
                command: ProviderCommand::ClaudeReconnect { .. }
            }
        ));
        // A disabled item says why and keeps the sheet.
        handle_key(&mut app, key(KeyCode::Enter), true);
        handle_key(&mut app, key(KeyCode::Down), true);
        handle_key(&mut app, key(KeyCode::Down), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert!(app.status.as_deref().unwrap().contains("Studio seat"));
        assert!(matches!(app.overlay, Overlay::ProviderSheet { .. }));
        assert_eq!(handle_key(&mut app, key(KeyCode::Esc), true), Action::None);
        assert_eq!(app.overlay, Overlay::None);
        // `c` on the Codex row logs in again; `y` copies the short id.
        select_row(&mut app, "codex");
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('c')), true),
            Action::ProviderSession {
                command: ProviderCommand::CodexLogin
            }
        );
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('y')), true),
            Action::Copy {
                text: "codex".into()
            }
        );
    }

    #[test]
    fn providers_keymap_matches_dispatch() {
        let mut checked = 0;
        for binding in keymap::KEYMAP
            .iter()
            .filter(|binding| binding.ctx & keymap::PROVIDERS != 0)
        {
            for sequence in keymap::parse_keys(binding.keys) {
                let mut app = providers_app();
                select_row(&mut app, "claude:cc5");
                if binding.cmd == Cmd::Back {
                    app.query = "moon".into();
                }
                let before = (app.selected, app.providers_group);
                let mut action = Action::None;
                for key in &sequence {
                    action = handle_key(&mut app, *key, true);
                }
                let ok = match binding.cmd {
                    Cmd::Select => app.selected != before.0,
                    Cmd::NextGroup => app.providers_group != before.1,
                    Cmd::Open => matches!(app.overlay, Overlay::ProviderSheet { .. }),
                    Cmd::AddAccount => matches!(app.overlay, Overlay::AddClaudeAccount { .. }),
                    Cmd::Reconnect => matches!(action, Action::ProviderSession { .. }),
                    Cmd::Disconnect => matches!(app.overlay, Overlay::ConfirmDisconnect { .. }),
                    Cmd::UseOnOled => app
                        .status
                        .as_deref()
                        .is_some_and(|status| status.contains("Studio seat")),
                    Cmd::Copy => matches!(action, Action::Copy { .. }),
                    Cmd::Rescan => action == Action::Refresh,
                    Cmd::Filter => matches!(app.overlay, Overlay::Search { .. }),
                    Cmd::Palette => matches!(app.overlay, Overlay::Palette { .. }),
                    Cmd::Back => app.query.is_empty(),
                    Cmd::Quit => action == Action::Quit,
                    Cmd::ViewSessions => app.view == View::Sessions,
                    Cmd::ViewProjects => app.view == View::Projects,
                    Cmd::ViewLibrary => app.view.is_library(),
                    Cmd::ViewProviders => app.view == View::Providers,
                    Cmd::PrevNextView => app.view != View::Providers,
                    _ => true,
                };
                assert!(
                    ok,
                    "{:?} {:?}: {action:?} {:?}",
                    binding.cmd, binding.keys, app.overlay
                );
                checked += 1;
            }
        }
        assert!(checked >= 12, "only {checked}");
    }
}
