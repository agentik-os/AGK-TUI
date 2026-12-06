#!/usr/bin/env python3
"""AGK signal hook: provider hook payload in, needs-you signal in runtime.db.

Called by Claude Code, Codex and Hermes hooks with the hook JSON on stdin:

    agk_signal.py claude|codex|hermes [--explain] [--dry-run]

Rules (STEP3-SPEC §2): standard library only, never imports agk_control,
always exits 0, never writes to stdout or stderr (except --explain and
--dry-run), gives up within its own deadline, and does nothing outside an AGK
session. --dry-run opens runtime.db read-only and writes nothing.
"""

from __future__ import annotations

import json
import os
import re
import signal
import sqlite3
import subprocess
import sys
import time

PROVIDERS = ("claude", "codex", "hermes")
MAX_STDIN = 4 << 20
DEADLINE_S = 2
DB_TIMEOUT_S = 0.25
RMUX_TIMEOUT_S = 0.3
LOG_LIMIT = 256 * 1024
REASON_MAX = 60

# Same list as agk_control.RuntimeRegistry._migrate; added here only when a
# column is missing (the Python migration has not run yet).
SIGNAL_COLUMNS = {
    "signal": "TEXT",
    "signal_reason": "TEXT",
    "signal_at": "REAL",
    "signal_source": "TEXT",
    "seen_at": "REAL",
    "signal_session": "TEXT",
}

# SessionStart sources that move a pane's own provider to another session id
# (/clear, /resume). Only these relink a row whose session id differs.
RELINK_SOURCES = {"clear", "resume"}

_SECRET_RE = re.compile(
    r"(?i)(token|secret|password|passwd|bearer|authorization|api[-_]?key)[^\s=:]*[=: ]+(?:bearer\s+)?\S+"
)
_LONG_RUN_RE = re.compile(r"[A-Za-z0-9+/=]{24,}")
_CONTROL_RE = re.compile(r"[\x00-\x1f\x7f-\x9f]")


# --------------------------------------------------------------------------
# Pure helpers


def redact(text: str) -> str:
    """Drop control characters, hide secrets and long tokens, cut to 60."""
    text = _CONTROL_RE.sub("", str(text))
    text = _SECRET_RE.sub("‹redacted›", text)
    text = _LONG_RUN_RE.sub("…", text)
    text = " ".join(text.split())
    if len(text) > REASON_MAX:
        text = text[: REASON_MAX - 1].rstrip() + "…"
    return text


def _str(value: object) -> str | None:
    return value if isinstance(value, str) else None


def _dict(value: object) -> dict:
    return value if isinstance(value, dict) else {}


def _basename(path: str) -> str:
    return path.rstrip("/").rsplit("/", 1)[-1] or path


def _host(url: str) -> str:
    rest = url.split("://", 1)[-1]
    host = rest.split("/", 1)[0].split("?", 1)[0]
    return host.rsplit("@", 1)[-1] or url


def summarize_tool(tool_name: object, tool_input: object) -> str:
    """A short, display-safe summary of the tool a question is about."""
    name = _str(tool_name) or ""
    data = _dict(tool_input)
    if name == "Bash":
        command = data.get("command")
        if isinstance(command, list):
            command = " ".join(part for part in command if isinstance(part, str))
        if isinstance(command, str) and command.strip():
            words = command.split()[:2]
            return f"Bash({' '.join(words)})"
        return "Bash"
    if name in {"Edit", "Write", "MultiEdit", "NotebookEdit"}:
        path = _str(data.get("file_path")) or _str(data.get("notebook_path"))
        return f"{name}({_basename(path)})" if path else name
    if name == "WebFetch":
        url = _str(data.get("url"))
        return f"WebFetch({_host(url)})" if url else name
    if name.startswith("mcp__"):
        parts = name.split("__")
        if len(parts) >= 3 and parts[1] and parts[2]:
            return f"{parts[1]}.{'__'.join(parts[2:])}"
    description = _str(data.get("description"))
    if description and description.strip():
        return description.strip()
    if name in {"shell", "exec", "exec_command", "local_shell"}:
        command = data.get("command")
        if isinstance(command, list):
            command = " ".join(part for part in command if isinstance(part, str))
        if isinstance(command, str) and command.strip():
            return f"{name}({' '.join(command.split()[:2])})"
    return name or "a tool"


def _error_words(error: str) -> str:
    known = {"rate_limit": "rate limit", "server_error": "server error"}
    return known.get(error, error.replace("_", " "))


def source_of(provider: str, payload: dict) -> str:
    if provider == "claude":
        agent = _str(payload.get("agent_id"))
        return f"claude/{agent}" if agent else "claude"
    return provider


def classify(provider: str, payload: object):
    """Decide what a hook event means. Pure; unknown input returns None.

    Decisions: ("set", state, reason), ("set_soft", state, reason) (only when
    the row is not already waiting), ("clear_any",), ("clear_waiting",).
    """
    if not isinstance(payload, dict):
        return None
    event = _str(payload.get("hook_event_name"))
    if not event:
        return None
    if provider == "claude":
        return _classify_claude(event, payload)
    if provider == "codex":
        return _classify_codex(event, payload)
    if provider == "hermes":
        return _classify_hermes(event, payload)
    return None


def _stop_reason(payload: dict) -> str:
    tasks = payload.get("background_tasks")
    if isinstance(tasks, list) and tasks:
        return f"done · {len(tasks)} tasks running"
    if isinstance(tasks, dict) and tasks:
        return f"done · {len(tasks)} tasks running"
    return "done"


def _classify_claude(event: str, payload: dict):
    if event == "PermissionRequest":
        if "tool_name" in payload and not isinstance(payload["tool_name"], str):
            return None
        summary = summarize_tool(payload.get("tool_name"), payload.get("tool_input"))
        return ("set", "waiting", redact(f"allow {summary}?"))
    if event == "Notification":
        kind = _str(payload.get("notification_type"))
        if kind == "permission_prompt":
            return ("set_soft", "waiting", "allow a tool?")
        if kind == "elicitation_dialog":
            return ("set", "waiting", "answer an MCP form")
        if kind == "elicitation_url_dialog":
            return ("set", "waiting", "open a sign-in link")
        if kind == "agent_needs_input":
            return ("set", "waiting", "input needed")
        return None
    if event == "Stop":
        active = payload.get("stop_hook_active")
        if active is True:
            return None
        if active is not None and not isinstance(active, bool):
            return None
        return ("set", "attention", _stop_reason(payload))
    if event == "StopFailure":
        if "error" in payload and not isinstance(payload["error"], str):
            return None
        error = _str(payload.get("error"))
        words = _error_words(error) if error else "error"
        return ("set", "attention", redact(f"failed: {words}"))
    if event in {"UserPromptSubmit", "SessionStart", "SessionEnd"}:
        return ("clear_any",)
    if event in {"PostToolUse", "PostToolUseFailure"}:
        return ("clear_waiting",)
    return None


def _classify_codex(event: str, payload: dict):
    if event == "PermissionRequest":
        if "tool_name" in payload and not isinstance(payload["tool_name"], str):
            return None
        summary = summarize_tool(payload.get("tool_name"), payload.get("tool_input"))
        return ("set", "waiting", redact(f"allow {summary}?"))
    if event == "PostToolUse":
        return ("clear_waiting",)
    if event in {"UserPromptSubmit", "Interrupt", "SessionStart", "SessionEnd"}:
        return ("clear_any",)
    if event == "Stop":
        active = payload.get("stop_hook_active")
        if active is True:
            return None
        if active is not None and not isinstance(active, bool):
            return None
        return ("set", "attention", "done")
    return None


HERMES_INPUT_KINDS = {
    "approval": "approve a command",
    "clarify": "answer a question",
    "sudo": "sudo password",
}


def _classify_hermes(event: str, payload: dict):
    extra = _dict(payload.get("extra"))
    if event == "on_human_input_request":
        kind = _str(extra.get("kind"))
        return ("set", "waiting", HERMES_INPUT_KINDS.get(kind or "", "input needed"))
    if event in {"on_human_input_resolved", "post_approval_response",
                 "on_session_prompt_settled"}:
        return ("clear_waiting",)
    if event in {"pre_llm_call", "on_session_finalize"}:
        return ("clear_any",)
    if event == "on_session_end":
        if extra.get("interrupted") is True:
            return ("clear_any",)
        if extra.get("failed") is True:
            return ("set", "attention", "failed")
        return ("set", "attention", "done")
    return None


# --------------------------------------------------------------------------
# Database


def ensure_columns(conn: sqlite3.Connection) -> None:
    for name, sql_type in SIGNAL_COLUMNS.items():
        try:
            conn.execute(f"ALTER TABLE runtime_sessions ADD COLUMN {name} {sql_type}")
        except sqlite3.OperationalError:
            pass


def rmux_session_of(pane: str, env: dict) -> str | None:
    binary = env.get("AGK_RMUX_BIN") or "rmux"
    try:
        result = subprocess.run(
            [binary, "display-message", "-p", "-t", pane, "#{session_name}"],
            capture_output=True, text=True, timeout=RMUX_TIMEOUT_S, check=False,
            stdin=subprocess.DEVNULL,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    name = result.stdout.strip()
    return name if result.returncode == 0 and name else None


def table_columns(conn: sqlite3.Connection) -> set[str]:
    return {row[1] for row in conn.execute("PRAGMA table_info(runtime_sessions)")}


def _session_columns(columns: set[str]) -> list[str]:
    return [name for name in ("native_session", "hermes_session", "signal_session")
            if name in columns]


def ownership(provider: str, payload: dict, known: set[str]) -> str:
    """Does this hook's provider session belong to an env-mapped row?

    'own', 'relink' (SessionStart after /clear or /resume) or 'foreign' (a
    nested `claude -p`, `codex exec` or SDK agent that inherited the pane's
    environment). Hermes is not checked: its session id rotates on
    compression and its subagents run in-process (STEP3-SPEC §13).
    """
    session_id = _str(payload.get("session_id"))
    if provider == "hermes" or not session_id or not known or session_id in known:
        return "own"
    if payload.get("hook_event_name") == "SessionStart" and payload.get("source") in RELINK_SOURCES:
        return "relink"
    return "foreign"


def nothing_to_clear(conn: sqlite3.Connection, decision, source: str, columns: set[str]) -> bool:
    """True when no live row holds a signal this clear could remove."""
    if "signal" not in columns:
        return True
    if decision[0] == "clear_waiting":
        row = conn.execute(
            "SELECT 1 FROM runtime_sessions WHERE archived_at IS NULL"
            " AND signal='waiting' AND signal_source=? LIMIT 1", (source,),
        ).fetchone()
    else:
        row = conn.execute(
            "SELECT 1 FROM runtime_sessions WHERE archived_at IS NULL"
            " AND signal IS NOT NULL LIMIT 1",
        ).fetchone()
    return row is None


def locate(conn: sqlite3.Connection, env: dict, payload: dict, provider: str = "claude",
           decision=("set",), columns: set[str] | None = None) -> tuple[str | None, str]:
    """Runtime id for this hook and a note.

    Tries the env id, then the provider session id, then the pane. An
    env- or pane-mapped row whose recorded provider session differs from the
    payload's is not this hook's ('foreign-session'), except a SessionStart
    after /clear or /resume ('relink'). The pane fallback costs an RMUX call,
    so a clear runs it only when some row holds a signal to clear.
    """
    columns = table_columns(conn) if columns is None else columns
    session_columns = _session_columns(columns)
    select = ", ".join(["id", *session_columns])
    foreign = False

    def judge(row) -> tuple[str | None, str]:
        nonlocal foreign
        known = {value for value in row[1:] if isinstance(value, str) and value}
        verdict = ownership(provider, payload, known)
        if verdict == "foreign":
            foreign = True
            return None, ""
        return row[0], "relink" if verdict == "relink" else ""

    runtime_id = env.get("AGK_RUNTIME_ID")
    if runtime_id:
        row = conn.execute(
            f"SELECT {select} FROM runtime_sessions WHERE id=? AND archived_at IS NULL",
            (runtime_id,),
        ).fetchone()
        if row:
            found, note = judge(row)
            if found:
                return found, note
    session_id = _str(payload.get("session_id"))
    if session_id and session_columns:
        where = " OR ".join(f"{name}=?" for name in session_columns)
        row = conn.execute(
            f"SELECT id FROM runtime_sessions WHERE archived_at IS NULL AND ({where}) LIMIT 1",
            (session_id,) * len(session_columns),
        ).fetchone()
        if row:
            return row[0], ""
    pane = env.get("RMUX_PANE")
    if pane and not foreign:
        if decision[0] in {"clear_any", "clear_waiting"} and nothing_to_clear(
                conn, decision, source_of(provider, payload), columns):
            return None, "nothing-to-clear"
        name = rmux_session_of(pane, env)
        if name:
            row = conn.execute(
                f"SELECT {select} FROM runtime_sessions WHERE rmux_session=? AND archived_at IS NULL",
                (name,),
            ).fetchone()
            if row:
                found, note = judge(row)
                if found:
                    return found, note
    return None, "foreign-session" if foreign else ""


def relink(conn: sqlite3.Connection, runtime_id: str, session_id: str) -> None:
    conn.execute("UPDATE runtime_sessions SET signal_session=? WHERE id=?", (session_id, runtime_id))


def apply(conn: sqlite3.Connection, runtime_id: str, decision, at: float, source: str) -> str:
    """Write the decision. Returns the outcome word; '' when nothing changed."""
    current = conn.execute(
        "SELECT signal, signal_source, signal_at FROM runtime_sessions WHERE id=?",
        (runtime_id,),
    ).fetchone()
    if current is None:
        return ""
    signal_now, source_now, at_now = current
    if at_now is not None and float(at_now) > at:
        return ""
    kind = decision[0]
    if kind in {"set", "set_soft"}:
        if kind == "set_soft" and signal_now == "waiting":
            return ""
        # set_soft repeats the waiting test in the UPDATE itself: a precise
        # PermissionRequest landing between the SELECT and here is kept.
        soft = " AND COALESCE(signal, '') <> 'waiting'" if kind == "set_soft" else ""
        state, reason = decision[1], decision[2]
        cursor = conn.execute(
            "UPDATE runtime_sessions SET signal=?1, signal_reason=?2, signal_at=?3, signal_source=?4"
            " WHERE id=?5 AND archived_at IS NULL AND COALESCE(signal_at, 0) <= ?3" + soft,
            (state, reason, at, source, runtime_id),
        )
        return f"set {state}" if cursor.rowcount else ""
    if kind == "clear_any":
        cursor = conn.execute(
            "UPDATE runtime_sessions SET signal=NULL, signal_reason=NULL, signal_at=?1, signal_source=?2"
            " WHERE id=?3 AND COALESCE(signal_at, 0) <= ?1",
            (at, source, runtime_id),
        )
        return "clear_any" if cursor.rowcount else ""
    if kind == "clear_waiting":
        if signal_now != "waiting" or source_now != source:
            return ""
        cursor = conn.execute(
            "UPDATE runtime_sessions SET signal=NULL, signal_reason=NULL, signal_at=?1, signal_source=?2"
            " WHERE id=?3 AND signal='waiting' AND signal_source=?2 AND COALESCE(signal_at, 0) <= ?1",
            (at, source, runtime_id),
        )
        return "clear_waiting" if cursor.rowcount else ""
    return ""


# --------------------------------------------------------------------------
# Log


def log_line(path: str, line: str) -> None:
    try:
        directory = os.path.dirname(path)
        if directory:
            os.makedirs(directory, mode=0o700, exist_ok=True)
        try:
            if os.path.getsize(path) > LOG_LIMIT:
                os.replace(path, path + ".1")
        except OSError:
            pass
        fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
        try:
            os.write(fd, (line + "\n").encode("utf-8", "replace"))
        finally:
            os.close(fd)
    except OSError:
        pass


def _error_text(error: BaseException) -> str:
    if isinstance(error, sqlite3.Error):
        text = str(error).splitlines()[0] if str(error) else type(error).__name__
        return text[:80]
    return type(error).__name__


# --------------------------------------------------------------------------
# Entry


def _quiet_streams() -> None:
    try:
        devnull = open(os.devnull, "w")  # noqa: SIM115 - lives until exit
        sys.stdout = devnull
        sys.stderr = devnull
    except OSError:
        pass


def _read_stdin() -> bytes:
    try:
        return sys.stdin.buffer.read(MAX_STDIN)
    except (OSError, ValueError, AttributeError):
        return b""


def run(argv: list[str], env: dict, dry_run: bool = False) -> dict:
    """Do the work; returns what happened (for --explain and tests).

    `dry_run` decides and maps exactly like a real run but opens runtime.db
    read-only and never writes it or the log.
    """
    raw_now = env.get("AGK_SIGNAL_NOW")
    try:
        t0 = float(raw_now) if raw_now else time.time()
    except ValueError:
        t0 = time.time()
    started = time.monotonic()
    provider = argv[0] if argv else ""
    home = env.get("HOME") or os.path.expanduser("~")
    log_path = env.get("AGK_SIGNAL_LOG") or os.path.join(home, ".agentik/logs/agk-signal.log")
    result = {"provider": provider, "event": None, "decision": None, "row": None, "outcome": "none"}

    if provider not in PROVIDERS:
        _read_stdin()
        result["outcome"] = "unknown-provider"
        return result
    if provider != "hermes" and not env.get("AGK_RUNTIME_ID") and not env.get("RMUX_PANE"):
        _read_stdin()
        result["outcome"] = "no-env"
        return result

    def log(row: str | None, outcome: str) -> None:
        if dry_run:
            return
        took = int((time.monotonic() - started) * 1000)
        log_line(log_path, f"{t0:.3f} pid={os.getpid()} {provider} {result['event'] or '-'} "
                           f"{row or '-'} {outcome} {took}ms")

    raw = _read_stdin()
    try:
        payload = json.loads(raw.decode("utf-8", "replace")) if raw.strip() else None
    except ValueError:
        payload = None
    if not isinstance(payload, dict):
        result["outcome"] = "bad-payload"
        log(None, "bad payload")
        return result
    event = _str(payload.get("hook_event_name"))
    result["event"] = event if event and len(event) <= 64 and event.isidentifier() else None
    decision = classify(provider, payload)
    result["decision"] = list(decision) if decision else None
    if decision is None:
        result["outcome"] = "ignored"
        return result
    db_path = env.get("AGK_RUNTIME_DB") or os.path.join(home, ".agentik/runtime.db")
    if not os.path.isfile(db_path):
        result["outcome"] = "no-db"
        return result
    source = source_of(provider, payload)
    clearing = decision[0] in {"clear_any", "clear_waiting"}
    conn = None
    row_id = None
    try:
        if dry_run:
            conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=DB_TIMEOUT_S,
                                   isolation_level=None)
        else:
            conn = sqlite3.connect(db_path, timeout=DB_TIMEOUT_S, isolation_level=None)
        columns = table_columns(conn)
        if not dry_run and not set(SIGNAL_COLUMNS) <= columns:
            ensure_columns(conn)
            columns = table_columns(conn)
        row_id, note = locate(conn, env, payload, provider, decision, columns)
        result["row"] = row_id
        if row_id is None:
            result["outcome"] = note or "no-row"
            # Clears are frequent (PostToolUse on every tool call) and a miss
            # is normal for them; only a lost set is worth a log line.
            if not clearing and note != "nothing-to-clear":
                log(None, note or "no-row")
            return result
        if dry_run:
            result["outcome"] = f"dry-run {decision[0]}" + (" relink" if note else "")
            return result
        if note == "relink":
            relink(conn, row_id, _str(payload.get("session_id")) or "")
        outcome = apply(conn, row_id, decision, t0, source)
        result["outcome"] = outcome or "unchanged"
        if outcome:
            log(row_id, outcome + (" relink" if note else ""))
        elif note:
            log(row_id, note)
    except Exception as error:  # noqa: BLE001 - the hook must never fail
        result["outcome"] = "error"
        log(row_id, f"error {_error_text(error)}")
    finally:
        if conn is not None:
            try:
                conn.close()
            except sqlite3.Error:
                pass
    return result


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    dry_run = "--dry-run" in args
    explain = "--explain" in args or dry_run
    args = [arg for arg in args if arg not in {"--explain", "--dry-run"}]
    try:
        signal.signal(signal.SIGALRM, lambda *_: os._exit(0))
        signal.alarm(DEADLINE_S)
    except (AttributeError, ValueError, OSError):
        pass
    if not explain:
        _quiet_streams()
    try:
        result = run(args, dict(os.environ), dry_run=dry_run)
        if explain:
            sys.stdout.write(json.dumps(result, ensure_ascii=False, sort_keys=True) + "\n")
            sys.stdout.flush()
    except BaseException:  # noqa: BLE001 - always exit 0
        pass
    return 0


if __name__ == "__main__":
    try:
        main()
    finally:
        os._exit(0)
