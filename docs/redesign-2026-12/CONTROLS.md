# Control registry: AGK TUI redesign 2026-12

Every control that exists on `feat/redesign-2` today has one row here. Each row gives:

- **Today:** what the control does now, and where the code is.
- **After step 1:** where it lives after step 1 (new frame and palettes).
- **After step 2:** where it lives after step 2 (palette hub, launcher, Library, Settings overlay, Archive).
- **Test:** the test that proves it works.

Nothing is dropped. A control the proposal removes is shown with its replacement or alias.

## How to read the Test column

- *Italic* names are tests that already exist and must keep passing.
- A name followed by **(rw)** is an existing test that gets rewritten for the new chrome. It keeps the same purpose.
- A name in **bold** is a new test.
- Test IDs such as G1, K1 or P2 are defined in `STEP1-SPEC.md` §11.
- **Step 2** in the Test column means the step-2 test plan covers it: the control is clicked through on an installed build.

Code locations are in `apps/agk-tui/src`: input.rs (`handle_key_for_layout`, `handle_overlay_key`, `handle_paste`), main.rs (event loop, the Terminal branch, mouse) and model.rs.

## A. Keyboard: global and navigation (LIST)

| # | Control | Today | After step 1 | After step 2 | Test |
|---|---|---|---|---|---|
| 1 | Ctrl-r | Reload AGK. Works everywhere, including inside overlays (input.rs l.164). | Unchanged. Shown in the key sheet and the palette ("Reload AGK", `ctrl-r`). | Unchanged | *control_r_requests_a_full_agk_process_reload*, *control_r_can_reload_from_an_open_control_overlay* |
| 2 | Ctrl-p | Opens the command palette | Unchanged. The palette is regrouped, its hints come from the keymap, and it gains session actions and themes (spec §7). | The palette becomes the hub: it searches sessions, projects, library and settings. | *palette_filters_and_executes_without_leaking_shortcuts* (rw), K1 |
| 3 | q, then Enter / q / y / Y | ConfirmQuit; a second key quits. Any other key stays. | Unchanged. Hint `q q`. | Unchanged | *quitting_needs_a_second_key_so_stray_typing_cannot_drop_agk* |
| 4 | 1-5 on the Sessions list (not compact) | Open the NewName dialog directly for Hermes, Codex, Claude, OpenCode, OpenRouter (input.rs l.205-219) | **Removed** (the measured trap). The replacement is `n`, then a letter (`h x c o r`) or a digit 1-5 inside the picker. | `n` opens the launcher; letters `h x c o r t u` pick an agent. | **K2** `digits_switch_views_and_never_create_sessions`; replaces *direct_session_shortcuts_open_the_correct_name_dialog* and *new_session_provider_numbers_match_the_session_shortcuts* |
| 5 | 1 | Sessions | Sessions | Sessions | *every_advertised_view_shortcut_opens_its_view* (rw), K2 |
| 6 | 2 | Projects | Projects | Projects | same |
| 7 | 3 | Agents | Library, at the last section used (Agents by default) | Library | same |
| 8 | 4 / 5 / 6 / 7 | OS / MCP / Skills / Rules | Hidden aliases: Library at that section. Listed in the key sheet. | Same aliases | same |
| 9 | 8 | Settings | Hidden alias for Settings (`,` is the documented key) | Opens the Settings overlay | same |
| 10 | s | Settings › System | Settings › System, where the host metrics now live | Settings overlay at Health | *every_advertised_view_shortcut_opens_its_view* (rw), P2 |
| 11 | , | Settings | Settings. No longer a tab; the header shows "Settings" in accent. | Settings overlay | same, A1/6 in `redesign_screens_render` |
| 12 | ? | Settings › Help | KeySheet overlay generated from the keymap. Settings › Help shows the same generated text. | Key sheet | *help_documents_all_interaction_layers* (rw), K1 |
| 13 | / | Search overlay: live filter, Enter keeps, Esc restores | Same keys. Drawn inline as the first list row in Sessions, Projects and every Library section; a click maps to the rows under it. Settings has no list, so `/` does nothing there. | Same | *overlay_captures_q_and_search_escape_restores_original_filter*, *search_is_case_insensitive_and_requires_all_terms*, *library_lists_draw_the_inline_filter_row*, *a_library_click_with_a_filter_lands_on_the_row_drawn* |
| 14 | r outside Sessions | Refresh | Status line "r sets a session title · F5 rescans" (r means title everywhere) | Same | **K5** |
| 15 | F5 | Refresh | Refresh, the only rescan key. Palette "Rescan". | Same | **K5** |
| 16 | Tab / Shift-Tab (Projects, Library, Settings) | Switch focus between list and detail | Projects and Settings: unchanged. Library: next / previous section. Library detail is reached with PgUp/PgDn/Home or a click. | Same | *tab_toggles_list_with_detail* (rw of *tab_skips_navigation_and_toggles_list_with_detail*), **L1** |
| 17 | ← / → | Previous / next view, wrapping through 8 views | Previous / next of the 3 views. In Settings detail: change the value. In the Settings list: leave Settings to the neighbouring view. | Same; in overlays, change the value | *sessions_enter_and_horizontal_arrows_are_direct* (rw), *content_arrows_never_require_a_top_menu_focus_step* (rw) |
| 18 | h / l with Nav focus | Previous / next view | Nav focus is removed. ←/→ and clicking a view name cover it. | Same | same as #17 |
| 19 | ↑↓ / j k on the list | Move the selection | Unchanged; the selection is now tracked by session id | Same | **S1** `selection_follows_session_id_when_a_session_is_created`, *selected_session_survives_other_views_and_filters_do_not_leak* |
| 20 | Esc | Leave conversations › revert the Appearance preview › collapse › clear the filter › focus the list | Same chain. Also: Esc in the Settings list closes Settings and returns to the previous view (reverting the preview). | Close overlay › clear filter › leave archive or conversations; never quits | *navigation_and_theme_preview_have_cancel_commit_contracts* (rw), **`settings_esc_reverts_a_preview_then_closes`** |
| 21 | Enter (generic) | Settings list › detail; Settings detail › activate; Projects, MCP, Skills, Rules › focus detail | Unchanged | Same, inside the Settings overlay and Library | *settings_enter_requests_setup_for_the_selected_provider*, K1 |

## B. Keyboard: Sessions (LIST)

| # | Control | Today | After step 1 | After step 2 | Test |
|---|---|---|---|---|---|
| 22 | Enter on a live row | Enter Terminal mode (typing) | Unchanged. Same geometry; the TYPING chip appears. | Same | *session_shortcuts_toggle_preview_and_enter_terminal*, G1 |
| 23 | Enter on a row with `native_session` | Resume (`agk new hermes … --native-session` / `agk restart`) | Unchanged. The pane line reads "ended HH:MM · ⏎ resumes", and the row adds "· ⏎ resumes", only when `RuntimeRecord::resumable()` (not live and has `native_session`), the same rule Enter uses. A managed session without `native_session` reads "ended HH:MM". | Same; also from the Archive | *os_enter_lists_conversations_then_supports_new_open_and_delete*, `redesign_screens_render` (screen 1, interrupted row), *enter_resumes_only_what_the_row_and_pane_promise*, *the_pane_line_promises_resume_only_when_enter_resumes* |
| 24 | Enter on AGK's own session or a non-live session | Refused with a status message | Unchanged. The pane line reads "this session runs AGK itself, not mirrored". The status for a non-live session is corrected to "press Enter to resume" or "archive with x" instead of "press R". | Same | **`agk_host_session_is_never_mirrored_or_entered`** (new, in main.rs) |
| 25 | Single Tab | List to pane, entering Terminal mode | Unchanged | Same | *session_preview_focus_requests_immediate_provider_input* |
| 26 | Double Tab (320 ms) | Expand the pane full width | **Removed.** Replaced by `z` (hide the list while typing, saved) and by Settings › Sessions "While typing". | `z` and the Settings overlay row | **K4**; replaces *only_two_rapid_consecutive_tabs_form_a_double_tab* |
| 27 | Tab while expanded | Collapse | `z` again | Same | **K4** |
| 28 | n | NewKind picker. From Projects it uses the project as origin. | Unchanged (two-step flow). The picker is a rounded List; letters `h x c o r t u` are added and digits 1-7 kept. | One-step launcher with agent, folder, name and optional prompt | *new_session_flow_returns_a_validated_side_effect*, *a_session_opened_from_a_project_starts_inside_it*, O1 |
| 29 | Picker digits 1-7, ↑↓, Enter, Esc; compact without digits | Pick a kind and go to NewName | Unchanged, plus letters | Launcher agent list | *the_type_picker_keeps_the_selected_type_visible_in_short_terminals*, *compact_provider_picker_uses_arrows_without_numbered_providers* (rw), *compact_layout_reserves_numbers_for_the_main_menu*, **`launcher_digits_and_letters_pick_the_same_kinds`** |
| 30 | NewName: [a-z0-9-] 3-80, suggested name, Enter creates, an invalid name keeps the dialog, the dialog reopens when creation fails | | Unchanged (restyled) | Launcher Name field | *invalid_new_session_name_keeps_the_dialog_open_with_feedback*, *new_session_flow_returns_a_validated_side_effect* |
| 31 | Launch targets in order: Hermes, Codex, Claude, OpenCode, OpenRouter, Terminal, Unlock Agent (profile unlock-agent) | `SessionKind::ALL` | Unchanged; picker screen test asserts the order | Same in the launcher | `redesign_screens_render` (screen 3), **`launcher_digits_and_letters_pick_the_same_kinds`** (rw of *new_session_provider_numbers_match_the_session_shortcuts*, picker-only) |
| 32 | x | ConfirmClose. Refused for synced history and for AGK's own session. Enter / y closes and archives; any other key keeps the session. | Unchanged. Also in the palette ("Close and archive…", `x`). | Same; also archives an interrupted session | *close_asks_first_and_rename_still_uses_a_validated_dialog*, *live_sessions_started_outside_agk_can_be_closed_but_synced_history_cannot* |
| 33 | r | Manual title, managed rows only: up to 60 characters, unchanged text saved as manual, empty clears | Unchanged. Also in the palette ("Set title…", `r`). | Same | *r_sets_a_free_text_title_and_a_asks_for_an_auto_title*, *accepting_an_unchanged_title_saves_it_as_manual* |
| 34 | a | Auto-title with the local model | Unchanged. The row reads "titling" until the next snapshot. Also in the palette. | Same | *r_sets_a_free_text_title_and_a_asks_for_an_auto_title* |
| 35 | R | Rename the RMUX id (must be valid and different) | Unchanged. The id now shows in the pane header. Also in the palette. | Same | *close_asks_first_and_rename_still_uses_a_validated_dialog* |
| 36 | v | Toggle the split preview, persisted | Unchanged | Same; also a Settings overlay row | *session_shortcuts_toggle_preview_and_enter_terminal*, *hidden_split_still_allows_focused_live_preview* (rw) |
| 37 | ↑↓ / j k on the preview (detail focus) | Scroll the preview by 1 | Unchanged | Same | *preview_scrollback_is_tail_relative_and_resets_on_selection_change* |
| 38 | PgUp / PgDn, Home, End, g / G on the preview | Scroll by a page, go to the oldest line, go back to live | Unchanged. The pane header reads "history -N". | Same | *history_preview_clamps_and_renders_from_the_live_tail* |
| 39 | Fixed list order (newest created first) / by activity | Settings › Sessions ↑↓ or h/l | Settings › Sessions has a row cursor: ↑↓ move to "List order", then ←→, h/l, ⏎ or space change it. Also in the palette ("List order"). | Settings overlay "List order" row and the palette | *fixed_order_keeps_places_when_a_session_moves*, *activity_order_lifts_the_session_that_moved*, *toggling_resorts_immediately_and_keeps_the_selected_session*, *settings_sessions_arrows_persist_the_list_order* |
| 40 | Selection kept across refreshes | Kept by name key | Kept by session id, falling back to the name key | Same | **S1** |

## C. Keyboard: Agents, OS and Projects

| # | Control | Today | After step 1 | After step 2 | Test |
|---|---|---|---|---|---|
| 41 | Enter in the Agents or OS registry | Enter the conversation list | Unchanged, inside Library | Same | *os_enter_lists_conversations_then_supports_new_open_and_delete*, **L1** |
| 42 | Enter on a conversation | Open or resume it (live goes to typing, otherwise resume) | Unchanged | Same | same |
| 43 | n in conversations | NewAgentConversation: at least 3 characters, at most 40, `prefix-value` | Unchanged | Same, or the launcher | same |
| 44 | x in conversations | Close the conversation runtime; synced history and AGK's own session are refused | Unchanged | Same | same |
| 45 | Esc in conversations | Back to the registry | Unchanged | Same | same |
| 46 | Tab inside a conversation list | Focus the detail | Next Library section. This leaves the conversation list (intended). | Same | **L1** |
| 47 | n in Projects | New session in that folder | Unchanged. Hint "n new here". | The launcher with the folder prefilled | *a_session_opened_from_a_project_starts_inside_it* |
| 48 | Enter in Projects | Focus the detail | Unchanged | Go to the folder's live session | *every_view_renders_at_every_density* (rw) |
| 49 | Detail scrolling in MCP, Skills, Rules (↑↓ / PgUp / PgDn / Home with detail focus) | Scroll `detail_scroll` | Unchanged with detail focus. PgUp/PgDn/Home also scroll it from list focus in Library. | Same | **L1**, *composio_mcp_detail_lists_redacted_connected_toolkits* (rw) |

## D. Keyboard: Settings

| # | Control | Today | After step 1 | After step 2 | Test |
|---|---|---|---|---|---|
| 50 | Appearance ↑↓ / h l | Live theme preview across all 16 themes | Live preview across Auto, Dark, Light and Custom, plus the saved older theme as a fifth row | Theme row ←→ in the Settings overlay | *settings_theme_is_live_then_cancelled_or_committed* (rw), `redesign_screens_render` (screen 6), *settings_uses_left_navigation_and_live_theme_content* (rw) |
| 51 | The 12 older themes (Classic, Hermes, Claude and Codex Dark/Light, Pure Black/White, Midnight, Graphite, Terminal Amber/Green) | Picker rows | Palette "Theme: <name>" entries; still loaded from tui.conf; the saved one is a fifth picker row | Palette and tui.conf | **T2** `every_legacy_theme_name_still_loads`, *theme_navigation_wraps_and_slugs_are_stable_and_unique* (rw) |
| 52 | Appearance Enter / Space | Commit and persist the theme | Unchanged | Enter in the overlay | *settings_theme_is_live_then_cancelled_or_committed* |
| 53 | Appearance Esc, or leaving Settings | Revert the preview | Unchanged | Esc reverts and closes | same |
| 54 | c (customize) | Copy the theme into Custom and open the editor. Refused for Auto without a colour report. | c or C | Same on the Theme row | *appearance_can_customize_the_theme_on_screen_and_cycle_color_depth*, **K6** |
| 55 | e (edit custom) | Open the editor while Custom is active | e or E | Same | same, **K6** |
| 56 | d (colour depth) | Cycle the colour mode and persist it | d or D; also the palette "Colour depth" | "Colour depth" row in the overlay | same, **K6** |
| 57 | CustomTheme editor: ↑↓ validate and move, hex typing (fresh flag), Backspace, Enter save, Esc restore, paste | | Unchanged; the swatches are now downgraded to the active depth | Same | *custom_theme_editor_live_previews_and_persists_rgb_colors*, *bracketed_paste_populates_active_overlays_without_control_characters* |
| 58 | Providers ↑↓ / h l, Enter / Space install | `agk-terminal provider install <id>` | Unchanged; the list is a full-row List (fixes the indent bug) | Agents group in the Settings overlay (all seven targets); Enter sets up | *settings_reports_provider_readiness_and_install_action_hint* (rw), *settings_enter_requests_setup_for_the_selected_provider* |
| 59 | Sessions › Live preview Enter / Space | Toggle the split preview | Unchanged on the "Live preview" row; adds a "While typing: Keep / Hide the list" row (spec §6). ↑↓ move between Live preview, List order and While typing; Enter, Space and ←→ toggle the focused row; `z` still toggles While typing from anywhere in the section. | Overlay rows | *session_shortcuts_toggle_preview_and_enter_terminal*, **K4**, *settings_sessions_and_runtime_explain_the_kept_preferences*, *settings_sessions_arrows_persist_the_list_order*, *settings_sessions_while_typing_row_toggles_with_enter_or_space* |
| 60 | Runtime ↑↓ / h l: cadence 250/500/1000/2000, persisted | Drives the registry refresh | **Removed as a control** (proposal: implementation detail). `refresh_ms` is still parsed and written back, and ignored. The registry refreshes every 1 s. The section shows one explanatory line. | Section removed; the key is still accepted | **P1** `refresh_ms_is_accepted_ignored_and_preserved`, **`settings_runtime_no_longer_changes_the_cadence`**; replaces *settings_runtime_vertical_arrows_persist_refresh_cadence* |
| 61 | Runtime / System Enter | Refresh | Unchanged (same as F5) | F5 | **K5** |
| 62 | System: host, registries, model usage, profiles, health; scroll | Read with the footer worker always on | Same content, in sentence case. The worker runs only while Settings is open. | The Health group in the overlay | *system_view_reports_exact_usage_by_model_and_provider* (rw), **P2** |
| 63 | Help: scrollable reference | Hand-written text | Generated from the keymap | `?` key sheet | *help_documents_all_interaction_layers* (rw), **K1** |
| 64 | About | Text page | Unchanged | One line under Health | `every_view_renders_at_every_density` (rw) |
| 65 | Settings left list ↑↓ | Choose a section | Unchanged | Rows of the overlay | *settings_uses_left_navigation_and_live_theme_content* (rw) |

## E. Palette items (today's 14)

| # | Item today (hint) | After step 1 (hint from keymap) | After step 2 | Test |
|---|---|---|---|---|
| 66 | Open Sessions (1) | Sessions (1) | Go to: Sessions | *palette_filters_and_executes_without_leaking_shortcuts* (rw), K1 |
| 67 | Open Projects & Missions (2) | Projects (2) | Go to: Projects | same |
| 68 | Open Agents (3) | Library: Agents | Library section search | same |
| 69 | Open Agentik OS (4) | Library: OS | same | same |
| 70 | Open MCP servers (5) | Library: MCP | same | same |
| 71 | Open Skills (6) | Library: Skills | same | same |
| 72 | Open Rules (7) | Library: Rules | same | same |
| 73 | Open Settings (8) | Settings (,) | Settings | same |
| 74 | Open System Settings (s) | Health (s) | Settings › Health | same |
| 75 | Open Help (?) | Keys (?) | Key sheet | same |
| 76 | New session (n), without project origin | New session… (n), with the project origin when opened from Projects | Launcher | same |
| 77 | Toggle live preview (v) | Toggle preview (v) | same | same |
| 78 | Refresh registries ("r", wrong hint) | Rescan (F5) | same | same, `redesign_screens_render` (screen 4: no "r" next to the rescan item) |
| 79 | Detach AGK (q), quits without confirmation | Quit AGK (q q), through ConfirmQuit | same | **`palette_quit_asks_like_q`** (new, in input.rs) |
| 80 | *(new homes)* Set title, Auto-title, Rename id, Close and archive, Hide list (z), List order, Theme: X ×18, Colour depth, Reload | Added; each calls the existing function | Part of the hub | **`palette_session_actions_call_the_same_paths_as_keys`** (new, in input.rs) |

## F. Paste and typing

| # | Control | Today | After step 1 | After step 2 | Test |
|---|---|---|---|---|---|
| 81 | Paste into Search, Palette, name, title and hex fields | Filtered per field | Unchanged | Same (launcher fields) | *bracketed_paste_populates_active_overlays_without_control_characters* |
| 82 | Atomic bracketed paste and file drop while typing (load-buffer and `paste-buffer -p`; fallback with explicit markers in 16 KB chunks) | | Unchanged | Same | *long_pastes_are_chunked_without_losing_text*, *one_character_can_exceed_a_tiny_test_chunk*, *empty_paste_has_no_body_chunks* |
| 83 | Paste-burst coalescing (3 or more keys within 8 ms) | `burst::coalesce` | Unchanged | Same | all burst.rs tests (*a_dropped_file_path_becomes_one_paste* …) |
| 84 | Batching of typed characters (one RPC per batch) | `typed` / `send_typed` | Unchanged | Same | *terminal_key_mapping_forwards_navigation_function_and_modifiers* |
| 85 | Shift-Enter / Alt-Enter newline | Backslash + Enter in a shell, C-j otherwise | Unchanged | Same | *terminal_key_mapping_forwards_navigation_function_and_modifiers* |
| 86 | Key token mapping (C-w, M-b, BTab, C-Space and the others) | `rmux_key_token` | Unchanged | Same | *terminal_key_mapping_forwards_navigation_function_and_modifiers*, *kitty_protocol_control_space_and_malformed_snapshots_are_handled*, *media_and_lock_keys_are_ignored_safely* |
| 87 | Any other key while typing | Forwarded | Forwarded, **now including Tab** | Same | **K3** `tab_in_typing_reaches_the_agent` |
| 88 | Ctrl-r while typing | Forwarded to the provider | Unchanged | Same | *terminal_escape_keys_do_not_capture_provider_control_r* |

## G. Terminal mode (TYPING)

| # | Control | Today | After step 1 | After step 2 | Test |
|---|---|---|---|---|---|
| 89 | Ctrl-g | Back to the Sessions list; expanded off, preview live | Unchanged; the chip goes back to LIST | Same | *top_menu_survives_full_session_and_control_return* (rw), **K3** |
| 90 | Tab / double Tab while typing | Toggle the sidebar focus, or expand on a double Tab | **Replaced:** Tab is forwarded (#87). The list is hidden with `z` (#26). Sidebar actions are available after Ctrl-g. | Same | **K3**, **K4**; replaces *terminal_single_tab_only_alternates_panels_and_double_tab_expands* |
| 91 | Scroll keys while typing (PgUp/PgDn, Home/End, Alt/Shift-↑↓), unless a full-screen program owns the screen | Scroll the local mirror | Unchanged | Same | *terminal_history_keys_move_the_local_mirror_not_the_provider*, *terminal_workspace_history_uses_the_same_tail_relative_scroll* |
| 92 | Sidebar keys n, x, r, q, Ctrl-r | Switch to Control mode and dispatch the key | After Ctrl-g, the same keys in LIST. Every action is also in the palette. | Same | *terminal_sidebar_routes_session_actions_out_of_provider_input* (rw: Ctrl-g, then the key) |
| 93 | Sidebar ← / → | Change view and leave Terminal mode | Ctrl-g, then ←/→, or click a view name while typing (leaves typing and switches) | Same | *terminal_sidebar_arrows_move_the_global_top_menu_without_a_middle_step* (rw), **G2** |
| 94 | Sidebar ↑↓ / j k, Enter | Move the selection, then focus the pane | Click a row while typing (switches session, stays in typing); or Ctrl-g, ↑↓, Enter | Same | *terminal_sidebar_selects_a_session_then_returns_to_direct_input* (rw), **G2** |
| 95 | `a` and `R` from the sidebar | Not reachable (a bug) | After Ctrl-g, and in the palette | Same | **`palette_session_actions_call_the_same_paths_as_keys`** |
| 96 | Window resize | Invalidate the layout. The PTY is resized only in Terminal mode. | Unchanged. The size comes from `frame_layout`. | Same; Settings policy "Only while I type / Never" | *preview_refreshes_only_when_the_pane_is_rendered*, **G1** |

## H. Mouse

| # | Control | Today | After step 1 | After step 2 | Test |
|---|---|---|---|---|---|
| 97 | Left click on a panel | Focus that panel | Unchanged for detail panes | Same | *clicking_the_session_pane_activates_input_without_a_nav_focus_stop* |
| 98 | Click on the Sessions preview | Enter typing | Unchanged | Same | same |
| 99 | Click on a list row | Focus only (the row is not selected) | **Selects the row.** A second click on it opens it (types). | Same | **G2** `click_maps_rows_and_view_names` |
| 100 | Click on a top-menu label | Nothing | **Switches view** (from typing it leaves typing first). In compact, a tap on the header returns to the list. | Same | **G2** |
| 101 | Click on an overlay row | Nothing | Selects the row; a second click activates it | Same (launcher, palette, settings) | **O1** |
| 102 | Wheel | List ±3, preview ±3, detail ±3 | Unchanged | Same | *the_wheel_belongs_to_a_full_screen_program_and_to_history_otherwise* |
| 103 | Wheel over a full-screen program | Forwarded (SGR or legacy report, or Up/Down ×3) | Unchanged | Same | same |
| 104 | Drag in the pane, release copies (native or OSC 52) | | Unchanged | Same | *dragging_in_the_pane_selects_then_copies_on_release*, all selection.rs tests, *copied_text_has_no_padding_after_double_width_glyphs* |
| 105 | Double-click copies a word, path or URL | | Unchanged | Same | *a_plain_click_still_focuses_and_a_double_click_copies_the_word*, *double_click_selects_paths_and_urls_but_not_blank_cells* |
| 106 | Mouse in Terminal mode: list click or wheel, pane click or wheel | Routed through `terminal_focus_at` | Routed through `frame_layout`. A row click switches session while typing (#94). The wheel over the list is ignored while typing: it neither ends typing nor moves the session the keys go to (the sidebar focus it used to move is gone). | Same | **G2**, *clicking_the_session_pane_activates_input_without_a_nav_focus_stop* |

## I. Background behaviours and display

| # | Behaviour | Today | After step 1 | After step 2 | Test |
|---|---|---|---|---|---|
| 107 | Stream Deck open request (`open-request-<tty>`, fresher than 20 s) | Select and open | Unchanged | Same | *open_request_accepts_a_fresh_session_name_and_drops_bad_ones* |
| 108 | Window title "AGK · <session>" | | Unchanged | Same | *current_session_resolution_uses_the_stable_rmux_pane_identity* (indirect); manual rmux check |
| 109 | Pending creation opens the new session once it is live; timeout after 8 s | | Unchanged. The row reads "starting". | Same | *pending_creation_waits_for_a_live_runtime_then_selects_it_for_direct_open*, *pending_creation_reports_a_provider_that_exits_during_startup* |
| 110 | Transient status (cleared after 4 s) | Footer "AGK · status" | Right side of the hint line | Same | *transient_status_is_visible_in_the_hint_line* (rw of *transient_status_is_visible_in_the_one_line_footer*) |
| 111 | Relay of RMUX buffers to the clipboard | | Unchanged | Same | *provider_copy_detection_ignores_agk_paste_buffers* |
| 112 | Footer metrics RAM / CPU / DISK / TKN, "● n LIVE" | Always visible; worker always running | **Moved:** host metrics go to Settings › System (worker paused elsewhere), tokens to the pane header (only when above 0), live counts to the header ("● 4 working") | Health group in the overlay | **P2**, `redesign_screens_render` (A1, screen 1 header), *footer_is_one_clean_line_with_context_metrics_and_live_count* (rw to hint line) |
| 113 | Footer context "session · project · branch" | Footer | Pane header: name, then `rmux id · branch`. The branch comes from the project registry when it knows one, else from the `.git/HEAD` of the repository containing the session's cwd, read in the background refresh. | Same | `redesign_screens_render` (screen 1 pane header), *narrow_footer_never_renders_empty_context_separators* (rw), *the_pane_header_falls_back_to_the_branch_of_the_working_directory*, *session_branches_are_read_from_the_repository_containing_the_cwd* |
| 114 | Session row lines 3 and 4 (cwd, model / TKN) | List rows | cwd is still searchable with `/` and shown at the end of the pane header when it fits whole (never cut); model and tokens in the pane header, only above 0 | Optional one-line rows (Settings) | `redesign_screens_render` (two lines per row), **`pane_header_shows_tokens_only_above_zero_and_the_cwd`** |
| 115 | Live / offline glyph ●/○ | | State glyphs ● ○ ⊘ ✕ ◌ (◆ reserved for waiting) | ◆ written by provider hooks (step 3) | `redesign_screens_render` (screen 1 glyph cells), **T3** |
| 116 | Offline and AGK CONTROL panels | Explanation panels | One muted line in the pane | Same | *offline_preview_shows_one_muted_line* (rw of *offline_preview_shows_the_underlying_pane_error*), *compact_offline_preview_keeps_the_board_but_removes_instruction_noise* (rw) |
| 117 | Captured fallback rendered as a live preview | | Unchanged | Same | *captured_fallback_renders_as_a_live_preview* |
| 118 | Refusal to close or mirror AGK's own host session (also re-checked in the CloseSession handler) | | Unchanged | Same | *live_sessions_started_outside_agk_can_be_closed_but_synced_history_cannot*, **`agk_host_session_is_never_mirrored_or_entered`** |
| 119 | Auto theme follows the terminal background | `from_terminal` palette | Maps to Agentik Dark or Light; no report gives ANSI-native | Same | **T1**, *auto_theme_follows_dark_and_light_terminals_without_painting* (rw), *auto_theme_without_terminal_colors_uses_only_the_native_ansi_palette* (rw) |
| 120 | Painting themes (Pure Black, Pure White, Custom; mismatch painting) | | Unchanged | Same | *pure_and_custom_themes_can_paint_the_full_terminal_canvas*, *mismatched_light_and_dark_themes_paint_their_own_canvas* |
| 121 | Colour depth: auto detection and downgrade | | Unchanged; at 16 colours the selection and the chip use reverse video | Same | *limited_terminals_never_receive_truecolor_escapes*, *color_depth_follows_the_terminal_instead_of_assuming_truecolor*, **T3** |
| 122 | Compact layout (under 72 columns or under 18 rows) | One column; nav scrolls with ‹ › markers | One column; header "Sessions ›" with counts; the pane full-screen while typing | Same | *responsive_breakpoints_are_deterministic*, `redesign_screens_render` (screen 7), *compact_navigation_is_one_line_and_keeps_every_selected_label_complete* (rw) |
| 123 | Draw only when dirty; refresh in `spawn_blocking`; preview fingerprint | | Unchanged | Same | **P3**, *preview_refreshes_only_when_the_pane_is_rendered* |
| 124 | Pane identity, reconnect and back-off | | Unchanged | Same | *pane_identity_is_rechecked_and_failures_back_off_then_reconnect*, *a_pane_id_change_replaces_a_handle_cached_before_any_id_was_known*, *a_session_restarted_under_the_same_name_gets_a_fresh_pane_handle*, *offline_is_not_sticky_when_the_cli_or_registry_can_see_the_pane*, *a_confirmed_pane_stays_previewable_until_the_next_listing*, *unresolved_snapshots_are_not_treated_as_a_live_preview*, *primary_pane_listing_parses_a_detached_never_attached_pane*, *preview_errors_are_remembered_once_until_the_message_changes*, *oversized_live_snapshot_keeps_the_tail_and_cursor* |

## J. tui.conf keys

| Key | Today | After step 1 | After step 2 | Test |
|---|---|---|---|---|
| theme (16 slugs, plus aliases terminal, system, default, gold, ares, ocean, nord, mono, matrix) | Loaded | Loaded unchanged. Adds `agentik-dark` / `dark` / `agentik` and `agentik-light` / `light`. | Same | **T2**, *preferences_round_trip_through_the_real_file_format* |
| colors (auto, truecolor/24bit/rgb, 256/ansi256, 16/ansi/ansi16) | Loaded | Unchanged | Same | *custom_colors_can_be_seeded_from_any_rgb_theme_and_color_mode_round_trips* |
| split_preview | Loaded | Unchanged | Same | *preferences_round_trip_through_the_real_file_format* |
| session_order (created, activity) | Loaded | Unchanged | Same | same |
| refresh_ms | Loaded; drives the refresh cadence | Loaded, written back unchanged, ignored | Same | **P1**, **`a_legacy_preference_file_loads_without_the_new_keys`** |
| custom_background … custom_info (10 keys) | Loaded | Unchanged | Same | *custom_colors_accept_hex_and_round_trip_with_the_selected_theme*, *malformed_custom_colors_are_ignored_field_by_field* |
| unknown keys, corrupt values | Ignored field by field | Unchanged | Same | *corrupt_and_unknown_values_fall_back_without_losing_valid_values* |
| atomic save (0600, fsync, rename) | | Unchanged | Same | *save_atomically_replaces_existing_file_without_temporary_debris* |
| hide_list_while_typing | n/a | **New**, default false | Same | **K4**, *preferences_round_trip_through_the_real_file_format* (extended) |
| host_label | n/a | **New**, optional | Same | *preferences_round_trip_through_the_real_file_format* (extended) |

## Count check

- Rows 1-124 cover every control and display behaviour listed in the three code maps.
- Table J covers every tui.conf key.
- Removed with a replacement or alias:
  - #4 digit-create, replaced by `n` plus letters or digits in the picker;
  - #14 r-refresh, replaced by F5;
  - #18 Nav h/l, replaced by ←→ and clicks;
  - #26 and #27 double-Tab, replaced by `z`;
  - #60 the cadence control, replaced by a fixed 1 s refresh with the tui.conf key accepted;
  - #79 quit without confirmation, now quit after confirmation;
  - #90 Tab-to-sidebar, replaced by Ctrl-g, row clicks and the palette.
- Changed meaning:
  - #7 `3` now opens Library;
  - #87 Tab is now forwarded while typing.
- Every other control keeps its key and behaviour.
