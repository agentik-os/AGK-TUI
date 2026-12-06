"""Tests for scripts/agk_signal.py, the provider hook command (STEP3-SPEC §2, Y1-Y18)."""

from __future__ import annotations

import importlib.util
import json
import os
import re
import sqlite3
import statistics
import subprocess
import sys
import threading
import time
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).parents[1]
SCRIPT = ROOT / "scripts" / "agk_signal.py"
HOOKS_DOC = ROOT / "docs" / "redesign-2026-12" / "HOOKS.md"
SPEC = importlib.util.spec_from_file_location("agk_signal_tested", SCRIPT)
assert SPEC and SPEC.loader
sig = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = sig
SPEC.loader.exec_module(sig)

STEP2_SCHEMA = """
CREATE TABLE runtime_sessions (
  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, type TEXT NOT NULL,
  environment TEXT NOT NULL, client TEXT, project TEXT, mission TEXT,
  hermes_session TEXT, rmux_session TEXT NOT NULL UNIQUE, cwd TEXT NOT NULL,
  status TEXT NOT NULL, parent_session_id TEXT,
  created_at REAL NOT NULL, last_activity REAL NOT NULL, archived_at REAL,
  native_session TEXT, hermes_profile TEXT, command_json TEXT NOT NULL DEFAULT '[]',
  exit_code INTEGER, title TEXT, title_source TEXT, title_updated_at REAL,
  title_context_hash TEXT
);
"""


def make_db(path: Path, *, signal_columns: bool = True) -> Path:
    conn = sqlite3.connect(path)
    conn.executescript(STEP2_SCHEMA)
    if signal_columns:
        sig.ensure_columns(conn)
    conn.commit()
    conn.close()
    return path


def add_row(path: Path, runtime_id: str, *, name: str | None = None, native: str | None = None,
            hermes: str | None = None, archived: float | None = None, kind: str = "claude") -> None:
    name = name or runtime_id.lower().replace("rt-", "zz-")
    conn = sqlite3.connect(path)
    conn.execute(
        "INSERT INTO runtime_sessions(id,name,type,environment,rmux_session,cwd,status,"
        "created_at,last_activity,archived_at,native_session,hermes_session)"
        " VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
        (runtime_id, name, kind, "agentik", name, "/tmp", "running", 1.0, 1.0, archived,
         native, hermes),
    )
    conn.commit()
    conn.close()


def row(path: Path, runtime_id: str) -> dict:
    conn = sqlite3.connect(path)
    conn.row_factory = sqlite3.Row
    found = conn.execute("SELECT * FROM runtime_sessions WHERE id=?", (runtime_id,)).fetchone()
    conn.close()
    return dict(found)


@pytest.fixture
def sandbox(tmp_path):
    home = tmp_path / "home"
    (home / ".agentik").mkdir(parents=True)
    db = make_db(home / ".agentik" / "runtime.db")
    add_row(db, "RT-AAAA", native="claude-native-1")
    log = home / ".agentik" / "logs" / "agk-signal.log"
    return {"home": home, "db": db, "log": log, "tmp": tmp_path}


def base_env(sandbox, **extra) -> dict:
    env = {
        "HOME": str(sandbox["home"]),
        "AGK_RUNTIME_DB": str(sandbox["db"]),
        "AGK_SIGNAL_LOG": str(sandbox["log"]),
        "AGK_RMUX_BIN": str(sandbox["tmp"] / "no-rmux"),
        "PATH": os.environ.get("PATH", ""),
    }
    env.update({key: str(value) for key, value in extra.items()})
    return env


def run_hook(provider: str, payload, env: dict, *, explain: bool = False, raw: bytes | None = None):
    data = raw if raw is not None else json.dumps(payload).encode()
    args = [sys.executable, "-I", str(SCRIPT), provider] + (["--explain"] if explain else [])
    return subprocess.run(args, input=data, capture_output=True, env=env, timeout=10)


def fire(sandbox, provider, payload, at, **env_extra):
    """In-process run, faster than a subprocess for the decision tests."""
    env = base_env(sandbox, AGK_SIGNAL_NOW=at, **env_extra)
    stdin = sys.stdin
    sys.stdin = _Stdin(json.dumps(payload).encode())
    try:
        return sig.run([provider], env)
    finally:
        sys.stdin = stdin


class _Stdin:
    def __init__(self, data: bytes):
        import io
        self.buffer = io.BytesIO(data)


def claude(event, **fields):
    """A payload from the pane's own Claude (RT-AAAA runs claude-native-1)."""
    return {"hook_event_name": event, "session_id": "claude-native-1", "cwd": "/tmp", **fields}


# ---------------------------------------------------------------- Y1-Y7


def test_claude_permission_request_writes_waiting_with_a_short_reason(sandbox):
    result = run_hook("claude", claude("PermissionRequest", tool_name="Bash",
                                       tool_input={"command": "git push origin main --tags"}),
                      base_env(sandbox, AGK_RUNTIME_ID="RT-AAAA"))
    assert result.returncode == 0 and result.stdout == b"" and result.stderr == b""
    stored = row(sandbox["db"], "RT-AAAA")
    assert stored["signal"] == "waiting"
    assert stored["signal_reason"] == "allow Bash(git push)?"
    assert stored["signal_source"] == "claude"
    assert stored["signal_at"] > 0
    assert stored["last_activity"] == 1.0


def test_permission_prompt_notification_never_overwrites_a_precise_reason(sandbox):
    env = {"AGK_RUNTIME_ID": "RT-AAAA"}
    fire(sandbox, "claude", claude("PermissionRequest", tool_name="Edit",
                                   tool_input={"file_path": "/src/webhooks.ts"}), 10, **env)
    fire(sandbox, "claude", claude("Notification", notification_type="permission_prompt",
                                   message="Claude needs your permission"), 16, **env)
    assert row(sandbox["db"], "RT-AAAA")["signal_reason"] == "allow Edit(webhooks.ts)?"
    fire(sandbox, "claude", claude("UserPromptSubmit"), 20, **env)
    fire(sandbox, "claude", claude("Notification", notification_type="permission_prompt"), 21, **env)
    stored = row(sandbox["db"], "RT-AAAA")
    assert (stored["signal"], stored["signal_reason"]) == ("waiting", "allow a tool?")
    for kind, reason in (("elicitation_dialog", "answer an MCP form"),
                         ("elicitation_url_dialog", "open a sign-in link"),
                         ("agent_needs_input", "input needed")):
        assert sig.classify("claude", claude("Notification", notification_type=kind)) == (
            "set", "waiting", reason)
    assert sig.classify("claude", claude("Notification", notification_type="idle_prompt")) is None


def test_stop_writes_attention_and_ignores_an_active_stop_hook(sandbox):
    env = {"AGK_RUNTIME_ID": "RT-AAAA"}
    fire(sandbox, "claude", claude("Stop", stop_hook_active=False), 10, **env)
    stored = row(sandbox["db"], "RT-AAAA")
    assert (stored["signal"], stored["signal_reason"]) == ("attention", "done")
    fire(sandbox, "claude", claude("Stop", background_tasks=[{"id": 1}, {"id": 2}]), 11, **env)
    assert row(sandbox["db"], "RT-AAAA")["signal_reason"] == "done · 2 tasks running"
    fire(sandbox, "claude", claude("UserPromptSubmit"), 12, **env)
    result = fire(sandbox, "claude", claude("Stop", stop_hook_active=True), 13, **env)
    assert result["outcome"] == "ignored"
    assert row(sandbox["db"], "RT-AAAA")["signal"] is None


def test_stop_failure_names_the_error_kind():
    assert sig.classify("claude", claude("StopFailure", error="rate_limit")) == (
        "set", "attention", "failed: rate limit")
    assert sig.classify("claude", claude("StopFailure", error="server_error")) == (
        "set", "attention", "failed: server error")
    assert sig.classify("claude", claude("StopFailure", error="max_output_tokens")) == (
        "set", "attention", "failed: max output tokens")
    assert sig.classify("claude", claude("StopFailure", error=42)) is None


def test_prompt_submit_session_start_and_end_clear_any_signal(sandbox):
    env = {"AGK_RUNTIME_ID": "RT-AAAA"}
    at = 10
    for event in ("UserPromptSubmit", "SessionStart", "SessionEnd"):
        fire(sandbox, "claude", claude("Stop"), at, **env)
        assert row(sandbox["db"], "RT-AAAA")["signal"] == "attention"
        fire(sandbox, "claude", claude(event), at + 1, **env)
        stored = row(sandbox["db"], "RT-AAAA")
        assert stored["signal"] is None and stored["signal_reason"] is None
        assert stored["signal_at"] == at + 1 and stored["signal_source"] == "claude"
        at += 2


def test_post_tool_use_clears_only_its_own_agents_question(sandbox):
    env = {"AGK_RUNTIME_ID": "RT-AAAA"}
    fire(sandbox, "claude", claude("PermissionRequest", tool_name="Bash",
                                   tool_input={"command": "make"}), 10, **env)
    fire(sandbox, "claude", claude("PostToolUse", agent_id="sub-7", tool_name="Read"), 11, **env)
    assert row(sandbox["db"], "RT-AAAA")["signal"] == "waiting"
    fire(sandbox, "claude", claude("PostToolUseFailure", tool_name="Bash"), 12, **env)
    stored = row(sandbox["db"], "RT-AAAA")
    assert stored["signal"] is None and stored["signal_at"] == 12
    # Nothing to clear: no write, so the stamp is unchanged and no log line.
    lines_before = sandbox["log"].read_text().count("\n")
    result = fire(sandbox, "claude", claude("PostToolUse", tool_name="Read"), 13, **env)
    assert result["outcome"] == "unchanged"
    assert row(sandbox["db"], "RT-AAAA")["signal_at"] == 12
    assert sandbox["log"].read_text().count("\n") == lines_before
    # A subagent's own question is cleared by that subagent.
    fire(sandbox, "claude", claude("PermissionRequest", agent_id="sub-7", tool_name="Bash",
                                   tool_input={"command": "ls"}), 14, **env)
    assert row(sandbox["db"], "RT-AAAA")["signal_source"] == "claude/sub-7"
    fire(sandbox, "claude", claude("PostToolUse", agent_id="sub-7", tool_name="Bash"), 15, **env)
    assert row(sandbox["db"], "RT-AAAA")["signal"] is None


def test_an_older_event_never_overwrites_a_newer_one(sandbox):
    env = {"AGK_RUNTIME_ID": "RT-AAAA"}
    fire(sandbox, "claude", claude("Stop"), 10, **env)
    fire(sandbox, "claude", claude("UserPromptSubmit"), 9, **env)
    assert row(sandbox["db"], "RT-AAAA")["signal"] == "attention"
    fire(sandbox, "claude", claude("UserPromptSubmit"), 20, **env)
    fire(sandbox, "claude", claude("Stop"), 19, **env)
    stored = row(sandbox["db"], "RT-AAAA")
    assert stored["signal"] is None and stored["signal_at"] == 20


# ---------------------------------------------------------------- Y8-Y13


def test_runtime_id_maps_first_then_native_session_then_rmux_pane(sandbox):
    db = sandbox["db"]
    add_row(db, "RT-BBBB", name="zz-pane")
    add_row(db, "RT-OLD", name="zz-old", native="archived-native", archived=5.0)
    fake = sandbox["tmp"] / "fake-rmux"
    fake.write_text("#!/bin/sh\n[ \"$4\" = \"%9\" ] && echo zz-pane && exit 0\nexit 1\n")
    fake.chmod(0o755)
    # The first exec of a new file can be slow on macOS (code scanning); the
    # hook gives RMUX 0.3 s, so warm it up once.
    subprocess.run([str(fake), "display-message", "-p", "-t", "%0", "x"], capture_output=True)
    # 1: runtime id wins even when the session id points elsewhere.
    fire(sandbox, "claude", {"hook_event_name": "Stop", "session_id": "claude-native-1"}, 10,
         AGK_RUNTIME_ID="RT-BBBB")
    assert row(db, "RT-BBBB")["signal"] == "attention"
    assert row(db, "RT-AAAA")["signal"] is None
    # 2: no runtime id, the provider session id maps.
    fire(sandbox, "claude", {"hook_event_name": "Stop", "session_id": "claude-native-1"}, 11,
         RMUX_PANE="%1")
    assert row(db, "RT-AAAA")["signal"] == "attention"
    # 3: neither, the pane is asked for its session.
    fire(sandbox, "claude", {"hook_event_name": "UserPromptSubmit", "session_id": "nope"}, 12,
         RMUX_PANE="%9", AGK_RMUX_BIN=fake)
    assert row(db, "RT-BBBB")["signal"] is None and row(db, "RT-BBBB")["signal_at"] == 12
    # An archived row never matches, by id or by session id.
    for extra in ({"AGK_RUNTIME_ID": "RT-OLD"}, {"RMUX_PANE": "%3"}):
        result = fire(sandbox, "claude", {"hook_event_name": "Stop", "session_id": "archived-native"},
                      13, **extra)
        assert result["outcome"] == "no-row"
    assert row(db, "RT-OLD")["signal"] is None


def test_outside_agk_nothing_is_opened_and_exit_is_zero(sandbox):
    before = sandbox["db"].stat().st_mtime_ns
    env = base_env(sandbox)
    for provider in ("claude", "codex"):
        result = run_hook(provider, claude("PermissionRequest", tool_name="Bash",
                                           tool_input={"command": "rm -rf /"}), env)
        assert result.returncode == 0 and result.stdout == b"" and result.stderr == b""
    assert sandbox["db"].stat().st_mtime_ns == before
    assert not sandbox["log"].exists()
    # The HOOKS.md shell guard skips Python entirely.
    command = _doc_commands("json")[0]
    shell = subprocess.run(["/bin/sh", "-c", command], input=b"{}", capture_output=True,
                           env={"HOME": str(sandbox["tmp"] / "nowhere"), "PATH": "/usr/bin:/bin"})
    assert shell.returncode == 0 and shell.stdout == b"" and shell.stderr == b""
    # Inside RMUX but the script is not installed: still exit 0.
    shell = subprocess.run(["/bin/sh", "-c", command], input=b"{}", capture_output=True,
                           env={"HOME": str(sandbox["tmp"] / "nowhere"), "RMUX_PANE": "%1",
                                "PATH": "/usr/bin:/bin"})
    assert shell.returncode == 0


def test_bad_input_never_prints_and_always_exits_zero(sandbox, tmp_path):
    env = base_env(sandbox, AGK_RUNTIME_ID="RT-AAAA")
    for raw in (b"", b"not json", b"[1, 2]", b"\xff\xfe", b'{"hook_event_name": 7}',
                b'{"hook_event_name": "PermissionRequest", "tool_name": ["x"]}',
                b'{"hook_event_name": "Stop", "stop_hook_active": "yes"}'):
        result = run_hook("claude", None, env, raw=raw)
        assert result.returncode == 0 and result.stdout == b"" and result.stderr == b"", raw
    assert row(sandbox["db"], "RT-AAAA")["signal"] is None
    result = run_hook("bogus", claude("Stop"), env)
    assert result.returncode == 0 and result.stdout == b""
    missing = base_env(sandbox, AGK_RUNTIME_ID="RT-AAAA", AGK_RUNTIME_DB=tmp_path / "missing.db")
    assert run_hook("claude", claude("Stop"), missing).returncode == 0
    (tmp_path / "dir.db").mkdir()
    directory = base_env(sandbox, AGK_RUNTIME_ID="RT-AAAA", AGK_RUNTIME_DB=tmp_path / "dir.db")
    result = run_hook("claude", claude("Stop"), directory)
    assert result.returncode == 0 and result.stdout == b"" and result.stderr == b""
    assert sig.classify("claude", []) is None
    assert sig.classify("claude", {"hook_event_name": "PreToolUse"}) is None


def test_a_locked_database_is_given_up_within_the_budget(sandbox):
    holder = sqlite3.connect(sandbox["db"], isolation_level=None)
    holder.execute("BEGIN EXCLUSIVE")
    try:
        started = time.monotonic()
        result = run_hook("claude", claude("Stop"), base_env(sandbox, AGK_RUNTIME_ID="RT-AAAA"))
        took = time.monotonic() - started
    finally:
        holder.execute("ROLLBACK")
        holder.close()
    assert result.returncode == 0 and result.stdout == b"" and result.stderr == b""
    assert took < 0.5 + 0.3  # budget plus interpreter start on a loaded machine
    lines = sandbox["log"].read_text().splitlines()
    assert len(lines) == 1 and "error database is locked" in lines[0]


@pytest.mark.skipif(os.environ.get("AGK_SKIP_TIMING") == "1", reason="timing disabled")
def test_hook_runs_under_100_ms(sandbox):
    env = base_env(sandbox, AGK_RUNTIME_ID="RT-AAAA")
    payloads = [claude("Stop"), claude("UserPromptSubmit")]

    def timed(environment, payload, interpreter_flags=()):
        started = time.monotonic()
        subprocess.run([str(SCRIPT), "claude"], input=json.dumps(payload).encode(),
                       env=environment, capture_output=True, timeout=10)
        return time.monotonic() - started

    writes = [timed(env, payloads[i % 2]) for i in range(7)]
    assert statistics.median(writes) < 0.100, writes
    bare = base_env(sandbox)
    idle = [timed(bare, payloads[0]) for _ in range(7)]
    assert statistics.median(idle) < 0.060, idle


def test_missing_signal_columns_are_added_once(tmp_path):
    home = tmp_path / "home"
    (home / ".agentik").mkdir(parents=True)
    db = make_db(home / ".agentik" / "runtime.db", signal_columns=False)
    add_row(db, "RT-LEGACY")
    sandbox = {"home": home, "db": db, "log": tmp_path / "log", "tmp": tmp_path}
    fire(sandbox, "claude", claude("Stop"), 10, AGK_RUNTIME_ID="RT-LEGACY")
    stored = row(db, "RT-LEGACY")
    assert stored["signal"] == "attention"
    assert set(sig.SIGNAL_COLUMNS) <= set(stored)
    conn = sqlite3.connect(db)
    columns = [r[1] for r in conn.execute("PRAGMA table_info(runtime_sessions)")]
    conn.close()
    assert all(columns.count(name) == 1 for name in sig.SIGNAL_COLUMNS)


# ---------------------------------------------------------------- Y14-Y18


def test_reasons_are_redacted_and_bounded(sandbox):
    assert sig.redact("deploy token=abc123 now") == "deploy ‹redacted› now"
    assert "hunter2" not in sig.redact("login --password hunter2")
    assert "xyz" not in sig.redact("curl -H Authorization: Bearer xyz")
    assert sig.redact("sha " + "a" * 40) == "sha …"
    assert sig.redact("blob QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=") == "blob …"
    assert sig.redact("bell\x07 and\x1b[31m red") == "bell and[31m red"
    long = sig.redact("word " * 30)
    assert len(long) == 60 and long.endswith("…")
    assert sig.summarize_tool("Bash", {"command": "API_KEY=sk-123 deploy"}) == "Bash(API_KEY=sk-123 deploy)"
    reason = sig.classify("claude", claude("PermissionRequest", tool_name="Bash",
                                           tool_input={"command": "API_KEY=sk-123 deploy"}))[2]
    assert "sk-123" not in reason
    env = {"AGK_RUNTIME_ID": "RT-AAAA"}
    fire(sandbox, "claude", claude("PermissionRequest", tool_name="Bash",
                                   tool_input={"command": "secret-tool lookup"}), 10, **env)
    log = sandbox["log"].read_text()
    assert "secret" not in log and "allow" not in log and "Bash" not in log
    assert re.fullmatch(r"10\.000 pid=\d+ claude PermissionRequest RT-AAAA set waiting \d+ms\n", log)


def _doc_blocks(kind: str) -> list[str]:
    text = HOOKS_DOC.read_text(encoding="utf-8")
    return re.findall(rf"```{kind}\n(.*?)```", text, flags=re.S)


def _doc_commands(kind: str) -> list[str]:
    commands = []
    for block in _doc_blocks(kind):
        document = json.loads(block) if kind == "json" else yaml.safe_load(block)
        for entries in document["hooks"].values():
            for entry in entries:
                if kind == "json":
                    commands += [hook["command"] for hook in entry["hooks"]]
                else:
                    commands.append(entry["command"])
    return commands


def test_hooks_doc_snippets_call_the_script_and_cannot_block():
    json_blocks = [json.loads(block) for block in _doc_blocks("json")]
    yaml_blocks = [yaml.safe_load(block) for block in _doc_blocks("yaml")]
    assert len(json_blocks) == 2 and len(yaml_blocks) == 1
    claude_doc, codex_doc = json_blocks
    assert {"PermissionRequest", "Notification", "Stop", "StopFailure", "UserPromptSubmit",
            "PostToolUse", "PostToolUseFailure", "SessionStart", "SessionEnd"} == set(claude_doc["hooks"])
    assert {"PermissionRequest", "PostToolUse", "UserPromptSubmit", "Stop", "Interrupt",
            "SessionStart", "SessionEnd"} == set(codex_doc["hooks"])
    for provider, document in (("claude", claude_doc), ("codex", codex_doc)):
        for event, entries in document["hooks"].items():
            for entry in entries:
                for hook in entry["hooks"]:
                    assert hook["type"] == "command" and hook["async"] is True, event
                    command = hook["command"]
                    assert f"agk_signal.py\" {provider};" in command
                    assert command.endswith("; exit 0")
                    assert command.startswith('[ -z "$AGK_RUNTIME_ID$RMUX_PANE" ] ||')
    hermes = yaml_blocks[0]["hooks"]
    assert {"on_human_input_request", "on_human_input_resolved", "post_approval_response",
            "on_session_prompt_settled", "pre_llm_call", "on_session_end",
            "on_session_finalize"} == set(hermes)
    for event, entries in hermes.items():
        for entry in entries:
            path, provider = entry["command"].split()
            assert path.startswith("/") and path.endswith("/agk_signal.py") and provider == "hermes"
            assert "$" not in path and "fail_closed" not in entry
    for event in claude_doc["hooks"]:
        if event in {"Notification"}:
            continue
        assert sig.classify("claude", {"hook_event_name": event}) is not None or event == "Stop"
    for event in hermes:
        assert sig.classify("hermes", {"hook_event_name": event}) is not None


def test_codex_events_map_like_claude(sandbox):
    assert sig.classify("codex", {"hook_event_name": "PermissionRequest", "tool_name": "shell",
                                  "tool_input": {"command": ["cargo", "build", "--release"],
                                                 "description": "run the release build"}}) == (
        "set", "waiting", "allow run the release build?")
    assert sig.classify("codex", {"hook_event_name": "PermissionRequest", "tool_name": "shell",
                                  "tool_input": {"command": ["git", "push", "origin"]}}) == (
        "set", "waiting", "allow shell(git push)?")
    assert sig.classify("codex", {"hook_event_name": "PostToolUse"}) == ("clear_waiting",)
    for event in ("UserPromptSubmit", "Interrupt", "SessionStart", "SessionEnd"):
        assert sig.classify("codex", {"hook_event_name": event}) == ("clear_any",)
    assert sig.classify("codex", {"hook_event_name": "Stop"}) == ("set", "attention", "done")
    assert sig.classify("codex", {"hook_event_name": "Stop", "stop_hook_active": True}) is None
    env = {"AGK_RUNTIME_ID": "RT-AAAA"}
    fire(sandbox, "codex", {"hook_event_name": "PermissionRequest", "tool_name": "shell",
                            "tool_input": {"command": ["ls"]}}, 10, **env)
    assert row(sandbox["db"], "RT-AAAA")["signal_source"] == "codex"
    fire(sandbox, "codex", {"hook_event_name": "PostToolUse"}, 11, **env)
    assert row(sandbox["db"], "RT-AAAA")["signal"] is None


def test_hermes_events_map_by_session_id_without_env(sandbox):
    db = sandbox["db"]
    add_row(db, "RT-HERM", name="zz-hermes", hermes="20261206_120000_abc", kind="hermes")
    base = {"session_id": "20261206_120000_abc", "cwd": "/tmp", "profile": "default"}
    for kind, reason in (("approval", "approve a command"), ("clarify", "answer a question"),
                         ("sudo", "sudo password")):
        assert sig.classify("hermes", {"hook_event_name": "on_human_input_request",
                                       "extra": {"kind": kind}}) == ("set", "waiting", reason)
    fire(sandbox, "hermes", {**base, "hook_event_name": "on_human_input_request",
                             "extra": {"kind": "approval"}}, 10)
    stored = row(db, "RT-HERM")
    assert (stored["signal"], stored["signal_reason"], stored["signal_source"]) == (
        "waiting", "approve a command", "hermes")
    fire(sandbox, "hermes", {**base, "hook_event_name": "post_approval_response"}, 11)
    assert row(db, "RT-HERM")["signal"] is None
    # A clarify or sudo question answered on any surface clears on resolve.
    for at, kind in ((11.2, "clarify"), (11.4, "sudo")):
        fire(sandbox, "hermes", {**base, "hook_event_name": "on_human_input_request",
                                 "extra": {"kind": kind}}, at)
        assert row(db, "RT-HERM")["signal"] == "waiting"
        fire(sandbox, "hermes", {**base, "hook_event_name": "on_human_input_resolved",
                                 "extra": {"kind": kind}}, at + 0.1)
        assert row(db, "RT-HERM")["signal"] is None
    fire(sandbox, "hermes", {**base, "hook_event_name": "on_session_end",
                             "extra": {"completed": True}}, 12)
    assert row(db, "RT-HERM")["signal_reason"] == "done"
    fire(sandbox, "hermes", {**base, "hook_event_name": "pre_llm_call",
                             "conversation_history": [{"role": "user", "content": "x" * 1000}]}, 13)
    assert row(db, "RT-HERM")["signal"] is None
    fire(sandbox, "hermes", {**base, "hook_event_name": "on_session_end",
                             "extra": {"failed": True}}, 14)
    assert row(db, "RT-HERM")["signal_reason"] == "failed"
    fire(sandbox, "hermes", {**base, "hook_event_name": "on_session_end",
                             "extra": {"interrupted": True}}, 15)
    assert row(db, "RT-HERM")["signal"] is None


def test_explain_prints_one_decision_line(sandbox):
    env = base_env(sandbox, AGK_RUNTIME_ID="RT-AAAA")
    result = run_hook("claude", claude("Stop"), env, explain=True)
    assert result.returncode == 0 and result.stderr == b""
    lines = result.stdout.decode().splitlines()
    assert len(lines) == 1
    decision = json.loads(lines[0])
    assert decision["decision"] == ["set", "attention", "done"]
    assert decision["row"] == "RT-AAAA" and decision["outcome"] == "set attention"
    quiet = run_hook("claude", claude("Stop"), env)
    assert quiet.stdout == b""
    outside = run_hook("claude", claude("Stop"), base_env(sandbox), explain=True)
    assert json.loads(outside.stdout)["outcome"] == "no-env"


def test_concurrent_hooks_never_fail(sandbox):
    env = base_env(sandbox, AGK_RUNTIME_ID="RT-AAAA")
    codes = []

    def worker(i):
        payload = claude("Stop") if i % 2 else claude("UserPromptSubmit")
        codes.append(run_hook("claude", payload, env).returncode)

    threads = [threading.Thread(target=worker, args=(i,)) for i in range(6)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert codes == [0] * 6


# ---------------------------------------------------------------- Y19-Y22


def test_a_nested_agent_never_writes_to_the_parent_sessions_row(sandbox):
    """Y19: a `claude -p` or SDK agent started in the pane inherits
    AGK_RUNTIME_ID and RMUX_PANE; its own session id makes it foreign."""
    db = sandbox["db"]
    env = {"AGK_RUNTIME_ID": "RT-AAAA"}
    fire(sandbox, "claude", claude("PermissionRequest", tool_name="Bash",
                                   tool_input={"command": "git push"}), 10, **env)
    for at, event in enumerate(("SessionStart", "Stop", "SessionEnd", "UserPromptSubmit",
                                "PermissionRequest"), start=11):
        child = claude(event, session_id="sess-child", source="startup", tool_name="Bash")
        result = fire(sandbox, "claude", child, at, **env)
        assert result["row"] is None and result["outcome"] == "foreign-session", event
        stored = row(db, "RT-AAAA")
        assert (stored["signal"], stored["signal_reason"]) == ("waiting", "allow Bash(git push)?")
    # The pane fallback applies the same test.
    fake = sandbox["tmp"] / "fake-rmux"
    fake.write_text("#!/bin/sh\necho zz-aaaa\n")
    fake.chmod(0o755)
    subprocess.run([str(fake)], capture_output=True)
    result = fire(sandbox, "claude", claude("Stop", session_id="sess-child"), 20,
                  RMUX_PANE="%1", AGK_RMUX_BIN=fake)
    assert result["outcome"] == "foreign-session"
    assert row(db, "RT-AAAA")["signal"] == "waiting"
    # Lost sets are logged as foreign; foreign clears are not.
    log = sandbox["log"].read_text()
    assert "Stop - foreign-session" in log and "SessionEnd - foreign-session" not in log
    # The parent's own events still land.
    fire(sandbox, "claude", claude("PostToolUse", tool_name="Bash"), 21, **env)
    assert row(db, "RT-AAAA")["signal"] is None


def test_clear_or_resume_in_the_pane_relinks_the_row(sandbox):
    """Y20: /clear and /resume give the pane's Claude a new session id; that
    SessionStart relinks the row, later events follow it, the launch id
    (native_session) is kept, and a startup SessionStart never relinks."""
    db = sandbox["db"]
    env = {"AGK_RUNTIME_ID": "RT-AAAA"}
    result = fire(sandbox, "claude", claude("SessionStart", session_id="sess-new", source="startup"),
                  10, **env)
    assert result["outcome"] == "foreign-session"
    result = fire(sandbox, "claude", claude("SessionStart", session_id="sess-new", source="clear"),
                  11, **env)
    assert result["row"] == "RT-AAAA"
    stored = row(db, "RT-AAAA")
    assert stored["signal_session"] == "sess-new" and stored["native_session"] == "claude-native-1"
    fire(sandbox, "claude", claude("Stop", session_id="sess-new"), 12, **env)
    assert row(db, "RT-AAAA")["signal"] == "attention"
    # Without the env id, the relinked session id still maps.
    fire(sandbox, "claude", claude("UserPromptSubmit", session_id="sess-new"), 13, RMUX_PANE="%1")
    assert row(db, "RT-AAAA")["signal"] is None
    # A row with no recorded provider session cannot tell; it keeps the event.
    add_row(db, "RT-CODX", name="zz-codex", kind="codex")
    fire(sandbox, "codex", {"hook_event_name": "Stop", "session_id": "thread-1"}, 14,
         AGK_RUNTIME_ID="RT-CODX")
    assert row(db, "RT-CODX")["signal"] == "attention"


def test_dry_run_decides_without_writing(sandbox):
    """Y21: --dry-run prints the decision and mapping, opens runtime.db
    read-only and writes neither the database nor the log."""
    before = sandbox["db"].read_bytes()
    env = base_env(sandbox, AGK_RUNTIME_ID="RT-AAAA")
    args = [sys.executable, "-I", str(SCRIPT), "claude", "--dry-run"]
    result = subprocess.run(args, input=json.dumps(claude("Stop")).encode(), capture_output=True,
                            env=env, timeout=10)
    assert result.returncode == 0 and result.stderr == b""
    decision = json.loads(result.stdout)
    assert decision["row"] == "RT-AAAA" and decision["outcome"] == "dry-run set"
    assert decision["decision"] == ["set", "attention", "done"]
    assert sandbox["db"].read_bytes() == before
    assert not sandbox["log"].exists()


def test_soft_permission_notice_never_replaces_a_question_written_in_between(sandbox, monkeypatch):
    """Y22: the Notification (set_soft) re-checks `waiting` in its UPDATE, so
    a PermissionRequest that lands between its read and its write wins."""
    conn = sqlite3.connect(sandbox["db"], isolation_level=None)
    real_execute = conn.execute

    class Racing:
        def execute(self, sql, *params):
            if sql.startswith("UPDATE"):
                other = sqlite3.connect(sandbox["db"], isolation_level=None)
                sig.apply(other, "RT-AAAA", ("set", "waiting", "allow Bash(git push)?"), 10, "claude")
                other.close()
            return real_execute(sql, *params)

    outcome = sig.apply(Racing(), "RT-AAAA", ("set_soft", "waiting", "allow a tool?"), 11, "claude")
    conn.close()
    assert outcome == ""
    stored = row(sandbox["db"], "RT-AAAA")
    assert (stored["signal"], stored["signal_reason"]) == ("waiting", "allow Bash(git push)?")


def test_clears_outside_agk_rows_never_ask_rmux_or_log(sandbox):
    """Y23: in an RMUX pane that is not an AGK session, a clear with nothing
    to clear does not run RMUX and writes no log line."""
    marker = sandbox["tmp"] / "rmux-called"
    fake = sandbox["tmp"] / "fake-rmux"
    fake.write_text(f"#!/bin/sh\ntouch {marker}\necho zz-none\n")
    fake.chmod(0o755)
    for event in ("PostToolUse", "UserPromptSubmit"):
        result = fire(sandbox, "claude", claude(event, session_id="other"), 10,
                      RMUX_PANE="%5", AGK_RMUX_BIN=fake)
        assert result["outcome"] == "nothing-to-clear"
    assert not marker.exists()
    assert not sandbox["log"].exists()
    # A set still asks RMUX, and its miss is logged once.
    result = fire(sandbox, "claude", claude("Stop", session_id="other"), 11,
                  RMUX_PANE="%5", AGK_RMUX_BIN=fake)
    assert result["outcome"] == "no-row" and marker.exists()
    assert sandbox["log"].read_text().count("no-row") == 1
