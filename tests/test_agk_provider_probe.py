"""Tests for scripts/agk_provider_probe.py, the read-only AGK pool probe
that AGK-TUI's Providers view sends over ssh (STEP4-SPEC §7)."""

from __future__ import annotations

import importlib.util
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).parents[1]
SCRIPT = ROOT / "scripts" / "agk_provider_probe.py"
SPEC = importlib.util.spec_from_file_location("agk_provider_probe_tested", SCRIPT)
assert SPEC and SPEC.loader
probe_mod = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = probe_mod
SPEC.loader.exec_module(probe_mod)

UUID = "0E5A1C2B-1111-4222-8333-944455556666"
SECRET = "sk-ant-oat01-SECRET-TOKEN"


def fixture_home(tmp_path: Path) -> Path:
    home = tmp_path / "home"
    config = home / ".config" / "claude-rollover"
    config.mkdir(parents=True)
    (config / "config.json").write_text(json.dumps({
        "threshold": 95,
        "accounts": [
            {"name": "x@agentik-os.com", "keychain": "Claude Code-credentials-deadbeef", "refresh": True},
            {"name": "cc9@agentik-os.com", "keychain": "Claude Code-credentials-cafe0001", "refresh": True},
            {"name": "cc7@agentik-os.com", "keychain": "kc-7"},
            {"name": "cc2@agentik-os.com", "keychain": "kc-2"},
            {"name": "someone@moonbasecapital.com", "keychain": "kc-mb"},
        ],
        "allowed_domains": ["agentik-os.com"],
    }))
    (config / "state.json").write_text(json.dumps({
        "version": 2,
        "updated_at": "2026-12-06T16:55:00+00:00",
        "threshold": 95,
        "active": "cc9@agentik-os.com",
        "active_mode": "fable",
        "accounts": {
            "cc9@agentik-os.com": {
                "usage": {"five_hour": 41.0, "session": 12.0, "seven_day": 50.0,
                          "weekly_all": 62.0, "weekly_scoped:Fable": 70.0},
                "resets": {"five_hour": "2026-12-06T18:20:00Z", "seven_day": "2026-12-10T09:00:00Z"},
                "token_ok": True,
                "usage_error": None,
                "_id_tok": "abcdef123456",
                "hist": [[1, 2, 3]],
                "real_email": "cc9@agentik-os.com",
                "access_token": SECRET,
            },
            "x@agentik-os.com": {
                "usage": {"five_hour": 95.0, "seven_day": 80.0, "seven_day_opus": 89.0},
                "token_ok": True,
            },
            "cc7@agentik-os.com": {
                "usage": {"five_hour": {"utilization": 99}, "weekly_all": 95},
                "token_ok": False,
                "usage_error": "401 for cc7@agentik-os.com: " + SECRET,
                "cooldown_until": 1765040000,
                "cooldown_kind": "five_hour",
            },
        },
    }))
    (config / "seats.json").write_text(json.dumps({
        "roles": {
            "hermes": {"seat": "cc9", "keys": ["cc9"], "last_resort": "x", "agents": "Hermes"},
            "missions": {"seat": "cc12", "keys": ["cc7", "cc12"]},
        },
        "reserved": {"x": "owner"},
        "released": {"cc7": {"from_role": "missions", "at": 1, "pct": 95, "why": "cap",
                             "reusable_after": "2026-12-07T00:00:00Z"}},
        "history": [{"email": "cc9@agentik-os.com"}],
    }))
    active = home / ".local" / "state" / "claude-rollover"
    active.mkdir(parents=True)
    (active / "active.json").write_text(json.dumps({"account": "cc9@agentik-os.com", "mode": "fable"}))
    sessions = home / "Library" / "Application Support" / "OpenAIQuotaBar" / "ClaudeSessions"
    (sessions / UUID).mkdir(parents=True)
    (sessions / UUID / ".claude.json").write_text(json.dumps({
        "oauthAccount": {"emailAddress": "cc7@agentik-os.com", "accountUuid": "u-1"},
    }))
    (sessions / UUID / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {"accessToken": SECRET}}))
    (sessions / "not-a-uuid").mkdir()
    return home


def test_probe_redacts_and_masks(tmp_path: Path) -> None:
    home = fixture_home(tmp_path)
    out = subprocess.run(
        [sys.executable, "-I", "-"],
        input=SCRIPT.read_text(encoding="utf-8"),
        capture_output=True, text=True, timeout=20,
        env={"HOME": str(home), "PATH": os.environ.get("PATH", "")},
        check=True,
    ).stdout
    for forbidden in (SECRET, "keychain", "Claude Code-credentials", "_id_tok", "abcdef123456",
                      "hist", "real_email", "moonbase", "401 for"):
        assert forbidden not in out, forbidden
    # No full pool address leaves AGK: every @ is a masked one.
    assert not re.search(r"[A-Za-z0-9._%+-]{2,}@", out), out
    data = json.loads(out)
    assert data["version"] == 1
    shorts = [account["short"] for account in data["accounts"]]
    assert shorts == ["x", "cc9", "cc7", "cc2"]
    cc9 = data["accounts"][1]
    assert cc9["masked"] == "c***@agentik-os.com"
    assert data["active"] == "cc9"
    assert data["sessions"] == {"cc7": UUID}


def test_probe_week_is_max_of_weekly_all_seven_day_opus_and_5h_of_five_hour_session(tmp_path: Path) -> None:
    data = probe_mod.probe(str(fixture_home(tmp_path)))
    by_short = {account["short"]: account for account in data["accounts"]}
    assert by_short["cc9"]["h5"] == 41.0
    assert by_short["cc9"]["week"] == 62.0
    assert by_short["x"]["week"] == 89.0
    assert by_short["cc7"]["h5"] == 99.0
    assert by_short["cc7"]["usage_error"] is True
    assert by_short["cc7"]["token_ok"] is False
    assert by_short["cc7"]["cooldown_kind"] == "five_hour"
    assert by_short["cc2"]["h5"] is None
    assert data["roles"]["hermes"] == {"seat": "cc9", "keys": ["cc9"], "last_resort": "x"}
    assert data["reserved"] == ["x"]
    assert data["released"]["cc7"]["from_role"] == "missions"
    assert data["spares"] == ["cc2"]
    assert data["threshold"] == 95.0


def test_probe_survives_missing_and_broken_files(tmp_path: Path) -> None:
    home = tmp_path / "empty"
    home.mkdir()
    data = probe_mod.probe(str(home))
    assert data["accounts"] == [] and data["roles"] == {} and data["sessions"] == {}
    broken = fixture_home(tmp_path)
    (broken / ".config" / "claude-rollover" / "state.json").write_text("{not json")
    data = probe_mod.probe(str(broken))
    assert [account["short"] for account in data["accounts"]] == ["x", "cc9", "cc7", "cc2"]
    assert all(account["h5"] is None for account in data["accounts"])


def test_probe_never_writes_or_spawns() -> None:
    source = SCRIPT.read_text(encoding="utf-8")
    for forbidden in ("import subprocess", "import socket", "\"w\"", "os.system", "urllib",
                      "write_text", "os.remove", "os.rename", "shutil", "os.popen"):
        assert forbidden not in source, forbidden
    assert probe_mod.mask("cc12@agentik-os.com") == "c***@agentik-os.com"
    assert probe_mod.short("CC12@agentik-os.com") == "cc12"
    assert probe_mod.short("gareth.long@agentik-os.com") == "g***@agentik-os.com"
