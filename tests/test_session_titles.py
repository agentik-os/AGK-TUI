from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / "scripts" / "agk_control.py"
SPEC = importlib.util.spec_from_file_location("agk_control_titles", MODULE_PATH)
assert SPEC and SPEC.loader
agk = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = agk
SPEC.loader.exec_module(agk)

NATIVE = "11111111-1111-4111-8111-111111111111"


def _registry(tmp_path, monkeypatch, pane: str = ""):
    calls = []

    def fake_run(*args, check=True):
        calls.append(args)
        if args[1:2] == ("has-session",):
            return subprocess.CompletedProcess(args, 1, "", "")
        if args[1:2] == ("capture-pane",):
            return subprocess.CompletedProcess(args, 0 if pane else 1, pane, "")
        return subprocess.CompletedProcess(args, 0, "", "")

    monkeypatch.setattr(agk, "run", fake_run)
    env = agk.Environment("agentik", tmp_path, tmp_path / "workspace" / "projects")
    return agk.RuntimeRegistry(env), calls


def _transcript(tmp_path: Path, entries: list[dict]) -> Path:
    path = tmp_path / ".claude/projects/-work" / f"{NATIVE}.jsonl"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(json.dumps(entry) + "\n" for entry in entries), encoding="utf-8")
    return path


def _claude(registry, tmp_path, name="claude-x-152603"):
    return registry.create(name=name, kind="claude", cwd=tmp_path, native_session=NATIVE,
                           command=["claude", "--session-id", NATIVE])


def test_clean_title_is_one_short_printable_line():
    assert agk.clean_title('  "Fix\tthe\nbuild."  ') == "Fix the build"
    long = agk.clean_title("word " * 40)
    assert len(long) == agk.TITLE_MAX and long.endswith("…")
    assert agk.clean_title("\x1b\x07") == ""


def test_manual_title_persists_through_rename_without_touching_rmux(tmp_path, monkeypatch):
    registry, calls = _registry(tmp_path, monkeypatch)
    row = _claude(registry, tmp_path)
    before = len(calls)
    activity = row["last_activity"]
    row = registry.set_title(row, "  Ship the AGK release ")
    assert (row["title"], row["title_source"]) == ("Ship the AGK release", "manual")
    assert row["rmux_session"] == "claude-x-152603"
    assert row["last_activity"] == activity
    assert len(calls) == before  # titling never talks to RMUX

    row = registry.rename(row, "agk-release")
    assert row["title"] == "Ship the AGK release"

    row = registry.set_title(row, None)
    assert row["title"] is None and row["title_source"] is None
    events = [item[0] for item in registry.db.execute(
        "SELECT event FROM runtime_events WHERE runtime_id=?", (row["id"],))]
    assert events.count("runtime.titled") == 2


def test_claude_context_keeps_real_prompts_and_both_titles(tmp_path):
    path = _transcript(tmp_path, [
        {"type": "user", "message": {"content": "Build the release pipeline"}},
        {"type": "user", "message": {"content": [{"type": "tool_result", "content": "ok"}]}},
        {"type": "user", "message": {"content": "<command-name>/clear</command-name>"}},
        {"type": "user", "isMeta": True, "message": {"content": "meta"}},
        {"type": "ai-title", "aiTitle": "Release pipeline"},
        {"type": "user", "message": {"content": [{"type": "text", "text": "Now add a rename key"}]}},
    ])
    custom, ai, prompts = agk.claude_title_context(path)
    assert (custom, ai) == (None, "Release pipeline")
    assert prompts == ["Build the release pipeline", "Now add a rename key"]

    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps({"type": "custom-title", "customTitle": "My own name"}) + "\n")
    assert agk.claude_title_context(path)[0] == "My own name"


def test_transcripts_reject_glob_ids_and_follow_claude_config_dir(tmp_path):
    assert agk.claude_transcripts(tmp_path, "*") == []
    other = tmp_path / "profile"
    path = other / "projects/-w" / f"{NATIVE}.jsonl"
    path.parent.mkdir(parents=True)
    path.write_text("{}\n", encoding="utf-8")
    command = json.dumps(["/usr/bin/env", f"CLAUDE_CONFIG_DIR={other}", "claude"])
    assert agk.claude_transcripts(tmp_path, NATIVE, command) == [path]


def test_autotitle_uses_the_model_keeps_manual_and_throttles(tmp_path, monkeypatch):
    registry, _ = _registry(tmp_path, monkeypatch)
    row = _claude(registry, tmp_path)
    manual = registry.set_title(_claude(registry, tmp_path, "claude-x-000001"), "Mine")
    _transcript(tmp_path, [{"type": "user", "message": {"content": "Rename the sessions"}}])
    seen = []
    monkeypatch.setattr(agk, "title_model", lambda: "tiny")
    monkeypatch.setattr(agk, "llm_title", lambda context, model: seen.append((context, model)) or "Rename Sessions")

    results = agk.autotitle(registry, [row, manual])
    assert results == [("claude-x-152603", "titled", "Rename Sessions"),
                       ("claude-x-000001", "manual", "Mine")]
    assert "Rename the sessions" in seen[0][0] and seen[0][1] == "tiny"
    titled = registry.get(row["id"])
    assert titled["title_source"] == "auto"

    # Within the refresh window nothing is recomputed, unless asked for.
    assert agk.autotitle(registry, [titled])[0][1] == "recent"
    assert agk.autotitle(registry, [titled], refresh=True)[0][1] == "titled"
    assert agk.autotitle(registry, [registry.get(manual["id"])], force=True)[0][2] == "Rename Sessions"


def test_autotitle_prefers_custom_title_and_falls_back_without_a_model(tmp_path, monkeypatch):
    registry, _ = _registry(tmp_path, monkeypatch)
    row = _claude(registry, tmp_path)
    monkeypatch.setattr(agk, "title_model", lambda: None)
    _transcript(tmp_path, [{"type": "ai-title", "aiTitle": "Voice pipeline"},
                           {"type": "user", "message": {"content": "go"}}])
    assert agk.autotitle(registry, [row], dry_run=True) == [("claude-x-152603", "would-title", "Voice pipeline")]
    assert registry.get(row["id"])["title"] is None  # dry run saves nothing

    monkeypatch.setattr(agk, "llm_title", lambda *_: (_ for _ in ()).throw(AssertionError("no model call")))
    _transcript(tmp_path, [{"type": "custom-title", "customTitle": "ALTREALITY voice v010"}])
    assert agk.autotitle(registry, [row])[0] == ("claude-x-152603", "titled", "ALTREALITY voice v010")


def test_autotitle_reads_the_terminal_for_other_sessions(tmp_path, monkeypatch):
    registry, _ = _registry(tmp_path, monkeypatch, pane="$ cargo test\nrunning 12 tests\n")
    row = registry.create(name="agentik-shell-work", kind="shell", cwd=tmp_path, command=["zsh"])
    monkeypatch.setattr(agk, "title_model", lambda: "tiny")
    contexts = []
    monkeypatch.setattr(agk, "llm_title", lambda context, model: contexts.append(context) or "Run Cargo Tests")
    assert agk.autotitle(registry, [row])[0][2] == "Run Cargo Tests"
    assert "running 12 tests" in contexts[0]

    empty, _ = _registry(tmp_path, monkeypatch, pane="")
    assert agk.autotitle(empty, [empty.get(row["id"])], refresh=True)[0][1] == "no-context"
