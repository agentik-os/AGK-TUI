use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    keymap::{self, Cmd},
    model::{
        App, Focus, Overlay, SESSIONS_ROWS, SessionKind, SessionTarget, SettingsSection, View,
    },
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
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaletteCommand {
    Open(View),
    OpenLibrary,
    OpenSettings(SettingsSection),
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
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaletteItem {
    /// The group label drawn above the first item of a group.
    pub group: String,
    pub label: String,
    /// Shortcut column, taken from the keymap table.
    pub hint: &'static str,
    pub command: PaletteCommand,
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
        hint: cmd.and_then(keymap::key_for).unwrap_or(""),
        command,
    }
}

/// Every palette command available now, filtered by `query`. The list is
/// built from state already in memory; nothing is read.
pub fn palette_items(app: &App, query: &str) -> Vec<PaletteItem> {
    let mut items = Vec::new();
    if app.view == View::Sessions
        && let Some(runtime) = app.current_session()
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
                "Open and type",
                Some(Cmd::Open),
                PaletteCommand::OpenSession,
            ),
        ]);
    }
    let create = match app.project_origin() {
        Some(origin) => format!("New session in {}…", origin.project),
        None => "New session…".to_owned(),
    };
    items.push(item(
        "Create",
        create,
        Some(Cmd::New),
        PaletteCommand::NewSession,
    ));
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
    ]);
    for section in View::LIBRARY {
        items.push(item(
            "Go to",
            format!("Library: {}", section.label()),
            None,
            PaletteCommand::Open(section),
        ));
    }
    items.extend([
        item(
            "Go to",
            "Settings",
            Some(Cmd::Settings),
            PaletteCommand::Open(View::Settings),
        ),
        item(
            "Go to",
            "Health",
            Some(Cmd::Health),
            PaletteCommand::OpenSettings(SettingsSection::System),
        ),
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
    ]);
    for theme in Theme::ALL {
        items.push(item(
            "Theme",
            format!("Theme: {}", theme.name()),
            None,
            PaletteCommand::Theme(theme),
        ));
    }
    items.extend([
        item(
            "Colour depth",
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
    let terms = query
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    items.retain(|item| {
        let haystack = format!("{} {} {}", item.group, item.label, item.hint).to_ascii_lowercase();
        terms.iter().all(|term| haystack.contains(term))
    });
    items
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
        // Opened on a project, Create starts the session in that project.
        app.session_origin = app.project_origin();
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
    let settings_detail = app.view == View::Settings && app.focus == Focus::Detail;
    let appearance = settings_detail && app.settings_section() == SettingsSection::Appearance;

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
        KeyCode::Char('8' | ',') => set_view(app, View::Settings),
        KeyCode::Char('s') => open_settings(app, SettingsSection::System),
        KeyCode::Char('?') => {
            app.overlay = Overlay::KeySheet { scroll: 0 };
            Action::None
        }
        // Settings has no list to filter, so `/` stays out of it.
        KeyCode::Char('/') if app.view != View::Settings => {
            app.overlay = Overlay::Search {
                value: app.query.clone(),
                original: app.query.clone(),
            };
            Action::None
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
        KeyCode::Char('z')
            if app.view == View::Sessions
                || (settings_detail && app.settings_section() == SettingsSection::Sessions) =>
        {
            toggle_hide_list(app)
        }
        KeyCode::Tab if app.view.is_library() => {
            app.cycle_library_section(true);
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
        KeyCode::Left if settings_detail => settings_left(app),
        KeyCode::Right if settings_detail => settings_right(app),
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
        KeyCode::Up | KeyCode::Char('k') if app.focus == Focus::Detail => {
            if app.view == View::Sessions {
                app.scroll_preview_up(1);
            } else if appearance {
                app.preview_previous_theme();
            } else if settings_detail && app.settings_section() == SettingsSection::Providers {
                app.select_previous_provider();
            } else if settings_detail && app.settings_section() == SettingsSection::Sessions {
                app.sessions_row = app.sessions_row.saturating_sub(1);
            } else {
                app.detail_scroll = app.detail_scroll.saturating_sub(1);
            }
            Action::None
        }
        KeyCode::Down | KeyCode::Char('j') if app.focus == Focus::Detail => {
            if app.view == View::Sessions {
                app.scroll_preview_down(1);
            } else if appearance {
                app.preview_next_theme();
            } else if settings_detail && app.settings_section() == SettingsSection::Providers {
                app.select_next_provider();
            } else if settings_detail && app.settings_section() == SettingsSection::Sessions {
                app.sessions_row = (app.sessions_row + 1).min(SESSIONS_ROWS.len() - 1);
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
        KeyCode::Char('h') if settings_detail => settings_left(app),
        KeyCode::Char('l') if settings_detail => settings_right(app),
        KeyCode::Char('e' | 'E') if appearance && app.theme == Theme::Custom => {
            open_custom_theme_editor(app)
        }
        KeyCode::Char('c' | 'C') if appearance => customize_current_theme(app),
        KeyCode::Char('d' | 'D') if appearance => cycle_color_depth(app),
        KeyCode::Char(' ') if settings_detail => activate_settings(app),
        KeyCode::Enter if app.view == View::Settings && app.focus == Focus::List => {
            app.focus = Focus::Detail;
            Action::None
        }
        KeyCode::Enter if app.view == View::Settings => activate_settings(app),
        KeyCode::Enter if app.view == View::Sessions => {
            open_conversation_target(app, app.current_session().map(SessionTarget::from))
        }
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
        KeyCode::Esc if app.view == View::Settings => {
            // Esc first reverts a theme preview; otherwise it closes Settings.
            if app.theme != app.committed_theme {
                app.cancel_theme_preview();
                app.status = Some("Theme preview reverted".into());
            } else {
                app.close_settings();
            }
            Action::None
        }
        KeyCode::Esc if app.view == View::Os && app.os_conversations.is_some() => {
            app.leave_os_conversations();
            app.status = Some("Returned to OS registry".into());
            Action::None
        }
        KeyCode::Esc if app.view == View::Agents && app.agent_conversations.is_some() => {
            app.leave_agent_conversations();
            app.status = Some("Returned to agent registry".into());
            Action::None
        }
        KeyCode::Esc => {
            if app.expanded {
                app.expanded = false;
            } else if !app.query.is_empty() {
                app.query.clear();
                app.reset_selection();
            } else {
                app.focus = Focus::List;
            }
            Action::None
        }
        _ => Action::None,
    }
}

/// Opens the launcher. Opened on a project, the session starts there.
fn open_launcher(app: &mut App) -> Action {
    app.session_origin = app.project_origin();
    if let Some(origin) = &app.session_origin {
        app.status = Some(format!("New session in {}", origin.project));
    }
    app.overlay = Overlay::NewKind { selected: 0 };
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

pub fn handle_paste(app: &mut App, text: &str) -> Action {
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
        Overlay::NewName { value, .. }
        | Overlay::NewAgentConversation { value, .. }
        | Overlay::RenameSession { value, .. } => {
            value.extend(
                text.chars()
                    .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
                    .map(|character| character.to_ascii_lowercase())
                    .take(80usize.saturating_sub(value.len())),
            );
        }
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
        Overlay::NewKind { .. }
        | Overlay::KeySheet { .. }
        | Overlay::ConfirmClose { .. }
        | Overlay::ConfirmQuit
        | Overlay::None => {}
    }
    Action::None
}

fn close_selected_session(app: &mut App) -> Action {
    close_conversation_target(app, app.current_session_target())
}

fn open_conversation_target(app: &mut App, target: Option<SessionTarget>) -> Action {
    let Some(target) = target else {
        app.status = Some("No conversation selected".into());
        return Action::None;
    };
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
    let live = app
        .snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.id == target.id)
        .is_some_and(|runtime| runtime.live);
    // A synced messaging conversation is read-only history. A live RMUX
    // session started outside AGK is a real process and can be closed.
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
    if !target.managed {
        app.status = Some(format!("{} is not in the AGK registry", target.name));
        return Action::None;
    }
    Action::AutoTitle { target }
}

fn valid_session_name(name: &str) -> bool {
    (3..=80).contains(&name.len())
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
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
        Overlay::Palette {
            mut query,
            mut selected,
        } => match key.code {
            KeyCode::Esc => Action::None,
            KeyCode::Up => {
                selected = selected.saturating_sub(1);
                app.overlay = Overlay::Palette { query, selected };
                Action::None
            }
            KeyCode::Down => {
                selected = (selected + 1).min(palette_items(app, &query).len().saturating_sub(1));
                app.overlay = Overlay::Palette { query, selected };
                Action::None
            }
            KeyCode::Backspace => {
                query.pop();
                selected = selected.min(palette_items(app, &query).len().saturating_sub(1));
                app.overlay = Overlay::Palette { query, selected };
                Action::None
            }
            KeyCode::Char(character) if printable(key.modifiers) => {
                query.push(character);
                selected = 0;
                app.overlay = Overlay::Palette { query, selected };
                Action::None
            }
            KeyCode::Enter => palette_items(app, &query)
                .get(selected)
                .map(|item| item.command)
                .map_or(Action::None, |command| execute_palette(app, command)),
            _ => {
                app.overlay = Overlay::Palette { query, selected };
                Action::None
            }
        },
        Overlay::NewKind { mut selected } => match key.code {
            KeyCode::Esc => Action::None,
            KeyCode::Char(choice @ '1'..='7') if !compact && printable(key.modifiers) => {
                let index = choice as usize - '1' as usize;
                app.overlay = Overlay::NewName {
                    kind: SessionKind::ALL[index],
                    value: app.suggested_session_name(),
                };
                Action::None
            }
            // The launcher has no text field, so these letters cannot collide
            // with typing.
            KeyCode::Char(letter)
                if printable(key.modifiers) && kind_for_letter(letter).is_some() =>
            {
                app.overlay = Overlay::NewName {
                    kind: kind_for_letter(letter).expect("checked above"),
                    value: app.suggested_session_name(),
                };
                Action::None
            }
            KeyCode::Up => {
                selected = selected.saturating_sub(1);
                app.overlay = Overlay::NewKind { selected };
                Action::None
            }
            KeyCode::Down => {
                selected = (selected + 1).min(SessionKind::ALL.len() - 1);
                app.overlay = Overlay::NewKind { selected };
                Action::None
            }
            KeyCode::Enter => {
                app.overlay = Overlay::NewName {
                    kind: SessionKind::ALL[selected],
                    value: app.suggested_session_name(),
                };
                Action::None
            }
            _ => {
                app.overlay = Overlay::NewKind { selected };
                Action::None
            }
        },
        Overlay::NewName { kind, mut value } => match key.code {
            KeyCode::Esc => Action::None,
            KeyCode::Backspace => {
                value.pop();
                app.overlay = Overlay::NewName { kind, value };
                Action::None
            }
            KeyCode::Char(character)
                if printable(key.modifiers)
                    && (character.is_ascii_alphanumeric() || character == '-')
                    && value.len() < 80 =>
            {
                value.push(character.to_ascii_lowercase());
                app.overlay = Overlay::NewName { kind, value };
                Action::None
            }
            KeyCode::Enter if valid_session_name(&value) => {
                Action::CreateSession { kind, name: value }
            }
            KeyCode::Enter => {
                app.status =
                    Some("Name must contain 3–80 lowercase letters, numbers or hyphens".into());
                app.overlay = Overlay::NewName { kind, value };
                Action::None
            }
            _ => {
                app.overlay = Overlay::NewName { kind, value };
                Action::None
            }
        },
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
        } => match key.code {
            KeyCode::Esc => {
                app.preferences.custom_colors = original;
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
                    };
                    return Action::None;
                };
                working.set(selected, color);
                app.preferences.custom_colors = working;
                app.theme = Theme::Custom;
                app.commit_theme();
                Action::PersistPreferences
            }
            _ => {
                app.overlay = Overlay::CustomTheme {
                    original,
                    working,
                    selected,
                    value,
                    fresh,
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
        PaletteCommand::OpenLibrary => {
            app.open_library();
            Action::None
        }
        PaletteCommand::OpenSettings(section) => open_settings(app, section),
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
        PaletteCommand::NewSession => {
            // `session_origin` was recorded when the palette opened.
            app.overlay = Overlay::NewKind { selected: 0 };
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

fn open_settings(app: &mut App, section: SettingsSection) -> Action {
    app.set_view(View::Settings);
    app.settings_section = SettingsSection::ALL
        .iter()
        .position(|candidate| *candidate == section)
        .unwrap_or_default();
    app.focus = Focus::List;
    Action::None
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

fn activate_settings(app: &mut App) -> Action {
    match app.settings_section() {
        SettingsSection::Appearance => {
            app.commit_theme();
            Action::PersistPreferences
        }
        SettingsSection::Providers => {
            app.current_provider()
                .map_or(Action::None, |provider| Action::InstallProvider {
                    id: provider.id.clone(),
                })
        }
        SettingsSection::Sessions => change_sessions_row(app),
        SettingsSection::Runtime => Action::Refresh,
        SettingsSection::System => Action::Refresh,
        SettingsSection::Help => Action::None,
        SettingsSection::About => Action::None,
    }
}

/// Changes the focused row of Settings › Sessions. Every row holds two
/// values, so ⏎, space, ← and → all flip it.
fn change_sessions_row(app: &mut App) -> Action {
    match app.sessions_row {
        0 => toggle_preview(app),
        1 => toggle_session_order(app),
        _ => toggle_hide_list(app),
    }
}

fn settings_left(app: &mut App) -> Action {
    match app.settings_section() {
        SettingsSection::Sessions => change_sessions_row(app),
        SettingsSection::Appearance => {
            app.preview_previous_theme();
            Action::None
        }
        SettingsSection::Providers => {
            app.select_previous_provider();
            Action::None
        }
        _ => Action::None,
    }
}

fn settings_right(app: &mut App) -> Action {
    match app.settings_section() {
        SettingsSection::Sessions => change_sessions_row(app),
        SettingsSection::Appearance => {
            app.preview_next_theme();
            Action::None
        }
        SettingsSection::Providers => {
            app.select_next_provider();
            Action::None
        }
        _ => Action::None,
    }
}

/// Copies the theme on screen into Custom and opens the editor, so tuning
/// starts from a palette the user already likes.
fn customize_current_theme(app: &mut App) -> Action {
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
    };
    Action::None
}

fn open_custom_theme_editor(app: &mut App) -> Action {
    let colors = app.preferences.custom_colors;
    app.overlay = Overlay::CustomTheme {
        original: colors,
        working: colors,
        selected: 0,
        value: colors.get(0).hex(),
        fresh: true,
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
    use crate::data::{AgentRecord, OsPackage, ProviderRecord, RegistrySnapshot, RuntimeRecord};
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

    fn add_os_agent(app: &mut App) {
        app.set_snapshot(RegistrySnapshot {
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
            ..RegistrySnapshot::default()
        });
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
            ('8', View::Settings),
        ];
        for (character, view) in cases {
            let mut app = app();
            app.focus = Focus::List;
            handle_key(&mut app, key(KeyCode::Char(character)), true);
            assert_eq!(app.view, view);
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
    fn custom_theme_editor_live_previews_and_persists_rgb_colors() {
        let mut app = app();
        app.set_view(View::Settings);
        app.settings_section = 0;
        app.focus = Focus::Detail;
        app.theme = Theme::Custom;

        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('e')), true),
            Action::None
        );
        assert!(matches!(app.overlay, Overlay::CustomTheme { .. }));
        for character in "#112233".chars() {
            assert_eq!(
                handle_key(&mut app, key(KeyCode::Char(character)), true),
                Action::None
            );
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
        assert_eq!(app.overlay, Overlay::None);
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
        for character in "settings".chars() {
            handle_key(&mut app, key(KeyCode::Char(character)), true);
        }
        handle_key(&mut app, key(KeyCode::Enter), true);
        assert_eq!(app.view, View::Settings);
        assert!(!app.overlay.is_open());
    }

    #[test]
    fn bracketed_paste_populates_active_overlays_without_control_characters() {
        let mut app = app();
        handle_key(&mut app, key(KeyCode::Char('/')), true);
        assert_eq!(handle_paste(&mut app, "operator\n-control"), Action::None);
        assert_eq!(app.query, "operator-control");

        app.overlay = Overlay::NewName {
            kind: SessionKind::Shell,
            value: String::new(),
        };
        handle_paste(&mut app, "Fast SESSION ! 42");
        assert_eq!(
            app.overlay,
            Overlay::NewName {
                kind: SessionKind::Shell,
                value: "fastsession42".into(),
            }
        );
    }

    #[test]
    fn new_session_flow_returns_a_validated_side_effect() {
        let mut app = app();
        handle_key(&mut app, key(KeyCode::Char('n')), true);
        handle_key(&mut app, key(KeyCode::Down), true);
        handle_key(&mut app, key(KeyCode::Enter), true);
        for character in "Moon-1 !".chars() {
            handle_key(&mut app, key(KeyCode::Char(character)), true);
        }
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::CreateSession {
                kind: SessionKind::Codex,
                name: "moon-1".into()
            }
        );
    }

    #[test]
    fn invalid_new_session_name_keeps_the_dialog_open_with_feedback() {
        let mut app = app();
        app.overlay = Overlay::NewName {
            kind: SessionKind::Hermes,
            value: "ab".into(),
        };

        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::None
        );
        assert_eq!(
            app.overlay,
            Overlay::NewName {
                kind: SessionKind::Hermes,
                value: "ab".into(),
            }
        );
        assert!(
            app.status
                .as_deref()
                .is_some_and(|status| status.contains("3–80"))
        );
    }

    #[test]
    fn settings_theme_is_live_then_cancelled_or_committed() {
        let mut app = app();
        app.set_view(View::Settings);
        app.focus = Focus::Detail;
        let initial = app.theme;
        handle_key(&mut app, key(KeyCode::Down), true);
        assert_ne!(app.theme, initial);
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.theme, initial);
        handle_key(&mut app, key(KeyCode::Down), true);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
        assert_eq!(app.committed_theme, app.theme);
    }

    #[test]
    fn settings_enter_requests_setup_for_the_selected_provider() {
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
        app.set_view(View::Settings);
        app.settings_section = 1;
        app.focus = Focus::Detail;
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::InstallProvider {
                id: "claude".into()
            }
        );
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

        app.overlay = Overlay::NewKind { selected: 0 };
        handle_key_for_layout(&mut app, key(KeyCode::Char('2')), true, true);
        assert_eq!(app.overlay, Overlay::NewKind { selected: 0 });
        handle_key_for_layout(&mut app, key(KeyCode::Down), true, true);
        handle_key_for_layout(&mut app, key(KeyCode::Enter), true, true);
        assert_eq!(
            app.overlay,
            Overlay::NewName {
                kind: SessionKind::Codex,
                value: String::new(),
            }
        );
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

        // Left and right walk the three header views.
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(app.view, View::Projects);
        assert_eq!(app.focus, Focus::List);

        app.set_view(View::Sessions);
        handle_key(&mut app, key(KeyCode::Left), true);
        assert_eq!(app.view, View::Agents);
        assert_eq!(app.focus, Focus::List);

        // In the Settings content they change the value instead; in the
        // Settings list they leave Settings for the neighbouring view.
        app.set_view(View::Settings);
        app.focus = Focus::Detail;
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(app.view, View::Settings);
        app.focus = Focus::List;
        handle_key(&mut app, key(KeyCode::Right), true);
        assert_eq!(app.view, View::Sessions);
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
    fn settings_sessions_arrows_persist_the_list_order() {
        let mut app = app();
        app.set_view(View::Settings);
        app.settings_section = 2;
        app.focus = Focus::Detail;
        assert_eq!(app.settings_section(), SettingsSection::Sessions);
        // ↑↓ move the row cursor: Live preview, List order, While typing.
        assert_eq!(app.sessions_row, 0);
        assert_eq!(handle_key(&mut app, key(KeyCode::Down), true), Action::None);
        assert_eq!(app.sessions_row, 1);
        // ←→ and h l change the focused row: the list order.
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Right), true),
            Action::PersistPreferences
        );
        assert_eq!(
            app.preferences.session_order,
            crate::theme::SessionOrder::Activity
        );
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('h')), true),
            Action::PersistPreferences
        );
        assert_eq!(
            app.preferences.session_order,
            crate::theme::SessionOrder::Created
        );
        // Enter on the first row toggles the live preview, not the order.
        handle_key(&mut app, key(KeyCode::Up), true);
        assert_eq!(app.sessions_row, 0);
        let preview = app.preferences.split_preview;
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
        assert_ne!(app.preferences.split_preview, preview);
        assert_eq!(
            app.preferences.session_order,
            crate::theme::SessionOrder::Created
        );
    }

    #[test]
    fn settings_sessions_while_typing_row_toggles_with_enter_or_space() {
        let mut app = app();
        app.set_view(View::Settings);
        app.settings_section = 2;
        app.focus = Focus::Detail;
        handle_key(&mut app, key(KeyCode::Down), true);
        handle_key(&mut app, key(KeyCode::Down), true);
        handle_key(&mut app, key(KeyCode::Down), true);
        assert_eq!(app.sessions_row, 2, "the cursor stops on the last row");
        assert!(!app.preferences.hide_list_while_typing);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::PersistPreferences
        );
        assert!(app.preferences.hide_list_while_typing);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char(' ')), true),
            Action::PersistPreferences
        );
        assert!(!app.preferences.hide_list_while_typing);
        // The other rows did not move.
        assert!(app.preferences.split_preview);
        assert_eq!(
            app.preferences.session_order,
            crate::theme::SessionOrder::Created
        );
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
        app.set_view(View::Settings);
        app.settings_section = 0;
        app.focus = Focus::Detail;
        app.theme = Theme::ClaudeDark;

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

        app.overlay = Overlay::None;
        let before = app.preferences.color_mode;
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('d')), true),
            Action::PersistPreferences
        );
        assert_ne!(app.preferences.color_mode, before);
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
    fn launcher_digits_and_letters_pick_the_same_kinds() {
        for (index, expected) in SessionKind::ALL.iter().enumerate() {
            let digit = char::from(b'1' + index as u8);
            for choice in [digit, LAUNCHER_LETTERS[index]] {
                let mut app = app();
                app.overlay = Overlay::NewKind { selected: 0 };
                handle_key(&mut app, key(KeyCode::Char(choice)), true);
                assert_eq!(
                    app.overlay,
                    Overlay::NewName {
                        kind: *expected,
                        value: String::new(),
                    },
                    "{choice}"
                );
            }
        }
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
            ('8', View::Settings),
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
        assert_eq!((typing.pane.x, typing.pane.width), (0, 120));
        let listing = crate::layout::frame_layout(
            size,
            View::Sessions,
            crate::model::Mode::Control,
            Focus::List,
            true,
            app.preferences.hide_list_while_typing,
        );
        assert_eq!(listing.list.width, 49, "the list stays in LIST mode");
        // Settings › Sessions toggles it back.
        app.set_view(View::Settings);
        app.settings_section = 2;
        app.focus = Focus::Detail;
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Char('z')), true),
            Action::PersistPreferences
        );
        assert!(!app.preferences.hide_list_while_typing);
    }

    #[test]
    fn r_is_title_everywhere_and_f5_is_the_only_rescan() {
        for view in [View::Projects, View::Agents, View::Mcp, View::Settings] {
            let mut app = app();
            app.set_view(view);
            assert_eq!(
                handle_key(&mut app, key(KeyCode::Char('r')), true),
                Action::None
            );
            if view != View::Settings {
                assert_eq!(
                    app.status.as_deref(),
                    Some("r sets a session title · F5 rescans")
                );
            }
        }
        for view in [
            View::Sessions,
            View::Projects,
            View::Agents,
            View::Os,
            View::Mcp,
            View::Skills,
            View::Rules,
            View::Settings,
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
            app.set_view(View::Settings);
            app.focus = Focus::Detail;
            handle_key(&mut app, key(KeyCode::Char(letter)), true);
            assert!(
                matches!(app.overlay, Overlay::CustomTheme { .. }),
                "{letter}"
            );
        }
        for letter in ['e', 'E'] {
            let mut app = app();
            app.set_view(View::Settings);
            app.theme = Theme::Custom;
            app.focus = Focus::Detail;
            handle_key(&mut app, key(KeyCode::Char(letter)), true);
            assert!(
                matches!(app.overlay, Overlay::CustomTheme { .. }),
                "{letter}"
            );
        }
        for letter in ['d', 'D'] {
            let mut app = app();
            app.set_view(View::Settings);
            app.focus = Focus::Detail;
            let before = app.preferences.color_mode;
            assert_eq!(
                handle_key(&mut app, key(KeyCode::Char(letter)), true),
                Action::PersistPreferences
            );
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
    fn settings_runtime_no_longer_changes_the_cadence() {
        let mut app = app();
        app.set_view(View::Settings);
        app.settings_section = 3;
        app.focus = Focus::Detail;
        let initial = app.preferences.refresh_ms;
        assert_eq!(handle_key(&mut app, key(KeyCode::Down), true), Action::None);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Right), true),
            Action::None
        );
        assert_eq!(app.preferences.refresh_ms, initial);
        assert_eq!(
            handle_key(&mut app, key(KeyCode::Enter), true),
            Action::Refresh
        );
    }

    #[test]
    fn settings_esc_reverts_a_preview_then_closes() {
        let mut app = app();
        app.set_view(View::Projects);
        handle_key(&mut app, key(KeyCode::Char(',')), true);
        assert_eq!(app.view, View::Settings);
        app.focus = Focus::Detail;
        let committed = app.committed_theme;
        handle_key(&mut app, key(KeyCode::Down), true);
        assert_ne!(app.theme, committed);
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.theme, committed);
        assert_eq!(app.view, View::Settings);
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.view, View::Projects);
        // From the section list Esc closes at once.
        handle_key(&mut app, key(KeyCode::Char(',')), true);
        app.focus = Focus::List;
        handle_key(&mut app, key(KeyCode::Esc), true);
        assert_eq!(app.view, View::Projects);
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
        let hint = |label: &str| items.iter().find(|item| item.label == label).unwrap().hint;
        assert_eq!(hint("Set title…"), "r");
        assert_eq!(hint("Rescan"), "F5");
        assert_eq!(hint("Keys"), "?");
        assert_eq!(
            items.iter().filter(|item| item.group == "Theme").count(),
            Theme::ALL.len()
        );
        // A theme entry previews and commits like Enter in Appearance.
        assert_eq!(
            run_palette(&mut app, "Theme: Agentik Light"),
            Action::PersistPreferences
        );
        assert_eq!(app.committed_theme, Theme::AgentikLight);
    }

    /// The fixture app for a keymap context, or `None` for contexts handled
    /// outside input.rs (typing, mouse).
    fn context_app(ctx: u16) -> Option<App> {
        let mut app = app();
        add_two_sessions(&mut app);
        app.theme = Theme::AgentikDark;
        app.committed_theme = Theme::AgentikDark;
        match ctx {
            keymap::SESSIONS => {}
            keymap::PROJECTS => app.set_view(View::Projects),
            keymap::LIBRARY => app.set_view(View::Mcp),
            keymap::SETTINGS => {
                app.set_view(View::Settings);
                app.focus = Focus::Detail;
            }
            keymap::SETTINGS_NAV => {
                app.set_view(View::Settings);
                app.focus = Focus::List;
            }
            keymap::PICKER => app.overlay = Overlay::NewKind { selected: 0 },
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
        snapshot.mcp_servers = (0..3)
            .map(|index| crate::data::CapabilityRecord {
                name: format!("server-{index}"),
                sources: Vec::new(),
                transport: "stdio".into(),
                status: "configured".into(),
                toolkits: Vec::new(),
            })
            .collect();
        snapshot.providers = vec![crate::data::ProviderRecord {
            id: "codex".into(),
            name: "Codex".into(),
            installed: true,
            configured: false,
            command: "codex".into(),
        }];
        app.set_snapshot(snapshot);
    }

    #[test]
    fn keymap_matches_dispatch() {
        use keymap::Cmd;
        let contexts = [
            keymap::SESSIONS,
            keymap::PROJECTS,
            keymap::LIBRARY,
            keymap::SETTINGS,
            keymap::SETTINGS_NAV,
            keymap::PICKER,
            keymap::PALETTE,
            keymap::SEARCH,
            keymap::CONFIRM,
            keymap::FIELD,
            keymap::KEYSHEET,
            keymap::EDITOR,
        ];
        let mut checked = 0;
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
                    if ctx == keymap::SETTINGS {
                        // The first section the binding acts in.
                        app.settings_section = SettingsSection::ALL
                            .iter()
                            .position(|section| keymap::in_settings_section(binding.cmd, *section))
                            .unwrap_or_default();
                    }
                    let before_scroll = app.detail_scroll;
                    if binding.cmd == Cmd::Back && ctx & keymap::LIST != 0 {
                        app.query = "moon".into();
                    }
                    let before_view = app.view;
                    let before_selected = app.selected;
                    let before_section = app.settings_section;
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
                    let ok = match binding.cmd {
                        Cmd::Open if ctx == keymap::SESSIONS => action == Action::EnterTerminal,
                        Cmd::Open => app.focus == Focus::Detail,
                        Cmd::NextSection => app.view == View::Skills,
                        Cmd::Select if ctx == keymap::SETTINGS => app.theme != before_theme,
                        Cmd::Select if ctx == keymap::SETTINGS_NAV => {
                            app.settings_section != before_section
                        }
                        Cmd::Select if ctx == keymap::PALETTE || ctx == keymap::EDITOR => {
                            app.overlay != before_overlay
                        }
                        Cmd::Select | Cmd::PickAgent if ctx & keymap::LIST != 0 => {
                            app.selected != before_selected || app.visible_len() < 2
                        }
                        Cmd::Scroll if ctx == keymap::SETTINGS => {
                            app.detail_scroll != before_scroll
                        }
                        Cmd::PickAgent | Cmd::Scroll => app.overlay != before_overlay,
                        Cmd::Install => matches!(action, Action::InstallProvider { .. }),
                        Cmd::New => matches!(app.overlay, Overlay::NewKind { .. }),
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
                        Cmd::ViewSection => app.view.is_library() && app.view != View::Agents,
                        Cmd::PrevNextView => app.view != before_view,
                        Cmd::Settings => app.view == View::Settings,
                        Cmd::Health => {
                            app.view == View::Settings
                                && app.settings_section() == SettingsSection::System
                        }
                        Cmd::Back if ctx & keymap::ANY_SETTINGS != 0 => app.view != View::Settings,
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
                        _ => true,
                    };
                    assert!(ok, "{label}: action {action:?}, overlay {:?}", app.overlay);
                    checked += 1;
                }
            }
        }
        assert!(checked > 60, "only {checked} bindings checked");
    }
}
