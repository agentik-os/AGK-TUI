//! The one keymap table. The hint line, the palette shortcut column, the `?`
//! key sheet and Settings › Help are all generated from it. Dispatch stays in
//! input.rs; the test `keymap_matches_dispatch` ties the two together.

use crate::model::SettingsSection;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    Select,
    Open,
    LeaveTyping,
    ViewSessions,
    ViewProjects,
    ViewLibrary,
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
}

pub const SESSIONS: u16 = 1;
pub const PROJECTS: u16 = 1 << 1;
pub const LIBRARY: u16 = 1 << 2;
/// Settings with the focus on the content.
pub const SETTINGS: u16 = 1 << 3;
/// Settings with the focus on the section list.
pub const SETTINGS_NAV: u16 = 1 << 4;
pub const TYPING: u16 = 1 << 5;
/// Dropped from the hint line on a compact terminal.
pub const COMPACT_HIDE: u16 = 1 << 6;
pub const MOUSE: u16 = 1 << 7;
pub const PICKER: u16 = 1 << 8;
pub const PALETTE: u16 = 1 << 9;
pub const SEARCH: u16 = 1 << 10;
pub const CONFIRM: u16 = 1 << 11;
pub const FIELD: u16 = 1 << 12;
pub const KEYSHEET: u16 = 1 << 13;
pub const EDITOR: u16 = 1 << 14;

pub const LIST: u16 = SESSIONS | PROJECTS | LIBRARY;
pub const ANY_SETTINGS: u16 = SETTINGS | SETTINGS_NAV;
pub const CONTROL: u16 = LIST | ANY_SETTINGS;
pub const OVERLAYS: u16 = PICKER | PALETTE | SEARCH | CONFIRM | FIELD | KEYSHEET | EDITOR;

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
    pub ctx: u16,
    /// Hint-line order, lower first.
    pub rank: u8,
}

const fn bind(
    cmd: Cmd,
    keys: &'static str,
    hint: &'static str,
    sheet: &'static str,
    ctx: u16,
    rank: u8,
) -> Binding {
    Binding {
        cmd,
        keys,
        hint,
        sheet,
        ctx,
        rank,
    }
}

#[rustfmt::skip]
pub const KEYMAP: &[Binding] = &[
    // The list views.
    bind(Cmd::Open, "⏎", "type", "Open the selected session and type into it", SESSIONS, 1),
    bind(Cmd::Open, "⏎", "open", "Open the selected item", PROJECTS, 1),
    bind(Cmd::Open, "⏎", "open", "Open the selected item", LIBRARY, 3),
    bind(Cmd::NextSection, "tab", "section", "Next Library section; shift-tab goes back", LIBRARY, 1),
    bind(Cmd::Select, "↑↓", "move", "Move the selection; j and k work too", LIBRARY, 2),
    bind(Cmd::Select, "↑↓", "", "Move the selection; j and k work too", SESSIONS | PROJECTS, 90),
    bind(Cmd::New, "n", "new", "New session, from the launcher", SESSIONS, 2),
    bind(Cmd::New, "n", "new here", "New session in the selected project", PROJECTS, 2),
    bind(Cmd::Title, "r", "title", "Set a title; it is never overwritten", SESSIONS | COMPACT_HIDE, 3),
    bind(Cmd::AutoTitle, "a", "auto-title", "Ask the local model for a title", SESSIONS | COMPACT_HIDE, 4),
    bind(Cmd::RenameId, "R", "", "Rename the RMUX session id", SESSIONS, 90),
    bind(Cmd::Close, "x", "close", "Close the session and archive it, after a confirmation", SESSIONS | COMPACT_HIDE, 5),
    bind(Cmd::Filter, "/", "filter", "Filter the list; ⏎ keeps the filter, esc restores it", LIST | COMPACT_HIDE, 6),
    bind(Cmd::Rescan, "F5", "rescan", "Rescan sessions, projects and the library", PROJECTS | LIBRARY | COMPACT_HIDE, 7),
    bind(Cmd::Palette, "ctrl-p", "commands", "Command palette", LIST | COMPACT_HIDE, 8),
    bind(Cmd::Keys, "?", "keys", "This key sheet", SESSIONS | PROJECTS | COMPACT_HIDE, 9),
    bind(Cmd::TogglePreview, "v", "", "Show or hide the preview beside the list", SESSIONS, 90),
    bind(Cmd::HideList, "z", "", "Hide or keep the list while typing", SESSIONS, 90),
    bind(Cmd::ViewSessions, "1", "", "Sessions", CONTROL, 90),
    bind(Cmd::ViewProjects, "2", "", "Projects", CONTROL, 90),
    bind(Cmd::ViewLibrary, "3", "", "Library, at the last section used", CONTROL, 90),
    bind(Cmd::ViewSection, "4 5 6 7", "", "Library at OS, MCP, Skills or Rules", LIST, 90),
    bind(Cmd::PrevNextView, "←→", "", "Previous or next view", LIST | SETTINGS_NAV, 90),
    bind(Cmd::Settings, ",", "", "Settings; 8 works too", LIST, 90),
    bind(Cmd::Health, "s", "", "Settings at System: host metrics and health", LIST, 90),
    bind(Cmd::Back, "esc", "", "Leave a conversation list, collapse, or clear the filter", LIST, 90),
    bind(Cmd::Rescan, "F5", "", "Rescan sessions, projects and the library", SESSIONS, 90),
    bind(Cmd::Reload, "ctrl-r", "", "Reload AGK; sessions keep running", CONTROL, 90),
    bind(Cmd::Quit, "q q", "", "Quit AGK; sessions keep running", LIST, 90),
    // Typing.
    bind(Cmd::Forward, "keys", "go to", "Every key goes to the agent, Tab and ctrl-r included", TYPING, 1),
    bind(Cmd::LeaveTyping, "ctrl-g", "back to list", "Back to the list; the only key AGK keeps", TYPING, 2),
    bind(Cmd::Newline, "shift-⏎", "newline", "A newline without sending; alt-⏎ works too", TYPING, 3),
    bind(Cmd::History, "pgup", "history", "Scroll back through history; pgdn and end return", TYPING, 4),
    bind(Cmd::CopyDrag, "drag", "copy", "Drag over the pane to copy; a double click copies a word", TYPING, 5),
    bind(Cmd::Paste, "paste", "arrives whole", "Pasted text arrives in one piece", TYPING, 6),
    // Settings.
    bind(Cmd::Select, "↑↓", "row", "Move between rows", ANY_SETTINGS, 1),
    bind(Cmd::Scroll, "↑↓", "scroll", "Scroll the section text", SETTINGS, 1),
    bind(Cmd::Change, "←→", "change", "Change the value, with a live preview", SETTINGS, 2),
    bind(Cmd::Save, "⏎", "save", "Save the value to tui.conf", SETTINGS, 3),
    bind(Cmd::Install, "⏎", "install", "Install or repair the selected provider", SETTINGS, 3),
    bind(Cmd::Rescan, "⏎", "rescan", "Rescan now, like F5 (Runtime and System)", SETTINGS, 3),
    bind(Cmd::Open, "⏎", "open", "Open the section", SETTINGS_NAV, 3),
    bind(Cmd::Back, "esc", "revert and close", "Revert a preview, or close Settings", ANY_SETTINGS, 4),
    bind(Cmd::ThemeCustomize, "C", "customize", "Copy the theme on screen into Custom and edit it", SETTINGS, 5),
    bind(Cmd::ThemeEdit, "E", "edit", "Edit the custom colours", SETTINGS, 6),
    bind(Cmd::ColorDepth, "D", "depth", "Cycle the colour depth", SETTINGS, 7),
    bind(Cmd::HideList, "z", "", "While typing: keep or hide the list (Sessions section)", SETTINGS, 90),
    // Overlays.
    bind(Cmd::PickAgent, "↑↓", "or letter picks agent", "Pick an agent: h x c o r t u, or 1 to 7", PICKER, 1),
    bind(Cmd::Confirm, "⏎", "next", "Go on to the name", PICKER, 2),
    bind(Cmd::Cancel, "esc", "cancel", "Close without creating anything", PICKER, 3),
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
    bind(Cmd::ClickRow, "click", "", "A row selects it; a second click opens it; while typing it switches session", MOUSE, 90),
    bind(Cmd::ClickPane, "click pane", "", "Start typing into the session", MOUSE, 90),
    bind(Cmd::ViewSessions, "click header", "", "A view name opens that view", MOUSE, 90),
    bind(Cmd::Wheel, "wheel", "", "Scroll the list, the preview or the detail under the pointer", MOUSE, 90),
];

/// True when a Settings binding acts in `section`. The Settings hint line
/// shows only these, so each section lists the keys it really handles.
pub fn in_settings_section(cmd: Cmd, section: SettingsSection) -> bool {
    use SettingsSection::{About, Appearance, Help, Providers, Runtime, Sessions, System};
    match cmd {
        Cmd::Select => matches!(section, Appearance | Providers | Sessions),
        Cmd::Scroll => matches!(section, System | Help | About),
        Cmd::Change => matches!(section, Appearance | Sessions),
        Cmd::Save | Cmd::ThemeCustomize | Cmd::ThemeEdit | Cmd::ColorDepth => section == Appearance,
        Cmd::Install => section == Providers,
        Cmd::Rescan => matches!(section, Runtime | System),
        Cmd::HideList => section == Sessions,
        _ => true,
    }
}

/// Hint-line bindings for a context, in rank order.
pub fn hints(ctx: u16, compact: bool) -> impl Iterator<Item = &'static Binding> {
    let mut rows = KEYMAP
        .iter()
        .filter(move |binding| {
            !binding.hint.is_empty()
                && binding.ctx & ctx != 0
                && !(compact && binding.ctx & COMPACT_HIDE != 0)
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|binding| binding.rank);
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
    } else if binding.ctx & TYPING != 0 {
        "Typing"
    } else if binding.ctx & OVERLAYS != 0 {
        "Overlays"
    } else if binding.ctx & LIST == 0 && binding.ctx & ANY_SETTINGS != 0 {
        "Settings"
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
    fn hint_lines_match_the_step_one_screens() {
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
                "⏎ open",
                "/ filter",
                "F5 rescan",
                "ctrl-p commands"
            ]
        );
        let settings = |section| {
            hints(SETTINGS, false)
                .filter(|binding| in_settings_section(binding.cmd, section))
                .map(|binding| format!("{} {}", binding.keys, binding.hint))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            settings(SettingsSection::Appearance),
            [
                "↑↓ row",
                "←→ change",
                "⏎ save",
                "esc revert and close",
                "C customize",
                "E edit",
                "D depth"
            ]
        );
        // Every other section lists only the keys it handles.
        assert_eq!(
            settings(SettingsSection::Sessions),
            ["↑↓ row", "←→ change", "esc revert and close"]
        );
        assert_eq!(
            settings(SettingsSection::Providers),
            ["↑↓ row", "⏎ install", "esc revert and close"]
        );
        assert_eq!(
            settings(SettingsSection::Runtime),
            ["⏎ rescan", "esc revert and close"]
        );
        assert_eq!(
            settings(SettingsSection::Help),
            ["↑↓ scroll", "esc revert and close"]
        );
        assert_eq!(key_for(Cmd::Title), Some("r"));
        assert_eq!(key_for(Cmd::Rescan), Some("F5"));
        assert_eq!(key_for(Cmd::Quit), Some("q q"));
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
