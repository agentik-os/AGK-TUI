# Step 4 spec: identity, responsive provider panes, sources

Step 4 makes every session say what runs in it and where it lives, keeps provider TUIs usable at every terminal width, and stops one AGK window from leaving a session tiny for every other viewer. Step 4a covers the merged research plan P0, P1, P2, P3, P7 and the docs for them (P8). Step 4b (§6) covers P4 (Hermes CLI sessions), P5 (T3 threads, read-only), P6 (Pi) and Health's per-source counters; the Providers view is still to come (§5).

Line numbers are not given: the code moves. Names are: `apps/agk-tui/src/identity.rs` (new), `lease.rs` (new), `data_sources.rs` (new in 4b, the `data::sources` module), `layout.rs`, `data.rs`, `model.rs`, `ui.rs`, `main.rs`, `input.rs`, `snapshot_cache.rs`; `scripts/agk_control.py`; `rmux/rmux.conf`.

## 0. Rules for this step

1. **Shape carries identity, not colour.** The provider tag is an uppercase ASCII label in a fixed six-column slot, in the muted text role. It never uses the accent (reserved for focus and typing) or any per-provider hue, so it reads the same in Agentik Dark, Agentik Light, 16 colours and monochrome.
2. **Preview never resizes.** Only the client whose pane owns the keys resizes a session. Under the list focus, and in a preview beside the list, the pane is drawn cropped and says so (§3.2, §3.3).
3. **AGK never leaves a session under the floor for other viewers.** A session it shrank goes back to its own size and automatic sizing when typing ends (§3.4).
4. **Nothing new on the input path.** Every rmux spawn for sizing runs on one worker thread (`lease::SizeWorker`). A forwarded key only clears a remembered size (§3.4). New reads stay in the background refresh with change detection (the Hermes store cache keyed by file stamp, failures included).
5. **Privacy.** No message text is ever read or printed for identity: the kind comes from the registry or the pane command, never from what a session prints. No URL, host or environment id is stored in the snapshot cache or shown in a status line (binding on 4b's T3 rows).
6. **User preferences are never changed.** The repo `rmux.conf` gains `set-titles`; the owner's own rmux.conf, Terminal.app profile and popup bindings are left alone. CONTROLS.md #108 documents the Terminal.app setting.

## 1. Hermes store robustness (P0)

- `load_synced_gateway_conversations` reads each Hermes `state.db` (main and every profile) on its own. A store that cannot be read is one warning, `Hermes messaging conversations (<profile>): <error>`, and the loop continues: one broken profile no longer drops every synced row.
- `read_gateway_rows` uses `optional_table_columns`: a database without a `sessions` table (a profile that never chatted) is empty, not an error.
- The per-store cache holds `Result<rows, error>` with the file stamp, so a broken database is reopened only when it changes, not on every refresh.
- Test: `bad_profile_store_isolated` (CONTROLS #171).

## 2. One identity model (P1, P2)

### 2.1 Model

- `data::Source` on `RuntimeRecord` (`#[serde(default)]`): `Agk` (default), `External` (a live RMUX session with no registry row), `HermesChat(channel)` (a synced gateway conversation, channel lowercase). 4b adds `HermesCli`, `T3` and `Pi` (§6). `Source::word()` gives `None`, `external`, `via <channel>`, `cli` (Hermes CLI and Pi) or `via T3`.
- `identity::ProviderFamily` from `(kind, hermes_profile)`: Claude, Codex, Hermes, Unlock (`unlock-agent` profile), OpenCode, OpenRouter, Pi, Shell (`shell`, `terminal`, `unmanaged`, empty), Agent (`agent`, `workflow`, `monitor`, and a probable agent found running), Other(command).
  - `tag()`: `CLAUDE CODEX HERMES UNLOCK OPENCD ROUTER PI SHELL AGENT`; Other is its command, uppercase alphanumerics, at most six (`NODE`, `VIM`).
  - `label()`: `Claude`, `Unlock Agent`, `Terminal`, …
  - `pane_kind()`: `PaneKind::Agent` for every provider family and Agent, `PaneKind::Shell` for Shell and Other. The same classifier feeds the tag and the pane floor, so they never disagree.
- Status is always a plain state word. Synced gateway rows have `status = "synced"` (row_state: Idle, `synced`) and carry the channel in their source. The Library agent status keeps `telegram · synced`, since it has no source column.
- `snapshot_cache::VERSION` is 2: a step-3 cache (with `discord · synced` statuses and no source) is discarded at start (#174).

### 2.2 Surfaces

| Surface | Step 4a |
|---|---|
| Row line 2 | `   {TAG:<6}  {source · }{project} · {state}{ · ⏎ resumes}{ · local, no cloud}`. The tag is its own span (muted, faint when the row is dimmed while typing). `abbreviate_end` cuts the facts from the end, so the tag and source are never lost. (#156, #157) |
| One-line rows | ` {glyph} {TAG:<6} {name}  {source · project · state}  {age}`; the tag is drawn on a row that needs you too. (#158) |
| Pane header | name, then the tag (priority 0, muted), the source (priority 1, faint), the RMUX name of a titled session (priority 2), the branch, model and folder as before. (#159) |
| Archive | row facts `{TAG:<6}  {source · }{project} · ⏎ resumes`; detail `Provider` and `Source` (`AGK` when none) instead of `Kind`. (#160) |
| Palette | Sessions hint `{TAG}[ source] · {state}   {age}`; the palette and the `/` filter also match the tag, label and source (`unlock`, `discord`, `external`, `shell`). (#161) |
| Typing hint | `keys go to Claude` (the label of the session typed into). |
| Window title | `AGK · {TAG}[ {source}] · {display name}`, `AGK` with nothing selected (`identity::window_title`). (#162) |

The no-shouting check of the screen tests (A5) allows the provider tags as small labels.

### 2.3 External agent detection

`infer_session_kind` recognises `pi` as a provider (exact word: `pip` is not) and classes a version-number process name (`2.1.31`, Claude Code's process title), even under a shell start, as `agent`: tag AGENT and the agent pane floor. It never reads pane text. (#172)

### 2.4 Decisions recorded for step 4b

- T3 rows show the underlying provider's tag (CLAUDE, CODEX) with the source `via T3`.
- **Documented exception to STEP3-SPEC §0 rule 1 / §2:** a T3 thread with a pending approval or user input shows ◆. The signal comes from T3's own read-only state (its pending request count), not from a provider hook or from pane text; it follows the same needs-you rules otherwise (warn colour, header count, Space jump). This is the only ◆ source besides provider hooks.
- Enter on a T3 row opens it in T3 (a job builds the link; never a status line URL); x, r, a and R say `Owned by T3`.

## 3. Responsive provider panes (P3)

### 3.1 Floor and list fallbacks (layout.rs)

- `PaneKind::{Shell, Agent}`, floors `MIN_SHELL_PANE_WIDTH = 20`, `MIN_AGENT_PANE_WIDTH = 60`.
- While the pane owns the keys, `typing_list_width(width, compact, kind)` tries the usual list (the narrow one when compact), then the narrow 35 percent list (16..=22), then a fixed 16-column list, and keeps the first that leaves the pane its floor. `None` hides the list.
- When the list hides for an agent's floor (split preview on, no `z`, no zoom), a **2-column rail** stays on the left: the vertical line in the accent at column 0 (joined to the rules with `┬` `┴`), one blank column, then the pane. The rail is dropped only in the one width where it would take the pane under its floor while full width would not (62 columns).
- `frame_layout_for(…, kind)`; `frame_layout(…)` stays the shell variant for overlays and tests. `App::frame_layout(size)` uses `App::pane_kind()` (the session typed into while in Terminal mode, else the selection) and is the one geometry for `ui::draw`, the PTY size and the mouse.

Agent typing (list rect | pane width):

| Terminal | Before | Step 4a |
|---|---|---|
| 48x27 | 15 \| 28 | rail \| 45 |
| 70x27 | 21 \| 44 | rail \| 67 |
| 80x24 | 31 \| 44 | 15 \| 60 |
| 86x24 | 34 \| 47 | 21 \| 60 |
| 100x30 | 40 \| 55 | 21 \| 74 |
| 107x30 | 42 \| 60 | 42 \| 60 |
| 120x30 | 48 \| 67 | 48 \| 67 |
| 160x45 | 51 \| 104 | 51 \| 104 |

Shells keep their numbers; from 36 to 39 columns a compact shell's typing list now hides (a 16-column pane is under the 20-column floor), the same 2-column rail stays on the left so the click and wheel exits survive (verifier fix), and the list still comes back under the list focus. Under 36 columns a shell never had a list and gets no rail. (#163, #164)

### 3.2 No resize under the list focus

- `follows_pane_size` is true only while the pane owns the keys. Tab while typing gives the list the focus at every width >= 36 (the perf build's rule, NAV-PARITY item 1): the list uses the typing width when one fits there (the pane does not move), otherwise the usual list beside a cropped pane. A zoom then Tab sends no second SIGWINCH. (#165)
- NAV-PARITY exits are unchanged: Tab, Ctrl-g, header click, double Tab, a click on the selected row or empty list space, the wheel over the list; and on the rail a click focuses the list and the wheel moves the selection by 3. (#164)

### 3.3 Truthful header and crop marker

- `PreviewCache.source_size` records the snapshot's `cols × rows` before `crop_snapshot_to_height`; `App::preview_source` carries it to the renderer while a live grid is shown.
- `ui::pane_size_words`: `67×25 of 200×50` with ` of …` in the warning colour when the session is larger; `28×22 · small` when it is smaller; `45×22 · narrow` for an agent pane under 60 columns; the plain size otherwise. The header reserves the typing form, so entering a session whose size the pane already has never reflows it. (#167)
- `mark_cropped_columns` paints a faint `›` in the pane's last column on each row with a visible cell at or past the pane's width (live grid), or a longer line (captured fallback). (#166)

### 3.4 Size ownership (lease.rs, main.rs)

- `PRIMARY_PANE_FORMAT` adds `#{window_width}`, `#{window_height}` and `#{@agk_typing}`; a legacy five-field line still parses.
- A resize is `rmux resize-window -t T -x W -y H ; set-option -w -t T @agk_typing <pid>:<start>` in one invocation, sent to the worker thread, at most once per `RESOLVE_BACKOFF`; the size is remembered and the lease held when it lands.
- Release: when Terminal mode on the leased session ends (Ctrl-g, another session typed into, a LIST key from the list focus) and before quit and reload. The worker reads `@agk_typing` first and does nothing if another client took the session. It unsets the lease and, only when the size it left is under the session's floor and the policy is `typing` (`restore_needed`), runs `resize-window -A -t T ; set-option -w -u -t T window-size` (that order restores automatic sizing). A wider session keeps its size. (#168)
- Take back on input: a forwarded key or paste while the session's own size differs from the pane clears the remembered size; the next preview refresh resizes through the worker and the backoff. No spawn on the key path. (#169)
- Heal on preview (`heal_needed`): a previewed agent window under the floor whose lease is stale (its pid is gone), or a managed AGK session with no lease, is auto-sized again once per session generation. Never under the `never` policy, never an unmanaged window without a lease (a user may have pinned it), never a session another live client is typing into. (#170)

## 4. Outside the TUI (P7)

- `agk_control.py`: `KIND_TAGS` and `kind_tag()` mirror `ProviderFamily::tag`. `RuntimeRegistry.create` sets the session options `@agk_tag` (UNLOCK for the unlock profile) and `set_title` (so also `agk title` and autotitle) sets `@agk_title`, or unsets it on clear. Both are best-effort (`check=False`) and never rename the session. (#173)
- `rmux/rmux.conf`: `set -g set-titles on` and `set-titles-string '#{?#{@agk_tag},#{@agk_tag} · ,#{pane_current_command} · }#{?#{@agk_title},#{@agk_title},#S}'`, so a direct `rmux attach` titles the window `CLAUDE · Fix Stripe retries`. Checked in a scratch server.
- Terminal.app appends ` — agk-tui ◂ agk` itself (active process and parent). Only the owner can untick it: Terminal › Settings › Profiles › Window › Title. AGK never changes it.

## 5. Not in step 4

The Providers view (research `w6fxa5qbb`: rollover, LLM usage, provider sync) and the regenerated step-3 snapshots at 48x27 and 120x30. The rules in §0 and §2.4 bind them.

## 6. Sessions other apps own (step 4b: P4, P5, P6)

Three read-only readers run next to the Hermes gateway reader in `RegistryClient::load`, on the background refresh only (`read_refresh`, the blocking pool): nothing is added to the input path. Each opens its store `SQLITE_OPEN_READ_ONLY` (the `mode=ro` of the research), closes it before returning, selects ids, titles, timestamps, counts, folders and native ids only, and has its own change detection. Rows are `managed: false`, `live: false`, never resized, never typed into.

### 6.1 Model

- `RuntimeRecord.external: Option<ExternalRef>` (`#[serde(default)]`, so a step-4a cache still loads and `snapshot_cache::VERSION` stays 2): `external_id` (T3 thread id, Hermes session id, Pi session file), `elsewhere`, `pending_approvals`, `pending_inputs`, `also_in` (`T3` on an AGK row). It never holds a URL, a host or an environment id; the provider natives T3 reports are used for the dedupe during the load and are not stored.
- `Source::store_only()` is true for `HermesChat`, `HermesCli`, `T3` and `Pi`.
- `resumable()` is false for `T3` and `Pi`, so no row or pane line promises a resume Enter would refuse.
- `row_state`: `elsewhere` is Working with the word `elsewhere`.
- `RegistrySnapshot.sources: Vec<SourceHealth>` (`chat`, `cli`, `t3`, `pi`, each `Absent`, `Ok` with a count, `SchemaDrift` or `Error`).

### 6.2 Hermes CLI sessions (P4)

- Same per-store loop, cache and file stamp as the gateway rows (§1); one connection runs both selects (`read_hermes_rows`). The CLI select (`sources::cli_sql`): `source IN ('cli','local','tui')`, `created_source NOT IN ('acp','oneshot')`, not archived or hidden, `message_count > 0`, not a compression parent, newest 50 per store. Missing optional columns are skipped; a store without `id`, `source` or `started_at` gives no CLI rows.
- Left out at build time: sessions older than 14 days, sessions linked to an AGK runtime, sessions a T3 thread holds (T3 is read first), and the launch race (a session started within 30 s of an unlinked AGK Hermes runtime with the same profile and folder). At most 30 CLI rows across every profile, newest first.
- Row: id `hermes-cli:<profile|main>:<sid>`, name `<prefix>-cli-<title slug>-<suffix>`, the session title as display title, kind `hermes` (UNLOCK for the unlock profile), source `cli`, status `exited` or `elsewhere` (not ended and active in the last 10 minutes).
- Enter: an ended row resumes through `ResumeConversation` (`agk new hermes --native-session --profile --cwd`). An `elsewhere` row opens `Overlay::ConfirmResume` first: `Running in another terminal (active 2m ago). Resuming here forks the session.` y or ⏎ resumes; any other key says `Left … in its terminal`. (#175, #176)

### 6.3 T3 threads (P5)

- Store: `~/.t3/userdata/statev2.sqlite` (`$T3CODE_HOME/userdata/…` when set), read before Hermes so its natives feed the Hermes dedupe.
- Change detection: the file stamp of the database and its WAL; while the stamp keeps changing (T3 streams tokens), a new query at most every 2 s (`T3_REQUERY`), otherwise the cached rows. The connection is never kept between refreshes, so the WAL is never pinned. (#179)
- Query (`sources::t3_threads_sql`): `orchestration_v2_projection_threads` (required: `thread_id, project_id, title, created_at, updated_at, archived_at, deleted_at`), with `projection_projects` (title, workspace root), the latest run's status, counts of pending `runtime_requests` by kind (`approval` vs `user_input`, never the payload) and the provider threads' `nativeThreadRef` ids, each used only when its table and columns are there. Subagent threads, `system:` titles, archived and deleted threads are left out; newest 200. The SQL test asserts that no request payload, run payload or message table is selected and that payloads are only read through `json_extract` of named keys. (#178)
- Drift: no threads table or a missing required column gives no rows, Health `t3 schema?` and no warning; a store that cannot be read gives `t3 error` and the other sources still load. (#180)
- Row: id `t3:<thread_id>`, name `<env>-t3-<title slug>-<suffix>`, the thread title as display title, the project title as project, kind from the provider thread's driver (else the default provider): CLAUDE, CODEX, HERMES, UNLOCK (`hermes-unlock`), OPENCD, else AGENT; source `via T3`; status `running`, `failed` or `idle`; `native_session: None`, which blocks every resume path.
- ◆ (§2.4, the documented exception): pending approvals or inputs make a `waiting` signal with the fixed reason `approval` or `input` (never the request text), at the oldest pending request. `signal_state` lets a non-live row through only for T3; seen marks are never written for T3 rows. (#182)
- Dedupe: a thread whose provider native id an AGK runtime holds is not listed; that AGK row shows ` · also in T3` before the resume hint (`interrupted · also in T3 · ⏎ resumes`, so a list cut at its width keeps the fact), its pane line says `ended 17:51 · also in T3 · ⏎ resumes`, and it keeps its own Enter. (#183)
- Enter: `Action::OpenExternal { name, thread_id }` → `JobKind::OpenExternal`. The job builds the link `<T3S_URL>/<environment-id>/<percent-encoded thread id>` from `~/.agentik/t3s.env` (else `http://127.0.0.1:<T3CODE_PORT or 3773>`) and `~/.t3/userdata/environment-id`, runs `/usr/bin/open` (the default browser), and returns `Opened in T3`. The link is never returned, logged, stored in the snapshot cache or shown; an `open` failure says `/usr/bin/open failed (…)` without it. Under `SSH_CONNECTION`, `SSH_TTY` or `SSH_CLIENT` nothing is spawned: `T3 threads open on the Mac that runs T3; nothing opened over SSH`. (#181)
- x, r, a and R: `Owned by T3 · manage it there`. (#177)

### 6.4 Pi (P6)

- Only when `~/.pi/agent/sessions` (`$PI_CODING_AGENT_DIR/sessions`) is a folder and `pi` is on PATH; otherwise `pi absent`. No Pi is installed on OLED, so this is fixture-tested.
- `stat` of `sessions/<folder>/*.jsonl` within 14 days, the newest 50; only the first line of each (4 KiB at most) is read, cached by path, length and mtime. A header that is not `{"type":"session","id":…}` is skipped (all skipped: `pi schema?`). Message lines are never read.
- Row: `PI  cli · {folder} · ended` (or `elsewhere` when written in the last minute), id `pi:<id>`, the session file as `native_session`, at most 30. Enter says `Pi sessions resume in Pi (pi --session); AGK only lists them`: AGK has no Pi launch type yet. (#185)

### 6.5 Surfaces

- Pane: `refresh_preview` makes no RMUX call for a store-only row that is not live (`preview_is_external`), and the pane header claims no `preview · W×H` size for it (there is no pane behind it; while typing elsewhere the header still shows the typed session's `live · W×H`); the pane line says `T3 thread · 1 approval pending · ⏎ opens in T3` (`running in T3`, `updated 14:02`), `running in another terminal · active 2m ago · ⏎ asks first`, `ended 16:58 · ⏎ resumes`, `ended 16:58 · resume it in Pi with pi --session`. (#184)
- Close, title, auto-title and rename on a store-only row give the owner's message (`Owned by T3 · manage it there`, `Hermes CLI history is kept by Hermes · ⏎ resumes it in AGK, then close it there`, `Pi keeps this session · AGK only lists it`, the synced-chat message). (#177)
- The Library's agent status reads `cli · exited` for an agent whose newest conversation is a CLI session.
- Settings › Health › Sources: `t3 2 · cli 2 · chat 0 · pi 1`, with `absent`, `schema?` or `error` in place of a count; shown once a refresh has read the sources. (#186)

### 6.6 Performance and privacy

- Stat-only change detection per source; a changed T3 store costs one open and one query of about 1 ms (research measurement on the 935 MB OLED store), at most every 2 s. Nothing runs on the key path.
- The snapshot cache test serialises a snapshot with T3 rows and asserts that no request payload, no `http` and no environment id is in it; the Pi test asserts that no message line is.

## 11. Tests

### 11.3 Focused tests

Rust (`cargo test --locked`): `agent_typing_pane_floor`, `shell_typing_unchanged`, `agent_list_focus_keeps_the_list_without_a_new_pane_size`, `frame_layout_of_matches_ui`, `tab_keeps_list_without_resize`, `double_tab_zoom_single_resize`, `the_rail_keeps_the_click_and_wheel_exits`, `forwarded_key_reclaims_once_per_backoff`, `parse_primary_pane_new_fields`, `restore_needed_only_for_an_own_lease_under_the_floor`, `heal_needed_only_for_stale_or_missing_leases_on_managed_agents`, `resize_and_lease_leave_in_one_invocation`, `leases_parse_and_round_trip`, `header_size_forms`, `crop_marker`, `row_tag_fixed_column`, `one_line_needs_you_row_keeps_the_tag`, `archive_rows_and_detail_name_the_provider`, `provider_tag_six_cols`, `window_title_cases`, `identity_terms_name_what_the_row_shows`, `palette_matches_identity`, `a_version_1_cache_is_discarded`, `bad_profile_store_isolated`, `snapshot_rows_without_a_source_read_as_agk`, and the updated `live_pane_facts_identify_unmanaged_sessions_and_replace_stale_status`, `active_profile_chats_are_resumable_in_sessions_and_agent_views`, `only_the_typed_session_follows_the_pane_size`.

Python: `test_create_sets_rmux_identity_options`, `test_kind_tags_mirror_the_tui_and_fit_six_columns`, the updated `test_manual_title_persists_through_rename_without_touching_rmux`, and `test_every_step_four_a_control_has_a_row_and_a_test`.

Step 4b, Rust: `t3_threads_are_listed_with_project_and_never_resumable`, `t3_cache_requeries_only_on_change`, `t3_threads_sharing_an_agk_native_session_are_deduped`, `t3_schema_drift_and_errors_degrade_silently`, `hermes_cli_sessions_exclude_linked_t3_owned_oneshot_and_launch_race`, `hermes_cli_rows_are_capped_across_profiles`, `pi_sessions_detected_only_with_binary_and_header_only_read` (tests/data_sources.rs); `t3_sql_never_selects_payloads_or_messages`, `t3_kind_follows_the_underlying_provider`, `t3_url_is_built_from_the_env_file_and_encoded`, `cli_sql_needs_its_columns_and_excludes_scripted_and_acp_runs`, `pi_header_is_read_alone_and_bounded`, `source_words_for_health`, `suffixes_and_unique_names` (data_sources.rs); `t3_enter_opens_external`, `hermes_cli_enter_resumes_and_asks_when_elsewhere`, `pi_enter_is_refused_with_the_pi_command` (input.rs); `open_external_builds_the_link_in_the_job_only`, `store_only_rows_skip_the_rmux_preview` (main.rs); `t3_pending_request_needs_you_without_live` (model.rs); `external_rows_say_where_they_live`, `health_sources_line_counts_each_source` (ui.rs). Python: `test_every_step_four_b_control_has_a_row_and_a_test`.

### 11.4 CONTROLS.md updates

Step 4b: table N, rows #175 to #186.

Table M, rows 156, 157, 158, 159, 160, 161, 162, 163, 164, 165, 166, 167, 168, 169, 170, 171, 172, 173 and 174. Rows #90, #96, #106, #108, #113 and #122 carry a **Step 4a:** note.

## 12. Click-through

Release build in `/private/tmp/claude-501/step4-4a/target` (never installed), a throwaway RMUX server with `HOME` and `RMUX_TMPDIR` under `/private/tmp/claude-501/step4-4a/` through a guarded wrapper (no `kill-server`; sessions removed one by one), and a fake provider TUI named `claude` that draws a box at its size. Results, 2026-12-06:

1. 48x27 AGK, Enter on the 160x40 fake claude: window 45x22, lease `pid:start` written, rail drawn, header `typing · 45×22 · narrow`.
2. Tab: list beside a cropped pane, `live · 28×22 of 45×22`, `›` on the cropped rows, window still 45x22. Tab again: still 45x22.
3. Ctrl-g: window back to 160x40, `window-size` unset (automatic), lease gone.
4. 160x45 AGK previewing: `preview · 104×40 of 160×40` with markers; Enter: 104x40 with its lease. The 48x27 AGK then typed into it: 45x22; the 160x45 header said `typing · 45×22 · small`; one key there brought 104x40 back.
5. Ctrl-g on the 160x45 AGK: lease unset, 104x40 kept (above the floor); Ctrl-g on the 48x27 AGK: nothing (not its lease).
6. 48x27 AGK typing again (45x22), Tab, q q: AGK quit and the window went back to 160x40, automatic.

Step 4b click-through, 2026-12-06: release build in `/private/tmp/claude-501/step4-4b/target` (never installed), a throwaway RMUX server with `HOME` and `RMUX_TMPDIR` under `/private/tmp/claude-501/step4-4b/` through the guarded wrapper (no `kill-server`; the one session removed by name), AGK started with `env -i` (so no `T3CODE_HOME` of the real account leaks in) and `SSH_CONNECTION` set (so nothing was opened). Fixtures: a T3 store with two threads (one pending approval, one running Codex run), a Hermes store with an ended and an open CLI session, one Pi session file and a fake `pi`.

7. 120x30: rows `◆ Fix the release notes / CLAUDE  via T3 · Dusty · asks: approval`, `CODEX   via T3 · Dusty · working`, `HERMES  cli · tmp · elsewhere`, `HERMES  cli · tmp · ended · ⏎ resumes`, `PI      cli · piproj · ended`; header `◆ 1 needs you`.
8. T3 row selected: pane `T3 thread · 1 approval pending · ⏎ opens in T3`; Enter: `T3 threads open on the Mac that runs T3; nothing opened over SSH`; `x`: `Owned by T3 · manage it there`.
9. Open CLI row: pane `running in another terminal · active 1m ago · ⏎ asks first`; Enter opened the confirm; Esc: `Left Live CLI session in its terminal`.
10. Pi row: pane `ended 16:58 · resume it in Pi with pi --session`; Enter: `Pi sessions resume in Pi (pi --session); AGK only lists them`.
11. Health: `Sources   t3 2 · cli 2 · chat 0 · pi 1`. 48x27: the same rows, tags in the fixed slot.
