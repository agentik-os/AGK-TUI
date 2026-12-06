# Step 3 spec: signals

Roadmap step 3 is "Signals: needs-you, unread, data age, health". It is the only step with new plumbing. This spec turns that entry, the step-3 marks in `screens.json` (◆ rows, `asks: …`, `your turn`, `◆ 1 needs you`, `space next ◆`, `data 3s`, the Health counters and `Alert on ◆` in screen 6, reported MCP status in screen 5) and the proposal's "add" items into concrete changes to `apps/agk-tui`, `scripts/` and `bin/agk`. Line numbers refer to branch `feat/redesign-2` at commit 98a807b (step 2), 2026-12-06.

Inputs:
- `STEP1-SPEC.md` and `STEP2-SPEC.md`: the frame, keymap table, job runner, overlays and tests this step builds on.
- `proposal-data.json`: the "Needs-you state", "Data age badge and Health group", "Instant first frame" and "Settings: … alert on needs-you" add items, the Space keymap row and the step-3 roadmap entry.
- `screens.json`: screens 1, 2, 4, 5, 6 and 7 carry step-3 data. Step 2 drew those places without it. This step draws them from real data.
- `CONTROLS.md`: the control registry. §11.4 lists the new rows and the new column.
- Provider documentation, checked on 2026-12-06 against the versions installed on OLED: Claude Code 2.1.337 (code.claude.com/docs/en/hooks), Codex CLI 0.174.0 (learn.chatgpt.com/docs/hooks) and Hermes Agent 0.23.6 (`~/.hermes/hermes-agent/website/docs/user-guide/features/hooks.md`, section "Shell Hooks").

## 0. Rules for this step

1. **Signals come only from providers.**
   - ◆ is drawn only from a signal a provider hook wrote into runtime.db (§2). AGK never guesses one from the pane text or from pane activity.
   - A session without hooks (Terminal, OpenCode, a provider whose hooks are not installed yet) never shows ◆. Health says which providers have reported (§7.3), so a missing hook can be seen.
   - MCP status reads `not checked` unless a real result exists (§9).
2. **The hook never hurts the agent.** The hook command (§2) always exits 0, never writes to stdout or stderr, gives up within its own deadline, and does nothing outside an AGK session. Every hook is registered `async` where the provider supports it, so the agent never waits for it.
3. **Performance invariants, kept and extended:**
   - The input loop never waits on I/O. Signals arrive in the existing background registry read, on the same SQL query (§3.1). The seen marker, the snapshot save and the MCP status read run on the job runner (STEP2-SPEC §1.1).
   - Draw only when `dirty` is set. Two new reasons to set it, both bounded: the `data Ns` badge, once per second and only while the badge or Health is on screen (§7.2); and a signal change in a refresh, already covered by `set_snapshot` returning true.
   - One send per typing burst is unchanged. Key-to-pane timing is measured around the existing send (§7.3).
   - The first frame is drawn before the first registry read (§8). `main` no longer blocks on `refresh` before entering the screen.
4. **Approved behaviours that must not change** (from steps 1 and 2): titles (`r`, `a`, `R`), fixed list order by default (◆ never re-sorts the list), the seven launch targets, atomic bracketed paste, close archives after a confirmation, AGK refuses to close or mirror its own session, Ctrl-g leaves typing, every tui.conf key still loads, the job runner rules. Saved `theme=midnight` keeps working (P5).
5. **No feature loss.** Every control in `CONTROLS.md` keeps its home. A new "After step 3" column says where (§11.4).
6. **Language.** English, no emoji, sentence case. ALL CAPS only for `LIST`, `TYPING` and real acronyms.

## 1. What exists today

| piece | where | state at 98a807b |
|---|---|---|
| State names `waiting`, `attention` | agk_control.py l.33, l.37 (`ACTIVE_STATES`), l.39 (glyphs) | declared, never written |
| `status` column | `runtime_sessions` (agk_control.py l.512) | owned by `reconcile` (l.932), which rewrites it from pane activity (`working` / `running` / `idle`) on every `agk` command (main calls `reconcile`, l.2041) |
| TUI status projection | `apply_pane_facts` (data.rs l.2356) | also rewrites `status` from `#{pane_activity}` every second |
| Session env | `RmuxRuntime.create` (agk_control.py l.445) | `-e AGENTIK_RMUX=1 -e AGENTIK_ENVIRONMENT=… -e PATH=…`; no session or runtime id. RMUX itself sets `RMUX`, `RMUX_PANE`, `TMUX`, `TMUX_PANE` in every pane (checked in a sandbox server, rmux 0.10.0) |
| Runtime id | `RuntimeRegistry.create` (l.561) | generated after the RMUX session exists, so the pane cannot know it |
| ◆ classifier | `row_state` (model.rs l.656), `count_states` (l.2034), `header_right` (ui.rs l.296), palette "Needs you" group (input.rs l.394) | ready; fed only by `status`, so never shown |
| First frame | `main` (main.rs l.352) | awaits `refresh` (l.530: `list_sessions`, `registry.load`, `rmux list-panes`) before entering the screen: the blank 2 to 6 s |
| MCP status | `mcp_display` (model.rs l.425) | `not checked` for every configured server |

Two consequences shape the design:

- Writing `waiting` into `status` would be erased within a second, by `reconcile` in Python and by `apply_pane_facts` in Rust. Signals therefore get their own columns (§2.3), and `status` stays what it is: process truth from RMUX.
- The pane does not know its runtime id. Step 3 passes it in the session environment (§2.2) and keeps two fallbacks for sessions started before step 3.

## 2. The hook command

### 2.1 Interface

New file `scripts/agk_signal.py`, executable, standard library only (`json os re signal sqlite3 subprocess sys time`). It does not import `agk_control` (that import pulls PyYAML, opens the registry, runs migrations and `reconcile`, which spawns `rmux list-panes`: far over budget).

```
agk_signal.py PROVIDER [--explain] [--dry-run]
  PROVIDER   claude | codex | hermes
  --explain  manual use only: print the decision as one JSON line on stdout
             (the decision is still written)
  --dry-run  manual use only: like --explain, but runtime.db is opened
             read-only and neither it nor the log is written
stdin        the provider's hook payload (JSON object)
exit         always 0
```

- `bin/agk` gains `signal)` next to `client)`: `exec python3 -I "$install_root/scripts/agk_signal.py" "$@"` (venv python when present). It is for manual tests (`agk signal claude --dry-run < payload.json`; `--explain` writes for real, so use it only against a scratch `AGK_RUNTIME_DB`). Provider configs call the script path directly, which skips the bash wrapper and its `id -un` / `sed`.
- `install.sh` installs it next to `agk_control.py` (l.216): `install -m 0755 "$repo_root/scripts/agk_signal.py" "$install_root/scripts/agk_signal.py"`. Installing on the Macs is not part of this run.
- Environment overrides, for tests: `AGK_RUNTIME_DB` (default `$HOME/.agentik/runtime.db`), `AGK_SIGNAL_LOG` (default `$HOME/.agentik/logs/agk-signal.log`), `AGK_SIGNAL_NOW` (fixed event time), `AGK_RMUX_BIN` (default `rmux` on PATH).

Order of work, with the budget each step may use:

1. `t0 = time.time()` (or `AGK_SIGNAL_NOW`). Arm `signal.alarm(2)`; its handler calls `os._exit(0)`. Replace `sys.stdout` and `sys.stderr` with `os.devnull` writers unless `--explain`. Everything below runs inside one `try/except BaseException` that logs and exits 0.
2. **Fast exit outside AGK.** For `claude` and `codex`, when none of `AGK_RUNTIME_ID`, `RMUX_PANE` is set, read stdin (bounded, step 3) and exit 0. Nothing is opened. The provider configs add the same test in the shell (§2.6), so a session outside RMUX does not even start Python. `hermes` skips this test, because Hermes may run the agent in its gateway process, whose environment is not the pane's (§2.5).
3. Read stdin: at most 4 MiB (`sys.stdin.buffer.read(4 << 20)`). Parse JSON. Anything but an object: log `bad payload`, exit 0.
4. `decision = classify(provider, payload)` (§2.4). `None`: exit 0 without opening the database.
5. Open `runtime.db` only if the file exists: `sqlite3.connect(path, timeout=0.25, isolation_level=None)`. Missing file: exit 0.
6. Read the table's columns (`PRAGMA table_info`); when a signal column is missing, run the migration of §2.3 once (each `ALTER` in its own `try`; skipped under `--dry-run`).
7. `row, note = locate(conn, env, payload, provider, decision)` (§2.2). `None`: exit 0. This is the no-op case for any session that is not an AGK session, and for an agent nested in one (`foreign-session`).
8. `apply(conn, row, decision, t0, source)` (§2.3), after the relink of §2.2 when `note` is `relink`. `--dry-run` stops before both.
9. Log one line on a write, a lost set (`no-row`, `foreign-session`) or an error (§2.7). A clear that finds no row is not logged. Exit 0.

Budget: Python start-up is 20 to 30 ms on OLED (measured, `python3 -I`), SQLite open, read and write 2 to 5 ms, the RMUX fallback 10 ms (measured `rmux display-message`, timeout 0.3 s). A write lands in about 40 to 60 ms; the target is a median under 100 ms (Y12). A locked database is given up after 0.25 s.

### 2.2 Mapping a hook to a session

`locate` tries, in order, and stops at the first hit. Every lookup is restricted to `archived_at IS NULL`.

| # | source | lookup | covers |
|---|---|---|---|
| 1 | `AGK_RUNTIME_ID` env | `WHERE id=?` | every session created or restarted after step 3; survives `agk rename` |
| 2 | payload `session_id` | `WHERE native_session=? OR hermes_session=?` | Claude (AGK assigns `--session-id`, agk_control.py l.1364), Codex (thread id linked by `link_store_sessions`), Hermes (linked by `link_hermes_sessions`), including a Hermes agent running in the gateway |
| 3 | `RMUX_PANE` env | `rmux display-message -p -t $RMUX_PANE '#{session_name}'` (timeout 0.3 s), then `WHERE rmux_session=?` | sessions started before step 3, until their next restart |

Lookup 2 also matches `signal_session` (below).

**Nested agents.** Every process started in an AGK pane inherits `AGK_RUNTIME_ID` and `RMUX_PANE`: a `claude -p` or `codex exec` the agent runs from its shell tool, a background agent, an SDK or workflow subagent process. Those load the same provider hooks. So a row found by lookup 1 or 3 is accepted only when it owns the payload's `session_id`:

- the payload has no `session_id`, or the row records no provider session (`native_session`, `hermes_session`, `signal_session` all NULL, e.g. a Codex row not linked yet): accepted, nothing to compare;
- the `session_id` is one of the row's: accepted;
- a `SessionStart` whose `source` is `clear` or `resume`: the pane's own Claude or Codex after `/clear` or `/resume`. Accepted, and the row is **relinked**: `signal_session` is set to the new id, so later events match. `native_session` (the conversation AGK launched and restarts) is not changed;
- anything else is foreign: nothing is written, and the outcome is `foreign-session` (logged for sets only).

Hermes is exempt from the check: it rotates `session_id` on compression and runs delegated subagents in-process (risk 10, §13).

**Pane fallback cost.** Lookup 3 spawns RMUX. For a clear (frequent: PostToolUse runs on every tool call) it runs only when some live row holds a signal that clear could remove (`signal='waiting' AND signal_source=?` for clear waiting, `signal IS NOT NULL` for clear any); otherwise the outcome is `nothing-to-clear`, with no RMUX call and no log line. In an ordinary RMUX pane that is not an AGK session this keeps the hook to one read.

Step 3 adds the runtime id to the session environment (agk_control.py):

- `RuntimeRegistry.create` (l.561) generates `runtime_id` before calling `self.runtime.create`, and passes it.
- `RmuxRuntime.create(name, kind, cwd, environment, command, runtime_id=None)` (l.445) adds `-e AGK_RUNTIME_ID={runtime_id}` when given.
- `restart_frontend` (l.721) passes `row["id"]` on the create path. On the respawn path it first runs `rmux set-environment -t ={session} AGK_RUNTIME_ID {id}`, so a session created before step 3 gains the id at its next restart. A respawned pane inherits the session environment (checked in a sandbox server: `-e` values survive `respawn-pane -k`).
- `ensure_specialist` gets the same two changes on its create and respawn paths (l.~750).

Sessions that are not in the registry (live RMUX sessions AGK did not create) have no row, so they get no signal. This is owner decision O4.

### 2.3 runtime.db: columns, writes and clears

**Migration.** `_migrate` (agk_control.py l.530) adds six columns to `additions`:

```python
"signal": "TEXT",          # 'waiting' | 'attention' | NULL
"signal_reason": "TEXT",   # short, redacted, at most 60 characters
"signal_at": "REAL",       # unix seconds of the last hook write, set or clear
"signal_source": "TEXT",   # 'claude', 'claude/<agent_id>', 'codex', 'hermes'
"seen_at": "REAL",         # last time a person looked at the session in AGK (§5)
"signal_session": "TEXT",  # provider session the hooks follow after /clear or /resume (§2.2)
```

`agk_signal.py` carries the same list, used only when a column is missing. The Rust reader treats every column as optional (§3.1).

**Values.** The existing state names are reused, as the roadmap asks:

| signal | meaning | written by |
|---|---|---|
| `waiting` | the agent is blocked on a person: a permission dialog, a question, a form | PermissionRequest, Notification (some types), Hermes `on_human_input_request` |
| `attention` | the agent's turn ended; it is the person's turn | Stop, StopFailure, Hermes `on_session_end` |
| NULL | nothing pending | every clear |

**Set.**

```sql
UPDATE runtime_sessions
   SET signal=?1, signal_reason=?2, signal_at=?3, signal_source=?4
 WHERE id=?5 AND archived_at IS NULL AND COALESCE(signal_at, 0) <= ?3
```

**Clear.** Two kinds. A clear also stamps `signal_at` and `signal_source`, so an older set that lands late (two async hooks finishing out of order) cannot bring a signal back, and Health can tell when each provider last reported (§7.3).

```sql
-- clear any
UPDATE runtime_sessions SET signal=NULL, signal_reason=NULL, signal_at=?1, signal_source=?2
 WHERE id=?3 AND COALESCE(signal_at, 0) <= ?1
-- clear waiting from one agent (PostToolUse)
UPDATE runtime_sessions SET signal=NULL, signal_reason=NULL, signal_at=?1, signal_source=?2
 WHERE id=?3 AND signal='waiting' AND signal_source=?2 AND COALESCE(signal_at, 0) <= ?1
```

- `Notification` `permission_prompt` is a soft set: it repeats `AND COALESCE(signal,'') <> 'waiting'` in its UPDATE, so a precise PermissionRequest that lands between its read and its write is kept (the two hooks start almost together).
- Before a clear, one `SELECT signal, signal_source, signal_at FROM runtime_sessions WHERE id=?` decides whether there is anything to clear. Most PostToolUse events find nothing and write nothing, so they take no write lock.
- The time guard uses `t0`, taken when the hook process starts. Providers start hook processes in event order, so start times keep the order even when the processes finish out of order.
- `last_activity` is not touched. A signal is not activity, and the by-activity order must not jump (step-1 principle: the list stays still).

**Python registry changes** (agk_control.py):

- `update` (l.609) is unchanged. A helper `clear_signal(row)` runs the "clear any" statement with `source='agk'`.
- `archive` (l.675), `terminate` (l.680), `restore` (l.696) and `restart_frontend` (l.721) call `clear_signal`. A restarted or archived session starts with no signal.
- `reconcile` (l.932) does not touch the signal columns (Y16 proves it).
- `agk status` (l.2048) prints the effective state: `signal` when set, else `status`. `agk info` (`session_detail_lines`, l.~140) gains `Signal   waiting · allow Bash(git push)? · 2m`.

### 2.4 Events and decisions

`classify(provider, payload) -> Decision | None` is pure. A `Decision` is `("set", state, reason)`, `("clear_any",)` or `("clear_waiting",)`. Unknown events and fields return `None`. Every field is optional and type-checked; a wrong type means `None`.

**Claude Code** (common fields `session_id`, `transcript_path`, `cwd`, `permission_mode`, `hook_event_name`; `agent_id` / `agent_type` inside a subagent). `source` is `claude`, or `claude/{agent_id}` when `agent_id` is present.

| event (matcher) | payload fields used | decision |
|---|---|---|
| `PermissionRequest` | `tool_name`, `tool_input` | set `waiting`, reason `allow {summary}?` |
| `Notification` (`permission_prompt`) | `message` | set `waiting`, reason `allow a tool?`, **only if** the row's signal is not already `waiting` (PermissionRequest fires first and has the precise reason; this one fires after about 6 s and is the fallback for older versions) |
| `Notification` (`elicitation_dialog`) | | set `waiting`, reason `answer an MCP form` |
| `Notification` (`elicitation_url_dialog`) | | set `waiting`, reason `open a sign-in link` |
| `Notification` (`agent_needs_input`) | | set `waiting`, reason `input needed` |
| `Notification` (`idle_prompt` and the others) | | none (Stop already said it) |
| `Stop` | `stop_hook_active`, `background_tasks` | none when `stop_hook_active` is true (another hook keeps the turn going); else set `attention`, reason `done`, or `done · {n} tasks running` when `background_tasks` has entries |
| `StopFailure` | `error` | set `attention`, reason `failed: {words}` (`rate_limit` → `rate limit`, `server_error` → `server error`, others with `_` → space) |
| `UserPromptSubmit` | | clear any |
| `PostToolUse`, `PostToolUseFailure` | `agent_id` | clear waiting with this event's `source` (a subagent's tool never clears the main agent's question) |
| `SessionStart` | | clear any |
| `SessionEnd` | | clear any |

`PreToolUse` is not used: it fires before the permission check, so it cannot tell that a question was answered.

**Tool summary** (`summarize_tool(tool_name, tool_input)`), shown inside `allow …?`:

| tool | summary | example |
|---|---|---|
| `Bash` | `Bash({first two words of command})` | `Bash(git push)` |
| `Edit`, `Write`, `MultiEdit`, `NotebookEdit` | `{Tool}({basename of file_path})` | `Edit(webhooks.ts)` |
| `WebFetch` | `WebFetch({host of url})` | `WebFetch(docs.stripe.com)` |
| `mcp__{server}__{tool}` | `{server}.{tool}` | `linear.create_issue` |
| Codex `shell` / `exec` style with `tool_input.description` | the description, cut | `run the release build` |
| anything else | the tool name | `Task` |

**Redaction and length** (`redact(text)`): control characters dropped; `(?i)(token|secret|password|passwd|bearer|authorization|api[-_]?key)\S*[=: ]+\S+` becomes `‹redacted›`; any run of 24 or more base64 or hex characters becomes `…`; the whole reason is cut to 60 characters with `…`. The first two words of a command rarely carry a secret, but the rule holds for every reason. Reasons are stored and drawn; they are never logged (§2.7) and never sent in a notification (§6.3).

**Codex** (common fields `session_id`, `transcript_path`, `cwd`, `hook_event_name`, `model`; `turn_id` on turn events). `source` is `codex`.

| event | decision |
|---|---|
| `PermissionRequest` (`tool_name`, `tool_input`, maybe `tool_input.description`) | set `waiting`, reason `allow {summary}?` |
| `PostToolUse` | clear waiting |
| `UserPromptSubmit` | clear any |
| `Stop` (`stop_hook_active`) | none when `stop_hook_active`; else set `attention`, reason `done` |
| `Interrupt` | clear any (the person pressed Esc: they are there) |
| `SessionStart`, `SessionEnd` | clear any |

Codex `Stop` treats plain stdout as invalid and expects JSON; the script prints nothing, which Codex documents as success.

**Hermes** shell hooks (stdin `hook_event_name`, `tool_name`, `tool_input`, `session_id`, `cwd`, `profile`, `extra`). `source` is `hermes`.

| event | fields used | decision |
|---|---|---|
| `on_human_input_request` | `extra.kind` | set `waiting`: `approval` → `approve a command`, `clarify` → `answer a question`, `sudo` → `sudo password`. The prompt text is force-redacted by Hermes and not used. |
| `on_human_input_resolved` | | clear waiting (fires once after every `on_human_input_request`, for every kind and on every surface) |
| `post_approval_response` | | clear waiting |
| `on_session_prompt_settled` (gateway) | | clear waiting |
| `pre_llm_call` | | clear any (a new turn starts) |
| `on_session_end` | `extra.completed`, `extra.failed`, `extra.interrupted` | `interrupted` → clear any; `failed` → set `attention`, reason `failed`; else set `attention`, reason `done` |
| `on_session_finalize` | | clear any |

`pre_llm_call` stdout is injected into the model's context; the script prints nothing, which Hermes treats as a silent no-op. Its payload carries the conversation history, which is why stdin is read up to 4 MiB.

**OpenCode, Terminal.** OpenCode has a JavaScript plugin system, not command hooks; a plugin is out of scope for step 3, so OpenCode sessions never show ◆ (Health says `opencode never`). Terminal sessions have no provider. OpenRouter and Unlock Agent sessions run Hermes and use the Hermes hooks of their profile (§2.6).

### 2.5 Mapping caveats per provider

- **Claude, Codex:** hooks inherit the provider's environment, which is the pane's, so `AGK_RUNTIME_ID` (or `RMUX_PANE`) is present.
- **Hermes:** a local session may run its agent in the Hermes gateway. Hook subprocesses then get the gateway's environment, without `AGK_RUNTIME_ID`. Mapping 2 (`session_id` ↔ `native_session` / `hermes_session`) covers it once AGK has linked the session. Hermes rotates `session_id` on compression; until `link_hermes_sessions` relinks, signals for that session are lost (risk 3). Messaging sessions (Discord and others) have no runtime row and are never signalled.

### 2.6 Provider configuration (for the lead; nothing is edited by this step)

The exact snippets below become `docs/redesign-2026-12/HOOKS.md` when step 3 is built. Y15 parses that file's JSON and YAML blocks and checks each command. `INSTALL` stands for the install root, `~/.local/lib/agk-terminal` on the Macs (install.sh l.62).

**Claude Code**, merged into `~/.claude/settings.json` under `"hooks"` (existing entries kept). Shell form; `async: true` everywhere, so Claude never waits and an exit code can never block (`async` hooks cannot block; `asyncRewake` is not used). Hooks for `UserPromptSubmit`, `Stop` and `StopFailure` take no matcher.

```json
{
  "hooks": {
    "PermissionRequest": [
      { "hooks": [ { "type": "command", "async": true, "timeout": 5,
        "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" claude; exit 0" } ] }
    ],
    "Notification": [
      { "matcher": "permission_prompt|elicitation_dialog|elicitation_url_dialog|agent_needs_input",
        "hooks": [ { "type": "command", "async": true, "timeout": 5,
        "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" claude; exit 0" } ] }
    ],
    "Stop": [
      { "hooks": [ { "type": "command", "async": true, "timeout": 5,
        "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" claude; exit 0" } ] }
    ],
    "StopFailure": [
      { "hooks": [ { "type": "command", "async": true, "timeout": 5,
        "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" claude; exit 0" } ] }
    ],
    "UserPromptSubmit": [
      { "hooks": [ { "type": "command", "async": true, "timeout": 5,
        "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" claude; exit 0" } ] }
    ],
    "PostToolUse": [
      { "hooks": [ { "type": "command", "async": true, "timeout": 5,
        "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" claude; exit 0" } ] }
    ],
    "PostToolUseFailure": [
      { "hooks": [ { "type": "command", "async": true, "timeout": 5,
        "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" claude; exit 0" } ] }
    ],
    "SessionStart": [
      { "hooks": [ { "type": "command", "async": true, "timeout": 5,
        "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" claude; exit 0" } ] }
    ],
    "SessionEnd": [
      { "hooks": [ { "type": "command", "async": true, "timeout": 5,
        "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" claude; exit 0" } ] }
    ]
  }
}
```

Notes for HOOKS.md:
- Omitting `matcher` runs the hook for every tool or type. `PostToolUse` fires on every tool call; the shell test makes it free outside RMUX, and inside AGK the script's read-first rule (§2.3) keeps it to one read.
- Claude Code does not enforce `timeout` on async hooks; the script's own 2 s deadline bounds it.
- `"$HOME"` is expanded by the hook shell. The trailing `exit 0` keeps the hook's status 0 even when the script is not installed.

**Codex**, in `~/.codex/hooks.json` (hooks are on by default in Codex 0.174; each new hook must be trusted once with `/hooks` in the Codex CLI, because Codex trusts hooks by hash):

```json
{
  "description": "AGK needs-you signals",
  "hooks": {
    "PermissionRequest": [ { "hooks": [ { "type": "command", "async": true, "timeout": 5,
      "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" codex; exit 0" } ] } ],
    "PostToolUse": [ { "hooks": [ { "type": "command", "async": true, "timeout": 5,
      "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" codex; exit 0" } ] } ],
    "UserPromptSubmit": [ { "hooks": [ { "type": "command", "async": true, "timeout": 5,
      "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" codex; exit 0" } ] } ],
    "Stop": [ { "hooks": [ { "type": "command", "async": true, "timeout": 5,
      "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" codex; exit 0" } ] } ],
    "Interrupt": [ { "hooks": [ { "type": "command", "async": true, "timeout": 1,
      "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" codex; exit 0" } ] } ],
    "SessionStart": [ { "hooks": [ { "type": "command", "async": true, "timeout": 5,
      "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" codex; exit 0" } ] } ],
    "SessionEnd": [ { "hooks": [ { "type": "command", "async": true, "timeout": 1,
      "command": "[ -z \"$AGK_RUNTIME_ID$RMUX_PANE\" ] || \"$HOME/.local/lib/agk-terminal/scripts/agk_signal.py\" codex; exit 0" } ] } ]
  }
}
```

`SessionEnd` and `Interrupt` default to 1 s and accept at most 3 in Codex; the hook is async, so the value only bounds a synchronous fallback.

**Hermes**, in the `hooks:` block of `~/.hermes/config.yaml`, and the same block in each profile that runs AGK sessions (`~/.hermes/profiles/unlock-agent/config.yaml` for Unlock Agent; the OpenRouter profile when there is one). Hermes runs the command with `shlex.split` and no shell, so the path must be absolute, without `$HOME` (written here for OLED, user `x`; on AGK it is `/Users/agentikos/...`). Hermes has no async option; the script's budget applies. Each `(event, command)` pair needs Hermes consent once: run a foreground `hermes chat` and accept, or add the pairs to `shell-hooks-allowlist.json` of that profile, then check with `hermes hooks list` and `hermes hooks doctor`.

```yaml
hooks:
  on_human_input_request:
    - command: "/Users/x/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  on_human_input_resolved:
    - command: "/Users/x/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  post_approval_response:
    - command: "/Users/x/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  on_session_prompt_settled:
    - command: "/Users/x/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  pre_llm_call:
    - command: "/Users/x/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  on_session_end:
    - command: "/Users/x/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  on_session_finalize:
    - command: "/Users/x/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
```

`fail_closed` is not set (it only applies to `pre_tool_call`, which is not used). Hermes fails open on any non-zero exit or timeout.

### 2.7 Log

`~/.agentik/logs/agk-signal.log`, created with the directory if missing, rotated to `.log.1` above 256 KiB (same rule as `log_event`, main.rs l.~468). One line per write or error:

```
1765000000.123 pid=4242 claude PermissionRequest RT-1A2B3C4D5E6F set waiting 41ms
1765000003.456 pid=4250 claude PostToolUse RT-1A2B3C4D5E6F clear_waiting 38ms
1765000009.000 pid=4261 codex Stop - no-row 22ms
1765000011.000 pid=4270 claude Stop RT-1A2B3C4D5E6F error database is locked 261ms
```

No reason, prompt, message, command or path is logged. "No env" exits (§2.1 step 2) write nothing, so a Claude session outside AGK leaves no trace.

## 3. How the TUI reads signals

### 3.1 Data (data.rs)

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignalState { Waiting, Attention }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    pub state: SignalState,
    pub reason: String,      // already redacted by the hook; cut again to 60 on read
    pub at: f64,             // unix seconds
    pub source: String,      // "claude", "claude/<agent>", "codex", "hermes", "agk"
}
```

- `RuntimeRecord` (data.rs l.75) gains `#[serde(default)] signal: Option<Signal>`, `#[serde(default)] seen_at: Option<f64>` and `#[serde(default)] signal_stamp: Option<(String, f64)>` (`signal_source`, `signal_at` even when `signal` is NULL; Health uses it, §7.3).
- `load_runtimes` (l.753) selects `signal`, `signal_reason`, `signal_at`, `signal_source`, `seen_at` with the existing optional-column pattern (`NULL AS signal` when absent). No new query and no new connection: the columns ride on the per-second read that already runs on the blocking pool.
- `signal` is `Some` only for `waiting` or `attention` with a non-NULL `signal_at`. Any other value is ignored (forward compatibility).
- `load_archived` (l.693) leaves the fields at their defaults. Archived rows never show a signal.
- `apply_pane_facts` (l.2356) is unchanged: it keeps rewriting `status`, and never touches `signal`.
- Snapshot equality (`set_snapshot`, model.rs l.984) now includes the signal fields, so a signal change sets `dirty` through the existing path.

### 3.2 Seen marks and local input (model.rs)

`App` (model.rs l.696) gains:

```rust
pub seen: HashMap<String /*runtime id*/, f64>,     // local seen marks, applied at once
pub input_at: HashMap<String /*rmux name*/, f64>,   // last key AGK sent to that session
pub alerted: HashMap<String /*runtime id*/, f64>,   // signal_at already alerted (§6)
```

`seen_at(runtime) = max(runtime.seen_at, app.seen[id])`. `input_at` is set by `send_typed` and the key-forwarding path in main.rs whenever a send succeeds (wall-clock seconds).

The first key delivered after a `waiting` signal also persists the answer: `note_input` pushes `(id, now)` to `App::answered`, and the event loop queues a `ClearAnswered` job (data.rs `clear_answered`, same bounded lock wait as §5.3):

```sql
UPDATE runtime_sessions SET signal=NULL, signal_reason=NULL, signal_at=?now, signal_source='agk'
 WHERE id=? AND signal='waiting' AND COALESCE(signal_at,0) <= ?now
```

Claude fires nothing when a permission prompt is dismissed with Esc (no Stop on interrupt, no PostToolUse), and an approved long tool keeps `waiting` until PostToolUse; without this write a second instance, an AGK restart and the snapshot would show a stale ◆.

### 3.3 One classifier

`row_state` (model.rs l.656) keeps its meaning for `status`. A new pure function decides the signal part:

```rust
pub fn signal_state(runtime: &RuntimeRecord, seen_at: f64, input_at: f64) -> Option<RowState>
```

| condition (first match) | kind | word |
|---|---|---|
| `signal` is `None`, or `!runtime.live` | – | `None` (the row uses `status`) |
| `Waiting` and `input_at > at` | – | `None` (answered from AGK; the hook will clear it) |
| `Waiting` | NeedsYou | `asks: {reason}` |
| `Attention`, reason starts with `failed`, unread (`at > seen_at` and `at > input_at`) | NeedsYou | `{reason}, unread` |
| `Attention`, reason starts with `failed`, read | Failed | `{reason}` |
| `Attention`, unread | NeedsYou | `{reason}, unread` (so `done, unread`) |
| `Attention`, read | Idle | `your turn` (or `your turn · {n} tasks running`) |

- `App::row_state_of` (l.856): pending mark, then `signal_state`, then `row_state`.
- `count_states` (l.2034) becomes `App::recount(&self) -> Counts`, using `signal_state` then `row_state` (pending marks still excluded, as in step 2). It runs in `set_snapshot` when it returns true, and whenever `seen`, `input_at` or a row's signal changes. Counts stay cached; drawing never recomputes them.
- `input_at` is in-memory, but an answer typed through AGK is written back (§3.2), so a second instance sees the question cleared at its next refresh. An answer typed outside AGK (a plain `rmux attach`) still waits for the hook (PostToolUse, or UserPromptSubmit).

### 3.4 Unread marker by timestamp

"Unread" is exactly `signal.at > seen_at` for an `attention` signal (owner decision O1: unread is defined by turn-end signals, not by any pane output). A `waiting` signal is never "read": it stays ◆ until answered.

## 4. Drawing the signals

### 4.1 Session rows (ui.rs `session_item`, l.720)

- Glyph ◆ in `warning` for NeedsYou (unchanged mapping, `state_color`, ui.rs l.709). With 16 ANSI colours, when `warning` and `error` reduce to the same colour (the light themes' dark amber lands on red), `warning` becomes Yellow (LightYellow beside LightRed), so amber state never reads as failure (theme.rs `resolve`).
- Line 2: `{kind} · {project} · {word}`. For NeedsYou the word span is styled `warning` (screen 2: `claude · dusty · ` muted, `asks: allow Bash(git push)?` warn). The selection fill overrides it, as for every span on a selected row (screen 1).
- The age column of a NeedsYou row is the age of `signal.at` (how long it has waited), not of `last_activity`. Screen 1 `2m`.
- The name of a NeedsYou row is `text` even when the row would otherwise be muted (idle).
- One-line rows (`row_lines = 1`): for NeedsYou the facts span is `{project} · {word}` when it fits, else `{word}` alone (kind and project give way first); the name yields up to half the room, and the word is cut last, at its end. The word is `warning`. Other rows keep `{kind} · {project} · {word}` cut from the end.
- Archive rows are unchanged.

### 4.2 Header counts (ui.rs `header_right`, l.296)

Unchanged code; it now receives real counts. `◆ N needs you` in warn first (words form), `◆ N` in the compact and narrow forms (screen 7), and it is absent when N is 0. The header keeps the counts while typing and while the list is hidden (`z`), so a new question is still noticed (proposal, "Hide the list while typing").

### 4.3 Palette "Needs you" group (input.rs `build_palette_items`, l.394)

- Built from `row_state_of`, so local seen and input marks apply.
- Sorted by `signal.at` ascending: the longest wait first. Label `◆ {display name} · {word}`, the ◆ drawn as its own `warning` span, right column the age of `signal.at`.
- Executing a row is `PaletteCommand::Session(id)` (unchanged): live → typing, which also marks it seen (§5).
- Screen 4: with the fixture of §11.1 the group is first and holds `◆ Ship Dusty 1.2 release notes · asks: allow Bash(git push)?   2m`.

### 4.4 Pane header

When the selected session is NeedsYou, the pane header's right side gains `◆ asks`, `◆ failed` (an unread turn end whose reason starts with `failed`) or `◆ done` in warn before the preview size. Nothing else in the pane changes: the provider's own dialog is the detail.

## 5. Space jump and seen

### 5.1 Space

New `Cmd::NextNeedsYou`, keys `space`, hint `next ◆`, sheet `Jump to the next session that needs you, wrapping`, ctx `SESSIONS | PROJECTS | LIBRARY | ARCHIVE`, rank 1, placed in `KEYMAP` (keymap.rs l.119) right after `Cmd::Open "⏎" "type"`, so the stable sort keeps `⏎ type   space next ◆   n new` (screen 1). In TYPING, Space goes to the agent; in overlays it keeps its meaning (types a space, saves in Settings).

Pure function in model.rs:

```rust
pub enum Jump { To(usize), NoneWaiting, HiddenByFilter(usize) }
pub fn next_needing_you(app: &App) -> Jump
```

- Candidates are the rows of `filtered_sessions()` (l.1477) whose `row_state_of` is NeedsYou, in list order. The first candidate after `selected` wins, wrapping to the top. With exactly one candidate and the selection on it, it stays (status `{name} is the only one`).
- From Projects, Library or the Archive, Space first switches to Sessions (`set_view`, keeping `last_session`), then jumps.
- `NoneWaiting`: status `No session needs you`.
- `HiddenByFilter(n)`: no candidate in the filtered list, but `n` in the unfiltered one: status `{n} need you outside the filter · esc clears it`.
- Space only selects. It does not enter typing (⏎ does), so a jump never sends keys anywhere.

**Hint visibility.** `Binding` gains `when: When` (`Always`, `NeedsYou`); only `NextNeedsYou` uses `NeedsYou`. `draw_hint_line` (ui.rs l.383) drops bindings whose `when` is `NeedsYou` while `app.counts.needs_you == 0`, so the hint never offers a jump to nothing. The key sheet always lists it.

### 5.2 When a session counts as seen

A session is marked seen (`app.seen[id] = now`) when:

1. AGK enters TYPING on it (⏎, a click, the palette, a pending session opening);
2. it is the TYPING session when a refresh brings a newer `attention` signal (the person is looking at it; screen 2 shows `your turn` on the typed-into row);
3. it stays selected in Sessions LIST, with its preview visible, for `SEEN_DWELL = 2 s`, **and** the person is present: a key or mouse event reached AGK in the last 60 s. The dwell is checked in the main loop next to the minute tick, from in-memory state only.

A new seen mark sets `dirty`, bumps `App.generation` (palette cache) and queues `JobKind::MarkSeen { id, at }`.

### 5.3 Persisting seen (data.rs, jobs.rs)

```rust
pub fn write_seen(runtime_db: &Path, id: &str, at: f64) -> Result<()>
```

- Opens `runtime.db` read-write (`SQLITE_OPEN_READ_WRITE | SQLITE_OPEN_NO_MUTEX`, never `CREATE`) with a clock-bounded busy handler (`LOCK_WAIT`, 200 ms since the first try of a lock; SQLite's own `busy_timeout(250 ms)` adds up planned sleeps that each overshoot on a loaded Mac and measured about 315 ms), then `UPDATE runtime_sessions SET seen_at=MAX(COALESCE(seen_at,0), ?1) WHERE id=?2`.
- A missing `seen_at` column (Python migration not run yet) is a quiet no-op.
- Runs only on the job runner. One `MarkSeen` per id at a time; a newer mark for a busy id replaces the queued value.
- Failure is logged (`log_event`) and the local mark stays, so the screen is right on this instance either way.
- The registry read (`open_read_only`) uses the same bounded handler, so a refresh that meets a hook's commit waits briefly on the blocking worker instead of failing and falling back to unmanaged rows.
- This is the TUI's first write to runtime.db (owner decision O5). Sharing the mark means a second AGK instance (a phone over SSH) sees the session as read too.

## 6. Bell or notification, off by default

### 6.1 Preference

`Preferences` (theme.rs l.1287) gains `alert: AlertMode` (`Off` default, `Bell`, `Notification`). tui.conf key `alert = off | bell | notification`; `parse` (l.1449) accepts the three words case-insensitively and ignores anything else; `save_to` (l.1402) writes it only when it is not `off`, like `host_label`. Older builds ignore the key.

### 6.2 Settings row

`SettingsRow` (model.rs l.130) gains `Alert`, after `ResizeSession`, in the Sessions group: label `Alert on ◆`, choices `Off  Bell  Notification` (screen 6). ←→ changes it live; ⏎ saves; Esc reverts (step-2 rules). Under it, one faint line: `rings when a session starts needing you; never for the one you are typing into`.

### 6.3 When and what

After each applied refresh (main.rs, next to `set_snapshot`, l.~876), the pure function

```rust
pub fn alert_due(app: &App, previous_ids_alerted: &HashMap<String, f64>) -> Option<Alert>
```

collects rows that are NeedsYou now, whose `signal.at` is newer than `app.alerted[id]`, and that are not the TYPING session. Every such row is recorded in `app.alerted` whatever the mode, so turning the alert on later never replays old signals. The first snapshot after start (cached or fresh) only seeds `app.alerted` and never alerts.

| mode | output |
|---|---|
| Off | nothing |
| Bell | `\x07` once, whatever the number of rows |
| Notification | OSC 9: `\x1b]9;AGK · {display name} needs you\x07`, or `AGK · {n} sessions need you` for several. Inside RMUX or tmux (`RMUX` or `TMUX` set) the sequence is wrapped for passthrough: `\x1bPtmux;` + the sequence with every ESC doubled + `\x1b\\` (`allow-passthrough on` is set in rmux/rmux.conf). |

- The text never contains the reason, so a command never shows on a lock screen.
- The bytes go through `terminal::emit` (terminal.rs l.~375), after the frame is drawn, never inside `terminal.draw`. Neither sequence moves the cursor, so the ratatui buffer stays valid.
- Off by default, because a Discord route for alerts already exists (proposal).

## 7. Data age and Health

### 7.1 Freshness state (model.rs)

```rust
pub enum DataSource { None, Cached { saved_at: f64 }, Fresh { at: Instant } }
```

`App.data` starts as `None` or `Cached` (§8) and becomes `Fresh { at }` each time a refresh job finishes successfully, whether or not the snapshot changed (main.rs l.~860, where `refresh_failures = 0`).

### 7.2 The `data Ns` badge

- `data_age(app, now) -> Option<String>`: `Cached` → `Some(age(saved_at))` (`data 4m`); `Fresh` older than `DATA_LATE = 3 s` → `Some("{s}s")`, then `age()` units past 60 s; otherwise `None`.
- Drawn in `warning` at the right end of the hint line (screen 7 `data 3s`), after the transient status or the context note, which are cut first. It shows in every context, TYPING included, because late data matters most there.
- **Redraw:** the main loop computes the badge text each pass (cheap, in-memory) and sets `dirty` only when it differs from the last drawn one. So an on-time AGK never redraws for it, and a late one redraws at most once per second while the badge is visible.

### 7.3 Health counters (Settings › Health, screen 6)

`App.health: HealthCounters`:

```rust
pub struct LatencyWindow { samples: VecDeque<(Instant, Duration)> }  // at most 128
impl LatencyWindow { pub fn push(&mut self, at: Instant, took: Duration); pub fn slowest(&self, now: Instant) -> Option<Duration>; } // last 60 s
pub struct HealthCounters {
    pub key_to_pane: LatencyWindow,  // event read -> send_text returned
    pub frame: LatencyWindow,        // terminal.draw duration
    pub dropped_keys: u64,           // keys AGK could not deliver
    pub recovered_at: Option<Instant>,
}
```

- **key to pane:** the main loop records `Instant::now()` when it reads an event batch (main.rs l.~1088). `send_typed` (l.2672) and the single-key send push `read_at.elapsed()` after a successful send.
- **frame:** the duration of `terminal.draw` (l.~1072).
- **dropped keys:** incremented by the number of characters (or 1 per key) in each "not delivered" path of `send_typed` and the key path.
- **RMUX:** from `refresh_failures` and `recovered_at` (set in `main` after a recovery, l.~386).
- Counters are updated on events. Nothing samples them on a timer.

Health lines, in this order, before the existing Host line (ui.rs `settings_lines`, l.2299, Health block at l.~2442):

```
Health
  Data      1s old   RMUX linked   key to pane 9 ms   frame 4 ms   dropped keys 0
  Signals   claude 2m ago · codex never · hermes 1h ago
  Host      CPU 44%   RAM 79%   disk 24%   read only while this page is open
  Library   read 2m ago · 141 items · 0 warnings
  Tokens    …                       (unchanged from step 2)
  Profiles  …                       (unchanged, only when present)
  Warnings  …                       (unchanged)
  agk-tui 0.1.0 · sessions keep running when AGK quits
```

| field | words |
|---|---|
| Data | `{age} old` (Fresh), `cached · {age} old` (Cached), `not read yet` (None) |
| RMUX | `linked`; `retrying · {n} failures` while `refresh_failures > 0`; `reconnected {age} ago` for 60 s after a recovery |
| key to pane | slowest in the last minute, `{n} ms`; `—` before any typing |
| frame | slowest in the last minute, `{n} ms` |
| dropped keys | count since start |
| Signals | per provider (`claude`, `codex`, `hermes`): the newest `signal_stamp` among rows whose source starts with that name, as `{age} ago`; `never` when none. This is how the owner sees that a hook is installed and firing. When the columns do not exist yet: `not checked`. |

The line wraps at its separators on a compact screen (existing compact rule, ui.rs l.~2470). On a wide screen a value that does not fit (RMUX `retrying · 3 failures` or `reconnected 10s ago` with a cached age) wraps at its `   ` separators onto a second line under the value column; no fact is cut. While Settings is open, the footer worker's metric updates already set `dirty`; the Health values are read at draw time from memory.

## 8. Instant first frame

### 8.1 Where and what

- **File:** `~/.agentik/agk-tui/snapshot-{environment}.json`. Directory 0700, file 0600 (it names sessions, folders and titles).
- **Content:**

```json
{ "version": 1, "saved_at": 1765000000.0, "environment": "agentik", "host": "OLED",
  "selected_id": "RT-…", "snapshot": { /* RegistrySnapshot, serde */ } }
```

  `RegistrySnapshot` is already `Serialize`/`Deserialize` (data.rs l.~313). `warnings` are emptied before saving. Pane facts, branches, the Library and the archive are not saved.

### 8.2 Writing (jobs.rs)

- `JobKind::SaveSnapshot { seq }`, queued after an applied refresh that changed the snapshot, at most once per 15 s, and once more when AGK quits normally (a bounded 200 ms write on the blocking pool; skipped if it does not finish).
- Temporary file plus rename in the same directory, no fsync (it is a cache). The newest `seq` wins, as for SavePreferences.

### 8.3 Reading and the staleness rule

`main` (main.rs l.352) changes:

1. Load preferences (unchanged).
2. `snapshot_cache::load(path, environment, now)`: read and parse the file (a few ms, before the screen exists). Use it only if `version == 1`, `environment` matches, and `now - saved_at <= 24 h`. Anything else (missing, corrupt, foreign, older than a day) is ignored; corrupt files are logged.
3. `connect_rmux` (unchanged).
4. `App::new`, then `app.set_snapshot(cached.snapshot)` with `app.data = Cached { saved_at }` and the selection restored by `selected_id`.
5. Enter the screen and draw immediately. The awaited `refresh` call (l.369) is removed.
6. `run` starts with `refresh_requested = true`, so the first background refresh starts on the first loop pass. When it lands, `app.data = Fresh`, and the badge disappears.

While `app.data` is not `Fresh`:

- the hint line shows `data {age}` in warn (cached) or the list shows one muted line `Reading sessions…` (no cache), with an empty pane (never `offline`: RMUX is linked, AGK has not read yet);
- row liveness and signals are the saved ones, honestly aged by the badge;
- session actions that depend on live truth (⏎, `x`, `r`, `a`, `R`, Space, the palette's session rows) are refused with the status `Still reading sessions…` (`Still reading…` when the hint line is too short to show it whole). Navigation, the palette, Settings and quitting work. In practice this lasts for one refresh, 1 to 2 s.
- No alert fires (§6.3).

## 9. MCP status source

### 9.1 Source

AGK still does not probe MCP servers. The one source of real results on these Macs is Claude Code's MCP log cache: every Claude Code session writes `mcp-logs-{server}/{ISO time}.jsonl` under `~/Library/Caches/claude-cli-nodejs/{project slug}/` (macOS; `$XDG_CACHE_HOME/claude-cli-nodejs` or `~/.cache/claude-cli-nodejs` on Linux). Lines are JSON with `debug` or `error` and `timestamp`. On OLED there were 8 950 such files from the last two days. The format is not documented (owner decision O3). Without it, every server keeps `not checked`.

Lifecycle lines read, last match wins within the newest file of a server:

| line starts with | outcome |
|---|---|
| `"debug":"Successfully connected` | Connected |
| `"debug":"Authentication required`, `"debug":"Skipping connection (cached needs-auth)`, `"error":"McpClientRegistrationDeferredError` | NeedsAuth |
| `"debug":"Connection failed`, `"debug":"Connection timeout`, `"debug":"Failed to connect` | Failed |

`Server stderr:` lines and every other line are ignored. Nothing but the outcome and the timestamp is kept.

### 9.2 Reader (data.rs)

```rust
pub struct McpReport { pub outcome: McpOutcome, pub at: f64, pub source: &'static str /* "Claude Code" */ }
pub enum McpOutcome { Connected, NeedsAuth, Failed }
pub fn load_mcp_reports(cache_root: &Path, now: f64, budget: Duration) -> (HashMap<String, McpReport>, Option<String /*warning*/>)
```

- `RegistryPaths` gains `claude_mcp_logs`.
- Runs inside `load_library` (Library job only, never the per-second refresh; B1 keeps guarding this).
- Project folders whose mtime is older than 7 days are skipped. At most 300 folders are listed.
- For each `mcp-logs-*` folder the newest file is chosen by name (the names are timestamps), so no `stat` per file. The newest across projects wins per server.
- Only the last 32 KiB of that one file per server is read.
- A 400 ms budget; when it runs out, the reports found so far are kept and the warning `MCP status read was cut short` joins the Library warnings.
- Name match: the folder suffix equals the server name with every character outside `[A-Za-z0-9_-]` replaced by `-` (`claude.ai Gmail` → `claude-ai-Gmail`). M1 pins this with fixtures of both forms.
- `CapabilityRecord` gains `#[serde(default)] report: Option<McpReport>`, filled after the merge. The secrets guard (`public_mcp_record_has_no_place_for_secret_configuration`) still holds: the report has no text.

### 9.3 Display

`mcp_display(record, now) -> (StateKind, String)` (model.rs l.425):

| condition (first match) | glyph | word (row) | detail Status |
|---|---|---|---|
| raw `disabled` | ⊘ muted | `disabled` | `disabled` |
| Composio `setup-required` | ✕ err | `needs sign-in` | unchanged |
| report Failed, newer than 7 d | ✕ err | `failed {age}` | `failed {age} ago · reported by Claude Code` |
| report NeedsAuth, newer than 7 d | ✕ warn | `needs sign-in` | `needs sign-in · reported by Claude Code {age} ago` |
| report Connected, newer than 7 d | ● ok | `connected {age}` | `connected {age} ago · reported by Claude Code` |
| Composio `connected` | ○ muted | `signed in` | unchanged |
| otherwise | ○ muted | `not checked` (faint) | `not checked` |

- Sort (`mcp_rank`, l.435): failed, then needs sign-in, then by name, disabled last ("failing first", screen 5).
- The muted note under the detail becomes: `AGK does not probe servers. Status is the last connection Claude Code logged on this Mac. Codex and Hermes report nothing yet, so a server only they use reads "not checked".`
- A report applies to the server whatever agent uses it; the detail names Claude Code as the reporter, so a server listed for Codex only but connected in a Claude session reads honestly.

## 10. Keymap, hint lines and tui.conf

| change | binding |
|---|---|
| add | `Cmd::NextNeedsYou`, `space`, hint `next ◆`, sheet `Jump to the next session that needs you, wrapping`, ctx SESSIONS \| PROJECTS \| LIBRARY \| ARCHIVE, rank 1, `when: NeedsYou` (hint only) |
| add | `Cmd::Change` in SETTINGS covers the `Alert on ◆` row (no new binding; `in_settings_row` returns true for it) |
| keep | every step-2 binding and hint |

Hint lines after step 3 (only the changes):

| context | hints |
|---|---|
| LIST, Sessions, someone needs you | `⏎ type   space next ◆   n new   r title   a auto-title   x close   / filter   ctrl-p commands   ? keys` (screen 1) |
| LIST, Sessions, nobody needs you | step 2 unchanged |
| LIST, Sessions, compact, someone needs you | `⏎ type  space next ◆  n new` (screen 7), right side `data 3s` when late |
| any | right end: `data {age}` in warn when late or cached (§7.2) |

tui.conf gains `alert` (§6.1). Every older key still loads; a file written by step 3 still loads in step 2 (the key is skipped).

## 11. Tests

All Rust tests use ratatui `TestBackend` and the step-2 fixture (`test_app_redesign`, ui.rs l.3942). No snapshot crate is added. The gate is `scripts/test.sh` (cargo fmt, clippy `-D warnings`, cargo test, pytest).

### 11.1 Fixture additions

- **Ship Dusty 1.2 release notes** (claude, dusty, live): `signal = Waiting`, reason `allow Bash(git push)?`, `at = clock - 120`, source `claude`. This is the screen-1 row.
- **Fix Stripe webhook retries** (claude, mbc-api, live): `signal = Attention`, reason `done`, `at = clock - 5`. Read (`seen_at = clock`) in the typing screen; unread in screen 2b.
- One non-live row with a stale `Waiting` signal (must not show ◆).
- `signal_stamp`: claude `clock - 120`, hermes `clock - 3600`, codex none.
- `App.data = Fresh { at: now - 1 s }`; for screen 7, `now - 3 s`.
- `App.health`: key-to-pane samples 4 ms and 9 ms, frame 4 ms, `dropped_keys = 0`.
- **Library MCP reports:** 3 Connected (`clock - 180`), 1 Failed (`clock - 300`), 1 NeedsAuth, the rest none; one Connected report older than 7 days (must read `not checked`).
- **Cached first frame:** a `CachedSnapshot` of the same runtimes with `saved_at = clock - 240`.
- Preferences: `alert = off` (default).

### 11.2 Screens × 2 sizes × 2 themes

`redesign_screens_render` (ui.rs) gains and changes screens. Shared assertions A1–A8 apply to every render. New A9: every `◆` cell is drawn in the theme's `warning` colour, and `◆` appears only in screens whose fixture has a live NeedsYou row.

| screen | state | checks at 120x30 | checks at 48x27 |
|---|---|---|---|
| 1 home (signals) | Sessions, Ship Dusty selected | header right starts with `◆ 1 needs you` (warn). The Ship Dusty row has `◆`, age `2m`, line 2 contains `asks: allow Bash(git push)?`. The hint row is `LIST  ⏎ type   space next ◆   n new …`. | header `◆ 1  ● …  ○ …`; the row keeps `◆` and `asks:` cut with `…`; hint `⏎ type  space next ◆  n new` |
| 1b home, nobody waiting | the two signals cleared | no `◆` anywhere, no `space next ◆`, no `needs you` | same |
| 2 typing | TYPING into Fix Stripe (read) | the Fix Stripe row reads `your turn` with `○`. The Ship Dusty row reads `asks: allow Bash(git push)?` with the reason in warn. Header `◆ 1 needs you`. | list hidden by the compact rule; header `◆ 1` |
| 2b unread | Sessions, Fix Stripe unread, Ship Dusty selected | Fix Stripe reads `done, unread` with `◆`; header `◆ 2 needs you` | same |
| 4 palette | empty query | the first group label is `Needs you`; its row is `◆ Ship Dusty 1.2 release notes · asks: allow Bash(git push)?` with `2m` at the right edge; `This session · …` follows | label cut with `…`, age kept |
| 5 library, MCP | `View::Mcp` | the first row is the failed server, `✕ … failed 5m`. Connected rows read `connected 3m` with a green `●`. The old report reads `not checked`. The detail of a connected server says `reported by Claude Code`. | rows keep glyph, name, word |
| 6 settings | `,` from Sessions | the Sessions group ends with `Alert on ◆` and `Off  Bell  Notification`. `s`: Health starts with `Data` (`1s old`, `RMUX linked`, `key to pane 9 ms`, `frame 4 ms`, `dropped keys 0`), then `Signals` (`claude 2m ago · codex never · hermes 1h ago`), then `Host`. | each Health value wraps at its separators, never inside a word |
| 7 compact | 48x27 Sessions, data 3 s late | (120x30: right end of the hint row is `data 3s` in warn) | header `agk   Sessions ›   ◆ 1  ● …  ○ …`; hint row `LIST  ⏎ type  space next ◆  n new` and `data 3s` at the right in warn |
| 9 first frame, cached | `App.data = Cached` | rows from the cache; the hint row ends with `data 4m` in warn; no `Refresh failed` text | same |
| 9b first frame, no cache | empty snapshot, `App.data = None` | the list shows `Reading sessions…` in muted; the header shows no counts | same |

Snapshot text files of every render go to `docs/redesign-2026-12/snapshots-step3/`, written by the ignored test `write_step3_snapshots` when `AGK_WRITE_SNAPSHOTS=<dir>` is set (`cargo test -- --ignored write_step3_snapshots`), in the layout of `snapshots-step2/`.

The step-2 assertions "no row contains `◆` or `Needs you`" (ui.rs l.~4366, l.~4475) move to screen 1b and to a palette render of the 1b state. They stay true there.

### 11.3 Focused tests

| id | test name | file | proves |
|---|---|---|---|
| W1 | `signal_columns_are_read_when_present_and_absent_on_a_legacy_schema` | tests/data_registry.rs | `load_runtimes` fills `signal`, `seen_at`, `signal_stamp`; a schema without the columns loads with `None`; unknown signal values are ignored; archived rows carry none |
| W2 | `waiting_needs_you_until_answered_here_or_cleared` | model.rs | `signal_state` table for Waiting, including `input_at > at` |
| W3 | `attention_is_needs_you_until_seen_then_your_turn` | model.rs | unread and read, `done` and `failed: …` |
| W4 | `signals_on_sessions_that_are_not_live_are_ignored` | model.rs | a stale signal on a dead row is not ◆ and not counted |
| W5 | `header_counts_follow_signals_seen_marks_and_input` | model.rs | `recount` after a seen mark, an input mark and a refresh |
| W6 | `needs_you_rows_show_the_signal_age_and_a_warn_reason` | ui.rs | age of `signal.at`; the reason span is warn on an unselected row; one-line rows too |
| W7 | `palette_needs_you_group_lists_the_longest_waiting_first` | input.rs | order, label and age; replaces the second half of H1 |
| W8 | `pane_facts_never_overwrite_a_signal` | data.rs | `apply_pane_facts` changes `status` and leaves `signal` alone |
| Q1 | `space_jumps_to_the_next_session_needing_you_and_wraps` | input.rs | list order, wrap, the single-candidate case, from Projects and Library |
| Q2 | `space_with_nobody_waiting_only_says_so` | input.rs | status `No session needs you`, selection unchanged |
| Q3 | `space_reports_sessions_hidden_by_the_filter` | input.rs | `HiddenByFilter` status |
| Q4 | `space_hint_appears_only_when_someone_needs_you` | ui.rs | hint row with and without a NeedsYou row; the key sheet always lists it |
| Q5 | `space_types_inside_overlays_and_typing` | input.rs | Space in the launcher Name field, the palette and TYPING is not a jump |
| U1 | `entering_typing_marks_the_session_seen_and_persists_it_off_the_loop` | main.rs | local mark set at once; a `MarkSeen` job queued, not awaited |
| U2 | `selection_dwell_marks_seen_only_when_the_user_is_present` | main.rs | 2 s dwell with an input in the last minute; no mark without one |
| U3 | `seen_marks_are_written_with_a_busy_timeout_and_never_block` | tests/data_registry.rs | `write_seen` (200 ms clock-bounded lock wait) on a locked database returns an error within 300 ms; on a legacy schema it is a no-op; `MAX` keeps the newer mark |
| U4 | `the_typing_session_reads_its_own_turn_end_at_once` | main.rs | rule 2 of §5.2 |
| BL1 | `alerts_are_off_by_default_and_round_trip_in_tui_conf` | theme.rs | `alert` parse, save only when not off, unknown values ignored |
| BL2 | `alert_fires_once_per_new_needs_you_and_never_for_the_typing_session` | main.rs | `alert_due` with two refreshes, the TYPING session, coalescing |
| BL3 | `first_snapshot_never_alerts` | main.rs | cached and fresh first snapshots only seed `alerted` |
| BL4 | `notification_sequence_is_wrapped_for_rmux_and_carries_no_reason` | terminal.rs | OSC 9 bytes plain and wrapped; the reason text is absent |
| BL5 | `settings_alert_row_changes_live_and_reverts` | input.rs | ←→, ⏎ and Esc on `Alert on ◆` |
| HC1 | `data_badge_shows_only_when_late_or_cached` | ui.rs | `data_age` table: fresh 1 s → none, 3 s → `3s`, cached → `4m`, none → none |
| HC2 | `badge_redraws_only_when_its_text_changes` | main.rs | the dirty rule of §7.2 as a pure function |
| HC3 | `latency_windows_keep_the_slowest_of_the_last_minute` | model.rs | `LatencyWindow` push, expiry, capacity |
| HC4 | `undelivered_keys_are_counted` | main.rs | both "not delivered" paths increment `dropped_keys` |
| HC5 | `health_names_the_last_hook_per_provider` | ui.rs | `Signals` words: ages, `never`, `not checked` |
| HC6 | `health_rmux_word_follows_failures_and_recovery` | ui.rs | `linked`, `retrying · 2 failures`, `reconnected 10s ago` |
| F1 | `cached_snapshot_round_trips_and_rejects_stale_or_foreign_files` | main.rs | version, environment, 24 h rule, corrupt file, 0600 mode |
| F2 | `first_frame_draws_the_cached_snapshot_with_its_age` | ui.rs | screen 9 contents |
| F3 | `session_actions_wait_for_the_first_fresh_snapshot` | input.rs | ⏎ x r a R Space and palette session rows set `Still reading sessions…` |
| F4 | `snapshot_is_saved_off_the_input_loop_at_most_every_fifteen_seconds` | main.rs | save throttle and seq rule, with a fake clock |
| F5 | `startup_draws_before_the_first_registry_read` | main.rs | the startup plan (a pure `startup_steps()` list) has no registry read before the first draw; `run` starts with a refresh requested |
| M1 | `mcp_reports_come_from_the_newest_claude_log_per_server` | tests/data_registry.rs | fixture cache with two projects; newest file wins; lifecycle lines classify; `Server stderr` ignored; both name forms match |
| M2 | `mcp_report_reader_is_bounded_and_skips_old_projects` | tests/data_registry.rs | 7-day folder skip, 300-folder cap, 32 KiB tail, budget warning |
| M3 | `mcp_rows_show_reported_status_or_not_checked` | ui.rs | rewrite of B4 with the §9.3 table; no green glyph without a Connected report |
| M4 | `mcp_reports_hold_no_log_text` | tests/data_registry.rs | the serialised `CapabilityRecord` contains only outcome, time and source |
| K8 | `hint_lines_match_the_step_three_screens` | keymap.rs | the §10 table, with and without NeedsYou |
| K1 | `keymap_matches_dispatch` (extended) | input.rs | `NextNeedsYou` |
| P5 | `preferences_round_trip_through_the_real_file_format` (extended) | theme.rs | `alert`; a file with `theme=midnight` and `alert=bell` round-trips, and *a_legacy_preference_file_loads_without_the_new_keys* still passes |

Python, new file `tests/test_agk_signal.py` (imports the script as a module for the pure functions, and runs it as a subprocess for the end-to-end and timing tests, with `HOME`, `AGK_RUNTIME_DB`, `AGK_SIGNAL_LOG` and `AGK_RMUX_BIN` pointed at `tmp_path`):

| id | test | proves |
|---|---|---|
| Y1 | `test_claude_permission_request_writes_waiting_with_a_short_reason` | `allow Bash(git push)?` from `git push origin main --tags`; `signal_source = claude` |
| Y2 | `test_permission_prompt_notification_never_overwrites_a_precise_reason` | Notification after PermissionRequest keeps the reason; alone it writes `allow a tool?` |
| Y3 | `test_stop_writes_attention_and_ignores_an_active_stop_hook` | `done`, `done · 2 tasks running`, `stop_hook_active` → no write |
| Y4 | `test_stop_failure_names_the_error_kind` | `failed: rate limit` |
| Y5 | `test_prompt_submit_session_start_and_end_clear_any_signal` | the three clears |
| Y6 | `test_post_tool_use_clears_only_its_own_agents_question` | subagent PostToolUse leaves the main agent's waiting; the main agent's clears it; nothing to clear means no write (no write lock taken) |
| Y7 | `test_an_older_event_never_overwrites_a_newer_one` | set at t=10 then clear at t=9 → kept; clear at t=10 then set at t=9 → stays clear |
| Y8 | `test_runtime_id_maps_first_then_native_session_then_rmux_pane` | the three mappings with a fake `rmux` script on PATH; an archived row never matches |
| Y9 | `test_outside_agk_nothing_is_opened_and_exit_is_zero` | no env → the database file is not opened (its mtime and the log are unchanged), stdout and stderr empty, exit 0 |
| Y10 | `test_bad_input_never_prints_and_always_exits_zero` | empty stdin, non-JSON, a JSON list, wrong field types, a missing database, a directory in place of the database |
| Y11 | `test_a_locked_database_is_given_up_within_the_budget` | an exclusive lock held by the test: exit 0 in under 0.5 s, one `error database is locked` log line |
| Y12 | `test_hook_runs_under_100_ms` | median of 7 subprocess runs that write is under 100 ms; median of 7 no-env runs under 60 ms. Skipped when `AGK_SKIP_TIMING=1` (slow CI) |
| Y13 | `test_missing_signal_columns_are_added_once` | a step-2 schema gains the five columns and the write lands |
| Y14 | `test_reasons_are_redacted_and_bounded` | token, password, bearer, long hex and base64 runs, control characters, 60-character cut; the log never contains a reason |
| Y15 | `test_hooks_doc_snippets_call_the_script_and_cannot_block` | every JSON and YAML block in `HOOKS.md` parses; every command names `agk_signal.py` with a known provider; Claude and Codex entries are `async: true` and end with `exit 0`; Hermes commands are absolute and set no `fail_closed` |
| Y16 | `test_codex_events_map_like_claude` | PermissionRequest, PostToolUse, UserPromptSubmit, Stop, Interrupt, SessionStart, SessionEnd |
| Y17 | `test_hermes_events_map_by_session_id_without_env` | `on_human_input_request` kinds, `on_human_input_resolved` (clarify, sudo), `post_approval_response`, `pre_llm_call`, `on_session_end` outcomes, with no `AGK_RUNTIME_ID` |
| Y18 | `test_explain_prints_one_decision_line` | `--explain` is the only mode that writes to stdout |
| Y19 | `test_a_nested_agent_never_writes_to_the_parent_sessions_row` | a payload with another `session_id` under the parent's `AGK_RUNTIME_ID` or `RMUX_PANE` (SessionStart, Stop, SessionEnd, UserPromptSubmit, PermissionRequest) writes nothing: `foreign-session`, logged for sets only; the parent's own events still land |
| Y20 | `test_clear_or_resume_in_the_pane_relinks_the_row` | SessionStart `clear` relinks (`signal_session`), `startup` does not; `native_session` kept; the relinked id maps without env; a row with no recorded session keeps the event |
| Y21 | `test_dry_run_decides_without_writing` | `--dry-run` prints row and decision; database bytes and log unchanged |
| Y22 | `test_soft_permission_notice_never_replaces_a_question_written_in_between` | a PermissionRequest injected between the soft set's read and write is kept |
| Y23 | `test_clears_outside_agk_rows_never_ask_rmux_or_log` | in a non-AGK RMUX pane a clear with nothing to clear runs no RMUX and logs nothing; a set still asks and logs `no-row` once |

Python, `tests/test_agk_control.py` additions:

| test | proves |
|---|---|
| `test_registry_migration_adds_signal_columns` | `_migrate` adds the five columns, idempotently |
| `test_create_and_restart_pass_the_runtime_id_to_rmux` | the fake runtime records `-e AGK_RUNTIME_ID=RT-…` on create; `set-environment` before a respawn |
| `test_archive_terminate_restore_and_restart_clear_the_signal` | each path leaves `signal` NULL |
| `test_reconcile_never_touches_signal_columns` | a `waiting` row keeps its signal while `status` follows pane activity |
| `test_status_and_info_show_the_effective_state` | `agk status` prints `waiting`; `agk info` has the `Signal` line |

Registry check (`tests/test_controls_registry.py`):
- `_tables` reads `## A.` to `## L.`; `_defined_ids` also reads `STEP3-SPEC.md` §11.3.
- R3 `test_every_control_has_a_step_three_home`: every data row of tables A–K has a non-empty "After step 3" cell; table L numbers are 138–150.
- R2 is unchanged and now covers the step-3 IDs (W, Q, U, BL, HC, F, M, K8, P5, Y).

### 11.4 CONTROLS.md updates

- **A new column, "After step 3"**, after "After step 2" in tables A–K. It reads `Same` except:

| # | After step 3 | Test |
|---|---|---|
| 12 | Key sheet also lists `space` | K8 |
| 62 | Health gains Data, RMUX, key to pane, frame, dropped keys and Signals | HC3, HC5, HC6, screen 6 |
| 70 | MCP rows carry the reported status | M1, M3 |
| 80 | The empty palette starts with "Needs you" when a session needs you | W7, screen 4 |
| 110 | The transient status shares the right side with the `data Ns` badge | HC1 |
| 112 | Health also holds the event counters | HC3 |
| 115 | ◆ from provider hooks via runtime.db signals | W2, W3, screen 1 |
| 122 | Compact header and hint carry `◆ N` and `space next ◆` | screen 7 |
| 123 | Also: the badge redraws only when its text changes; seen marks and snapshot saves on the job runner | HC2, U1, F4 |

- **Table J** gains `alert (off, bell, notification)`: n/a, n/a, n/a, **New**, default off; tests BL1, P5.
- **New table L. Step 3 controls**, columns `# | Control | After step 3 | Test | Clicked (step 3)`:

| # | Control | After step 3 | Test |
|---|---|---|---|
| 138 | Space | next session that needs you, wrapping; says so when none | Q1, Q2, Q3, Q5 |
| 139 | ◆ glyph and reason on line 2 | from a live session's `waiting` or unread `attention` signal | W2, W3, W4, W6 |
| 140 | `◆ N needs you` in the header | cached counts with seen and input marks | W5 |
| 141 | Unread marker (`done, unread` → `your turn`) | seen by typing, by dwell while present, shared through runtime.db | U1, U2, U3, U4 |
| 142 | Settings `Alert on ◆` (Off, Bell, Notification) | off by default | BL1, BL2, BL3, BL4, BL5 |
| 143 | `data Ns` badge | warn, only when late or cached | HC1, HC2 |
| 144 | Health counters | Data, RMUX, key to pane, frame, dropped keys, Signals | HC3, HC4, HC5, HC6 |
| 145 | Instant first frame | cached snapshot with its age; actions wait for fresh data | F1, F2, F3, F5 |
| 146 | Snapshot save | job runner, at most every 15 s | F4 |
| 147 | MCP reported status | Claude Code log cache, else `not checked` | M1, M2, M3, M4 |
| 148 | Provider hooks (`agk_signal.py`) | Claude, Codex and Hermes events to runtime.db | Y1–Y18 |
| 149 | `agk signal` | manual dispatch of the hook command | Y18 |
| 150 | Signals cleared on archive, close, restore and restart | Python registry | `test_archive_terminate_restore_and_restart_clear_the_signal` |

(Y1–Y18 is written as the separate IDs in the Test cell so R2 can check each.)

- **Count check:** "Rows 1–150". Nothing is removed in step 3.

## 12. Click-through on a built binary

Run against `target/release/agk-tui` from `cargo build --release -p agk-tui`. Nothing is installed. Everything runs in a throwaway RMUX server with its own `HOME` and `RMUX_TMPDIR`, never the user's server, sessions, tui.conf, runtime.db or control.db. The sandbox path must be short (RMUX socket paths over about 100 bytes fail with "File name too long"). Every `agk`, `rmux` or hook command is preceded by the guard:

```sh
set -euo pipefail
SANDBOX=$(mktemp -d /private/tmp/claude-501/agks3.XXXX)
export HOME=$SANDBOX/home RMUX_TMPDIR=$SANDBOX/r AGK_HOST_LABEL=SANDBOX
guard() { [ "$HOME" = "$SANDBOX/home" ] && [ "$RMUX_TMPDIR" = "$SANDBOX/r" ] || { echo "not in sandbox"; exit 1; }; }
guard; mkdir -p "$HOME/.config/agk" "$RMUX_TMPDIR" "$HOME/Projects/demo/.git"
printf 'theme=midnight\nrefresh_ms=250\n' > "$HOME/.config/agk/tui.conf"
guard; rmux new-session -d -s zz-hub -x 120 -y 30 "$PWD/target/release/agk-tui"
```

Signals are driven with synthetic payloads, never a real provider (the sandbox has no credentials):

```sh
guard; AGK_RUNTIME_ID=$ID "$PWD/scripts/agk_signal.py" claude <<<'{"hook_event_name":"PermissionRequest","session_id":"x","tool_name":"Bash","tool_input":{"command":"git push origin main"}}'
```

1. Create `zz-probe` with `n t ⏎`. Send PermissionRequest for its id: within 1 s the row shows ◆, `asks: allow Bash(git push)?`, the header `◆ 1 needs you`, the hint `space next ◆`.
2. Select another row, press Space: the selection lands on `zz-probe`. Press Space again with one candidate: the status says so.
3. Send PostToolUse: ◆ leaves. Send Stop: `done, unread` with ◆. Wait 2 s on the row after a key: it reads `your turn` and `seen_at` is set in the sandbox runtime.db.
4. Settings › Alert on ◆ → Bell, ⏎: tui.conf has `alert=bell`. A new Stop on an unselected session rings: `rmux display-message -p -t zz-hub '#{window_bell_flag}'` reads 1. With Notification, the passthrough bytes are checked by BL4, not here.
5. Make data late: `guard`, then stop the sandbox server only (`kill -STOP $(rmux display-message -p '#{pid}')`, its pid read through the guarded `RMUX_TMPDIR`) for 5 s, then `kill -CONT`. The hint shows `data 3s`, `data 4s`, then clears after the next refresh; Health reads `RMUX retrying · n failures`, then `linked`.
6. Quit with `q q`, start again: the first frame shows the cached rows with `data …s`, then fresh data.
7. `s`: Health shows Data, RMUX, key to pane, frame, dropped keys, Signals (`claude {age} ago`).
8. Library › MCP with a fixture cache under `$HOME/Library/Caches/claude-cli-nodejs`: connected, failed and not-checked rows.
9. Repeat 1–3 and 7 at 48x27 (`rmux resize-window -t zz-hub -x 48 -y 27`).
10. At the end: `guard`, kill only the `zz-*` sessions in that server; the server ends with its last session; remove `$SANDBOX`. Never `rmux kill-server`.

The "Clicked (step 3)" column of table L records the date and result. The owner installs the hooks (§2.6) on each Mac after merge and repeats steps 1–3 with a real Claude, Codex and Hermes session.

## 13. Riskiest parts

1. **Hook ordering under `async`.** Async hooks can finish out of order: a PostToolUse clear could land after the Stop that followed it. The `signal_at` guard on hook start time (§2.3), with clears stamping the time too, makes the last event win (Y7). If a provider ever starts hooks out of event order, a signal could be dropped or kept one event too long; the next event repairs it.
2. **A question answered, then a long tool.** Claude fires nothing between "permission granted" and the end of the tool, nor when a prompt is dismissed with Esc. An answer typed through AGK clears `waiting` in runtime.db at once (§3.2), so every instance and the next start agree. Answering outside AGK (a plain `rmux attach`) leaves ◆ until PostToolUse or the next UserPromptSubmit. The write assumes a key sent to a waiting session answers it; a stray key that does not leaves the question cleared until the provider asks again.
3. **Hermes mapping.** Hooks may run in the gateway without the pane environment, so mapping depends on `session_id` being linked to the runtime row; Hermes rotates `session_id` on compression. Until AGK relinks, Hermes signals for that session are silently dropped (logged as `no-row`). Health's `Signals hermes … ago` makes a dead pipe visible.
4. **SQLite contention.** runtime.db uses the rollback journal. The hook gives up after 250 ms on a lock and loses that one event (logged). `agk` commands hold the write lock only between statement and commit, but a long Python transaction would drop signals. The TUI's `seen_at` and answered-question writes, and its registry read, wait at most 200 ms by the clock (§5.3), on the job runner or the blocking worker. Switching runtime.db to WAL would remove most contention but changes every reader; it is not part of step 3.
5. **Payload drift.** Claude Code adds events and fields often (34 events at 2.1.337). `classify` reads every field defensively and ignores the unknown. A renamed field silently stops one signal; Y1–Y17 pin today's shapes, and the Health `Signals` line shows when a provider goes quiet.
6. **Stale first frame.** The cached snapshot can show sessions that ended and signals that were answered. The warn badge, the action refusal (§8.3) and the 24 h limit bound the harm to one refresh.
7. **Undocumented MCP cache.** The Claude Code log layout may change without notice. The reader is bounded, keeps only outcomes, and falls back to `not checked`; a format change makes rows honest-but-unknown, never wrong-green, because only an explicit "Successfully connected" line produces green.
8. **Alerts inside RMUX.** OSC 9 needs passthrough and a terminal that implements it (iTerm2, Ghostty, WezTerm, kitty). Elsewhere the notification is silently dropped; the bell is the fallback the owner can pick. Off by default.
9. **Seen by dwell.** "Present" is inferred from input in the last minute; a person who glances at the screen without touching the keyboard leaves the row unread, and one who walks away right after a key may mark a turn-end as read. The palette and Space still find every waiting question, which is never marked read.
10. **Nested agents.** A `claude -p`, `codex exec` or SDK agent started inside an AGK pane inherits its environment. The `session_id` check (§2.2) drops its events once the row records the pane's provider session, which Claude rows always do (`--session-id`). Remaining gaps: a Codex row not linked yet cannot tell its own events from a nested run's; a nested `claude -p --resume` fires SessionStart `resume` and relinks the row to the nested session until the pane's own Claude next starts or resumes; Hermes is not checked at all, so a nested Hermes agent (or a delegated subagent firing session hooks) can write to the pane's row. Y19 and Y20 pin today's behaviour.

## 14. Owner decisions and deviations

| id | item | proposal | step 3 |
|---|---|---|---|
| O1 | Meaning of "unread" | "unread marker by timestamp", "done, unread" | an `attention` (turn end) signal newer than the session's `seen_at`; plain pane output does not make a row unread |
| O2 | Alert default and content | optional bell or notification, off by default | off; Bell or OSC 9 notification; the notification never carries the reason |
| O3 | MCP status source | "an MCP status source, or 'not checked' everywhere" | Claude Code's MCP log cache (undocumented); declining it keeps `not checked` everywhere with no other change |
| O4 | Live RMUX sessions AGK did not create | n/a | no registry row, so no ◆; a later step could key signals by RMUX name |
| O5 | Where `seen_at` lives | n/a | runtime.db, written by the TUI on the job runner (its first write there), shared by every AGK instance on the Mac; the alternative is a per-instance file under `~/.agentik/agk-tui/` |
| O6 | Installing hooks | n/a | the lead merges §2.6 into each provider's config after review; Codex needs `/hooks` trust, Hermes needs consent per profile |
| D1 | Screen 6 Health | `Data 1s old  RMUX linked  key to pane 9 ms  frame 4 ms  dropped keys 0` | kept, plus a `Signals` line naming the last hook per provider |
| D2 | `data Ns` | amber only when the background snapshot is late | also shown for a cached first frame (`data 4m`) |
| D3 | Waiting vs attention | both "needs you" | `waiting` is ◆ until answered; `attention` is ◆ only while unread, then `your turn` (screen 2) |
| D4 | Space context | LIST | Sessions, Projects, Library and Archive (switches to Sessions first) |
| D5 | Codex and Hermes equivalents | "Codex and Hermes equivalents" | Codex lifecycle hooks (`hooks.json`); Hermes shell hooks (`config.yaml`); OpenCode needs a JavaScript plugin and is left out |
