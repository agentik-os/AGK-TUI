# Step 1 spec: new frame and palettes

Roadmap step 1 is "New frame and palettes, rendering only, no new data". This spec turns that entry, and the screens in `screens.json`, into concrete changes to `apps/agk-tui`. Line numbers refer to branch `feat/redesign-2` as of 2026-12-05.

Inputs:
- `proposal-data.json`: principles, remove, keep, add, keymap, terminal_palette, roadmap.
- `screens.json`: marked-up target rows for the seven screens.
- `CONTROLS.md`: the control registry. Every control that exists today has a row there, giving its home after step 1 and step 2 and the test that proves it.

## 0. Rules for this step

1. **No new data sources.**
   - Nothing new is read from runtime.db, provider hooks, the archive, or MCP probes.
   - The needs-you diamond (◆) is drawn only when a runtime's status is already `waiting` or `attention`. Today nothing writes those values, so the diamond does not appear. It is never faked.
   - The "N archived" line, the "data Ns" badge and the Health counters are not drawn in step 1.
2. **No feature loss.** Each removed control gets a new home or an alias in this step. See `CONTROLS.md`.
3. **Keep the performance work as it is:**
   - registry refresh runs in `spawn_blocking`, and footer metrics come from a worker thread;
   - draw only when the dirty flag is set;
   - typed characters are batched;
   - the rmux window is resized only in Terminal mode;
   - the preview fingerprint stays.

   Every new value shown on screen is either computed while drawing from state already in memory, or cached in `set_snapshot`. Step 1 adds no timer, no blocking call and no unconditional redraw.
4. **Approved behaviours that must not change:**
   - Titles: `r` sets a manual title that is never overwritten, `a` asks for an auto-title, `R` renames the RMUX id.
   - Fixed list order (newest created first) by default; by-activity order is optional.
   - The seven launch targets, in this order.
   - Atomic bracketed paste and paste-burst handling.
   - Closing archives the session, after a confirmation.
   - AGK refuses to close or mirror its own host session.
   - Ctrl-g leaves typing.
   - Every tui.conf key still loads.
5. **Language.** All code comments and UI text are in English. No emoji. Sentence case everywhere. ALL CAPS is allowed only for the `LIST` and `TYPING` chips and for real acronyms (AGK, RMUX, MCP, OS, CPU, RAM, ID).

## 1. Frame geometry

### 1.1 One layout function for both modes

Add a new module, `src/layout.rs`, holding a pure function. It replaces `panes`, `terminal_panes`, `operator_grid_list_width`, `terminal_preview_area`, `terminal_content_area`, `focus_at` and `terminal_focus_at`. Those functions become thin wrappers, or are deleted.

```rust
pub struct FrameLayout {
    pub header: Rect,          // row 0
    pub body: Rect,            // rows 2 ..= h-3 (rows 1 and h-2 carry the hairlines, see §4.1)
    pub list: Rect,            // width 0 when hidden
    pub hairline: Option<Rect>,// 1 column, only when list and pane are both shown
    pub pane_header: Rect,     // first row of the pane column
    pub pane: Rect,            // the mirror area under pane_header
    pub hint: Rect,            // row h-1
    pub compact: bool,
}
pub fn frame_layout(size: Size, view: View, mode: Mode, focus: Focus,
                    split_preview: bool, hide_list_typing: bool) -> FrameLayout
```

Vertical layout:
- header, 1 row;
- blank, 1 row;
- body, `Min(1)` rows;
- blank, 1 row;
- hint, 1 row.

At 120x30 this gives a 26-row body: 1 row of pane header and a 25-row pane.

Horizontal layout:
- **Not compact:** the list is `clamp(width * 41 / 100, 32, 52)` columns wide, which is 49 at 120 columns. Then comes the hairline (1 column), then a 1-column gap, then the pane takes the rest (69 at 120 columns). The list keeps a 1-column left gutter inside its own rect. Rows start with a space, as in `screens.json`.
- **Compact** (`density() == Compact`, meaning width < 72 or height < 18): one column.
  - LIST mode shows the list. Detail focus shows the detail (Projects, Library, Settings).
  - TYPING mode shows only the pane.

Rules:
- **Same geometry in preview and typing.** `Mode` does not affect the rects. The only exception is `hide_list_typing`, which is applied only when `mode == Terminal`. So at 120x30 the pane rect is 69x25 in both preview and typing. Test G1 asserts this.
- **`split_preview == false`:**
  - On Sessions in LIST mode, the list takes the full width and no pane is drawn.
  - In TYPING, the pane takes the full width.
  - This is today's behaviour, without the boxes.
- **`app.expanded`** stays as a field, so the Control-mode expand still works for Projects and Library detail with focus Detail in compact. It no longer has any effect in Terminal mode. In Terminal mode, `hide_list_typing` alone decides whether the list is shown.

`main.rs` changes to match:
- l.~627: the layout key adds `hide_list_typing` and drops `expanded` from the Terminal-mode part.
- l.~640: `preview_width/height` come from `frame_layout(..).pane` in both modes.
- The resize stays gated on `app.mode == Mode::Terminal` in `refresh_preview` (l.1494). Do not touch that gate.

### 1.2 Header (row 0)

In ui.rs, `draw_header` replaces `draw_nav` (l.244) and `draw_footer_separator` (l.1969).

**Left side:**
- The text ` agk`, in text colour, normal weight.
- Then three view names separated by 3 spaces: `Sessions   Projects   Library`.
  - In LIST mode the active view uses `accent` and the others use `muted`.
  - In TYPING all three use `muted`. The accent moves to the chip (principle 5).
  - While `view == Settings`, the three names are muted and `Settings` is appended in accent.
- No underline, no bold, no hotkey digits, no uppercase.

**Right side**, right-aligned, items separated by 3 spaces:
- `◆ N needs you` in warn. Shown only when N > 0, which in practice means step 3.
- `● N working` in ok.
- `○ N idle` in muted.
- The host label in faint.
- When space is short, items are dropped in this order: host label first, then the words, so `● 4` remains. The counts are dropped last.

**Compact header**, as in screen 7:
- ` agk   Sessions ›`, the active name in accent followed by a faint `›`.
- Counts without words: `◆ 1  ● 4  ○ 3`.
- No host label.

**Counts:** `App::counts` is cached in `set_snapshot` (model.rs l.427), using the state classifier in §2.3. It is never recomputed per draw.

**Host label:**
- Resolved once in `App::new`, stored as `App.host_label: String`.
- Source order:
  1. the new optional tui.conf key `host_label`;
  2. the env var `AGK_HOST_LABEL`;
  3. the short hostname from `libc::gethostname`, cut at the first `.`.
- The owner sets `host_label=OLED`. Older builds ignore unknown keys, so this is safe.

**Hit-testing:** add `pub fn header_hits(width, view, compact) -> Vec<(Range<u16>, View)>`. It is a pure function that draw and the mouse code share. There is no write-back from the renderer.

### 1.3 Hairline

- One column of `│` in the `hairline` role colour, from the first body row to the last.
- Drawn only when both the list and the pane (or detail) are shown.
- There are no other rules or separators anywhere. `draw_footer_separator` is deleted.

### 1.4 Hint line (row h-1)

In ui.rs, `draw_hint_line` replaces `draw_footer` (l.1978) and `footer_context` (l.2427).

**Left side, the chip:**
- **LIST:** ` LIST ` in muted.
- **TYPING:** ` TYPING ` with fg `chip_fg` on bg `chip_bg`. At 16 colours it uses `Modifier::REVERSED` on accent instead.

**After the chip:** the hints for the current context, generated from the keymap table (§3). Each hint is drawn as `key` in text followed by `label` in muted, with 3 spaces between hints. Hints are dropped from the end, by rank, until the line fits.

**Right side:**
- `app.status` (transient, cleared after 4 s as today), muted, cut down with `abbreviate`.
- With no status, the right side is empty in step 1. Step 3 adds `data Ns` here.

**Removed from the frame:**
- The RAM / CPU / DISK / TKN metrics and the `● n LIVE` counter.
- The `AGK · session · project · branch` context.

**Where the removed items go:**
- Session, project and branch move to the pane header (§2.4).
- The host metrics move to Settings › System (§6).

## 2. Rows and panes

### 2.1 Shared list widget

In ui.rs, `selectable` (l.2285) and `panel` (l.2335) change as follows.

**`panel()`** returns `Block::new().padding(Padding::horizontal(1)).style(bg surface)`:
- no `Borders`, no title;
- with a non-painting theme `surface` is `Reset`, so the native background shows through.

Because `panel()` loses its title, every caller loses its uppercase title (" SESSIONS · n ", " MCP DETAIL ", and so on). Where a title carried information, it moves:
- The filter text `/{query}` is drawn on the first list row, as the inline filter row (see §2.5).
- Detail panes start with the item name in text colour followed by its kind in muted, which replaces the " AGENT DETAIL "-style titles.

**`selectable()`:**
- Selection style: `bg = sel, fg = text`. At 16 colours (`ResolvedPalette.depth == Ansi16`) it is `Modifier::REVERSED` with no colours set.
- `highlight_symbol("")` and `HighlightSpacing::Never`. The `▶ ` arrow gutter is removed.
- The fill covers the full width of the list rect. ratatui fills the whole item area with the highlight style, and items are padded to full width.
- In TYPING the selected row keeps the fill, but other rows drop to muted (line 1) and faint (line 2). State glyphs keep their role colour.
- Empty state: one muted line, `No matching records`.

**Write-back:** the renderer writes `app.list_offset` from `ListState::offset()` after drawing. This is the same pattern as `preview_rect`. The click-to-row mapping (§5) uses it.

**Text helpers:**
- `heading()` (l.2359) becomes sentence case, muted, not bold. Every caller with an uppercase literal changes to sentence case:
  - "COMPOSIO TOOLKITS", "CONTENT", "HOST", "REGISTRIES", "MODEL USAGE", "PROFILES", "HEALTH";
  - the help section names.
- `field()` (l.2349): the label stays muted with a padding of 14.
- `help_key()` (l.2368) is replaced by the generated key sheet (§3.3).

### 2.2 Session rows

`session_list_item` (l.667) is rewritten. Every row is exactly two lines, so moving the selection never shifts other rows.

**Line 1:**
- A space, then the state glyph in its role colour, then a space.
- The display name, which is the title or else the name. It is in text colour, or muted when idle or interrupted. Not bold.
- Right-aligned: the age in faint.

**Age format:**
- `now` if under 60 s;
- `Nm` under 60 minutes;
- `Nh` under 24 hours;
- `Nd` otherwise.

The age is computed from `last_activity` at draw time with `App::now()`. That function is `chrono::Utc::now()`, or the override field `App.clock` in tests. Ages are whole minutes, so they change only when a redraw happens for another reason. No timer is added.

> **Step 4a (STEP4-SPEC §2.2):** line 2 is now `   {TAG}  {source · }{project} · {state}`: the provider tag in a fixed six-column uppercase slot (CLAUDE, CODEX, HERMES, UNLOCK, OPENCD, ROUTER, PI, SHELL, AGENT), muted, never the accent; then `via discord` or `external` when the session does not live in AGK. The lowercase `kind` below is the step-1 form.

**Line 2:** three spaces, then `kind · project · state`, in muted. Each part comes from existing data:
- **kind:** the lowercase kind (`claude`, `codex`, `hermes`, `opencode`, `openrouter`, `terminal`). A runtime with `hermes_profile == "unlock-agent"` reads `unlock`.
- **project:** `project`, else `client`, else the basename of `home_relative(cwd)`, else `~`.
- **state:** the state word from §2.3. Extra text is added for these cases:
  - interrupted with a resumable target: ` · ⏎ resumes`;
  - an Unlock session: ` · local, no cloud`;
  - a session waiting on the user: the status reason, once step 3 writes one.
  - Durations ("working 6m") are not shown, because no data source has them yet.

**Removed lines and where their content goes:**
- Line 3 (cwd) is removed. The cwd is shown in the pane header and is still searched by `/`.
- Line 4 (model and TKN) is removed. It moves to the pane header, shown only when the token count is above 0.
- The RMUX id, which used to be added to line 2 when a title was set, moves to the pane header.

### 2.3 State glyphs (one classifier)

Add `pub fn row_state(runtime: &RuntimeRecord) -> RowState` in model.rs. Header counts, row glyphs and the palette all use it.

| status (after `projected_runtime_status`) | glyph | role | word |
|---|---|---|---|
| waiting, attention | ◆ | warn | waiting (counted as needs you) |
| working, running, active, live | ● | ok | working |
| idle, ready | ○ | muted | idle |
| interrupted, exited | ⊘ | muted | interrupted / ended |
| failed, error | ✕ | err | failed |
| starting, closing, titling | ◌ | muted | the word itself (only in-memory pending states, see below) |
| anything else, unmanaged not live | ○ | muted | the status text |

Pending states use memory that already exists, so there is no new data:
- `PendingSession` in main.rs (l.82) marks a row as `starting`.
- An `a` press marks the row as `titling` until the next snapshot.
- These go into a small `App.pending_marks: HashMap<String, &'static str>`, which `set_snapshot` clears once the snapshot reflects the change.

Each state has its own glyph shape, so 16-colour and monochrome terminals lose nothing.

### 2.4 Pane header and the session pane

Add `draw_pane_header(frame, app, rect, runtime, preview)`. It is one row:

- **Left side:**
  - the display name in text colour;
  - 2 spaces;
  - `rmux_name · branch` in muted. The branch comes from the current `footer_project` / `project_stack` lookup (ui.rs l.2455, l.836).
  - If the runtime has a token count above 0: `   model · N tokens` in faint.
- **Right side:** depends on the state.

| state | right side |
|---|---|
| LIST mode | `preview · WxH` in faint |
| TYPING | `live` in ok, then ` · WxH` in faint |
| History scroll > 0 | `history -N` in muted |

Pane body (`draw_sessions` l.519 and `draw_terminal_workspace` l.130 merge into `draw_session_pane`):

| Preview | body |
|---|---|
| Live | `PaneWidget::new(pane)` unchanged. AGK draws no border around it. |
| Captured | the tail rows, unchanged |
| History | the computed window, unchanged, with the same scroll clamping and write-backs |
| CurrentSession | one muted line: `this session runs AGK itself, not mirrored` |
| Unavailable | one muted line, see below |

The Unavailable line:
- `ended HH:MM · ⏎ resumes` when the target can be resumed (managed, or has `native_session`).
- `ended HH:MM` when it cannot be resumed.
- `offline · {detail}` when the pane failed for a known reason.
- HH:MM is the local time of `last_activity`.

The `offline_notice` (l.236) and `provider_unavailable` (l.229) panels, with their instructions, are deleted. The instructions are in the hint line and the key sheet.

`draw_terminal_workspace` and `draw_sessions` merge into one `draw_sessions(frame, app, layout, preview)`. Mode only changes:
- the styles of the list rows;
- the right side of the pane header;
- whether the list is hidden (only through `hide_list_typing` or compact).

### 2.5 Inline filter

- `/` still opens `Overlay::Search` with the same keys and live filter.
- The overlay is no longer a centred box. It renders as the first list row: `/{value}▌` in text, with the match count right-aligned in faint.
- While a filter is kept, the first list row shows `/{query}` in muted.
- The search key handling (input.rs l.703+) is unchanged.

### 2.6 Projects view

`draw_projects` (l.728) gets two-line rows:
- Line 1: the name.
- Line 2: `kind · project_summary`, in muted.

The kind is no longer coloured by `kind_color`. A kind glyph is shown instead: `▪` client, `▫` project, `·` mission, all in muted.

The detail keeps its current fields, without the box or uppercase title. The accent hint `n  new session in this project` becomes a muted line. The hint line shows `n new here` as well.

### 2.7 Library view (hosts existing screens)

Model changes:
- `View` keeps its eight variants, so the existing renderers and conversation browsers stay as they are.
- Add the following to model.rs:
  - `View::TABS: [Sessions, Projects, Library]`. Library is not a `View` variant: it is the set `View::LIBRARY = [Agents, Os, Mcp, Skills, Rules]`.
  - `View::is_library()` and `View::top() -> TopView { Sessions, Projects, Library }`.
  - `App.library_view: View`, the last Library section used, default `Agents`.
- `set_view` (l.374) records `library_view` when it enters a Library section.

Rendering:
- Body row 0 shows the section row ` Agents N   OS N   MCP N   Skills N   Rules N`, with the current section in text colour and the others in muted. N is the length of the existing snapshot list.
- Body row 1 is blank.
- The remaining rows show the existing renderer for that section (`draw_agents`, `draw_os`, `draw_mcp`, `draw_skills`, `draw_rules`), in the new list and detail frame.

Keys:
- **Tab / Shift-Tab:** next or previous section, wrapping. This calls `set_view`, which leaves a conversation list exactly as Esc would. Tab no longer moves focus between list and detail in Library.
- **Reaching the detail:**
  - The keys PgUp, PgDn and Home scroll `detail_scroll` while the focus is on the list.
  - A click on the detail focuses it, and the wheel over the detail scrolls it.
  - Enter keeps its current meaning in each section: conversations for Agents and OS, focus the detail for the other sections.

The full merge (deduplicated skills, honest MCP status, the `y` copy key, load on open) is step 2.

## 3. One keymap table

### 3.1 The table

Add the module `src/keymap.rs`. It is the only source for:
- the hints on the hint line;
- the shortcut column in the palette;
- the `?` key sheet;
- Settings › Help.

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd { Select, Open, LeaveTyping, ViewSessions, ViewProjects, ViewLibrary,
  PrevNextView, NextSection, New, Title, AutoTitle, RenameId, Close, HideList,
  TogglePreview, Filter, Palette, Settings, Health, Keys, Rescan, Reload, Quit,
  Back, History, Newline, Paste, CopyDrag, ThemeCustomize, ThemeEdit, ColorDepth,
  ListOrder, Forward, /* ... */ }

bitflags-like u16 consts: CTX_SESSIONS, CTX_PROJECTS, CTX_LIBRARY, CTX_SETTINGS,
  CTX_TYPING, CTX_OVERLAY, CTX_COMPACT_HIDE (drop on compact)

pub struct Binding {
    pub cmd: Cmd,
    pub keys: &'static str,   // display form: "⏎", "ctrl-p", "F5", "1 2 3"
    pub hint: &'static str,   // short label for the hint line, "" = never on it
    pub sheet: &'static str,  // sentence for the key sheet
    pub ctx: u16,
    pub rank: u8,             // hint-line order; lower first
}
pub const KEYMAP: &[Binding] = &[ ... ];
pub fn hints(ctx: u16, compact: bool) -> impl Iterator<Item = &'static Binding>;
pub fn key_for(cmd: Cmd) -> Option<&'static str>;
pub fn sheet() -> Vec<(&'static str /*section*/, &'static Binding)>;
```

The rows follow `proposal-data.json → keymap`, limited to what exists in step 1. Step-1 hint lines, matching `screens.json`:

| context | hints |
|---|---|
| LIST, Sessions | ⏎ type · n new · r title · a auto-title · x close · / filter · ctrl-p commands · ? keys. `space next ◆` is added only once step 3 writes waiting states. |
| TYPING | keys go to {kind} · ctrl-g back to list · shift-⏎ newline · pgup history · drag copy · paste arrives whole |
| LIST, Projects | ⏎ open · n new here · / filter · F5 rescan · ctrl-p commands · ? keys |
| LIST, Library | tab section · ↑↓ move · ⏎ open · / filter · F5 rescan · ctrl-p commands |
| Settings | ↑↓ row · ←→ change · ⏎ save · esc revert and close · C customize · E edit · D depth |
| Overlay | the keys of that overlay (move, ⏎ choose, esc cancel) |

### 3.2 Dispatch stays in input.rs, a test ties the two

In step 1, dispatch is not table-driven. Instead, the test `keymap_matches_dispatch` (input.rs) checks the two against each other:
- It goes through every `Binding` with a parseable key in each context it declares.
- It feeds that key to `handle_key_for_layout` on a fixture app.
- It asserts the observable effect matches `cmd`: the view changed, the overlay opened, the action returned.

This test is what removes the class of bug where a hint is wrong, such as "r Refresh" or "q Detach".

### 3.3 Key sheet

- `?` opens a new overlay, `Overlay::KeySheet { scroll }`, instead of switching to Settings › Help.
- The overlay is rounded and shows the content of `keymap::sheet()`, grouped by context: List, Typing, Overlays, Settings, Mouse.
- ↑↓ and PgUp/PgDn scroll it. Esc or `?` closes it.
- `draw_help` (l.1866) renders the same generated text, so the Settings › Help section stays and agrees with the sheet.
- The test `help_documents_all_interaction_layers` is rewritten to assert sheet content.

## 4. Keys that change in step 1

Changes in input.rs `handle_key_for_layout` (l.158) and the main.rs Terminal branch (l.726-890):

| key | today | step 1 |
|---|---|---|
| 1-5 on the Sessions list | open the NewName dialog for Hermes, Codex, Claude, OpenCode, OpenRouter (l.205-219) | **removed**; digits only switch views. `n` opens the picker. |
| 1 / 2 / 3 | Sessions / Projects / Agents | Sessions / Projects / Library (at `library_view`) |
| 4 5 6 7 | OS / MCP / Skills / Rules | kept as hidden aliases: Library at that section (key sheet only) |
| 8 | Settings | kept as a hidden alias for Settings (`,` is the documented key) |
| r outside Sessions | Refresh | status `r sets a session title · F5 rescans` |
| F5 | Refresh | Refresh (the only rescan key) |
| Tab in Sessions LIST | single Tab enters the pane (Terminal); double Tab expands | single Tab enters the pane (unchanged); double Tab enters and zooms (restored, §4.1) |
| Tab in TYPING | toggles the sidebar focus, or expands on a double Tab; never forwarded | **unchanged (restored, §4.1)**: Tab and Ctrl-g are the keys AGK takes; shift-Tab, Esc and ctrl-r go to the agent. |
| z | none | toggles `preferences.hide_list_typing`, persisted. Works in LIST (it applies on the next typing) and from Settings › Sessions. |
| Terminal-mode sidebar focus (n x r q Ctrl-r, ←→, ↑↓ Enter while `mode == Terminal && focus == List`) | routed actions | **kept (restored, §4.1)**, and every other LIST key works there too. A click on another row while typing switches session and stays in typing. |
| C / D / E in Appearance | only lowercase works | both cases work (fixes the mismatch with the hint) |
| ←/→ in Settings detail | change view | settings_left / settings_right (change the value). In the Settings list, ←/→ leave Settings for the previous or next top view. |
| Esc in Settings with list focus | focus list (no-op) | close Settings, return to `App.view_before_settings` (and revert the theme preview) |
| `?` | Settings › Help | the key sheet overlay |
| Palette "Detach AGK" | quits without confirmation | renamed "Quit AGK"; opens ConfirmQuit like `q`, hint `q q` |
| h / l with Nav focus | previous / next view | Nav focus no longer exists (no clickable nav state); ←/→ remain |

Code removed:
- `Focus::Nav` and the related checks in input.rs (l.194, l.205 guard).

Code first removed in step 1 and restored by the navigation parity amendment (§4.1): `DOUBLE_TAB_TIME`, `register_tab`, `last_tab_at`, the `double` parameter of `session_tab`, `terminal_sidebar_control_key`, `terminal_sidebar_key`, `terminal_top_nav_key` and the Terminal-mode list focus.

The Terminal-mode branch keeps, unchanged from the perf build:
- Ctrl-g handling;
- Tab, double Tab and the list focus (§4.1);
- the scroll keys (`terminal_scroll_key`), unless a full-screen program owns the screen;
- the mouse routing.

Everything else goes to the provider through the existing batched paths (`typed`, `send_typed`, `send_terminal_event`, `burst::coalesce`).

### 4.1 Navigation parity amendment (6 Dec 2026)

The owner's rule after trying steps 1-3: performance and design were to be redone, not the navigation. Every navigation gesture of the perf build (commit dcf5184) works the same way again; where this spec contradicted it, the perf build wins. Diagnosis: `NAV-PARITY-DIAGNOSIS.md`.

| Gesture | Behaviour |
|---|---|
| Tab while typing | The list beside the pane takes the focus (`mode == Terminal && focus == List`). The terminal view, the session and its live preview stay; nothing is sent. |
| With the list focused | ↑↓ and j/k switch sessions, the pane follows live. Enter or Tab types into the selected one; Enter on an ended row resumes it exactly as in LIST. n, x, r, q, ctrl-r, ←/→ and the redesign's other LIST keys (space, a, R, /, ctrl-p, ?, A, v, z, digits, `,`, s, F5) leave typing and run as in LIST. Esc and every key with no meaning there are swallowed, as in the perf build: a habit Esc never drops the terminal view. A paste is not sent. |
| Double Tab (320 ms) | Zooms the pane full width and keeps typing. Temporary (`App::expanded`, never saved; `z` stays the saved preference). The next Tab brings the list back with the focus on it. |
| Ctrl-g | Leaves typing from the pane and from the list focus. |
| Esc, shift-Tab, ctrl-r, arrows while the pane has the keys | Go to the program. |
| Click on another row while typing | Switches the typing to it (redesign, kept). |
| Click on the selected row or empty list space while typing | The list takes the focus. |
| Wheel over the list while typing | The list takes the focus and the selection moves by 3. |
| With the list focused: row click / second click / pane click / pane wheel | Selects with a live preview / types into it (an ended row resumes, as in LIST) / types into the selected session, and the click also reaches the program (perf build) / gives the pane the focus back and scrolls its history (perf build). |
| Any header click while typing | Leaves typing; a view name also opens that view. |
| Compact, or no split preview | While the pane has the keys it fills the width (redesign). Tab still gives the list the focus beside the pane, as in the perf build: on a compact terminal a narrow list (35 percent, 16-22 columns), otherwise the usual one. Only below 36 columns does Tab while typing return to LIST, and a resize below 36 columns with the list focused leaves typing, so the focus is never on a list that is not drawn. |
| Refused entry (AGK's own row, an ended row) | The status says why (`This session has ended; ⏎ resumes it`, `… running AGK itself …`) and the focus is on the list, on that row: in LIST, under the list focus, and after a row click while the pane had the keys. ⏎ there then acts on that row, never on the program typed into before. |
| Pane size under the list focus | The session typed into keeps following the pane size (a zoom that ends, `z` saved, a compact list), so it is never drawn cropped; a session merely previewed there is never resized. |

AGK's own row is the session of the pane AGK runs in: `$RMUX_PANE`, kept only when that pane's `#{pane_tty}` is AGK's own terminal. AGK opened in an rmux `display-popup` (C-Space, prefix g) has its own terminal, so the session under the popup is never taken as AGK's and stays enterable.

Pane commands (capture-pane, list-panes, resize-window, send-keys, paste-buffer) target `=name:` for a session name; a bare name is a unique-prefix match in RMUX, and `=name` alone is refused by pane commands.

Frame (V1-V3): full-width hairlines on rows 1 and h-2, joined to the vertical line with `┬`/`┴` drawn in the line's own colour (the accent while the pane has the keys); an overlay box keeps one blank row off both rules (rows 3 ..= h-4, or rows 2 ..= h-3 on a screen under 12 rows); two blank columns on each side of the vertical line, the selected row's fill stopping before them; one blank column on the pane's right edge, and on its left when it starts at the screen edge (the session is sized to the pane, so width - 2 when the list is hidden); the vertical line in the accent while the pane has the keys; the active view stays lit while typing; the pane header names the session once, then the RMUX name of a titled session, the kind, the branch or folder, with `● typing · W×H` on the right; no `pgup history` hint while a full-screen program owns the screen; a transient status is set off from the hints by `·`; while typing, the ctrl-g hint is kept first and a long status takes the rest of the line, cut at its end; on a compact terminal the typing hint names `tab list` before `ctrl-g back to list`.

Two existing rules stay unchanged:
- Ctrl-r while typing goes to the provider.
- Shift-Enter and Alt-Enter send a newline.

**Refresh cadence (`refresh_ms`):**
- main.rs l.467 becomes `const REGISTRY_REFRESH_TIME: Duration = Duration::from_millis(1000)`.
- `Preferences.refresh_ms` is still parsed and written back unchanged, so a value in tui.conf survives. Nothing reads it any more.
- Settings › Runtime shows one muted line: `Background refresh is automatic; refresh_ms in tui.conf is accepted and ignored.` ↑↓ and Enter in that section no longer change the cadence. Enter still rescans, like F5.
- The test `settings_runtime_vertical_arrows_persist_refresh_cadence` is replaced by `refresh_ms_is_accepted_ignored_and_preserved`.

## 5. Mouse

`handle_mouse` (main.rs l.2519) and the Terminal-mode mouse branch use `frame_layout`, `header_hits` and `app.list_offset`.

| target | LIST | TYPING |
|---|---|---|
| View name in the header | `set_view` (Library goes to `library_view`) | leave typing (Ctrl-g semantics), then `set_view` |
| Compact header | as LIST | return to the list (screen 7: "a tap on the header returns") |
| List row | select that row. Its index is `list_offset + (y - list.y) / 2`, clamped. A click on the row that is already selected acts like Enter. | select the row and `enter_selected_terminal`, staying in typing. The same refusals apply (own session, not live). |
| Pane | enters typing (unchanged) | focus stays; the click falls through to the provider (unchanged) |
| Detail (Projects, Library, Settings) | focus Detail | n/a |
| Overlay row (palette, picker, settings list, custom editor) | choose that row (`selected = row`); a second click activates | n/a |
| Wheel | unchanged: list ±3, preview ±3, detail ±3, forwarded to a full-screen program | unchanged |
| Drag / double-click in the pane | unchanged (selection.rs, `select_with_mouse`) | unchanged |

Overlay row hit-testing uses a pure function, `overlay_rows(area, overlay) -> Vec<(Rect, usize)>`, which the overlay renderer also uses.

## 6. Settings in step 1

Settings is reached with `,`. It is no longer a tab. `s` opens it at System and `?` opens the key sheet.

- The existing seven-section screen stays until step 2, in the new frame:
  - the section list on the left, 24 columns, one line per section, with full-row fill;
  - the hairline;
  - the content on the right.
- There are no boxes and no uppercase titles.

**Appearance:**
- The picker shows `Theme::PICKER = [Auto, AgentikDark, AgentikLight, Custom]`, labelled `Auto`, `Dark`, `Light`, `Custom`.
- If the saved theme is one of the 13 older themes, it is shown as a fifth row, `Midnight · from tui.conf`. ↑↓ cycles all visible rows. The other older themes are reached through the palette (§7).
- Each row shows the name, then 3 swatches downgraded to the active depth, as today.
- The custom RGB editor swatches are now passed through `downgrade` as well (fixes map fact 17.6).

**Sessions section:**
- Live preview on/off and List order are kept.
- A new row is added: `While typing: Keep the list / Hide the list`, which is `hide_list_typing`, toggled with Enter or Space on that row.

**System section (host metrics now live here only):**
- `FooterWorker` (main.rs l.374) is fed only while `app.view == View::Settings`.
  - In main.rs l.616, `footer_context_of(app)` is sent only in Settings.
  - On leaving Settings, a pause message is sent. Change the channel to `mpsc::Sender<Option<FooterContext>>`. Receiving `None` clears `current`, so the thread stops calling `refresh_for_context`, which includes the disk query that took 61% of the UI-adjacent CPU.
  - On entering Settings, the current context is sent immediately.
- `draw_system` keeps every line (HOST, REGISTRIES, MODEL USAGE, PROFILES, HEALTH), in sentence case.

## 7. Command palette in step 1

`PALETTE_ITEMS` (input.rs l.67) gets these changes:
- Each item's hint comes from `keymap::key_for(cmd)`.
- Each item can carry an optional precondition, for example "a session is selected".

Items in step 1:

- **Go to:**
  - Sessions `1`, Projects `2`, Library `3`;
  - Library: Agents / OS / MCP / Skills / Rules (no key);
  - Settings `,`, Health `s`, Keys `?`.
- **This session**, shown when a session is selected:
  - Set title… `r`
  - Auto-title with the local model `a`
  - Rename session id… `R`
  - Close and archive… `x`
  - Open / type `⏎`
- **Create:** New session… `n`. A project origin is used when the palette is opened from Projects (fixes the palette dropping the origin).
- **View:**
  - Toggle preview `v`
  - Hide list while typing `z`
  - List order: fixed / by activity (no key)
- **Theme:** `Theme: <name>` for every entry in `Theme::ALL`, all 18 including the two Agentik themes. Choosing one previews and commits it, as Enter in Appearance does.
- **Colour depth:** cycle `D`.
- **System:** Rescan `F5`, Reload AGK `ctrl-r`, Quit AGK `q q` (through ConfirmQuit).

Every one of these calls a function that already exists: `title_selected_session`, `auto_title_selected_session`, `rename_selected_session`, `close_selected_session`, `toggle_preview`, `toggle_session_order`, `commit_theme`, the colour-depth cycle, and `open_settings`. No new data is involved.

Rendering: a rounded overlay, drawn as a ratatui `Table` with two columns, the label and the right-aligned faint key. Group labels are muted rows that cannot be selected. Selection is a full-row fill. The `▶ ` gutter is gone, which fixes the indent bug.

## 8. Overlays

`draw_overlay` (l.2038) changes for every overlay:

- **Block:** `Block::bordered().border_type(BorderType::Rounded)`.
  - Border colour `hairline`, background `surface`.
  - `Padding { left: 2, right: 2, top: 1, bottom: 1 }`.
  - Title: none, or a sentence-case first line in text colour.
- **Rows:** ratatui `List` or `Table`, with `HighlightSpacing::Never` and full-row selection fill. Never prefix strings such as `"▶ "` or `"N. "` built by hand. This fixes the indent bug in the palette, the picker and the Providers list.
- **Dim pass:** behind the overlay, `dim_behind(buf, area, overlay_rect, faint)` re-colours the fg of every cell outside the overlay rect to `faint` and leaves the background alone. It is one O(w*h) pass, run only when an overlay is open.
- **Compact:** the overlay width is `area.width - 2`.
- **Accent:** marks the focused field label or the prompt `›`, and nothing else.

Per overlay:
- **NewKind:**
  - Seven rows in `SessionKind::ALL` order: a letter key in muted, the label, and a right-aligned readiness word taken from `snapshot.providers` (already loaded).
  - New in step 1: letters `h x c o r t u` pick a kind while the picker is open. The picker has no text field, so these letters cannot collide with typing. Digits 1-7 stay as aliases outside compact.
  - Enter goes to NewName as today. The two-step flow stays until step 2.
- **NewName, NewAgentConversation, RenameSession, TitleSession:** same fields, with field labels in muted and the focused label in accent. Validation messages are unchanged.
- **ConfirmClose, ConfirmQuit:** same text, in sentence case. ConfirmClose keeps "history is kept" and the warn colour on the key line.
- **CustomTheme:** a `Table` with three columns: the label, a 2-cell swatch (now downgraded), and the hex value or the live input on the focused row.
- **KeySheet:** new, see §3.3.

## 9. Themes

### 9.1 Palette roles

`Palette` (theme.rs l.19) keeps its 15 fields and adds four:
- `faint`
- `hairline`
- `chip_bg`
- `chip_fg`

Every theme defines or derives them:
- **Agentik themes:** taken directly from `terminal_palette`.
- **All other themes, and Custom:**
  - `faint = blend(text_muted, background, 40%)`
  - `hairline = border`
  - `chip_bg = accent`
  - `chip_fg = contrast_text(accent)`

`harmonized()` (l.882) adds these targets:
- faint ≥ 2.2:1
- hairline ≥ 1.3:1
- chip_fg on chip_bg ≥ 4.5:1

`ResolvedPalette` (l.737) gains `depth: ColorDepth`, so the renderer can choose reverse video at Ansi16.

### 9.2 Agentik Dark and Agentik Light

New `Theme` variants:

| variant | slug | aliases |
|---|---|---|
| `AgentikDark` | `agentik-dark` | `dark`, `agentik` |
| `AgentikLight` | `agentik-light` | `light` |

Role mapping from `terminal_palette`:

| role | from |
|---|---|
| background | bg |
| surface | surface |
| surface_alt | surface |
| text | text |
| text_muted | muted |
| faint | faint |
| border, hairline | hairline |
| border_focused | accent |
| accent | accent |
| accent_alt | muted (no second accent) |
| selection_bg | sel |
| selection_text | text |
| success | ok |
| warning | warn |
| error | err |
| info | accent |
| chip_bg, chip_fg | chip_bg, chip_fg |

- Both Agentik themes are non-painting: `paints_background() == false`. They use the terminal background unless the lightness does not match, which reuses the existing mismatch logic.
- `Theme::ALL` grows to 18 entries. Every existing slug and alias in `from_slug` (l.330) still loads: terminal, system, default, gold, ares, ocean, nord, mono, matrix, and the 16 current slugs.

### 9.3 Auto maps to Agentik

`Theme::Auto` resolves as follows in `base_palette` (l.999):

| terminal report | Auto uses | canvas |
|---|---|---|
| dark background | AgentikDark roles | `Reset` (follows the terminal) |
| light background | AgentikLight roles | `Reset` (follows the terminal) |
| none | ANSI-native Agentik variant: Reset bg and fg; DarkGray muted, faint and hairline; Blue accent and chip; Green, Yellow, Red statuses; selection reverse video | `Reset` |

This replaces `CustomColors::from_terminal` as the Auto source. `from_terminal` stays in use, because `c` still seeds Custom from it.

Owner decision, left open: the owner's saved `theme=midnight` keeps loading and is shown as the fifth picker row. Step 1 does not rewrite his tui.conf.

### 9.4 tui.conf

`Preferences` (l.1059) gets two new optional keys. Older builds ignore them.
- `hide_list_while_typing=true|false`, default false.
- `host_label=<text>`, default unset.

Every existing key still loads, and `save_to` writes every existing key:
- theme
- colors
- split_preview
- refresh_ms (written back as read)
- session_order
- the ten custom_* keys

The test `preferences_round_trip_through_the_real_file_format` is extended with the new keys, and a test is added that loads a legacy file: `theme=ares`, `refresh_ms=250`, no new keys.

## 10. Selection by session id

model.rs:
- Add `App.selected_id: Option<String>`, the `RuntimeRecord.id`. It is used for Sessions. Other views keep the existing key strings.
- `select_next`, `select_previous`, `select_session_by_name`, `set_view(Sessions)` and the mouse row select all set `selected_id`.
- `set_snapshot` (l.427) finds the index by `selected_id` first, then by the `runtime:<name>` key, which covers an unmanaged id that changed because of a rename. If neither is found, it clamps the index.
- `last_session` stores the id. `selected` stays as the derived index into `filtered_sessions()`.

With the default Created order, a new session is inserted at index 0. Before, the highlight could move in that case; now `selected` is shifted so the same id stays highlighted. Test S1 checks this.

## 11. Tests

All tests use ratatui `TestBackend`. No snapshot crate is added. Assertions check rows and cells, so they stay robust when spacing changes.

### 11.1 Fixture

The `test_app_redesign(theme, mode)` helper in ui.rs builds this fixture:
- the nine runtimes from `screens.json`: names, titles, kinds, statuses, ages and projects;
- one Unlock runtime and one interrupted runtime with `native_session`;
- `App.clock` fixed at 2026-12-05T12:00:00Z;
- `host_label = "OLED"`;
- `terminal = TerminalProfile { background: Some(#0B0B0C) or Some(#F6F5F3), foreground: None, depth: TrueColor }`;
- a `PaneState` built from the screen-1 pane text, through `SessionPreview::Captured(rows)`, so no RMUX is needed;
- 32 MCP rows, a few skills and rules, and two providers (OpenCode not installed, OpenRouter needs setup).

The `render_buffer(app, w, h, preview) -> Buffer` helper renders the fixture. `row(buf, y) -> String` trims trailing spaces.

### 11.2 The seven screens × 2 sizes × 2 themes

This is one table-driven test, `redesign_screens_render`, looping over:
- screens: 1 home, 2 typing, 3 picker (step-1 NewKind), 4 palette, 5 library (MCP), 6 settings (Appearance), 7 compact;
- sizes: 120x30 and 48x27;
- themes: AgentikDark and AgentikLight.

It runs 28 renders. Screen 7 is the 48x27 render of screen 1. At 48x27, screen 1 is that same render, so the compact assertions apply to it as well.

**Assertions for every render:**

| # | check |
|---|---|
| A1 | Row 0 starts with ` agk`. It contains `Sessions` and `Projects`; it contains `Library` when not compact. |
| A2 | The hint row (`h-1`) starts with ` LIST ` or ` TYPING `. |
| A3 | Rows 1 and `h-2` are full-width `─` hairlines; where the vertical line meets them it is joined with `┬` (row 1) and `┴` (row h-2) (§4.1). |
| A4 | No cell contains `┌ ┐ └ ┘ ├ ┤ ═`. `─` appears only on rows 1 and h-2, inside an overlay rect or inside the mirrored pane. `│` outside an overlay appears only in the hairline column, or inside the mirrored pane. |
| A5 | No row matches the regex `\b[A-Z]{4,}\b` except the whitelist: LIST, TYPING, AGK, RMUX, and text inside the pane rect. |
| A6 | No row contains `▶`. |
| A7 | Exactly one header cell run uses fg `accent` in LIST, and none in TYPING. |
| A8 | The body has no `Color::Rgb` value outside the theme's role set. This guards against one-off colours. |

**Assertions per screen at 120x30:**

| screen | checks |
|---|---|
| 1 home | Row 0 right side ends with `OLED`. It contains `● 4 working` and `○ 3 idle`. `◆` appears nowhere, because no runtime has status waiting. Row 2 col 1 is `●` with fg `success`. Column 49 is `│` with fg `hairline` from row 2 to row 27. The selected row's two lines have bg `selection_bg` on every cell from col 0 to col 48. Row 2 contains the pane header with `preview · 69×25`. Session rows take exactly 2 rows each: the third session starts at row 6. |
| 2 typing | The hint row starts with a `TYPING` chip: cells 1..8 have bg `chip_bg`. It contains `ctrl-g`. The pane header contains `live` (fg `success`) and `69×25`. The pane rect is equal to screen 1's (geometry test G1). List row text uses fg `text_muted`, glyph cells keep their role colour, and the selected row keeps its fill. |
| 3 picker | The overlay corners are `╭ ╮ ╰ ╯`. The seven labels appear in order: Hermes, Codex, Claude, OpenCode, OpenRouter, Terminal, Unlock Agent. Every label starts in the same column, which is the indent-bug check. The selected row is filled across the full inner width. Cells outside the overlay have fg `faint`. |
| 4 palette | Rounded corners. The prompt `›` uses fg `accent`. The row `Set title…` has `r` at the right edge, `Rescan` has `F5`, and `Quit AGK` has `q q`. No row reads `Refresh registries … r`. Labels share one start column. |
| 5 library | Body row 0 contains `Agents`, `OS`, `MCP`, `Skills`, `Rules`. `MCP` uses fg `text` and the others use `text_muted`. List and detail are split by the hairline. The hint row contains `tab` and `section`. |
| 6 settings | Row 0 contains `Settings` in accent. The Appearance rows are `Auto`, `Dark`, `Light`, `Custom` in that order, and no other theme name is visible unless the saved theme is an older one. With the saved theme midnight, a fifth row `Midnight · from tui.conf` appears. No `CPU` text appears outside the System section. |
| 7 compact (48x27) | Row 0 contains `Sessions ›` and `● 4`, and does not contain `OLED` or `working`. No `│` hairline column. Session rows span the full width. The hint row fits in 48 columns and starts with ` LIST `. In compact TYPING the pane is full-width and the chip is present. |

Other screens at 48x27 check only the shared assertions and the one-column layout.

### 11.3 Focused tests

| id | test name | proves |
|---|---|---|
| G1 | `preview_and_typing_share_one_pane_geometry` | `frame_layout(..Control..).pane == frame_layout(..Terminal..).pane` at 120x30, 100x30, 80x24. In Terminal mode with `hide_list_typing`, the pane is full width. |
| G2 | `click_maps_rows_and_view_names` | `header_hits` and the row mapping with `list_offset`, including a second click on the selected row returning Open |
| S1 | `selection_follows_session_id_when_a_session_is_created` | a new runtime inserted at index 0 keeps the highlight on the same id; also after a rename of an unmanaged row |
| K1 | `keymap_matches_dispatch` | every keymap binding produces its command (§3.2) |
| K2 | `digits_switch_views_and_never_create_sessions` | 1-8 in Sessions, in every density: no NewName overlay, the expected view. Replaces `direct_session_shortcuts_open_the_correct_name_dialog` and `new_session_provider_numbers_match_the_session_shortcuts`. |
| K3 | `typing_keeps_tab_and_ctrl_g_and_forwards_every_other_key` | in Terminal mode Tab moves the focus to the list and Ctrl-g returns; Shift-Tab, Esc, ctrl-r and the arrows are forwarded (keeps `terminal_escape_keys_do_not_capture_provider_control_r`) (§4.1). |
| K4 | `z_hides_the_list_while_typing_and_persists` | toggles the preference, returns PersistPreferences, and the layout reflects it |
| K5 | `r_is_title_everywhere_and_f5_is_the_only_rescan` | r outside Sessions does not return Refresh; F5 returns Refresh in every view |
| K6 | `appearance_letters_work_in_both_cases` | c/C, e/E, d/D |
| T1 | `agentik_themes_and_auto_mapping` | Auto on a dark report has AgentikDark roles, on a light report AgentikLight roles, without a report the ANSI-native variant. All three are non-painting. |
| T2 | `every_legacy_theme_name_still_loads` | every slug and alias in `from_slug` resolves to the same variant as before |
| T3 | `sixteen_colours_use_reverse_video_for_selection_and_chip` | with depth Ansi16, the selected row cells and the chip carry `Modifier::REVERSED` and no `Color::Rgb` |
| P1 | `refresh_ms_is_accepted_ignored_and_preserved` | parse, save and reload keep the value; the main loop uses `REGISTRY_REFRESH_TIME` |
| P2 | `host_metrics_are_read_only_while_settings_is_open` | `footer_context_of` is sent only when `view == Settings`; leaving sends `None`. Tested with the extracted pure function `footer_request(app, prev) -> Option<Option<FooterContext>>`. |
| P3 | `draw_happens_only_when_dirty` | the extracted `fn needs_draw(dirty, grid_capture_pending, selecting) -> bool`, and `set_snapshot` returns false and leaves the counts cache untouched for an identical snapshot |
| O1 | `overlays_have_rounded_borders_and_aligned_rows` | every `Overlay` variant at 120x30 and 48x27 |
| L1 | `library_tab_cycles_sections_and_keeps_conversation_flows` | Tab across the five sections; Enter, n, x and Esc in Agents and OS still work (extends `os_enter_lists_conversations_then_supports_new_open_and_delete`) |

### 11.4 Existing tests

Each test whose assertions encode the old chrome is rewritten, not deleted. The full mapping is in `CONTROLS.md` §C. In summary:

- **Uppercase menu, nav and footer tests**, rewritten for the header and the hint line:
  - `top_menu_is_uppercase_left_aligned_with_gap_and_separator`
  - `desktop_top_menu_uses_compact_two_space_gaps`
  - `compact_navigation_is_one_line_and_keeps_every_selected_label_complete`
  - `footer_is_one_clean_line_with_context_metrics_and_live_count`
  - `mobile_footer_keeps_all_metrics_and_a_gap_before_live`
  - `narrow_footer_never_renders_empty_context_separators`
  - `terminal_mode_reserves_the_last_row_for_the_footer`
- **Geometry tests**, rewritten for `frame_layout` and G1:
  - `boards_use_responsive_gutters_internal_padding_and_panel_gaps`
  - `mouse_focus_uses_the_same_board_gutters_and_settings_gap`
  - `interactive_terminal_keeps_a_padded_sidebar_until_expanded`
  - `entering_a_session_keeps_the_exact_operator_grid_width_and_metadata`
  - `standard_density_uses_the_operator_grid_split`
- **Double-Tab and sidebar tests**, restored with their perf-build names by the navigation parity amendment (§4.1):
  - `terminal_single_tab_only_alternates_panels_and_double_tab_expands`
  - `only_two_rapid_consecutive_tabs_form_a_double_tab`
  - `terminal_sidebar_*`
- **Offline and current-session tests**, rewritten to assert the single muted line:
  - `offline_preview_shows_the_underlying_pane_error`
  - `compact_offline_preview_keeps_the_board_but_removes_instruction_noise`

Unchanged and still required to pass:
- every burst, paste and selection test;
- the history scroll tests;
- the pane identity, reconnect and pending-creation tests;
- the custom-theme, title and close tests.

Gate: `cargo test -p agk-tui` and `cargo clippy -p agk-tui -- -D warnings` both pass.

## 12. Manual check in rmux

Run only in throwaway sessions named `zz-*`. Never kill the server and never touch other sessions.

1. `rmux new-session -d -s zz-redesign-a -x 120 -y 30 'cargo run -p agk-tui'`, then `capture-pane -p -e`. Compare against screen 1.
2. Resize to 48x27 and compare against screen 7.
3. Create a `zz-probe` shell session from the picker with `n t ⏎ zz-probe ⏎`, check it opens in typing, then press Tab and check the list takes the focus with the session still on screen; Tab again returns to typing. Close it with `x y`.
4. Check that the archived session leaves the list.
5. Kill only the `zz-*` sessions at the end.

## 13. Riskiest parts

1. **Tab forwarded while typing (reverted by §4.1).** Today Tab never reaches the agent. Forwarding it fixes shell completion and Claude Code's own Tab use. It also removes the only keyboard path from typing to the sidebar, so the sidebar actions now need Ctrl-g first. K3 covers this. The burst test `keys_after_a_session_switching_tab_reach_the_new_focus_unchanged` must be re-read, because it assumes Tab switches focus.
2. **Unified geometry.** `frame_layout` replaces six geometry functions. They are used by the renderer, by the PTY resize (`terminal_preview_area`) and by mouse hit-testing. A one-column mismatch makes the rmux window size disagree with the drawn pane, which crops the agent or makes it reflow. G1 and the 69x25 assertions in screens 1 and 2 are the guard. The resize stays gated on Terminal mode.
3. **Auto theme change.** Auto stops using the terminal's own reported colours (`from_terminal`) and uses the Agentik roles. Users of Auto on unusual terminal backgrounds see a different accent. The no-report path keeps ANSI-native colours so nothing becomes unreadable. `every_theme_is_readable_on_every_terminal_background` must cover the two new themes.
4. **FooterWorker pause.** Changing the channel type affects the thread loop. A missed resume message would leave Settings › System empty. P2 tests the request logic; the thread itself is checked manually.
5. **Removing the Terminal-mode sidebar focus and double-Tab (reverted by §4.1).** Several main.rs tests and behaviours depend on them. `CONTROLS.md` lists a home for each.
6. **Library through Tab on existing renderers.** `set_view` clears the conversation context, so Tab while inside a conversation list leaves it. This is intended, but it changes behaviour for anyone who used Tab to reach the detail there.
7. **Palette Quit now confirms.** This is a behaviour change: one extra keypress, in exchange for an honest hint.
