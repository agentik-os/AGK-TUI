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
    /// Rows 2 ..= h-3. Row 1 and row h-2 stay blank.
    pub body: Rect,
    /// Library section row (body row 0), height 0 outside Library.
    pub sections: Rect,
    /// The list column; width 0 when hidden.
    pub list: Rect,
    /// One column, only when the list and the pane are both shown.
    pub hairline: Option<Rect>,
    /// The whole right column: pane header plus pane, or a detail view.
    pub detail: Rect,
    /// First row of the right column.
    pub pane_header: Rect,
    /// The mirror area under `pane_header`.
    pub pane: Rect,
    /// Row h-1.
    pub hint: Rect,
    pub compact: bool,
}

/// Computes every rect of the frame. `Mode` does not change the geometry
/// except through `hide_list_typing`, which applies only while typing.
pub fn frame_layout(
    size: Size,
    view: View,
    mode: Mode,
    focus: Focus,
    split_preview: bool,
    hide_list_typing: bool,
) -> FrameLayout {
    let width = size.width;
    let height = size.height;
    let compact = density(width, height) == Density::Compact;
    let header = Rect::new(0, 0, width, height.min(1));
    let hint = Rect::new(0, height.saturating_sub(1), width, height.min(1));
    let body = Rect::new(0, 2.min(height), width, height.saturating_sub(4));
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
    );
    let pane_header = Rect::new(detail.x, detail.y, detail.width, detail.height.min(1));
    let pane = Rect::new(
        detail.x,
        detail.y + pane_header.height,
        detail.width,
        detail.height - pane_header.height,
    );
    FrameLayout {
        header,
        body,
        sections,
        list,
        hairline,
        detail,
        pane_header,
        pane,
        hint,
        compact,
    }
}

/// List width at a terminal width: 41 percent, clamped to 32..=52.
pub fn list_width(width: u16) -> u16 {
    (u32::from(width) * 41 / 100).clamp(32, 52) as u16
}

/// Splits a content rect into list, hairline and right column.
pub fn columns(
    area: Rect,
    view: View,
    mode: Mode,
    focus: Focus,
    split_preview: bool,
    hide_list_typing: bool,
    compact: bool,
) -> (Rect, Option<Rect>, Rect) {
    let hidden_list = Rect::new(area.x, area.y, 0, area.height);
    let hidden_detail = Rect::new(area.right(), area.y, 0, area.height);
    let typing = mode == Mode::Terminal && view == View::Sessions;
    if typing && (compact || hide_list_typing || !split_preview) {
        return (hidden_list, None, area);
    }
    if compact {
        return if focus == Focus::Detail || typing {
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
    if area.width < list_width + 3 {
        return (area, None, hidden_detail);
    }
    let list = Rect::new(area.x, area.y, list_width, area.height);
    let hairline = Rect::new(area.x + list_width, area.y, 1, area.height);
    let detail_x = area.x + list_width + 2;
    let detail = Rect::new(detail_x, area.y, area.right() - detail_x, area.height);
    (list, Some(hairline), detail)
}

const HEADER_PREFIX: u16 = 4; // " agk"
const HEADER_GAP: u16 = 3;

/// Column ranges of the clickable view names in the header. Drawing and the
/// mouse both use it, so a click always lands on the name it shows.
pub fn header_hits(width: u16, view: View, compact: bool) -> Vec<(Range<u16>, TopView)> {
    let mut hits = Vec::new();
    let mut column = HEADER_PREFIX + HEADER_GAP;
    if compact {
        let Some(top) = view.top() else {
            return hits;
        };
        let end = column + top.label().chars().count() as u16;
        if end <= width {
            hits.push((column..end, top));
        }
        return hits;
    }
    for top in View::TABS {
        let end = column + top.label().chars().count() as u16;
        if end > width {
            break;
        }
        hits.push((column..end, top));
        column = end + HEADER_GAP;
    }
    hits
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
            assert_eq!((hidden.pane.x, hidden.pane.width), (0, width));
        }
        let home = at(120, 30, View::Sessions, Mode::Control, false);
        assert_eq!((home.pane.width, home.pane.height), (69, 25));
        assert_eq!(home.pane_header, Rect::new(51, 2, 69, 1));
    }

    #[test]
    fn standard_density_uses_the_operator_grid_split() {
        assert_eq!(list_width(120), 49);
        assert_eq!(list_width(72), 32);
        assert_eq!(list_width(200), 52);
        for width in [72u16, 100, 120, 160] {
            let frame = at(width, 30, View::Sessions, Mode::Control, false);
            let list = list_width(width);
            assert_eq!(frame.list, Rect::new(0, 2, list, 26));
            assert_eq!(frame.hairline, Some(Rect::new(list, 2, 1, 26)));
            assert_eq!(frame.pane.x, list + 2);
            assert_eq!(frame.pane.right(), width);
        }
    }

    #[test]
    fn boards_use_responsive_gutters_internal_padding_and_panel_gaps() {
        for (width, height) in [(48u16, 27u16), (80, 24), (120, 30), (160, 50)] {
            let frame = at(width, height, View::Projects, Mode::Control, false);
            // Rows 1 and h-2 stay blank around the body.
            assert_eq!(frame.header, Rect::new(0, 0, width, 1));
            assert_eq!(frame.body, Rect::new(0, 2, width, height - 4));
            assert_eq!(frame.hint, Rect::new(0, height - 1, width, 1));
            if let Some(hairline) = frame.hairline {
                // One blank column between the hairline and the detail.
                assert_eq!(frame.detail.x, hairline.x + 2);
                assert_eq!(hairline.x, frame.list.right());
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
        assert_eq!(archive.list.width, 49);
        assert_eq!(archive.hairline.map(|rect| rect.x), Some(49));
        let hits = header_hits(120, View::Sessions, false);
        assert_eq!(
            hits,
            vec![
                (7..15, TopView::Sessions),
                (18..26, TopView::Projects),
                (29..36, TopView::Library),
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
        // The list stays beside the pane while typing; only the saved
        // preference hides it. `App::expanded` plays no part any more.
        let typing = at(120, 30, View::Sessions, Mode::Terminal, false);
        assert_eq!(typing.list.width, 49);
        assert_eq!(typing.hairline.map(|rect| rect.x), Some(49));
        // Compact typing is always the full-width pane.
        let compact = at(48, 27, View::Sessions, Mode::Terminal, false);
        assert!(compact.compact);
        assert_eq!((compact.pane.x, compact.pane.width), (0, 48));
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
        assert_eq!((pane_only.list.width, pane_only.pane.width), (0, 120));
    }

    #[test]
    fn compact_header_hits_only_the_active_name() {
        assert_eq!(
            header_hits(48, View::Mcp, true),
            vec![(7..14, TopView::Library)]
        );
        // The Archive belongs to the Sessions tab.
        assert_eq!(
            header_hits(48, View::Archive, true),
            vec![(7..15, TopView::Sessions)]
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
