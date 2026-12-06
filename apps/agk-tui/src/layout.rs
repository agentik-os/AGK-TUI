//! Frame geometry shared by the renderer, the PTY resize and mouse
//! hit-testing. One pure function decides every rect, so the rmux window
//! size always matches the drawn pane.

use std::ops::Range;

use ratatui::layout::{Rect, Size};

use crate::model::{Density, Focus, Mode, TopView, View, density};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameLayout {
    /// Row 0.
    pub header: Rect,
    /// Row 1: the full-width hairline under the header.
    pub top_rule: Rect,
    /// Rows 2 ..= h-3, between the two hairlines.
    pub body: Rect,
    /// Library section row (body row 0), height 0 outside Library.
    pub sections: Rect,
    /// The list column; width 0 when hidden. It stops two columns before
    /// the vertical hairline: the selected row's fill ends one column early.
    pub list: Rect,
    /// One column, only when the list and the right column are both shown.
    pub hairline: Option<Rect>,
    /// The whole right column: pane header plus pane, or a detail view.
    /// It starts two blank columns after the hairline.
    pub detail: Rect,
    /// First row of the right column, on the pane's left edge and width.
    pub pane_header: Rect,
    /// The mirror area under `pane_header`: one blank column on its right
    /// edge, and on its left too when it starts at the screen edge.
    pub pane: Rect,
    /// Row h-2: the full-width hairline above the hint line.
    pub bottom_rule: Rect,
    /// Row h-1.
    pub hint: Rect,
    pub compact: bool,
    /// Two columns on the left edge while an agent is typed into on a
    /// terminal too narrow for any list beside its 60-column pane: a click
    /// or the wheel there leaves the pane as on the list (NAV-PARITY).
    pub rail: Option<Rect>,
}

/// What a pane holds, for its width floor while typing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PaneKind {
    /// A shell or any other program: today's geometry, 20 columns at least.
    #[default]
    Shell,
    /// An agent TUI (Claude, Codex, Hermes, …): 60 columns at least.
    Agent,
}

/// Narrowest typing pane for an agent: below it Claude Code's footer, the
/// Codex composer hints and the Hermes tables wrap badly.
pub const MIN_AGENT_PANE_WIDTH: u16 = 60;
/// Narrowest typing pane for a shell.
pub const MIN_SHELL_PANE_WIDTH: u16 = 20;
/// The last list width tried before the list is hidden for the floor.
pub const FIXED_TYPING_LIST_WIDTH: u16 = 16;
/// Width of the rail kept when the list is hidden for an agent's floor.
pub const RAIL_WIDTH: u16 = 2;

impl PaneKind {
    pub const fn min_width(self) -> u16 {
        match self {
            Self::Agent => MIN_AGENT_PANE_WIDTH,
            Self::Shell => MIN_SHELL_PANE_WIDTH,
        }
    }
}

/// The frame for a shell pane (every caller that has no session kind:
/// tests, overlays). Production code goes through `App::frame_layout`.
pub fn frame_layout(
    size: Size,
    view: View,
    mode: Mode,
    focus: Focus,
    split_preview: bool,
    hide_list_typing: bool,
) -> FrameLayout {
    frame_layout_for(
        size,
        view,
        mode,
        focus,
        split_preview,
        hide_list_typing,
        PaneKind::Shell,
    )
}

/// Computes every rect of the frame. `Mode` does not change the geometry
/// except through `hide_list_typing`, which applies only while the pane
/// owns the keys: with the focus on the list (Tab while typing) the list
/// is always shown. `kind` sets the typing pane's width floor (STEP4-SPEC
/// §3): the list beside it narrows, then hides behind a rail for an agent.
pub fn frame_layout_for(
    size: Size,
    view: View,
    mode: Mode,
    focus: Focus,
    split_preview: bool,
    hide_list_typing: bool,
    kind: PaneKind,
) -> FrameLayout {
    let width = size.width;
    let height = size.height;
    let compact = density(width, height) == Density::Compact;
    let header = Rect::new(0, 0, width, height.min(1));
    let hint = Rect::new(0, height.saturating_sub(1), width, height.min(1));
    let body = Rect::new(0, 2.min(height), width, height.saturating_sub(4));
    let rules = height >= 4;
    let top_rule = Rect::new(0, 1.min(height), width, u16::from(rules));
    let bottom_rule = Rect::new(0, height.saturating_sub(2), width, u16::from(rules));
    let (sections, content) = if view.is_library() {
        let sections = Rect::new(body.x, body.y, body.width, body.height.min(1));
        let skip = body.height.min(2);
        (
            sections,
            Rect::new(body.x, body.y + skip, body.width, body.height - skip),
        )
    } else {
        (Rect::new(body.x, body.y, body.width, 0), body)
    };
    let (list, hairline, detail) = columns(
        content,
        view,
        mode,
        focus,
        split_preview,
        hide_list_typing,
        compact,
        kind,
    );
    // The rail: an agent typed into with no list that leaves its floor, or
    // a shell whose list hides only for its floor (36 to 39 columns), so
    // the NAV-PARITY click and wheel exits survive wherever a list did.
    let typing_pane = mode == Mode::Terminal && view == View::Sessions && focus == Focus::Detail;
    let rail = (typing_pane
        && (kind == PaneKind::Agent || content.width >= TYPING_LIST_MIN_WIDTH)
        && split_preview
        && !hide_list_typing
        && list.width == 0
        && content.width >= RAIL_WIDTH + 8
        // Never the column that would take the pane under its floor.
        && (content.width.saturating_sub(RAIL_WIDTH + 1) >= kind.min_width()
            || content.width.saturating_sub(2) < kind.min_width()))
    .then(|| Rect::new(content.x, content.y, RAIL_WIDTH, content.height));
    let detail = match rail {
        Some(rail) => Rect::new(
            rail.right(),
            detail.y,
            detail.right().saturating_sub(rail.right()),
            detail.height,
        ),
        None => detail,
    };
    let pane_x = detail.x + u16::from(detail.x == 0 && detail.width > 2);
    let pane_width = detail
        .right()
        .saturating_sub(pane_x)
        .saturating_sub(u16::from(detail.width > 2));
    let pane_header = Rect::new(pane_x, detail.y, pane_width, detail.height.min(1));
    let pane = Rect::new(
        pane_x,
        detail.y + pane_header.height,
        pane_width,
        detail.height - pane_header.height,
    );
    FrameLayout {
        header,
        top_rule,
        body,
        sections,
        list,
        hairline,
        detail,
        pane_header,
        pane,
        bottom_rule,
        hint,
        compact,
        rail,
    }
}

/// List width at a terminal width: 41 percent, clamped to 32..=52. It
/// counts the list, its two padding columns and nothing else: the hairline
/// sits at this column.
pub fn list_width(width: u16) -> u16 {
    (u32::from(width) * 41 / 100).clamp(32, 52) as u16
}

/// Blank columns on each side of the vertical hairline.
pub const HAIRLINE_PAD: u16 = 2;

/// Splits a content rect into list, hairline and right column.
#[allow(clippy::too_many_arguments)]
pub fn columns(
    area: Rect,
    view: View,
    mode: Mode,
    focus: Focus,
    split_preview: bool,
    hide_list_typing: bool,
    compact: bool,
    kind: PaneKind,
) -> (Rect, Option<Rect>, Rect) {
    let hidden_list = Rect::new(area.x, area.y, 0, area.height);
    let hidden_detail = Rect::new(area.right(), area.y, 0, area.height);
    let typing = mode == Mode::Terminal && view == View::Sessions;
    if typing && focus == Focus::List {
        // Tab while typing: the list stands beside the pane whenever it
        // fits, compact and split-off included, as in the perf build. The
        // pane keeps the typing width when a list fits there; otherwise it
        // is drawn cropped (never resized) beside the usual list.
        return match typing_list_width(area.width, compact, kind)
            .filter(|_| split_preview && !hide_list_typing)
            .or_else(|| list_focus_list_width(area.width, compact))
        {
            Some(list_width) => split_columns(area, list_width),
            None => (hidden_list, None, area),
        };
    }
    if typing && (!split_preview || hide_list_typing) {
        return (hidden_list, None, area);
    }
    if typing {
        // The list beside the typing pane: the usual width, then the narrow
        // one, then 16 columns, the first that leaves the pane its floor.
        // A click or the wheel on it leaves typing, and Tab changes the
        // focus without changing the pane size.
        return match typing_list_width(area.width, compact, kind) {
            Some(list_width) => split_columns(area, list_width),
            None => (hidden_list, None, area),
        };
    }
    if compact {
        return if focus == Focus::Detail {
            (hidden_list, None, area)
        } else {
            (area, None, hidden_detail)
        };
    }
    if view == View::Sessions && !split_preview {
        return if focus == Focus::Detail {
            (hidden_list, None, area)
        } else {
            (area, None, hidden_detail)
        };
    }
    let list_width = list_width(area.width);
    if area.width < list_width + HAIRLINE_PAD + 4 {
        return (area, None, hidden_detail);
    }
    split_columns(area, list_width)
}

/// The list, the hairline at column `list_width` and the right column.
fn split_columns(area: Rect, list_width: u16) -> (Rect, Option<Rect>, Rect) {
    // The list's last column stays blank: with the trailing space inside
    // each row, two columns separate the text from the hairline.
    let list = Rect::new(area.x, area.y, list_width - 1, area.height);
    let hairline = Rect::new(area.x + list_width, area.y, 1, area.height);
    let detail_x = area.x + list_width + 1 + HAIRLINE_PAD;
    let detail = Rect::new(detail_x, area.y, area.right() - detail_x, area.height);
    (list, Some(hairline), detail)
}

/// The narrowest terminal where the list still stands beside the typing
/// pane under the list focus (the perf build's 36 columns).
pub const TYPING_LIST_MIN_WIDTH: u16 = 36;

/// The narrow list: 35 percent, clamped to 16..=22 (the perf build's
/// compact typing list).
fn narrow_list_width(width: u16) -> u16 {
    (u32::from(width) * 35 / 100).clamp(16, 22) as u16
}

/// The mirror width beside a list of `list_width` columns: the list, the
/// hairline, its padding and the pane's right gutter.
pub fn split_pane_width(width: u16, list_width: u16) -> u16 {
    width.saturating_sub(list_width + 1 + HAIRLINE_PAD + 1)
}

/// The list beside the typing pane while the pane owns the keys: the usual
/// width (the narrow one when compact), then the narrow one, then 16
/// columns; the first that leaves the pane `kind`'s floor. `None` when
/// none does: the list hides (a rail stays for an agent).
pub fn typing_list_width(width: u16, compact: bool, kind: PaneKind) -> Option<u16> {
    if width < TYPING_LIST_MIN_WIDTH {
        return None;
    }
    let preferred = if compact {
        narrow_list_width(width)
    } else {
        list_width(width)
    };
    [preferred, narrow_list_width(width), FIXED_TYPING_LIST_WIDTH]
        .into_iter()
        .find(|&list| split_pane_width(width, list) >= kind.min_width())
}

/// The list under the list focus when none fits beside the typing pane:
/// the usual one (narrow when compact) beside a cropped pane, on every
/// terminal at least 36 columns wide.
fn list_focus_list_width(width: u16, compact: bool) -> Option<u16> {
    let list = if compact {
        narrow_list_width(width)
    } else {
        list_width(width)
    };
    (width >= TYPING_LIST_MIN_WIDTH && width >= list + 1 + HAIRLINE_PAD + 4).then_some(list)
}

/// True when the list can take the focus beside the typing pane at this
/// width (one Tab while typing then focuses it and keeps the terminal
/// view). It never depends on the session kind: under the list focus the
/// pane is cropped, not resized.
pub fn typing_list_fits(width: u16, compact: bool) -> bool {
    list_focus_list_width(width, compact).is_some()
}

const HEADER_PREFIX: u16 = 4; // " agk"
const HEADER_GAP: u16 = 3;

/// Column ranges of the clickable view names in the header. Drawing and the
/// mouse both use it, so a click always lands on the name it shows. A
/// compact header uses the short labels (`Ses Proj Lib Prov`, step 4c), and
/// only the current one when even those do not fit.
pub fn header_hits(
    width: u16,
    view: View,
    compact: bool,
    needs_you: usize,
) -> Vec<(Range<u16>, TopView)> {
    let label = |top: TopView| header_label(top, compact);
    // The tabs leave room for the shortest right side, `◆ N` after three
    // spaces and before the last column, so the needs-you count is never
    // dropped to keep every tab (STEP4-SPEC §6.1).
    let reserve = if needs_you > 0 {
        needs_you_short(needs_you).chars().count() as u16 + 4
    } else {
        0
    };
    let mut hits = Vec::new();
    let mut column = HEADER_PREFIX + HEADER_GAP;
    for top in View::TABS {
        let end = column + label(top).chars().count() as u16;
        if end.saturating_add(reserve) > width {
            hits.clear();
            break;
        }
        hits.push((column..end, top));
        column = end + HEADER_GAP;
    }
    if hits.is_empty() {
        hits.clear();
        let Some(top) = view.top() else {
            return hits;
        };
        let column = HEADER_PREFIX + HEADER_GAP;
        let end = column + label(top).chars().count() as u16;
        if end <= width {
            hits.push((column..end, top));
        }
    }
    hits
}

/// The shortest form of the needs-you count in the header.
pub fn needs_you_short(needs_you: usize) -> String {
    format!("◆ {needs_you}")
}

/// The label a header tab shows.
pub const fn header_label(top: TopView, compact: bool) -> &'static str {
    if compact {
        top.short_label()
    } else {
        top.label()
    }
}

/// Column ranges of the Library section names (`Agents 1`, …) on the
/// section row. Separators are 3 spaces, 2 when compact or when 3 do not
/// fit; an empty result means only the current section is drawn.
pub fn section_hits(
    width: u16,
    compact: bool,
    counts: Option<[usize; 5]>,
) -> Vec<(Range<u16>, View)> {
    let gaps: &[u16] = if compact { &[2] } else { &[3, 2] };
    for gap in gaps {
        let mut hits = Vec::new();
        let mut column = 1u16;
        let mut fits = true;
        for (index, section) in View::LIBRARY.iter().enumerate() {
            let label = match counts {
                Some(counts) => format!("{} {}", section.label(), counts[index]),
                None => format!("{} ·", section.label()),
            };
            let end = column + label.chars().count() as u16;
            if end > width {
                fits = false;
                break;
            }
            hits.push((column..end, *section));
            column = end + gap;
        }
        if fits {
            return hits;
        }
    }
    Vec::new()
}

/// The list index under a click: `list_offset + (y - list.y) / row_height`.
pub fn row_at(list: Rect, row: u16, list_offset: usize, row_height: u16) -> Option<usize> {
    if row < list.y || row >= list.bottom() || row_height == 0 {
        return None;
    }
    Some(list_offset + usize::from((row - list.y) / row_height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(width: u16, height: u16, view: View, mode: Mode, hide: bool) -> FrameLayout {
        let focus = if mode == Mode::Terminal {
            Focus::Detail
        } else {
            Focus::List
        };
        frame_layout(Size::new(width, height), view, mode, focus, true, hide)
    }

    #[test]
    fn preview_and_typing_share_one_pane_geometry() {
        for (width, height) in [(120, 30), (100, 30), (80, 24)] {
            let preview = at(width, height, View::Sessions, Mode::Control, false);
            let typing = at(width, height, View::Sessions, Mode::Terminal, false);
            assert_eq!(preview.pane, typing.pane, "{width}x{height}");
            assert_eq!(preview.list, typing.list, "{width}x{height}");
            // `hide_list_typing` changes nothing until typing starts.
            assert_eq!(
                at(width, height, View::Sessions, Mode::Control, true).pane,
                preview.pane
            );
            let hidden = at(width, height, View::Sessions, Mode::Terminal, true);
            assert_eq!(hidden.list.width, 0);
            assert_eq!(hidden.hairline, None);
            // One blank column on each side of a full-width pane (V3d).
            assert_eq!((hidden.pane.x, hidden.pane.width), (1, width - 2));
            assert_eq!(hidden.pane_header.x, hidden.pane.x);
        }
        let home = at(120, 30, View::Sessions, Mode::Control, false);
        assert_eq!((home.pane.width, home.pane.height), (67, 25));
        assert_eq!(home.pane_header, Rect::new(52, 2, 67, 1));
    }

    #[test]
    fn standard_density_uses_the_operator_grid_split() {
        assert_eq!(list_width(120), 49);
        assert_eq!(list_width(72), 32);
        assert_eq!(list_width(200), 52);
        for width in [72u16, 100, 120, 160] {
            let frame = at(width, 30, View::Sessions, Mode::Control, false);
            let list = list_width(width);
            assert_eq!(frame.list, Rect::new(0, 2, list - 1, 26));
            assert_eq!(frame.hairline, Some(Rect::new(list, 2, 1, 26)));
            assert_eq!(frame.pane.x, list + 3);
            assert_eq!(frame.pane.right(), width - 1);
        }
    }

    #[test]
    fn boards_use_responsive_gutters_internal_padding_and_panel_gaps() {
        for (width, height) in [(48u16, 27u16), (80, 24), (120, 30), (160, 50)] {
            let frame = at(width, height, View::Projects, Mode::Control, false);
            // Rows 1 and h-2 carry the full-width hairlines around the body.
            assert_eq!(frame.header, Rect::new(0, 0, width, 1));
            assert_eq!(frame.top_rule, Rect::new(0, 1, width, 1));
            assert_eq!(frame.body, Rect::new(0, 2, width, height - 4));
            assert_eq!(frame.bottom_rule, Rect::new(0, height - 2, width, 1));
            assert_eq!(frame.hint, Rect::new(0, height - 1, width, 1));
            if let Some(hairline) = frame.hairline {
                // Two blank columns on each side of the hairline.
                assert_eq!(frame.detail.x, hairline.x + 3);
                assert_eq!(hairline.x, frame.list.right() + 1);
            } else {
                assert!(frame.compact);
                assert_eq!(frame.list.width, width);
            }
        }
        // Library keeps body row 0 for the section row and row 1 blank.
        let library = at(120, 30, View::Mcp, Mode::Control, false);
        assert_eq!(library.sections, Rect::new(0, 2, 120, 1));
        assert_eq!(library.list.y, 4);
    }

    #[test]
    fn mouse_focus_uses_the_same_board_gutters_and_settings_gap() {
        // The Archive keeps the Sessions frame: hairline at column 49.
        let archive = at(120, 30, View::Archive, Mode::Control, false);
        assert_eq!(archive.list.width, 48);
        assert_eq!(archive.hairline.map(|rect| rect.x), Some(49));
        let hits = header_hits(120, View::Sessions, false, 0);
        assert_eq!(
            hits,
            vec![
                (7..15, TopView::Sessions),
                (18..26, TopView::Projects),
                (29..36, TopView::Library),
                (39..48, TopView::Providers),
            ]
        );
        // Two-line rows: the click maps through the list offset.
        let list = Rect::new(0, 2, 49, 26);
        assert_eq!(row_at(list, 2, 0, 2), Some(0));
        assert_eq!(row_at(list, 5, 0, 2), Some(1));
        assert_eq!(row_at(list, 5, 3, 2), Some(4));
        assert_eq!(row_at(list, 1, 0, 2), None);
        assert_eq!(row_at(list, 28, 0, 2), None);
    }

    #[test]
    fn interactive_terminal_keeps_a_padded_sidebar_until_expanded() {
        // The list stays beside the pane while typing; the saved `z`
        // preference or a double-Tab zoom (`App::expanded`, passed in as
        // `hide_list_typing`) hides it while the pane owns the keys.
        let typing = at(120, 30, View::Sessions, Mode::Terminal, false);
        assert_eq!(typing.list.width, 48);
        assert_eq!(typing.hairline.map(|rect| rect.x), Some(49));
        // Compact typing keeps the perf build's narrow list beside the pane.
        let compact = at(48, 27, View::Sessions, Mode::Terminal, false);
        assert!(compact.compact);
        assert_eq!(compact.list.width, 15);
        assert_eq!((compact.pane.x, compact.pane.width), (19, 28));
        // Without the split preview, the list fills LIST and the pane fills
        // TYPING.
        let list_only = frame_layout(
            Size::new(120, 30),
            View::Sessions,
            Mode::Control,
            Focus::List,
            false,
            false,
        );
        assert_eq!((list_only.list.width, list_only.detail.width), (120, 0));
        let pane_only = frame_layout(
            Size::new(120, 30),
            View::Sessions,
            Mode::Terminal,
            Focus::Detail,
            false,
            false,
        );
        assert_eq!((pane_only.list.width, pane_only.pane.width), (0, 118));
    }

    /// Tab while typing moves the focus to the list and keeps the terminal
    /// view: the list comes back even when `z` or a double-Tab zoom hides it
    /// while the pane owns the keys.
    #[test]
    fn typing_with_the_list_focused_always_shows_the_list() {
        let frame = |focus, hide| {
            frame_layout(
                Size::new(120, 30),
                View::Sessions,
                Mode::Terminal,
                focus,
                true,
                hide,
            )
        };
        assert_eq!(frame(Focus::Detail, true).list.width, 0);
        let listed = frame(Focus::List, true);
        assert_eq!(listed.list.width, 48);
        // Same pane as the list-beside-pane typing view: no reflow.
        assert_eq!(listed.pane, frame(Focus::Detail, false).pane);
        // Compact and split-off too (perf build): a narrow list on a phone
        // width, the usual one at 120 columns.
        for split in [true, false] {
            let compact = frame_layout(
                Size::new(48, 27),
                View::Sessions,
                Mode::Terminal,
                Focus::List,
                split,
                false,
            );
            assert_eq!(compact.list.width, 15);
            assert_eq!(compact.hairline.map(|rect| rect.x), Some(16));
            assert_eq!((compact.pane.x, compact.pane.width), (19, 28));
            let standard = frame_layout(
                Size::new(120, 30),
                View::Sessions,
                Mode::Terminal,
                Focus::List,
                split,
                false,
            );
            assert_eq!(standard.list.width, 48);
        }
        // Too narrow for both: the pane alone (the caller leaves typing).
        let narrow = frame_layout(
            Size::new(30, 27),
            View::Sessions,
            Mode::Terminal,
            Focus::List,
            true,
            false,
        );
        assert_eq!(narrow.list.width, 0);
        assert!(!typing_list_fits(30, true));
        assert!(typing_list_fits(36, true));
    }

    fn agent(width: u16, height: u16, focus: Focus, split: bool, hide: bool) -> FrameLayout {
        frame_layout_for(
            Size::new(width, height),
            View::Sessions,
            Mode::Terminal,
            focus,
            split,
            hide,
            PaneKind::Agent,
        )
    }

    /// STEP4-SPEC §3.1: an agent's typing pane keeps 60 columns whenever
    /// the terminal can give them; the list beside it narrows (35 percent,
    /// then 16 columns) before it hides behind the rail.
    #[test]
    fn agent_typing_pane_floor() {
        for ((width, height), (list, pane)) in [
            ((80, 24), (15, 60)),
            ((86, 24), (21, 60)),
            ((100, 30), (21, 74)),
            ((107, 30), (42, 60)),
            ((120, 30), (48, 67)),
            ((160, 45), (51, 104)),
        ] {
            let frame = agent(width, height, Focus::Detail, true, false);
            assert_eq!(
                (frame.list.width, frame.pane.width),
                (list, pane),
                "{width}x{height}"
            );
            assert_eq!(frame.rail, None, "{width}x{height}");
        }
        for width in 36..=200u16 {
            let frame = agent(width, 30, Focus::Detail, true, false);
            if width - 2 >= MIN_AGENT_PANE_WIDTH {
                assert!(
                    frame.pane.width >= MIN_AGENT_PANE_WIDTH,
                    "{width}: {}",
                    frame.pane.width
                );
            }
        }
        // No list leaves 60 columns: the rail keeps the line on the left.
        for (width, pane) in [(48u16, 45u16), (70, 67), (79, 76)] {
            let frame = agent(width, 27, Focus::Detail, true, false);
            assert_eq!(frame.list.width, 0, "{width}");
            assert_eq!(frame.rail, Some(Rect::new(0, 2, RAIL_WIDTH, 23)), "{width}");
            assert_eq!((frame.pane.x, frame.pane.width), (2, pane), "{width}");
            assert_eq!(frame.pane_header.x, 2);
        }
        // A zoom, `z` or split-off hides the list on purpose: no rail.
        assert_eq!(agent(48, 27, Focus::Detail, true, true).rail, None);
        assert_eq!(agent(48, 27, Focus::Detail, false, false).rail, None);
        assert_eq!(agent(48, 27, Focus::Detail, true, true).pane.width, 46);
        // Preview (LIST) never changes for the kind.
        let preview = |kind| {
            frame_layout_for(
                Size::new(100, 30),
                View::Sessions,
                Mode::Control,
                Focus::List,
                true,
                false,
                kind,
            )
        };
        assert_eq!(preview(PaneKind::Agent), preview(PaneKind::Shell));
    }

    /// Shells keep today's numbers (20-column floor).
    #[test]
    fn shell_typing_unchanged() {
        let shell = at(48, 27, View::Sessions, Mode::Terminal, false);
        assert_eq!((shell.list.width, shell.pane.width), (15, 28));
        assert_eq!(shell.rail, None);
        for width in [72u16, 80, 100, 120, 160] {
            let typing = at(width, 30, View::Sessions, Mode::Terminal, false);
            let preview = at(width, 30, View::Sessions, Mode::Control, false);
            assert_eq!(typing.pane, preview.pane, "{width}");
        }
        // 36 columns: a 16-column pane is under the shell floor, so the
        // list hides while the pane owns the keys (deliberate change) and
        // still comes back under the list focus.
        assert_eq!(typing_list_width(36, true, PaneKind::Shell), None);
        let narrow = at(36, 20, View::Sessions, Mode::Terminal, false);
        assert_eq!(narrow.list.width, 0);
        // The rail keeps the click and wheel exits the list gave.
        assert_eq!(narrow.rail, Some(Rect::new(0, 2, RAIL_WIDTH, 16)));
        assert_eq!(narrow.pane.x, RAIL_WIDTH);
        // Under 36 columns a shell never had a list: no rail either.
        assert_eq!(at(35, 20, View::Sessions, Mode::Terminal, false).rail, None);
        assert!(typing_list_fits(36, true));
        assert_eq!(typing_list_width(40, true, PaneKind::Shell), Some(16));
    }

    /// STEP4-SPEC §3.2: under the list focus the list always comes back
    /// (every width >= 36); the pane keeps the typing width when a list
    /// fits beside it, else it is drawn cropped beside the usual list.
    #[test]
    fn agent_list_focus_keeps_the_list_without_a_new_pane_size() {
        for width in [80u16, 86, 100, 120, 160] {
            let typing = agent(width, 30, Focus::Detail, true, false);
            let listed = agent(width, 30, Focus::List, true, false);
            assert_eq!(listed.pane, typing.pane, "{width}");
            assert_eq!(listed.list, typing.list, "{width}");
        }
        // 48 columns: the narrow list comes back; the pane is cropped.
        let listed = agent(48, 27, Focus::List, true, false);
        assert_eq!((listed.list.width, listed.pane.width), (15, 28));
        assert_eq!(listed.rail, None);
        // After a zoom (hidden list), the usual list beside a cropped pane.
        let zoomed = agent(120, 30, Focus::List, true, true);
        assert_eq!((zoomed.list.width, zoomed.pane.width), (48, 67));
        // Under 36 columns there is no list to focus.
        assert_eq!(agent(30, 27, Focus::List, true, false).list.width, 0);
    }

    /// V1 and V2 at 160x45: hairlines on rows 1 and 43; two blank columns
    /// on each side of the vertical line; a 104-column mirror.
    #[test]
    fn hairlines_and_padding_frame_the_vertical_line() {
        let frame = at(160, 45, View::Sessions, Mode::Control, false);
        assert_eq!(frame.top_rule, Rect::new(0, 1, 160, 1));
        assert_eq!(frame.bottom_rule, Rect::new(0, 43, 160, 1));
        assert_eq!(frame.list, Rect::new(0, 2, 51, 41));
        assert_eq!(frame.hairline, Some(Rect::new(52, 2, 1, 41)));
        assert_eq!(frame.detail.x, 55);
        assert_eq!((frame.pane.x, frame.pane.width), (55, 104));
        assert_eq!(frame.pane_header.x, frame.pane.x);
        assert_eq!(frame.pane_header.width, frame.pane.width);
        // A tiny terminal has no room for the rules.
        let tiny = at(40, 3, View::Sessions, Mode::Control, false);
        assert_eq!((tiny.top_rule.height, tiny.bottom_rule.height), (0, 0));
    }

    #[test]
    fn compact_header_hits_only_the_active_name() {
        // 48 columns: the four short labels fit.
        assert_eq!(
            header_hits(48, View::Mcp, true, 0),
            vec![
                (7..10, TopView::Sessions),
                (13..17, TopView::Projects),
                (20..23, TopView::Library),
                (26..30, TopView::Providers),
            ]
        );
        // Narrower than the four: only the current one, the Archive in the
        // Sessions tab.
        assert_eq!(
            header_hits(28, View::Archive, true, 0),
            vec![(7..10, TopView::Sessions)]
        );
        assert_eq!(
            header_hits(28, View::Providers, true, 0),
            vec![(7..11, TopView::Providers)]
        );
    }

    #[test]
    fn library_section_hits_follow_the_drawn_names() {
        let counts = Some([1, 0, 32, 104, 4]);
        let wide = section_hits(120, false, counts);
        assert_eq!(wide[0], (1..9, View::Agents));
        assert_eq!(wide[1], (12..16, View::Os));
        assert_eq!(wide.last().map(|hit| hit.1), Some(View::Rules));
        // 48 columns: two-space separators still fit.
        let compact = section_hits(48, true, counts);
        assert_eq!(compact.len(), 5);
        assert_eq!(compact[1], (11..15, View::Os));
        assert!(compact.last().unwrap().0.end <= 48);
        // Too narrow: only the current section is drawn, nothing to hit.
        assert!(section_hits(30, true, counts).is_empty());
        // Before the first read the counts are dots.
        assert_eq!(section_hits(120, false, None)[0], (1..9, View::Agents));
    }
}
