//! The one keymap table. The hint line, the palette shortcut column and the
//! `?` key sheet are all generated from it. Dispatch stays in input.rs; the
//! test `keymap_matches_dispatch` ties the two together.

use crate::model::{LauncherField, SettingsRow};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    Select,
    Open,
    /// Space: the next session that needs you (step 3).
    NextNeedsYou,
    LeaveTyping,
    /// Tab: the list beside the typing pane takes the focus, or gives it
    /// back; a quick double Tab zooms the pane (perf build).
    ListFocus,
    ViewSessions,
    ViewProjects,
    ViewLibrary,
    /// `p`: the Providers view (step 4c).
    ViewProviders,
    ViewSection,
    PrevNextView,
    NextSection,
    New,
    Title,
    AutoTitle,
    RenameId,
    Close,
    HideList,
    TogglePreview,
    Filter,
    Palette,
    Settings,
    Health,
    Keys,
    Rescan,
    Reload,
    Quit,
    Back,
    History,
    Newline,
    Paste,
    CopyDrag,
    ThemeCustomize,
    ThemeEdit,
    ColorDepth,
    Forward,
    Change,
    Save,
    Cancel,
    Scroll,
    Install,
    PickAgent,
    Confirm,
    ClickRow,
    ClickPane,
    Wheel,
    Archive,
    Copy,
    Restore,
    Field,
    FolderPick,
    /// Providers: next group, add, reconnect, disconnect, use on OLED.
    NextGroup,
    AddAccount,
    Reconnect,
    Disconnect,
    UseOnOled,
}

pub const SESSIONS: u32 = 1;
pub const PROJECTS: u32 = 1 << 1;
pub const LIBRARY: u32 = 1 << 2;
/// The Settings overlay.
pub const SETTINGS: u32 = 1 << 3;
/// Shown on the hint line only on a compact terminal.
pub const COMPACT_ONLY: u32 = 1 << 4;
pub const TYPING: u32 = 1 << 5;
/// Dropped from the hint line on a compact terminal.
pub const COMPACT_HIDE: u32 = 1 << 6;
pub const MOUSE: u32 = 1 << 7;
pub const LAUNCHER: u32 = 1 << 8;
pub const PALETTE: u32 = 1 << 9;
pub const SEARCH: u32 = 1 << 10;
pub const CONFIRM: u32 = 1 << 11;
pub const FIELD: u32 = 1 << 12;
pub const KEYSHEET: u32 = 1 << 13;
pub const EDITOR: u32 = 1 << 14;
/// The archived sessions list.
pub const ARCHIVE: u32 = 1 << 15;
/// Typing, with the focus on the list beside the pane (one Tab): the
/// terminal view stays and the selected session previews live.
pub const TYPING_LIST: u32 = 1 << 16;
/// The Providers view (STEP4-SPEC §7).
pub const PROVIDERS: u32 = 1 << 17;

pub const LIST: u32 = SESSIONS | PROJECTS | LIBRARY | PROVIDERS;
pub const CONTROL: u32 = LIST | ARCHIVE;
pub const OVERLAYS: u32 =
    LAUNCHER | PALETTE | SEARCH | CONFIRM | FIELD | KEYSHEET | EDITOR | SETTINGS;

/// When a binding shows on the hint line. The key sheet always lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Always,
    /// Only while at least one session needs you.
    NeedsYou,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub cmd: Cmd,
    /// Display form: "⏎", "ctrl-p", "F5", "1 2 3" (alternatives) or "q q"
    /// (a sequence).
    pub keys: &'static str,
    /// Short label for the hint line; "" never shows on it.
    pub hint: &'static str,
    /// Sentence for the key sheet; "" keeps it off the sheet.
    pub sheet: &'static str,
    pub ctx: u32,
    /// Hint-line order, lower first.
    pub rank: u8,
    pub when: When,
}

const fn bind(
    cmd: Cmd,
    keys: &'static str,
    hint: &'static str,
    sheet: &'static str,
    ctx: u32,
    rank: u8,
) -> Binding {
    Binding {
        cmd,
        keys,
        hint,
        sheet,
        ctx,
        rank,
        when: When::Always,
    }
}

const fn bind_when(
    cmd: Cmd,
    keys: &'static str,
    hint: &'static str,
    sheet: &'static str,
    ctx: u32,
    rank: u8,
    when: When,
) -> Binding {
    Binding {
        cmd,
        keys,
        hint,
        sheet,
        ctx,
        rank,
        when,
    }
}

#[rustfmt::skip]
pub const KEYMAP: &[Binding] = &[
    // The list views.
    bind(Cmd::Open, "⏎", "type", "Open the selected session and type into it", SESSIONS, 1),
    bind_when(Cmd::NextNeedsYou, "space", "next ◆", "Jump to the next session that needs you, wrapping", SESSIONS | PROJECTS | LIBRARY | ARCHIVE, 1, When::NeedsYou),
    bind(Cmd::Open, "⏎", "open", "Open the selected item; in Projects, the live session there", PROJECTS, 1),
    bind(Cmd::Open, "⏎", "", "Open the selected item", LIBRARY, 3),
    bind(Cmd::NextSection, "tab", "section", "Next Library section; shift-tab goes back", LIBRARY, 1),
    bind(Cmd::Select, "↑↓", "move", "Move the selection; j and k work too", LIBRARY, 2),
    bind(Cmd::Select, "↑↓", "", "Move the selection; j and k work too", SESSIONS | PROJECTS | ARCHIVE, 90),
    bind(Cmd::New, "n", "new", "New session, from the launcher", SESSIONS, 2),
    bind(Cmd::New, "n", "new here", "New session in the selected project", PROJECTS, 2),
    bind(Cmd::Title, "r", "title", "Set a title; it is never overwritten", SESSIONS | COMPACT_HIDE, 3),
    bind(Cmd::AutoTitle, "a", "auto-title", "Ask the local model for a title", SESSIONS | COMPACT_HIDE, 4),
    bind(Cmd::RenameId, "R", "", "Rename the RMUX session id", SESSIONS, 90),
    bind(Cmd::Close, "x", "close", "Close the session and archive it, after a confirmation", SESSIONS | COMPACT_HIDE, 5),
    bind(Cmd::Filter, "/", "filter", "Filter the list; ⏎ keeps the filter, esc restores it", LIST | COMPACT_HIDE, 6),
    bind(Cmd::Copy, "y", "copy name", "Copy the selected name; in the Archive, the session id", LIBRARY, 6),
    bind(Cmd::Rescan, "F5", "rescan", "Rescan sessions, projects and the library", PROJECTS | LIBRARY | COMPACT_HIDE, 7),
    // Providers (step 4c). Every change is delegated to the program that owns it.
    bind(Cmd::Select, "↑↓", "move", "Move the selection; j and k work too", PROVIDERS, 1),
    bind(Cmd::NextGroup, "tab", "group", "Providers: next group (All, Claude, Codex, Local, Hermes, Other); shift-tab goes back", PROVIDERS | COMPACT_HIDE, 2),
    bind(Cmd::Open, "⏎", "actions", "Providers: the action sheet of the selected account, with the reason for any action that cannot run", PROVIDERS, 3),
    bind(Cmd::AddAccount, "a", "add", "Providers: add a Claude account (claude-add-account on AGK, in a visible session) or log in to Codex", PROVIDERS, 4),
    bind(Cmd::Reconnect, "c", "reconnect", "Providers: reconnect the account on AGK in place, or log in to Codex again", PROVIDERS | COMPACT_HIDE, 5),
    bind(Cmd::Disconnect, "d", "disconnect", "Providers: disconnect, after typing the short key (runs through the Discord accounts bot)", PROVIDERS | COMPACT_HIDE, 6),
    bind(Cmd::UseOnOled, "u", "use on OLED", "Providers: make the account the OLED sign-in through LLM Usage", PROVIDERS | COMPACT_HIDE, 7),
    bind(Cmd::Copy, "y", "copy id", "Providers: copy the short id (never the address)", PROVIDERS | COMPACT_HIDE, 9),
    bind(Cmd::Rescan, "F5", "rescan", "Providers: read every source again", PROVIDERS | COMPACT_HIDE, 10),
    bind(Cmd::Palette, "ctrl-p", "commands", "Command palette", LIST | COMPACT_HIDE, 8),
    bind(Cmd::Keys, "?", "keys", "This key sheet", SESSIONS | PROJECTS | COMPACT_HIDE, 9),
    bind(Cmd::TogglePreview, "v", "", "Show or hide the preview beside the list", SESSIONS, 90),
    bind(Cmd::ListFocus, "tab", "", "Type into the selected session; while typing, tab comes back to this list with the session still on screen", SESSIONS, 90),
    bind(Cmd::HideList, "z", "", "Hide or keep the list while typing (saved); a double tab while typing zooms for one visit", SESSIONS, 90),
    bind(Cmd::Archive, "A", "", "Show or hide archived sessions; ⏎ resumes one", SESSIONS | ARCHIVE, 90),
    bind(Cmd::ViewSessions, "1", "", "Sessions", CONTROL, 90),
    bind(Cmd::ViewProjects, "2", "", "Projects", CONTROL, 90),
    bind(Cmd::ViewLibrary, "3", "", "Library, at the last section used", CONTROL, 90),
    bind(Cmd::ViewProviders, "p", "", "Providers: accounts, quotas and which account each session uses", CONTROL, 90),
    bind(Cmd::ViewSection, "4 5 6 7", "", "Library at OS, MCP, Skills or Rules", LIST, 90),
    bind(Cmd::PrevNextView, "←→", "", "Previous or next view", CONTROL, 90),
    bind(Cmd::Settings, ",", "", "Settings; 8 works too", CONTROL, 90),
    bind(Cmd::Health, "s", "", "Settings at Health: host metrics, read only while open", CONTROL, 90),
    bind(Cmd::Back, "esc", "", "Close the overlay, then clear the filter, then leave the archive or a conversation list; never quits", LIST, 90),
    bind(Cmd::Rescan, "F5", "", "Rescan sessions, projects and the library", SESSIONS, 90),
    bind(Cmd::Reload, "ctrl-r", "", "Reload AGK; sessions keep running", CONTROL, 90),
    bind(Cmd::Quit, "q q", "", "Quit AGK; sessions keep running", LIST, 90),
    // The archive.
    bind(Cmd::Restore, "⏎", "resume", "Start the archived session again and open it", ARCHIVE, 1),
    bind(Cmd::Filter, "/", "filter", "", ARCHIVE, 2),
    bind(Cmd::Copy, "y", "copy id", "", ARCHIVE, 3),
    bind(Cmd::Back, "esc", "back", "", ARCHIVE, 4),
    // Typing. Tab and Ctrl-g are AGK's; every other key goes to the agent.
    bind(Cmd::Forward, "keys", "go to", "Every key goes to the agent except tab and ctrl-g; esc, shift-tab and ctrl-r included", TYPING | COMPACT_HIDE, 1),
    bind(Cmd::ListFocus, "tab", "list", "The list beside the pane takes the focus; the session stays on screen. Tab again types into the selected one; a quick double tab zooms the pane until the next tab (not saved)", TYPING, 2),
    bind(Cmd::LeaveTyping, "ctrl-g", "back to list", "Back to the list", TYPING, 3),
    bind(Cmd::Newline, "shift-⏎", "newline", "A newline without sending; alt-⏎ works too", TYPING, 4),
    bind(Cmd::History, "pgup", "history", "Scroll back through history; pgdn and end return. A full-screen program keeps these keys", TYPING, 5),
    bind(Cmd::CopyDrag, "drag", "copy", "Drag over the pane to copy; a double click copies a word", TYPING, 6),
    bind(Cmd::Paste, "paste", "arrives whole", "Pasted text arrives in one piece", TYPING, 7),
    // Typing with the list focused (after one tab).
    bind(Cmd::Select, "↑↓", "switch", "With the list focused while typing: move the selection, the pane follows live; j and k work too", TYPING_LIST | COMPACT_HIDE, 1),
    // Shorter on a phone width, so tab and ctrl-g still fit.
    bind(Cmd::Select, "↑↓", "move", "", TYPING_LIST | COMPACT_ONLY, 1),
    bind(Cmd::Open, "⏎", "type", "With the list focused while typing: type into the selected session (an ended one resumes); tab, a click on the pane and the wheel over it work too. Esc does nothing there", TYPING_LIST, 2),
    bind(Cmd::ListFocus, "tab", "back to typing", "", TYPING_LIST | COMPACT_HIDE, 3),
    bind(Cmd::ListFocus, "tab", "back", "", TYPING_LIST | COMPACT_ONLY, 3),
    bind(Cmd::LeaveTyping, "ctrl-g", "list", "", TYPING_LIST, 4),
    bind(Cmd::New, "n", "new", "With the list focused while typing: n, x, r, q, ←→ and the other list keys work as in the list", TYPING_LIST | COMPACT_HIDE, 5),
    bind(Cmd::Close, "x", "close", "", TYPING_LIST | COMPACT_HIDE, 6),
    bind(Cmd::PrevNextView, "←→", "views", "", TYPING_LIST | COMPACT_HIDE, 7),
    // Settings (an overlay).
    bind(Cmd::Select, "↑↓", "row", "Move between rows", SETTINGS, 1),
    bind(Cmd::Change, "←→", "change, live preview", "Change the value, with a live preview; h and l work too", SETTINGS | COMPACT_HIDE, 2),
    bind(Cmd::Change, "←→", "change", "", SETTINGS | COMPACT_ONLY, 2),
    bind(Cmd::Save, "⏎", "save", "Save every change to tui.conf; space works too", SETTINGS, 3),
    bind(Cmd::Install, "⏎", "sets up", "On Agents: set up the chosen agent", SETTINGS | COMPACT_HIDE, 3),
    // Shorter on a phone width, so `esc revert` still fits (spec 5.5).
    bind(Cmd::Install, "⏎", "setup", "", SETTINGS | COMPACT_ONLY, 3),
    bind(Cmd::Back, "esc", "revert and close", "Revert the changes since the last save, then close; , works too", SETTINGS | COMPACT_HIDE, 4),
    bind(Cmd::Back, "esc", "revert", "", SETTINGS | COMPACT_ONLY, 4),
    bind(Cmd::ThemeCustomize, "C", "customize", "Copy the theme on screen into Custom and edit it", SETTINGS | COMPACT_HIDE, 5),
    bind(Cmd::ThemeEdit, "E", "edit custom colours", "Edit the custom colours", SETTINGS | COMPACT_HIDE, 6),
    bind(Cmd::ColorDepth, "D", "depth", "Cycle the colour depth", SETTINGS | COMPACT_HIDE, 7),
    bind(Cmd::HideList, "z", "", "While typing: keep or hide the list", SETTINGS, 90),
    // Overlays.
    bind(Cmd::PickAgent, "↑↓", "or letter picks agent", "Pick an agent: h x c o r t u, or 1 to 7", LAUNCHER, 1),
    bind(Cmd::FolderPick, "←→", "folder", "On Folder: previous or next folder; type to filter or a path", LAUNCHER, 1),
    bind(Cmd::Filter, "type", "to filter", "", LAUNCHER, 2),
    bind(Cmd::Confirm, "⏎", "next, then create and open", "Go on to the name, then create the session and open it", LAUNCHER, 3),
    bind(Cmd::Confirm, "⏎", "next", "", LAUNCHER, 3),
    bind(Cmd::Confirm, "⏎", "create and open", "", LAUNCHER, 3),
    bind(Cmd::Paste, "paste", "arrives whole", "", LAUNCHER, 4),
    bind(Cmd::Field, "tab", "field", "Next field in the launcher; shift-tab goes back", LAUNCHER, 5),
    bind(Cmd::Cancel, "esc", "cancel", "Close without creating anything", LAUNCHER, 6),
    bind(Cmd::Select, "↑↓", "move", "Move through the commands", PALETTE, 1),
    bind(Cmd::Confirm, "⏎", "run", "Run the selected command", PALETTE, 2),
    bind(Cmd::Cancel, "esc", "close", "Close the palette", PALETTE, 3),
    bind(Cmd::Confirm, "⏎", "keep", "Keep the filter", SEARCH, 1),
    bind(Cmd::Cancel, "esc", "restore", "Restore the previous filter", SEARCH, 2),
    bind(Cmd::Confirm, "y", "confirm", "Confirm; ⏎ works too", CONFIRM, 1),
    bind(Cmd::Cancel, "esc", "keep", "Keep things as they are; any other key works too", CONFIRM, 2),
    bind(Cmd::Confirm, "⏎", "save", "Save the field", FIELD, 1),
    bind(Cmd::Cancel, "esc", "cancel", "Close without saving", FIELD, 2),
    bind(Cmd::Scroll, "↑↓", "scroll", "Scroll the sheet; pgup and pgdn page", KEYSHEET, 1),
    bind(Cmd::Cancel, "esc", "close", "Close the sheet; ? works too", KEYSHEET, 2),
    bind(Cmd::Select, "↑↓", "row", "Move between colours", EDITOR, 1),
    bind(Cmd::Confirm, "⏎", "save", "Save the custom theme", EDITOR, 2),
    bind(Cmd::Cancel, "esc", "revert", "Revert to the colours before editing", EDITOR, 3),
    // Mouse.
    bind(Cmd::ClickRow, "click", "", "A row selects it; a second click opens it. While typing, another row switches session; the selected row or empty list space moves the focus to the list", MOUSE, 90),
    bind(Cmd::ClickPane, "click pane", "", "Start typing into the session", MOUSE, 90),
    bind(Cmd::ViewSessions, "click header", "", "A view name opens that view; a Library section name opens it; while typing, any header click leaves typing", MOUSE, 90),
    bind(Cmd::Wheel, "wheel", "", "Scroll the list, the preview, the detail or an overlay under the pointer; while typing, the wheel over the list moves the focus to it", MOUSE, 90),
];

/// True when a Settings binding acts on `row`. The hint line shows only
/// these: C, E and D on Theme, "sets up" on Agents, "save" elsewhere.
pub fn in_settings_row(cmd: Cmd, row: SettingsRow) -> bool {
    match cmd {
        Cmd::Save => row != SettingsRow::Agents,
        Cmd::Install => row == SettingsRow::Agents,
        Cmd::ThemeCustomize | Cmd::ThemeEdit | Cmd::ColorDepth => row == SettingsRow::Theme,
        _ => true,
    }
}

/// True when a launcher binding belongs on the hint line for `field`.
pub fn in_launcher_field(binding: &Binding, field: LauncherField) -> bool {
    use LauncherField::{Agent, Folder, Name, Prompt};
    match (binding.cmd, binding.hint) {
        (Cmd::PickAgent, _) => field == Agent,
        (Cmd::FolderPick, _) | (Cmd::Filter, _) => field == Folder,
        (Cmd::Confirm, "next, then create and open") => field == Agent,
        (Cmd::Confirm, "next") => field == Folder,
        (Cmd::Confirm, _) => matches!(field, Name | Prompt),
        (Cmd::Paste, _) => field == Prompt,
        _ => true,
    }
}

/// Hint-line bindings for a context, in rank order, as when nobody needs
/// you.
#[cfg(test)]
pub fn hints(ctx: u32, compact: bool) -> impl Iterator<Item = &'static Binding> {
    hints_for(ctx, compact, false)
}

/// Hint-line bindings for a context, in rank order. `needs_you` shows the
/// bindings that only make sense while a session needs you (Space).
pub fn hints_for(
    ctx: u32,
    compact: bool,
    needs_you: bool,
) -> impl Iterator<Item = &'static Binding> {
    let mut rows = KEYMAP
        .iter()
        .filter(move |binding| {
            (needs_you || binding.when == When::Always)
                && !binding.hint.is_empty()
                && binding.ctx & ctx != 0
                && !(compact && binding.ctx & COMPACT_HIDE != 0)
                && !(!compact && binding.ctx & COMPACT_ONLY != 0)
        })
        .collect::<Vec<_>>();
    // A conditional hint follows the fixed hints of its rank, so the
    // view's own ⏎ stays first (`⏎ resume   space next ◆` in the Archive).
    rows.sort_by_key(|binding| (binding.rank, binding.when != When::Always));
    rows.into_iter()
}

/// The documented key of a command, for the palette shortcut column.
pub fn key_for(cmd: Cmd) -> Option<&'static str> {
    KEYMAP
        .iter()
        .find(|binding| binding.cmd == cmd && binding.ctx & (CONTROL | TYPING) != 0)
        .map(|binding| binding.keys)
}

pub const SHEET_SECTIONS: [&str; 5] = ["List", "Typing", "Overlays", "Settings", "Mouse"];

fn sheet_section(binding: &Binding) -> &'static str {
    if binding.ctx & MOUSE != 0 {
        "Mouse"
    } else if binding.ctx & (TYPING | TYPING_LIST) != 0 {
        "Typing"
    } else if binding.ctx & SETTINGS != 0 && binding.ctx & CONTROL == 0 {
        "Settings"
    } else if binding.ctx & OVERLAYS != 0 {
        "Overlays"
    } else {
        "List"
    }
}

/// The key sheet, grouped by section. A key documented twice with the same
/// sentence appears once.
pub fn sheet() -> Vec<(&'static str, &'static Binding)> {
    let mut rows: Vec<(&'static str, &'static Binding)> = Vec::new();
    for section in SHEET_SECTIONS {
        for binding in KEYMAP {
            if binding.sheet.is_empty() || sheet_section(binding) != section {
                continue;
            }
            if rows
                .iter()
                .any(|(_, seen)| seen.keys == binding.keys && seen.sheet == binding.sheet)
            {
                continue;
            }
            rows.push((section, binding));
        }
    }
    rows
}

/// Parses the display form into key presses. `"q q"` is one sequence of two
/// presses; any other space-separated list holds alternatives, each one press.
#[cfg(test)]
pub fn parse_keys(keys: &str) -> Vec<Vec<crossterm::event::KeyEvent>> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    fn one(token: &str) -> Option<KeyEvent> {
        let (code, modifiers) = match token {
            "⏎" => (KeyCode::Enter, KeyModifiers::NONE),
            "esc" => (KeyCode::Esc, KeyModifiers::NONE),
            "tab" => (KeyCode::Tab, KeyModifiers::NONE),
            "↑↓" => (KeyCode::Down, KeyModifiers::NONE),
            "←→" => (KeyCode::Right, KeyModifiers::NONE),
            "pgup" => (KeyCode::PageUp, KeyModifiers::NONE),
            "F5" => (KeyCode::F(5), KeyModifiers::NONE),
            "shift-⏎" => (KeyCode::Enter, KeyModifiers::SHIFT),
            "space" => (KeyCode::Char(' '), KeyModifiers::NONE),
            _ => {
                if let Some(rest) = token.strip_prefix("ctrl-") {
                    let mut chars = rest.chars();
                    let character = chars.next()?;
                    if chars.next().is_some() {
                        return None;
                    }
                    (KeyCode::Char(character), KeyModifiers::CONTROL)
                } else {
                    let mut chars = token.chars();
                    let character = chars.next()?;
                    if chars.next().is_some() {
                        return None;
                    }
                    (KeyCode::Char(character), KeyModifiers::NONE)
                }
            }
        };
        Some(KeyEvent::new(code, modifiers))
    }
    let tokens = keys.split(' ').collect::<Vec<_>>();
    if tokens.len() == 2 && tokens[0] == tokens[1] {
        return one(tokens[0])
            .map(|key| vec![vec![key, key]])
            .unwrap_or_default();
    }
    tokens
        .into_iter()
        .filter_map(one)
        .map(|key| vec![key])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_lines_match_the_step_three_screens() {
        let labels = |ctx, compact, needs_you| {
            hints_for(ctx, compact, needs_you)
                .map(|binding| format!("{} {}", binding.keys, binding.hint))
                .collect::<Vec<_>>()
        };
        // Screen 1: someone needs you.
        assert_eq!(
            labels(SESSIONS, false, true),
            [
                "⏎ type",
                "space next ◆",
                "n new",
                "r title",
                "a auto-title",
                "x close",
                "/ filter",
                "ctrl-p commands",
                "? keys"
            ]
        );
        // Nobody: step 2 unchanged.
        assert!(
            !labels(SESSIONS, false, false)
                .iter()
                .any(|label| label.starts_with("space"))
        );
        assert_eq!(
            labels(SESSIONS, false, false),
            hints(SESSIONS, false)
                .map(|binding| format!("{} {}", binding.keys, binding.hint))
                .collect::<Vec<_>>()
        );
        // Screen 7: compact.
        assert_eq!(
            labels(SESSIONS, true, true)[..3],
            ["⏎ type", "space next ◆", "n new"]
        );
        // The view's own ⏎ stays first elsewhere.
        assert_eq!(
            labels(PROJECTS, false, true)[..2],
            ["⏎ open", "space next ◆"]
        );
        assert_eq!(
            labels(ARCHIVE, false, true)[..2],
            ["⏎ resume", "space next ◆"]
        );
        assert_eq!(
            labels(LIBRARY, false, true)[..2],
            ["tab section", "space next ◆"]
        );
        // Never in typing or an overlay.
        for ctx in [TYPING, SETTINGS, LAUNCHER, PALETTE] {
            assert!(
                !labels(ctx, false, true)
                    .iter()
                    .any(|label| label.starts_with("space")),
                "{ctx}"
            );
        }
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        assert_eq!(
            parse_keys("space"),
            [vec![KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)]]
        );
    }

    #[test]
    fn hint_lines_match_the_step_two_screens() {
        let labels = |ctx| {
            hints(ctx, false)
                .map(|binding| format!("{} {}", binding.keys, binding.hint))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(SESSIONS),
            [
                "⏎ type",
                "n new",
                "r title",
                "a auto-title",
                "x close",
                "/ filter",
                "ctrl-p commands",
                "? keys"
            ]
        );
        assert_eq!(
            labels(PROJECTS),
            [
                "⏎ open",
                "n new here",
                "/ filter",
                "F5 rescan",
                "ctrl-p commands",
                "? keys"
            ]
        );
        assert_eq!(
            labels(LIBRARY),
            [
                "tab section",
                "↑↓ move",
                "/ filter",
                "y copy name",
                "F5 rescan",
                "ctrl-p commands"
            ]
        );
        assert_eq!(
            labels(ARCHIVE),
            ["⏎ resume", "/ filter", "y copy id", "esc back"]
        );
        assert_eq!(labels(PALETTE), ["↑↓ move", "⏎ run", "esc close"]);
        let settings = |row, compact| {
            hints(SETTINGS, compact)
                .filter(|binding| in_settings_row(binding.cmd, row))
                .map(|binding| format!("{} {}", binding.keys, binding.hint))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            settings(SettingsRow::Theme, false),
            [
                "↑↓ row",
                "←→ change, live preview",
                "⏎ save",
                "esc revert and close",
                "C customize",
                "E edit custom colours",
                "D depth"
            ]
        );
        assert_eq!(
            settings(SettingsRow::Preview, false),
            [
                "↑↓ row",
                "←→ change, live preview",
                "⏎ save",
                "esc revert and close"
            ]
        );
        assert_eq!(
            settings(SettingsRow::Agents, false),
            [
                "↑↓ row",
                "←→ change, live preview",
                "⏎ sets up",
                "esc revert and close"
            ]
        );
        assert_eq!(
            settings(SettingsRow::Theme, true),
            ["↑↓ row", "←→ change", "⏎ save", "esc revert"]
        );
        assert_eq!(
            settings(SettingsRow::Agents, true),
            ["↑↓ row", "←→ change", "⏎ setup", "esc revert"]
        );
        let launcher = |field| {
            hints(LAUNCHER, false)
                .filter(|binding| in_launcher_field(binding, field))
                .map(|binding| format!("{} {}", binding.keys, binding.hint))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            launcher(LauncherField::Agent),
            [
                "↑↓ or letter picks agent",
                "⏎ next, then create and open",
                "tab field",
                "esc cancel"
            ]
        );
        assert_eq!(
            launcher(LauncherField::Folder),
            [
                "←→ folder",
                "type to filter",
                "⏎ next",
                "tab field",
                "esc cancel"
            ]
        );
        assert_eq!(
            launcher(LauncherField::Name),
            ["⏎ create and open", "tab field", "esc cancel"]
        );
        assert_eq!(
            launcher(LauncherField::Prompt),
            [
                "⏎ create and open",
                "paste arrives whole",
                "tab field",
                "esc cancel"
            ]
        );
        assert_eq!(key_for(Cmd::Title), Some("r"));
        assert_eq!(key_for(Cmd::Rescan), Some("F5"));
        assert_eq!(key_for(Cmd::Quit), Some("q q"));
        assert_eq!(key_for(Cmd::Archive), Some("A"));
    }

    #[test]
    fn key_sheet_groups_every_section_without_duplicates() {
        let rows = sheet();
        for section in SHEET_SECTIONS {
            assert!(rows.iter().any(|(name, _)| *name == section), "{section}");
        }
        assert!(rows.iter().any(|(_, binding)| binding.keys == "4 5 6 7"));
        assert_eq!(parse_keys("q q").len(), 1);
        assert_eq!(parse_keys("4 5 6 7").len(), 4);
    }
}
