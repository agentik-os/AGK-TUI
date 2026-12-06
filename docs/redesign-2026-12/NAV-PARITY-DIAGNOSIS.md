# Navigation parity diagnosis (6 Dec 2026)

NAVIGATION PARITY: OLD (dcf5184, agk-tui.bak-20261206-redesign2) vs NEW (98a807b, agk-tui.redesign2-broken-nav)

Bottom line: in a clean sandbox, NEW can enter sessions without trouble. Enter, pane click, Tab from the list and a second click on a row all work, on AGK-managed and outside sessions alike, including full-screen apps and sessions created after startup. The real regression is getting out. NEW keeps only one key, Ctrl-g, and every exit OLD offered is gone: Tab to the list, a click on the list, the wheel over the list, and double Tab to zoom. On top of that, a refused entry silently leaves NEW in a state where the arrow keys stop moving the selection. That state, plus the lost exits, explains "can't enter / can't get out".

How it was tested: a throwaway rmux 0.10 server under /private/tmp/claude-501/rx (own HOME and RMUX_TMPDIR, AGK_ENVIRONMENT=agentik), with a guard checked before every command. Sessions:
- AGK-managed: mgd-one and mgd-two. The repo's `bin/agk new terminal` fails: "invalid choice: 'terminal'", and the repo has no venv. So I ran the repo's `scripts/agk_control.py new shell` with the installed venv Python instead.
- Plain rmux, outside AGK: term-foo-terminal-a1b2 (zsh), term-bar-terminal-c3d4 (less), term-top-terminal-e5f6 (top), and term-late-terminal-9z9z created while NEW was running.

Each binary ran in its own 160x45 session, driven with send-keys, SGR mouse sequences and resize-window. I removed the sessions one at a time (no kill-server); the server exited by itself and the directory is deleted. The repo was not modified.

**Parity, action by action (checked = tested in the sandbox)**

| Action | OLD | NEW |
|---|---|---|
| Enter on a managed row | types into it (checked) | same (checked) |
| Enter on an outside term-* row, shell / less / top | enters (checked) | same (checked) |
| Enter on a session created after startup | — | enters (checked) |
| Tab from the list | enters typing | same (checked) |
| Click on the pane from the list | enters | same (checked) |
| Click on a row in the list | only focuses the list, selection unchanged (checked) | selects; a second click on the selected row enters (checked) — better |
| Ctrl-g while typing | back to the list | same |
| Esc while typing | goes to the program | same |
| Arrows while typing | go to the program | same (Up gives history, Left Left X gives "aXbc") |
| Resize while typing | typed session follows AGK's pane size | same (106x40 became 63x27) |
| Enter on the row running AGK | refused with a message | same |

**Regressions**

1. **Tab while typing**
   - OLD: one Tab moves focus to the list but keeps the terminal view, titled "· LIVE". Up/Down/j/k then switch sessions with a live preview, Enter types into the new one, n/x/r/q work, and ←/→ change the top menu. Checked: Tab, then Up, then Enter typed into term-bar. OLD's help says "Tab: Alternate list/provider" (old ui.rs:1882).
   - NEW: Tab goes to the program. In the sandbox, "ech" + Tab was completed to "echo" by the shell.
   - Root cause:
     - OLD main.rs:765-771 handles Tab while typing (`register_tab`/`session_tab` at 2644-2669).
     - OLD 782-819 handles the list keys while typing (`terminal_sidebar_control_key` 2576, `terminal_top_nav_key` 2693, `terminal_sidebar_key` 2671).
     - NEW main.rs:1132-1205 with `typing_key_route` at 3298-3306 keeps only Ctrl-g (comment at 1177). keymap.rs:158-159 says "Every key goes to the agent, Tab and ctrl-r included".
   - Fix: bring back OLD's typing branch. Tab moves focus to the list and stays in the terminal view; arrows, Enter, n/x/r/q and ←/→ work there; Ctrl-g still leaves. If the agent needs a literal Tab, add an opt-in setting, or forward Tab only when the list is hidden.

2. **Double Tab (zoom)**
   - OLD: a quick double Tab gives a full-width pane and keeps typing (checked); one more Tab brings the list back.
   - NEW: the first Tab enters typing and the second goes into the program as a stray Tab. Zoom now only exists as the saved `z` setting, toggled from the list (input.rs:1008-1017).
   - Root cause: NEW `session_tab` (main.rs:3388-3395) no longer has the `double` logic, and `register_tab` is gone.
   - Fix: bring back `register_tab`, map the double Tab to a temporary hidden list (not saved), and swallow the second Tab.

3. **Mouse on the list while typing**
   - OLD: any click in the list area moves focus to the list. The wheel over the list moves focus and moves the selection 3 rows (checked) (old main.rs:823-848).
   - NEW, all checked:
     - a click on the selected row does nothing (main.rs:3251-3252);
     - a click on the empty part of the list does nothing (3246-3249);
     - the wheel over the list does nothing (3238);
     - a click on another row switches the typing to that session without leaving typing;
     - a click on the empty part of the header does nothing (3224-3225).
   - Only a click on a top-menu name leaves typing.
   - Fix: a click on the selected row or on empty list space should call `leave_typing`. The wheel over the list should leave typing and move the selection, as OLD did. Keep the click on another row switching sessions, and let any header click leave.

4. **Refused entry leaves the arrows dead (both builds; much worse in NEW because nothing shows it)**
   - What happens: Tab or a pane click on a row that can't be entered (the row running AGK, or an ended row) moves focus to the pane, then the entry is refused. Up/Down then scroll an empty preview instead of moving the selection, and Enter is refused again. Checked in both builds.
   - OLD shows the focus with the cyan border of the active box. NEW shows nothing: the row stays highlighted and the hint line still says LIST. Esc gets out, but nothing tells you so.
   - Root cause:
     - NEW `handle_mouse` sets the pane focus before the check (main.rs:3072);
     - `session_tab` does the same (3388);
     - `enter_selected_terminal` (3357-3376) doesn't put the focus back when it refuses.
   - Likely trigger on the owner's machine (not reproduced): his rmux.conf lines 46-47 open AGK in a `display-popup` (C-Space or prefix g). AGK then probably takes the session under the popup as its own, so that row is always refused, which leads straight into this state.
   - Fix: on any refusal set `app.focus = Focus::List`, or set the pane focus only after a successful entry. Also show some focus cue (see the visual list below).

5. **The "can't find pane" log lines are not a target-format bug.**
   - pid 41348 wrote 14 lines within 4 seconds at 12:06:15, for zz-probe, tesst, codex-x-154030, claude-x-154030, codex-x-153507 and codex-x-151229. These look like test sessions that were killed between the session list refresh and the preview. pid 25072 (an older build) wrote the same error 1,866 times for codex-x-154030.
   - No term-* session appears in the log, so the owner's term-* previews resolved fine.
   - NEW uses bare names for pane commands, like OLD: list-panes (main.rs:2214), capture-pane (2180), resize-window (2132), send-keys (2603-2615). `=name` is only used for kill-session (2500) and has-session (2515), which rmux accepts.
   - What I measured in rmux 0.10:
     - `=name` alone fails on pane commands with "can't find pane: =mgd-one";
     - `=name:` works everywhere;
     - a bare name matches a unique prefix: `term-foo` resolved to term-foo-terminal-a1b2, and an ambiguous prefix gives an error.
   - Hidden risk in both builds: if the exact session is gone and another session's name starts with it, the preview and typed keys can go to the wrong session.
   - Fix: target `=name:` in `list_primary_pane`, `capture_visible`, `resize_window` and the send-keys fallbacks. Never use bare `=name` on pane commands.

**Visual issues (NEW frame at 160x45, 0-based columns and rows)**

V1. **No horizontal lines under the header or above the hint line.**
- Rows 1 and 43 are left empty (layout.rs:47-49), and STEP1-SPEC.md:651 (A4) bans `─` outside overlays. OLD drew a full-width `─` on both rows.
- Proposal: draw `─` in the hairline color across the full width on rows 1 and h-2. They are already reserved, so this costs no height. Join the vertical line with `┬` and `┴`, or stop it one row short at each end.
- Update A4 and the tests that assert no `─`/`│` on those rows (for example ui.rs:4641).

V2. **No margin around the vertical line.**
- The list takes columns 0-51 (`list_width` is 52; layout.rs:91-93), the line is at 52, there is one gap column at 53, and the pane runs from 54 to the screen edge at 159.
- The age text ends at column 50, so only one blank column sits before `│`. The selected row's highlight runs through column 51 and touches the line. Cut-off subtitles end with "·… │" against it.
- Proposal: two columns of padding on each side.
  - List text width = `list_width - 2`, and the highlight stops one column before the line.
  - `detail_x = list_width + 3` (layout.rs:131).
  - One empty column on the pane's right edge, so the mirror is 104 wide at 160 columns.
  - Line up the pane header and the pane content on the same left edge.

V3. **Typing view polish.**
- (a) The pane header repeats the name when a session has no title, for example "mgd-two  mgd-two   ~". It prints `display_name()` (title, or name if none) and then the name again (ui.rs:988-997, data.rs:113). Show the name once, then a type label (SHELL, CLAUDE…) and the folder or branch in muted color, with "● typing · 106×40" on the right.
- (b) Nothing marks the pane as focused. OLD had an accent border; NEW only has the TYPING label in the hint line. Proposal: while typing, color the vertical line or a line under the pane header in the single accent color.
- (c) The top bar shows no active tab while typing: "Sessions" turns muted. Keep Sessions highlighted.
- (d) In hidden-list typing (`z`), the mirrored content starts at column 0, while the pane header has a 1-column margin (ui.rs:985-987). The session is also resized to the full 160 columns. Add one column of margin on each side and resize to width - 2.
- (e) The typing hint says "pgup history" even when a full-screen program (less, top) owns the screen.
- (f) Status messages are stuck onto the end of the hint line ("? keys This session is running AGK…"). Right-align them or put a "·" separator in front.

Working copies of the old and new sources from both commits are in /private/tmp/claude-501/-Users-x-Projects-AGK-TUI/92f28563-c06c-4ff2-9b62-7661d77a28ce/scratchpad/old/ and /private/tmp/claude-501/-Users-x-Projects-AGK-TUI/92f28563-c06c-4ff2-9b62-7661d77a28ce/scratchpad/new/.

## Step 4a note (STEP4-SPEC §3)

- Tab while typing still gives the list the focus at every width >= 36. Under the list focus the pane is no longer resized: it keeps the typing size when a list fits beside it, else it is drawn cropped with a `›` marker. A zoom then Tab sends no second SIGWINCH.
- An agent typed into keeps a 60-column pane. When no list (usual, 35 percent, 16 columns) leaves it that, the list hides while the pane owns the keys, and a 2-column rail stays on the left: a click there focuses the list (as on empty list space) and the wheel moves the selection by 3 (as over the list). Tab, Ctrl-g, a header click and double Tab are unchanged.
