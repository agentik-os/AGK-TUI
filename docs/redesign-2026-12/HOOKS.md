# Provider hooks for AGK signals

AGK shows ◆ ("needs you") only when a provider hook reports it. The hook command is `scripts/agk_signal.py`, installed by `install.sh` to `~/.local/lib/agk-terminal/scripts/agk_signal.py`. This page holds the exact configuration for each provider. Nothing here is applied automatically: the owner merges it into each provider's config after review (STEP3-SPEC §2.6, owner decision O6).

## What the hook does

- Reads the provider's hook JSON on stdin, decides what it means (STEP3-SPEC §2.4), finds the AGK session it runs in and writes `waiting` or `attention` plus a short reason into `~/.agentik/runtime.db`, or clears it.
- Finds the session by `AGK_RUNTIME_ID` (set by AGK in every session it creates or restarts), then by the provider's `session_id`, then by asking RMUX which session `RMUX_PANE` belongs to.
- Ignores agents nested in a session. A `claude -p`, `codex exec` or SDK agent started from inside an AGK pane inherits `AGK_RUNTIME_ID` and `RMUX_PANE`, but its hook payload carries its own `session_id`. When the row already records a different provider session, the event is dropped (logged as `foreign-session` for sets only). The exception is a Claude or Codex `SessionStart` with `source` `clear` or `resume`: that is the pane's own provider after `/clear` or `/resume`, and it relinks the row (`signal_session`; `native_session`, the conversation AGK launched, is kept). Hermes is not checked (see Hermes below).
- Always exits 0, never prints, stops itself after 2 s and gives up on a locked database after 250 ms. A median run takes about 40 to 60 ms.
- Does nothing outside an AGK session. The Claude and Codex commands below skip Python entirely when neither `AGK_RUNTIME_ID` nor `RMUX_PANE` is set.
- Logs one line per write, per lost set (`no-row`, `foreign-session`) or error to `~/.agentik/logs/agk-signal.log` (rotated at 256 KiB). A clear that finds nothing is not logged, and in an RMUX pane that is not an AGK session a clear does not even ask RMUX unless some row holds a signal. Reasons, prompts, commands and paths are never logged.

Manual check, without a provider:

```sh
agk signal claude --dry-run <<<'{"hook_event_name":"Stop","session_id":"x"}'
```

`--dry-run` prints the decision and the row it maps to as one JSON line, opens `runtime.db` read-only and writes nothing, so it is safe inside any AGK or RMUX pane. `--explain` prints the same line but **writes the decision for real**: run inside an AGK session (or any RMUX pane that maps to one) it sets ◆ on that row. Use `--explain` only with `AGK_RUNTIME_DB` pointed at a scratch copy, or from a shell outside RMUX, where it reports `"outcome": "no-env"`. These two flags are the only modes that write to stdout.

## Claude Code

Merge into `~/.claude/settings.json` under `"hooks"`, keeping existing entries (append these objects to the arrays that already exist). Every hook is `async: true`, so Claude never waits for it and its exit code can never block the agent. `UserPromptSubmit`, `Stop` and `StopFailure` take no matcher.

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

What each event does:

| event | effect |
|---|---|
| `PermissionRequest` | ◆ `asks: allow Bash(git push)?` (a short tool summary, redacted, at most 60 characters) |
| `Notification` `permission_prompt` | ◆ `asks: allow a tool?`, only when no precise question is already set |
| `Notification` `elicitation_dialog`, `elicitation_url_dialog`, `agent_needs_input` | ◆ `asks: answer an MCP form`, `open a sign-in link`, `input needed` |
| `Stop` | `done, unread` until seen, then `your turn` (nothing while another stop hook keeps the turn going) |
| `StopFailure` | `failed: rate limit` and similar |
| `UserPromptSubmit`, `SessionStart`, `SessionEnd` | clear |
| `PostToolUse`, `PostToolUseFailure` | clear a question from the same agent (a subagent's tool never clears the main agent's question) |

Notes:
- Omitting `matcher` runs the hook for every tool or type. `PostToolUse` fires on every tool call; the shell test makes it free outside RMUX, and inside AGK the script reads before it writes, so most calls take no write lock.
- Claude Code does not enforce `timeout` on async hooks; the script's own 2 s deadline bounds it.
- `"$HOME"` is expanded by the hook shell. The trailing `exit 0` keeps the hook's status 0 even when the script is not installed.
- `PreToolUse` is not used: it fires before the permission check, so it cannot tell that a question was answered.

## Codex

Codex 0.174 reads `~/.codex/hooks.json` (hooks are on by default). Codex trusts hooks by hash: after adding these, open the Codex CLI once and trust each new hook with `/hooks`.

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

- `SessionEnd` and `Interrupt` default to 1 s and accept at most 3; the hook is async, so the value only bounds a synchronous fallback.
- Codex `Stop` treats plain stdout as invalid and expects JSON; the script prints nothing, which Codex documents as success.
- Events: `PermissionRequest` sets ◆ `asks: allow …?`; `PostToolUse` clears the question; `Stop` sets `done`; `UserPromptSubmit`, `Interrupt`, `SessionStart` and `SessionEnd` clear.

## Hermes

Hermes 0.23.6 shell hooks go in the `hooks:` block of `~/.hermes/config.yaml`, and the same block in each profile that runs AGK sessions (`~/.hermes/profiles/unlock-agent/config.yaml` for Unlock Agent; the OpenRouter profile when there is one). Hermes runs the command with `shlex.split` and no shell, so the path must be absolute and cannot use `$HOME`. Replace `YOU` with the macOS user name of that Mac (for example `/Users/agentikos/...` on AGK); `~` does not work here.

```yaml
hooks:
  on_human_input_request:
    - command: "/Users/YOU/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  on_human_input_resolved:
    - command: "/Users/YOU/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  post_approval_response:
    - command: "/Users/YOU/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  on_session_prompt_settled:
    - command: "/Users/YOU/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  pre_llm_call:
    - command: "/Users/YOU/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  on_session_end:
    - command: "/Users/YOU/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
  on_session_finalize:
    - command: "/Users/YOU/.local/lib/agk-terminal/scripts/agk_signal.py hermes"
      timeout: 5
```

- Hermes has no async option; the script's own budget applies (median 40 to 60 ms, hard stop at 2 s). Hermes fails open on any non-zero exit or timeout.
- `fail_closed` is not set: it only applies to `pre_tool_call`, which is not used.
- Consent: each `(event, command)` pair needs Hermes consent once per profile (seven pairs, including `on_human_input_resolved`). Run a foreground `hermes chat` and accept, or add the pairs to that profile's `shell-hooks-allowlist.json`, then check with `hermes hooks list` and `hermes hooks doctor`.
- `pre_llm_call` stdout is injected into the model's context; the script prints nothing, which Hermes treats as a silent no-op.
- A Hermes agent may run inside the gateway, whose environment is not the pane's. The hook then finds the session by `session_id`, once AGK has linked it. Hermes rotates `session_id` on compression; until AGK relinks, those signals are logged as `no-row`. Settings › Health › Signals shows when Hermes last reported.
- Hermes events are not checked against the row's session id: Hermes rotates `session_id` on compression and runs delegated subagents in-process, so a nested Hermes agent started from inside an AGK pane could still write to that pane's row. Rare in practice; noted as a risk in STEP3-SPEC §13.
- Events: `on_human_input_request` sets ◆ (`approve a command`, `answer a question`, `sudo password`); `on_human_input_resolved` clears it once the wait ends, for every kind and on every surface (local CLI, TUI, gateway); `post_approval_response` and `on_session_prompt_settled` also clear the question; `pre_llm_call` and `on_session_finalize` clear; `on_session_end` sets `done` or `failed`, or clears when interrupted.

## Other providers

- **OpenCode** has JavaScript plugins, not command hooks. A plugin is out of scope for step 3, so OpenCode sessions never show ◆ (Health reads no OpenCode line).
- **Terminal** sessions have no provider and never show ◆.
- **OpenRouter** and **Unlock Agent** sessions run Hermes and use the Hermes hooks of their profile.

## After applying

1. Start a Claude session from AGK, ask it to run a command that needs approval: within a second the row shows ◆ and `asks: allow Bash(…)?`.
2. Approve it: ◆ leaves at once when you typed the answer through AGK (AGK clears the question in runtime.db, so every instance sees it), or when the tool finishes if you answered elsewhere.
3. When the turn ends the row reads `done, unread`, then `your turn` once you have looked at it.
4. Settings › Health › Signals reads `claude {age} ago`. `never` means the hook has not fired; check `~/.agentik/logs/agk-signal.log`.
