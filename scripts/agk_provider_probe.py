#!/usr/bin/env python3
"""Read-only probe of the Claude pool on AGK, for the AGK-TUI Providers view.

AGK-TUI sends this file on stdin and nothing is installed on AGK:

    ssh -o BatchMode=yes -o ConnectTimeout=5 agk-shell 'python3 -I -' < agk_provider_probe.py

Rules (STEP4-SPEC §7):

- standard library only; it only reads files and never writes, spawns or
  opens a socket;
- it reads claude-rollover's config.json (account names and order only),
  state.json, seats.json and active.json, and the names of LLM Usage's
  ClaudeSessions folders (with the one `oauthAccount.emailAddress` field of
  each folder's .claude.json, to know which folder reconnects which seat);
- it prints one JSON object built from a whitelist: short keys, masked
  emails (`c***@agentik-os.com`), percentages, reset times, token state,
  cooldowns and the seat registry. Tokens, keychain names, `_id_tok`,
  `hist`, error text and full emails never leave AGK.
"""

from __future__ import annotations

import datetime as _dt
import json
import os
import re
import sys

VERSION = 1
DOMAIN = "agentik-os.com"
SHORT_RE = re.compile(r"^[a-z]{1,4}[0-9]{0,3}$")
UUID_RE = re.compile(r"^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$")
MAX_FILE = 4 << 20


def mask(email: str) -> str:
    """`c***@agentik-os.com`; anything without an @ is masked whole."""
    email = (email or "").strip()
    local, at, domain = email.partition("@")
    if not at:
        return (local[:1] + "***") if local else ""
    return f"{local[:1]}***@{domain}"


def short(name: str) -> str:
    """The seat key: the local part of a pool address (`cc9`, `x`), else
    the masked address. Short keys pass through."""
    name = (name or "").strip().lower()
    local, at, domain = name.partition("@")
    if not at:
        return name if SHORT_RE.match(name) else mask(name)
    if domain == DOMAIN and SHORT_RE.match(local):
        return local
    return mask(name)


def _read_json(path: str):
    try:
        if os.path.getsize(path) > MAX_FILE:
            return None
        with open(path, encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, ValueError):
        return None


def _pct(value):
    """A usage figure: a number, or a dict holding one."""
    if isinstance(value, dict):
        for key in ("utilization", "used_percent", "usedPercent", "pct", "value"):
            if key in value:
                return _pct(value[key])
        return None
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        return round(max(0.0, min(100.0, float(value))), 1)
    return None


def _max(*values):
    present = [value for value in values if value is not None]
    return max(present) if present else None


def _epoch(value):
    """Unix seconds from a number or an ISO string; None otherwise."""
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        return float(value)
    if isinstance(value, str) and value:
        try:
            parsed = _dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
        except ValueError:
            return None
        if parsed.tzinfo is None:
            parsed = parsed.replace(tzinfo=_dt.timezone.utc)
        return parsed.timestamp()
    return None


def _config_names(config) -> list[str]:
    """Pool account names in config order; the keychain field is never read."""
    if not isinstance(config, dict):
        return []
    accounts = config.get("accounts")
    names: list[str] = []
    if isinstance(accounts, list):
        for entry in accounts:
            if isinstance(entry, str):
                names.append(entry)
            elif isinstance(entry, dict):
                name = entry.get("name") or entry.get("email")
                if isinstance(name, str):
                    names.append(name)
    elif isinstance(accounts, dict):
        names.extend(name for name in accounts if isinstance(name, str))
    return [name for name in names if name.lower().endswith("@" + DOMAIN)]


def _account(email: str, record) -> dict:
    record = record if isinstance(record, dict) else {}
    usage = record.get("usage") if isinstance(record.get("usage"), dict) else {}
    resets = record.get("resets") if isinstance(record.get("resets"), dict) else {}
    cooldown = _epoch(record.get("cooldown_until"))
    kind = record.get("cooldown_kind")
    return {
        "short": short(email),
        "masked": mask(email),
        "h5": _max(_pct(usage.get("five_hour")), _pct(usage.get("session"))),
        "week": _max(
            _pct(usage.get("weekly_all")),
            _pct(usage.get("seven_day")),
            _pct(usage.get("seven_day_opus")),
        ),
        "reset_5h": _epoch(resets.get("five_hour") or resets.get("session")),
        "reset_week": _epoch(resets.get("seven_day") or resets.get("weekly_all")),
        "token_ok": record.get("token_ok") if isinstance(record.get("token_ok"), bool) else None,
        "usage_error": bool(record.get("usage_error")),
        "cooldown_until": cooldown,
        "cooldown_kind": kind if isinstance(kind, str) and len(kind) <= 24 else None,
        "polled_at": _epoch(record.get("polled_at")),
    }


def _keys(values) -> list[str]:
    if isinstance(values, dict):
        values = list(values)
    if not isinstance(values, list):
        return []
    return [short(value) for value in values if isinstance(value, str)]


def _sessions(home: str) -> dict[str, str]:
    """Seat short key -> LLM Usage ClaudeSessions folder (for a reconnect)."""
    root = os.path.join(home, "Library", "Application Support", "OpenAIQuotaBar", "ClaudeSessions")
    found: dict[str, str] = {}
    try:
        names = sorted(os.listdir(root))
    except OSError:
        return found
    for name in names:
        if not UUID_RE.match(name):
            continue
        data = _read_json(os.path.join(root, name, ".claude.json"))
        account = data.get("oauthAccount") if isinstance(data, dict) else None
        email = account.get("emailAddress") if isinstance(account, dict) else None
        if isinstance(email, str) and email.lower().endswith("@" + DOMAIN):
            found.setdefault(short(email), name)
    return found


def probe(home: str) -> dict:
    config_dir = os.path.join(home, ".config", "claude-rollover")
    config = _read_json(os.path.join(config_dir, "config.json"))
    state = _read_json(os.path.join(config_dir, "state.json"))
    seats = _read_json(os.path.join(config_dir, "seats.json"))
    active = _read_json(os.path.join(home, ".local", "state", "claude-rollover", "active.json"))
    state = state if isinstance(state, dict) else {}
    seats = seats if isinstance(seats, dict) else {}
    active = active if isinstance(active, dict) else {}
    records = state.get("accounts") if isinstance(state.get("accounts"), dict) else {}

    names = _config_names(config)
    for email in records:
        if isinstance(email, str) and email.lower().endswith("@" + DOMAIN) and email not in names:
            names.append(email)
    accounts = [_account(email, records.get(email)) for email in names]

    roles = {}
    raw_roles = seats.get("roles") if isinstance(seats.get("roles"), dict) else {}
    for role, entry in raw_roles.items():
        if not isinstance(role, str) or not isinstance(entry, dict):
            continue
        seat = entry.get("seat")
        roles[role] = {
            "seat": short(seat) if isinstance(seat, str) else None,
            "keys": _keys(entry.get("keys")),
            "last_resort": short(entry["last_resort"]) if isinstance(entry.get("last_resort"), str) else None,
        }
    released = {}
    raw_released = seats.get("released") if isinstance(seats.get("released"), dict) else {}
    for key, entry in raw_released.items():
        if not isinstance(key, str):
            continue
        entry = entry if isinstance(entry, dict) else {}
        from_role = entry.get("from_role")
        released[short(key)] = {
            "from_role": from_role if isinstance(from_role, str) else None,
            "reusable_after": _epoch(entry.get("reusable_after")),
        }
    reserved = _keys(seats.get("reserved"))
    owned = {key for role in roles.values() for key in role["keys"]} | set(reserved)
    spares = [account["short"] for account in accounts if account["short"] not in owned]

    threshold = state.get("threshold")
    if not isinstance(threshold, (int, float)) and isinstance(config, dict):
        threshold = config.get("threshold")
    current = active.get("account") or state.get("active")
    mode = active.get("mode") or state.get("active_mode")
    return {
        "version": VERSION,
        "updated_at": _epoch(state.get("updated_at")),
        "threshold": float(threshold) if isinstance(threshold, (int, float)) else None,
        "active": short(current) if isinstance(current, str) else None,
        "active_mode": mode if isinstance(mode, str) and len(mode) <= 24 else None,
        "accounts": accounts,
        "roles": roles,
        "reserved": reserved,
        "released": released,
        "spares": spares,
        "sessions": _sessions(home),
    }


def main() -> int:
    home = os.path.expanduser("~")
    json.dump(probe(home), sys.stdout, separators=(",", ":"), sort_keys=True)
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
