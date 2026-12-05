use std::cell::Cell;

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
    data::{ControlObject, DETECTED_STATUS, RuntimeRecord},
    input::{LAUNCHER_LETTERS, palette_items},
    keymap,
    layout::{self, FrameLayout},
    model::{App, Density, Focus, Mode, Overlay, SessionKind, SettingsSection, StateKind, View},
    selection::PreviewGrid,
    system_info::{UNKNOWN, format_percent, format_token_total},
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
    let frame_layout = layout::frame_layout(
        Size::new(area.width, area.height),
        app.view,
        app.mode,
        app.focus,
        app.preferences.split_preview,
        app.preferences.hide_list_while_typing,
    );
    draw_header(frame, app, &frame_layout, colors);
    if let Some(hairline) = frame_layout.hairline
        && frame_layout.list.width > 0
        && frame_layout.detail.width > 0
    {
        draw_hairline(frame, hairline, colors);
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
        View::Settings => draw_settings(frame, app, content, size, colors),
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
    let typing = app.mode == Mode::Terminal;
    let compact = frame_layout.compact;
    let active = if app.view == View::Settings {
        None
    } else {
        app.view.top()
    };
    let mut left = vec![Span::styled(" agk", text(colors))];
    let mut column = 4u16;
    for (range, top) in layout::header_hits(rect.width, app.view, compact) {
        left.push(Span::raw(" ".repeat(usize::from(range.start - column))));
        let style = if !typing && (Some(top) == active || compact) {
            Style::default().fg(colors.accent)
        } else {
            muted(colors)
        };
        left.push(Span::styled(top.label(), style));
        column = range.end;
    }
    if compact && app.view == View::Settings {
        left.push(Span::raw("   "));
        let style = if typing {
            muted(colors)
        } else {
            Style::default().fg(colors.accent)
        };
        left.push(Span::styled("Settings", style));
        left.push(Span::styled(" ›", faint(colors)));
    } else if compact {
        left.push(Span::styled(" ›", faint(colors)));
    } else if app.view == View::Settings {
        left.push(Span::raw("   "));
        left.push(Span::styled("Settings", Style::default().fg(colors.accent)));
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
    if compact {
        vec![items(false, false)]
    } else {
        vec![items(true, true), items(true, false), items(false, false)]
    }
}

fn draw_hairline(frame: &mut Frame, rect: Rect, colors: Palette) {
    let lines = (0..rect.height)
        .map(|_| Line::styled("│", Style::default().fg(colors.hairline)))
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), rect);
}

// ------------------------------------------------------------- hint line

/// The keymap context of the hint line right now.
pub fn hint_context(app: &App) -> u16 {
    match &app.overlay {
        Overlay::None => {}
        Overlay::Search { .. } => return keymap::SEARCH,
        Overlay::Palette { .. } => return keymap::PALETTE,
        Overlay::NewKind { .. } => return keymap::PICKER,
        Overlay::ConfirmClose { .. } | Overlay::ConfirmQuit => return keymap::CONFIRM,
        Overlay::KeySheet { .. } => return keymap::KEYSHEET,
        Overlay::CustomTheme { .. } => return keymap::EDITOR,
        Overlay::NewName { .. }
        | Overlay::NewAgentConversation { .. }
        | Overlay::RenameSession { .. }
        | Overlay::TitleSession { .. } => return keymap::FIELD,
    }
    if app.mode == Mode::Terminal {
        return keymap::TYPING;
    }
    match app.view {
        View::Sessions => keymap::SESSIONS,
        View::Projects => keymap::PROJECTS,
        View::Settings if app.focus == Focus::List => keymap::SETTINGS_NAV,
        View::Settings => keymap::SETTINGS,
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
    let status = app
        .status
        .as_deref()
        .map(|status| abbreviate(status, width / 2))
        .unwrap_or_default();
    let status_width = status.chars().count();
    let budget = width.saturating_sub(spans_width(&spans) + status_width + 2);
    let kind = app
        .current_session()
        .map(|runtime| kind_word(runtime).to_owned())
        .unwrap_or_else(|| "the agent".into());
    let section = app.settings_section();
    let bindings = keymap::hints(context, compact)
        .filter(|binding| {
            context != keymap::SETTINGS
                || (keymap::in_settings_section(binding.cmd, section)
                    && (binding.cmd != keymap::Cmd::ThemeEdit || app.theme == Theme::Custom))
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
    let mut used = 0usize;
    let mut first = true;
    for binding in bindings {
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
            spans.push(Span::raw("   "));
        }
        spans.extend(hint);
        used += hint_width;
        first = false;
    }
    let right = if status.is_empty() {
        Vec::new()
    } else {
        vec![Span::styled(status, muted(colors)), Span::raw(" ")]
    };
    draw_split_row(frame, rect, spans, right, Style::default());
}

// -------------------------------------------------------------- sessions

/// The rows of a list below the inline filter row, when one is shown.
pub fn list_rows(app: &App, list: Rect) -> Rect {
    if filter_row_shown(app) && list.height > 0 {
        Rect::new(list.x, list.y + 1, list.width, list.height - 1)
    } else {
        list
    }
}

fn filter_row_shown(app: &App) -> bool {
    app.view != View::Settings
        && (!app.query.is_empty() || matches!(app.overlay, Overlay::Search { .. }))
}

/// Lines per list item in the current view; click mapping uses it.
pub fn list_row_height(app: &App) -> u16 {
    match app.view {
        View::Mcp | View::Skills | View::Settings => 1,
        _ => 2,
    }
}

/// The inline filter: `/value▌` while editing, `/query` while kept.
fn draw_filter_row(frame: &mut Frame, app: &App, list: Rect, count: usize, colors: Palette) {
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
    selectable(frame, &app.list_offset, rows, items, app.selected, colors);
    if app.focus == Focus::Detail {
        dim_unfocused(frame.buffer_mut(), list_area, colors);
    }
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

/// The lowercase kind shown on a row; an Unlock session reads `unlock`.
fn kind_word(runtime: &RuntimeRecord) -> String {
    if runtime.hermes_profile.as_deref() == Some("unlock-agent") {
        "unlock".into()
    } else {
        runtime.kind.to_ascii_lowercase()
    }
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
    let age = age(app.now(), runtime.last_activity);
    let quiet = matches!(state.kind, StateKind::Idle | StateKind::Ended);
    let name_style = if dimmed || quiet {
        muted(colors)
    } else {
        text(colors)
    };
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
        Span::styled(age, faint(colors)),
        Span::raw(" "),
    ]);
    let mut detail = format!(
        "   {} · {} · {}",
        kind_word(runtime),
        row_project(runtime),
        state.word
    );
    if state.kind == StateKind::Ended && runtime.resumable() {
        detail.push_str(" · ⏎ resumes");
    }
    if runtime.hermes_profile.as_deref() == Some("unlock-agent") {
        detail.push_str(" · local, no cloud");
    }
    let detail = abbreviate_end(&detail, width.saturating_sub(1));
    let second = Line::styled(
        format!("{detail:<width$}", width = width),
        if dimmed { faint(colors) } else { muted(colors) },
    );
    ListItem::new(vec![first, second])
}

fn draw_sessions(
    frame: &mut Frame,
    app: &mut App,
    preview: SessionPreview<'_>,
    frame_layout: &FrameLayout,
    colors: Palette,
) {
    let typing = app.mode == Mode::Terminal;
    let list = frame_layout.list;
    if list.width > 0 {
        let records = app.filtered_sessions().collect::<Vec<_>>();
        draw_filter_row(frame, app, list, records.len(), colors);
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
        selectable(
            frame,
            &app.list_offset,
            list_rows(app, list),
            items,
            app.selected,
            colors,
        );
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
        SessionPreview::Live(state) => frame.render_widget(PaneWidget::new(state), pane),
        SessionPreview::Captured(lines) => {
            let visible = usize::from(pane.height.max(1));
            let start = lines.len().saturating_sub(visible);
            let rows = lines[start..]
                .iter()
                .map(|line| Line::styled(line.clone(), text(colors)));
            frame.render_widget(Paragraph::new(Text::from_iter(rows)), pane);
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

/// The one line shown when a pane cannot be mirrored.
fn unavailable_line(app: &App, detail: Option<&str>) -> String {
    let detail = detail.map(str::trim).filter(|detail| !detail.is_empty());
    match app.current_session() {
        Some(runtime) if !runtime.live => {
            let at = local_hour_minute(runtime.last_activity);
            if runtime.resumable() {
                format!("ended {at} · ⏎ resumes")
            } else {
                format!("ended {at}")
            }
        }
        _ => match detail {
            Some(detail) => format!("offline · {detail}"),
            None => "offline".into(),
        },
    }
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
            vec![Span::styled(
                if rect.x == 0 {
                    " No session selected"
                } else {
                    "No session selected"
                },
                muted(colors),
            )],
            Vec::new(),
            Style::default(),
        );
        return;
    };
    // A full-width pane header starts at the screen edge; the gutter keeps
    // it in line with the header and the list rows.
    let gutter = if rect.x == 0 { " " } else { "" };
    let mut left = vec![
        Span::raw(gutter),
        Span::styled(runtime.display_name().to_owned(), text(colors)),
        Span::raw("  "),
    ];
    let place = match session_branch(app, runtime) {
        Some(branch) => format!("{} · {branch}", runtime.name),
        None => runtime.name.clone(),
    };
    left.push(Span::styled(place, muted(colors)));
    if let Some(usage) = runtime
        .model_usage
        .first()
        .filter(|usage| usage.io_tokens() > 0)
    {
        left.push(Span::styled(
            format!(
                "   {} · {} tokens",
                usage.model,
                format_token_total(usage.io_tokens())
            ),
            faint(colors),
        ));
    }
    let size = format!("{}×{}", app.preview_width, app.preview_height);
    let right = if app.preview_scroll > 0 {
        vec![Span::styled(
            format!("history -{}", app.preview_scroll),
            muted(colors),
        )]
    } else if app.mode == Mode::Terminal {
        vec![
            Span::styled("live", Style::default().fg(colors.success)),
            Span::styled(format!(" · {size}"), faint(colors)),
        ]
    } else {
        vec![Span::styled(format!("preview · {size}"), faint(colors))]
    };
    // The working directory left the list rows. It is shown here only when
    // it fits whole, so it never pushes out the parts before it.
    let cwd = format!("   {}", home_relative(&runtime.cwd));
    let room = usize::from(rect.width).saturating_sub(spans_width(&right) + 1);
    if !runtime.cwd.trim().is_empty()
        && spans_width(&left) + Span::raw(cwd.as_str()).width() <= room
    {
        left.push(Span::styled(cwd, faint(colors)));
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

// --------------------------------------------------------------- library

/// Body row 0 of the Library: the five sections with their counts.
fn draw_sections(frame: &mut Frame, app: &App, rect: Rect, colors: Palette) {
    if rect.height == 0 {
        return;
    }
    let counts = [
        app.snapshot.agents.len(),
        app.snapshot.os_packages.len(),
        app.snapshot.mcp_servers.len(),
        app.snapshot.skills.len(),
        app.snapshot.rules.len(),
    ];
    let mut spans = vec![Span::raw(" ")];
    for (index, (section, count)) in View::LIBRARY.iter().zip(counts).enumerate() {
        if index > 0 {
            spans.push(Span::raw("   "));
        }
        let style = if *section == app.view {
            text(colors)
        } else {
            muted(colors)
        };
        spans.push(Span::styled(format!("{} {count}", section.label()), style));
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

fn draw_mcp(frame: &mut Frame, app: &App, area: Rect, size: Density, colors: Palette) {
    let (list_area, detail_area) = panes(app, area, size);
    if list_area.width > 0 {
        let items = app
            .filtered_mcp()
            .map(|record| {
                ListItem::new(Line::from(vec![
                    Span::styled(
                        " ● ",
                        Style::default().fg(status_color(&record.status, colors)),
                    ),
                    Span::styled(record.name.clone(), Style::default().fg(colors.text)),
                    Span::styled(
                        format!(
                            "  {} · {} · {}",
                            record.sources.join(" + "),
                            record.transport,
                            record.status
                        ),
                        Style::default().fg(colors.text_muted),
                    ),
                ]))
            })
            .collect();
        draw_list(frame, app, list_area, items, colors);
    }
    if detail_area.width > 0 {
        let text = app.current_mcp().map_or_else(
            || Text::from("No MCP servers are configured."),
            |record| {
                let mut lines = vec![
                    item_title(&record.name, "MCP server", colors),
                    Line::raw(""),
                    field("Sources", &record.sources.join(" + "), colors),
                    field("Transport", &record.transport, colors),
                    field("Status", &record.status, colors),
                    Line::raw(""),
                    Line::styled(
                        "Credentials and arguments are intentionally redacted.",
                        Style::default().fg(colors.text_muted),
                    ),
                ];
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
                                    " ● ",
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
        let items = app
            .filtered_skills()
            .map(|record| {
                ListItem::new(Line::from(vec![
                    Span::styled(" · ", Style::default().fg(colors.text_muted)),
                    Span::styled(record.name.clone(), Style::default().fg(colors.text)),
                    Span::styled(
                        format!("   {}", record.source),
                        Style::default().fg(colors.text_muted),
                    ),
                ]))
            })
            .collect();
        draw_list(frame, app, list_area, items, colors);
    }
    if detail_area.width > 0 {
        let text = app.current_skill().map_or_else(
            || Text::from("No Hermes, Claude, or Codex skills were discovered."),
            |record| {
                Text::from(vec![
                    item_title(&record.name, "skill", colors),
                    Line::raw(""),
                    field("Source", &record.source, colors),
                    field("Status", &record.status, colors),
                    Line::raw(""),
                    Line::styled(
                        "Skill contents remain owned by their native registry.",
                        Style::default().fg(colors.text_muted),
                    ),
                ])
            },
        );
        detail(frame, detail_area, text, app, colors);
    }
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

fn draw_system(frame: &mut Frame, app: &App, area: Rect, colors: Palette) {
    let mut lines = vec![
        heading("Host", colors),
        field(
            "Working dir",
            &app.footer
                .cwd
                .as_deref()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| UNKNOWN.into()),
            colors,
        ),
        field(
            "Git branch",
            app.footer.git_branch.as_deref().unwrap_or("—"),
            colors,
        ),
        field("CPU", &format_percent(app.footer.cpu_percent), colors),
        field("RAM", &format_percent(app.footer.ram_percent), colors),
        field("Disk", &format_percent(app.footer.disk_percent), colors),
        Line::raw(""),
        heading("Registries", colors),
        field("Sessions", &app.snapshot.runtimes.len().to_string(), colors),
        field("Objects", &app.snapshot.objects.len().to_string(), colors),
        field("Agents", &app.snapshot.agents.len().to_string(), colors),
        field(
            "OS packages",
            &app.snapshot.os_packages.len().to_string(),
            colors,
        ),
        field(
            "MCP servers",
            &app.snapshot.mcp_servers.len().to_string(),
            colors,
        ),
        field("Skills", &app.snapshot.skills.len().to_string(), colors),
        field("Rules", &app.snapshot.rules.len().to_string(), colors),
        field(
            "Tokens",
            &if app.snapshot.model_usage.is_empty() {
                UNKNOWN.to_owned()
            } else {
                format_token_total(app.snapshot.token_total)
            },
            colors,
        ),
    ];
    lines.extend([Line::raw(""), heading("Model usage", colors)]);
    if app.snapshot.model_usage.is_empty() {
        lines.push(Line::styled(
            "No attributed Hermes model usage yet",
            Style::default().fg(colors.text_muted),
        ));
    } else {
        for usage in &app.snapshot.model_usage {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("● {}", usage.model),
                    Style::default().fg(colors.text),
                ),
                Span::styled(
                    format!(" · {}", usage.provider),
                    Style::default().fg(colors.text_muted),
                ),
            ]));
            lines.push(Line::styled(
                format!(
                    "  I/O {} · cache R {}/W {} · reasoning {} · {} calls",
                    format_token_total(usage.io_tokens()),
                    format_token_total(usage.cache_read_tokens),
                    format_token_total(usage.cache_write_tokens),
                    format_token_total(usage.reasoning_tokens),
                    usage.api_calls,
                ),
                Style::default().fg(colors.text_muted),
            ));
        }
    }
    if !app.snapshot.profiles.is_empty() {
        lines.extend([Line::raw(""), heading("Profiles", colors)]);
        lines.extend(app.snapshot.profiles.iter().map(|profile| {
            let ready = profile.workspace_exists
                && profile.hermes_state_exists
                && profile.runtime_identity_matches
                && profile.gateway_state.as_deref() == Some("running")
                && profile.discord_state.as_deref() == Some("connected");
            let sessions = profile
                .rmux_sessions
                .map(|count| count.to_string())
                .unwrap_or_else(|| "—".into());
            Line::from(vec![
                Span::styled(
                    if ready { " ● " } else { " ○ " },
                    Style::default().fg(if ready {
                        colors.success
                    } else {
                        colors.warning
                    }),
                ),
                Span::styled(
                    format!("{:<9}", profile.display_name),
                    Style::default().fg(colors.text),
                ),
                Span::styled(
                    format!(
                        " {sessions} sessions · {}",
                        profile.gateway_state.as_deref().unwrap_or("offline")
                    ),
                    Style::default().fg(colors.text_muted),
                ),
            ])
        }));
    }
    lines.extend([Line::raw(""), heading("Health", colors)]);
    if app.snapshot.warnings.is_empty() {
        lines.push(Line::styled(
            "✓ Registries loaded without warnings",
            Style::default().fg(colors.success),
        ));
    } else {
        lines.extend(app.snapshot.warnings.iter().map(|warning| {
            Line::styled(format!("! {warning}"), Style::default().fg(colors.warning))
        }));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((app.detail_scroll, 0))
            .wrap(Wrap { trim: true })
            .style(Style::default().fg(colors.text).bg(colors.surface))
            .block(panel(colors)),
        area,
    );
}

// -------------------------------------------------------------- settings

fn draw_settings(frame: &mut Frame, app: &App, area: Rect, size: Density, colors: Palette) {
    let (nav_area, content_area) = panes(app, area, size);
    if nav_area.width > 0 {
        let items = SettingsSection::ALL
            .iter()
            .map(|section| {
                ListItem::new(format!(
                    " {:<width$}",
                    section.label(),
                    width = usize::from(nav_area.width.saturating_sub(1))
                ))
            })
            .collect();
        selectable(
            frame,
            &app.list_offset,
            nav_area,
            items,
            app.settings_section,
            colors,
        );
        if app.focus == Focus::Detail && content_area.width > 0 {
            dim_unfocused(frame.buffer_mut(), nav_area, colors);
        }
    }
    if content_area.width == 0 {
        return;
    }
    draw_settings_content(frame, app, content_area, colors);
    // While the section list has the focus, the content is a preview of the
    // section: it is drawn quieter until ⏎ moves the focus into it.
    if app.focus == Focus::List && nav_area.width > 0 {
        dim_unfocused(frame.buffer_mut(), content_area, colors);
    }
}

fn draw_settings_content(frame: &mut Frame, app: &App, content_area: Rect, colors: Palette) {
    match app.settings_section() {
        SettingsSection::Appearance => draw_appearance(frame, app, content_area, colors),
        SettingsSection::Providers => draw_providers(frame, app, content_area, colors),
        SettingsSection::Sessions => draw_sessions_settings(frame, app, content_area, colors),
        SettingsSection::Runtime => detail(
            frame,
            content_area,
            Text::from(vec![
                heading("Runtime", colors),
                Line::raw(""),
                Line::styled(
                    "Background refresh is automatic; refresh_ms in tui.conf is accepted and ignored.",
                    muted(colors),
                ),
                Line::styled("⏎ rescans now, like F5.", muted(colors)),
            ]),
            app,
            colors,
        ),
        SettingsSection::System => draw_system(frame, app, content_area, colors),
        // The sheet lines carry their own hanging indent, so they are
        // drawn without the trimming word wrap of `detail`.
        SettingsSection::Help => frame.render_widget(
            Paragraph::new(Text::from(key_sheet_lines(
                colors,
                Some(detail_inner(content_area).width),
            )))
            .scroll((app.detail_scroll, 0))
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(colors.text).bg(colors.surface))
            .block(detail_block(content_area, colors)),
            content_area,
        ),
        SettingsSection::About => detail(
            frame,
            content_area,
            Text::from(vec![
                heading("About", colors),
                Line::raw(""),
                Line::styled(
                    "Hermes is the agent core. RMUX owns durable terminal sessions. Agentik registries own mission state. This TUI is their native presentation surface.",
                    text(colors),
                ),
                Line::raw(""),
                Line::styled("The renderer never mutates registry files.", muted(colors)),
            ]),
            app,
            colors,
        ),
    }
}

/// Settings › Sessions: three rows with a cursor. ↑↓ move it; ⏎, space
/// and ←→ change the focused row.
fn draw_sessions_settings(frame: &mut Frame, app: &App, area: Rect, colors: Palette) {
    let values = [
        if app.preferences.split_preview {
            "Beside the list"
        } else {
            "Off"
        },
        match app.preferences.session_order {
            crate::theme::SessionOrder::Created => "Fixed",
            crate::theme::SessionOrder::Activity => "By activity",
        },
        if app.preferences.hide_list_while_typing {
            "Hide the list"
        } else {
            "Keep the list"
        },
    ];
    let width = usize::from(detail_inner(area).width);
    let mut lines = vec![heading("Sessions", colors), Line::raw("")];
    for (index, (label, value)) in crate::model::SESSIONS_ROWS.iter().zip(values).enumerate() {
        let row = field(label, value, colors);
        lines.push(if index == app.sessions_row {
            let used = row.width();
            let mut spans = row.spans;
            spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
            Line::from(spans).style(selection_style(colors))
        } else {
            row
        });
    }
    lines.extend([
        Line::raw(""),
        Line::styled(
            "↑↓ row · ⏎, space or ←→ changes it · z keeps or hides the list while typing",
            muted(colors),
        ),
    ]);
    detail(frame, area, Text::from(lines), app, colors);
}

fn draw_providers(frame: &mut Frame, app: &App, area: Rect, colors: Palette) {
    let mut lines = vec![
        heading("Agents", colors),
        Line::styled("↑↓ select · ⏎ install or repair", muted(colors)),
        Line::raw(""),
    ];
    let width = usize::from(detail_inner(area).width);
    for (index, provider) in app.snapshot.providers.iter().enumerate() {
        let (status, status_color) = if !provider.installed {
            ("not installed", colors.faint)
        } else if !provider.configured {
            ("setup required", colors.warning)
        } else {
            ("ready", colors.success)
        };
        let label = format!(" {:<22}", provider.name);
        let pad = width.saturating_sub(label.chars().count() + status.chars().count());
        let line = Line::from(vec![
            Span::styled(label, text(colors)),
            Span::styled(status, Style::default().fg(status_color)),
            Span::raw(" ".repeat(pad)),
        ]);
        lines.push(if index == app.provider_selected {
            line.style(selection_style(colors))
        } else {
            line
        });
    }
    if let Some(provider) = app.current_provider() {
        lines.extend([
            Line::raw(""),
            field("Command", &provider.command, colors),
            Line::styled(
                "The installer runs in the foreground, then AGK verifies the executable and setup.",
                muted(colors),
            ),
        ]);
    }
    detail(frame, area, Text::from(lines), app, colors);
}

fn draw_appearance(frame: &mut Frame, app: &App, area: Rect, colors: Palette) {
    let resolved = app.resolved_palette();
    let depth = app.preferences.color_mode.depth(app.terminal.depth);
    let mut lines = vec![heading("Theme", colors), Line::raw("")];
    let width = usize::from(detail_inner(area).width);
    for theme in app.picker_themes() {
        let label = if theme.is_legacy() {
            format!(" {} · from tui.conf", theme.name())
        } else {
            format!(" {}", theme.picker_label())
        };
        let label = format!("{label:<28}");
        let preview = theme.base_palette(app.preferences.custom_colors, app.terminal);
        let canvas = match (preview.background, app.terminal.background) {
            (Color::Reset, Some(real)) => real.color(),
            (own, _) => own,
        };
        let mut spans = vec![Span::styled(label.clone(), text(colors))];
        for swatch in [canvas, preview.accent, preview.info] {
            spans.push(Span::styled(
                "  ",
                Style::default().bg(crate::theme::downgrade(swatch, depth)),
            ));
            spans.push(Span::raw(" "));
        }
        let used = label.chars().count() + 9;
        spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
        if theme == app.theme {
            spans[0] = spans[0].clone().style(selection_style(colors));
            let last = spans.len() - 1;
            spans[last] = spans[last].clone().style(selection_style(colors));
        }
        lines.push(Line::from(spans));
    }
    lines.extend([
        Line::raw(""),
        Line::styled(app.theme.description(), text(colors)),
        Line::styled(
            if app.theme == Theme::Custom {
                "E opens the colour editor · 10 semantic colours · live preview"
            } else if app.theme == Theme::Auto && app.terminal.background.is_none() {
                "The terminal did not report its colours: using its own ANSI palette."
            } else if app.theme == Theme::Auto {
                "Follows the terminal background with the dark or light palette."
            } else if resolved.adapted {
                "Painted on its own canvas: the terminal is in the opposite light or dark mode."
            } else if resolved.paints_background {
                "This theme paints the full terminal canvas."
            } else {
                "Uses the terminal background with themed content and controls."
            },
            muted(colors),
        ),
        Line::styled(
            format!(
                "Terminal · background {} · {} · colour depth {}",
                app.terminal
                    .background
                    .map_or_else(|| "not reported".into(), |color| color.hex()),
                match app.terminal.background {
                    Some(color) if color.is_light() => "light",
                    Some(_) => "dark",
                    None => "unknown mode",
                },
                match app.preferences.color_mode {
                    crate::theme::ColorMode::Auto => format!(
                        "auto ({})",
                        match app.terminal.depth {
                            crate::theme::ColorDepth::TrueColor => "24-bit",
                            crate::theme::ColorDepth::Ansi256 => "256",
                            crate::theme::ColorDepth::Ansi16 => "16",
                        }
                    ),
                    mode => mode.name().to_owned(),
                },
            ),
            muted(colors),
        ),
        Line::styled(
            "Older themes stay in the command palette (ctrl-p).",
            muted(colors),
        ),
        Line::styled(
            if app.theme == app.committed_theme {
                "Saved theme"
            } else {
                "Previewing · ⏎ saves, esc reverts"
            },
            Style::default().fg(if app.theme == app.committed_theme {
                colors.success
            } else {
                colors.warning
            }),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .scroll((app.detail_scroll, 0))
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(colors.text).bg(colors.surface))
            .block(detail_block(area, colors)),
        area,
    );
}

/// The key sheet text, generated from the keymap table. The `?` overlay and
/// Settings › Help both show it.
///
/// With a `width`, long sentences wrap under the sentence column (a hanging
/// indent) instead of back to column 0. Without one, each key is one line
/// and the overlay cuts it with an ellipsis.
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
}

fn launcher_readiness(app: &App, kind: SessionKind, colors: Palette) -> Span<'static> {
    match kind {
        SessionKind::Shell => return Span::styled("login shell", muted(colors)),
        SessionKind::Unlock => return Span::styled("local, no cloud", muted(colors)),
        _ => {}
    }
    match app
        .snapshot
        .providers
        .iter()
        .find(|provider| provider.id == kind.slug())
    {
        Some(provider) if !provider.installed => Span::styled("not installed", faint(colors)),
        Some(provider) if !provider.configured => {
            Span::styled("setup required", Style::default().fg(colors.warning))
        }
        Some(_) => Span::styled("ready", muted(colors)),
        None => Span::raw(""),
    }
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
    };
    Some(match &app.overlay {
        Overlay::None | Overlay::Search { .. } => return None,
        Overlay::Palette { query, selected } => {
            let items = palette_items(app, query);
            let room = usize::from(overlay_inner_width(area, PALETTE_WIDTH)).saturating_sub(3);
            let prompt = if query.is_empty() {
                vec![
                    Span::styled("› ", Style::default().fg(colors.accent)),
                    Span::styled("▌", text(colors)),
                    Span::styled(
                        abbreviate_end("Search sessions, actions, views, themes, settings", room),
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
            for (index, item) in items.iter().enumerate() {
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
                rows.push(OverlayRow {
                    item: Some(index),
                    left: vec![Span::styled(format!(" {}", item.label), text(colors))],
                    right: vec![Span::styled(item.hint, faint(colors))],
                });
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
                selected: (!items.is_empty()).then_some(*selected),
                scroll: None,
                tail: Vec::new(),
            }
        }
        Overlay::NewKind { selected } => {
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
                    right: vec![launcher_readiness(app, *kind, colors)],
                })
                .collect();
            let mut tail = Vec::new();
            if let Some(origin) = &app.session_origin {
                tail.extend([
                    Line::raw(""),
                    field_line("Folder", origin.project.clone(), false, colors),
                ]);
            }
            OverlayContent {
                width: 66,
                head: vec![
                    Line::styled("New session", text(colors)),
                    Line::raw(""),
                    Line::styled("Agent", Style::default().fg(colors.accent)),
                ],
                rows,
                selected: Some(*selected),
                scroll: None,
                tail,
            }
        }
        Overlay::NewName { kind, value } => plain(
            66,
            vec![
                Line::styled("New session", text(colors)),
                Line::raw(""),
                field_line("Agent", kind.label().to_owned(), false, colors),
                field_line("Name", format!("{value}▌"), true, colors),
            ],
            vec![
                Line::raw(""),
                Line::styled("a-z 0-9 - · 3 to 80 characters", faint(colors)),
            ],
        ),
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
fn overlay_geometry(area: Rect, content: &OverlayContent) -> OverlayGeometry {
    let body = Rect::new(
        area.x,
        area.y + 2.min(area.height),
        area.width,
        area.height.saturating_sub(4),
    );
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
        body.y + body.height.saturating_sub(height) / 2,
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

/// The selected item of the open overlay.
pub fn overlay_selected(app: &App) -> Option<usize> {
    match &app.overlay {
        Overlay::Palette { selected, .. }
        | Overlay::NewKind { selected }
        | Overlay::CustomTheme { selected, .. } => Some(*selected),
        _ => None,
    }
}

/// Selects an overlay row, as a first click does.
pub fn set_overlay_selected(app: &mut App, index: usize) {
    match &mut app.overlay {
        Overlay::Palette { selected, .. } | Overlay::NewKind { selected } => *selected = index,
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
fn dim_behind(buffer: &mut Buffer, area: Rect, keep: Rect, faint: Color) {
    for row in area.y..area.bottom() {
        for column in area.x..area.right() {
            if !keep.contains((column, row).into()) {
                buffer[(column, row)].set_fg(faint);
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
    dim_behind(frame.buffer_mut(), behind, geometry.outer, colors.faint);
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
        let base = if selected {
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
        draw_split_row(frame, rect, row.left, row.right, base);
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
        app.preferences.hide_list_while_typing,
        size == Density::Compact,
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
    frame.render_widget(
        Paragraph::new(text)
            .scroll((app.detail_scroll, 0))
            .wrap(Wrap { trim: true })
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

/// The text area of a detail column.
fn detail_inner(area: Rect) -> Rect {
    Block::new()
        .padding(Padding::new(u16::from(area.x == 0), 1, 0, 0))
        .inner(area)
}

/// No borders and no title: the surface colour only. With a non-painting
/// theme `surface` is `Reset`, so the native background shows through.
fn panel(colors: Palette) -> Block<'static> {
    Block::new().style(Style::default().bg(colors.surface))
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
    use crate::data::{
        AgentRecord, CapabilityRecord, CapabilityToolkitRecord, ModelUsageRecord, ProviderRecord,
        RegistrySnapshot, RuleRecord, RuntimeRecord, SkillRecord,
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

    fn fixture_snapshot() -> RegistrySnapshot {
        RegistrySnapshot {
            runtimes: screen_runtimes(),
            providers: vec![
                provider("hermes", "Hermes", true, true),
                provider("codex", "Codex", true, true),
                provider("claude", "Claude", true, true),
                provider("opencode", "OpenCode", false, false),
                provider("openrouter", "OpenRouter", true, false),
            ],
            mcp_servers: (0..32)
                .map(|index| CapabilityRecord {
                    name: format!("server-{index:02}"),
                    sources: vec!["Claude".into()],
                    transport: "stdio".into(),
                    status: if index % 3 == 0 {
                        "connected"
                    } else {
                        "configured"
                    }
                    .into(),
                    toolkits: Vec::new(),
                })
                .collect(),
            skills: ["writing", "review", "release"]
                .iter()
                .map(|name| SkillRecord {
                    name: (*name).into(),
                    source: "claude".into(),
                    status: "installed".into(),
                })
                .collect(),
            rules: vec![RuleRecord {
                id: "english".into(),
                title: "English for all work".into(),
                content: "Every deliverable is in English.".into(),
                providers: vec!["*".into()],
                enabled: true,
                source: "operator".into(),
            }],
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
            ..RegistrySnapshot::default()
        }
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
        app.theme = theme;
        app.committed_theme = theme;
        app.preferences.theme = theme;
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
        app.select_next();
        if mode == Mode::Terminal {
            app.mode = Mode::Terminal;
            app.focus = Focus::Detail;
        }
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
        Typing,
        Picker,
        Palette,
        Library,
        Settings,
    }

    fn screen_app(which: Screen, theme: Theme) -> App {
        let mode = if which == Screen::Typing {
            Mode::Terminal
        } else {
            Mode::Control
        };
        let mut app = test_app_redesign(theme, mode);
        match which {
            Screen::Home | Screen::Typing => {}
            Screen::Picker => app.overlay = Overlay::NewKind { selected: 2 },
            Screen::Palette => {
                app.overlay = Overlay::Palette {
                    query: String::new(),
                    selected: 0,
                }
            }
            Screen::Library => app.set_view(View::Mcp),
            Screen::Settings => {
                app.set_view(View::Settings);
                app.settings_section = 0;
                app.focus = Focus::Detail;
            }
        }
        app
    }

    fn shared_assertions(which: Screen, app: &App, buffer: &Buffer, width: u16, height: u16) {
        let label = format!("{which:?} {width}x{height} {:?}", app.theme);
        let compact = width < 72;
        let header = row(buffer, 0);
        // A1
        assert!(header.starts_with(" agk"), "{label}: {header}");
        if compact {
            assert!(header.contains(" ›"), "{label}: {header}");
        } else {
            for name in ["Sessions", "Projects", "Library"] {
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
        // A3
        assert!(row(buffer, 1).is_empty(), "{label}: row 1");
        assert!(row(buffer, height - 2).is_empty(), "{label}: row h-2");
        let frame_layout = layout::frame_layout(
            Size::new(width, height),
            app.view,
            app.mode,
            app.focus,
            app.preferences.split_preview,
            app.preferences.hide_list_while_typing,
        );
        let pane = (app.view == View::Sessions && frame_layout.detail.width > 0)
            .then_some(frame_layout.pane);
        let overlay = overlay_rect(buffer);
        let inside = |x: u16, y: u16| {
            pane.is_some_and(|pane| pane.contains((x, y).into()))
                || overlay.is_some_and(|rect| rect.contains((x, y).into()))
        };
        let hairline_x = frame_layout.hairline.map(|rect| rect.x);
        for y in 0..height {
            for x in 0..width {
                let symbol = buffer[(x, y)].symbol();
                // A4
                assert!(
                    !["┌", "┐", "└", "┘", "├", "┤", "═"].contains(&symbol),
                    "{label}: box glyph at {x},{y}"
                );
                if symbol == "─" {
                    assert!(inside(x, y), "{label}: rule at {x},{y}");
                }
                if symbol == "│" {
                    assert!(
                        inside(x, y) || Some(x) == hairline_x,
                        "{label}: stray rule at {x},{y}"
                    );
                }
                // A8: no one-off colours outside the role set.
                let swatches = which == Screen::Settings;
                if !swatches && !pane.is_some_and(|pane| pane.contains((x, y).into())) {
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
                        ["LIST", "TYPING", "RMUX", "OLED"].contains(&word),
                        "{label}: uppercase {word:?} on row {y}"
                    );
                }
            }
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
            let expected = usize::from(app.mode == Mode::Control);
            assert_eq!(runs, expected, "{label}: accent runs in the header");
        }
    }

    #[test]
    fn redesign_screens_render() {
        let screens = [
            Screen::Home,
            Screen::Typing,
            Screen::Picker,
            Screen::Palette,
            Screen::Library,
            Screen::Settings,
            // Screen 7 is the compact render of screen 1.
            Screen::Home,
        ];
        let text = pane_text();
        for theme in [Theme::AgentikDark, Theme::AgentikLight] {
            for (index, which) in screens.iter().enumerate() {
                for (width, height) in [(120u16, 30u16), (48, 27)] {
                    let mut app = screen_app(*which, theme);
                    let buffer =
                        render_buffer(&mut app, width, height, SessionPreview::Captured(&text));
                    shared_assertions(*which, &app, &buffer, width, height);
                    let colors = app.palette();
                    if width == 120 && index < 6 {
                        screen_checks(*which, &app, &buffer, colors);
                    }
                    if width == 48 && index == 6 {
                        compact_checks(&buffer, colors, theme, &text);
                    }
                }
            }
        }
    }

    fn screen_checks(which: Screen, app: &App, buffer: &Buffer, colors: Palette) {
        let all = screen(buffer);
        match which {
            Screen::Home => {
                let header = row(buffer, 0);
                assert!(header.ends_with("OLED"), "{header}");
                assert!(header.contains("● 4 working"), "{header}");
                assert!(header.contains("○ 3 idle"), "{header}");
                assert!(!all.contains('◆'), "{all}");
                assert_eq!(buffer[(1, 2)].symbol(), "●");
                assert_eq!(buffer[(1, 2)].fg, colors.success);
                for y in 2..=27 {
                    assert_eq!(buffer[(49, y)].symbol(), "│", "row {y}");
                    assert_eq!(buffer[(49, y)].fg, colors.hairline);
                }
                for y in [4, 5] {
                    for x in 0..=48 {
                        assert_eq!(buffer[(x, y)].bg, colors.selection_bg, "{x},{y}");
                    }
                }
                assert!(
                    row(buffer, 2).contains("preview · 69×25"),
                    "{}",
                    row(buffer, 2)
                );
                assert!(row(buffer, 6).contains("AGK-TUI input thread rewrite"));
                assert!(row(buffer, 3).contains("claude · mbc-api · working"));
                assert!(all.contains("unlock · ~ · idle · local, no cloud"), "{all}");
                assert!(
                    all.contains("claude · raycast · interrupted · ⏎ resumes"),
                    "{all}"
                );
            }
            Screen::Typing => {
                let hint_y = 29;
                for x in 1..=8 {
                    assert_eq!(buffer[(x, hint_y)].bg, colors.chip_bg, "chip {x}");
                }
                let hint = row(buffer, hint_y);
                assert!(hint.contains("ctrl-g"), "{hint}");
                assert!(hint.contains("keys go to claude"), "{hint}");
                let pane_header = row(buffer, 2);
                assert!(pane_header.contains("69×25"), "{pane_header}");
                let live = column_of(buffer, 2, "live").expect("live");
                assert_eq!(buffer[(live, 2)].fg, colors.success);
                // Not selected: muted text, glyph keeps its role colour.
                assert_eq!(buffer[(3, 2)].fg, colors.text_muted);
                assert_eq!(buffer[(1, 2)].fg, colors.success);
                assert_eq!(buffer[(10, 4)].bg, colors.selection_bg);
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
            Screen::Picker => {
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
                // The fill runs from border to border.
                for x in rect.x + 1..rect.right() - 1 {
                    assert_eq!(buffer[(x, selected)].bg, colors.selection_bg, "fill {x}");
                }
                assert_eq!(buffer[(1, 2)].fg, colors.faint);
                // The hint row holds the overlay's own keys and is not dimmed.
                let hint = buffer.area.height - 1;
                let enter = column_of(buffer, hint, "⏎").unwrap();
                assert_eq!(buffer[(enter, hint)].fg, colors.text);
            }
            Screen::Palette => {
                assert!(overlay_rect(buffer).is_some());
                let prompt = row_of(buffer, "›").unwrap();
                let column = column_of(buffer, prompt, "›").unwrap();
                assert_eq!(buffer[(column, prompt)].fg, colors.accent);
                let title = row(buffer, row_of(buffer, "Set title…").unwrap());
                assert!(title.trim_end_matches(['│', ' ']).ends_with('r'), "{title}");
                assert!(!all.contains("Refresh registries"));
                let starts = [
                    "Set title…",
                    "Auto-title with the local model",
                    "Rename session id…",
                ]
                .iter()
                .map(|label| column_of(buffer, row_of(buffer, label).unwrap(), label).unwrap())
                .collect::<Vec<_>>();
                assert!(
                    starts.windows(2).all(|pair| pair[0] == pair[1]),
                    "{starts:?}"
                );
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
            Screen::Library => {
                let sections = row(buffer, 2);
                for name in ["Agents", "OS", "MCP", "Skills", "Rules"] {
                    assert!(sections.contains(name), "{sections}");
                }
                let mcp = column_of(buffer, 2, "MCP").unwrap();
                assert_eq!(buffer[(mcp, 2)].fg, colors.text);
                let agents = column_of(buffer, 2, "Agents").unwrap();
                assert_eq!(buffer[(agents, 2)].fg, colors.text_muted);
                assert_eq!(buffer[(49, 5)].symbol(), "│");
                let hint = row(buffer, 29);
                assert!(hint.contains("tab") && hint.contains("section"), "{hint}");
            }
            Screen::Settings => {
                let header = row(buffer, 0);
                let column = column_of(buffer, 0, "Settings").unwrap();
                assert!(column > 30, "{header}");
                assert_eq!(buffer[(column, 0)].fg, colors.accent);
                let rows = ["Auto", "Dark", "Light", "Custom"]
                    .iter()
                    .map(|label| {
                        (4..28)
                            .find(|y| {
                                row(buffer, *y)
                                    .chars()
                                    .skip(25)
                                    .collect::<String>()
                                    .trim_start()
                                    .starts_with(label)
                            })
                            .unwrap_or_else(|| panic!("{label}\n{all}"))
                    })
                    .collect::<Vec<_>>();
                assert!(rows.windows(2).all(|pair| pair[0] < pair[1]), "{rows:?}");
                assert!(!all.contains("Midnight"));
                assert!(!all.contains("CPU"));
                let mut legacy = screen_app(Screen::Settings, app.theme);
                legacy.theme = Theme::Midnight;
                legacy.committed_theme = Theme::Midnight;
                let output = render(legacy, 120, 30);
                assert!(output.contains("Midnight · from tui.conf"), "{output}");
            }
        }
    }

    fn compact_checks(buffer: &Buffer, colors: Palette, theme: Theme, text: &[String]) {
        let header = row(buffer, 0);
        assert!(header.contains("Sessions ›"), "{header}");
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
        assert_eq!(
            typing.preview_rect.map(|rect| (rect.x, rect.width)),
            Some((0, 48))
        );
        let hint = row(&buffer, 26);
        assert!(hint.contains("TYPING"), "{hint}");
        // Ctrl-g is the only way out of typing and always has its hint.
        assert!(hint.contains("ctrl-g back to list"), "{hint}");
        // The full-width pane header keeps the 1-column gutter.
        assert_eq!(buffer[(0, 2)].symbol(), " ");
        assert_ne!(buffer[(1, 2)].symbol(), " ");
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

    #[test]
    fn list_and_detail_focus_look_different() {
        for view in [View::Mcp, View::Projects, View::Settings] {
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
                if app.visible_len() > 0 || view == View::Settings {
                    assert!(fill(&list) > 0, "{view:?}");
                }
            }
        }
    }

    #[test]
    fn settings_hint_line_lists_only_the_keys_of_the_section() {
        for (section, present, absent) in [
            (SettingsSection::Appearance, "C customize", "install"),
            (SettingsSection::Providers, "⏎ install", "customize"),
            (SettingsSection::Sessions, "←→ change", "customize"),
            (SettingsSection::Help, "↑↓ scroll", "customize"),
            (SettingsSection::About, "esc revert and close", "←→"),
            (SettingsSection::Runtime, "⏎ rescan", "save"),
        ] {
            let mut app = settings_at(section);
            app.focus = Focus::Detail;
            let output = render(app, 120, 30);
            let hint = output.lines().last().unwrap_or_default().to_owned();
            assert!(hint.contains(present), "{section:?}: {hint}");
            assert!(!hint.contains(absent), "{section:?}: {hint}");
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
        let mut app = settings_at(SettingsSection::Appearance);
        app.focus = Focus::Detail;
        let output = render(app, 48, 27);
        assert!(output.contains("(ctrl-p)."), "{output}");
        for line in output.lines().skip(2) {
            assert!(!line.ends_with(" bl") && !line.ends_with(" de"), "{line}");
        }
        let mut app = settings_at(SettingsSection::Help);
        app.focus = Focus::Detail;
        let output = render(app, 48, 27);
        // A long sentence wraps under the sentence column, not to column 0.
        let wrapped = output
            .lines()
            .find(|line| line.trim_start().starts_with("type into it"))
            .unwrap_or_else(|| panic!("{output}"));
        assert!(wrapped.starts_with(&" ".repeat(10)), "{wrapped}");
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
        assert!(
            output.contains(&format!("{} · dev", runtime.name)),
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
        vec![
            Overlay::Palette {
                query: String::new(),
                selected: 0,
            },
            Overlay::NewKind { selected: 0 },
            Overlay::NewName {
                kind: SessionKind::Claude,
                value: "dusty-2".into(),
            },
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
                assert!(
                    rect.y >= 2 && rect.bottom() <= height - 2,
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
    fn the_type_picker_keeps_the_selected_type_visible_in_short_terminals() {
        let last = SessionKind::ALL.len() - 1;
        // 80x14: the dialog has room for only three of the seven types.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.overlay = Overlay::NewKind { selected: last };
        let screen = render(app, 80, 14);
        assert!(screen.contains("Unlock Agent"), "{screen}");
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.overlay = Overlay::NewKind { selected: 0 };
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

    fn settings_at(section: SettingsSection) -> App {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.set_view(View::Settings);
        app.settings_section = SettingsSection::ALL
            .iter()
            .position(|candidate| *candidate == section)
            .unwrap();
        app.focus = Focus::Detail;
        app
    }

    #[test]
    fn settings_reports_provider_readiness_and_install_action_hint() {
        let output = render(settings_at(SettingsSection::Providers), 120, 30);
        assert!(output.contains("OpenCode"));
        assert!(output.contains("not installed"));
        assert!(output.contains("setup required"));
        assert!(output.contains("⏎ install or repair"));
    }

    #[test]
    fn settings_sessions_and_runtime_explain_the_kept_preferences() {
        let output = render(settings_at(SettingsSection::Sessions), 120, 30);
        assert!(output.contains("While typing"));
        assert!(output.contains("Keep the list"));
        let output = render(settings_at(SettingsSection::Runtime), 120, 30);
        assert!(output.contains("refresh_ms in tui.conf is accepted and ignored"));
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
        let output = render(settings_at(SettingsSection::Help), 160, 120);
        for section in keymap::SHEET_SECTIONS {
            assert!(output.contains(section), "missing {section}");
        }
        for expected in ["ctrl-g", "q q", "4 5 6 7", "ctrl-p", "F5", "shift-⏎"] {
            assert!(output.contains(expected), "missing {expected}");
        }
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.overlay = Overlay::KeySheet { scroll: 0 };
        let sheet = render(app, 120, 30);
        assert!(sheet.contains("Keys") && sheet.contains("ctrl-p"));
    }

    #[test]
    fn system_view_reports_exact_usage_by_model_and_provider() {
        let mut app = settings_at(SettingsSection::System);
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
        assert!(output.contains("Model usage"));
        assert!(output.contains("claude-sonnet-4-6"));
        assert!(output.contains("anthropic"));
        assert!(output.contains("I/O 12.3K"));
        assert!(output.contains("3 calls"));
        assert!(output.contains("CPU"));
    }

    #[test]
    fn hidden_split_still_allows_focused_live_preview() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.preferences.split_preview = false;
        app.focus = Focus::Detail;
        let output = render(app, 100, 28);
        assert!(
            output.contains("Ship Dusty 1.2 release notes  dusty-release"),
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
        app.snapshot.mcp_servers = vec![CapabilityRecord {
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
        }];
        app.set_view(View::Mcp);
        let output = render(app, 140, 28);
        for expected in [
            "Sources",
            "Composio",
            "Composio toolkits",
            "discordbot",
            "active · 2 connection(s)",
            "youtube",
            "expired · 1 connection(s)",
            "agk composio list",
        ] {
            assert!(output.contains(expected), "missing {expected:?}\n{output}");
        }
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
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let header = row(&buffer, 0);
        assert!(
            header.starts_with(" agk   Sessions   Projects   Library"),
            "{header}"
        );
        for shouting in ["SESSIONS", "PROJECTS", "LIBRARY", "1 ", "2 "] {
            assert!(!header.contains(shouting), "{header}");
        }
        assert!(row(&buffer, 1).is_empty());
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
        for (range, top) in layout::header_hits(120, View::Sessions, false) {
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
            let label = match view.top() {
                Some(top) => top.label(),
                None => "Settings",
            };
            assert!(header.contains(&format!("{label} ›")), "{view:?}: {header}");
            assert!(header.chars().count() <= 45, "{header}");
            assert!(row(&buffer, 1).is_empty(), "{view:?}");
        }
    }

    #[test]
    fn footer_is_one_clean_line_with_context_metrics_and_live_count() {
        // The footer is now the hint line: one row, no host metrics and no
        // live counter. The live counts moved to the header.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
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
        assert!(row(&buffer, 28).is_empty());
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
            left.contains("Ship Dusty 1.2 release notes  dusty-release"),
            "{pane_header}"
        );
        assert!(!left.contains("· ·") && !left.contains("·  ") && !left.trim_end().ends_with('·'));
        // With a known branch it reads `id · branch`.
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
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
            row(&buffer, 2).contains("dusty-release · release/1.2"),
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
            pane_header.contains("dusty-release   /work/dusty-release"),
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
        assert!(row(&buffer, 26).is_empty());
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
                row(buffer, 2).contains("│ Ship Dusty 1.2 release notes  dusty-release"),
                "{}",
                row(buffer, 2)
            );
        }
        for y in 3..28 {
            let pane = |buffer: &Buffer| {
                (51..120)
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
    fn compact_provider_picker_uses_arrows_without_numbered_providers() {
        let mut app = test_app_redesign(Theme::AgentikDark, Mode::Control);
        app.overlay = Overlay::NewKind { selected: 0 };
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
    fn settings_uses_left_navigation_and_live_theme_content() {
        let mut app = settings_at(SettingsSection::Appearance);
        let buffer = render_buffer(&mut app, 120, 30, SessionPreview::Unavailable(None));
        let output = screen(&buffer);
        for (offset, section) in SettingsSection::ALL.iter().enumerate() {
            let y = 2 + offset as u16;
            assert_eq!(
                column_of(&buffer, y, section.label()),
                Some(1),
                "{section:?}"
            );
        }
        for name in ["Auto", "Dark", "Light", "Custom"] {
            assert!(output.contains(name), "{name}");
        }
        assert!(!output.contains("APPEARANCE") && !output.contains("Classic Dark"));
        assert!(output.contains("Saved theme"));
        // Moving down previews the next theme at once.
        let before = app.palette();
        app.preview_next_theme();
        assert_eq!(app.theme, Theme::AgentikLight);
        assert_ne!(app.palette(), before);
        let output = render(app, 120, 30);
        assert!(
            output.contains("Previewing · ⏎ saves, esc reverts"),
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
}
