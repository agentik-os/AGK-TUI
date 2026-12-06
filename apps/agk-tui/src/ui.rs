use std::{cell::Cell, time::Instant};

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Rect, Size},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{
        Block, BorderType, Clear, HighlightSpacing, List, ListItem, ListState, Padding, Paragraph,
        Wrap,
    },
};
use ratatui_rmux::{PaneState, PaneWidget};

use crate::{
    data::{ControlObject, DETECTED_STATUS, RuntimeRecord, Source},
    identity,
    input::{LAUNCHER_LETTERS, palette_items},
    keymap,
    layout::{self, FrameLayout},
    model::{
        App, DataSource, Density, Focus, LauncherField, LauncherState, McpState, Mode, Overlay,
        SessionKind, SettingsRow, SettingsState, StateKind, View, data_age, mcp_display,
        mcp_display_full, mcp_state, short_age,
    },
    selection::PreviewGrid,
    system_info::{format_percent, format_token_total},
    theme::{CustomColors, Palette, Theme},
};

/// Borrowed preview payload prepared by the RMUX integration.  The hot tail
/// keeps full styles/cursor data; deep history intentionally falls back to
/// plain captured rows with a cheap-tail/lazy-history model.
#[derive(Clone, Copy)]
pub enum SessionPreview<'a> {
    Live(&'a PaneState),
    History(&'a [String]),
    /// Visible screen from `rmux capture-pane` when the SDK grid cannot be read.
    Captured(&'a [String]),
    CurrentSession,
    /// The pane cannot be shown. The string is the underlying error, when known.
    Unavailable(Option<&'a str>),
}

thread_local! {
    /// Reverse video for the selection fill and the TYPING chip, used at 16
    /// colours and with the ANSI-native palette. Set once per frame.
    static REVERSE: Cell<bool> = const { Cell::new(false) };
}

fn reverse() -> bool {
    REVERSE.with(Cell::get)
}

fn selection_style(colors: Palette) -> Style {
    if reverse() {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
            .fg(colors.selection_text)
            .bg(colors.selection_bg)
    }
}

fn chip_style(colors: Palette) -> Style {
    if reverse() {
        Style::default()
            .fg(colors.accent)
            .add_modifier(Modifier::REVERSED)
    } else {
        Style::default().fg(colors.chip_fg).bg(colors.chip_bg)
    }
}

fn muted(colors: Palette) -> Style {
    Style::default().fg(colors.text_muted)
}

fn faint(colors: Palette) -> Style {
    Style::default().fg(colors.faint)
}

fn text(colors: Palette) -> Style {
    Style::default().fg(colors.text)
}

pub fn draw(frame: &mut Frame, app: &mut App, preview: SessionPreview<'_>) {
    let area = frame.area();
    // The resolved palette already inherits the terminal background unless
    // the theme paints its own canvas (by design or to stay readable).
    let resolved = app.resolved_palette();
    let colors = resolved.palette;
    REVERSE.with(|flag| flag.set(resolved.reverse_selection()));
    app.preview_rect = None;
    frame.render_widget(
        Block::default().style(Style::default().bg(colors.background)),
        area,
    );
    let frame_layout = app.frame_layout(Size::new(area.width, area.height));
    draw_header(frame, app, &frame_layout, colors);
    draw_frame_rules(frame, &frame_layout, colors);
    if let Some(hairline) = frame_layout.hairline
        && frame_layout.list.width > 0
        && frame_layout.detail.width > 0
        && app.view != View::Providers
    {
        // While the pane owns the keys the vertical line takes the accent:
        // the one focus cue of the typing view (V3b).
        let color = if app.typing_in_pane() && app.view == View::Sessions {
            colors.accent
        } else {
            colors.hairline
        };
        draw_hairline(frame, hairline, color);
        // The joints take the line's colour, accent included.
        draw_joints(frame, &frame_layout, hairline, color);
    }
    if let Some(rail) = frame_layout.rail {
        // The list hidden for an agent's 60-column floor leaves its line:
        // a click or the wheel there leaves the pane as on the list.
        let line = Rect::new(rail.x, rail.y, 1, rail.height);
        let color = if app.typing_in_pane() {
            colors.accent
        } else {
            colors.hairline
        };
        draw_hairline(frame, line, color);
        draw_joints(frame, &frame_layout, line, color);
    }
    let size = if frame_layout.compact {
        Density::Compact
    } else {
        Density::Standard
    };
    let content = Rect::new(
        frame_layout.body.x,
        frame_layout.list.y,
        frame_layout.body.width,
        frame_layout.list.height,
    );
    match app.view {
        View::Sessions => {
            app.preview_width = 0;
            app.preview_height = 0;
            draw_sessions(frame, app, preview, &frame_layout, colors);
        }
        View::Projects => draw_projects(frame, app, content, size, colors),
        View::Agents => {
            draw_sections(frame, app, frame_layout.sections, colors);
            draw_agents(frame, app, content, size, colors);
        }
        View::Os => {
            draw_sections(frame, app, frame_layout.sections, colors);
            draw_os(frame, app, content, size, colors);
        }
        View::Mcp => {
            draw_sections(frame, app, frame_layout.sections, colors);
            draw_mcp(frame, app, content, size, colors);
        }
        View::Skills => {
            draw_sections(frame, app, frame_layout.sections, colors);
            draw_skills(frame, app, content, size, colors);
        }
        View::Rules => {
            draw_sections(frame, app, frame_layout.sections, colors);
            draw_rules(frame, app, content, size, colors);
        }
        View::Archive => draw_archive(frame, app, &frame_layout, colors),
        View::Providers => draw_providers(frame, app, content, frame_layout.compact, colors),
    }
    draw_hint_line(frame, app, frame_layout.hint, frame_layout.compact, colors);
    draw_selection(frame, app, colors);
    draw_overlay(frame, app, area, colors);
}

/// Highlights the cells covered by the mouse selection.
fn draw_selection(frame: &mut Frame, app: &App, colors: Palette) {
    let (Some(selection), Some(rect)) = (app.selection, app.preview_rect) else {
        return;
    };
    if !selection.moved {
        return;
    }
    let rect = rect.intersection(frame.area());
    let buffer = frame.buffer_mut();
    for row in rect.y..rect.y + rect.height {
        for column in rect.x..rect.x + rect.width {
            if selection.contains(column, row) {
                buffer[(column, row)].set_style(selection_style(colors));
            }
        }
    }
}

/// Reads back the characters rendered inside the pane for copy.
pub fn capture_preview_grid(buffer: &ratatui::buffer::Buffer, rect: Rect) -> PreviewGrid {
    let rect = rect.intersection(buffer.area);
    let rows = (rect.y..rect.y + rect.height)
        .map(|row| {
            // A double-width glyph occupies two cells and the renderer
            // leaves a blank in the second one. Copying that blank would
            // put a space after every CJK character or emoji.
            let mut covered = 0usize;
            (rect.x..rect.x + rect.width)
                .map(|column| {
                    if covered > 0 {
                        covered -= 1;
                        return String::new();
                    }
                    let symbol = buffer[(column, row)].symbol();
                    covered = Span::raw(symbol).width().saturating_sub(1);
                    symbol.to_owned()
                })
                .collect()
        })
        .collect();
    PreviewGrid { rect, rows }
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// Draws `left` and a right-aligned `right` on one row, cutting the left
/// side when both do not fit.
fn draw_split_row(
    frame: &mut Frame,
    rect: Rect,
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    base: Style,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let width = usize::from(rect.width);
    let right_width = spans_width(&right).min(width);
    let left = fit_spans(
        left,
        width.saturating_sub(right_width + usize::from(right_width > 0)),
    );
    let gap = width.saturating_sub(spans_width(&left) + right_width);
    let mut spans = left;
    spans.push(Span::raw(" ".repeat(gap)));
    spans.extend(fit_spans(right, right_width));
    frame.render_widget(Paragraph::new(Line::from(spans)).style(base), rect);
}

/// Cuts spans to `width` display columns, ending the last kept span with
/// an ellipsis when something was removed.
fn fit_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    if spans_width(&spans) <= width {
        return spans;
    }
    let mut kept = Vec::new();
    let mut used = 0usize;
    for span in spans {
        let span_width = span.width();
        if used + span_width < width {
            used += span_width;
            kept.push(span);
            continue;
        }
        let room = width.saturating_sub(used);
        if room > 0 {
            let content = abbreviate_end(&span.content, room);
            kept.push(Span::styled(content, span.style));
        }
        break;
    }
    kept
}

// ---------------------------------------------------------------- header

fn draw_header(frame: &mut Frame, app: &App, frame_layout: &FrameLayout, colors: Palette) {
    let rect = frame_layout.header;
    if rect.width == 0 {
        return;
    }
    let compact = frame_layout.compact;
    let active = app.view.top();
    let mut left = vec![Span::styled(" agk", text(colors))];
    let mut column = 4u16;
    let hits = layout::header_hits(rect.width, app.view, compact, app.counts.needs_you);
    let lone = hits.len() == 1;
    for (range, top) in hits {
        left.push(Span::raw(" ".repeat(usize::from(range.start - column))));
        // The active view stays lit while typing (V3c).
        let style = if Some(top) == active {
            Style::default().fg(colors.accent)
        } else {
            muted(colors)
        };
        left.push(Span::styled(layout::header_label(top, compact), style));
        column = range.end;
    }
    if compact && lone {
        left.push(Span::styled(" ›", faint(colors)));
    }
    let left_width = spans_width(&left);
    let room = usize::from(rect.width).saturating_sub(left_width + 3 + 1);
    let right = header_right(app, compact, colors)
        .into_iter()
        .find(|candidate| spans_width(candidate) <= room)
        .unwrap_or_default();
    let mut spans = left;
    let gap = usize::from(rect.width).saturating_sub(left_width + spans_width(&right) + 1);
    spans.push(Span::raw(" ".repeat(gap)));
    spans.extend(right);
    frame.render_widget(Paragraph::new(Line::from(spans)), rect);
}

/// The right side of the header, from the widest form to the narrowest:
/// the host label goes first, then the words, then the counts.
fn header_right(app: &App, compact: bool, colors: Palette) -> Vec<Vec<Span<'static>>> {
    let counts = app.counts;
    // Before the first read, with no saved snapshot, there is nothing to
    // count (§8.3): the header shows only the host.
    let unread = app.data == DataSource::None
        && app.snapshot.runtimes.is_empty()
        && app.launching.is_empty();
    if unread {
        let host = vec![Span::styled(app.host_label.clone(), faint(colors))];
        return if compact {
            vec![Vec::new()]
        } else {
            vec![host, Vec::new()]
        };
    }
    let items = |words: bool, host: bool| {
        let separator = if words { "   " } else { "  " };
        let mut parts: Vec<Span<'static>> = Vec::new();
        let push = |parts: &mut Vec<Span<'static>>, span: Span<'static>| {
            if !parts.is_empty() {
                parts.push(Span::raw(separator));
            }
            parts.push(span);
        };
        if counts.needs_you > 0 {
            let label = if words {
                format!("◆ {} needs you", counts.needs_you)
            } else {
                format!("◆ {}", counts.needs_you)
            };
            push(
                &mut parts,
                Span::styled(label, Style::default().fg(colors.warning)),
            );
        }
        let working = if words {
            format!("● {} working", counts.working)
        } else {
            format!("● {}", counts.working)
        };
        push(
            &mut parts,
            Span::styled(working, Style::default().fg(colors.success)),
        );
        let idle = if words {
            format!("○ {} idle", counts.idle)
        } else {
            format!("○ {}", counts.idle)
        };
        push(&mut parts, Span::styled(idle, muted(colors)));
        if host && !app.host_label.is_empty() {
            push(
                &mut parts,
                Span::styled(app.host_label.clone(), faint(colors)),
            );
        }
        parts
    };
    // Last resort: only the needs-you count, which the tabs always leave
    // room for (`layout::header_hits`).
    let needs_only = if counts.needs_you > 0 {
        vec![Span::styled(
            layout::needs_you_short(counts.needs_you),
            Style::default().fg(colors.warning),
        )]
    } else {
        Vec::new()
    };
    if compact {
        vec![items(false, false), needs_only]
    } else {
        vec![
            items(true, true),
            items(true, false),
            items(false, false),
            needs_only,
        ]
    }
}

fn draw_hairline(frame: &mut Frame, rect: Rect, color: Color) {
    let lines = (0..rect.height)
        .map(|_| Line::styled("│", Style::default().fg(color)))
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), rect);
}

/// The full-width hairlines under the header and above the hint line (V1).
fn draw_frame_rules(frame: &mut Frame, frame_layout: &FrameLayout, colors: Palette) {
    for rule in [frame_layout.top_rule, frame_layout.bottom_rule] {
        if rule.width == 0 || rule.height == 0 {
            continue;
        }
        frame.render_widget(
            Paragraph::new(Line::styled(
                "─".repeat(usize::from(rule.width)),
                Style::default().fg(colors.hairline),
            )),
            rule,
        );
    }
}

/// Joins the vertical line to the rules with `┬` and `┴` where it meets
/// them (it starts lower in the Library, under the section row).
fn draw_joints(frame: &mut Frame, frame_layout: &FrameLayout, hairline: Rect, color: Color) {
    let buffer = frame.buffer_mut();
    let style = Style::default().fg(color);
    let top = frame_layout.top_rule;
    if top.height > 0 && hairline.y == top.bottom() {
        buffer[(hairline.x, top.y)].set_symbol("┬").set_style(style);
    }
    let bottom = frame_layout.bottom_rule;
    if bottom.height > 0 && hairline.bottom() == bottom.y {
        buffer[(hairline.x, bottom.y)]
            .set_symbol("┴")
            .set_style(style);
    }
}

// ------------------------------------------------------------- hint line

/// The keymap context of the hint line right now.
pub fn hint_context(app: &App) -> u32 {
    match &app.overlay {
        Overlay::None => {}
        Overlay::Search { .. } => return keymap::SEARCH,
        Overlay::Palette { .. } => return keymap::PALETTE,
        Overlay::Launcher(_) => return keymap::LAUNCHER,
        Overlay::Settings(_) => return keymap::SETTINGS,
        Overlay::ConfirmClose { .. } | Overlay::ConfirmResume { .. } | Overlay::ConfirmQuit => {
            return keymap::CONFIRM;
        }
        Overlay::ProviderSheet { .. } => return keymap::PALETTE,
        Overlay::AddClaudeAccount { .. } | Overlay::ConfirmDisconnect { .. } => {
            return keymap::FIELD;
        }
        Overlay::KeySheet { .. } => return keymap::KEYSHEET,
        Overlay::CustomTheme { .. } => return keymap::EDITOR,
        Overlay::NewAgentConversation { .. }
        | Overlay::RenameSession { .. }
        | Overlay::TitleSession { .. } => return keymap::FIELD,
    }
    if app.typing_in_pane() {
        return keymap::TYPING;
    }
    if app.typing_list_focus() && app.view == View::Sessions {
        return keymap::TYPING_LIST;
    }
    match app.view {
        View::Sessions => keymap::SESSIONS,
        View::Projects => keymap::PROJECTS,
        View::Archive => keymap::ARCHIVE,
        View::Providers => keymap::PROVIDERS,
        _ => keymap::LIBRARY,
    }
}

fn draw_hint_line(frame: &mut Frame, app: &App, rect: Rect, compact: bool, colors: Palette) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let width = usize::from(rect.width);
    let context = hint_context(app);
    let typing = context == keymap::TYPING;
    let mut spans = if typing {
        vec![
            Span::raw(" "),
            Span::styled(" TYPING ", chip_style(colors)),
            Span::raw("  "),
        ]
    } else {
        vec![Span::styled(" LIST", muted(colors)), Span::raw("  ")]
    };
    // The transient status wins; otherwise the context's faint note.
    let (note, status_faint) = match app.status.as_deref() {
        Some(status) => (status.to_owned(), false),
        None => (hint_note(app, compact), true),
    };
    let left_width = spans_width(&spans);
    let kind = app
        .typed_runtime()
        .or_else(|| app.current_session())
        .map(identity::provider_label)
        .unwrap_or_else(|| "the agent".into());
    let settings_row = match &app.overlay {
        Overlay::Settings(state) => Some(state.row),
        _ => None,
    };
    let launcher_field = match &app.overlay {
        Overlay::Launcher(state) => Some(state.field),
        _ => None,
    };
    // A full-screen program (less, top) keeps pgup: no history hint (V3e).
    let program_screen = typing && app.program_owns_screen();
    let bindings = keymap::hints_for(context, compact, app.counts.needs_you > 0)
        .filter(|binding| !(program_screen && binding.cmd == keymap::Cmd::History))
        .filter(|binding| {
            settings_row.is_none_or(|row| {
                keymap::in_settings_row(binding.cmd, row)
                    && (binding.cmd != keymap::Cmd::ThemeEdit || app.theme == Theme::Custom)
            }) && launcher_field.is_none_or(|field| keymap::in_launcher_field(binding, field))
        })
        .collect::<Vec<_>>();
    let hint_spans = |binding: &keymap::Binding| {
        if binding.cmd == keymap::Cmd::Forward {
            let label = if compact {
                format!("keys → {kind}")
            } else {
                format!("keys go to {kind}")
            };
            vec![Span::styled(label, muted(colors))]
        } else {
            vec![
                Span::styled(binding.keys, text(colors)),
                Span::raw(" "),
                Span::styled(binding.hint, muted(colors)),
            ]
        }
    };
    // Ctrl-g is the only key that leaves typing: room for its hint is kept,
    // and the hints ranked before it give way when the line is short.
    let keep = bindings
        .iter()
        .find(|binding| binding.cmd == keymap::Cmd::LeaveTyping)
        .map(|binding| (binding.rank, spans_width(&hint_spans(binding)) + 3));
    let fill = |budget: usize| {
        let mut out = Vec::new();
        let mut used = 0usize;
        let mut first = true;
        for binding in &bindings {
            let hint = hint_spans(binding);
            let separator = if first { 0 } else { 3 };
            let hint_width = spans_width(&hint) + separator;
            let reserve = match keep {
                Some((rank, width)) if binding.rank < rank => width,
                _ => 0,
            };
            if used + hint_width + reserve > budget {
                if reserve > 0 {
                    continue;
                }
                break;
            }
            if !first {
                out.push(Span::raw("   "));
            }
            out.extend(hint);
            used += hint_width;
            first = false;
        }
        (out, used)
    };
    // The `data Ns` badge sits at the right end in warn, in every context;
    // the status or note before it is cut first (§7.2).
    let badge = data_badge(app);
    let badge_width = badge.as_ref().map_or(0, |badge| badge.chars().count() + 2);
    // The right side takes the room the hints leave; only when the two do
    // not fit together is it cut to half the line. An empty right side
    // reserves no gap.
    // A transient status is set off from the hints by `·` and at least
    // three blank columns, never glued to the last hint (V3f).
    let lead = if status_faint {
        0
    } else {
        STATUS_LEAD.chars().count() + 2
    };
    let reserve = |status: &str| {
        let count = status.chars().count();
        if count == 0 {
            badge_width
        } else {
            count + 2 + lead + if badge_width > 0 { badge_width + 1 } else { 0 }
        }
    };
    let (mut hints, used) = fill(width.saturating_sub(left_width + badge_width));
    let mut status = note.clone();
    if left_width + used + reserve(&status) > width {
        // While typing the Ctrl-g hint stays first and the status takes
        // everything else, cut at its end; elsewhere it gets half the line.
        let room = match keep {
            Some((_, keep_width)) => {
                // Ctrl-g is then the first hint: no separator before it.
                let badge_room = if badge_width > 0 { badge_width + 1 } else { 0 };
                width.saturating_sub(
                    left_width + keep_width.saturating_sub(3) + lead + 2 + badge_room,
                )
            }
            None => (width / 2).saturating_sub(badge_width),
        };
        status = if let Some(short) =
            short_status(&note).filter(|short| short.chars().count() <= room)
        {
            // A status with a short form reads whole instead of elided.
            short.to_owned()
        } else if status_faint || keep.is_some() {
            abbreviate_end(&note, room)
        } else {
            abbreviate(&note, room)
        };
        hints = fill(width.saturating_sub(left_width + reserve(&status))).0;
    }
    spans.extend(hints);
    let mut right = if status.is_empty() {
        Vec::new()
    } else if status_faint {
        vec![Span::styled(status, faint(colors)), Span::raw(" ")]
    } else {
        vec![
            Span::styled(STATUS_LEAD, faint(colors)),
            Span::styled(status, muted(colors)),
            Span::raw(" "),
        ]
    };
    if let Some(badge) = badge {
        if !right.is_empty() {
            right.push(Span::raw("  "));
        }
        right.push(Span::styled(badge, Style::default().fg(colors.warning)));
        right.push(Span::raw(" "));
    }
    draw_split_row(frame, rect, spans, right, Style::default());
}

/// What sets a transient status apart from the hints before it.
const STATUS_LEAD: &str = "· ";

/// The short form of a status that must stay readable on a compact line.
fn short_status(status: &str) -> Option<&'static str> {
    (status == crate::input::STILL_READING).then_some("Still reading…")
}

/// `data {age}` while the rows are late or from the saved snapshot.
pub fn data_badge(app: &App) -> Option<String> {
    data_age(app.data, Instant::now(), app.now()).map(|age| format!("data {age}"))
}

/// The faint right side of the hint line when no status is shown: the
/// Library read age, the palette's search scope, the launcher's repeat
/// hint. Dropped on a compact terminal except the Library age.
fn hint_note(app: &App, compact: bool) -> String {
    match &app.overlay {
        Overlay::Palette { .. } if !compact => {
            let library = match &app.library {
                Some(library) => format!(
                    "{} library items",
                    library.agents.len()
                        + library.os_packages.len()
                        + library.mcp_servers.len()
                        + library.skills.len()
                        + library.rules.len()
                ),
                None => "library not read yet".to_owned(),
            };
            let projects = app.snapshot.objects.len();
            format!(
                "searches {} sessions · {projects} project{} · {library} · settings",
                app.snapshot.runtimes.len() + app.launching.len(),
                if projects == 1 { "" } else { "s" }
            )
        }
        Overlay::Launcher(state) if !compact && state.field == LauncherField::Agent => {
            "n ⏎ ⏎ repeats the last agent".to_owned()
        }
        Overlay::None if app.view.is_library() && app.mode == Mode::Control => match &app.library {
            Some(library) => format!("library read {}", age_ago(app.now(), library.read_at)),
            None => String::new(),
        },
        Overlay::None if app.view == View::Providers && !compact => match &app.providers {
            _ if app.providers_loading && app.providers.is_none() => "reading providers…".into(),
            Some(snapshot) => format!("providers read {}", age_ago(app.now(), snapshot.read_at)),
            None => String::new(),
        },
        _ => String::new(),
    }
}

// -------------------------------------------------------------- sessions

/// The rows of a list between its title and filter rows and its footer
/// row. Drawing and click mapping both use it.
pub fn list_rows(app: &App, list: Rect) -> Rect {
    let top = u16::from(app.view == View::Archive) + u16::from(filter_row_shown(app));
    let top = top.min(list.height);
    let bottom = list_footer(app, list)
        .map_or(0, |_| 1)
        .min(list.height - top);
    Rect::new(list.x, list.y + top, list.width, list.height - top - bottom)
}

/// The footer row of a list: ` N archived   A` in Sessions, the source
/// legend in MCP and Skills.
pub fn list_footer(app: &App, list: Rect) -> Option<Rect> {
    let shown = match app.view {
        View::Sessions => app.snapshot.archived_count > 0,
        View::Mcp | View::Skills => app.library.is_some(),
        _ => false,
    };
    (shown && list.height >= 3 && list.width > 0)
        .then(|| Rect::new(list.x, list.bottom() - 1, list.width.saturating_sub(1), 1))
}

fn filter_row_shown(app: &App) -> bool {
    !app.query.is_empty() || matches!(app.overlay, Overlay::Search { .. })
}

/// The filter row sits under the Archive title row.
fn filter_row_rect(app: &App, list: Rect) -> Rect {
    let skip = u16::from(app.view == View::Archive).min(list.height);
    Rect::new(list.x, list.y + skip, list.width, list.height - skip)
}

/// Lines per list item in the current view; click mapping uses it.
pub fn list_row_height(app: &App) -> u16 {
    match app.view {
        View::Mcp | View::Skills => 1,
        View::Sessions | View::Archive => app.preferences.row_lines.height(),
        _ => 2,
    }
}

/// The inline filter: `/value▌` while editing, `/query` while kept.
fn draw_filter_row(frame: &mut Frame, app: &App, list: Rect, count: usize, colors: Palette) {
    let list = filter_row_rect(app, list);
    if !filter_row_shown(app) || list.height == 0 {
        return;
    }
    let row = Rect::new(list.x, list.y, list.width.saturating_sub(1), 1);
    let (left, style) = match &app.overlay {
        Overlay::Search { value, .. } => (format!(" /{value}▌"), text(colors)),
        _ => (format!(" /{}", app.query), muted(colors)),
    };
    draw_split_row(
        frame,
        row,
        vec![Span::styled(left, style)],
        vec![Span::styled(count.to_string(), faint(colors))],
        Style::default(),
    );
}

/// A list column of Projects or the Library: the inline filter row, then
/// the rows under it, so drawing and click mapping (`list_rows`) agree.
/// While the detail has the focus the list is drawn quieter.
fn draw_list(
    frame: &mut Frame,
    app: &App,
    list_area: Rect,
    items: Vec<ListItem<'static>>,
    colors: Palette,
) {
    draw_filter_row(frame, app, list_area, items.len(), colors);
    let rows = list_rows(app, list_area);
    if app.view.is_library() && app.library.is_none() {
        frame.render_widget(
            Paragraph::new(Line::styled(" Reading the library…", muted(colors)))
                .block(panel(colors)),
            rows,
        );
    } else {
        selectable(frame, &app.list_offset, rows, items, app.selected, colors);
    }
    if app.focus == Focus::Detail {
        dim_unfocused(frame.buffer_mut(), list_area, colors);
    }
}

/// Draws a list footer row: `left` muted text, `right` faint.
fn draw_footer_row(frame: &mut Frame, rect: Rect, left: String, right: String, colors: Palette) {
    draw_split_row(
        frame,
        rect,
        vec![Span::styled(left, faint(colors))],
        vec![Span::styled(right, faint(colors))],
        Style::default(),
    );
}

/// The focus cue between list and detail: the column without the focus
/// drops text to muted and muted to faint, as the list does while typing.
/// The selected row keeps its fill and its colours, so it still shows which
/// item the detail describes.
fn dim_unfocused(buffer: &mut Buffer, rect: Rect, colors: Palette) {
    let rect = rect.intersection(buffer.area);
    for row in rect.y..rect.bottom() {
        for column in rect.x..rect.right() {
            let cell = &mut buffer[(column, row)];
            let selected = if reverse() {
                cell.modifier.contains(Modifier::REVERSED)
            } else {
                cell.bg == colors.selection_bg && colors.selection_bg != colors.surface
            };
            if selected {
                continue;
            }
            if cell.fg == colors.text {
                cell.set_fg(colors.text_muted);
            } else if cell.fg == colors.text_muted {
                cell.set_fg(colors.faint);
            }
        }
    }
}

/// `{source · }{project} · `: the facts after the tag, before the state.
fn row_lead(runtime: &RuntimeRecord) -> String {
    let source = identity::source_word(runtime)
        .map(|source| format!("{source} · "))
        .unwrap_or_default();
    format!("{source}{} · ", row_project(runtime))
}

fn row_project(runtime: &RuntimeRecord) -> String {
    runtime
        .project
        .clone()
        .or_else(|| runtime.client.clone())
        .or_else(|| {
            let path = home_relative(&runtime.cwd);
            path.rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "~".into())
}

/// `now`, `Nm`, `Nh` or `Nd` since the last activity.
pub fn age(now: f64, then: f64) -> String {
    let seconds = (now - then).max(0.0) as u64;
    match seconds {
        0..60 => "now".into(),
        60..3_600 => format!("{}m", seconds / 60),
        3_600..86_400 => format!("{}h", seconds / 3_600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// `2m ago`, or `just now` under a minute (never `now ago`).
pub fn age_ago(now: f64, then: f64) -> String {
    match age(now, then).as_str() {
        "now" => "just now".into(),
        unit => format!("{unit} ago"),
    }
}

fn state_color(kind: StateKind, colors: Palette) -> Color {
    match kind {
        StateKind::NeedsYou => colors.warning,
        StateKind::Working => colors.success,
        StateKind::Failed => colors.error,
        StateKind::Idle | StateKind::Ended | StateKind::Pending | StateKind::Other => {
            colors.text_muted
        }
    }
}

/// A session row: exactly two lines, so moving the selection never shifts
/// other rows.
fn session_item(
    app: &App,
    runtime: &RuntimeRecord,
    width: u16,
    dimmed: bool,
    colors: Palette,
) -> ListItem<'static> {
    let state = app.row_state_of(runtime);
    let width = usize::from(width);
    let needs_you = state.kind == StateKind::NeedsYou;
    // A session that needs you shows how long it has waited (§4.1).
    let since = runtime
        .signal
        .as_ref()
        .filter(|_| needs_you)
        .map_or(runtime.last_activity, |signal| signal.at);
    let age = age(app.now(), since);
    let quiet = matches!(state.kind, StateKind::Idle | StateKind::Ended);
    // A row that needs you keeps `text` even when idle; only the typing
    // dim mutes it.
    let name_style = if dimmed || (quiet && !needs_you) {
        muted(colors)
    } else {
        text(colors)
    };
    let facts_style = if dimmed { faint(colors) } else { muted(colors) };
    let warn = Style::default().fg(colors.warning);
    let name_room = width.saturating_sub(3 + age.chars().count() + 2);
    let name = abbreviate_end(runtime.display_name(), name_room);
    let gap = width.saturating_sub(3 + name.chars().count() + age.chars().count() + 1);
    let first = Line::from(vec![
        Span::raw(" "),
        Span::styled(
            state.glyph(),
            Style::default().fg(state_color(state.kind, colors)),
        ),
        Span::raw(" "),
        Span::styled(name, name_style),
        Span::raw(" ".repeat(gap)),
        Span::styled(age.clone(), faint(colors)),
        Span::raw(" "),
    ]);
    // Line 2: `   {TAG}  {source · }{project} · {state}`. The tag sits in a
    // fixed six-column slot in the muted role (never the accent), so the
    // provider reads as a label, not as one of the facts (STEP4-SPEC §2).
    let tag = identity::padded_tag(runtime);
    let lead = row_lead(runtime);
    let mut facts = format!("{lead}{}", state.word);
    // `also in T3` comes before the resume hint: it is the fact (another
    // app holds the same provider session), the hint is repeated in the
    // pane line, and a list cut at its preferred width keeps the fact.
    if let Some(app_name) = runtime
        .external
        .as_ref()
        .and_then(|external| external.also_in.as_deref())
    {
        facts.push_str(&format!(" · also in {app_name}"));
    }
    if state.kind == StateKind::Ended && runtime.resumable() {
        facts.push_str(" · ⏎ resumes");
    }
    if runtime.hermes_profile.as_deref() == Some("unlock-agent") {
        facts.push_str(" · local, no cloud");
    }
    let tag_style = if dimmed { faint(colors) } else { muted(colors) };
    if app.preferences.row_lines == crate::theme::RowLines::One {
        // ` {glyph} {TAG} {display name}  {source · project · state}` with
        // the age right-aligned. The tag is always drawn, a row that needs
        // you included.
        let room = width.saturating_sub(3 + identity::TAG_WIDTH + 1 + age.chars().count() + 2);
        // A row that needs you says why: the word comes first, source and
        // project give way before it, and the name yields up to half the
        // room so the word (`asks: …`, `done, unread`) is never cut away.
        let (name, facts, lead) = if needs_you {
            let word = state.word.as_str();
            let word_len = word.chars().count();
            let name_len = runtime.display_name().chars().count();
            let name_room = room
                .saturating_sub(word_len + 2)
                .max(room / 2)
                .min(name_len);
            let name = abbreviate_end(runtime.display_name(), name_room);
            let facts_room = room.saturating_sub(name.chars().count() + 2);
            if lead.chars().count() + word_len <= facts_room {
                let head = lead.chars().count() + 2;
                (name, format!("{lead}{word}"), head)
            } else {
                (name, abbreviate_end(word, facts_room), 2)
            }
        } else {
            let name = abbreviate_end(runtime.display_name(), room);
            let facts_room = room.saturating_sub(name.chars().count() + 2);
            (name, abbreviate_end(&facts, facts_room), 0)
        };
        let used = 3
            + identity::TAG_WIDTH
            + 1
            + name.chars().count()
            + if facts.is_empty() {
                0
            } else {
                2 + facts.chars().count()
            };
        let gap = width.saturating_sub(used + age.chars().count() + 1);
        let mut spans = vec![
            Span::raw(" "),
            Span::styled(
                state.glyph(),
                Style::default().fg(state_color(state.kind, colors)),
            ),
            Span::raw(" "),
            Span::styled(tag.clone(), tag_style),
            Span::raw(" "),
            Span::styled(name, name_style),
        ];
        if !facts.is_empty() {
            let facts = format!("  {facts}");
            if needs_you {
                // `  {source · project} · ` muted when it fits, the word in warn.
                let (head, tail) = split_chars(&facts, lead);
                spans.push(Span::styled(head, facts_style));
                spans.push(Span::styled(tail, warn));
            } else {
                spans.push(Span::styled(facts, facts_style));
            }
        }
        spans.extend([
            Span::raw(" ".repeat(gap)),
            Span::styled(age, faint(colors)),
            Span::raw(" "),
        ]);
        return ListItem::new(Line::from(spans));
    }
    // `abbreviate_end` cuts from the end: the tag and the source stay.
    let head_width = 3 + identity::TAG_WIDTH + 2;
    let facts = abbreviate_end(&facts, width.saturating_sub(1 + head_width));
    let pad = width.saturating_sub(head_width + facts.chars().count());
    let mut second = vec![
        Span::raw("   "),
        Span::styled(tag, tag_style),
        Span::raw("  "),
    ];
    if needs_you {
        let (head, tail) = split_chars(&facts, lead.chars().count());
        second.push(Span::styled(head, facts_style));
        second.push(Span::styled(tail, warn));
    } else {
        second.push(Span::styled(facts, facts_style));
    }
    second.push(Span::styled(" ".repeat(pad), facts_style));
    ListItem::new(vec![first, Line::from(second)])
}

/// Splits `text` after `count` characters.
fn split_chars(text: &str, count: usize) -> (String, String) {
    let index = text
        .char_indices()
        .nth(count)
        .map_or(text.len(), |(index, _)| index);
    (text[..index].to_owned(), text[index..].to_owned())
}

fn draw_sessions(
    frame: &mut Frame,
    app: &mut App,
    preview: SessionPreview<'_>,
    frame_layout: &FrameLayout,
    colors: Palette,
) {
    // The other rows go quiet only while the pane owns the keys; with the
    // list focused (Tab while typing) the list reads as it does in LIST.
    let typing = app.typing_in_pane();
    let list = frame_layout.list;
    if list.width > 0 {
        let records = app.filtered_sessions().collect::<Vec<_>>();
        draw_filter_row(frame, app, list, records.len(), colors);
        let reading = records.is_empty() && app.data == DataSource::None && app.query.is_empty();
        let items = records
            .iter()
            .enumerate()
            .map(|(index, runtime)| {
                session_item(
                    app,
                    runtime,
                    list.width,
                    typing && index != app.selected,
                    colors,
                )
            })
            .collect();
        if reading {
            // No cache and no read yet (§8.3): one muted line.
            frame.render_widget(
                Paragraph::new(Line::styled(" Reading sessions…", muted(colors)))
                    .block(panel(colors)),
                list_rows(app, list),
            );
        } else {
            selectable(
                frame,
                &app.list_offset,
                list_rows(app, list),
                items,
                app.selected,
                colors,
            );
        }
        if let Some(footer) = list_footer(app, list) {
            draw_footer_row(
                frame,
                footer,
                format!(" {} archived", app.snapshot.archived_count),
                "A".to_owned(),
                colors,
            );
        }
    }
    if frame_layout.detail.width == 0 {
        return;
    }
    let pane = frame_layout.pane;
    // A failed history capture must not keep the live screen labelled as
    // history, or the event loop keeps asking for scrollback.
    let history_window = match preview {
        SessionPreview::History(lines) => {
            let viewport = usize::from(pane.height.max(1));
            let max_scroll = lines.len().saturating_sub(viewport).min(u16::MAX as usize) as u16;
            app.preview_max_scroll = max_scroll;
            app.preview_scroll = app.preview_scroll.min(max_scroll);
            let end = lines.len().saturating_sub(usize::from(app.preview_scroll));
            let start = end.saturating_sub(viewport);
            Some(&lines[start..end])
        }
        _ => {
            app.preview_scroll = 0;
            app.preview_max_scroll = 0;
            None
        }
    };
    app.preview_width = pane.width;
    app.preview_height = pane.height;
    app.preview_rect = Some(pane);
    draw_pane_header(frame, app, frame_layout.pane_header, colors);
    match preview {
        SessionPreview::Live(state) => {
            frame.render_widget(PaneWidget::new(state), pane);
            let cropped = cropped_rows(&state.snapshot, pane.width);
            mark_cropped_columns(frame, pane, &cropped, colors);
        }
        SessionPreview::Captured(lines) => {
            let visible = usize::from(pane.height.max(1));
            let start = lines.len().saturating_sub(visible);
            let cropped = lines[start..]
                .iter()
                .map(|line| line.trim_end().chars().count() > usize::from(pane.width))
                .collect::<Vec<_>>();
            let rows = lines[start..]
                .iter()
                .map(|line| Line::styled(line.clone(), text(colors)));
            frame.render_widget(Paragraph::new(Text::from_iter(rows)), pane);
            mark_cropped_columns(frame, pane, &cropped, colors);
        }
        SessionPreview::History(_) => {
            let rows = history_window
                .unwrap_or_default()
                .iter()
                .map(|line| Line::styled(line.clone(), text(colors)));
            frame.render_widget(Paragraph::new(Text::from_iter(rows)), pane);
        }
        // AGK's own one-line notices keep the gutter when the pane starts
        // at the screen edge; a mirrored pane stays edge to edge.
        SessionPreview::CurrentSession => frame.render_widget(
            Paragraph::new(Line::styled(
                format!(
                    "{}this session runs AGK itself, not mirrored",
                    if pane.x == 0 { " " } else { "" }
                ),
                muted(colors),
            )),
            pane,
        ),
        SessionPreview::Unavailable(detail) => frame.render_widget(
            Paragraph::new(Line::styled(
                format!(
                    "{}{}",
                    if pane.x == 0 { " " } else { "" },
                    unavailable_line(app, detail)
                ),
                muted(colors),
            )),
            pane,
        ),
    }
}

/// The pane header's size, truthful about the session behind the pane
/// (STEP4-SPEC §3.3): `44×19` plus ` of 200×50` (warn) when the session is
/// larger and the view is cropped, `28×22 · small` when the session is
/// smaller than the pane, `46×22 · narrow` for an agent pane under its
/// 60-column floor.
pub fn pane_size_words(app: &App) -> (String, Option<String>) {
    let pane = (app.preview_width, app.preview_height);
    let size = |(width, height): (u16, u16)| format!("{width}×{height}");
    match app.preview_source {
        Some(source) if source.0 > pane.0 || source.1 > pane.1 => {
            (size(pane), Some(format!(" of {}", size(source))))
        }
        Some(source) if source != pane && source.0 > 0 && source.1 > 0 => {
            (format!("{} · small", size(source)), None)
        }
        _ if app.pane_kind() == layout::PaneKind::Agent
            && pane.0 < layout::MIN_AGENT_PANE_WIDTH =>
        {
            (format!("{} · narrow", size(pane)), None)
        }
        _ => (size(pane), None),
    }
}

/// Paints a faint `›` in the pane's last column on each row where the
/// session has content past the pane's right edge.
fn mark_cropped_columns(frame: &mut Frame, pane: Rect, rows: &[bool], colors: Palette) {
    if pane.width == 0 {
        return;
    }
    let x = pane.right() - 1;
    let buffer = frame.buffer_mut();
    for (row, cropped) in rows.iter().enumerate().take(usize::from(pane.height)) {
        if *cropped {
            buffer[(x, pane.y + row as u16)]
                .set_symbol("›")
                .set_style(faint(colors));
        }
    }
}

/// Rows of a live grid with a visible cell at or past `width`.
fn cropped_rows(snapshot: &rmux_sdk::PaneSnapshot, width: u16) -> Vec<bool> {
    if snapshot.cols <= width {
        return Vec::new();
    }
    (0..snapshot.rows)
        .map(|row| {
            snapshot.row_cells(row).is_some_and(|cells| {
                cells.iter().skip(usize::from(width)).any(|cell| {
                    let text = ratatui_rmux::theme::glyph_symbol(&cell.glyph);
                    !text.trim().is_empty()
                })
            })
        })
        .collect()
}

/// The one line shown when a pane cannot be mirrored. Before the first
/// read (no cache) there is nothing to mirror yet: the pane stays empty
/// rather than saying `offline` while RMUX is linked.
fn unavailable_line(app: &App, detail: Option<&str>) -> String {
    let detail = detail.map(str::trim).filter(|detail| !detail.is_empty());
    match app.current_session() {
        None if app.data == DataSource::None => String::new(),
        Some(runtime) if !runtime.live && runtime.source.store_only() => {
            external_line(app, runtime)
        }
        Some(runtime) if !runtime.live => {
            let at = local_hour_minute(runtime.last_activity);
            // Resuming an AGK session a T3 thread also holds runs the same
            // provider session in two apps: the pane line says so.
            let also = runtime
                .external
                .as_ref()
                .and_then(|external| external.also_in.as_deref())
                .map(|app_name| format!(" · also in {app_name}"))
                .unwrap_or_default();
            if runtime.resumable() {
                format!("ended {at}{also} · ⏎ resumes")
            } else {
                format!("ended {at}{also}")
            }
        }
        _ => match detail {
            Some(detail) => format!("offline · {detail}"),
            None => "offline".into(),
        },
    }
}

/// The pane line of a row another app owns (STEP4-SPEC §6.5): where it
/// lives and what Enter does there. No RMUX call is made for it.
fn external_line(app: &App, runtime: &RuntimeRecord) -> String {
    let external = runtime.external.clone().unwrap_or_default();
    let at = local_hour_minute(runtime.last_activity);
    match &runtime.source {
        Source::T3 => {
            let mut line = "T3 thread".to_owned();
            let pending = match (external.pending_approvals, external.pending_inputs) {
                (0, 0) => None,
                (approvals, 0) => Some(plural(approvals, "approval")),
                (0, inputs) => Some(plural(inputs, "input")),
                (approvals, inputs) => Some(format!(
                    "{} · {}",
                    plural(approvals, "approval"),
                    plural(inputs, "input")
                )),
            };
            if let Some(pending) = pending {
                line.push_str(&format!(" · {pending} pending"));
            } else if external.elsewhere {
                line.push_str(" · running in T3");
            } else {
                line.push_str(&format!(" · updated {at}"));
            }
            line.push_str(" · ⏎ opens in T3");
            line
        }
        Source::HermesCli if external.elsewhere => format!(
            "running in another terminal · active {} ago · ⏎ asks first",
            age(app.now(), runtime.last_activity)
        ),
        Source::Pi if external.elsewhere => {
            "running in Pi · resume it with pi --session".to_owned()
        }
        Source::Pi => format!("ended {at} · resume it in Pi with pi --session"),
        _ if runtime.resumable() => format!("ended {at} · ⏎ resumes"),
        _ => format!("ended {at}"),
    }
}

fn plural(count: u32, word: &str) -> String {
    format!("{count} {word}{}", if count == 1 { "" } else { "s" })
}

fn local_hour_minute(seconds: f64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(seconds as i64, 0)
        .single()
        .map_or_else(|| "--:--".into(), |time| time.format("%H:%M").to_string())
}

/// The branch of the project a session works in, when the project registry
/// knows it, else of the session's working directory (read off the UI
/// thread during the background refresh).
fn session_branch<'a>(app: &'a App, runtime: &RuntimeRecord) -> Option<&'a str> {
    runtime
        .project
        .as_deref()
        .and_then(|project| {
            app.snapshot
                .objects
                .iter()
                .find(|object| {
                    object.slug == project || object.id == project || object.name == project
                })
                .and_then(|object| object.metadata["branch"].as_str())
        })
        .or_else(|| app.cwd_branches.get(&runtime.cwd).map(String::as_str))
}

fn draw_pane_header(frame: &mut Frame, app: &App, rect: Rect, colors: Palette) {
    let Some(runtime) = app.current_session() else {
        draw_split_row(
            frame,
            rect,
            vec![Span::styled("No session selected", muted(colors))],
            Vec::new(),
            Style::default(),
        );
        return;
    };
    let (size, size_warn) = pane_size_words(app);
    let size_spans = |lead: &str| {
        let mut spans = vec![Span::styled(format!("{lead}{size}"), faint(colors))];
        if let Some(warn) = size_warn.clone() {
            spans.push(Span::styled(warn, Style::default().fg(colors.warning)));
        }
        spans
    };
    let mut right = if app.preview_scroll > 0 {
        vec![Span::styled(
            format!("history -{}", app.preview_scroll),
            muted(colors),
        )]
    } else if app.typing_in_pane() {
        let mut spans = vec![Span::styled("● typing", Style::default().fg(colors.accent))];
        spans.extend(size_spans(" · "));
        spans
    } else if app.mode == Mode::Terminal {
        // Tab while typing: the list has the focus, the pane stays live.
        let mut spans = vec![Span::styled("live", Style::default().fg(colors.success))];
        spans.extend(size_spans(" · "));
        spans
    } else if !runtime.live && runtime.source.store_only() {
        // A row another app owns has no pane behind it, so no size is
        // claimed for it (STEP4-SPEC §3.3, §6.5).
        Vec::new()
    } else {
        size_spans("preview · ")
    };
    // The name once (the title when there is one), then, by priority while
    // they fit whole: the RMUX name of a titled session, the kind as a
    // small label, the branch, the model and its tokens, the folder (V3a).
    // A part that does not fit is left out, never cut. The room is the same
    // in preview and in typing, so entering a session never reflows it.
    let name = vec![Span::styled(
        runtime.display_name().to_owned(),
        text(colors),
    )];
    let branch = session_branch(app, runtime);
    let folder = home_relative(&runtime.cwd);
    let has_folder = !runtime.cwd.trim().is_empty();
    let gap = || Span::raw("  ");
    // (display order, priority, spans)
    let mut parts: Vec<(u8, u8, Vec<Span<'static>>)> = Vec::new();
    // The provider tag first and always (muted, never the accent), then
    // the source, then the RMUX name of a titled session.
    parts.push((
        1,
        0,
        vec![
            gap(),
            Span::styled(identity::provider_tag(runtime), muted(colors)),
        ],
    ));
    if let Some(source) = identity::source_word(runtime) {
        parts.push((2, 1, vec![gap(), Span::styled(source, faint(colors))]));
    }
    // Which account the session draws on (STEP4-SPEC §7.6): `rmux · cc9*`.
    if let Some(route) = app.session_route(&runtime.name) {
        parts.push((
            7,
            1,
            vec![
                gap(),
                Span::styled(
                    format!("{} · {}", route.system, route.account),
                    faint(colors),
                ),
            ],
        ));
    }
    if runtime.display_name() != runtime.name {
        parts.push((
            3,
            2,
            vec![gap(), Span::styled(runtime.name.clone(), muted(colors))],
        ));
    }
    match branch {
        Some(branch) => {
            parts.push((
                4,
                3,
                vec![gap(), Span::styled(branch.to_owned(), muted(colors))],
            ));
            if has_folder {
                parts.push((
                    6,
                    6,
                    vec![Span::styled(format!("   {folder}"), faint(colors))],
                ));
            }
        }
        None if has_folder => {
            parts.push((
                4,
                5,
                vec![gap(), Span::styled(folder.clone(), muted(colors))],
            ));
        }
        None => {}
    }
    if let Some(usage) = runtime
        .model_usage
        .first()
        .filter(|usage| usage.io_tokens() > 0)
    {
        parts.push((
            5,
            4,
            vec![Span::styled(
                format!(
                    "   {} · {} tokens",
                    usage.model,
                    format_token_total(usage.io_tokens())
                ),
                faint(colors),
            )],
        ));
    }
    // The typing form is reserved, so entering a session whose size the
    // pane already has never reflows the left part; a crop suffix (` of
    // 200×50`) takes its own room while it lasts.
    let widest_right = spans_width(&right).max(format!("● typing · {size}").chars().count());
    let room = usize::from(rect.width).saturating_sub(widest_right + 3);
    let mut used = spans_width(&name);
    let mut by_priority = parts.iter().collect::<Vec<_>>();
    by_priority.sort_by_key(|(_, priority, _)| *priority);
    let mut kept = Vec::new();
    for (order, _, spans) in by_priority {
        let width = spans_width(spans);
        if used + width <= room {
            used += width;
            kept.push(*order);
        }
    }
    let mut left = name;
    for (order, _, spans) in parts {
        if kept.contains(&order) {
            left.extend(spans);
        }
    }
    // A session that needs you says so in warn before the size (§4.4),
    // when it fits beside the name and the parts kept, without cutting them.
    if app.row_state_of(runtime).kind == StateKind::NeedsYou
        && let Some(signal) = runtime.signal.as_ref()
    {
        let word = match signal.state {
            crate::data::SignalState::Waiting => "◆ asks",
            crate::data::SignalState::Attention if signal.reason.starts_with("failed") => {
                "◆ failed"
            }
            crate::data::SignalState::Attention => "◆ done",
        };
        if spans_width(&left) + spans_width(&right) + word.chars().count() + 4
            <= usize::from(rect.width)
        {
            right.insert(0, Span::raw("   "));
            right.insert(0, Span::styled(word, Style::default().fg(colors.warning)));
        }
    }
    draw_split_row(frame, rect, left, right, Style::default());
}

// -------------------------------------------------------------- projects

fn project_glyph(kind: &str) -> &'static str {
    match kind.to_ascii_lowercase().as_str() {
        "client" => "▪",
        "project" => "▫",
        _ => "·",
    }
}

fn draw_projects(frame: &mut Frame, app: &App, area: Rect, size: Density, colors: Palette) {
    let (list_area, detail_area) = panes(app, area, size);
    if list_area.width > 0 {
        let width = usize::from(list_area.width);
        let objects = app.filtered_objects().collect::<Vec<_>>();
        let items = objects
            .iter()
            .map(|object| {
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!(" {} ", project_glyph(&object.kind)), muted(colors)),
                        Span::styled(
                            abbreviate_end(&object.name, width.saturating_sub(4)),
                            text(colors),
                        ),
                    ]),
                    Line::styled(
                        abbreviate_end(
                            &format!(
                                "   {} · {}",
                                object.kind.to_ascii_lowercase(),
                                project_summary(object, &app.snapshot.runtimes)
                            ),
                            width.saturating_sub(1),
                        ),
                        muted(colors),
                    ),
                ])
            })
            .collect();
        draw_list(frame, app, list_area, items, colors);
    }
    if detail_area.width > 0 {
        let text = app.current_object().map_or_else(
            || {
                Text::from(
                    "No project found.\n\nFolders with a .git, package.json, Cargo.toml, \
                     pyproject.toml… inside your projects folder appear here on their own. \
                     Set `projects_root` or `project_roots` in ~/.config/agk/environment.yaml \
                     to choose where AGK looks.",
                )
            },
            |object| {
                let detected = object.status == DETECTED_STATUS;
                let sessions = project_sessions(object, &app.snapshot.runtimes);
                let mut lines = vec![
                    item_title(&object.name, &object.kind.to_ascii_lowercase(), colors),
                    Line::raw(""),
                    field("Status", &object.status, colors),
                    field(
                        "Path",
                        &object.path.as_deref().map_or("—".into(), home_relative),
                        colors,
                    ),
                ];
                if detected {
                    let stack = project_stack(object).join(" · ");
                    lines.push(field(
                        "Stack",
                        if stack.is_empty() { "—" } else { &stack },
                        colors,
                    ));
                    lines.push(field(
                        "Branch",
                        object.metadata["branch"].as_str().unwrap_or("—"),
                        colors,
                    ));
                } else {
                    lines.push(field("Slug", &object.slug, colors));
                    lines.push(field("ID", &object.id, colors));
                    lines.push(field(
                        "Parent",
                        object.parent_id.as_deref().unwrap_or("—"),
                        colors,
                    ));
                }
                lines.push(field(
                    "Sessions",
                    &if sessions.is_empty() {
                        "none".to_owned()
                    } else {
                        sessions.join(", ")
                    },
                    colors,
                ));
                lines.push(Line::raw(""));
                if object.kind.eq_ignore_ascii_case("project") && object.path.is_some() {
                    lines.push(Line::styled(
                        "n  new session in this project",
                        muted(colors),
                    ));
                }
                lines.push(Line::styled(
                    if detected {
                        "Source  detected on disk"
                    } else {
                        "Source  ~/.agentik/control.db"
                    },
                    muted(colors),
                ));
                Text::from(lines)
            },
        );
        detail(frame, detail_area, text, app, colors);
    }
}

// ------------------------------------------------------------- providers

fn tone_style(tone: crate::providers::Tone, colors: Palette) -> Style {
    use crate::providers::Tone;
    match tone {
        Tone::Normal => text(colors),
        Tone::Warn => Style::default().fg(colors.warning),
        Tone::Danger => Style::default().fg(colors.error),
        Tone::Muted => muted(colors),
    }
}

/// The value cut to leave at least one blank column, then padded.
fn pad(value: &str, width: usize) -> String {
    let value = abbreviate_end(value, width.saturating_sub(1));
    let count = value.chars().count();
    format!("{value}{}", " ".repeat(width.saturating_sub(count)))
}

fn pad_left(value: &str, width: usize) -> String {
    let count = value.chars().count();
    format!("{}{value}", " ".repeat(width.saturating_sub(count)))
}

/// The source label and age of a row's primary number: `relay 40s`.
fn reading_source(row: &crate::providers::AccountRow, now: f64) -> String {
    use crate::providers::AccountKind;
    match (row.kind, row.primary()) {
        (AccountKind::Local, _) => "local".into(),
        (_, Some(reading)) => {
            let age = reading
                .at
                .map(|at| format!(" {}", crate::providers::short_age(now - at)))
                .unwrap_or_default();
            let stale = if row.stale { " stale" } else { "" };
            format!("{}{age}{stale}", reading.source.label())
        }
        (_, None) => "—".into(),
    }
}

/// One account row; the live OLED sign-in's key takes the accent (once).
fn provider_row_line(
    row: &crate::providers::AccountRow,
    selected: bool,
    width: usize,
    now: f64,
    colors: Palette,
) -> Line<'static> {
    use crate::providers::pct;
    let marker = if selected { "› " } else { "  " };
    let key_style = if row.signed_in {
        Style::default().fg(colors.accent)
    } else {
        text(colors)
    };
    let state = tone_style(row.state.tone(), colors);
    let mut spans = vec![Span::styled(
        format!(" {marker}"),
        Style::default().fg(colors.accent),
    )];
    // A local model's name takes the key and address columns.
    let local = row.kind == crate::providers::AccountKind::Local;
    if width >= 100 {
        if local {
            spans.push(Span::styled(pad(&row.short, 21), key_style));
            spans.push(Span::styled(pad(&row.masked, 8), muted(colors)));
        } else {
            spans.push(Span::styled(pad(&row.short, 7), key_style));
            spans.push(Span::styled(pad(&row.masked, 22), muted(colors)));
        }
        spans.extend([
            Span::styled(pad(&row.state.word(now), 20), state),
            Span::styled(pad_left(&pct(row.h5()), 5), text(colors)),
            Span::styled(pad_left(&pct(row.week()), 7), text(colors)),
            Span::raw("   "),
            Span::styled(pad(&row.owner.word(), 18), muted(colors)),
            Span::styled(pad(&row.used_by.join(" · "), 25), muted(colors)),
            Span::styled(reading_source(row, now), faint(colors)),
        ]);
        return Line::from(fit_spans(spans, width));
    }
    spans.push(Span::styled(
        pad(&row.short, if local { 19 } else { 7 }),
        key_style,
    ));
    if local {
        // No quota on a local model: its state and size only.
        spans.push(Span::styled(pad(row.state.short_word(), 12), state));
        spans.push(Span::styled(row.masked.clone(), muted(colors)));
    } else if width >= 64 {
        spans.extend([
            Span::styled(pad(&row.state.word(now), 20), state),
            Span::styled(pad_left(&pct(row.h5()), 5), text(colors)),
            Span::styled(pad_left(&pct(row.week()), 7), text(colors)),
            Span::raw("   "),
            Span::styled(row.owner.word(), muted(colors)),
        ]);
    } else {
        spans.extend([
            Span::styled(pad(row.state.short_word(), 12), state),
            Span::styled(
                format!("5h {} ", pad_left(&pct(row.h5()), 4)),
                muted(colors),
            ),
            Span::styled(
                format!("wk {}", pad_left(&pct(row.week()), 4)),
                muted(colors),
            ),
        ]);
    }
    Line::from(fit_spans(spans, width))
}

/// The Providers view (STEP4-SPEC §7.3): the group row and the policy, the
/// warnings, the account rows by provider, the providers without
/// accounts, the consumers and the session routes, then the detail of the
/// selected row.
fn draw_providers(frame: &mut Frame, app: &App, area: Rect, compact: bool, colors: Palette) {
    use crate::providers::{AccountKind, ProviderGroup};
    let mut hits = Vec::new();
    if area.width == 0 || area.height == 0 {
        *app.provider_hits.borrow_mut() = hits;
        return;
    }
    let width = usize::from(area.width);
    let now = app.now();
    let Some(snapshot) = app.providers.as_ref() else {
        let text_lines = vec![
            Line::styled(
                if app.providers_loading {
                    " Reading providers…"
                } else {
                    " Providers not read yet · F5 reads them"
                },
                muted(colors),
            ),
            Line::raw(""),
            Line::styled(
                " Read only: the AGK relay over ssh, the quota feed, LLM Usage, agk-provider-sync, T3, Hermes, Ollama, Codex.",
                faint(colors),
            ),
        ];
        frame.render_widget(Paragraph::new(text_lines).wrap(Wrap { trim: false }), area);
        *app.provider_hits.borrow_mut() = hits;
        return;
    };
    let mut y = area.y;
    let bottom = area.bottom();
    // Group row. The policy shares the row only when every label and the
    // policy fit side by side; otherwise it takes its own line, so a label
    // is never cut under the policy text and no click range outlives it.
    let gap: usize = if compact { 2 } else { 3 };
    let labels: Vec<(ProviderGroup, String)> = ProviderGroup::ALL
        .into_iter()
        .map(|group| {
            let count = match group {
                ProviderGroup::All | ProviderGroup::Hermes | ProviderGroup::Other => None,
                group => Some(snapshot.count(group)),
            };
            let label = match count {
                Some(count) if !compact || group == app.providers_group => {
                    format!("{} {count}", group.label())
                }
                _ => group.label().to_owned(),
            };
            (group, label)
        })
        .collect();
    let policy = &snapshot.policy;
    let sign_in = policy.signed_in.as_ref().map_or_else(
        || "OLED sign-in ?".to_owned(),
        |(short, _)| format!("OLED {short}"),
    );
    let status = format!(
        "{sign_in} · {} · {}",
        policy.auto_words(),
        policy.sync_words()
    );
    let labels_width = labels
        .iter()
        .map(|(_, label)| label.chars().count())
        .sum::<usize>()
        + gap * labels.len().saturating_sub(1);
    let status_width = status.chars().count();
    // One space before the labels, one between, one after the policy.
    let shared_row = !compact && labels_width + status_width + 3 <= width;
    let mut spans = vec![Span::raw(" ")];
    let mut column = area.x + 1;
    for (group, label) in labels {
        let end = column + label.chars().count() as u16;
        if end > area.right() {
            break;
        }
        hits.push(crate::model::ProviderHit::Group {
            row: y,
            columns: column..end,
            group,
        });
        // The current group reads in text, the others muted, as in the
        // Library sections row: the accent stays for the signed-in key.
        let style = if group == app.providers_group {
            text(colors)
        } else {
            muted(colors)
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" ".repeat(gap)));
        column = end + gap as u16;
    }
    if shared_row {
        draw_split_row(
            frame,
            Rect::new(area.x, y, area.width, 1),
            spans,
            vec![Span::styled(status, muted(colors)), Span::raw(" ")],
            Style::default(),
        );
        y += 1;
    } else {
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
        if y < bottom {
            frame.render_widget(
                Paragraph::new(Line::styled(
                    format!(" {}", abbreviate_end(&status, width - 1)),
                    muted(colors),
                )),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
        }
    }
    // Warnings: every state has a visible text (§7).
    for banner in snapshot.banners() {
        if y >= bottom {
            break;
        }
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!(" {}", abbreviate_end(&banner, width.saturating_sub(1))),
                Style::default().fg(colors.warning),
            )),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    }
    // The detail of the selected row takes the last lines.
    let selected_row = app.current_provider_row();
    let detail_height: u16 = if area.height >= 14 && selected_row.is_some() {
        4
    } else {
        0
    };
    let list_bottom = bottom.saturating_sub(detail_height);
    if !compact && width >= 100 && y < list_bottom {
        let header = format!(
            "   {}{}{}{}   {}{}{}",
            pad("ACCOUNT", 29),
            pad("STATE", 20),
            pad_left("5H", 5),
            pad_left("WEEK", 7),
            pad("OWNER", 18),
            pad("USED BY", 25),
            "SOURCE"
        );
        frame.render_widget(
            Paragraph::new(Line::styled(abbreviate_end(&header, width), faint(colors))),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    }
    // The scrolling list: section headers, rows, the rest.
    let rows = app.filtered_provider_rows().collect::<Vec<_>>();
    let mut lines: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    let mut kind = None;
    for (index, row) in rows.iter().enumerate() {
        if kind != Some(row.kind) {
            kind = Some(row.kind);
            let header = match row.kind {
                AccountKind::Claude => {
                    let cap = policy.relay_threshold.map_or_else(
                        || "relay ?".into(),
                        |threshold| format!("relay cap {threshold:.0}% per role (AGK)"),
                    );
                    let tunnel = match snapshot.tunnel_up {
                        Some(true) => " · tunnel ok",
                        Some(false) => " · tunnel down",
                        None => "",
                    };
                    let age = snapshot
                        .relay_at
                        .map(|at| format!(" · relay {}", crate::providers::short_age(now - at)))
                        .unwrap_or_default();
                    format!("Claude Code · {cap}{tunnel}{age}")
                }
                AccountKind::Codex => "Codex".into(),
                AccountKind::Local => match snapshot.ollama_up {
                    Some(true) => "Local · Ollama 127.0.0.1:11434 up".into(),
                    Some(false) => "Local · Ollama down".into(),
                    None => "Local".into(),
                },
            };
            lines.push((
                Line::styled(
                    format!(" {}", abbreviate_end(&header, width.saturating_sub(1))),
                    muted(colors),
                ),
                None,
            ));
        }
        lines.push((
            provider_row_line(row, index == app.selected, width, now, colors),
            Some(index),
        ));
    }
    let group = app.providers_group;
    if matches!(
        group,
        ProviderGroup::All | ProviderGroup::Hermes | ProviderGroup::Other
    ) {
        let shown = snapshot
            .lines
            .iter()
            .filter(|line| group == ProviderGroup::All || line.group == group)
            .collect::<Vec<_>>();
        if compact || group != ProviderGroup::All {
            for line in shown {
                lines.push((
                    Line::from(fit_spans(
                        vec![
                            Span::styled(format!(" {}  ", line.name), muted(colors)),
                            Span::styled(line.word.clone(), faint(colors)),
                        ],
                        width,
                    )),
                    None,
                ));
            }
        } else {
            let mut spans = Vec::new();
            for line in shown {
                spans.push(Span::styled(format!(" {}  ", line.name), muted(colors)));
                spans.push(Span::styled(format!("{}    ", line.word), faint(colors)));
            }
            lines.push((Line::from(fit_spans(spans, width)), None));
        }
    }
    if group == ProviderGroup::All && app.query.is_empty() {
        if !snapshot.consumers.is_empty() {
            lines.push((Line::raw(""), None));
            lines.push((
                Line::styled(
                    format!(
                        " {}",
                        abbreviate_end("Consumers (not AGK sessions)", width.saturating_sub(1))
                    ),
                    muted(colors),
                ),
                None,
            ));
            for consumer in &snapshot.consumers {
                let mut spans = vec![
                    Span::styled(format!("   {} → ", consumer.label), text(colors)),
                    Span::styled(consumer.route.clone(), muted(colors)),
                ];
                if let Some(warn) = &consumer.warn {
                    spans.push(Span::styled(
                        format!("  {warn}"),
                        Style::default().fg(colors.warning),
                    ));
                }
                lines.push((Line::from(fit_spans(spans, width)), None));
            }
        }
        let mut routes = app
            .snapshot
            .runtimes
            .iter()
            .filter(|runtime| runtime.live)
            .filter_map(|runtime| {
                snapshot
                    .routes
                    .get(&runtime.name)
                    .map(|route| (runtime.display_name().to_owned(), route.cell()))
            })
            .collect::<Vec<_>>();
        routes.sort();
        if !routes.is_empty() {
            lines.push((Line::raw(""), None));
            lines.push((
                // Narrow, the legend of the `*` comes first: it is what
                // the cc9* marker most needs at that size.
                Line::styled(
                    format!(
                        " {}",
                        abbreviate_end(
                            if compact || width < 72 {
                                "Sessions · * follows the OLED sign-in"
                            } else {
                                "Sessions · system · provider · account (* follows the OLED sign-in)"
                            },
                            width.saturating_sub(1),
                        )
                    ),
                    muted(colors),
                ),
                None,
            ));
            for (name, cell) in routes {
                let name_width = if compact { 14 } else { 28 };
                lines.push((
                    Line::from(fit_spans(
                        vec![
                            Span::styled(format!("   {}", pad(&name, name_width)), text(colors)),
                            Span::styled(cell, muted(colors)),
                        ],
                        width,
                    )),
                    None,
                ));
            }
        }
    }
    if rows.is_empty() && lines.is_empty() {
        lines.push((
            Line::styled(
                format!(
                    " {}",
                    abbreviate_end(
                        "No account in this group · Tab changes group",
                        width.saturating_sub(1)
                    )
                ),
                muted(colors),
            ),
            None,
        ));
    }
    // Keep the selected row on screen.
    let room = usize::from(list_bottom.saturating_sub(y));
    let selected_line = lines
        .iter()
        .position(|(_, index)| *index == Some(app.selected))
        .unwrap_or(0);
    let mut first = selected_line.saturating_sub(room.saturating_sub(1));
    // On the last account the list scrolls on to its end, so the lines
    // below the accounts (Hermes and the others, the consumers and the
    // Sessions routes) are reachable however short the terminal is.
    if lines.iter().rposition(|(_, index)| index.is_some()) == Some(selected_line) {
        first = first
            .max(lines.len().saturating_sub(room))
            .min(selected_line);
    }
    for (line, index) in lines.into_iter().skip(first).take(room) {
        frame.render_widget(Paragraph::new(line), Rect::new(area.x, y, area.width, 1));
        if let Some(index) = index {
            hits.push(crate::model::ProviderHit::Account { row: y, index });
        }
        y += 1;
    }
    // Detail of the selected row.
    if let Some(row) = selected_row
        && detail_height > 0
    {
        let top = list_bottom;
        frame.render_widget(
            Paragraph::new(Line::styled(
                "─".repeat(width),
                Style::default().fg(colors.hairline),
            )),
            Rect::new(area.x, top, area.width, 1),
        );
        let mut first_line = format!("{} · {}", row.short, row.owner.word());
        if !row.masked.is_empty() {
            first_line = format!("{} · {} · {}", row.short, row.masked, row.owner.word());
        }
        if row.signed_in {
            first_line.push_str(" · OLED sign-in");
        }
        if !row.used_by.is_empty() {
            first_line.push_str(&format!(" · used by {}", row.used_by.join(", ")));
        }
        let mut numbers = Vec::new();
        if let Some(reading) = row.primary() {
            let reset = |at: Option<f64>| {
                at.map(|at| format!(" resets {}", crate::providers::clock(at, now)))
                    .unwrap_or_default()
            };
            numbers.push(format!(
                "5h {}{} · week {}{} ({})",
                crate::providers::pct(reading.h5),
                reset(reading.reset_5h),
                crate::providers::pct(reading.week),
                reset(reading.reset_week),
                reading.source.label()
            ));
        }
        if let Some(other) = row.disagreement() {
            numbers.push(format!(
                "{} {} · {} (differs)",
                other.source.label(),
                crate::providers::pct(other.h5),
                crate::providers::pct(other.week)
            ));
        }
        match row.token_ok {
            Some(true) => numbers.push("token ok".into()),
            Some(false) => numbers.push("token expired: c reconnects".into()),
            None => {}
        }
        let third = if row.kind == AccountKind::Claude {
            if row.in_rollover {
                "in the OLED pool (LLM Usage rollover)".to_owned()
            } else if row.llm_usage_id.is_some() {
                "in OLED LLM Usage, not in its rollover".to_owned()
            } else {
                "not in OLED LLM Usage".to_owned()
            }
        } else {
            String::new()
        };
        let detail = [
            (first_line, text(colors)),
            (numbers.join(" · "), muted(colors)),
            (third, faint(colors)),
        ];
        for (offset, (line, style)) in detail.into_iter().enumerate() {
            let line_y = top + 1 + offset as u16;
            if line_y >= bottom {
                break;
            }
            frame.render_widget(
                Paragraph::new(Line::styled(
                    format!(" {}", abbreviate_end(&line, width.saturating_sub(1))),
                    style,
                )),
                Rect::new(area.x, line_y, area.width, 1),
            );
        }
    }
    *app.provider_hits.borrow_mut() = hits;
}

// --------------------------------------------------------------- library

/// Body row 0 of the Library: the five sections with their counts.
/// Item counts of the five Library sections, `None` until the first read.
pub fn library_counts(app: &App) -> Option<[usize; 5]> {
    app.library.as_ref().map(|library| {
        [
            library.agents.len(),
            library.os_packages.len(),
            library.mcp_servers.len(),
            library.skills.len(),
            library.rules.len(),
        ]
    })
}

fn draw_sections(frame: &mut Frame, app: &App, rect: Rect, colors: Palette) {
    if rect.height == 0 {
        return;
    }
    let compact = rect.width < 72;
    let counts = library_counts(app);
    let hits = layout::section_hits(rect.width, compact, counts);
    let label = |section: View, index: usize| match counts {
        Some(counts) => format!("{} {}", section.label(), counts[index]),
        None => format!("{} ·", section.label()),
    };
    let mut spans = Vec::new();
    if hits.is_empty() {
        // Too narrow for every name: only the current section.
        let index = View::LIBRARY
            .iter()
            .position(|section| *section == app.view)
            .unwrap_or(0);
        spans.push(Span::styled(" ‹ ", faint(colors)));
        spans.push(Span::styled(label(app.view, index), text(colors)));
        spans.push(Span::styled(" ›", faint(colors)));
    } else {
        let mut column = 0u16;
        for (range, section) in hits {
            let index = View::LIBRARY
                .iter()
                .position(|candidate| *candidate == section)
                .unwrap_or(0);
            spans.push(Span::raw(" ".repeat(usize::from(range.start - column))));
            let style = if section == app.view {
                text(colors)
            } else {
                muted(colors)
            };
            let name = section.label().to_owned();
            spans.push(Span::styled(name, style));
            let count = label(section, index)[section.label().len()..].to_owned();
            spans.push(Span::styled(
                count,
                if counts.is_none() {
                    faint(colors)
                } else {
                    style
                },
            ));
            column = range.end;
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), rect);
}

fn project_stack(object: &ControlObject) -> Vec<&str> {
    object.metadata["stack"]
        .as_array()
        .map(|stack| stack.iter().filter_map(|item| item.as_str()).collect())
        .unwrap_or_default()
}

/// Names of the live sessions working in a project.
fn project_sessions<'a>(object: &ControlObject, runtimes: &'a [RuntimeRecord]) -> Vec<&'a str> {
    runtimes
        .iter()
        .filter(|runtime| runtime.live)
        .filter(|runtime| {
            runtime
                .project
                .as_deref()
                .is_some_and(|project| project == object.slug || project == object.id)
        })
        .map(|runtime| runtime.name.as_str())
        .collect()
}

/// The one-line description of a project in the list.
fn project_summary(object: &ControlObject, runtimes: &[RuntimeRecord]) -> String {
    let live = project_sessions(object, runtimes).len();
    let mut parts = Vec::new();
    if object.status == DETECTED_STATUS {
        let stack = project_stack(object).join("/");
        if !stack.is_empty() {
            parts.push(stack);
        }
        if let Some(branch) = object.metadata["branch"].as_str() {
            parts.push(branch.to_owned());
        }
    } else {
        parts.push(object.slug.clone());
        parts.push(object.status.clone());
    }
    if live > 0 {
        parts.push(format!("{live} live"));
    }
    parts.join(" · ")
}

fn draw_agents(frame: &mut Frame, app: &App, area: Rect, size: Density, colors: Palette) {
    let (list_area, detail_area) = panes(app, area, size);
    if let Some(context) = &app.agent_conversations {
        if list_area.width > 0 {
            let items = app
                .filtered_agent_conversations()
                .map(|runtime| {
                    ListItem::new(vec![
                        Line::from(vec![
                            Span::styled(
                                if runtime.live { " ● " } else { " ↻ " },
                                Style::default().fg(if runtime.live {
                                    colors.success
                                } else {
                                    colors.info
                                }),
                            ),
                            Span::styled(runtime.name.clone(), Style::default().fg(colors.text)),
                        ]),
                        Line::styled(
                            format!("   {} · {}", runtime.kind, runtime.status),
                            Style::default().fg(colors.text_muted),
                        ),
                    ])
                })
                .collect::<Vec<_>>();
            draw_list(frame, app, list_area, items, colors);
        }
        if detail_area.width > 0 {
            let text = app.current_agent_conversation().map_or_else(
                || {
                    Text::from(vec![
                        field("Agent", &context.agent_name, colors),
                        field("Profile", &context.agent_id, colors),
                        Line::raw(""),
                        Line::styled(
                            "No conversation yet.",
                            Style::default().fg(colors.text),
                        ),
                        Line::styled(
                            "n creates a dedicated conversation · Esc returns",
                            Style::default().fg(colors.text_muted),
                        ),
                    ])
                },
                |runtime| {
                    Text::from(vec![
                        item_title(&runtime.name, "conversation", colors),
                        Line::raw(""),
                        field("Agent", &context.agent_name, colors),
                        field("Status", &runtime.status, colors),
                        field(
                            "Hermes",
                            runtime.native_session.as_deref().unwrap_or("pending"),
                            colors,
                        ),
                        field(
                            "Profile",
                            runtime.hermes_profile.as_deref().unwrap_or("default"),
                            colors,
                        ),
                        Line::raw(""),
                        Line::styled(
                            "Enter opens or resumes · n creates · x closes live runtime · Esc returns",
                            Style::default().fg(colors.text_muted),
                        ),
                    ])
                },
            );
            detail(frame, detail_area, text, app, colors);
        }
        return;
    }
    if list_area.width > 0 {
        let items = app
            .filtered_agents()
            .map(|agent| {
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            if agent.live { " ● " } else { " ○ " },
                            Style::default().fg(if agent.live {
                                colors.success
                            } else {
                                colors.text_muted
                            }),
                        ),
                        Span::styled(agent.name.clone(), Style::default().fg(colors.text)),
                    ]),
                    Line::styled(
                        format!("   {} · {}", agent.runtime, agent.status),
                        Style::default().fg(colors.text_muted),
                    ),
                ])
            })
            .collect();
        draw_list(frame, app, list_area, items, colors);
    }
    if detail_area.width > 0 {
        let text = app.current_agent().map_or_else(
            || Text::from("No bundled or user agents were discovered."),
            |agent| {
                Text::from(vec![
                    item_title(&agent.name, "agent", colors),
                    Line::raw(""),
                    field("Version", &agent.version, colors),
                    field("Status", &agent.status, colors),
                    field("Runtime", &agent.runtime, colors),
                    field(
                        "Profile",
                        agent.profile.as_deref().unwrap_or("default"),
                        colors,
                    ),
                    field("OS", &join(&agent.os), colors),
                    field(
                        "Session",
                        if agent.runtime_name.is_empty() {
                            "—"
                        } else {
                            &agent.runtime_name
                        },
                        colors,
                    ),
                    field("Scope", &join(&agent.scope), colors),
                    Line::raw(""),
                    Line::styled(agent.description.clone(), Style::default().fg(colors.text)),
                    Line::raw(""),
                    Line::styled(
                        "Enter lists this agent's synced conversations.",
                        Style::default().fg(colors.text_muted),
                    ),
                ])
            },
        );
        detail(frame, detail_area, text, app, colors);
    }
}

fn draw_os(frame: &mut Frame, app: &App, area: Rect, size: Density, colors: Palette) {
    let (list_area, detail_area) = panes(app, area, size);
    if let Some(context) = &app.os_conversations {
        if list_area.width > 0 {
            let items = app
                .filtered_os_conversations()
                .map(|runtime| {
                    ListItem::new(vec![
                        Line::from(vec![
                            Span::styled(
                                if runtime.live { " ● " } else { " ○ " },
                                Style::default().fg(if runtime.live {
                                    colors.success
                                } else {
                                    colors.warning
                                }),
                            ),
                            Span::styled(runtime.name.clone(), Style::default().fg(colors.text)),
                        ]),
                        Line::styled(
                            format!("   {} · {}", runtime.kind, runtime.status),
                            Style::default().fg(colors.text_muted),
                        ),
                    ])
                })
                .collect::<Vec<_>>();
            draw_list(frame, app, list_area, items, colors);
        }
        if detail_area.width > 0 {
            let package_name = app
                .os_context_package()
                .map(|package| package.name.as_str())
                .unwrap_or(context.reference.as_str());
            let text = app.current_os_conversation().map_or_else(
                || {
                    Text::from(vec![
                        field("OS", package_name, colors),
                        field("Agent", &context.agent_id, colors),
                        Line::raw(""),
                        Line::styled("No conversation yet.", Style::default().fg(colors.text)),
                        Line::styled(
                            "n creates a new dedicated conversation · Esc returns to OS registry",
                            Style::default().fg(colors.text_muted),
                        ),
                    ])
                },
                |runtime| {
                    Text::from(vec![
                        item_title(&runtime.name, "conversation", colors),
                        Line::raw(""),
                        field("OS", package_name, colors),
                        field("Agent", &context.agent_id, colors),
                        field("Status", &runtime.status, colors),
                        field("Runtime", &runtime.kind, colors),
                        Line::raw(""),
                        Line::styled(
                            "Enter opens · n creates · x closes live runtime · Esc returns",
                            Style::default().fg(colors.text_muted),
                        ),
                    ])
                },
            );
            detail(frame, detail_area, text, app, colors);
        }
        return;
    }
    if list_area.width > 0 {
        let items = app
            .filtered_os()
            .map(|package| {
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            if package.available { " ● " } else { " ○ " },
                            Style::default().fg(if package.available {
                                colors.success
                            } else {
                                colors.warning
                            }),
                        ),
                        Span::styled(package.name.clone(), Style::default().fg(colors.text)),
                    ]),
                    Line::styled(
                        format!(
                            "   {} · {} assignments",
                            package.version,
                            package.assignments.len()
                        ),
                        Style::default().fg(colors.text_muted),
                    ),
                ])
            })
            .collect();
        draw_list(frame, app, list_area, items, colors);
    }
    if detail_area.width > 0 {
        let owner = app.current_os_agent();
        let owner_name = owner.map(|agent| agent.name.as_str()).unwrap_or("—");
        let owner_profile = owner
            .and_then(|agent| agent.profile.as_deref())
            .unwrap_or("default");
        let owner_session = owner
            .map(|agent| agent.runtime_name.as_str())
            .unwrap_or("—");
        let text = app.current_os().map_or_else(
            || Text::from(vec![
                Line::raw("No Operative System package is installed yet."),
                Line::raw(""),
                Line::styled(
                    "Master OS Builder is available under Agents to build the first validated OS.",
                    Style::default().fg(colors.info),
                ),
                Line::raw("OS packages remain versioned objects; the builder itself is an agent."),
            ]),
            |package| {
                Text::from(vec![
                    item_title(&package.name, "operative system", colors),
                    Line::raw(""),
                    field("Version", &package.version, colors),
                    field("ID", &package.id, colors),
                    field("Assigned", &join(&package.assignments), colors),
                    field("Scope", &join(&package.scope), colors),
                    field("Agents", &join(&package.agents), colors),
                    field("Owner", owner_name, colors),
                    field("Profile", owner_profile, colors),
                    field("Session", owner_session, colors),
                    field("Skills", &join(&package.skills), colors),
                    field("Workflows", &join(&package.workflows), colors),
                    Line::raw(""),
                    Line::styled(
                        package.description.clone(),
                        Style::default().fg(colors.text),
                    ),
                    Line::raw(""),
                    Line::styled(
                        "Enter lists this OS conversations (open / new / delete).",
                        Style::default().fg(colors.text_muted),
                    ),
                ])
            },
        );
        detail(frame, detail_area, text, app, colors);
    }
}

/// One-letter source codes of the MCP list.
fn mcp_letter(source: &str) -> &'static str {
    match source {
        "Claude" => "C",
        "Codex" => "X",
        "Hermes" => "H",
        "OpenCode" => "O",
        "Composio" => "M",
        _ => "?",
    }
}

fn state_style(kind: StateKind, colors: Palette) -> Style {
    match kind {
        StateKind::Failed => Style::default().fg(colors.error),
        _ => muted(colors),
    }
}

/// The glyph of a MCP row: ● ok only for a logged connection, ✕ err for a
/// failure, ✕ warn for a needed sign-in, ⊘ for disabled, ○ otherwise.
fn mcp_glyph(state: McpState, colors: Palette) -> (&'static str, Style) {
    match state {
        McpState::Connected => ("●", Style::default().fg(colors.success)),
        McpState::Failed | McpState::SetupRequired => ("✕", Style::default().fg(colors.error)),
        McpState::NeedsAuth => ("✕", Style::default().fg(colors.warning)),
        McpState::Disabled => ("⊘", muted(colors)),
        McpState::SignedIn | McpState::NotChecked => ("○", muted(colors)),
    }
}

fn draw_mcp(frame: &mut Frame, app: &App, area: Rect, size: Density, colors: Palette) {
    let (list_area, detail_area) = panes(app, area, size);
    if list_area.width > 0 {
        // Spec 4.8: the letters column goes below 52 terminal columns; the
        // 120-column list (49 wide) still fits the 41-cell row.
        let letters_shown = area.width >= 52 && list_area.width >= 42;
        let now = app.now();
        let items = app
            .filtered_mcp()
            .map(|record| {
                let state = mcp_state(record, now);
                let (kind, word) = mcp_display(record, now);
                let (glyph, glyph_style) = mcp_glyph(state, colors);
                let mut spans = vec![
                    Span::raw(" "),
                    Span::styled(glyph, glyph_style),
                    Span::raw(" "),
                    Span::styled(
                        format!("{:<18}", abbreviate_end(&record.name, 18)),
                        text(colors),
                    ),
                ];
                if letters_shown {
                    let letters = record
                        .sources
                        .iter()
                        .map(|source| mcp_letter(source))
                        .collect::<Vec<_>>()
                        .join(" ");
                    spans.push(Span::styled(format!(" {letters:<7}"), faint(colors)));
                }
                let word_style = match state {
                    McpState::NotChecked => faint(colors),
                    McpState::NeedsAuth => Style::default().fg(colors.warning),
                    McpState::Connected => muted(colors),
                    _ => state_style(kind, colors),
                };
                spans.push(Span::styled(format!(" {word}"), word_style));
                ListItem::new(Line::from(spans))
            })
            .collect::<Vec<_>>();
        let total = items.len();
        draw_list(frame, app, list_area, items, colors);
        if let Some(footer) = list_footer(app, list_area) {
            let rows = usize::from(list_rows(app, list_area).height);
            let more = total.saturating_sub(app.list_offset.get() + rows);
            let left = if more > 0 {
                format!(" {more} more")
            } else {
                String::new()
            };
            // The legend explains the letters column, so it goes with it.
            // It gives way to the count, never the other way round: the
            // short form first, then nothing.
            let room = usize::from(footer.width).saturating_sub(left.chars().count() + 2);
            let legend = if !letters_shown {
                ""
            } else {
                ["C Claude · X Codex · H Hermes · O OpenCode", "C·X·H·O"]
                    .into_iter()
                    .find(|legend| more == 0 || legend.chars().count() <= room)
                    .unwrap_or("")
            };
            if more > 0 || legend.is_empty() {
                draw_footer_row(frame, footer, left, format!("{legend} "), colors);
            } else {
                draw_footer_row(frame, footer, format!(" {legend}"), String::new(), colors);
            }
        }
    }
    if detail_area.width > 0 {
        let text = app.current_mcp().map_or_else(
            || {
                Text::from(if app.library.is_none() {
                    "Reading the library…"
                } else {
                    "No MCP servers are configured."
                })
            },
            |record| {
                let (_, _, word) = mcp_display_full(record, app.now());
                let mut lines = vec![
                    item_title(
                        &record.name,
                        &format!("MCP server · {}", record.transport),
                        colors,
                    ),
                    Line::raw(""),
                    field("Status", &word, colors),
                    field("Used by", &record.sources.join(" · "), colors),
                ];
                for (index, config) in record.configs.iter().enumerate() {
                    lines.push(field(
                        if index == 0 { "Config" } else { "" },
                        &format!("{} → {}", config.file, config.key),
                        colors,
                    ));
                }
                lines.extend([
                    field("Command", "‹redacted›", colors),
                    Line::raw(""),
                    Line::styled(
                        "AGK does not probe servers. Status is the last connection Claude Code \
                         logged on this Mac. Codex and Hermes report nothing yet, so a server \
                         only they use reads \"not checked\".",
                        muted(colors),
                    ),
                ]);
                if record.name == "Composio" {
                    lines.extend([Line::raw(""), heading("Composio toolkits", colors)]);
                    if record.toolkits.is_empty() {
                        lines.push(Line::styled(
                            "No connected toolkit cached yet.",
                            Style::default().fg(colors.text_muted),
                        ));
                    } else {
                        lines.extend(record.toolkits.iter().map(|toolkit| {
                            Line::from(vec![
                                Span::styled(
                                    " ○ ",
                                    Style::default().fg(status_color(&toolkit.status, colors)),
                                ),
                                Span::styled(
                                    format!("{:<18}", toolkit.name),
                                    Style::default().fg(colors.text),
                                ),
                                Span::styled(
                                    format!(
                                        "{} · {} connection(s)",
                                        toolkit.status, toolkit.connections
                                    ),
                                    Style::default().fg(colors.text_muted),
                                ),
                            ])
                        }));
                    }
                    lines.extend([
                        Line::raw(""),
                        field("Login", "agk composio login", colors),
                        field("Connect", "agk composio connect <toolkit>", colors),
                        field("Connections", "agk composio list", colors),
                        field("Tools", "agk composio list <toolkit>", colors),
                        field("Discover", "composio search <task>", colors),
                    ]);
                }
                Text::from(lines)
            },
        );
        detail(frame, detail_area, text, app, colors);
    }
}

fn draw_skills(frame: &mut Frame, app: &App, area: Rect, size: Density, colors: Palette) {
    let (list_area, detail_area) = panes(app, area, size);
    if list_area.width > 0 {
        let letters_shown = list_area.width >= 36;
        let items = app
            .filtered_skills()
            .map(|record| {
                let mut spans = vec![
                    Span::styled(" · ", muted(colors)),
                    Span::styled(
                        format!("{:<24}", abbreviate_end(&record.name, 24)),
                        text(colors),
                    ),
                ];
                if letters_shown {
                    let letters = record
                        .sources
                        .iter()
                        .map(|source| source.letter.to_string())
                        .collect::<Vec<_>>()
                        .join(" ");
                    spans.push(Span::styled(format!(" {letters:<8}"), faint(colors)));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();
        draw_list(frame, app, list_area, items, colors);
        if let Some(footer) = list_footer(app, list_area) {
            draw_footer_row(
                frame,
                footer,
                " C Claude · X Codex · H Hermes · S shared".to_owned(),
                String::new(),
                colors,
            );
        }
    }
    if detail_area.width > 0 {
        let text = app.current_skill().map_or_else(
            || {
                Text::from(if app.library.is_none() {
                    "Reading the library…"
                } else {
                    "No Hermes, Claude, or Codex skills were discovered."
                })
            },
            |record| {
                let sources = record
                    .sources
                    .iter()
                    .map(|source| source.source.clone())
                    .collect::<Vec<_>>()
                    .join(" · ");
                let mut lines = vec![
                    item_title(&record.name, "skill", colors),
                    Line::raw(""),
                    field("Sources", &sources, colors),
                ];
                for (index, source) in record.sources.iter().enumerate() {
                    lines.push(field(
                        if index == 0 { "Paths" } else { "" },
                        &home_relative(&source.path),
                        colors,
                    ));
                }
                lines.push(Line::raw(""));
                match &record.description {
                    Some(description) => lines.push(field("About", description, colors)),
                    None => lines.push(Line::from(vec![
                        Span::styled(format!("{:<14}", "About"), muted(colors)),
                        Span::styled("No description in the frontmatter", muted(colors)),
                    ])),
                }
                Text::from(lines)
            },
        );
        detail(frame, detail_area, text, app, colors);
    }
}

// --------------------------------------------------------------- archive

fn local_date_time(seconds: f64) -> String {
    chrono::DateTime::from_timestamp(seconds as i64, 0).map_or_else(
        || "—".to_owned(),
        |time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        },
    )
}

fn archive_item(
    app: &App,
    runtime: &RuntimeRecord,
    width: u16,
    colors: Palette,
) -> ListItem<'static> {
    let width = usize::from(width);
    let age = age(
        app.now(),
        runtime.archived_at.unwrap_or(runtime.last_activity),
    );
    let room = width.saturating_sub(3 + age.chars().count() + 2);
    let name = abbreviate_end(runtime.display_name(), room);
    let gap = width.saturating_sub(3 + name.chars().count() + age.chars().count() + 1);
    let first = Line::from(vec![
        Span::raw(" "),
        Span::styled("⊘", muted(colors)),
        Span::raw(" "),
        Span::styled(name.clone(), text(colors)),
        Span::raw(" ".repeat(gap)),
        Span::styled(age.clone(), faint(colors)),
        Span::raw(" "),
    ]);
    let action = if runtime.native_session.is_some() {
        "⏎ resumes"
    } else {
        "⏎ reopens"
    };
    let facts = format!(
        "{}  {}{action}",
        identity::padded_tag(runtime),
        row_lead(runtime)
    );
    if app.preferences.row_lines == crate::theme::RowLines::One {
        let facts_room = room.saturating_sub(name.chars().count() + 2);
        let facts = abbreviate_end(&facts, facts_room);
        let used = 3 + name.chars().count() + 2 + facts.chars().count();
        let gap = width.saturating_sub(used + age.chars().count() + 1);
        return ListItem::new(Line::from(vec![
            Span::raw(" "),
            Span::styled("⊘", muted(colors)),
            Span::raw(" "),
            Span::styled(name, text(colors)),
            Span::styled(format!("  {facts}"), muted(colors)),
            Span::raw(" ".repeat(gap)),
            Span::styled(age, faint(colors)),
            Span::raw(" "),
        ]));
    }
    let second = abbreviate_end(&format!("   {facts}"), width.saturating_sub(1));
    ListItem::new(vec![
        first,
        Line::styled(format!("{second:<width$}"), muted(colors)),
    ])
}

fn draw_archive(frame: &mut Frame, app: &App, frame_layout: &FrameLayout, colors: Palette) {
    let list = frame_layout.list;
    if list.width > 0 && list.height > 0 {
        // The registry's count when unfiltered; the matches while filtering.
        let count = match &app.archived {
            None => None,
            Some(rows) if app.query.is_empty() => Some(app.snapshot.archived_count.max(rows.len())),
            Some(_) => Some(app.filtered_archived().count()),
        };
        let title = match count {
            None => " Archive · reading…".to_owned(),
            Some(1) => " Archive · 1 session".to_owned(),
            Some(count) => format!(" Archive · {count} sessions"),
        };
        frame.render_widget(
            Paragraph::new(Line::styled(title, muted(colors))),
            Rect::new(list.x, list.y, list.width, 1),
        );
        let records = app.filtered_archived().collect::<Vec<_>>();
        draw_filter_row(frame, app, list, records.len(), colors);
        let rows = list_rows(app, list);
        if app.archived.is_none() {
            // Still reading: the list stays empty.
        } else if records.is_empty() && app.query.is_empty() {
            frame.render_widget(
                Paragraph::new(Line::styled(" No archived sessions", muted(colors))),
                rows,
            );
        } else {
            let items = records
                .iter()
                .map(|runtime| archive_item(app, runtime, list.width, colors))
                .collect();
            selectable(frame, &app.list_offset, rows, items, app.selected, colors);
        }
        if app.focus == Focus::Detail {
            dim_unfocused(frame.buffer_mut(), list, colors);
        }
    }
    let area = frame_layout.detail;
    if area.width == 0 {
        return;
    }
    let text = app.current_archived().map_or_else(
        || Text::from(Line::styled("No archived session selected", muted(colors))),
        |runtime| {
            Text::from(vec![
                item_title(runtime.display_name(), "archived session", colors),
                Line::raw(""),
                field("Session id", &runtime.rmux_session, colors),
                field("Registry id", &runtime.id, colors),
                field("Provider", &identity::provider_label(runtime), colors),
                field(
                    "Source",
                    &identity::source_word(runtime).unwrap_or_else(|| "AGK".into()),
                    colors,
                ),
                field("Folder", &home_relative(&runtime.cwd), colors),
                field("Project", runtime.project.as_deref().unwrap_or("—"), colors),
                field("Created", &local_date_time(runtime.created_at), colors),
                field(
                    "Archived",
                    &runtime
                        .archived_at
                        .map_or_else(|| "—".to_owned(), local_date_time),
                    colors,
                ),
                field(
                    "Conversation",
                    if runtime.native_session.is_some() {
                        "resumable"
                    } else {
                        "starts fresh"
                    },
                    colors,
                ),
                Line::raw(""),
                Line::styled(
                    "⏎ starts it again in a new RMUX session; history stays with the provider.",
                    muted(colors),
                ),
            ])
        },
    );
    detail(frame, area, text, app, colors);
}

fn draw_rules(frame: &mut Frame, app: &App, area: Rect, size: Density, colors: Palette) {
    let (list_area, detail_area) = panes(app, area, size);
    if list_area.width > 0 {
        let items = app
            .filtered_rules()
            .map(|rule| {
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            if rule.enabled { " ● " } else { " ○ " },
                            Style::default().fg(if rule.enabled {
                                colors.success
                            } else {
                                colors.text_muted
                            }),
                        ),
                        Span::styled(rule.title.clone(), Style::default().fg(colors.text)),
                    ]),
                    Line::styled(
                        format!("   {}", rule.id),
                        Style::default().fg(colors.text_muted),
                    ),
                ])
            })
            .collect();
        draw_list(frame, app, list_area, items, colors);
    }
    if detail_area.width > 0 {
        let text = app.current_rule().map_or_else(
            || Text::from("No global rules are installed."),
            |rule| {
                let applies = if rule.providers.iter().any(|provider| provider == "*") {
                    "All providers".into()
                } else {
                    rule.providers.join(" · ")
                };
                Text::from(vec![
                    item_title(&rule.title, "rule", colors),
                    Line::raw(""),
                    field("ID", &rule.id, colors),
                    field("Enabled", if rule.enabled { "yes" } else { "no" }, colors),
                    field("Scope", &applies, colors),
                    Line::raw(""),
                    heading("Content", colors),
                    Line::raw(""),
                    Line::styled(rule.content.clone(), Style::default().fg(colors.text)),
                    Line::raw(""),
                    Line::styled(
                        "Installed rules are projected into Hermes, Claude Code, Codex, OpenCode and OpenRouter sessions.",
                        Style::default().fg(colors.text_muted),
                    ),
                ])
            },
        );
        detail(frame, detail_area, text, app, colors);
    }
}

// -------------------------------------------------------------- settings

pub fn key_sheet_lines(colors: Palette, width: Option<u16>) -> Vec<Line<'static>> {
    const KEY_COLUMN: usize = 16;
    let mut lines = Vec::new();
    let mut section = "";
    for (name, binding) in keymap::sheet() {
        if name != section {
            if !section.is_empty() {
                lines.push(Line::raw(""));
            }
            lines.push(heading(name, colors));
            section = name;
        }
        let room = width.map(|width| usize::from(width).saturating_sub(KEY_COLUMN));
        let sentence = match room {
            Some(room) if room >= 12 => wrap_words(binding.sheet, room),
            _ => vec![binding.sheet.to_owned()],
        };
        for (index, part) in sentence.into_iter().enumerate() {
            let key = if index == 0 {
                format!("  {:<14}", binding.keys)
            } else {
                " ".repeat(KEY_COLUMN)
            };
            lines.push(Line::from(vec![
                Span::styled(key, text(colors)),
                Span::styled(part, muted(colors)),
            ]));
        }
    }
    lines
}

// -------------------------------------------------------------- overlays

/// One row of an overlay list. Group labels have no item index and cannot be
/// selected.
struct OverlayRow {
    item: Option<usize>,
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
}

struct OverlayContent {
    /// Preferred outer width.
    width: u16,
    head: Vec<Line<'static>>,
    rows: Vec<OverlayRow>,
    /// Selected item index.
    selected: Option<usize>,
    /// First row shown when the rows do not fit (the key sheet scroll).
    scroll: Option<usize>,
    tail: Vec<Line<'static>>,
    /// The selection fill keeps muted text (the launcher while another
    /// field has the focus).
    selection_muted: bool,
    /// Anchored at the top of the body instead of centred: the palette,
    /// whose height changes as the user types, keeps its input still.
    top_aligned: bool,
}

/// The readiness word of an agent (§3.5), shortened on a compact
/// terminal.
pub fn launcher_readiness(
    app: &App,
    kind: SessionKind,
    last_used: bool,
    compact: bool,
    colors: Palette,
) -> Span<'static> {
    let provider = app
        .snapshot
        .providers
        .iter()
        .find(|provider| provider.id == kind.pref_key());
    match provider {
        Some(provider) if !provider.installed => Span::styled("not installed", faint(colors)),
        Some(provider) if !provider.configured => {
            Span::styled("setup required", Style::default().fg(colors.warning))
        }
        None if !matches!(kind, SessionKind::Shell) => Span::raw(""),
        _ => {
            let word = match (kind, last_used, compact) {
                (SessionKind::Shell, _, _) => "login shell",
                (SessionKind::Unlock, _, false) => "local Qwen · no cloud",
                (SessionKind::Unlock, _, true) => "local · no cloud",
                (_, true, false) => "ready · last used",
                (_, true, true) => "ready · last",
                _ => "ready",
            };
            Span::styled(word, muted(colors))
        }
    }
}

/// A line with `right` aligned to `width`, the left cut first.
fn split_line(left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let right_width = spans_width(&right);
    let (left, right) = if right_width + 2 > width.saturating_sub(spans_width(&left)) {
        // The right side is dropped first.
        (fit_spans(left, width), Vec::new())
    } else {
        (left, right)
    };
    let gap = width.saturating_sub(spans_width(&left) + spans_width(&right));
    let mut spans = left;
    if !right.is_empty() {
        spans.push(Span::raw(" ".repeat(gap)));
        spans.extend(right);
    }
    Line::from(spans)
}

/// The launcher overlay.
fn launcher_content(
    app: &App,
    state: &LauncherState,
    colors: Palette,
    area: Rect,
) -> OverlayContent {
    let compact = overlay_outer_width(area, 66) < 66 && area.width < 72;
    let inner = usize::from(overlay_inner_width(area, 66));
    let last = app
        .preferences
        .last_agent
        .as_deref()
        .and_then(SessionKind::from_pref_key);
    let focused = |field| state.field == field;
    let label_style = |field| {
        if focused(field) {
            Style::default().fg(colors.accent)
        } else {
            muted(colors)
        }
    };
    let rows = SessionKind::ALL
        .iter()
        .zip(LAUNCHER_LETTERS)
        .enumerate()
        .map(|(index, (kind, letter))| OverlayRow {
            item: Some(index),
            left: vec![
                Span::styled(format!(" {letter}"), muted(colors)),
                Span::styled(format!("   {}", kind.label()), text(colors)),
            ],
            right: vec![launcher_readiness(
                app,
                *kind,
                Some(*kind) == last && index == state.kind,
                compact,
                colors,
            )],
        })
        .collect();
    let field_label = |label: &str, field| Span::styled(format!("{label:<9}"), label_style(field));
    // Folder.
    let chosen = state.chosen_folder(&app.home);
    let filtering = !state.folder_filter.is_empty();
    let folder_value = if focused(LauncherField::Folder) && filtering {
        format!("{}▌", state.folder_filter)
    } else {
        chosen.as_ref().map_or_else(
            || "no folder matches".to_owned(),
            |folder| folder.label.clone(),
        )
    };
    let folder_right = if focused(LauncherField::Folder) && filtering {
        if state.custom_folder(&app.home) {
            "checked by agk".to_owned()
        } else {
            match state.matching_folders().len() {
                1 => "1 match".to_owned(),
                count => format!("{count} matches"),
            }
        }
    } else {
        chosen.as_ref().map_or_else(String::new, |folder| {
            let branch = app
                .snapshot
                .objects
                .iter()
                .find(|object| object.path.as_deref() == Some(folder.path.as_str()))
                .and_then(|object| object.metadata.get("branch"))
                .and_then(|value| value.as_str())
                .map(str::to_owned)
                .or_else(|| app.cwd_branches.get(&folder.path).cloned());
            let live = app
                .snapshot
                .runtimes
                .iter()
                .filter(|runtime| runtime.live && runtime.cwd == folder.path)
                .count();
            let live = format!("{live} live here");
            match branch {
                Some(branch) => format!("{branch} · {live}"),
                None => live,
            }
        })
    };
    let folder_line = split_line(
        vec![
            field_label("Folder", LauncherField::Folder),
            Span::styled(folder_value, text(colors)),
        ],
        if compact {
            Vec::new()
        } else {
            vec![Span::styled(folder_right, faint(colors))]
        },
        inner,
    );
    // Name.
    let name_value = if focused(LauncherField::Name) {
        format!("{}▌", state.name)
    } else {
        state.name.clone()
    };
    let name_line = split_line(
        vec![
            field_label("Name", LauncherField::Name),
            Span::styled(name_value, text(colors)),
        ],
        vec![Span::styled("a-z 0-9 - · 3 to 80", faint(colors))],
        inner,
    );
    // Prompt: one line, newlines as a faint ⏎.
    let mut prompt = vec![field_label("Prompt", LauncherField::Prompt)];
    if state.prompt.is_empty() {
        if focused(LauncherField::Prompt) {
            prompt.push(Span::styled("▌", text(colors)));
        }
        prompt.push(Span::styled(
            "optional · sent once the pane is live",
            faint(colors),
        ));
    } else {
        for (index, part) in state.prompt.split('\n').enumerate() {
            if index > 0 {
                prompt.push(Span::styled("⏎", faint(colors)));
            }
            prompt.push(Span::styled(part.to_owned(), text(colors)));
        }
        if focused(LauncherField::Prompt) {
            prompt.push(Span::styled("▌", text(colors)));
        }
    }
    let prompt_line = Line::from(fit_spans(prompt, inner));
    let mut tail = vec![Line::raw(""), folder_line, name_line, prompt_line];
    if let Some(error) = &state.error {
        tail.push(Line::styled(
            abbreviate_end(error, inner),
            Style::default().fg(colors.warning),
        ));
    }
    OverlayContent {
        width: 66,
        head: vec![
            Line::styled("New session", text(colors)),
            Line::raw(""),
            Line::styled("Agent", label_style(LauncherField::Agent)),
        ],
        rows,
        selected: Some(state.kind),
        scroll: None,
        tail,
        selection_muted: !focused(LauncherField::Agent),
        top_aligned: false,
    }
}

/// Width of the Settings overlay.
const SETTINGS_WIDTH: u16 = 94;
/// Label column of a Settings row, indent included.
const SETTINGS_LABEL: usize = 19;

/// One drawn Settings line: its row (for clicks and the cursor), its
/// spans, and the column range of each choice it shows.
struct SettingsLine {
    row: Option<SettingsRow>,
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    choices: Vec<(std::ops::Range<u16>, usize)>,
}

fn readiness_color(span: &Span<'static>, colors: Palette) -> Style {
    if span.style.fg == Some(colors.warning) {
        Style::default().fg(colors.warning)
    } else if span.content == "not installed" {
        faint(colors)
    } else {
        Style::default().fg(colors.success)
    }
}

/// The Settings content: four groups and the Health lines.
fn settings_lines(
    app: &App,
    state: &SettingsState,
    inner: usize,
    compact: bool,
    colors: Palette,
) -> Vec<SettingsLine> {
    let mut lines: Vec<SettingsLine> = Vec::new();
    let plain = |left: Vec<Span<'static>>| SettingsLine {
        row: None,
        left,
        right: Vec::new(),
        choices: Vec::new(),
    };
    let mut group = "";
    for row in SettingsRow::ALL {
        if row.group() != group {
            if !group.is_empty() {
                lines.push(plain(Vec::new()));
            }
            lines.push(plain(vec![Span::styled(row.group(), muted(colors))]));
            group = row.group();
        }
        let focused = state.row == row;
        let label_style = if focused { text(colors) } else { muted(colors) };
        let label = format!("  {}", row.label());
        let current = app.settings_value(state, row);
        // Each choice as spans plus its width.
        let mut choices: Vec<(Vec<Span<'static>>, usize)> = Vec::new();
        for (index, choice) in app.settings_choices(row).into_iter().enumerate() {
            let chosen = index == current;
            let style = if chosen && focused {
                chip_style(colors)
            } else if chosen {
                text(colors)
            } else {
                muted(colors)
            };
            let mut spans = vec![Span::styled(choice.clone(), style)];
            if row == SettingsRow::Agents {
                let kind = SessionKind::ALL[index];
                let word = launcher_readiness(app, kind, false, compact, colors);
                if !word.content.is_empty() {
                    let word_style = readiness_color(&word, colors);
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(word.content.into_owned(), word_style));
                }
            }
            let width = spans_width(&spans);
            choices.push((spans, width));
        }
        let indent = if compact { 4 } else { SETTINGS_LABEL };
        let room = inner.saturating_sub(indent).max(8);
        // Lay the choices out on lines, wrapping at the 2-space separator.
        let mut laid: Vec<Vec<(Vec<Span<'static>>, usize, usize)>> = vec![Vec::new()];
        let mut used = 0usize;
        for (index, (spans, width)) in choices.into_iter().enumerate() {
            let one_per_line = compact && row == SettingsRow::Agents;
            let agents_break = !compact && row == SettingsRow::Agents && index == 4;
            let need = if used == 0 { width } else { used + 2 + width };
            if (used > 0 && (need > room || one_per_line)) || agents_break {
                laid.push(Vec::new());
                used = 0;
            }
            let start = if used == 0 { 0 } else { used + 2 };
            laid.last_mut()
                .expect("one line")
                .push((spans, start, index));
            used = start + width;
        }
        let mut first_line = true;
        if compact {
            lines.push(SettingsLine {
                row: Some(row),
                left: vec![Span::styled(label.clone(), label_style)],
                right: Vec::new(),
                choices: Vec::new(),
            });
            first_line = false;
        }
        let count = laid.len();
        for (line_index, line) in laid.into_iter().enumerate() {
            let mut left = vec![Span::styled(
                if first_line {
                    format!("{label:<indent$}")
                } else {
                    " ".repeat(indent)
                },
                label_style,
            )];
            let mut hits = Vec::new();
            let mut column = indent;
            for (spans, start, index) in line {
                let pad = (indent + start).saturating_sub(column);
                left.push(Span::raw(" ".repeat(pad)));
                let width = spans_width(&spans);
                let begin = indent + start;
                hits.push(((begin as u16)..((begin + width) as u16), index));
                left.extend(spans);
                column = begin + width;
            }
            let right = if row == SettingsRow::Agents && line_index + 1 == count && !compact {
                vec![Span::styled("⏎ sets up", faint(colors))]
            } else {
                Vec::new()
            };
            lines.push(SettingsLine {
                row: Some(row),
                left,
                right,
                choices: hits,
            });
            first_line = false;
        }
        if row == SettingsRow::Alert {
            let indent = if compact { 4 } else { SETTINGS_LABEL };
            let room = inner.saturating_sub(indent).max(1);
            for part in wrap_words(
                "rings when a session starts needing you; never for the one you are typing into",
                room,
            ) {
                lines.push(SettingsLine {
                    row: Some(row),
                    left: vec![
                        Span::raw(" ".repeat(indent)),
                        Span::styled(part, faint(colors)),
                    ],
                    right: Vec::new(),
                    choices: Vec::new(),
                });
            }
        }
        if row == SettingsRow::Theme {
            let older = Theme::ALL.len() - Theme::PICKER.len();
            let suffix = format!(" · {older} older themes stay in ctrl-p");
            let indent = if compact { 4 } else { SETTINGS_LABEL };
            let room = inner.saturating_sub(indent).max(1);
            // One faint line at full width when it fits (spec 5.2).
            // Otherwise the sentence and the note take a line each, both
            // whole, so a scrolled view never starts on a cut fragment and
            // the sentence is never cut while the note stays.
            let description = app.theme.description();
            let parts = if compact {
                wrap_words(&format!("{description}{suffix}"), room)
            } else if description.chars().count() + suffix.chars().count() <= room {
                vec![format!("{description}{suffix}")]
            } else {
                vec![
                    abbreviate_end(description, room),
                    abbreviate_end(suffix.trim_start_matches(" · "), room),
                ]
            };
            for part in parts {
                lines.push(SettingsLine {
                    row: Some(row),
                    left: vec![
                        Span::raw(" ".repeat(indent)),
                        Span::styled(part, faint(colors)),
                    ],
                    right: Vec::new(),
                    choices: Vec::new(),
                });
            }
        }
    }
    // Health, read only.
    lines.push(plain(Vec::new()));
    lines.push(plain(vec![Span::styled("Health", muted(colors))]));
    // At 120 columns one line each. On a compact terminal the label gets
    // its own line and the value wraps under it at its separators, so no
    // fact is cut (spec 5.5).
    let health = |label: &str, value: String, note: &str| -> Vec<SettingsLine> {
        if !compact {
            let head = format!("  {label:<10}");
            let mut spans = vec![
                Span::styled(head.clone(), muted(colors)),
                Span::styled(value.clone(), text(colors)),
            ];
            if !note.is_empty() {
                spans.push(Span::styled(format!("   {note}"), faint(colors)));
            }
            if spans_width(&spans) <= inner {
                return vec![plain(spans)];
            }
            // Too long (RMUX retrying, a long note): wrap at the `   `
            // separators under the value column, so no fact is cut.
            let indent = head.chars().count();
            let room = inner.saturating_sub(indent).max(8);
            let mut pieces = value
                .split("   ")
                .map(|piece| (piece.to_owned(), false))
                .collect::<Vec<_>>();
            if !note.is_empty() {
                pieces.push((note.to_owned(), true));
            }
            let mut out = Vec::new();
            let mut line = vec![Span::styled(head, muted(colors))];
            let mut used = 0usize;
            for (piece, is_note) in pieces {
                let piece = abbreviate_end(&piece, room);
                let width = Span::raw(piece.as_str()).width();
                if used > 0 && used + 3 + width > room {
                    out.push(plain(std::mem::replace(
                        &mut line,
                        vec![Span::raw(" ".repeat(indent))],
                    )));
                    used = 0;
                }
                if used > 0 {
                    line.push(Span::raw("   "));
                    used += 3;
                }
                let style = if is_note { faint(colors) } else { text(colors) };
                line.push(Span::styled(piece, style));
                used += width;
            }
            out.push(plain(line));
            return out;
        }
        let mut out = vec![plain(vec![Span::styled(
            format!("  {label}"),
            muted(colors),
        )])];
        let room = inner.saturating_sub(4).max(8);
        // (text, faint, gap before it on the same line)
        let mut pieces: Vec<(String, bool, usize)> = Vec::new();
        for chunk in value.split("   ") {
            for (index, piece) in chunk.split(" · ").enumerate() {
                if index == 0 {
                    pieces.push((piece.to_owned(), false, 3));
                } else {
                    pieces.push((format!("· {piece}"), false, 1));
                }
            }
        }
        if !note.is_empty() {
            pieces.push((note.to_owned(), true, 3));
        }
        let mut line: Vec<Span<'static>> = Vec::new();
        let mut used = 0usize;
        for (piece, is_note, gap) in pieces {
            for part in wrap_words(&piece, room) {
                let width = Span::raw(part.as_str()).width();
                if used > 0 && used + gap + width > room {
                    let mut left = vec![Span::raw("    ")];
                    left.append(&mut line);
                    out.push(plain(left));
                    used = 0;
                }
                if used > 0 {
                    line.push(Span::raw(" ".repeat(gap)));
                    used += gap;
                }
                let style = if is_note { faint(colors) } else { text(colors) };
                line.push(Span::styled(part, style));
                used += width;
            }
        }
        if !line.is_empty() {
            let mut left = vec![Span::raw("    ")];
            left.append(&mut line);
            out.push(plain(left));
        }
        out
    };
    let now = Instant::now();
    lines.extend(health("Data", health_data_line(app, now), ""));
    lines.extend(health("Signals", health_signals_line(app), ""));
    // The outside sources (T3, Hermes CLI and chat, Pi) once a refresh
    // has read them.
    if !app.snapshot.sources.is_empty() {
        lines.extend(health("Sources", health_sources_line(app), ""));
    }
    lines.extend(health(
        "Host",
        format!(
            "CPU {}   RAM {}   disk {}",
            format_percent(app.footer.cpu_percent),
            format_percent(app.footer.ram_percent),
            format_percent(app.footer.disk_percent)
        ),
        "read only while this page is open",
    ));
    let library = match &app.library {
        Some(library) => format!(
            "read {} · {} items · {} warnings",
            age_ago(app.now(), library.read_at),
            library.agents.len()
                + library.os_packages.len()
                + library.mcp_servers.len()
                + library.skills.len()
                + library.rules.len(),
            library.warnings.len()
        ),
        None => "not read yet".to_owned(),
    };
    lines.extend(health("Library", library, ""));
    let tokens = if app.snapshot.model_usage.is_empty() {
        "no attributed usage yet".to_owned()
    } else {
        let top = app
            .snapshot
            .model_usage
            .iter()
            .max_by_key(|usage| usage.io_tokens())
            .map(|usage| usage.model.clone())
            .unwrap_or_default();
        format!(
            "{} across {} models · most used {top}",
            format_token_total(app.snapshot.token_total),
            app.snapshot.model_usage.len()
        )
    };
    lines.extend(health("Tokens", tokens, ""));
    if !app.snapshot.profiles.is_empty() {
        let ready = app
            .snapshot
            .profiles
            .iter()
            .filter(|profile| {
                profile.workspace_exists
                    && profile.hermes_state_exists
                    && profile.runtime_identity_matches
                    && profile.gateway_state.as_deref() == Some("running")
            })
            .count();
        lines.extend(health(
            "Profiles",
            format!("{ready} of {} ready", app.snapshot.profiles.len()),
            "",
        ));
    }
    let mut warnings = app.snapshot.warnings.clone();
    if let Some(library) = &app.library {
        warnings.extend(library.warnings.iter().cloned());
    }
    let warning = match warnings.split_first() {
        None => "none".to_owned(),
        Some((first, [])) => first.clone(),
        Some((first, rest)) => format!("{first} +{} more", rest.len()),
    };
    lines.extend(health("Warnings", warning, ""));
    let version = format!(
        "agk-tui {} · sessions keep running when AGK quits",
        env!("CARGO_PKG_VERSION")
    );
    for part in wrap_words(&version, inner.saturating_sub(2).max(8)) {
        lines.push(plain(vec![
            Span::raw("  "),
            Span::styled(part, faint(colors)),
        ]));
    }
    lines
}

/// Health's Data line: data age, RMUX link, key-to-pane and frame times,
/// dropped keys (§7.3).
pub fn health_data_line(app: &App, now: Instant) -> String {
    let data = match app.data {
        DataSource::None => "not read yet".to_owned(),
        DataSource::Cached { saved_at } => {
            format!("cached · {} old", short_age(app.now() - saved_at))
        }
        DataSource::Fresh { at } => {
            format!(
                "{} old",
                short_age(now.saturating_duration_since(at).as_secs_f64())
            )
        }
    };
    let health = &app.health;
    let rmux = health_rmux_word(health, now);
    let millis = |window: &crate::model::LatencyWindow| {
        window
            .slowest(now)
            .map_or_else(|| "—".to_owned(), |took| format!("{} ms", took.as_millis()))
    };
    format!(
        "{data}   RMUX {rmux}   key to pane {}   frame {}   dropped keys {}",
        millis(&health.key_to_pane),
        millis(&health.frame),
        health.dropped_keys
    )
}

/// `linked`, `retrying · n failures`, or `reconnected Ns ago` for a minute
/// after a recovery.
pub fn health_rmux_word(health: &crate::model::HealthCounters, now: Instant) -> String {
    if health.refresh_failures > 0 {
        let failures = health.refresh_failures;
        return format!(
            "retrying · {failures} failure{}",
            if failures == 1 { "" } else { "s" }
        );
    }
    match health.recovered_at {
        Some(at) if now.saturating_duration_since(at).as_secs() < 60 => format!(
            "reconnected {} ago",
            short_age(now.saturating_duration_since(at).as_secs_f64())
        ),
        _ => "linked".to_owned(),
    }
}

/// Health's Sources line: each outside source's rows, or why it has none
/// (STEP4-SPEC §6.5): `t3 4 · cli 2 · chat 3 · pi absent`.
pub fn health_sources_line(app: &App) -> String {
    ["t3", "cli", "chat", "pi"]
        .iter()
        .filter_map(|name| {
            app.snapshot
                .sources
                .iter()
                .find(|source| source.name == *name)
                .map(|source| source.word())
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Health's Signals line: when each provider's hook last wrote (§7.3).
pub fn health_signals_line(app: &App) -> String {
    if !app.snapshot.signal_columns {
        return "not checked".to_owned();
    }
    let now = app.now();
    ["claude", "codex", "hermes"]
        .iter()
        .map(|provider| {
            let newest = app
                .snapshot
                .runtimes
                .iter()
                .filter_map(|runtime| runtime.signal_stamp.as_ref())
                .filter(|(source, _)| {
                    source == provider || source.starts_with(&format!("{provider}/"))
                })
                .map(|(_, at)| *at)
                .fold(None, |newest: Option<f64>, at| {
                    Some(newest.map_or(at, |newest| newest.max(at)))
                });
            match newest {
                Some(at) => format!("{provider} {}", age_ago(now, at)),
                None => format!("{provider} never"),
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The Settings overlay. The chip is the cursor; there is no row fill.
fn settings_content(
    app: &App,
    state: &SettingsState,
    colors: Palette,
    area: Rect,
) -> OverlayContent {
    let compact = area.width < 72 || area.height < 18;
    let inner = usize::from(overlay_inner_width(area, SETTINGS_WIDTH));
    let lines = settings_lines(app, state, inner, compact, colors);
    let unsaved = app.settings_unsaved(state);
    let head = split_line(
        vec![Span::styled("Settings", text(colors))],
        vec![if unsaved {
            Span::styled(
                "unsaved · ⏎ saves, esc reverts",
                Style::default().fg(colors.warning),
            )
        } else {
            Span::styled(
                format!("saved to {}", crate::input::PREFERENCES_LABEL),
                faint(colors),
            )
        }],
        inner,
    );
    // Scroll: the requested line, moved so the cursor row stays visible.
    let visible = usize::from(overlay_body(area).height)
        .saturating_sub(5)
        .max(1);
    let max = lines.len().saturating_sub(visible);
    let cursor = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.row == Some(state.row))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    // `u16::MAX` (the `s` key) puts the Health heading at the top, or as
    // near as the end of the content allows.
    let health_top = lines.iter().position(|line| {
        line.row.is_none() && line.left.len() == 1 && line.left[0].content == "Health"
    });
    let mut scroll = if state.scroll == u16::MAX {
        health_top.unwrap_or(max).min(max)
    } else {
        usize::from(state.scroll).min(max)
    };
    if let (Some(first), Some(last)) = (cursor.first(), cursor.last()) {
        let first = first.saturating_sub(usize::from(
            SettingsRow::ALL
                .iter()
                .position(|row| *row == state.row)
                .is_some_and(|index| {
                    index == 0 || SettingsRow::ALL[index - 1].group() != state.row.group()
                }),
        ));
        // On the last row (Agents) a scroll request past the cursor is kept:
        // ↓ there and `s` bring the whole Health group into view, which on a
        // short terminal is longer than the room under the cursor (§5.3).
        let last_row = state.row == SettingsRow::ALL[SettingsRow::ALL.len() - 1];
        if first < scroll && !last_row {
            scroll = first;
        }
        if *last >= scroll + visible {
            scroll = last + 1 - visible;
        }
    }
    app.settings_scroll
        .set(scroll.min(usize::from(u16::MAX)) as u16);
    let rows = lines
        .into_iter()
        .map(|line| OverlayRow {
            item: line.row.map(SettingsRow::index),
            left: line.left,
            right: line.right,
        })
        .collect();
    OverlayContent {
        width: SETTINGS_WIDTH,
        head: vec![head],
        rows,
        selected: None,
        scroll: Some(scroll),
        tail: Vec::new(),
        selection_muted: false,
        top_aligned: false,
    }
}

/// Click targets of the Settings choices: rect, row, choice index.
pub fn settings_choice_hits(area: Rect, app: &App) -> Vec<(Rect, SettingsRow, usize)> {
    let Overlay::Settings(state) = &app.overlay else {
        return Vec::new();
    };
    let colors = app.palette();
    let Some(content) = overlay_content(app, colors, area) else {
        return Vec::new();
    };
    let geometry = overlay_geometry(area, &content);
    let compact = area.width < 72 || area.height < 18;
    let inner = usize::from(overlay_inner_width(area, SETTINGS_WIDTH));
    let lines = settings_lines(app, state, inner, compact, colors);
    let mut hits = Vec::new();
    for (offset, line) in lines
        .into_iter()
        .skip(geometry.first)
        .take(usize::from(geometry.rows.height))
        .enumerate()
    {
        let Some(row) = line.row else { continue };
        for (range, index) in line.choices {
            let rect = Rect::new(
                geometry.rows.x + range.start,
                geometry.rows.y + offset as u16,
                range.end - range.start,
                1,
            );
            hits.push((rect, row, index));
        }
    }
    hits
}

fn field_line(label: &str, value: String, focused: bool, colors: Palette) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("{label:<9}"),
            Style::default().fg(if focused {
                colors.accent
            } else {
                colors.text_muted
            }),
        ),
        Span::styled(value, text(colors)),
    ])
}

fn overlay_content(app: &App, colors: Palette, area: Rect) -> Option<OverlayContent> {
    let plain = |width, head, tail| OverlayContent {
        width,
        head,
        rows: Vec::new(),
        selected: None,
        scroll: None,
        tail,
        selection_muted: false,
        top_aligned: false,
    };
    Some(match &app.overlay {
        Overlay::None | Overlay::Search { .. } => return None,
        Overlay::Palette { query, selected } => {
            let items = palette_items(app, query);
            let compact = area.width < 72;
            let room = usize::from(overlay_inner_width(area, PALETTE_WIDTH)).saturating_sub(3);
            let prompt = if query.is_empty() {
                vec![
                    Span::styled("› ", Style::default().fg(colors.accent)),
                    Span::styled("▌", text(colors)),
                    Span::styled(
                        abbreviate_end(
                            "Search sessions, actions, projects, library, settings",
                            room,
                        ),
                        faint(colors),
                    ),
                ]
            } else {
                vec![
                    Span::styled("› ", Style::default().fg(colors.accent)),
                    Span::styled(format!("{query}▌"), text(colors)),
                ]
            };
            let mut rows = Vec::new();
            let mut group = "";
            let mut index = 0usize;
            for item in items.iter() {
                if item.group != group {
                    if !group.is_empty() {
                        rows.push(OverlayRow {
                            item: None,
                            left: Vec::new(),
                            right: Vec::new(),
                        });
                    }
                    rows.push(OverlayRow {
                        item: None,
                        left: vec![Span::styled(item.group.clone(), muted(colors))],
                        right: Vec::new(),
                    });
                    group = &item.group;
                }
                if !item.selectable() {
                    rows.push(OverlayRow {
                        item: None,
                        left: vec![Span::styled(format!(" {}", item.label), faint(colors))],
                        right: Vec::new(),
                    });
                    continue;
                }
                // A compact row keeps only the age of a session's facts.
                let hint = if compact {
                    item.hint
                        .rsplit("   ")
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                } else {
                    item.hint.clone()
                };
                // A `Needs you` row draws its ◆ in warn, like the list (A9).
                let left = match item.label.strip_prefix("◆ ") {
                    Some(rest) if item.group == "Needs you" => vec![
                        Span::raw(" "),
                        Span::styled("◆", Style::default().fg(colors.warning)),
                        Span::styled(format!(" {rest}"), text(colors)),
                    ],
                    _ => vec![Span::styled(format!(" {}", item.label), text(colors))],
                };
                rows.push(OverlayRow {
                    item: Some(index),
                    left,
                    right: vec![Span::styled(hint, faint(colors))],
                });
                index += 1;
            }
            if items.is_empty() {
                rows.push(OverlayRow {
                    item: None,
                    left: vec![Span::styled("No matching commands", muted(colors))],
                    right: Vec::new(),
                });
            }
            OverlayContent {
                width: PALETTE_WIDTH,
                head: vec![Line::from(prompt), Line::raw("")],
                rows,
                selected: (index > 0).then_some(*selected),
                scroll: None,
                tail: Vec::new(),
                selection_muted: false,
                top_aligned: true,
            }
        }
        Overlay::Launcher(state) => launcher_content(app, state, colors, area),
        Overlay::Settings(state) => settings_content(app, state, colors, area),
        Overlay::NewAgentConversation {
            agent_id,
            runtime_prefix,
            value,
        } => plain(
            66,
            vec![
                Line::styled("New agent conversation", text(colors)),
                Line::raw(""),
                field_line("Agent", agent_id.clone(), false, colors),
                field_line(
                    "Runtime",
                    format!("{runtime_prefix}-{value}"),
                    false,
                    colors,
                ),
                field_line("Name", format!("{value}▌"), true, colors),
            ],
            vec![
                Line::raw(""),
                Line::styled("a-z 0-9 - · at least 3 characters", faint(colors)),
            ],
        ),
        Overlay::RenameSession { target, value } => plain(
            66,
            vec![
                Line::styled("Rename the RMUX session id", text(colors)),
                Line::raw(""),
                field_line("Current", target.name.clone(), false, colors),
                field_line("New id", format!("{value}▌"), true, colors),
            ],
            vec![
                Line::raw(""),
                Line::styled(
                    "Scripts address the session by this id; r sets a title instead.",
                    muted(colors),
                ),
                Line::styled("a-z 0-9 - · 3 to 80 characters", faint(colors)),
            ],
        ),
        Overlay::TitleSession { target, value } => plain(
            76,
            vec![
                Line::styled("Session title", text(colors)),
                Line::raw(""),
                field_line("Session", target.name.clone(), false, colors),
                field_line(
                    "Current",
                    target.title.clone().unwrap_or_else(|| "—".into()),
                    false,
                    colors,
                ),
                field_line("Title", format!("{value}▌"), true, colors),
            ],
            vec![
                Line::raw(""),
                Line::styled(
                    "⏎ saves; a title you set is never replaced · an empty title clears it",
                    muted(colors),
                ),
            ],
        ),
        Overlay::ConfirmClose { target } => plain(
            62,
            vec![
                Line::styled(format!("Close and archive {}?", target.name), text(colors)),
                Line::styled(
                    "The running agent stops; its history is kept.",
                    muted(colors),
                ),
                Line::raw(""),
                Line::styled(
                    "y or ⏎ closes · any other key keeps it",
                    Style::default().fg(colors.warning),
                ),
            ],
            Vec::new(),
        ),
        Overlay::ConfirmResume { target, note } => plain(
            62,
            vec![
                Line::styled(
                    format!(
                        "Resume {}?",
                        target.title.as_deref().unwrap_or(&target.name)
                    ),
                    text(colors),
                ),
                Line::styled(note.clone(), muted(colors)),
                Line::styled("Resuming here forks the session.", muted(colors)),
                Line::raw(""),
                Line::styled(
                    "y or ⏎ resumes · any other key leaves it",
                    Style::default().fg(colors.warning),
                ),
            ],
            Vec::new(),
        ),
        Overlay::ProviderSheet { id, selected } => {
            let (row, policy) = app
                .providers
                .as_ref()
                .and_then(|snapshot| snapshot.account(id).map(|row| (row, &snapshot.policy)))?;
            let now = app.now();
            let items = crate::providers::sheet(row, policy);
            // A disabled item stays faint under the selection fill.
            let selected_disabled = items
                .get(*selected)
                .is_some_and(|item| item.action.is_none());
            let rows = items
                .into_iter()
                .enumerate()
                .map(|(index, item)| {
                    let style = if item.action.is_some() {
                        text(colors)
                    } else {
                        faint(colors)
                    };
                    OverlayRow {
                        item: Some(index),
                        left: vec![Span::styled(format!(" {}", item.label), style)],
                        right: item
                            .reason
                            .map(|reason| vec![Span::styled(reason, faint(colors))])
                            .unwrap_or_default(),
                    }
                })
                .collect();
            OverlayContent {
                width: 84,
                head: vec![
                    Line::styled(
                        format!("{} · {}", row.short, row.state.word(now)),
                        text(colors),
                    ),
                    Line::styled(
                        if row.masked.is_empty() {
                            row.owner.word()
                        } else {
                            format!("{} · {}", row.masked, row.owner.word())
                        },
                        muted(colors),
                    ),
                    Line::raw(""),
                ],
                rows,
                selected: Some(*selected),
                scroll: None,
                tail: vec![
                    Line::raw(""),
                    Line::styled(
                        "Changes run in the program that owns them; AGK writes no account file.",
                        faint(colors),
                    ),
                ],
                selection_muted: selected_disabled,
                top_aligned: false,
            }
        }
        Overlay::AddClaudeAccount { value } => plain(
            70,
            vec![
                Line::styled("Add a Claude account to the Studio pool", text(colors)),
                Line::raw(""),
                field_line("Address", format!("{value}▌"), true, colors),
            ],
            vec![
                Line::raw(""),
                Line::styled(
                    format!(
                        "{} only · claude-add-account runs on AGK in a new session",
                        crate::providers::POOL_DOMAIN
                    ),
                    muted(colors),
                ),
                Line::styled(
                    "Open its sign-in link in Dia (Agentik), paste the code in the pane. It becomes a Studio spare; Discord /accounts add does the same.",
                    faint(colors),
                ),
            ],
        ),
        Overlay::ConfirmDisconnect { short, value } => plain(
            66,
            vec![
                Line::styled(format!("Disconnect {short}?"), text(colors)),
                Line::styled(
                    "Removal runs on AGK through the accounts bot: /accounts remove in Discord #claude-accounts.",
                    muted(colors),
                ),
                Line::raw(""),
                field_line("Type", format!("{value}▌"), true, colors),
            ],
            vec![
                Line::raw(""),
                Line::styled(
                    format!("type {short} then ⏎ copies the command · esc keeps it"),
                    Style::default().fg(colors.warning),
                ),
            ],
        ),
        Overlay::ConfirmQuit => plain(
            62,
            vec![
                Line::styled("Quit AGK? Every session keeps running.", text(colors)),
                Line::raw(""),
                Line::styled("q or ⏎ quits · any other key stays", muted(colors)),
            ],
            Vec::new(),
        ),
        Overlay::KeySheet { scroll } => {
            let rows = key_sheet_lines(colors, None)
                .into_iter()
                .map(|line| OverlayRow {
                    item: None,
                    left: line.spans,
                    right: Vec::new(),
                })
                .collect();
            OverlayContent {
                width: 96,
                head: vec![Line::styled("Keys", text(colors)), Line::raw("")],
                rows,
                selected: None,
                scroll: Some(usize::from(*scroll)),
                tail: Vec::new(),
                selection_muted: false,
                top_aligned: false,
            }
        }
        Overlay::CustomTheme {
            working,
            selected,
            value,
            ..
        } => {
            let depth = app.preferences.color_mode.depth(app.terminal.depth);
            let rows = (0..CustomColors::LEN)
                .map(|index| {
                    let active = index == *selected;
                    let rgb = working.get(index);
                    OverlayRow {
                        item: Some(index),
                        left: vec![
                            Span::styled(
                                format!(" {:<15}", CustomColors::label(index)),
                                Style::default().fg(if active {
                                    colors.accent
                                } else {
                                    colors.text_muted
                                }),
                            ),
                            Span::styled(
                                "  ",
                                Style::default().bg(crate::theme::downgrade(rgb.color(), depth)),
                            ),
                            Span::raw("  "),
                            Span::styled(
                                if active {
                                    format!("{value}▌")
                                } else {
                                    rgb.hex()
                                },
                                text(colors),
                            ),
                        ],
                        right: Vec::new(),
                    }
                })
                .collect();
            OverlayContent {
                width: 60,
                head: vec![Line::styled("Custom colours", text(colors)), Line::raw("")],
                rows,
                selected: Some(*selected),
                scroll: None,
                tail: vec![
                    Line::raw(""),
                    Line::styled("Type #RRGGBB · live preview", faint(colors)),
                ],
                selection_muted: false,
                top_aligned: false,
            }
        }
    })
}

struct OverlayGeometry {
    outer: Rect,
    inner: Rect,
    /// Rows the head takes once wrapped at the inner width.
    head_height: u16,
    rows: Rect,
    first: usize,
}

const PALETTE_WIDTH: u16 = 78;

/// Outer width of an overlay that prefers `preferred` columns. A compact
/// terminal gets `area.width - 2`.
fn overlay_outer_width(area: Rect, preferred: u16) -> u16 {
    let compact = layout::frame_layout(
        Size::new(area.width, area.height),
        View::Sessions,
        Mode::Control,
        Focus::List,
        true,
        false,
    )
    .compact;
    if compact {
        area.width.saturating_sub(2)
    } else {
        preferred.min(area.width.saturating_sub(2))
    }
}

/// Text width inside an overlay: the border and 2 columns of padding on
/// each side.
fn overlay_inner_width(area: Rect, preferred: u16) -> u16 {
    overlay_outer_width(area, preferred).saturating_sub(6)
}

/// Splits `text` into lines of at most `width` columns at spaces, as the
/// word wrap of the renderer does. A word longer than the width is cut.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0usize;
    for word in text.split(' ') {
        let mut word = word.to_owned();
        let mut size = Span::raw(word.as_str()).width();
        if used > 0 && used + 1 + size > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        while size > width {
            if used > 0 {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            let head = word.chars().take(width).collect::<String>();
            word = word.chars().skip(width).collect();
            lines.push(head);
            size = Span::raw(word.as_str()).width();
        }
        if used > 0 {
            line.push(' ');
            used += 1;
        }
        line.push_str(&word);
        used += size;
    }
    lines.push(line);
    lines
}

/// Rows a block of lines takes once wrapped at `width`.
fn wrapped_height(lines: &[Line<'_>], width: u16) -> usize {
    lines
        .iter()
        .map(|line| {
            let text = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            wrap_words(&text, usize::from(width)).len().max(1)
        })
        .sum()
}

/// Overlays are confined to the body, so rows 1 and h-2 stay blank. The
/// head and the tail are measured as wrapped lines, so a narrow overlay
/// grows instead of cutting its own text.
/// The rows an overlay box may use: one blank row of clearance under the
/// rule on row 1 and above the one on row h-2, so a box border never runs
/// right against them. A screen too short for that keeps rows 2..h-2.
fn overlay_body(area: Rect) -> Rect {
    let clearance = if area.height >= 12 { 3 } else { 2 };
    Rect::new(
        area.x,
        area.y + clearance.min(area.height),
        area.width,
        area.height.saturating_sub(2 * clearance),
    )
}

fn overlay_geometry(area: Rect, content: &OverlayContent) -> OverlayGeometry {
    let body = overlay_body(area);
    let width = overlay_outer_width(area, content.width);
    let inner_width = width.saturating_sub(6);
    let head_height = wrapped_height(&content.head, inner_width);
    let tail_height = wrapped_height(&content.tail, inner_width);
    let fixed = 4 + head_height + tail_height;
    let room = usize::from(body.height).saturating_sub(fixed);
    let visible = content.rows.len().min(room);
    let height = (fixed + visible).min(usize::from(body.height)) as u16;
    let outer = Rect::new(
        body.x + body.width.saturating_sub(width) / 2,
        if content.top_aligned {
            body.y
        } else {
            body.y + body.height.saturating_sub(height) / 2
        },
        width,
        height,
    );
    let inner = Block::bordered()
        .padding(Padding {
            left: 2,
            right: 2,
            top: 1,
            bottom: 1,
        })
        .inner(outer);
    let head_height = (head_height.min(usize::from(u16::MAX)) as u16).min(inner.height);
    let rows = Rect::new(
        inner.x,
        inner.y + head_height,
        inner.width,
        (visible as u16).min(inner.height.saturating_sub(head_height)),
    );
    let first = match (content.scroll, content.selected) {
        (Some(scroll), _) => scroll.min(content.rows.len().saturating_sub(visible)),
        (None, Some(selected)) => {
            let row = content
                .rows
                .iter()
                .position(|row| row.item == Some(selected))
                .unwrap_or(0);
            picker_first_row(row, visible.max(1))
        }
        (None, None) => 0,
    };
    OverlayGeometry {
        outer,
        inner,
        head_height,
        rows,
        first,
    }
}

/// The full row between the overlay borders, padding included. The
/// selection fill and the click target both use it.
fn overlay_row_rect(geometry: &OverlayGeometry, offset: usize) -> Rect {
    Rect::new(
        geometry.outer.x + 1,
        geometry.rows.y + offset as u16,
        geometry.outer.width.saturating_sub(2),
        1,
    )
}

fn overlay_block(colors: Palette) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(colors.hairline))
        .style(Style::default().fg(colors.text).bg(colors.surface))
        .padding(Padding {
            left: 2,
            right: 2,
            top: 1,
            bottom: 1,
        })
}

/// The visible selectable rows of the open overlay and their item index.
/// Drawing and mouse hit-testing both use it.
pub fn overlay_rows(area: Rect, app: &App) -> Vec<(Rect, usize)> {
    let Some(content) = overlay_content(app, app.palette(), area) else {
        return Vec::new();
    };
    let geometry = overlay_geometry(area, &content);
    content
        .rows
        .iter()
        .skip(geometry.first)
        .take(usize::from(geometry.rows.height))
        .enumerate()
        .filter_map(|(offset, row)| {
            row.item
                .map(|item| (overlay_row_rect(&geometry, offset), item))
        })
        .collect()
}

/// The outer box of the open overlay, for the click-outside test.
pub fn overlay_outer(area: Rect, app: &App) -> Option<Rect> {
    let content = overlay_content(app, app.palette(), area)?;
    Some(overlay_geometry(area, &content).outer)
}

/// Click targets of the launcher's Folder, Name and Prompt lines.
pub fn launcher_field_hits(area: Rect, app: &App) -> Vec<(Rect, LauncherField)> {
    if !matches!(app.overlay, Overlay::Launcher(_)) {
        return Vec::new();
    }
    let Some(content) = overlay_content(app, app.palette(), area) else {
        return Vec::new();
    };
    let geometry = overlay_geometry(area, &content);
    // The tail is a blank line, then one line per field.
    [
        LauncherField::Folder,
        LauncherField::Name,
        LauncherField::Prompt,
    ]
    .into_iter()
    .enumerate()
    .filter_map(|(index, field)| {
        let y = geometry.rows.bottom() + 1 + index as u16;
        (y < geometry.inner.bottom()).then(|| {
            (
                Rect::new(
                    geometry.outer.x + 1,
                    y,
                    geometry.outer.width.saturating_sub(2),
                    1,
                ),
                field,
            )
        })
    })
    .collect()
}

/// The selected item of the open overlay.
pub fn overlay_selected(app: &App) -> Option<usize> {
    match &app.overlay {
        Overlay::Palette { selected, .. } | Overlay::CustomTheme { selected, .. } => {
            Some(*selected)
        }
        Overlay::Launcher(state) => Some(state.kind),
        Overlay::Settings(state) => Some(state.row.index()),
        Overlay::ProviderSheet { selected, .. } => Some(*selected),
        _ => None,
    }
}

/// Selects an overlay row, as a first click does.
pub fn set_overlay_selected(app: &mut App, index: usize) {
    match &mut app.overlay {
        Overlay::Palette { selected, .. } | Overlay::ProviderSheet { selected, .. } => {
            *selected = index;
        }
        Overlay::Launcher(_) => {
            if let Overlay::Launcher(mut state) = std::mem::replace(&mut app.overlay, Overlay::None)
            {
                state.kind = index.min(SessionKind::ALL.len() - 1);
                state.field = LauncherField::Agent;
                state.error = None;
                app.refresh_launcher_name(&mut state);
                app.overlay = Overlay::Launcher(state);
            }
        }
        Overlay::Settings(state) => {
            state.row = SettingsRow::ALL[index.min(SettingsRow::ALL.len() - 1)];
        }
        Overlay::CustomTheme {
            working,
            selected,
            value,
            fresh,
            ..
        } => {
            if let Some(color) = crate::theme::RgbColor::from_hex(value) {
                working.set(*selected, color);
            }
            *selected = index.min(CustomColors::LEN - 1);
            *value = working.get(*selected).hex();
            *fresh = true;
            app.preferences.custom_colors = *working;
        }
        _ => {}
    }
}

/// Re-colours the text of every cell outside `keep` to `faint`, leaving the
/// background alone. Runs only while an overlay is open.
/// Dims everything outside `keep` to faint. Selection and chip fills go
/// too, so the overlay holds the only selection on screen.
fn dim_behind(buffer: &mut Buffer, area: Rect, keep: Rect, colors: Palette) {
    for row in area.y..area.bottom() {
        for column in area.x..area.right() {
            if !keep.contains((column, row).into()) {
                let cell = &mut buffer[(column, row)];
                cell.set_fg(colors.faint);
                if cell.bg == colors.selection_bg || cell.bg == colors.chip_bg {
                    cell.set_bg(colors.background);
                }
                cell.modifier.remove(Modifier::REVERSED);
            }
        }
    }
}

fn draw_overlay(frame: &mut Frame, app: &App, area: Rect, colors: Palette) {
    let Some(content) = overlay_content(app, colors, area) else {
        return;
    };
    let geometry = overlay_geometry(area, &content);
    if content.scroll.is_some() {
        // ↓ stops at the last screenful, so ↑ always moves the sheet.
        let max = content
            .rows
            .len()
            .saturating_sub(usize::from(geometry.rows.height));
        app.key_sheet_max_scroll
            .set(max.min(usize::from(u16::MAX)) as u16);
    }
    // The hint row holds the keys of the overlay, so it keeps its colours.
    let behind = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
    dim_behind(frame.buffer_mut(), behind, geometry.outer, colors);
    frame.render_widget(Clear, geometry.outer);
    frame.render_widget(overlay_block(colors), geometry.outer);
    let inner = geometry.inner;
    frame.render_widget(
        Paragraph::new(content.head.clone()).wrap(Wrap { trim: false }),
        Rect::new(inner.x, inner.y, inner.width, geometry.head_height),
    );
    for (offset, row) in content
        .rows
        .into_iter()
        .skip(geometry.first)
        .take(usize::from(geometry.rows.height))
        .enumerate()
    {
        let rect = Rect::new(
            geometry.rows.x,
            geometry.rows.y + offset as u16,
            geometry.rows.width,
            1,
        );
        let selected = row.item.is_some() && row.item == content.selected;
        let base = if selected && content.selection_muted {
            selection_style(colors).fg(colors.text_muted)
        } else if selected {
            selection_style(colors)
        } else {
            Style::default()
        };
        if selected {
            // The fill runs from border to border, padding included.
            frame
                .buffer_mut()
                .set_style(overlay_row_rect(&geometry, offset), base);
        }
        // The label keeps up to half the row when both do not fit: a long
        // reason (a Providers sheet at 48 columns) never hides its item.
        let width = usize::from(rect.width);
        let left_floor = spans_width(&row.left).min(width / 2);
        let right = fit_spans(row.right, width.saturating_sub(left_floor + 1));
        draw_split_row(frame, rect, row.left, right, base);
        if selected {
            frame
                .buffer_mut()
                .set_style(overlay_row_rect(&geometry, offset), base);
        }
    }
    let tail_y = geometry.rows.bottom();
    let tail_height = inner.bottom().saturating_sub(tail_y);
    if tail_height > 0 {
        frame.render_widget(
            Paragraph::new(content.tail).wrap(Wrap { trim: false }),
            Rect::new(inner.x, tail_y, inner.width, tail_height),
        );
    }
}

// --------------------------------------------------------------- helpers

/// Splits a content rect into the list and the detail column, with the same
/// rules as `frame_layout`.
fn panes(app: &App, area: Rect, size: Density) -> (Rect, Rect) {
    let (list, _, detail) = layout::columns(
        area,
        app.view,
        app.mode,
        app.focus,
        app.preferences.split_preview,
        app.list_hidden_while_typing(),
        size == Density::Compact,
        app.pane_kind(),
    );
    (list, detail)
}

/// A list with a full-width selection fill and no arrow gutter. The first
/// visible item is kept in `offset` across frames; click mapping reads it.
fn selectable(
    frame: &mut Frame,
    offset: &Cell<usize>,
    area: Rect,
    items: Vec<ListItem<'static>>,
    selected: usize,
    colors: Palette,
) {
    let empty = items.is_empty();
    let items = if empty {
        vec![ListItem::new(Line::styled(
            " No matching records",
            muted(colors),
        ))]
    } else {
        items
    };
    let mut state = ListState::default()
        .with_offset(offset.get())
        .with_selected((!empty).then_some(selected));
    let list = List::new(items)
        .style(Style::default().fg(colors.text).bg(colors.surface))
        .block(panel(colors))
        .highlight_style(selection_style(colors))
        .highlight_symbol("")
        .highlight_spacing(HighlightSpacing::Never);
    frame.render_stateful_widget(list, area, &mut state);
    offset.set(state.offset());
}

fn detail(frame: &mut Frame, area: Rect, text: Text<'static>, app: &App, colors: Palette) {
    let block = detail_block(area, colors);
    let width = usize::from(block.inner(area).width);
    let text = hang_fields(text, width);
    frame.render_widget(
        Paragraph::new(text)
            .scroll((app.detail_scroll, 0))
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(colors.text).bg(colors.surface))
            .block(detail_block(area, colors)),
        area,
    );
}

/// The block of a detail column: one column of padding on the right, and
/// on the left too when the column starts at the screen edge (compact), so
/// its text lines up with the header and the list rows.
fn detail_block(area: Rect, colors: Palette) -> Block<'static> {
    panel(colors).padding(Padding::new(u16::from(area.x == 0), 1, 0, 0))
}

/// No borders and no title: the surface colour only. With a non-painting
/// theme `surface` is `Reset`, so the native background shows through.
fn panel(colors: Palette) -> Block<'static> {
    Block::new().style(Style::default().bg(colors.surface))
}

/// The label column of `field`.
const FIELD_LABEL: usize = 14;

/// Field lines too wide for the detail column wrap under their value, at
/// column 14, instead of back to column 0; a word wider than the value
/// column (a path) is shortened in the middle instead of split.
fn hang_fields(text: Text<'static>, width: usize) -> Text<'static> {
    let room = width.saturating_sub(FIELD_LABEL);
    if room < 12 {
        return text;
    }
    let mut lines = Vec::with_capacity(text.lines.len());
    for line in text.lines {
        let is_field = line.spans.first().is_some_and(|label| {
            label.content.chars().count() == FIELD_LABEL && label.content.ends_with(' ')
        }) && line.spans.len() >= 2;
        if !is_field || line.width() <= width {
            lines.push(line);
            continue;
        }
        let mut spans = line.spans.into_iter();
        let label = spans.next().expect("checked above");
        let mut current = vec![label];
        let mut used = 0usize;
        for span in spans {
            let style = span.style;
            for word in span.content.split(' ') {
                let word = if word.chars().count() > room {
                    abbreviate(word, room)
                } else {
                    word.to_owned()
                };
                let size = Span::raw(word.as_str()).width();
                if used > 0 && used + 1 + size > room {
                    lines.push(Line::from(std::mem::replace(
                        &mut current,
                        vec![Span::raw(" ".repeat(FIELD_LABEL))],
                    )));
                    used = 0;
                }
                if used > 0 {
                    current.push(Span::styled(" ", style));
                    used += 1;
                }
                used += size;
                current.push(Span::styled(word, style));
            }
        }
        lines.push(Line::from(current));
    }
    Text::from(lines)
}

fn field(label: &str, value: &str, colors: Palette) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<14}"), muted(colors)),
        Span::styled(value.to_owned(), text(colors)),
    ])
}

/// The first line of a detail pane: the item name in text colour, then its
/// kind in muted. It replaces the old uppercase pane titles.
fn item_title(name: &str, kind: &str, colors: Palette) -> Line<'static> {
    Line::from(vec![
        Span::styled(name.to_owned(), text(colors)),
        Span::styled(format!("  {kind}"), muted(colors)),
    ])
}

fn heading(label: &str, colors: Palette) -> Line<'static> {
    Line::styled(label.to_owned(), muted(colors))
}

fn join(values: &[String]) -> String {
    if values.is_empty() {
        "—".into()
    } else {
        values.join(", ")
    }
}

fn status_color(status: &str, colors: Palette) -> Color {
    match status.to_ascii_lowercase().as_str() {
        "active" | "available" | "configured" | "connected" | "live" | "ready" | "running" => {
            colors.success
        }
        "failed" | "error" | "unavailable" => colors.error,
        _ => colors.warning,
    }
}

/// First row a list of `rows` visible rows shows so `selected` is on screen.
fn picker_first_row(selected: usize, rows: usize) -> usize {
    selected.saturating_sub(rows.saturating_sub(1))
}

/// Shortens the user's home to `~` so the meaningful end of a path fits.
fn home_relative(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && home != "/" => match path.strip_prefix(&home) {
            Some("") => "~".into(),
            Some(rest) if rest.starts_with('/') => format!("~{rest}"),
            _ => path.to_owned(),
        },
        _ => path.to_owned(),
    }
}

/// Cuts the middle of a value to `width` characters.
fn abbreviate(value: &str, width: usize) -> String {
    let characters = value.chars().collect::<Vec<_>>();
    if characters.len() <= width {
        return value.into();
    }
    if width == 0 {
        return String::new();
    }
    if width <= 2 {
        return "…".repeat(width);
    }
    let left = (width - 1) / 2;
    let right = width - left - 1;
    characters[..left]
        .iter()
        .chain(std::iter::once(&'…'))
        .chain(characters[characters.len() - right..].iter())
        .collect()
}

/// Cuts the end of a value to `width` characters.
fn abbreviate_end(value: &str, width: usize) -> String {
    let count = value.chars().count();
    if count <= width {
        return value.into();
    }
    if width == 0 {
        return String::new();
    }
    value
        .chars()
        .take(width - 1)
        .chain(std::iter::once('…'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROVIDER_TAGS: [&str; 9] = [
        "CLAUDE", "CODEX", "HERMES", "UNLOCK", "OPENCD", "ROUTER", "SHELL", "AGENT", "PI",
    ];
    use crate::data::{
        AgentRecord, CapabilityRecord, CapabilityToolkitRecord, LibrarySnapshot, ModelUsageRecord,
        ProviderRecord, RegistrySnapshot, RuleRecord, RuntimeRecord, SkillEntry,
    };
    use crate::theme::{ColorDepth, ColorMode, Preferences, RgbColor, TerminalProfile};
    use ratatui::{Terminal, backend::TestBackend};

    /// 2026-12-05T12:00:00Z.
    const CLOCK: f64 = 1_796_472_000.0;

    #[test]
    fn copied_text_has_no_padding_after_double_width_glyphs() {
        let rect = Rect::new(2, 1, 12, 1);
        let mut buffer = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 20, 3));
        buffer.set_string(2, 1, "東京 ok 🚀x", Style::default());
        let grid = capture_preview_grid(&buffer, rect);
        let mut selection = crate::selection::Selection::at(2, 1);
        selection.drag_to(13, 1, rect);
        assert_eq!(crate::selection::extract(&grid, &selection), "東京 ok 🚀x");
    }

    #[allow(clippy::too_many_arguments)]
    fn runtime(
        name: &str,
        title: Option<&str>,
        kind: &str,
        project: Option<&str>,
        status: &str,
        age_seconds: f64,
        order: f64,
        live: bool,
    ) -> RuntimeRecord {
        RuntimeRecord {
            archived_at: None,
            signal: None,
            seen_at: None,
            signal_stamp: None,
            external: None,
            source: Default::default(),
            id: format!("runtime-{name}"),
            name: name.into(),
            title: title.map(str::to_owned),
            kind: kind.into(),
            environment: "operator".into(),
            client: None,
            project: project.map(str::to_owned),
            mission: None,
            native_session: None,
            hermes_profile: None,
            rmux_session: name.into(),
            cwd: format!("/work/{name}"),
            status: status.into(),
            created_at: 1_000.0 - order,
            last_activity: CLOCK - age_seconds,
            tokens: 0,
            model_usage: Vec::new(),
            managed: true,
            live,
        }
    }

    /// The nine sessions of `screens.json`, newest first.
    fn screen_runtimes() -> Vec<RuntimeRecord> {
        let mut unlock = runtime(
            "unlock-notes",
            None,
            "hermes",
            None,
            "idle",
            3.0 * 3600.0,
            7.0,
            true,
        );
        unlock.hermes_profile = Some("unlock-agent".into());
        unlock.cwd = std::env::var("HOME").unwrap_or_else(|_| "/Users/test".into());
        let mut raycast = runtime(
            "raycast-audio",
            Some("Raycast audio routing"),
            "claude",
            Some("raycast"),
            "interrupted",
            86_400.0,
            8.0,
            false,
        );
        raycast.native_session = Some("claude-raycast".into());
        vec![
            runtime(
                "stripe-retries",
                Some("Fix Stripe webhook retries"),
                "claude",
                Some("mbc-api"),
                "working",
                10.0,
                0.0,
                true,
            ),
            runtime(
                "dusty-release",
                Some("Ship Dusty 1.2 release notes"),
                "claude",
                Some("dusty"),
                "complete",
                120.0,
                1.0,
                true,
            ),
            runtime(
                "agk-input",
                Some("AGK-TUI input thread rewrite"),
                "codex",
                Some("AGK-TUI"),
                "working",
                20.0,
                2.0,
                true,
            ),
            runtime(
                "nova-ep4",
                Some("Nova episode 4 shot list"),
                "hermes",
                Some("altreality"),
                "working",
                5.0,
                3.0,
                true,
            ),
            runtime(
                "inboxes",
                Some("Sort Agentik and MoonBase inboxes"),
                "claude",
                Some("email"),
                "idle",
                41.0 * 60.0,
                4.0,
                true,
            ),
            runtime(
                "video-ops",
                Some("video-ops mirror check"),
                "codex",
                Some("video-ops"),
                "working",
                30.0,
                5.0,
                true,
            ),
            runtime(
                "wave3",
                Some("Wave 3 checkpoint review"),
                "hermes",
                Some("Agentik-Hub"),
                "idle",
                2.0 * 3600.0,
                6.0,
                true,
            ),
            unlock,
            raycast,
        ]
    }

    fn provider(id: &str, name: &str, installed: bool, configured: bool) -> ProviderRecord {
        ProviderRecord {
            id: id.into(),
            name: name.into(),
            installed,
            configured,
            command: id.into(),
        }
    }

    /// A provider signal for the fixture rows (§11.1).
    fn signal(state: crate::data::SignalState, reason: &str, at: f64) -> crate::data::Signal {
        crate::data::Signal {
            state,
            reason: reason.into(),
            at,
            source: "claude".into(),
        }
    }

    /// The step-3 rows: Ship Dusty asks (2 m), a dead row with a stale
    /// question, the last hook per provider.
    fn signal_runtimes() -> Vec<RuntimeRecord> {
        use crate::data::SignalState;
        let mut runtimes = screen_runtimes();
        for runtime in &mut runtimes {
            match runtime.name.as_str() {
                "dusty-release" => {
                    runtime.signal = Some(signal(
                        SignalState::Waiting,
                        "allow Bash(git push)?",
                        CLOCK - 120.0,
                    ));
                    runtime.signal_stamp = Some(("claude".into(), CLOCK - 120.0));
                }
                "raycast-audio" => {
                    runtime.signal = Some(signal(
                        SignalState::Waiting,
                        "allow Edit(x)?",
                        CLOCK - 90_000.0,
                    ));
                }
                "nova-ep4" => runtime.signal_stamp = Some(("hermes".into(), CLOCK - 3_600.0)),
                _ => {}
            }
        }
        runtimes
    }

    /// Fix Stripe's turn end, read or unread.
    fn stripe_done(app: &mut App, read: bool) {
        let mut snapshot = app.snapshot.clone();
        for runtime in &mut snapshot.runtimes {
            if runtime.name == "stripe-retries" {
                runtime.signal = Some(signal(
                    crate::data::SignalState::Attention,
                    "done",
                    CLOCK - 5.0,
                ));
                runtime.signal_stamp = Some(("claude".into(), CLOCK - 5.0));
                runtime.seen_at = read.then_some(CLOCK);
            }
        }
        app.set_snapshot(snapshot);
    }

    fn fixture_snapshot() -> RegistrySnapshot {
        RegistrySnapshot {
            runtimes: signal_runtimes(),
            signal_columns: true,
            objects: vec![crate::data::ControlObject {
                id: "project-dusty".into(),
                environment: "operator".into(),
                kind: "project".into(),
                slug: "dusty".into(),
                name: "Dusty".into(),
                parent_id: None,
                status: "active".into(),
                path: Some("/Users/x/Projects/dusty".into()),
                metadata: serde_json::json!({}),
                created_at: 0.0,
                updated_at: 0.0,
            }],
            providers: vec![
                provider("hermes", "Hermes", true, true),
                provider("codex", "Codex", true, true),
                provider("claude", "Claude", true, true),
                provider("opencode", "OpenCode", false, false),
                provider("openrouter", "OpenRouter", true, false),
                provider("terminal", "Terminal", true, true),
                provider("unlock", "Unlock Agent", true, true),
            ],
            archived_count: 14,
            ..RegistrySnapshot::default()
        }
    }

    fn mcp_config(name: &str) -> Vec<crate::data::McpConfig> {
        vec![crate::data::McpConfig {
            source: "Claude".into(),
            file: "~/.claude.json".into(),
            key: format!("mcpServers.{name}"),
        }]
    }

    fn skill_source(letter: char, source: &str, path: &str) -> crate::data::SkillSource {
        crate::data::SkillSource {
            letter,
            source: source.into(),
            path: path.into(),
        }
    }

    /// The Library of §11.1.
    fn fixture_library() -> LibrarySnapshot {
        let mut mcp_servers: Vec<CapabilityRecord> = (0..31)
            .map(|index| CapabilityRecord {
                report: None,
                name: format!("server-{index:02}"),
                sources: vec!["Claude".into()],
                transport: "stdio".into(),
                status: if index < 3 { "disabled" } else { "configured" }.into(),
                toolkits: Vec::new(),
                configs: mcp_config(&format!("server-{index:02}")),
            })
            .collect();
        mcp_servers.push(CapabilityRecord {
            report: None,
            name: "Composio".into(),
            sources: vec!["Composio".into()],
            transport: "CLI · link/tools list".into(),
            status: "connected".into(),
            toolkits: vec![
                CapabilityToolkitRecord {
                    name: "discordbot".into(),
                    status: "active".into(),
                    connections: 2,
                },
                CapabilityToolkitRecord {
                    name: "youtube".into(),
                    status: "expired".into(),
                    connections: 1,
                },
            ],
            configs: mcp_config("composio"),
        });
        // §11.1: three connected, one failed, one needing a sign-in, one
        // connected report older than 7 days, the rest none.
        let report = |outcome, at| {
            Some(crate::data::McpReport {
                outcome,
                at,
                source: "Claude Code".into(),
            })
        };
        for (index, server) in mcp_servers.iter_mut().enumerate() {
            use crate::data::McpOutcome;
            server.report = match index {
                3..=5 => report(McpOutcome::Connected, CLOCK - 180.0),
                6 => report(McpOutcome::Failed, CLOCK - 300.0),
                7 => report(McpOutcome::NeedsAuth, CLOCK - 600.0),
                9 => report(McpOutcome::Connected, CLOCK - 8.0 * 86_400.0),
                _ => None,
            };
        }
        let mut skills: Vec<SkillEntry> = (0..100)
            .map(|index| SkillEntry {
                name: format!("skill-{index:03}"),
                sources: vec![skill_source('C', "claude", "~/.claude/skills/x/SKILL.md")],
                description: None,
            })
            .collect();
        for name in ["release", "review", "writing"] {
            skills.push(SkillEntry {
                name: name.into(),
                sources: vec![
                    skill_source('C', "claude", &format!("~/.claude/skills/{name}/SKILL.md")),
                    skill_source('X', "codex", &format!("~/.codex/skills/{name}/SKILL.md")),
                    skill_source('H', "hermes", &format!("~/.hermes/skills/{name}/SKILL.md")),
                ],
                description: (name == "writing").then(|| "Plain, specific prose".into()),
            });
        }
        skills.push(SkillEntry {
            name: "composio-cli".into(),
            sources: vec![
                skill_source('C', "claude", "~/.claude/skills/composio-cli/SKILL.md"),
                skill_source('X', "codex", "~/.codex/skills/composio/cli/SKILL.md"),
            ],
            description: None,
        });
        skills.sort_by(|left, right| left.name.cmp(&right.name));
        let rules = [
            "English for all work",
            "No emoji",
            "Absolute paths",
            "Hairlines",
        ]
        .iter()
        .enumerate()
        .map(|(index, title)| RuleRecord {
            id: format!("rule-{index}"),
            title: (*title).into(),
            content: format!("{title}."),
            providers: vec!["*".into()],
            enabled: true,
            source: "operator".into(),
        })
        .collect();
        LibrarySnapshot {
            agents: vec![AgentRecord {
                id: "research-agent".into(),
                name: "Research Agent".into(),
                version: "1.0.0".into(),
                description: String::new(),
                scope: vec!["operator".into()],
                runtime: "hermes".into(),
                profile: Some("research".into()),
                os: Vec::new(),
                catalog_path: "/catalog/research-agent".into(),
                runtime_name: "operator-research-agent".into(),
                runtime_id: None,
                status: "not-started".into(),
                live: false,
                available: true,
            }],
            os_packages: Vec::new(),
            mcp_servers,
            skills,
            rules,
            warnings: Vec::new(),
            read_at: CLOCK - 120.0,
        }
    }

    /// Three archived sessions: a resumable Claude, a shell, a Hermes with
    /// a profile.
    fn fixture_archived() -> Vec<RuntimeRecord> {
        let mut claude = runtime(
            "raycast-old",
            Some("Raycast audio routing"),
            "claude",
            Some("raycast"),
            "archived",
            3.0 * 86_400.0,
            1.0,
            false,
        );
        claude.native_session = Some("4f1c".into());
        claude.archived_at = Some(CLOCK - 3.0 * 86_400.0);
        let mut shell = runtime(
            "probe-shell",
            None,
            "shell",
            None,
            "archived",
            4.0 * 86_400.0,
            2.0,
            false,
        );
        shell.archived_at = Some(CLOCK - 4.0 * 86_400.0);
        let mut hermes = runtime(
            "research-notes",
            Some("Research notes"),
            "hermes",
            None,
            "archived",
            5.0 * 86_400.0,
            3.0,
            false,
        );
        hermes.hermes_profile = Some("research".into());
        hermes.archived_at = Some(CLOCK - 5.0 * 86_400.0);
        vec![claude, shell, hermes]
    }

    /// The screen-1 pane text, as a captured preview.
    fn pane_text() -> Vec<String> {
        [
            "⏺ Update(docs/releases/1.2.md)",
            "  ⎿  Updated with 18 additions and 2 removals",
            "",
            "⏺ Bash(git push origin main --tags)",
            "╭──────────────────────────────╮",
            "│ Bash command                 │",
            "╰──────────────────────────────╯",
        ]
        .iter()
        .map(|line| (*line).to_owned())
        .collect()
    }

    fn test_app_redesign(theme: Theme, mode: Mode) -> App {
        let mut app = App::new(Preferences::default());
        app.clock = Some(CLOCK);
        app.host_label = "OLED".into();
        app.home = "/Users/x".into();
        app.theme = theme;
        app.committed_theme = theme;
        app.preferences.theme = theme;
        app.preferences.last_agent = Some("claude".into());
        app.terminal = TerminalProfile {
            background: Some(if theme == Theme::AgentikLight {
                RgbColor(0xF6, 0xF5, 0xF3)
            } else {
                RgbColor(0x0B, 0x0B, 0x0C)
            }),
            foreground: None,
            depth: ColorDepth::TrueColor,
        };
        app.set_snapshot(fixture_snapshot());
        app.set_library(fixture_library());
        app.set_archived(fixture_archived());
        app.select_next();
        if mode == Mode::Terminal {
            app.mode = Mode::Terminal;
            app.focus = Focus::Detail;
        }
        let now = Instant::now();
        app.data = DataSource::Fresh {
            at: now
                .checked_sub(std::time::Duration::from_secs(1))
                .unwrap_or(now),
        };
        app.health
            .key_to_pane
            .push(now, std::time::Duration::from_millis(4));
        app.health
            .key_to_pane
            .push(now, std::time::Duration::from_millis(9));
        app.health
            .frame
            .push(now, std::time::Duration::from_millis(4));
        app
    }

    /// The fixture with every signal cleared: the step-2 screens, where
    /// nobody needs you (screen 1b).
    fn quiet(mut app: App) -> App {
        let mut snapshot = app.snapshot.clone();
        for runtime in &mut snapshot.runtimes {
            runtime.signal = None;
        }
        app.set_snapshot(snapshot);
        app
    }

    fn render_buffer(
        app: &mut App,
        width: u16,
        height: u16,
        preview: SessionPreview<'_>,
    ) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, app, preview)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn row(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    fn screen(buffer: &Buffer) -> String {
        (0..buffer.area.height)
            .map(|y| row(buffer, y))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render(mut app: App, width: u16, height: u16) -> String {
        screen(&render_buffer(
            &mut app,
            width,
            height,
            SessionPreview::Unavailable(None),
        ))
    }

    /// Column of the first cell of `needle` on row `y`.
    fn column_of(buffer: &Buffer, y: u16, needle: &str) -> Option<u16> {
        let first = needle.chars().next()?.to_string();
        (0..buffer.area.width).find(|x| {
            buffer[(*x, y)].symbol() == first
                && needle.chars().enumerate().all(|(offset, character)| {
                    x + (offset as u16) < buffer.area.width
                        && buffer[(x + offset as u16, y)].symbol() == character.to_string()
                })
        })
    }

    fn row_of(buffer: &Buffer, needle: &str) -> Option<u16> {
        (0..buffer.area.height).find(|y| row(buffer, *y).contains(needle))
    }

    /// The rounded overlay box. The mirrored pane may draw its own boxes,
    /// so corners inside the pane rect are skipped.
    fn overlay_rect(buffer: &Buffer) -> Option<Rect> {
        let area = buffer.area;
        let pane = layout::frame_layout(
            Size::new(area.width, area.height),
            View::Sessions,
            Mode::Control,
            Focus::List,
            true,
            false,
        )
        .pane;
        let (left, top) = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .find(|(x, y)| buffer[(*x, *y)].symbol() == "╭" && !pane.contains((*x, *y).into()))?;
        let right = (left..area.width).find(|x| buffer[(*x, top)].symbol() == "╮")?;
        let bottom = (top..area.height).find(|y| buffer[(left, *y)].symbol() == "╰")?;
        Some(Rect::new(left, top, right - left + 1, bottom - top + 1))
    }

    fn role_set(colors: Palette) -> Vec<Color> {
        vec![
            colors.background,
            colors.surface,
            colors.surface_alt,
            colors.text,
            colors.text_muted,
            colors.accent,
            colors.accent_alt,
            colors.selection_bg,
            colors.selection_text,
            colors.border,
            colors.border_focused,
            colors.success,
            colors.warning,
            colors.error,
            colors.info,
            colors.faint,
            colors.hairline,
            colors.chip_bg,
            colors.chip_fg,
            Color::Reset,
        ]
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Screen {
        Home,
        /// 1b: the two signals cleared, nobody waiting.
        HomeQuiet,
        Typing,
        /// 2b: Fix Stripe's turn end unread.
        Unread,
        /// 7: data three seconds late.
        Late,
        /// 9: the first frame from the saved snapshot.
        Cached,
        /// 9b: the first frame with no saved snapshot.
        NoCache,
        Launcher,
        LauncherName,
        Palette,
        PaletteQuery,
        Library,
        Skills,
        Settings,
        SettingsMidnight,
        Archive,
    }

    const SCREENS: [Screen; 16] = [
        Screen::Home,
        Screen::HomeQuiet,
        Screen::Typing,
        Screen::Unread,
        Screen::Late,
        Screen::Cached,
        Screen::NoCache,
        Screen::Launcher,
        Screen::LauncherName,
        Screen::Palette,
        Screen::PaletteQuery,
        Screen::Library,
        Screen::Skills,
        Screen::Settings,
        Screen::SettingsMidnight,
        Screen::Archive,
    ];

    fn screen_app(which: Screen, theme: Theme) -> App {
        let mode = if which == Screen::Typing {
            Mode::Terminal
        } else {
            Mode::Control
        };
        let mut app = test_app_redesign(theme, mode);
        let key =
            |code| crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
        match which {
            Screen::Home => {}
            Screen::HomeQuiet => app = quiet(app),
            Screen::Typing => {
                // Typing into Fix Stripe, whose turn end was just read.
                app.select_index(0);
                stripe_done(&mut app, true);
            }
            Screen::Unread => stripe_done(&mut app, false),
            Screen::Late => {
                let now = Instant::now();
                app.data = DataSource::Fresh {
                    at: now
                        .checked_sub(std::time::Duration::from_secs(3))
                        .unwrap_or(now),
                };
            }
            Screen::Cached => {
                app.data = DataSource::Cached {
                    saved_at: CLOCK - 240.0,
                };
            }
            Screen::NoCache => {
                app.set_snapshot(RegistrySnapshot::default());
                app.data = DataSource::None;
            }
            Screen::Launcher | Screen::LauncherName => {
                crate::input::handle_key_for_layout(
                    &mut app,
                    key(crossterm::event::KeyCode::Char('n')),
                    true,
                    false,
                );
                if which == Screen::LauncherName {
                    crate::input::handle_key_for_layout(
                        &mut app,
                        key(crossterm::event::KeyCode::Char('c')),
                        true,
                        false,
                    );
                }
            }
            Screen::Palette | Screen::PaletteQuery => {
                app.overlay = Overlay::Palette {
                    query: if which == Screen::PaletteQuery {
                        "dus".into()
                    } else {
                        String::new()
                    },
                    selected: 0,
                }
            }
            Screen::Library => app.set_view(View::Mcp),
            Screen::Skills => app.set_view(View::Skills),
            Screen::Settings | Screen::SettingsMidnight => {
                if which == Screen::SettingsMidnight {
                    app.theme = Theme::Midnight;
                    app.committed_theme = Theme::Midnight;
                    app.preferences.theme = Theme::Midnight;
                }
                crate::input::open_settings(&mut app, SettingsRow::Theme, false);
            }
            Screen::Archive => app.set_view(View::Archive),
        }
        app
    }

    // ------------------------------------------------------- step 3

    #[test]
    fn needs_you_rows_show_the_signal_age_and_a_warn_reason() {
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            let colors = theme.palette();
            // Unselected: Fix Stripe is selected, Ship Dusty asks.
            let mut app = test_app_redesign(theme, Mode::Control);
            app.select_index(0);
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
            let dusty = row_of(&buffer, "Ship Dusty").unwrap();
            assert_eq!(buffer[(1, dusty)].symbol(), "◆");
            assert_eq!(buffer[(1, dusty)].fg, colors.warning);
            // The age is of the signal (2 m), not of the last output.
            let list = row(&buffer, dusty).chars().take(49).collect::<String>();
            assert!(list.trim_end().ends_with("2m"), "{list}");
            let asks = column_of(&buffer, dusty + 1, "asks: allow Bash(git push)?").unwrap();
            assert_eq!(buffer[(asks, dusty + 1)].fg, colors.warning);
            let provider = column_of(&buffer, dusty + 1, "CLAUDE").unwrap();
            assert_ne!(buffer[(provider, dusty + 1)].fg, colors.warning);

            // One-line rows keep the glyph, the age and the warn reason.
            let mut app = test_app_redesign(theme, Mode::Control);
            app.preferences.row_lines = crate::theme::RowLines::One;
            app.select_index(0);
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
            let dusty = row_of(&buffer, "Ship Dusty").unwrap();
            assert_eq!(buffer[(1, dusty)].symbol(), "◆");
            let list = row(&buffer, dusty).chars().take(49).collect::<String>();
            assert!(list.trim_end().ends_with("2m"), "{list}");
            let asks = column_of(&buffer, dusty, "asks: ").expect("the asks word");
            assert_eq!(buffer[(asks, dusty)].fg, colors.warning);
            // The word survives the compact width too, for both signals.
            for (size, needle) in [((48, 27), "asks: "), ((120, 30), "asks: ")] {
                let mut app = test_app_redesign(theme, Mode::Control);
                app.preferences.row_lines = crate::theme::RowLines::One;
                app.select_index(0);
                let buffer =
                    render_buffer(&mut app, size.0, size.1, SessionPreview::Unavailable(None));
                let found = (0..size.1).find_map(|y| column_of(&buffer, y, needle).map(|x| (x, y)));
                let (x, y) = found.unwrap_or_else(|| panic!("{needle} at {size:?}"));
                assert_eq!(buffer[(x, y)].fg, colors.warning, "{needle} at {size:?}");
            }
        }
    }

    #[test]
    fn pane_header_names_a_failed_turn_as_failed() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let mut snapshot = app.snapshot.clone();
        for runtime in &mut snapshot.runtimes {
            if runtime.name == "dusty-release" {
                runtime.signal = Some(signal(
                    crate::data::SignalState::Attention,
                    "failed: tests red in api/payments",
                    CLOCK - 60.0,
                ));
            }
        }
        app.set_snapshot(snapshot);
        app.select_index(1);
        // Wide enough for the word beside the name and the place.
        let buffer = render_buffer(
            &mut app,
            160,
            30,
            SessionPreview::Captured(&["$ ".to_owned()]),
        );
        let all = (0..30)
            .map(|y| row(&buffer, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("◆ failed"), "{all}");
        assert!(!all.contains("◆ done"), "{all}");
    }

    #[test]
    fn palette_needs_you_rows_draw_the_glyph_in_warn() {
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            // Two sessions need you; the first palette row is selected.
            let mut app = screen_app(Screen::Unread, theme);
            app.overlay = Overlay::Palette {
                query: String::new(),
                selected: 0,
            };
            let colors = app.palette();
            for (width, height) in [(120u16, 30u16), (48, 27)] {
                let buffer =
                    render_buffer(&mut app, width, height, SessionPreview::Unavailable(None));
                let group = (0..height)
                    .find(|y| row(&buffer, *y).contains("Needs you"))
                    .expect("Needs you group");
                let unselected = group + 2;
                let x = column_of(&buffer, unselected, "◆").expect("second needs-you row");
                let cell = &buffer[(x, unselected)];
                assert_ne!(cell.bg, colors.selection_bg, "{width}x{height}");
                assert_eq!(cell.fg, colors.warning, "{width}x{height} {theme:?}");
            }
        }
    }

    #[test]
    fn space_hint_appears_only_when_someone_needs_you() {
        let app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let output = render(app, 120, 30);
        let hint = output.lines().last().unwrap().to_owned();
        assert!(hint.contains("⏎ type   space next ◆   n new"), "{hint}");
        let calm = quiet(test_app_redesign(Theme::AgentikDark, Mode::Control));
        let output = render(calm, 120, 30);
        let hint = output.lines().last().unwrap().to_owned();
        assert!(!hint.contains("space"), "{hint}");
        assert!(hint.contains("⏎ type   n new"), "{hint}");
        // The key sheet always lists it.
        let sheet = key_sheet_lines(Theme::AgentikDark.palette(), None)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(sheet.contains("space"), "{sheet}");
        assert!(
            sheet.contains("Jump to the next session that needs you, wrapping"),
            "{sheet}"
        );
    }

    #[test]
    fn data_badge_shows_only_when_late_or_cached() {
        let now = Instant::now();
        let ago = |seconds: u64| {
            now.checked_sub(std::time::Duration::from_secs(seconds))
                .unwrap_or(now)
        };
        assert_eq!(data_age(DataSource::Fresh { at: ago(1) }, now, CLOCK), None);
        assert_eq!(
            data_age(DataSource::Fresh { at: ago(3) }, now, CLOCK).as_deref(),
            Some("3s")
        );
        assert_eq!(
            data_age(DataSource::Fresh { at: ago(75) }, now, CLOCK).as_deref(),
            Some("1m")
        );
        assert_eq!(
            data_age(
                DataSource::Cached {
                    saved_at: CLOCK - 240.0
                },
                now,
                CLOCK
            )
            .as_deref(),
            Some("4m")
        );
        assert_eq!(data_age(DataSource::None, now, CLOCK), None);
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        assert_eq!(data_badge(&app), None);
        app.data = DataSource::Cached {
            saved_at: CLOCK - 240.0,
        };
        assert_eq!(data_badge(&app).as_deref(), Some("data 4m"));
    }

    #[test]
    fn still_reading_status_stays_readable_on_the_compact_line() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.data = DataSource::Cached {
            saved_at: CLOCK - 240.0,
        };
        app.status = Some(crate::input::STILL_READING.into());
        let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Unavailable(None));
        let hint = row(&buffer, 26);
        assert!(hint.contains("Still reading…"), "{hint}");
        assert_eq!(hint.matches('…').count(), 1, "{hint}");
        assert!(hint.trim_end().ends_with("data 4m"), "{hint}");
        // Wide, it is never elided in the middle either.
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let wide = row(&buffer, 29);
        assert!(wide.contains("Still reading"), "{wide}");
    }

    #[test]
    fn health_data_wraps_instead_of_cutting_when_rmux_is_retrying_or_reconnected() {
        for setup in 0..2 {
            let mut app = screen_app(Screen::Settings, Theme::AgentikDark);
            if setup == 0 {
                app.health.refresh_failures = 3;
                app.data = DataSource::Cached {
                    saved_at: CLOCK - 7_200.0,
                };
            } else {
                app.health.recovered_at = Some(Instant::now());
            }
            // Health, scrolled into view with `s`.
            crate::input::open_settings(&mut app, SettingsRow::Agents, true);
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
            let all = (0..30)
                .map(|y| row(&buffer, y))
                .collect::<Vec<_>>()
                .join("\n");
            let heading = row_of(&buffer, "Health").expect("Health");
            let data = format!(
                "{}\n{}",
                row(&buffer, heading + 1),
                row(&buffer, heading + 2)
            );
            for piece in ["RMUX ", "key to pane", "frame ", "dropped keys"] {
                assert!(data.contains(piece), "{piece} (setup {setup}):\n{all}");
            }
            assert!(!data.contains('…'), "setup {setup}:\n{all}");
            assert!(all.contains("Signals"), "{all}");
        }
    }

    #[test]
    fn health_names_the_last_hook_per_provider() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        assert_eq!(
            health_signals_line(&app),
            "claude 2m ago · codex never · hermes 1h ago"
        );
        // A subagent source counts for its provider; the newest wins.
        let mut snapshot = app.snapshot.clone();
        snapshot.runtimes[0].signal_stamp = Some(("claude/reviewer".into(), CLOCK - 30.0));
        snapshot.runtimes[1].signal_stamp = Some(("codex".into(), CLOCK - 600.0));
        app.set_snapshot(snapshot);
        let line = health_signals_line(&app);
        assert!(line.starts_with("claude "), "{line}");
        assert!(!line.contains("claude 2m ago"), "{line}");
        assert!(line.contains("codex 10m ago"), "{line}");
        // A database the migration has not reached: not checked.
        let mut snapshot = app.snapshot.clone();
        snapshot.signal_columns = false;
        app.set_snapshot(snapshot);
        assert_eq!(health_signals_line(&app), "not checked");
    }

    #[test]
    fn health_rmux_word_follows_failures_and_recovery() {
        let now = Instant::now();
        let mut health = crate::model::HealthCounters::default();
        assert_eq!(health_rmux_word(&health, now), "linked");
        health.refresh_failures = 1;
        assert_eq!(health_rmux_word(&health, now), "retrying · 1 failure");
        health.refresh_failures = 2;
        assert_eq!(health_rmux_word(&health, now), "retrying · 2 failures");
        health.refresh_failures = 0;
        health.recovered_at = now.checked_sub(std::time::Duration::from_secs(10));
        assert_eq!(health_rmux_word(&health, now), "reconnected 10s ago");
        health.recovered_at = now.checked_sub(std::time::Duration::from_secs(61));
        assert_eq!(health_rmux_word(&health, now), "linked");
    }

    #[test]
    fn first_frame_draws_the_cached_snapshot_with_its_age() {
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            let colors = theme.palette();
            let mut app = screen_app(Screen::Cached, theme);
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
            let all = screen(&buffer);
            assert!(all.contains("Fix Stripe webhook retries"), "{all}");
            assert!(row(&buffer, 0).contains("● 4 working"), "{all}");
            let hint = row(&buffer, 29);
            assert!(hint.ends_with("data 4m"), "{hint}");
            let badge = column_of(&buffer, 29, "data 4m").unwrap();
            assert_eq!(buffer[(badge, 29)].fg, colors.warning);
            assert!(!all.contains("Refresh failed"), "{all}");
            // Health says where the rows come from.
            assert!(health_data_line(&app, Instant::now()).starts_with("cached · 4m old"));
            // Without a cache: "Reading sessions…" and no counts.
            let mut app = screen_app(Screen::NoCache, theme);
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
            assert!(screen(&buffer).contains("Reading sessions…"));
            // RMUX is linked; AGK has not read yet. Never `offline`.
            assert!(!screen(&buffer).contains("offline"), "{}", screen(&buffer));
            assert!(!row(&buffer, 0).contains("idle"), "{}", row(&buffer, 0));
            assert_eq!(
                health_data_line(&app, Instant::now()).split("   ").next(),
                Some("not read yet")
            );
        }
    }

    fn shared_assertions(which: Screen, app: &App, buffer: &Buffer, width: u16, height: u16) {
        let label = format!("{which:?} {width}x{height} {:?}", app.theme);
        let compact = width < 72;
        let header = row(buffer, 0);
        // A1
        assert!(header.starts_with(" agk"), "{label}: {header}");
        if compact {
            // Step 4c: the short labels of the four tabs.
            assert!(
                header.contains("Ses   Proj   Lib   Prov"),
                "{label}: {header}"
            );
        } else {
            for name in ["Sessions", "Projects", "Library", "Providers"] {
                assert!(header.contains(name), "{label}: {header}");
            }
        }
        // A2
        let hint = row(buffer, height - 1);
        let chip = hint.trim_start();
        assert!(
            chip.starts_with("LIST ") || chip.starts_with("TYPING "),
            "{label}: {hint}"
        );
        let frame_layout = app.frame_layout(Size::new(width, height));
        let pane = (app.view == View::Sessions && frame_layout.detail.width > 0)
            .then_some(frame_layout.pane);
        let overlay = overlay_rect(buffer);
        let inside = |x: u16, y: u16| {
            pane.is_some_and(|pane| pane.contains((x, y).into()))
                || overlay.is_some_and(|rect| rect.contains((x, y).into()))
        };
        // The vertical line: the list's hairline, or the rail's line.
        let hairline_x = frame_layout
            .hairline
            .or(frame_layout.rail)
            .map(|rect| rect.x);
        // An overlay box keeps one blank row off both rules.
        if let Some(rect) = overlay {
            assert!(
                rect.y >= 3 && rect.bottom() <= height - 3,
                "{label}: overlay {rect:?} touches a rule"
            );
        }
        // A3 (V1): full-width hairlines on rows 1 and h-2, joined to the
        // vertical line with ┬ and ┴ where it meets them.
        for (y, joint) in [(1, "┬"), (height - 2, "┴")] {
            for x in 0..width {
                if overlay.is_some_and(|rect| rect.contains((x, y).into())) {
                    continue;
                }
                let symbol = buffer[(x, y)].symbol();
                if symbol == joint {
                    assert_eq!(Some(x), hairline_x, "{label}: joint at {x},{y}");
                } else {
                    assert_eq!(symbol, "─", "{label}: row {y} at {x}");
                }
            }
        }
        for y in 0..height {
            for x in 0..width {
                let symbol = buffer[(x, y)].symbol();
                // A4
                assert!(
                    !["┌", "┐", "└", "┘", "├", "┤", "═"].contains(&symbol),
                    "{label}: box glyph at {x},{y}"
                );
                if symbol == "─" {
                    assert!(
                        inside(x, y) || y == 1 || y == height - 2,
                        "{label}: rule at {x},{y}"
                    );
                }
                if symbol == "│" {
                    assert!(
                        inside(x, y) || Some(x) == hairline_x,
                        "{label}: stray rule at {x},{y}"
                    );
                }
                // A8: no one-off colours outside the role set.
                if !pane.is_some_and(|pane| pane.contains((x, y).into())) {
                    let roles = role_set(app.palette());
                    let cell = &buffer[(x, y)];
                    for color in [cell.fg, cell.bg] {
                        if matches!(color, Color::Rgb(..)) {
                            assert!(
                                roles.contains(&color),
                                "{label}: colour {color:?} at {x},{y}"
                            );
                        }
                    }
                }
            }
            // A5 and A6
            let text = (0..width)
                .filter(|x| !pane.is_some_and(|pane| pane.contains((*x, y).into())))
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>();
            assert!(!text.contains('▶'), "{label}: arrow on row {y}");
            for word in text.split(|character: char| !character.is_ascii_alphanumeric()) {
                let shouting = word.len() >= 4 && word.chars().all(|c| c.is_ascii_uppercase());
                if shouting {
                    assert!(
                        ["LIST", "TYPING", "RMUX", "OLED", "SKILL"].contains(&word)
                            // Provider tags: small fixed labels (STEP4-SPEC §2).
                            || PROVIDER_TAGS.contains(&word),
                        "{label}: uppercase {word:?} on row {y}"
                    );
                }
            }
        }
        // A9: every ◆ outside the pane is warn (a selected row takes the
        // selection colours), and ◆ shows only when a live session needs
        // you. The hint label `next ◆` is muted by design.
        let needs_you = app
            .snapshot
            .runtimes
            .iter()
            .any(|runtime| app.row_state_of(runtime).kind == StateKind::NeedsYou);
        let colors = app.palette();
        let palette_left = matches!(app.overlay, Overlay::Palette { .. })
            .then(|| (0..height).find_map(|y| column_of(buffer, y, "Needs you")))
            .flatten();
        for y in 0..height.saturating_sub(1) {
            for x in 0..width {
                if buffer[(x, y)].symbol() != "◆"
                    || pane.is_some_and(|pane| pane.contains((x, y).into()))
                {
                    continue;
                }
                assert!(needs_you, "{label}: ◆ at {x},{y} with nobody waiting");
                // The palette's `Needs you` rows follow the same rule; the
                // screen behind an overlay is dimmed and not checked.
                let in_palette = palette_left.is_some_and(|left| x >= left && y > 0)
                    && overlay.is_none_or(|rect| rect.contains((x, y).into()));
                if app.overlay == Overlay::None || in_palette {
                    let cell = &buffer[(x, y)];
                    assert!(
                        cell.fg == colors.warning || cell.bg == colors.selection_bg,
                        "{label}: ◆ at {x},{y} is {:?}",
                        cell.fg
                    );
                }
            }
        }
        if !needs_you {
            assert!(!row(buffer, height - 1).contains("next ◆"), "{label}");
            assert!(!row(buffer, 0).contains("needs you"), "{label}");
        }
        // A7
        if app.overlay == Overlay::None {
            let accent = app.palette().accent;
            let mut runs = 0;
            let mut previous = false;
            for x in 0..width {
                let current = buffer[(x, 0)].fg == accent && buffer[(x, 0)].symbol().trim() != "";
                if current && !previous {
                    runs += 1;
                }
                previous = current || (previous && buffer[(x, 0)].symbol() == " " && false);
            }
            // The active view stays lit while typing too (V3c).
            assert_eq!(runs, 1, "{label}: accent runs in the header");
        }
    }

    #[test]
    fn redesign_screens_render() {
        let text = pane_text();
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            for which in SCREENS {
                for (width, height) in [(120u16, 30u16), (48, 27)] {
                    let mut app = screen_app(which, theme);
                    let buffer =
                        render_buffer(&mut app, width, height, SessionPreview::Captured(&text));
                    shared_assertions(which, &app, &buffer, width, height);
                    let colors = app.palette();
                    if width == 120 {
                        screen_checks(which, &app, &buffer, colors);
                    } else {
                        compact_screen_checks(which, &app, &buffer);
                    }
                    if width == 48 && which == Screen::Home {
                        compact_checks(&buffer, colors, theme, &text);
                    }
                }
            }
        }
    }

    /// The snapshot file stem for a screen: `{n}-{screen}`.
    fn screen_name(which: Screen) -> &'static str {
        match which {
            Screen::Home => "1-home",
            Screen::HomeQuiet => "1b-home-quiet",
            Screen::Typing => "2-typing",
            Screen::Unread => "2b-unread",
            Screen::Launcher => "3-launcher",
            Screen::LauncherName => "3b-launcher-name",
            Screen::Palette => "4-palette",
            Screen::PaletteQuery => "4b-palette-query",
            Screen::Library => "5-library-mcp",
            Screen::Skills => "5b-library-skills",
            Screen::Settings => "6-settings",
            Screen::SettingsMidnight => "6b-settings-midnight",
            Screen::Late => "7-data-late",
            Screen::Cached => "7b-data-cached",
            Screen::NoCache => "7c-no-cache",
            Screen::Archive => "8-archive",
        }
    }

    /// Writes `{stem}-{w}x{h}-{dark|light}.txt` for each screen at 120x30
    /// and 48x27. `quiet` clears every signal first (the step-1 and step-2
    /// screens, from before needs-you existed).
    fn write_snapshots(directory: &str, screens: &[(Screen, &str)], quiet_signals: bool) {
        std::fs::create_dir_all(directory).unwrap();
        let text = pane_text();
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            for (which, stem) in screens {
                for (width, height) in [(120u16, 30u16), (48, 27)] {
                    let mut app = screen_app(*which, theme);
                    if quiet_signals {
                        app = quiet(app);
                    }
                    // The real first frame has no pane to mirror.
                    let preview = if *which == Screen::NoCache {
                        SessionPreview::Unavailable(None)
                    } else {
                        SessionPreview::Captured(&text)
                    };
                    let buffer = render_buffer(&mut app, width, height, preview);
                    let shade = if theme == Theme::AgentikLight {
                        "light"
                    } else {
                        "dark"
                    };
                    let name = format!("{directory}/{stem}-{width}x{height}-{shade}.txt");
                    std::fs::write(name, screen(&buffer) + "\n").unwrap();
                }
            }
        }
    }

    /// Text renders of every step-3 screen, for review:
    /// `AGK_WRITE_SNAPSHOTS=<dir> cargo test -- --ignored write_step3_snapshots`.
    #[test]
    #[ignore = "writes files; run on demand"]
    fn write_step3_snapshots() {
        let Ok(directory) = std::env::var("AGK_WRITE_SNAPSHOTS") else {
            return;
        };
        let screens = SCREENS.map(|which| (which, screen_name(which)));
        write_snapshots(&directory, &screens, false);
    }

    /// The step-2 screens in today's frame, nobody waiting:
    /// `AGK_WRITE_SNAPSHOTS=<dir> cargo test -- --ignored write_step2_snapshots`.
    #[test]
    #[ignore = "writes files; run on demand"]
    fn write_step2_snapshots() {
        let Ok(directory) = std::env::var("AGK_WRITE_SNAPSHOTS") else {
            return;
        };
        let screens = [
            Screen::HomeQuiet,
            Screen::Typing,
            Screen::Launcher,
            Screen::LauncherName,
            Screen::Palette,
            Screen::PaletteQuery,
            Screen::Library,
            Screen::Skills,
            Screen::Settings,
            Screen::SettingsMidnight,
            Screen::Archive,
        ]
        .map(|which| {
            let stem = if which == Screen::HomeQuiet {
                "1-home"
            } else {
                screen_name(which)
            };
            (which, stem)
        });
        write_snapshots(&directory, &screens, true);
    }

    /// The step-1 screens in today's frame, nobody waiting:
    /// `AGK_WRITE_SNAPSHOTS=<dir> cargo test -- --ignored write_step1_snapshots`.
    #[test]
    #[ignore = "writes files; run on demand"]
    fn write_step1_snapshots() {
        let Ok(directory) = std::env::var("AGK_WRITE_SNAPSHOTS") else {
            return;
        };
        let screens = [
            (Screen::HomeQuiet, "1-home"),
            (Screen::Typing, "2-typing"),
            (Screen::Launcher, "3-picker"),
            (Screen::Palette, "4-palette"),
            (Screen::Library, "5-library"),
            (Screen::Settings, "6-settings"),
            (Screen::HomeQuiet, "7-compact-home"),
        ];
        write_snapshots(&directory, &screens, true);
    }

    fn compact_screen_checks(which: Screen, app: &App, buffer: &Buffer) {
        let all = screen(buffer);
        let height = buffer.area.height;
        let header = row(buffer, 0);
        let hint = row(buffer, height - 1);
        match which {
            Screen::Home => {
                assert!(header.contains("◆ 1  ● 4  ○ 3"), "{header}");
                assert!(all.contains('◆') && all.contains("asks:"), "{all}");
                assert!(hint.contains("⏎ type   space next ◆   n new"), "{hint}");
            }
            Screen::HomeQuiet => {
                assert!(!all.contains('◆'), "{all}");
                assert!(!hint.contains("space next"), "{hint}");
            }
            Screen::Typing => assert!(header.contains("◆ 1"), "{header}"),
            Screen::Unread => assert!(header.contains("◆ 2"), "{header}"),
            Screen::Late => {
                // Screen 7.
                assert!(
                    header.contains("Ses   Proj") && header.contains("◆ 1"),
                    "{header}"
                );
                assert!(hint.contains("space next ◆   n new"), "{hint}");
                assert!(hint.ends_with("data 3s"), "{hint}");
            }
            Screen::Cached => assert!(hint.ends_with("data 4m"), "{hint}"),
            Screen::NoCache => assert!(all.contains("Reading sessions…"), "{all}"),
            Screen::Palette => {
                let waiting = row(buffer, row_of(buffer, "◆ Ship").expect("needs you row"));
                assert!(
                    waiting.trim_end_matches(['│', ' ']).ends_with("2m"),
                    "{waiting}"
                );
            }
            Screen::Launcher | Screen::LauncherName => {
                let rect = overlay_rect(buffer).expect("launcher");
                assert_eq!(rect.width, 46);
                // One blank row off each rule (rows 1 and h-2).
                assert!(rect.y >= 3 && rect.bottom() <= height - 3, "{rect:?}");
                for kind in SessionKind::ALL {
                    assert!(all.contains(kind.label()), "{}\n{all}", kind.label());
                }
                if which == Screen::Launcher {
                    assert!(all.contains("local · no cloud"), "{all}");
                }
            }
            Screen::Library => {
                let sections = row(buffer, 2);
                assert!(sections.contains("Agents 1  OS 0  MCP 32"), "{sections}");
            }
            Screen::Settings => {
                assert!(overlay_rect(buffer).is_some(), "{all}");
                let Overlay::Settings(state) = &app.overlay else {
                    panic!("Settings")
                };
                assert_eq!(state.row, SettingsRow::Theme);
                assert!(all.contains("Theme"), "{all}");
                // The chip on the focused row is visible.
                let colors = app.palette();
                let chip = (0..height)
                    .any(|y| (0..buffer.area.width).any(|x| buffer[(x, y)].bg == colors.chip_bg));
                assert!(chip, "{all}");
            }
            Screen::Archive => {
                assert!(all.contains("Archive · 14 sessions"), "{all}");
            }
            _ => {}
        }
    }

    fn screen_checks(which: Screen, app: &App, buffer: &Buffer, colors: Palette) {
        let all = screen(buffer);
        match which {
            Screen::Home | Screen::HomeQuiet => {
                let header = row(buffer, 0);
                assert!(header.ends_with("OLED"), "{header}");
                assert!(header.contains("● 4 working"), "{header}");
                assert!(header.contains("○ 3 idle"), "{header}");
                let hint = row(buffer, 29);
                if which == Screen::Home {
                    // Screen 1: Ship Dusty asks; the header and hint say so.
                    let needs = column_of(buffer, 0, "◆ 1 needs you").expect("needs you");
                    assert_eq!(buffer[(needs, 0)].fg, colors.warning);
                    let right = header[header.find("◆ 1 needs you").unwrap()..].to_owned();
                    assert!(right.starts_with("◆ 1 needs you   ● 4 working"), "{header}");
                    assert_eq!(buffer[(1, 4)].symbol(), "◆");
                    assert!(row(buffer, 4).contains("Ship Dusty 1.2 release notes"));
                    assert!(
                        row(buffer, 4)
                            .chars()
                            .take(49)
                            .collect::<String>()
                            .trim_end()
                            .ends_with("2m")
                    );
                    assert!(
                        row(buffer, 5).contains("CLAUDE  dusty · asks: allow Bash(git push)?"),
                        "{all}"
                    );
                    assert!(
                        hint.trim_start()
                            .starts_with("LIST  ⏎ type   space next ◆   n new"),
                        "{hint}"
                    );
                    // The dead row with a stale question is not ◆.
                    let raycast = row_of(buffer, "Raycast audio routing").unwrap();
                    assert_ne!(buffer[(1, raycast)].symbol(), "◆");
                } else {
                    // 1b: nobody waiting, no ◆ anywhere, no jump hint.
                    assert!(!all.contains('◆'), "{all}");
                    assert!(!all.contains("needs you"), "{all}");
                    assert!(!hint.contains("space next ◆"), "{hint}");
                    assert!(
                        hint.trim_start().starts_with("LIST  ⏎ type   n new"),
                        "{hint}"
                    );
                }
                assert_eq!(buffer[(1, 2)].symbol(), "●");
                assert_eq!(buffer[(1, 2)].fg, colors.success);
                for y in 2..=27 {
                    assert_eq!(buffer[(49, y)].symbol(), "│", "row {y}");
                    assert_eq!(buffer[(49, y)].fg, colors.hairline);
                }
                for y in [4, 5] {
                    // V2: the fill stops two columns before the line.
                    for x in 0..=47 {
                        assert_eq!(buffer[(x, y)].bg, colors.selection_bg, "{x},{y}");
                    }
                    assert_ne!(buffer[(48, y)].bg, colors.selection_bg, "48,{y}");
                    assert_eq!(buffer[(48, y)].symbol(), " ");
                    for x in 50..=51 {
                        assert_eq!(buffer[(x, y)].symbol(), " ", "{x},{y}");
                    }
                }
                assert!(
                    row(buffer, 2).contains("preview · 67×25"),
                    "{}",
                    row(buffer, 2)
                );
                assert!(row(buffer, 6).contains("AGK-TUI input thread rewrite"));
                assert!(row(buffer, 3).contains("CLAUDE  mbc-api · working"));
                assert!(all.contains("UNLOCK  ~ · idle · local, no cloud"), "{all}");
                assert!(
                    all.contains("CLAUDE  raycast · interrupted · ⏎ resumes"),
                    "{all}"
                );
                // The Sessions footer row names the archive.
                let footer = row(buffer, 27);
                let left: String = footer.chars().take(49).collect();
                assert!(left.starts_with(" 14 archived"), "{footer}");
                assert!(left.trim_end().ends_with('A'), "{footer}");
                let column = column_of(buffer, 27, "14 archived").unwrap();
                assert_eq!(buffer[(column, 27)].fg, colors.faint);
            }
            Screen::Typing => {
                let hint_y = 29;
                for x in 1..=8 {
                    assert_eq!(buffer[(x, hint_y)].bg, colors.chip_bg, "chip {x}");
                }
                let hint = row(buffer, hint_y);
                assert!(hint.contains("ctrl-g"), "{hint}");
                assert!(hint.contains("keys go to Claude"), "{hint}");
                let pane_header = row(buffer, 2);
                assert!(pane_header.contains("● typing · 67×25"), "{pane_header}");
                // V3a: the name once, never repeated.
                assert_eq!(pane_header.matches("Fix Stripe webhook retries").count(), 2);
                let typing = column_of(buffer, 2, "● typing").expect("typing");
                assert_eq!(buffer[(typing, 2)].fg, colors.accent);
                // V3b: the vertical line takes the accent while typing.
                for y in 2..=27 {
                    assert_eq!(buffer[(49, y)].fg, colors.accent, "line {y}");
                }
                assert_eq!(buffer[(49, 1)].symbol(), "┬");
                assert_eq!(buffer[(49, 28)].symbol(), "┴");
                // V3c: Sessions stays lit in the header.
                let sessions = column_of(buffer, 0, "Sessions").unwrap();
                assert_eq!(buffer[(sessions, 0)].fg, colors.accent);
                // Screen 2: typing into Fix Stripe, whose turn end is read.
                assert_eq!(buffer[(1, 2)].symbol(), "○");
                assert!(
                    row(buffer, 3).contains("CLAUDE  mbc-api · your turn"),
                    "{all}"
                );
                assert_eq!(buffer[(10, 2)].bg, colors.selection_bg);
                // Not selected: muted name, the glyph and the reason in warn.
                assert_eq!(buffer[(3, 4)].fg, colors.text_muted);
                assert_eq!(buffer[(1, 4)].symbol(), "◆");
                assert_eq!(buffer[(1, 4)].fg, colors.warning);
                let asks = column_of(buffer, 5, "asks: allow Bash(git push)?").expect("asks");
                assert_eq!(buffer[(asks, 5)].fg, colors.warning);
                assert_eq!(buffer[(3, 5)].fg, colors.faint);
                assert!(
                    row(buffer, 0).contains("◆ 1 needs you"),
                    "{}",
                    row(buffer, 0)
                );
                assert!(row(buffer, 0).contains("● 3 working"), "{}", row(buffer, 0));
                let control = layout::frame_layout(
                    Size::new(120, 30),
                    View::Sessions,
                    Mode::Control,
                    Focus::List,
                    true,
                    false,
                );
                assert_eq!(app.preview_rect, Some(control.pane));
            }
            Screen::Launcher => {
                let rect = overlay_rect(buffer).expect("rounded overlay");
                assert_eq!(buffer[(rect.right() - 1, rect.bottom() - 1)].symbol(), "╯");
                let mut columns = Vec::new();
                let mut last_row = 0;
                for kind in SessionKind::ALL {
                    let y = row_of(buffer, &format!("   {}", kind.label()))
                        .unwrap_or_else(|| panic!("{}", kind.label()));
                    assert!(y > last_row, "{} out of order", kind.label());
                    last_row = y;
                    columns.push(column_of(buffer, y, kind.label()).unwrap());
                }
                assert!(
                    columns.windows(2).all(|pair| pair[0] == pair[1]),
                    "{columns:?}"
                );
                let selected = row_of(buffer, "   Claude").unwrap();
                for x in rect.x + 1..rect.right() - 1 {
                    assert_eq!(buffer[(x, selected)].bg, colors.selection_bg, "fill {x}");
                }
                assert!(row(buffer, selected).contains("ready · last used"), "{all}");
                let unlock = row_of(buffer, "   Unlock Agent").unwrap();
                assert!(row(buffer, unlock).contains("local Qwen · no cloud"));
                for field in ["│  Folder ", "│  Name ", "│  Prompt "] {
                    assert!(row_of(buffer, field).is_some(), "{field}\n{all}");
                }
                let agent = row_of(buffer, "│  Agent ").unwrap();
                let column = column_of(buffer, agent, "│  Agent").unwrap() + 3;
                assert_eq!(buffer[(column, agent)].fg, colors.accent);
                let Overlay::Launcher(state) = &app.overlay else {
                    panic!("launcher")
                };
                assert!(!app.taken_names().contains(&state.name), "{}", state.name);
                assert!(!state.name.is_empty());
                let hint = row(buffer, 29);
                assert!(hint.contains("letter picks agent"), "{hint}");
                assert!(hint.contains("repeats the last agent"), "{hint}");
                assert_eq!(buffer[(1, 2)].fg, colors.faint);
            }
            Screen::LauncherName => {
                let name = row_of(buffer, "│  Name ").unwrap();
                let column = column_of(buffer, name, "│  Name").unwrap() + 3;
                assert_eq!(buffer[(column, name)].fg, colors.accent);
                let agent = row_of(buffer, "│  Agent ").unwrap();
                let column = column_of(buffer, agent, "│  Agent").unwrap() + 3;
                assert_eq!(buffer[(column, agent)].fg, colors.text_muted);
                let hint = row(buffer, 29);
                assert!(hint.contains("create and open"), "{hint}");
            }
            Screen::Palette => {
                assert!(overlay_rect(buffer).is_some());
                let prompt = row_of(buffer, "›").unwrap();
                let column = column_of(buffer, prompt, "›").unwrap();
                assert_eq!(buffer[(column, prompt)].fg, colors.accent);
                // Screen 4: "Needs you" first, the longest wait first.
                let first_group = row(buffer, prompt + 2);
                assert!(first_group.contains("Needs you"), "{all}");
                let waiting = row(buffer, prompt + 3);
                assert!(
                    waiting
                        .contains("◆ Ship Dusty 1.2 release notes · asks: allow Bash(git push)?"),
                    "{all}"
                );
                assert!(
                    waiting.trim_end_matches(['│', ' ']).ends_with("2m"),
                    "{waiting}"
                );
                let this = row_of(buffer, "This session · ").expect("This session");
                assert!(this > prompt + 3, "{all}");
                // The 1b state: the group is gone.
                let mut calm = quiet(screen_app(Screen::Palette, app.theme));
                calm.overlay = Overlay::Palette {
                    query: String::new(),
                    selected: 0,
                };
                let output = render(calm, 120, 30);
                assert!(
                    !output.contains('◆') && !output.contains("Needs you"),
                    "{output}"
                );
                let title = row(buffer, row_of(buffer, "Set title…").unwrap());
                assert!(title.trim_end_matches(['│', ' ']).ends_with('r'), "{title}");
                // The last group needs three more rows than 30 (step 4c adds
                // `Go to › Providers`): the box keeps a blank row off both
                // rules.
                let mut taller = screen_app(Screen::Palette, app.theme);
                let taller = render_buffer(&mut taller, 120, 33, SessionPreview::Unavailable(None));
                let archive = row(
                    &taller,
                    row_of(&taller, "Archive · 14 sessions").expect("archive"),
                );
                assert!(
                    archive.trim_end_matches(['│', ' ']).ends_with('A'),
                    "{archive}"
                );
                let hint = row(buffer, 29);
                assert!(hint.contains("searches 9 sessions"), "{hint}");
                for (query, label, key) in [("rescan", "Rescan", "F5"), ("quit", "Quit AGK", "q q")]
                {
                    let mut app = screen_app(Screen::Palette, app.theme);
                    app.overlay = Overlay::Palette {
                        query: query.into(),
                        selected: 0,
                    };
                    let buffer =
                        render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
                    let line = row(&buffer, row_of(&buffer, label).expect(label));
                    assert!(line.trim_end_matches(['│', ' ']).ends_with(key), "{line}");
                }
            }
            Screen::PaletteQuery => {
                let sessions = row_of(buffer, "│  Sessions").expect("Sessions group");
                let projects = row_of(buffer, "│  Projects").expect("Projects group");
                assert!(sessions < projects, "{all}");
                assert!(all.contains("Ship Dusty"), "{all}");
                assert!(!all.contains("Theme:"), "{all}");
            }
            Screen::Library => {
                let sections = row(buffer, 2);
                assert!(
                    sections.contains("Agents 1   OS 0   MCP 32   Skills 104   Rules 4"),
                    "{sections}"
                );
                let mcp = column_of(buffer, 2, "MCP").unwrap();
                assert_eq!(buffer[(mcp, 2)].fg, colors.text);
                let list: String = (3..28)
                    .map(|y| row(buffer, y).chars().take(49).collect::<String>() + "\n")
                    .collect();
                // Screen 5: failing first, logged connections green.
                let first = row(buffer, row_of(buffer, "server-").unwrap());
                assert!(
                    first.contains("✕ server-06") && first.contains("failed 5m"),
                    "{list}"
                );
                let connected = row_of(buffer, "connected 3m").expect("connected");
                assert_eq!(buffer[(1, connected)].symbol(), "●");
                assert_eq!(buffer[(1, connected)].fg, colors.success);
                assert!(list.contains("not checked"), "{list}");
                assert!(all.contains("signed in"), "{all}");
                let hint = row(buffer, 29);
                assert!(hint.contains("y copy name"), "{hint}");
                assert!(hint.contains("library read 2m ago"), "{hint}");
                assert_eq!(app.mcp_servers().last().unwrap().status, "disabled");
            }
            Screen::Skills => {
                let rows: Vec<u16> = (3..28)
                    .filter(|y| row(buffer, *y).contains("composio-cli"))
                    .collect();
                assert!(rows.len() <= 2, "{all}");
                let mut app = screen_app(Screen::Skills, app.theme);
                let index = app
                    .skills()
                    .iter()
                    .position(|skill| skill.name == "composio-cli")
                    .unwrap();
                app.select_index(index);
                let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
                let all = screen(&buffer);
                let line = row(&buffer, row_of(&buffer, "composio-cli").unwrap());
                assert!(line.contains("C X"), "{line}");
                let paths = row_of(&buffer, "Paths").expect("Paths");
                assert!(
                    row(&buffer, paths).contains("~/.claude/skills/composio-cli"),
                    "{all}"
                );
                assert!(
                    row(&buffer, paths + 1).contains("~/.codex/skills/composio/cli"),
                    "{all}"
                );
                assert!(all.contains("S shared"), "{all}");
            }
            Screen::Settings => {
                let rect = overlay_rect(buffer).expect("rounded overlay");
                assert_eq!(buffer[(rect.x, rect.bottom() - 1)].symbol(), "╰");
                let mut last = 0;
                for label in [
                    "Theme",
                    "Rows",
                    "Colour depth",
                    "List order",
                    "Preview",
                    "While typing",
                    "Resize session",
                    "Alert on ◆",
                ] {
                    let y = (2..28)
                        .find(|y| row(buffer, *y).contains(&format!("  {label}  ")))
                        .unwrap_or_else(|| panic!("{label}\n{all}"));
                    assert!(y > last, "{label} out of order\n{all}");
                    last = y;
                }
                let theme = row_of(buffer, "  Theme  ").unwrap();
                let line = row(buffer, theme);
                assert!(line.contains("Auto  Dark  Light  Custom…"), "{line}");
                let chip: String = (0..buffer.area.width)
                    .filter(|x| buffer[(*x, theme)].bg == colors.chip_bg)
                    .map(|x| buffer[(x, theme)].symbol().to_owned())
                    .collect();
                let Overlay::Settings(state) = &app.overlay else {
                    panic!("Settings")
                };
                let current = app.settings_choices(SettingsRow::Theme)
                    [app.settings_value(state, SettingsRow::Theme)]
                .clone();
                assert_eq!(chip.trim(), current, "the chip sits on the current theme");
                let alert = row_of(buffer, "  Alert on ◆").expect("Alert on ◆");
                assert!(
                    row(buffer, alert).contains("Off  Bell  Notification"),
                    "{all}"
                );
                assert!(
                    row(buffer, alert + 1).contains("rings when a session starts needing you"),
                    "{all}"
                );
                // Every agent is listed; the box keeps a blank row off both
                // rules, so the last one needs a slightly taller screen.
                let taller = render(screen_app(Screen::Settings, app.theme), 120, 34);
                for kind in SessionKind::ALL {
                    assert!(taller.contains(kind.label()), "{}\n{taller}", kind.label());
                }
                // The header still shows the view underneath, dimmed.
                let sessions = column_of(buffer, 0, "Sessions").unwrap();
                assert_eq!(buffer[(sessions, 0)].fg, colors.faint);
                // Health, scrolled into view with `s`.
                let mut health = screen_app(Screen::Settings, app.theme);
                crate::input::open_settings(&mut health, SettingsRow::Agents, true);
                let buffer = render_buffer(&mut health, 120, 30, SessionPreview::Unavailable(None));
                let output = screen(&buffer);
                assert!(output.contains("CPU"), "{output}");
                assert!(
                    output.contains("read only while this page is open"),
                    "{output}"
                );
                // Screen 6: Data, then Signals, then Host.
                let heading = row_of(&buffer, "Health").expect("Health");
                let data = row(&buffer, heading + 1);
                for piece in [
                    "Data",
                    "1s old",
                    "RMUX linked",
                    "key to pane 9 ms",
                    "frame 4 ms",
                    "dropped keys 0",
                ] {
                    assert!(data.contains(piece), "{piece}: {data}");
                }
                let signals = row(&buffer, heading + 2);
                assert!(
                    signals.contains("Signals   claude 2m ago · codex never · hermes 1h ago"),
                    "{signals}"
                );
                assert!(row(&buffer, heading + 3).contains("Host"), "{output}");
            }
            Screen::Unread => {
                // 2b: Fix Stripe's turn end is unread; Ship Dusty selected.
                assert_eq!(buffer[(1, 2)].symbol(), "◆");
                assert_eq!(buffer[(1, 2)].fg, colors.warning);
                assert!(
                    row(buffer, 3).contains("CLAUDE  mbc-api · done, unread"),
                    "{all}"
                );
                assert!(
                    row(buffer, 0).contains("◆ 2 needs you"),
                    "{}",
                    row(buffer, 0)
                );
            }
            Screen::Late => {
                let hint = row(buffer, 29);
                assert!(hint.ends_with("data 3s"), "{hint}");
                let badge = column_of(buffer, 29, "data 3s").unwrap();
                assert_eq!(buffer[(badge, 29)].fg, colors.warning);
            }
            Screen::Cached => {
                assert!(all.contains("Fix Stripe webhook retries"), "{all}");
                let hint = row(buffer, 29);
                assert!(hint.ends_with("data 4m"), "{hint}");
                let badge = column_of(buffer, 29, "data 4m").unwrap();
                assert_eq!(buffer[(badge, 29)].fg, colors.warning);
                assert!(!all.contains("Refresh failed"), "{all}");
            }
            Screen::NoCache => {
                let reading = row_of(buffer, "Reading sessions…").expect("reading");
                let column = column_of(buffer, reading, "Reading").unwrap();
                assert_eq!(buffer[(column, reading)].fg, colors.text_muted);
                let header = row(buffer, 0);
                assert!(
                    !header.contains("working") && !header.contains('●'),
                    "{header}"
                );
            }
            Screen::SettingsMidnight => {
                let theme = row_of(buffer, "  Theme  ").unwrap();
                assert!(row(buffer, theme).contains("Midnight"), "{all}");
            }
            Screen::Archive => {
                assert!(row(buffer, 2).contains("Archive · 14 sessions"), "{all}");
                let first = row(buffer, 3);
                assert!(first.contains('⊘'), "{all}");
                assert!(row(buffer, 4).contains("⏎ resumes"), "{all}");
                assert!(all.contains("⏎ reopens"), "{all}");
                for y in 2..=27 {
                    assert_eq!(buffer[(49, y)].symbol(), "│", "row {y}");
                }
                assert!(all.contains("Archived"), "{all}");
                assert!(all.contains("Conversation"), "{all}");
                let hint = row(buffer, 29);
                assert!(hint.trim_start().starts_with("LIST  ⏎ resume"), "{hint}");
            }
        }
    }

    fn compact_checks(buffer: &Buffer, colors: Palette, theme: Theme, text: &[String]) {
        let header = row(buffer, 0);
        assert!(header.contains("Ses   Proj   Lib   Prov"), "{header}");
        assert!(header.contains("● 4"), "{header}");
        assert!(
            !header.contains("OLED") && !header.contains("working"),
            "{header}"
        );
        for y in 2..25 {
            assert!(!row(buffer, y).contains('│'), "hairline on row {y}");
        }
        for x in 0..48 {
            assert_eq!(buffer[(x, 4)].bg, colors.selection_bg, "fill {x}");
        }
        let hint = row(buffer, 26);
        assert!(hint.starts_with(" LIST "), "{hint}");
        assert!(hint.chars().count() <= 48);
        let mut typing = screen_app(Screen::Typing, theme);
        let buffer = render_buffer(&mut typing, 48, 27, SessionPreview::Captured(text));
        // An agent typed into on a phone width: no list leaves its 60-column
        // floor, so the list hides behind the 2-column rail and the pane
        // takes the rest (STEP4-SPEC §3.1).
        assert_eq!(
            typing.preview_rect.map(|rect| (rect.x, rect.width)),
            Some((2, 45))
        );
        let hint = row(&buffer, 26);
        assert!(hint.contains("TYPING"), "{hint}");
        // Ctrl-g always keeps its hint on a phone width.
        assert!(hint.contains("ctrl-g back to list"), "{hint}");
        assert!(
            row(&buffer, 2).contains("45×22 · narrow"),
            "{}",
            row(&buffer, 2)
        );
        // The rail: the line in the accent at column 0, joined to the rules,
        // one blank column, then the pane; one blank column on the right.
        assert_eq!(buffer[(0, 1)].symbol(), "┬");
        assert_eq!(buffer[(0, 25)].symbol(), "┴");
        for y in 2..25 {
            assert_eq!(buffer[(0, y)].symbol(), "│", "rail {y}");
            assert_eq!(buffer[(0, y)].fg, colors.accent, "rail {y}");
            assert_eq!(buffer[(1, y)].symbol(), " ", "rail gap {y}");
            assert_eq!(buffer[(47, y)].symbol(), " ", "right margin {y}");
        }
        // A shell keeps the perf build's narrow list beside the pane.
        let mut shell = screen_app(Screen::Typing, theme);
        for runtime in &mut shell.snapshot.runtimes {
            runtime.kind = "shell".into();
        }
        render_buffer(&mut shell, 48, 27, SessionPreview::Captured(text));
        assert_eq!(
            shell.preview_rect.map(|rect| (rect.x, rect.width)),
            Some((19, 28))
        );
    }

    #[test]
    fn ctrl_g_keeps_its_hint_for_every_kind_on_a_phone_width() {
        for width in [40u16, 48, 60] {
            let mut app = screen_app(Screen::Typing, Theme::AgentikDark);
            for runtime in &mut app.snapshot.runtimes {
                runtime.kind = "openrouter".into();
            }
            let buffer = render_buffer(&mut app, width, 27, SessionPreview::Unavailable(None));
            let hint = row(&buffer, 26);
            assert!(hint.contains("ctrl-g back to list"), "{width}: {hint}");
        }
    }

    #[test]
    fn library_lists_draw_the_inline_filter_row() {
        for view in [View::Agents, View::Os, View::Mcp, View::Skills, View::Rules] {
            let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
            app.set_view(view);
            app.query = "zz-no-match".into();
            app.reset_selection();
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
            let frame = layout::frame_layout(
                Size::new(120, 30),
                view,
                Mode::Control,
                Focus::List,
                true,
                false,
            );
            let first = row(&buffer, frame.list.y);
            assert!(first.starts_with(" /zz-no-match"), "{view:?}: {first}");
            let next = row(&buffer, frame.list.y + 1);
            assert!(next.contains("No matching records"), "{view:?}: {next}");
            // While `/` is open the row shows the value being typed.
            app.overlay = Overlay::Search {
                value: "zz".into(),
                original: String::new(),
            };
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
            assert!(row(&buffer, frame.list.y).starts_with(" /zz▌"), "{view:?}");
        }
    }

    #[test]
    fn compact_confirmations_keep_all_of_their_text() {
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            let mut app = test_app_redesign(theme, Mode::Control);
            let target = app.current_session_target().unwrap();
            app.overlay = Overlay::ConfirmClose {
                target: target.clone(),
            };
            let output = render(app, 48, 27).replace('│', " ");
            let words = output.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(words.contains("its history is kept."), "{output}");
            assert!(words.contains("y or ⏎ closes"), "{output}");
            let mut app = test_app_redesign(theme, Mode::Control);
            app.overlay = Overlay::TitleSession {
                target: target.clone(),
                value: String::new(),
            };
            let output = render(app, 48, 27).replace('│', " ");
            let words = output.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(words.contains("an empty title clears it"), "{output}");
        }
    }

    #[test]
    fn the_pane_line_promises_resume_only_when_enter_resumes() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let index = app
            .snapshot
            .runtimes
            .iter()
            .position(|runtime| runtime.name == "dusty-release")
            .unwrap();
        app.snapshot.runtimes[index].live = false;
        app.snapshot.runtimes[index].managed = true;
        app.snapshot.runtimes[index].native_session = None;
        assert!(app.select_session_by_name("dusty-release"));
        let line = unavailable_line(&app, None);
        assert!(line.starts_with("ended "), "{line}");
        assert!(!line.contains("resumes"), "{line}");
        app.snapshot.runtimes[index].native_session = Some("native-9".into());
        let line = unavailable_line(&app, None);
        assert!(line.ends_with("· ⏎ resumes"), "{line}");
    }

    /// STEP4-SPEC §6.5: a row another app owns says where it lives and
    /// what Enter does there; an AGK row a T3 thread also holds says so.
    #[test]
    fn external_rows_say_where_they_live() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let index = app
            .snapshot
            .runtimes
            .iter()
            .position(|runtime| runtime.name == "dusty-release")
            .unwrap();
        let runtime = &mut app.snapshot.runtimes[index];
        runtime.live = false;
        runtime.managed = false;
        runtime.native_session = None;
        runtime.source = Source::T3;
        runtime.external = Some(crate::data::ExternalRef {
            external_id: "mcp:abc".into(),
            pending_approvals: 2,
            ..Default::default()
        });
        assert!(app.select_session_by_name("dusty-release"));
        let line = unavailable_line(&app, None);
        assert_eq!(line, "T3 thread · 2 approvals pending · ⏎ opens in T3");
        // No pane behind it: the header claims no preview size.
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        assert!(
            !row(&buffer, 2).contains("preview ·"),
            "{}",
            row(&buffer, 2)
        );
        assert!(row(&buffer, 2).contains("via T3"), "{}", row(&buffer, 2));

        let runtime = &mut app.snapshot.runtimes[index];
        runtime.source = Source::HermesCli;
        runtime.native_session = Some("native-1".into());
        runtime.external = Some(crate::data::ExternalRef {
            elsewhere: true,
            ..Default::default()
        });
        let line = unavailable_line(&app, None);
        assert!(
            line.starts_with("running in another terminal · active "),
            "{line}"
        );
        assert!(line.ends_with("⏎ asks first"), "{line}");

        let runtime = &mut app.snapshot.runtimes[index];
        runtime.external = None;
        assert!(unavailable_line(&app, None).ends_with("· ⏎ resumes"));

        // An ended AGK row a T3 thread also holds says so before the hint,
        // in the pane line and in the row.
        let runtime = &mut app.snapshot.runtimes[index];
        runtime.source = Source::Agk;
        runtime.managed = true;
        runtime.external = Some(crate::data::ExternalRef {
            also_in: Some("T3".into()),
            ..Default::default()
        });
        assert!(
            unavailable_line(&app, None).ends_with(" · also in T3 · ⏎ resumes"),
            "{}",
            unavailable_line(&app, None)
        );

        // An AGK row whose provider session T3 also holds.
        let runtime = &mut app.snapshot.runtimes[index];
        runtime.source = Source::Agk;
        runtime.live = true;
        runtime.managed = true;
        runtime.signal = None;
        runtime.status = "idle".into();
        runtime.external = Some(crate::data::ExternalRef {
            also_in: Some("T3".into()),
            ..Default::default()
        });
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let all = (0..30)
            .map(|y| row(&buffer, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("also in T3"), "{all}");
    }

    /// STEP4-SPEC §6.5: Settings › Health counts each outside source.
    #[test]
    fn health_sources_line_counts_each_source() {
        use crate::data::sources::{SourceHealth, SourceState};
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.snapshot.sources = vec![
            SourceHealth::new("chat", SourceState::Ok, 3),
            SourceHealth::new("cli", SourceState::Ok, 0),
            SourceHealth::new("t3", SourceState::SchemaDrift, 0),
            SourceHealth::new("pi", SourceState::Absent, 0),
        ];
        assert_eq!(
            health_sources_line(&app),
            "t3 schema? · cli 0 · chat 3 · pi absent"
        );
    }

    #[test]
    fn list_and_detail_focus_look_different() {
        for view in [View::Mcp, View::Projects, View::Archive] {
            for theme in [Theme::AgentikDark, Theme::AgentikLight] {
                let mut app = test_app_redesign(theme, Mode::Control);
                app.set_view(view);
                app.focus = Focus::List;
                let list = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
                app.focus = Focus::Detail;
                let detail = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
                let frame = layout::frame_layout(
                    Size::new(120, 30),
                    view,
                    Mode::Control,
                    Focus::List,
                    true,
                    false,
                );
                let differs = (frame.list.y..frame.list.bottom()).any(|y| {
                    (frame.list.x..frame.list.right()).any(|x| list[(x, y)].fg != detail[(x, y)].fg)
                });
                assert!(differs, "{view:?} {theme:?}: the list looks the same");
                // The selected row keeps its fill in both states.
                let fill = |buffer: &Buffer| {
                    (frame.list.y..frame.list.bottom())
                        .filter(|y| buffer[(frame.list.x + 1, *y)].bg == app.palette().selection_bg)
                        .count()
                };
                assert_eq!(fill(&list), fill(&detail), "{view:?}");
                if app.visible_len() > 0 {
                    assert!(fill(&list) > 0, "{view:?}");
                }
            }
        }
    }

    #[test]
    fn settings_hint_line_lists_only_the_keys_of_the_row() {
        for (row, present, absent) in [
            (SettingsRow::Theme, "C customize", "sets up"),
            (SettingsRow::Agents, "⏎ sets up", "customize"),
            (SettingsRow::ListOrder, "←→ change", "customize"),
            (SettingsRow::Rows, "esc revert and close", "sets up"),
        ] {
            let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
            crate::input::open_settings(&mut app, row, false);
            let output = render(app, 120, 30);
            let hint = output.lines().last().unwrap_or_default().to_owned();
            assert!(hint.contains(present), "{row:?}: {hint}");
            assert!(!hint.contains(absent), "{row:?}: {hint}");
        }
    }

    #[test]
    fn compact_detail_text_keeps_the_gutter_and_wraps_whole_words() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.set_view(View::Mcp);
        app.focus = Focus::Detail;
        let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Unavailable(None));
        let y = row_of(&buffer, "MCP server").unwrap();
        assert_eq!(buffer[(0, y)].symbol(), " ");
        assert_ne!(buffer[(1, y)].symbol(), " ");
        // Settings at 48 columns wraps whole words under the label.
        let output = render(settings_at(SettingsRow::Theme, false), 48, 27);
        for line in output.lines().skip(2) {
            assert!(!line.ends_with(" bl") && !line.ends_with(" de"), "{line}");
        }
        // The palette placeholder ends with an ellipsis when it is cut.
        let mut app = screen_app(Screen::Palette, Theme::AgentikDark);
        app.overlay = Overlay::Palette {
            query: String::new(),
            selected: 0,
        };
        let output = render(app, 48, 27);
        assert!(
            output.contains("Search sessions, actions") && output.contains('…'),
            "{output}"
        );
    }

    #[test]
    fn the_key_sheet_stops_scrolling_at_its_end() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.overlay = Overlay::KeySheet { scroll: 0 };
        render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let max = app.key_sheet_max_scroll.get();
        assert!(max > 0 && max < u16::MAX, "{max}");
        let press = |app: &mut App, code| {
            crate::input::handle_key_for_layout(
                app,
                crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE),
                true,
                false,
            );
        };
        for _ in 0..usize::from(max) + 20 {
            press(&mut app, crossterm::event::KeyCode::Down);
        }
        press(&mut app, crossterm::event::KeyCode::PageDown);
        assert_eq!(app.overlay, Overlay::KeySheet { scroll: max });
        press(&mut app, crossterm::event::KeyCode::Up);
        assert_eq!(app.overlay, Overlay::KeySheet { scroll: max - 1 });
    }

    #[test]
    fn the_pane_header_falls_back_to_the_branch_of_the_working_directory() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let runtime = app.current_session().unwrap().clone();
        assert!(session_branch(&app, &runtime).is_none());
        app.cwd_branches.insert(runtime.cwd.clone(), "dev".into());
        let output = render(app, 120, 30);
        // The name once, then the RMUX name of the titled session and the
        // branch (V3a); at 120 columns the kind label gives way.
        assert!(
            output.contains("Ship Dusty 1.2 release notes  CLAUDE  dev"),
            "{output}"
        );
    }

    #[test]
    fn sixteen_colours_use_reverse_video_for_selection_and_chip() {
        let text = pane_text();
        for mode in [Mode::Control, Mode::Terminal] {
            let mut app = test_app_redesign(Theme::AgentikDark, mode);
            app.preferences.color_mode = ColorMode::Ansi16;
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Captured(&text));
            for y in 0..30 {
                for x in 0..120 {
                    let cell = &buffer[(x, y)];
                    assert!(!matches!(cell.fg, Color::Rgb(..)), "fg rgb at {x},{y}");
                    assert!(!matches!(cell.bg, Color::Rgb(..)), "bg rgb at {x},{y}");
                }
            }
            assert!(buffer[(10, 4)].modifier.contains(Modifier::REVERSED));
            if mode == Mode::Terminal {
                assert!(buffer[(3, 29)].modifier.contains(Modifier::REVERSED));
            }
        }
    }

    fn every_overlay(app: &App) -> Vec<Overlay> {
        let target = app.current_session_target().unwrap();
        let mut name_focus = app.new_launcher();
        name_focus.field = LauncherField::Name;
        vec![
            Overlay::Palette {
                query: String::new(),
                selected: 0,
            },
            Overlay::Launcher(Box::new(app.new_launcher())),
            Overlay::Launcher(Box::new(name_focus)),
            Overlay::Settings(Box::new(SettingsState {
                row: SettingsRow::Theme,
                agent: 2,
                scroll: 0,
                original: app.preferences.clone(),
            })),
            Overlay::Settings(Box::new(SettingsState {
                row: SettingsRow::Agents,
                agent: 2,
                scroll: u16::MAX,
                original: app.preferences.clone(),
            })),
            Overlay::NewAgentConversation {
                agent_id: "research-agent".into(),
                runtime_prefix: "operator-research".into(),
                value: "notes".into(),
            },
            Overlay::RenameSession {
                target: target.clone(),
                value: "dusty-release".into(),
            },
            Overlay::TitleSession {
                target: target.clone(),
                value: "Ship Dusty".into(),
            },
            Overlay::ConfirmClose { target },
            Overlay::ConfirmQuit,
            Overlay::KeySheet { scroll: 0 },
            Overlay::CustomTheme {
                original: app.preferences.custom_colors,
                working: app.preferences.custom_colors,
                selected: 1,
                value: app.preferences.custom_colors.get(1).hex(),
                fresh: true,
                back: None,
            },
        ]
    }

    #[test]
    fn overlays_have_rounded_borders_and_aligned_rows() {
        let base = test_app_redesign(Theme::AgentikDark, Mode::Control);
        for overlay in every_overlay(&base) {
            for (width, height) in [(120u16, 30u16), (48, 27)] {
                let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
                app.overlay = overlay.clone();
                let buffer =
                    render_buffer(&mut app, width, height, SessionPreview::Unavailable(None));
                let all = screen(&buffer);
                let rect = overlay_rect(&buffer).unwrap_or_else(|| panic!("{overlay:?}\n{all}"));
                assert_eq!(
                    buffer[(rect.x, rect.bottom() - 1)].symbol(),
                    "╰",
                    "{overlay:?}"
                );
                // Every box keeps a blank row off both rules.
                assert!(
                    rect.y >= 3 && rect.bottom() <= height - 3,
                    "{overlay:?} {rect:?}"
                );

                assert!(!all.contains('▶'), "{overlay:?}");
                let area = Rect::new(0, 0, width, height);
                let rows = overlay_rows(area, &app);
                if let Some((first, _)) = rows.first() {
                    assert!(rows.iter().all(|(row, _)| row.x == first.x), "{overlay:?}");
                }
                if width == 48 {
                    assert_eq!(rect.width, 46, "{overlay:?}");
                }
            }
        }
    }

    #[test]
    fn the_launcher_keeps_the_selected_agent_visible_in_short_terminals() {
        let last = SessionKind::ALL.len() - 1;
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let mut state = app.new_launcher();
        state.kind = last;
        app.overlay = Overlay::Launcher(Box::new(state));
        let screen = render(app, 80, 18);
        assert!(screen.contains("Unlock Agent"), "{screen}");
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.overlay = Overlay::Launcher(Box::new(app.new_launcher()));
        let screen = render(app, 100, 30);
        for kind in SessionKind::ALL {
            assert!(screen.contains(kind.label()), "missing {}", kind.label());
        }
        assert!(screen.contains("not installed") && screen.contains("setup required"));
        assert_eq!(picker_first_row(0, 6), 0);
        assert_eq!(picker_first_row(6, 6), 1);
        assert_eq!(picker_first_row(3, 1), 3);
    }

    #[test]
    fn every_view_renders_at_every_density() {
        for view in View::ALL {
            for (width, height) in [(60, 16), (90, 24), (140, 40)] {
                let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
                app.set_view(view);
                assert!(render(app, width, height).starts_with(" agk"));
            }
        }
    }

    #[test]
    fn transient_status_is_visible_in_the_hint_line() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.status = Some("Theme saved: Agentik Dark".into());
        let mut app_ref = app;
        let buffer = render_buffer(&mut app_ref, 120, 30, SessionPreview::Unavailable(None));
        assert!(row(&buffer, 29).ends_with("Theme saved: Agentik Dark"));
    }

    fn settings_at(row: SettingsRow, health: bool) -> App {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        crate::input::open_settings(&mut app, row, health);
        app
    }

    #[test]
    fn settings_overlay_has_four_groups_and_all_seven_agents() {
        let output = render(settings_at(SettingsRow::Theme, false), 120, 40);
        for group in ["Appearance", "Sessions", "Agents"] {
            assert!(output.contains(group), "{group}\n{output}");
        }
        for kind in SessionKind::ALL {
            assert!(output.contains(kind.label()), "{}\n{output}", kind.label());
        }
        let output = render(settings_at(SettingsRow::Agents, true), 120, 30);
        assert!(output.contains("Health"), "{output}");
        assert!(output.contains("⏎ sets up"), "{output}");
        assert!(output.contains("not installed"), "{output}");
        assert!(output.contains("setup required"), "{output}");
        assert!(output.contains(env!("CARGO_PKG_VERSION")), "{output}");
    }

    #[test]
    fn settings_names_the_kept_session_preferences() {
        let output = render(settings_at(SettingsRow::WhileTyping, false), 120, 30);
        assert!(output.contains("While typing"), "{output}");
        assert!(output.contains("Resize session"), "{output}");
        // The theme note wraps instead of being cut.
        let mut app = settings_at(SettingsRow::Theme, false);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let rect = overlay_rect(&buffer).unwrap();
        let note = (rect.y..rect.bottom())
            .map(|y| {
                (rect.x + 1..rect.right() - 1)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert!(note.contains("14 older themes stay in ctrl-p"), "{output}");
    }

    #[test]
    fn rules_list_and_detail_show_global_scope() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.set_view(View::Rules);
        let output = render(app, 120, 30);
        assert!(output.contains("English for all work"));
        assert!(output.contains("All providers"), "{output}");
    }

    #[test]
    fn help_documents_all_interaction_layers() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.overlay = Overlay::KeySheet { scroll: 0 };
        let sheet = render(app, 160, 120);
        for section in keymap::SHEET_SECTIONS {
            assert!(sheet.contains(section), "missing {section}");
        }
        for expected in [
            "ctrl-g",
            "q q",
            "4 5 6 7",
            "ctrl-p",
            "F5",
            "shift-⏎",
            "A",
            "y",
        ] {
            assert!(sheet.contains(expected), "missing {expected}");
        }
    }

    #[test]
    fn health_reports_host_metrics_and_token_total() {
        let mut app = settings_at(SettingsRow::Agents, true);
        app.snapshot.model_usage = vec![ModelUsageRecord {
            model: "claude-sonnet-4-6".into(),
            provider: "anthropic".into(),
            input_tokens: 10_000,
            output_tokens: 2_300,
            api_calls: 3,
            last_used_at: 2.0,
            ..ModelUsageRecord::default()
        }];
        app.snapshot.token_total = 12_300;
        app.footer.cpu_percent = Some(12.0);
        let output = render(app, 140, 40);
        assert!(output.contains("CPU"), "{output}");
        assert!(output.contains("12.3K"), "{output}");
        assert!(output.contains("claude-sonnet-4-6"), "{output}");
    }

    #[test]
    fn hidden_split_still_allows_focused_live_preview() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.preferences.split_preview = false;
        app.focus = Focus::Detail;
        let output = render(app, 100, 28);
        assert!(
            output.contains("Ship Dusty 1.2 release notes  CLAUDE  dusty-release"),
            "{output}"
        );
        assert!(!output.contains("Fix Stripe webhook retries"));
    }

    #[test]
    fn offline_preview_shows_one_muted_line() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.focus = Focus::Detail;
        let buffer = render_buffer(
            &mut app,
            100,
            28,
            SessionPreview::Unavailable(Some("pane %34: session not found")),
        );
        let output = screen(&buffer);
        assert!(
            output.contains("offline · pane %34: session not found"),
            "{output}"
        );
        assert!(!output.contains("No live pane snapshot"));
        // An ended session says when it ended and that Enter resumes it.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        for _ in 0..7 {
            app.select_next();
        }
        let output = render(app, 100, 28);
        assert!(output.contains("· ⏎ resumes"), "{output}");
        assert!(output.contains("ended "), "{output}");
        // The session running AGK is never mirrored.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let output = screen(&render_buffer(
            &mut app,
            100,
            28,
            SessionPreview::CurrentSession,
        ));
        assert!(output.contains("this session runs AGK itself, not mirrored"));
    }

    #[test]
    fn captured_fallback_renders_as_a_live_preview() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let lines = ["claude is working".to_owned(), "still here".to_owned()];
        let output = screen(&render_buffer(
            &mut app,
            100,
            28,
            SessionPreview::Captured(&lines),
        ));
        assert!(output.contains("preview · "), "{output}");
        assert!(output.contains("claude is working"));
        assert!(!output.contains("offline"));
    }

    #[test]
    fn pure_and_custom_themes_can_paint_the_full_terminal_canvas() {
        for theme in [Theme::PureBlack, Theme::PureWhite, Theme::Custom] {
            let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
            app.theme = theme;
            let expected = app.palette().background;
            let buffer = render_buffer(&mut app, 80, 20, SessionPreview::Unavailable(None));
            assert_eq!(buffer[(0, 0)].bg, expected);
        }
    }

    #[test]
    fn composio_mcp_detail_lists_redacted_connected_toolkits() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.set_view(View::Mcp);
        let index = app
            .mcp_servers()
            .iter()
            .position(|record| record.name == "Composio")
            .unwrap();
        app.select_index(index);
        let output = render(app, 140, 32);
        for expected in ["Composio", "signed in", "discordbot", "youtube", "Config"] {
            assert!(output.contains(expected), "missing {expected:?}\n{output}");
        }
        // A Composio sign-in is not a connection result.
        assert!(output.contains("Status        signed in"), "{output}");
        assert!(!output.contains("reported by"), "{output}");
    }

    #[test]
    fn mcp_rows_read_not_checked_unless_a_real_result_exists() {
        // B4 (step 2), extended by M3: without a report nothing is green.
        let record = |status: &str| CapabilityRecord {
            report: None,
            name: "x".into(),
            sources: Vec::new(),
            transport: "stdio".into(),
            status: status.into(),
            toolkits: Vec::new(),
            configs: Vec::new(),
        };
        assert_eq!(mcp_display(&record("configured"), CLOCK).1, "not checked");
        assert_eq!(mcp_display(&record("unknown"), CLOCK).1, "not checked");
        assert_eq!(mcp_display(&record("disabled"), CLOCK).1, "disabled");
        assert_eq!(mcp_display(&record("connected"), CLOCK).1, "signed in");
        assert_eq!(
            mcp_display(&record("setup-required"), CLOCK).1,
            "needs sign-in"
        );
        assert_ne!(
            mcp_display(&record("configured"), CLOCK).0,
            StateKind::Working
        );
        assert_ne!(
            mcp_display(&record("connected"), CLOCK).0,
            StateKind::Working
        );
        // No green glyph anywhere in a MCP list without reports.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let mut library = fixture_library();
        for server in &mut library.mcp_servers {
            server.report = None;
        }
        app.set_library(library);
        app.set_view(View::Mcp);
        let colors = app.palette();
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        for y in 3..28 {
            for x in 0..49 {
                assert_ne!(buffer[(x, y)].fg, colors.success, "{x},{y}");
            }
        }
    }

    #[test]
    fn mcp_rows_show_reported_status_or_not_checked() {
        use crate::data::{McpOutcome, McpReport};
        let record = |status: &str, report: Option<(McpOutcome, f64)>| CapabilityRecord {
            report: report.map(|(outcome, at)| McpReport {
                outcome,
                at,
                source: "Claude Code".into(),
            }),
            name: "x".into(),
            sources: Vec::new(),
            transport: "stdio".into(),
            status: status.into(),
            toolkits: Vec::new(),
            configs: Vec::new(),
        };
        let connected = record("configured", Some((McpOutcome::Connected, CLOCK - 180.0)));
        assert_eq!(
            crate::model::mcp_display_full(&connected, CLOCK),
            (
                StateKind::Working,
                "connected 3m".into(),
                "connected 3m ago · reported by Claude Code".into()
            )
        );
        let failed = record("configured", Some((McpOutcome::Failed, CLOCK - 300.0)));
        assert_eq!(
            mcp_display(&failed, CLOCK),
            (StateKind::Failed, "failed 5m".into())
        );
        // A report under a minute old reads "just now", never "now ago".
        let fresh = record("configured", Some((McpOutcome::Failed, CLOCK - 5.0)));
        assert_eq!(
            crate::model::mcp_display_full(&fresh, CLOCK).2,
            "failed just now · reported by Claude Code"
        );
        let auth = record("configured", Some((McpOutcome::NeedsAuth, CLOCK - 60.0)));
        assert_eq!(mcp_display(&auth, CLOCK).1, "needs sign-in");
        // Older than 7 days: honest-but-unknown, never green.
        let old = record(
            "configured",
            Some((McpOutcome::Connected, CLOCK - 8.0 * 86_400.0)),
        );
        assert_eq!(mcp_display(&old, CLOCK).1, "not checked");
        // Disabled wins over any report.
        let disabled = record("disabled", Some((McpOutcome::Connected, CLOCK - 60.0)));
        assert_eq!(mcp_display(&disabled, CLOCK).1, "disabled");
        // Screen 5: failing first, connected rows green, the old report
        // reads not checked, the detail names the reporter.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.set_view(View::Mcp);
        let colors = app.palette();
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let first = row(&buffer, row_of(&buffer, "server-").expect("a server row"));
        assert!(
            first.contains('✕') && first.contains("failed 5m"),
            "{first}"
        );
        let connected_row = row_of(&buffer, "connected 3m").expect("connected row");
        assert_eq!(buffer[(1, connected_row)].symbol(), "●");
        assert_eq!(buffer[(1, connected_row)].fg, colors.success);
        let all = screen(&buffer);
        assert!(all.contains("not checked"), "{all}");
        let index = app
            .mcp_servers()
            .iter()
            .position(|server| server.name == "server-05")
            .unwrap();
        app.select_index(index);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let all = screen(&buffer);
        assert!(all.contains("reported by Claude Code"), "{all}");
        let index = app
            .mcp_servers()
            .iter()
            .position(|server| server.name == "server-09")
            .unwrap();
        app.select_index(index);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let detail = screen(&buffer);
        assert!(detail.contains("Status        not checked"), "{detail}");
    }

    #[test]
    fn history_preview_clamps_and_renders_from_the_live_tail() {
        for mode in [Mode::Control, Mode::Terminal] {
            let mut app = test_app_redesign(Theme::AgentikDark, mode);
            app.focus = Focus::Detail;
            app.preview_scroll = 3;
            let history = (0..80)
                .map(|line| format!("history-{line:02}"))
                .collect::<Vec<_>>();
            let output = screen(&render_buffer(
                &mut app,
                140,
                24,
                SessionPreview::History(&history),
            ));
            assert!(output.contains("history -3"), "{output}");
            assert!(output.contains("history-76"));
            assert!(!output.contains("history-79"));
            assert!(app.preview_max_scroll > 0);
        }
    }

    #[test]
    fn hint_line_and_empty_surfaces_keep_the_native_terminal_background() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let buffer = render_buffer(&mut app, 80, 24, SessionPreview::Unavailable(None));
        assert_eq!(buffer[(0, 23)].symbol(), " ");
        assert_eq!(buffer[(0, 23)].bg, Color::Reset);
        assert_eq!(buffer[(1, 23)].symbol(), "L");
        assert_eq!(buffer[(1, 23)].bg, Color::Reset);
        assert_eq!(buffer[(79, 23)].bg, Color::Reset);
    }

    #[test]
    fn session_ages_are_whole_units() {
        assert_eq!(age(100.0, 50.0), "now");
        assert_eq!(age(1_000.0, 100.0), "15m");
        assert_eq!(age(10_000.0, 0.0), "2h");
        assert_eq!(age(200_000.0, 0.0), "2d");
    }
    // ----- Tests rewritten for the step-1 chrome (STEP1-SPEC §11.4). They
    // keep the purpose and the name of the test they replace.

    #[test]
    fn top_menu_is_uppercase_left_aligned_with_gap_and_separator() {
        // Now sentence case, left-aligned after ` agk`, with a blank row
        // instead of a separator line.
        let mut app = quiet(test_app_redesign(Theme::AgentikDark, Mode::Control));
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let header = row(&buffer, 0);
        assert!(
            header.starts_with(" agk   Sessions   Projects   Library"),
            "{header}"
        );
        for shouting in ["SESSIONS", "PROJECTS", "LIBRARY", "1 ", "2 "] {
            assert!(!header.contains(shouting), "{header}");
        }
        // Row 1 is the hairline under the header, joined to the list line.
        assert_eq!(row(&buffer, 1).replace('┬', "─"), "─".repeat(120));
        assert_eq!(buffer[(49, 1)].symbol(), "┬");
        assert_eq!(buffer[(0, 1)].fg, app.palette().hairline);
        assert!(!header.contains('─'));
        assert_eq!(buffer[(1, 0)].fg, app.palette().text);
        assert!(!buffer[(7, 0)].modifier.contains(Modifier::BOLD));
        assert!(!buffer[(7, 0)].modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn desktop_top_menu_uses_compact_two_space_gaps() {
        // The gap between view names is three spaces, and the hit ranges the
        // mouse uses match the drawn names exactly.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        for (range, top) in layout::header_hits(120, View::Sessions, false, 0) {
            let drawn = (range.start..range.end)
                .map(|x| buffer[(x, 0)].symbol())
                .collect::<String>();
            assert_eq!(drawn, top.label());
            for x in range.start - 3..range.start {
                assert_eq!(buffer[(x, 0)].symbol(), " ");
            }
        }
        // Right side: three spaces between the counts and the host label.
        assert!(row(&buffer, 0).ends_with("● 4 working   ○ 3 idle   OLED"));
    }

    #[test]
    fn compact_navigation_is_one_line_and_keeps_every_selected_label_complete() {
        for view in View::ALL {
            let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
            app.set_view(view);
            let buffer = render_buffer(&mut app, 45, 16, SessionPreview::Unavailable(None));
            let header = row(&buffer, 0);
            // Step 4c: the four short labels, the current one in the accent.
            assert!(
                header.starts_with(" agk   Ses   Proj   Lib   Prov"),
                "{view:?}: {header}"
            );
            let top = view.top().expect("every view has a tab");
            let (range, _) = layout::header_hits(45, view, true, app.counts.needs_you)
                .into_iter()
                .find(|(_, hit)| *hit == top)
                .expect("the current tab is drawn");
            let accent = app.resolved_palette().palette.accent;
            assert_eq!(buffer[(range.start, 0)].fg, accent, "{view:?}");
            assert!(header.chars().count() <= 45, "{header}");
            assert_eq!(row(&buffer, 1), "─".repeat(45), "{view:?}");
        }
    }

    #[test]
    fn footer_is_one_clean_line_with_context_metrics_and_live_count() {
        // The footer is now the hint line: one row, no host metrics and no
        // live counter. The live counts moved to the header.
        let mut app = quiet(test_app_redesign(Theme::AgentikDark, Mode::Control));
        app.footer.cpu_percent = Some(42.0);
        app.footer.ram_percent = Some(64.0);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let hint = row(&buffer, 29);
        assert!(
            hint.starts_with(" LIST  ⏎ type   n new   r title"),
            "{hint}"
        );
        for removed in ["RAM", "CPU", "DISK", "TKN", "LIVE", "AGK ·"] {
            assert!(!hint.contains(removed), "{hint}");
        }
        // Row h-2 is the hairline above the hint line.
        assert_eq!(row(&buffer, 28).replace('┴', "─"), "─".repeat(120));
        assert_eq!(buffer[(49, 28)].symbol(), "┴");
        assert!(row(&buffer, 0).contains("● 4 working"));
        assert!(!screen(&buffer).contains("42"));
    }

    #[test]
    fn mobile_footer_keeps_all_metrics_and_a_gap_before_live() {
        // On a phone-sized terminal the hint line keeps the chip and drops
        // hints from the end until it fits; a status keeps a gap.
        for mode in [Mode::Control, Mode::Terminal] {
            let mut app = test_app_redesign(Theme::AgentikDark, mode);
            app.status = Some("Theme saved".into());
            let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Unavailable(None));
            let hint = row(&buffer, 26);
            assert!(hint.chars().count() <= 48, "{hint}");
            let chip = if mode == Mode::Control {
                " LIST "
            } else {
                "  TYPING "
            };
            assert!(hint.starts_with(chip), "{hint}");
            assert!(hint.ends_with("Theme saved"), "{hint}");
            assert!(!hint.contains("ssTheme"), "{hint}");
        }
        // Compact drops the hints marked for wide terminals only.
        let compact = keymap::hints(keymap::SESSIONS, true)
            .map(|binding| binding.keys)
            .collect::<Vec<_>>();
        assert_eq!(compact, ["⏎", "n"]);
    }

    #[test]
    fn narrow_footer_never_renders_empty_context_separators() {
        // The context moved to the pane header. With no branch known, it
        // never shows an empty `·` part.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let pane_header = row(&buffer, 2);
        let left = pane_header.split("preview").next().unwrap();
        assert!(
            left.contains("Ship Dusty 1.2 release notes  CLAUDE"),
            "{pane_header}"
        );
        assert!(!left.contains("· ·") && !left.contains("·  ") && !left.trim_end().ends_with('·'));
        // With a known branch it reads `id  KIND  branch`.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.snapshot.objects.clear();
        app.snapshot.objects.push(ControlObject {
            id: "dusty".into(),
            environment: "operator".into(),
            kind: "project".into(),
            slug: "dusty".into(),
            name: "Dusty".into(),
            parent_id: None,
            status: "active".into(),
            path: None,
            metadata: serde_json::json!({ "branch": "release/1.2" }),
            created_at: 0.0,
            updated_at: 0.0,
        });
        let buffer = render_buffer(&mut app, 160, 30, SessionPreview::Unavailable(None));
        assert!(
            row(&buffer, 2).contains("CLAUDE  dusty-release  release/1.2"),
            "{}",
            row(&buffer, 2)
        );
    }

    #[test]
    fn pane_header_shows_tokens_only_above_zero_and_the_cwd() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let buffer = render_buffer(&mut app, 160, 30, SessionPreview::Unavailable(None));
        let pane_header = row(&buffer, 2);
        assert!(!pane_header.contains("tokens"), "{pane_header}");
        assert!(
            pane_header.contains("CLAUDE  dusty-release  /work/dusty-release"),
            "{pane_header}"
        );
        // When it does not fit whole, the cwd is left out, never cut.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        assert!(!row(&buffer, 2).contains("/work"), "{}", row(&buffer, 2));
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let selected = app.selected;
        let name = app.current_session().unwrap().name.clone();
        let runtime = app
            .snapshot
            .runtimes
            .iter_mut()
            .find(|runtime| runtime.name == name)
            .unwrap();
        runtime.model_usage = vec![ModelUsageRecord {
            model: "claude-opus".into(),
            provider: "anthropic".into(),
            input_tokens: 12_000,
            output_tokens: 300,
            ..ModelUsageRecord::default()
        }];
        assert_eq!(app.selected, selected);
        let buffer = render_buffer(&mut app, 160, 30, SessionPreview::Unavailable(None));
        let pane_header = row(&buffer, 2);
        assert!(
            pane_header.contains("claude-opus · 12.3K tokens"),
            "{pane_header}"
        );
        let column = column_of(&buffer, 2, "claude-opus").unwrap();
        assert_eq!(buffer[(column, 2)].fg, app.palette().faint);
        // Session rows no longer carry the cwd or the model.
        assert!(!row(&buffer, 4).contains("/work") && !row(&buffer, 5).contains("/work"));
        assert!(!row(&buffer, 5).contains("claude-opus"));
    }

    #[test]
    fn terminal_mode_reserves_the_last_row_for_the_footer() {
        let text = pane_text();
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Terminal);
        let buffer = render_buffer(&mut app, 100, 28, SessionPreview::Captured(&text));
        assert!(
            row(&buffer, 27).starts_with("  TYPING "),
            "{}",
            row(&buffer, 27)
        );
        assert_eq!(row(&buffer, 26).replace('┴', "─"), "─".repeat(100));
        let pane = app.preview_rect.unwrap();
        assert_eq!(pane.bottom(), 26);
        assert_eq!(pane.y, 3);
    }

    #[test]
    fn entering_a_session_keeps_the_exact_operator_grid_width_and_metadata() {
        let text = pane_text();
        let mut preview = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let preview_buffer = render_buffer(&mut preview, 120, 30, SessionPreview::Captured(&text));
        let mut typing = test_app_redesign(Theme::AgentikDark, Mode::Terminal);
        let typing_buffer = render_buffer(&mut typing, 120, 30, SessionPreview::Captured(&text));
        assert_eq!(preview.preview_rect, typing.preview_rect);
        assert_eq!(
            (preview.preview_width, preview.preview_height),
            (typing.preview_width, typing.preview_height)
        );
        for buffer in [&preview_buffer, &typing_buffer] {
            assert!(
                row(buffer, 2).contains("│  Ship Dusty 1.2 release notes  CLAUDE"),
                "{}",
                row(buffer, 2)
            );
        }
        for y in 3..28 {
            let pane = |buffer: &Buffer| {
                (52..119)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            };
            assert_eq!(pane(&preview_buffer), pane(&typing_buffer), "row {y}");
        }
    }

    #[test]
    fn compact_offline_preview_keeps_the_board_but_removes_instruction_noise() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.focus = Focus::Detail;
        let buffer = render_buffer(
            &mut app,
            48,
            27,
            SessionPreview::Unavailable(Some("pane gone")),
        );
        let output = screen(&buffer);
        assert!(row(&buffer, 0).starts_with(" agk"));
        assert!(output.contains("offline · pane gone"), "{output}");
        for removed in [
            "No live pane snapshot",
            "Fullscreen terminal",
            "Expand",
            "Toggle split preview",
        ] {
            assert!(!output.contains(removed), "leaked {removed:?}");
        }
        assert!(row(&buffer, 26).starts_with(" LIST "));
    }

    #[test]
    fn compact_launcher_uses_letters_without_numbered_agents() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.overlay = Overlay::Launcher(Box::new(app.new_launcher()));
        let output = render(app, 48, 27);
        assert!(
            output.contains("Hermes") && output.contains("Claude"),
            "{output}"
        );
        assert!(!output.contains("1. Hermes") && !output.contains("3. Claude"));
        assert!(
            output.contains(" h   Hermes") && output.contains(" c   Claude"),
            "{output}"
        );
    }

    #[test]
    fn top_menu_survives_full_session_and_control_return() {
        let text = pane_text();
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        for (mode, hide, focus) in [
            (Mode::Control, false, Focus::List),
            (Mode::Terminal, false, Focus::Detail),
            (Mode::Terminal, true, Focus::Detail),
            (Mode::Control, false, Focus::List),
        ] {
            app.mode = mode;
            app.preferences.hide_list_while_typing = hide;
            app.focus = focus;
            let buffer = render_buffer(&mut app, 100, 28, SessionPreview::Captured(&text));
            let header = row(&buffer, 0);
            for name in ["Sessions", "Projects", "Library"] {
                assert!(header.contains(name), "{mode:?} {hide}: {header}");
            }
            assert!(!header.contains("8 ") && !header.contains("Help"));
            let chip = if mode == Mode::Terminal {
                "TYPING"
            } else {
                "LIST"
            };
            assert!(row(&buffer, 27).contains(chip));
        }
    }

    #[test]
    fn terminal_workspace_history_uses_the_same_tail_relative_scroll() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Terminal);
        app.preview_scroll = 4;
        let history = (0..80)
            .map(|line| format!("terminal-history-{line:02}"))
            .collect::<Vec<_>>();
        let output = screen(&render_buffer(
            &mut app,
            100,
            24,
            SessionPreview::History(&history),
        ));
        assert!(output.contains("history -4"), "{output}");
        assert!(output.contains("terminal-history-75"));
        assert!(!output.contains("terminal-history-79"));
        assert!(app.preview_max_scroll > 0);
    }

    fn key_event(code: crossterm::event::KeyCode) -> crossterm::event::KeyEvent {
        crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
    }

    #[test]
    fn mcp_shows_letters_and_the_legend_at_120_columns() {
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            let mut app = screen_app(Screen::Library, theme);
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
            let all = screen(&buffer);
            // The `N more` count is never cut: beside it the legend takes
            // its short form when the full one does not fit (47 columns).
            let footer = row(&buffer, 27);
            assert!(footer.starts_with(" 9 more "), "{all}");
            assert!(footer.contains("C·X·H·O"), "{all}");
            let tall = render(screen_app(Screen::Library, theme), 160, 45);
            assert!(
                tall.contains("C Claude · X Codex · H Hermes · O OpenCode"),
                "{tall}"
            );
            let letters = (0..30).any(|y| {
                let line = row(&buffer, y);
                line.contains("not checked")
                    && ["C", "X", "H", "O"].iter().any(|letter| {
                        line[..line.find("not checked").unwrap()].contains(&format!(" {letter}"))
                    })
            });
            assert!(letters, "{all}");
            let narrow = render(screen_app(Screen::Library, theme), 48, 27);
            assert!(!narrow.contains("C Claude · X Codex"), "{narrow}");
        }
    }

    #[test]
    fn compact_skill_detail_hangs_wrapped_values_and_never_splits_a_path() {
        let mut app = screen_app(Screen::Skills, Theme::AgentikDark);
        crate::input::handle_key_for_layout(
            &mut app,
            key_event(crossterm::event::KeyCode::Enter),
            true,
            true,
        );
        let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Unavailable(None));
        let all = screen(&buffer);
        let paths = row_of(&buffer, "Paths").expect("Paths");
        assert!(row(&buffer, paths).contains("~/.claude/skill"), "{all}");
        assert!(row(&buffer, paths).ends_with("SKILL.md"), "{all}");
        let second = row(&buffer, paths + 1);
        assert!(second.starts_with(&" ".repeat(14)), "{all}");
        assert!(second.contains("SKILL.md") || second.contains('…'), "{all}");
        assert!(!all.lines().any(|line| line.trim() == "LL.md"), "{all}");
        for line in all.lines() {
            if let Some(rest) = line.strip_prefix(' ')
                && rest.starts_with("frontmatter")
            {
                panic!("a wrapped value went back to column 0:\n{all}");
            }
        }
    }

    #[test]
    fn the_palette_input_stays_on_one_row_while_typing() {
        for (width, height) in [(120, 30), (48, 27)] {
            let top = |query: &str| {
                let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
                app.overlay = Overlay::Palette {
                    query: query.into(),
                    selected: 0,
                };
                let buffer =
                    render_buffer(&mut app, width, height, SessionPreview::Unavailable(None));
                overlay_rect(&buffer).expect("palette").y
            };
            assert_eq!(top(""), top("dus"), "{width}x{height}");
            assert_eq!(top(""), top("zzqx"), "{width}x{height}");
        }
    }

    #[test]
    fn no_selection_fill_shows_behind_an_overlay() {
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            for which in [Screen::Launcher, Screen::Palette, Screen::Settings] {
                let mut app = screen_app(which, theme);
                let colors = app.palette();
                let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
                let rect = overlay_rect(&buffer).expect("overlay");
                for y in 0..29 {
                    for x in 0..120 {
                        if !rect.contains((x, y).into()) {
                            assert_ne!(buffer[(x, y)].bg, colors.selection_bg, "{which:?} {x},{y}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn compact_settings_hint_keeps_esc_revert() {
        for settings_row in [SettingsRow::Theme, SettingsRow::Agents] {
            let mut app = settings_at(settings_row, false);
            let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Unavailable(None));
            let hint = row(&buffer, 26);
            assert!(hint.contains("esc revert"), "{settings_row:?}: {hint}");
        }
    }

    #[test]
    fn the_palette_scope_note_is_whole_at_120_columns() {
        let mut app = screen_app(Screen::Palette, Theme::AgentikDark);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let hint = row(&buffer, 29);
        assert!(hint.contains("· settings"), "{hint}");
        assert!(!hint.contains('…'), "{hint}");
    }

    #[test]
    fn the_theme_note_is_one_line_and_compact_health_wraps() {
        let mut app = settings_at(SettingsRow::Theme, false);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let all = screen(&buffer);
        let note = row_of(&buffer, "older themes stay in ctrl-p").expect("note");
        assert!(
            row(&buffer, note).contains("14 older themes stay in ctrl-p"),
            "{all}"
        );
        assert!(!row(&buffer, note + 1).contains("themes stay"), "{all}");
        let mut health = settings_at(SettingsRow::Agents, true);
        let buffer = render_buffer(&mut health, 48, 27, SessionPreview::Unavailable(None));
        let all = screen(&buffer);
        assert!(all.contains("read only while this page is open"), "{all}");
        assert!(
            all.contains("read 2m ago · 141 items · 0 warnings"),
            "{all}"
        );
        let health = row_of(&buffer, "Health").expect("Health");
        for y in health..26 {
            assert!(!row(&buffer, y).contains('…'), "{all}");
        }
        // `s` starts at the Health heading; step 3 adds Data and Signals.
        let data = row_of(&buffer, "  Data").expect("Data");
        assert_eq!(data, health + 1, "{all}");
        assert!(all.contains("Signals"), "{all}");
        // Each value wraps at its separators, never inside a word.
        for piece in [
            "RMUX linked",
            "key to pane 9 ms",
            "frame 4 ms",
            "dropped keys 0",
        ] {
            assert!(all.contains(piece), "{piece}\n{all}");
        }
        // A taller phone shows the whole group, down to the version line.
        let mut tall = settings_at(SettingsRow::Agents, true);
        let buffer = render_buffer(&mut tall, 48, 60, SessionPreview::Unavailable(None));
        let all = screen(&buffer);
        assert!(all.contains("Warnings"), "{all}");
        assert!(all.contains("AGK quits"), "{all}");
    }

    // ------------------------------------------- navigation parity frame

    /// V1: full-width hairlines under the header and above the hint line,
    /// joined to the vertical line; in the Library the line starts under
    /// the section row, so only the bottom joint is drawn.
    #[test]
    fn frame_draws_hairlines_under_the_header_and_above_the_hint_line() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let buffer = render_buffer(&mut app, 160, 45, SessionPreview::Unavailable(None));
        let colors = app.palette();
        for (y, joint) in [(1u16, "┬"), (43, "┴")] {
            for x in 0..160u16 {
                let expected = if x == 52 { joint } else { "─" };
                assert_eq!(buffer[(x, y)].symbol(), expected, "{x},{y}");
                assert_eq!(buffer[(x, y)].fg, colors.hairline, "{x},{y}");
            }
        }
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.set_view(View::Mcp);
        let buffer = render_buffer(&mut app, 160, 45, SessionPreview::Unavailable(None));
        assert_eq!(row(&buffer, 1), "─".repeat(160));
        assert_eq!(buffer[(52, 43)].symbol(), "┴");
        // Compact: plain rules, no vertical line.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Unavailable(None));
        assert_eq!(row(&buffer, 1), "─".repeat(48));
        assert_eq!(row(&buffer, 25), "─".repeat(48));
    }

    /// V2: two blank columns on each side of the vertical line; the selected
    /// row's fill stops before them; the pane keeps a right margin.
    #[test]
    fn the_vertical_line_has_two_blank_columns_on_each_side() {
        let text = pane_text();
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let buffer = render_buffer(&mut app, 160, 45, SessionPreview::Captured(&text));
        let colors = app.palette();
        let selected_y = 4;
        for y in 2..43 {
            assert_eq!(buffer[(52, y)].symbol(), "│", "line {y}");
            for x in [51u16, 53, 54] {
                assert_eq!(buffer[(x, y)].symbol(), " ", "{x},{y}");
            }
            assert_eq!(buffer[(159, y)].symbol(), " ", "right margin {y}");
        }
        // The fill covers the row text and its trailing space, not col 51.
        assert_eq!(buffer[(50, selected_y)].bg, colors.selection_bg);
        assert_eq!(buffer[(50, selected_y)].symbol(), " ");
        assert_ne!(buffer[(51, selected_y)].bg, colors.selection_bg);
        // The pane header and the mirror share the left edge.
        assert_eq!(
            app.preview_rect.map(|rect| (rect.x, rect.width)),
            Some((55, 104))
        );
        assert_eq!(column_of(&buffer, 2, "Ship Dusty"), Some(55));
        assert_eq!((app.preview_width, app.preview_height), (104, 40));
    }

    /// V3a: an untitled session is named once in the pane header, then its
    /// kind and its folder; no `name  name`.
    #[test]
    fn the_pane_header_names_an_untitled_session_once() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Terminal);
        let name = app.current_session().unwrap().name.clone();
        let mut snapshot = app.snapshot.clone();
        for runtime in &mut snapshot.runtimes {
            if runtime.name == name {
                runtime.title = None;
            }
        }
        app.set_snapshot(snapshot);
        assert!(app.select_session_by_name(&name));
        app.mode = Mode::Terminal;
        app.focus = Focus::Detail;
        let buffer = render_buffer(&mut app, 160, 45, SessionPreview::Unavailable(None));
        let header: String = (55..159).map(|x| buffer[(x, 2)].symbol()).collect();
        // Once as the name; the folder after the kind may contain it.
        assert!(!header.contains(&format!("{name}  {name}")), "{header}");
        assert!(header.starts_with(&format!("{name}  CLAUDE  ")), "{header}");
        assert!(header.trim_end().ends_with("● typing · 104×40"), "{header}");
    }

    /// V3b, V3c and the list focus: while the pane owns the keys the line
    /// is in the accent and the other rows go quiet; one Tab gives the list
    /// the focus (LIST chip, live pane, rows at full strength) and the
    /// active view stays lit in both.
    #[test]
    fn typing_and_its_list_focus_show_where_the_keys_go() {
        let text = pane_text();
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Terminal);
        let colors = app.palette();
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Captured(&text));
        assert_eq!(buffer[(49, 10)].fg, colors.accent);
        // The ┬ and ┴ joints take the line's colour, accent included.
        assert_eq!(buffer[(49, 1)].symbol(), "┬");
        assert_eq!(buffer[(49, 1)].fg, colors.accent);
        assert_eq!(buffer[(49, 28)].symbol(), "┴");
        assert_eq!(buffer[(49, 28)].fg, colors.accent);
        let sessions = column_of(&buffer, 0, "Sessions").unwrap();
        assert_eq!(buffer[(sessions, 0)].fg, colors.accent);
        assert!(row(&buffer, 29).contains("TYPING"));
        assert!(
            row(&buffer, 29).contains("tab list"),
            "{}",
            row(&buffer, 29)
        );
        let quiet_row = row_of(&buffer, "AGK-TUI input thread rewrite").unwrap();
        assert_eq!(buffer[(3, quiet_row)].fg, colors.text_muted);

        app.focus = Focus::List;
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Captured(&text));
        assert_eq!(buffer[(49, 10)].fg, colors.hairline);
        assert_eq!(buffer[(49, 1)].fg, colors.hairline);
        assert_eq!(buffer[(sessions, 0)].fg, colors.accent);
        let hint = row(&buffer, 29);
        assert!(hint.trim_start().starts_with("LIST"), "{hint}");
        assert!(
            hint.contains("↑↓ switch   ⏎ type   tab back to typing   ctrl-g list"),
            "{hint}"
        );
        assert!(
            row(&buffer, 2).contains("live · 67×25"),
            "{}",
            row(&buffer, 2)
        );
        assert_eq!(buffer[(3, quiet_row)].fg, colors.text);
        // Same pane geometry as typing: no reflow on Tab.
        assert_eq!(
            app.preview_rect.map(|rect| (rect.x, rect.width)),
            Some((52, 67))
        );
    }

    /// V3d: typing with the list hidden keeps one blank column on each side
    /// of the mirror, and the session is sized to width - 2.
    #[test]
    fn hidden_list_typing_keeps_a_margin_on_each_side() {
        let text = pane_text();
        for (hide, zoom) in [(true, false), (false, true)] {
            let mut app = test_app_redesign(Theme::AgentikDark, Mode::Terminal);
            app.preferences.hide_list_while_typing = hide;
            app.expanded = zoom;
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Captured(&text));
            assert_eq!(
                app.preview_rect.map(|rect| (rect.x, rect.width)),
                Some((1, 118))
            );
            assert_eq!(app.preview_width, 118);
            for y in 3..28 {
                assert_eq!(buffer[(0, y)].symbol(), " ", "left {y}");
                assert_eq!(buffer[(119, y)].symbol(), " ", "right {y}");
            }
            assert_eq!(buffer[(0, 2)].symbol(), " ");
            assert_eq!(column_of(&buffer, 2, "Ship Dusty"), Some(1));
        }
    }

    /// V3e: no `pgup history` hint while a full-screen program owns the
    /// screen; it comes back with the shell.
    #[test]
    fn no_history_hint_while_a_full_screen_program_owns_the_screen() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Terminal);
        let session = app.current_session().unwrap().rmux_session.clone();
        let buffer = render_buffer(&mut app, 160, 30, SessionPreview::Unavailable(None));
        assert!(
            row(&buffer, 29).contains("pgup history"),
            "{}",
            row(&buffer, 29)
        );
        app.pane_facts.insert(
            session,
            crate::data::PaneFacts {
                alternate: true,
                ..crate::data::PaneFacts::default()
            },
        );
        let buffer = render_buffer(&mut app, 160, 30, SessionPreview::Unavailable(None));
        let hint = row(&buffer, 29);
        assert!(!hint.contains("history"), "{hint}");
        assert!(hint.contains("ctrl-g back to list"), "{hint}");
    }

    /// V3f (restored name): a transient status reads on the hint line, set
    /// off from the last hint by `·` and blank columns, never glued to it.
    #[test]
    fn transient_status_is_visible_in_the_one_line_footer() {
        let mut app = quiet(test_app_redesign(Theme::AgentikDark, Mode::Control));
        app.status = Some("This session is running AGK itself".into());
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let hint = row(&buffer, 29);
        assert!(
            hint.ends_with("· This session is running AGK itself"),
            "{hint}"
        );
        let dot = column_of(&buffer, 29, "· This").unwrap();
        for x in dot - 3..dot {
            assert_eq!(buffer[(x, 29)].symbol(), " ", "{hint}");
        }
        assert!(!hint.contains("keys This"), "{hint}");
    }

    /// Tab while typing on a phone width: the list stands beside the pane
    /// under the list focus (perf build), with hints that fit, tab and
    /// ctrl-g included. Typing there names tab too.
    #[test]
    fn compact_typing_keeps_the_list_beside_the_pane_under_its_focus() {
        let text = pane_text();
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Terminal);
        let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Captured(&text));
        let hint = row(&buffer, 26);
        assert!(hint.contains("tab list   ctrl-g back to list"), "{hint}");
        app.focus = Focus::List;
        let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Captured(&text));
        let all = screen(&buffer);
        assert_eq!(buffer[(16, 1)].symbol(), "┬", "{all}");
        assert!(row(&buffer, 2).starts_with(" ● Fix St"), "{all}");
        assert!(row(&buffer, 2).contains("live · 28×22"), "{all}");
        let hint = row(&buffer, 26);
        assert_eq!(
            hint.trim_end(),
            " LIST  ↑↓ move   ⏎ type   tab back   ctrl-g list"
        );
    }

    /// A status while typing on a phone width keeps the ctrl-g hint first
    /// and takes the rest of the line, cut at its end; no hole between.
    #[test]
    fn compact_typing_status_keeps_the_way_out() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Terminal);
        app.status = Some("Copied 3 lines to the clipboard".into());
        let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Unavailable(None));
        let hint = row(&buffer, 26);
        assert!(hint.contains("ctrl-g back to list"), "{hint}");
        assert!(hint.contains("· Copied 3 li"), "{hint}");
        assert!(!hint.contains("li…he"), "{hint}");
        assert!(!hint.contains("list      "), "{hint}");
        app.status = Some("Theme saved".into());
        let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Unavailable(None));
        let hint = row(&buffer, 26);
        assert!(hint.contains("ctrl-g back to list"), "{hint}");
        assert!(hint.ends_with("· Theme saved"), "{hint}");
    }

    fn identity_app(theme: Theme) -> App {
        let mut app = test_app_redesign(theme, Mode::Control);
        let mut snapshot = app.snapshot.clone();
        let mut synced = runtime(
            "x-chat-launch-1a2b",
            Some("Continue launch"),
            "hermes",
            Some("altreality"),
            "synced",
            30.0,
            0.5,
            false,
        );
        synced.managed = false;
        synced.source = crate::data::Source::HermesChat("discord".into());
        let mut external = runtime(
            "zz-probe",
            None,
            "shell",
            Some("AGK-TUI"),
            "working",
            15.0,
            0.7,
            true,
        );
        external.managed = false;
        external.source = crate::data::Source::External;
        snapshot.runtimes.insert(0, synced);
        snapshot.runtimes.insert(1, external);
        app.set_snapshot(snapshot);
        app
    }

    /// STEP4-SPEC §2: line 2 starts with the tag in a fixed six-column
    /// slot (columns 3..9), in the muted role and never the accent; the
    /// source (`via discord`, `external`) follows it.
    #[test]
    fn row_tag_fixed_column() {
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            for depth in [ColorDepth::TrueColor, ColorDepth::Ansi16] {
                for (width, height) in [(48u16, 27u16), (120, 30)] {
                    let mut app = identity_app(theme);
                    app.terminal.depth = depth;
                    let colors = app.palette();
                    let buffer =
                        render_buffer(&mut app, width, height, SessionPreview::Unavailable(None));
                    let label = format!("{theme:?} {depth:?} {width}x{height}");
                    let mut tags = 0;
                    for y in 2..height - 2 {
                        let line = row(&buffer, y);
                        let slot = line.chars().skip(3).take(6).collect::<String>();
                        let tag = slot.trim_end();
                        if !PROVIDER_TAGS.contains(&tag) || !line.starts_with("   ") {
                            continue;
                        }
                        tags += 1;
                        assert_eq!(line.chars().nth(9), Some(' '), "{label}: {line}");
                        assert_eq!(line.chars().nth(10), Some(' '), "{label}: {line}");
                        for x in 3..3 + tag.len() as u16 {
                            assert_ne!(buffer[(x, y)].fg, colors.accent, "{label}: {line}");
                        }
                    }
                    assert!(tags >= 4, "{label}: {tags} tags\n{}", screen(&buffer));
                    let all = screen(&buffer);
                    assert!(all.contains("HERMES  via discord · "), "{label}\n{all}");
                    assert!(all.contains("SHELL   external · AGK-TUI"), "{label}\n{all}");
                    assert!(all.contains("CLAUDE  dusty · asks"), "{label}\n{all}");
                }
            }
        }
    }

    /// One-line rows put the tag between the glyph and the name, a row
    /// that needs you included.
    #[test]
    fn one_line_needs_you_row_keeps_the_tag() {
        for width in [48u16, 120] {
            let mut app = identity_app(Theme::AgentikDark);
            app.preferences.row_lines = crate::theme::RowLines::One;
            let colors = app.palette();
            let buffer = render_buffer(&mut app, width, 30, SessionPreview::Unavailable(None));
            let dusty = (2..28)
                .find(|y| row(&buffer, *y).starts_with(" ◆ "))
                .unwrap();
            let line = row(&buffer, dusty);
            assert!(line.starts_with(" ◆ CLAUDE Ship Dusty"), "{line}");
            assert_ne!(buffer[(3, dusty)].fg, colors.accent);
            assert!(
                (2..28).any(|y| row(&buffer, y).starts_with(" ○ HERMES Continue")),
                "{width}"
            );
        }
    }

    #[test]
    fn archive_rows_and_detail_name_the_provider() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.view = View::Archive;
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let all = screen(&buffer);
        assert!(all.contains("CLAUDE  raycast · ⏎ resumes"), "{all}");
        assert!(all.contains("SHELL   "), "{all}");
        assert!(all.contains("Provider"), "{all}");
        assert!(all.contains("Source"), "{all}");
    }

    /// STEP4-SPEC §3.3: the header says the session's real size.
    #[test]
    fn header_size_forms() {
        let header = |source: Option<(u16, u16)>, width: u16, height: u16| {
            let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
            app.preview_source = source;
            let colors = app.palette();
            let buffer = render_buffer(&mut app, width, height, SessionPreview::Unavailable(None));
            let line = row(&buffer, 2);
            let warn = column_of(&buffer, 2, " of ").map(|x| buffer[(x + 1, 2)].fg);
            (line, warn, colors.warning)
        };
        let (line, warn, color) = header(Some((200, 50)), 120, 30);
        assert!(line.ends_with("preview · 67×25 of 200×50"), "{line}");
        assert_eq!(warn, Some(color));
        let (line, _, _) = header(Some((28, 22)), 120, 30);
        assert!(line.ends_with("preview · 28×22 · small"), "{line}");
        let (line, _, _) = header(Some((67, 25)), 120, 30);
        assert!(line.ends_with("preview · 67×25"), "{line}");
        // An agent previewed beside the list under its floor says narrow.
        let (line, _, _) = header(None, 100, 30);
        assert!(line.ends_with("preview · 55×25 · narrow"), "{line}");
    }

    /// STEP4-SPEC §3.3: a faint `›` in the pane's last column on each row
    /// with content past the pane's right edge, and nowhere else.
    #[test]
    fn crop_marker() {
        use rmux_sdk::{PaneCell, PaneCursor, PaneGlyph, PaneSnapshot};
        let (cols, rows) = (200u16, 25u16);
        let mut cells = vec![PaneCell::blank(); usize::from(cols) * usize::from(rows)];
        for row_index in 22..25usize {
            cells[row_index * usize::from(cols) + 150] =
                PaneCell::new(PaneGlyph::new("X".to_string(), 1));
        }
        cells[0] = PaneCell::new(PaneGlyph::new("a".to_string(), 1));
        let snapshot = PaneSnapshot::new(cols, rows, cells, PaneCursor::new(0, 0, false, 0))
            .unwrap()
            .with_revision(3);
        let state = PaneState::from_snapshot(snapshot);
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.preview_source = Some((cols, 50));
        let colors = app.palette();
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Live(&state));
        let pane = app.preview_rect.unwrap();
        let x = pane.right() - 1;
        assert_eq!(x, 118);
        for y in pane.y..pane.bottom() {
            let marked = (pane.y + 22..pane.y + 25).contains(&y);
            assert_eq!(buffer[(x, y)].symbol() == "›", marked, "row {y}");
            if marked {
                assert_eq!(buffer[(x, y)].fg, colors.faint);
            }
        }
        // A snapshot that fits has no marker.
        let fits = PaneSnapshot::new(
            60,
            2,
            vec![PaneCell::new(PaneGlyph::new("b".to_string(), 1)); 120],
            PaneCursor::new(0, 0, false, 0),
        )
        .unwrap()
        .with_revision(4);
        let state = PaneState::from_snapshot(fits);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Live(&state));
        assert!((3..28).all(|y| buffer[(118, y)].symbol() != "›"));
    }

    // ------------------------------------------------------- step 4c

    fn providers_screen(theme: Theme) -> App {
        let mut app = quiet(test_app_redesign(theme, Mode::Control));
        app.clock = Some(1_796_570_030.0);
        app.set_providers(crate::providers::fixtures::snapshot());
        app.set_view(View::Providers);
        app
    }

    /// Every `@` on screen follows a masked local part (`c***@`).
    fn assert_masked(text: &str, label: &str) {
        let chars = text.chars().collect::<Vec<_>>();
        for (index, character) in chars.iter().enumerate() {
            if *character == '@' {
                assert!(
                    index > 0 && chars[index - 1] == '*',
                    "{label}: unmasked address near {:?}",
                    chars[index.saturating_sub(12)..(index + 4).min(chars.len())]
                        .iter()
                        .collect::<String>()
                );
            }
        }
    }

    #[test]
    fn no_unmasked_email_in_any_rendered_buffer() {
        for theme in Theme::ALL {
            for (width, height) in [(120, 30), (48, 27)] {
                let mut app = providers_screen(theme);
                let buffer =
                    render_buffer(&mut app, width, height, SessionPreview::Unavailable(None));
                let text = screen(&buffer);
                assert_masked(&text, &format!("{theme:?} {width}x{height}"));
                // The action sheet and the detail too.
                app.overlay = Overlay::ProviderSheet {
                    id: "claude:cc9".into(),
                    selected: 0,
                };
                let text = render(app, width, height);
                assert_masked(&text, &format!("sheet {theme:?} {width}x{height}"));
            }
        }
    }

    #[test]
    fn redesign_screens_render_providers_wide_and_compact() {
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            let mut app = providers_screen(theme);
            let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
            let text = screen(&buffer);
            let header = row(&buffer, 0);
            assert!(header.contains("Library   Providers"), "{header}");
            for needle in [
                "Claude 9   Codex 1   Local 2",
                "relay 40s",
                "qwen-unlocked        17 GB",
                "OLED cc9 · auto off (LLM Usage) · sync ok",
                "ACCOUNT",
                "Claude Code · relay cap 95% per role (AGK) · tunnel ok",
                "› cc9",
                "≥95 cap",
                "reconnect needed",
                "cooling until",
                "role missions",
                "Codex",
                "Local · Ollama 127.0.0.1:11434 up",
            ] {
                assert!(text.contains(needle), "{theme:?}: {needle}\n{text}");
            }
            // The detail of cc9 names both sources that disagree.
            assert!(text.contains("LLM Usage 58% · 62% (differs)"), "{text}");
            let hint = row(&buffer, 29);
            assert!(
                hint.starts_with(" LIST  ↑↓ move   tab group   ⏎ actions   a add"),
                "{hint}"
            );
            assert!(hint.contains("providers read"), "{hint}");
            // 48x27: the short labels and the compact rows.
            let mut app = providers_screen(theme);
            let buffer = render_buffer(&mut app, 48, 27, SessionPreview::Unavailable(None));
            let text = screen(&buffer);
            assert!(
                row(&buffer, 0).starts_with(" agk   Ses   Proj   Lib   Prov"),
                "{text}"
            );
            assert!(text.contains("OLED cc9 · auto off"), "{text}");
            assert!(text.contains("5h  41% wk  62%"), "{text}");
            assert!(text.contains("qwen-unlocked"), "{text}");
            for y in 0..27 {
                assert!(row(&buffer, y).chars().count() <= 48);
            }
        }
    }

    #[test]
    fn accent_used_once_for_the_current_oled_sign_in() {
        let mut app = providers_screen(Theme::AgentikDark);
        let accent = app.resolved_palette().palette.accent;
        // Move the selection off cc9 so its marker is not the accent.
        app.select_index(3);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let snapshot = app.providers.clone().unwrap();
        let mut accented = Vec::new();
        for account in snapshot.accounts.iter() {
            let pattern = format!("  {} ", account.short);
            let Some(y) = (2..28).find(|y| {
                row(&buffer, *y).starts_with(&format!(" {pattern}"))
                    || row(&buffer, *y).starts_with(&format!(" ›{}", &pattern[1..]))
            }) else {
                continue;
            };
            let x = column_of(&buffer, y, &account.short).unwrap();
            if buffer[(x, y)].fg == accent {
                accented.push(account.short.clone());
            }
        }
        assert_eq!(accented, ["cc9"]);
    }

    #[test]
    fn compact_header_keeps_the_needs_you_count() {
        for (width, counts, expected) in [
            (48u16, (1, 10, 12), "◆ 1"),
            (44, (1, 2, 3), "◆ 1"),
            (36, (3, 0, 0), "◆ 3"),
        ] {
            let mut app = quiet(test_app_redesign(Theme::AgentikDark, Mode::Control));
            app.counts = crate::model::Counts {
                needs_you: counts.0,
                working: counts.1,
                idle: counts.2,
            };
            let buffer = render_buffer(&mut app, width, 16, SessionPreview::Unavailable(None));
            let header = row(&buffer, 0);
            assert!(header.contains(expected), "{width}: {header:?}");
            assert!(header.chars().count() <= usize::from(width), "{header}");
            // The tabs drawn are the tabs a click finds.
            for (range, top) in layout::header_hits(width, app.view, true, app.counts.needs_you) {
                let drawn = (range.start..range.end)
                    .map(|x| buffer[(x, 0)].symbol())
                    .collect::<String>();
                assert_eq!(drawn, top.short_label(), "{width}");
            }
        }
    }

    #[test]
    fn providers_group_row_marks_the_current_group_in_text_not_the_accent() {
        let mut app = providers_screen(Theme::AgentikDark);
        let palette = app.resolved_palette().palette;
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let y = (1..6)
            .find(|y| row(&buffer, *y).starts_with(" All"))
            .expect("group row");
        assert_ne!(buffer[(1, y)].fg, palette.accent);
        assert_eq!(buffer[(1, y)].fg, palette.text);
        // The policy shares the row only when every label fits beside it.
        assert!(row(&buffer, y).contains("OLED cc9"), "{}", row(&buffer, y));
        let buffer = render_buffer(&mut app, 80, 24, SessionPreview::Unavailable(None));
        let labels = row(&buffer, y);
        assert!(
            labels.contains("Hermes") && labels.contains("Other"),
            "{labels}"
        );
        assert!(
            row(&buffer, y + 1).contains("OLED cc9"),
            "{}",
            row(&buffer, y + 1)
        );
    }

    #[test]
    fn providers_hint_line_follows_the_keymap_rank_order() {
        let mut app = providers_screen(Theme::AgentikDark);
        let buffer = render_buffer(&mut app, 200, 30, SessionPreview::Unavailable(None));
        let hint = row(&buffer, 29);
        assert!(
            hint.contains(
                "↑↓ move   tab group   ⏎ actions   a add   c reconnect   / filter   d disconnect   u use on OLED   ctrl-p commands   y copy id   F5 rescan"
            ),
            "{hint}"
        );
    }

    #[test]
    fn providers_routes_heading_keeps_its_legend_when_narrow() {
        let mut app = quiet(test_app_redesign(Theme::AgentikDark, Mode::Control));
        let name = app.current_session().unwrap().name.clone();
        let mut snapshot = crate::providers::fixtures::snapshot();
        snapshot.routes.insert(
            name,
            crate::providers::SessionRoute {
                system: "rmux".into(),
                provider: "Claude".into(),
                account: "cc9*".into(),
            },
        );
        app.set_providers(snapshot);
        app.set_view(View::Providers);
        // Scroll to the end of the list, where the routes are.
        let last = app
            .providers
            .as_ref()
            .unwrap()
            .accounts
            .len()
            .saturating_sub(1);
        app.select_index(last);
        let text = render(app, 48, 27);
        assert!(
            text.contains("Sessions · * follows the OLED sign-in"),
            "{text}"
        );
    }

    #[test]
    fn stale_tunnel_down_llm_usage_closed_and_sync_drift_have_visible_text() {
        let mut app = providers_screen(Theme::AgentikDark);
        let mut snapshot = app.providers.clone().unwrap();
        snapshot.tunnel_up = Some(false);
        snapshot.relay_stale = true;
        snapshot.policy.rollover = true;
        snapshot.policy.llm_usage_running = Some(false);
        snapshot.policy.sync.as_mut().unwrap().in_sync = false;
        snapshot.policy.sync.as_mut().unwrap().drift = 2;
        snapshot.quota_ok = Some(false);
        app.set_providers(snapshot);
        let text = render(app, 120, 30);
        for needle in [
            "relay tunnel down: T3 and Hermes seat routes fail; plain claude unaffected",
            "AGK relay unreachable: rows kept from the last read",
            "quota feed down",
            "LLM Usage closed: auto-switch paused",
            "sync drift: 2 paths out of sync",
            "tunnel down",
        ] {
            assert!(text.contains(needle), "{needle}\n{text}");
        }
        // Before the first read the view says so.
        let mut empty = quiet(test_app_redesign(Theme::AgentikDark, Mode::Control));
        empty.set_view(View::Providers);
        assert!(render(empty, 120, 30).contains("Providers not read yet · F5 reads them"));
    }

    #[test]
    fn sessions_row_shows_system_provider_account_at_120_and_only_in_pane_header_at_48() {
        let mut app = quiet(test_app_redesign(Theme::AgentikDark, Mode::Control));
        let name = app.current_session().unwrap().name.clone();
        let mut snapshot = crate::providers::fixtures::snapshot();
        snapshot.routes.insert(
            name.clone(),
            crate::providers::SessionRoute {
                system: "rmux".into(),
                provider: "Claude".into(),
                account: "cc9*".into(),
            },
        );
        app.set_providers(snapshot);
        let buffer = render_buffer(&mut app, 160, 45, SessionPreview::Unavailable(None));
        let header = row(&buffer, 2);
        assert!(header.contains("rmux · cc9*"), "{header}");
        // The Providers view lists the session with its full cell.
        app.set_view(View::Providers);
        let text = render(app, 160, 45);
        assert!(text.contains("rmux · Claude · cc9*"), "{text}");
    }

    #[test]
    fn last_account_scrolls_the_providers_list_to_the_sessions_routes() {
        let mut app = quiet(test_app_redesign(Theme::AgentikDark, Mode::Control));
        let name = app.current_session().unwrap().name.clone();
        let mut snapshot = crate::providers::fixtures::snapshot();
        snapshot.routes.insert(
            name,
            crate::providers::SessionRoute {
                system: "rmux".into(),
                provider: "Claude".into(),
                account: "seat cc12".into(),
            },
        );
        app.set_providers(snapshot);
        app.set_view(View::Providers);
        let last = app.providers.as_ref().unwrap().accounts.len() - 1;
        // 80x24: the accounts alone fill the list.
        let text = screen(&render_buffer(
            &mut app,
            80,
            24,
            SessionPreview::Unavailable(None),
        ));
        assert!(!text.contains("rmux · Claude · seat cc12"), "{text}");
        app.select_index(last);
        let text = screen(&render_buffer(
            &mut app,
            80,
            24,
            SessionPreview::Unavailable(None),
        ));
        assert!(text.contains("rmux · Claude · seat cc12"), "{text}");
        assert!(
            text.contains(" › "),
            "the selection stays on screen\n{text}"
        );
    }

    #[test]
    fn provider_sheet_lists_valid_actions_and_reasons() {
        let mut app = providers_screen(Theme::AgentikDark);
        app.overlay = Overlay::ProviderSheet {
            id: "claude:cc5".into(),
            selected: 0,
        };
        let text = render(app, 120, 30);
        for needle in [
            "cc5 · reconnect needed",
            "Reconnect on AGK (claude-add-account)",
            "Reconnect in LLM Usage (OLED)",
            "Use on OLED",
            "Studio seat (role default)",
            "Disconnect · via Discord /accounts",
            "Copy short id",
        ] {
            assert!(text.contains(needle), "{needle}\n{text}");
        }
        // 48 columns: a long reason is cut, never the item it explains.
        let mut app = providers_screen(Theme::AgentikDark);
        app.overlay = Overlay::ProviderSheet {
            id: "claude:cc9".into(),
            selected: 0,
        };
        let text = render(app, 48, 27);
        for needle in [
            " Reconnect on",
            " Use on OLED",
            " Disconnect",
            " Copy short id",
        ] {
            assert!(text.contains(needle), "{needle}\n{text}");
        }
    }
}
