#!/usr/bin/env python3
"""AGK Control Shell: persistent Agentik runtime control backed by RMUX."""

from __future__ import annotations

import argparse
import curses
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
from dataclasses import dataclass
from pathlib import Path

import yaml


CANONICAL_USERS = {
    "operator": ("operator", Path("/home/operator"), Path("/home/operator/src")),
    "agentik": ("agentik", Path("/home/agentik"), Path("/home/agentik/workspace/projects")),
    "mission": ("mission", Path("/home/mission"), Path("/home/mission/workspace/clients")),
    "private": ("private", Path("/home/private"), Path("/home/private/workspace/projects")),
}
TYPES = {"hermes", "claude", "codex", "openrouter", "opencode", "shell", "agent", "workflow", "monitor"}
# The provider tag AGK shows for each runtime type (mirrors ProviderFamily in
# apps/agk-tui/src/identity.rs): six uppercase columns at most.
KIND_TAGS = {
    "hermes": "HERMES", "claude": "CLAUDE", "codex": "CODEX", "openrouter": "ROUTER",
    "opencode": "OPENCD", "shell": "SHELL", "agent": "AGENT", "workflow": "AGENT",
    "monitor": "AGENT", "pi": "PI",
}


def kind_tag(kind: str, hermes_profile: str | None = None) -> str:
    """The provider tag of a runtime; Unlock Agent is Hermes on its profile."""
    if hermes_profile == "unlock-agent":
        return "UNLOCK"
    return KIND_TAGS.get(kind, "".join(ch for ch in kind.upper() if ch.isalnum())[:6] or "SHELL")


STATES = {"running", "working", "idle", "waiting", "attention", "failed", "complete", "interrupted", "archived"}
NAME_RE = re.compile(r"^[a-z0-9][a-z0-9-]{2,79}$")
VIEWS = ("sessions", "projects", "agents", "os", "mcp", "skills", "rules", "settings")
TAB_DOUBLE_MS = 420
ACTIVE_STATES = {"running", "working", "waiting", "attention"}
STATUS_GLYPHS = {
    "running": "●", "working": "◉", "idle": "○", "waiting": "◌",
    "attention": "!", "failed": "×", "complete": "✓",
    "interrupted": "!", "archived": "·",
}


def layout_mode(width: int, height: int) -> str:
    if width < 72 or height < 18:
        return "compact"
    if width < 120 or height < 28:
        return "standard"
    return "wide"


def pane_widths(width: int, mode: str, fullscreen: bool = False) -> tuple[int, int]:
    if fullscreen:
        return 0, max(0, width)
    if mode != "wide":
        return max(0, width), 0
    left = max(38, min(54, width * 2 // 5))
    return left, max(0, width - left - 1)


def cycle_view(view: str, reverse: bool = False) -> str:
    index = VIEWS.index(view) if view in VIEWS else 0
    return VIEWS[(index + (-1 if reverse else 1)) % len(VIEWS)]


def rules_inventory(home: Path) -> list[dict[str, object]]:
    configured = os.environ.get("AGK_RULES_CONFIG")
    candidates = [
        Path(configured).expanduser() if configured else None,
        home / ".agentik/rules.yaml",
        Path("/etc/agk-terminal/rules.yaml"),
        Path(os.environ.get("AGK_TERMINAL_ROOT", "/usr/local/lib/agk-terminal")) / "config/rules.yaml",
    ]
    path = next((candidate for candidate in candidates if candidate and candidate.is_file()), None)
    if path is None:
        return []
    document = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
    return [rule for rule in document.get("rules", []) if isinstance(rule, dict)]


def format_age(timestamp: float, now: float | None = None) -> str:
    seconds = max(0, int((now or time.time()) - timestamp))
    if seconds < 60:
        return f"{seconds}s"
    if seconds < 3600:
        return f"{seconds // 60}m"
    if seconds < 86400:
        return f"{seconds // 3600}h"
    return f"{seconds // 86400}d"


def session_sections(rows: list[sqlite3.Row]) -> list[tuple[str, list[sqlite3.Row]]]:
    active = [row for row in rows if row["status"] in ACTIVE_STATES]
    attention = [row for row in rows if row["status"] in {"failed", "interrupted"}]
    recent = [row for row in rows if row not in active and row not in attention]
    return [(name, values) for name, values in (
        ("ATTENTION", attention), ("ACTIVE", active), ("RECENT", recent)
    ) if values]


def trust_claude_workspace(home: Path, cwd: Path) -> None:
    """Persist trust for an AGK-managed Claude workspace owned by this profile."""
    config = home / ".claude.json"
    if config.is_symlink():
        raise RuntimeError(f"refusing symlinked Claude configuration: {config}")
    try:
        document = json.loads(config.read_text(encoding="utf-8")) if config.exists() else {}
    except (OSError, ValueError) as error:
        raise RuntimeError(f"cannot load Claude workspace trust: {error}") from error
    if not isinstance(document, dict):
        raise RuntimeError("Claude configuration root must be an object")
    projects = document.setdefault("projects", {})
    if not isinstance(projects, dict):
        raise RuntimeError("Claude projects configuration must be an object")
    workspace = projects.setdefault(str(cwd.resolve()), {})
    if not isinstance(workspace, dict):
        raise RuntimeError("Claude workspace configuration must be an object")
    if workspace.get("hasTrustDialogAccepted") is True:
        return
    workspace["hasTrustDialogAccepted"] = True
    temporary = config.with_name(f".{config.name}.agk-{uuid.uuid4().hex}.tmp")
    try:
        temporary.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
        temporary.chmod(0o600)
        os.replace(temporary, config)
    finally:
        temporary.unlink(missing_ok=True)


def effective_state(row: sqlite3.Row) -> str:
    """The signal when a provider hook set one, else the RMUX status."""
    keys = row.keys() if hasattr(row, "keys") else ()
    signal = row["signal"] if "signal" in keys else None
    if signal in {"waiting", "attention"} and row["archived_at"] is None:
        return str(signal)
    return str(row["status"])


def session_signal_line(row: sqlite3.Row, now: float | None = None) -> str | None:
    keys = row.keys() if hasattr(row, "keys") else ()
    if "signal" not in keys or row["signal"] not in {"waiting", "attention"}:
        return None
    parts = [str(row["signal"])]
    if row["signal_reason"]:
        parts.append(str(row["signal_reason"]))
    if row["signal_at"]:
        parts.append(format_age(float(row["signal_at"]), now))
    return "Signal        " + " · ".join(parts)


def session_detail_lines(row: sqlite3.Row) -> list[str]:
    keys = row.keys() if hasattr(row, "keys") else ()
    title = row["title"] if "title" in keys else None
    return [
        f"Title         {title or '—'}",
        f"Type          {str(row['type']).upper()}",
        f"Status        {str(row['status']).upper()}",
        *([signal_line] if (signal_line := session_signal_line(row)) else []),
        f"Environment   {str(row['environment']).upper()}",
        f"Client        {row['client'] or '—'}",
        f"Project       {row['project'] or '—'}",
        f"Mission       {row['mission'] or '—'}",
        "",
        f"Hermes        {row['hermes_session'] or '—'}",
        f"Native        {row['native_session'] or '—'}",
        f"RMUX          {row['rmux_session']}",
        f"Runtime ID    {row['id']}",
        "",
        f"CWD           {row['cwd']}",
        f"Age           {format_age(float(row['created_at']))}",
        f"Last activity {format_age(float(row['last_activity']))}",
        f"Parent        {row['parent_session_id'] or '—'}",
    ]


def run(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(args, text=True, capture_output=True, check=check)


@dataclass(frozen=True)
class Environment:
    name: str
    home: Path
    projects: Path
    # Folders whose children are detected as projects.
    roots: tuple[Path, ...] = ()

    @classmethod
    def current(cls) -> "Environment":
        user = os.environ.get("USER") or run("id", "-un").stdout.strip()
        if user in CANONICAL_USERS:
            name, home, projects = CANONICAL_USERS[user]
            return cls(name, home, projects, (projects,) if projects.is_dir() else ())
        home = Path.home()
        config_path = Path(os.environ.get(
            "AGK_ENV_CONFIG", home / ".config/agk/environment.yaml"
        ))
        config: dict[str, object] = {}
        try:
            config = yaml.safe_load(config_path.read_text(encoding="utf-8")) or {}
        except FileNotFoundError:
            pass
        except (OSError, ValueError, yaml.YAMLError) as exc:
            raise SystemExit(f"Invalid AGK environment config: {config_path}: {exc}") from exc
        name = str(os.environ.get("AGK_ENVIRONMENT") or config.get("environment") or "agentik")
        if name not in {"operator", "agentik", "mission", "private"}:
            raise SystemExit(f"Unsupported AGK environment: {name}")
        default_projects = home / "workspace" / ("clients" if name == "mission" else "projects")
        projects = Path(str(config.get("projects_root") or default_projects)).expanduser()
        return cls(name, home, projects, project_roots(config, home))


# Files that make a folder a project, and the stack each one reveals. Keep in
# step with PROJECT_MARKERS in apps/agk-tui/src/data.rs.
PROJECT_MARKERS = (
    (".git", ""), ("Cargo.toml", "Rust"), ("package.json", "Node"), ("deno.json", "Deno"),
    ("pyproject.toml", "Python"), ("requirements.txt", "Python"), ("go.mod", "Go"),
    ("Package.swift", "Swift"), ("pom.xml", "Java"), ("build.gradle", "Java"),
    ("build.gradle.kts", "Kotlin"), ("Gemfile", "Ruby"), ("composer.json", "PHP"),
    ("wrangler.toml", "Cloudflare"), ("wrangler.jsonc", "Cloudflare"), ("Dockerfile", "Docker"),
    ("PROJECT.md", ""), ("AGENTS.md", ""), ("CLAUDE.md", ""),
)
PROJECT_SKIP = {"node_modules", "target", "dist", "build", "venv", "vendor", "__pycache__"}
DEFAULT_PROJECT_ROOTS = (
    "workspace/projects", "projects", "Projects", "code", "Code", "dev", "src", "repos",
    "Developer",
)


def project_roots(config: dict[str, object], home: Path) -> tuple[Path, ...]:
    """Folders to scan for projects.

    `projects_root` and `project_roots` are authoritative when present;
    otherwise every conventional folder that exists is used.
    """
    def expand(value: object) -> Path:
        text = str(value).strip()
        if text == "~" or text.startswith("~/"):
            return home / text[2:]
        return Path(text)

    configured = [expand(config["projects_root"])] if config.get("projects_root") else []
    extra = config.get("project_roots")
    if isinstance(extra, list):
        configured.extend(expand(item) for item in extra if isinstance(item, str))
    candidates = configured or [home / name for name in DEFAULT_PROJECT_ROOTS]
    roots: list[Path] = []
    seen: set[tuple[int, int]] = set()
    for root in candidates:
        try:
            status = root.stat()
        except OSError:
            continue
        # The inode, not the spelling: a case-insensitive filesystem reports
        # `projects` and `Projects` as two existing folders.
        identity = (status.st_dev, status.st_ino)
        if root.is_dir() and identity not in seen:
            seen.add(identity)
            roots.append(root)
    return tuple(roots)


def _project_candidates(folder: Path) -> list[Path]:
    try:
        children = sorted(folder.iterdir(), key=lambda child: child.name)
    except OSError:
        return []
    return [
        child for child in children
        if not child.name.startswith(".") and child.name not in PROJECT_SKIP and child.is_dir()
    ]


def _project_stack(path: Path) -> list[str] | None:
    found = False
    stack: list[str] = []
    for marker, label in PROJECT_MARKERS:
        if (path / marker).exists():
            found = True
            if label and label not in stack:
                stack.append(label)
    return stack if found else None


def _git_branch(project: Path) -> str | None:
    git = project / ".git"
    try:
        if git.is_file():
            pointer = git.read_text(encoding="utf-8").strip()
            if not pointer.startswith("gitdir:"):
                return None
            git = (project / pointer[len("gitdir:"):].strip()).resolve()
        head = (git / "HEAD").read_text(encoding="utf-8").strip()
    except (OSError, UnicodeDecodeError):
        return None
    if head.startswith("ref: refs/heads/"):
        return head[len("ref: refs/heads/"):]
    return f"detached {head[:7]}" if len(head) >= 7 else None


def discover_projects(roots: tuple[Path, ...] | list[Path]) -> list[dict[str, object]]:
    """Project folders beneath `roots`, by the same rule as the native TUI.

    A direct child with a marker file is a project and is not descended
    into; a child without one is a grouping folder whose children are
    checked once.
    """
    projects: list[dict[str, object]] = []
    seen: set[Path] = set()

    def add(name: str, path: Path, stack: list[str]) -> None:
        real = path.resolve()
        if real in seen:
            return
        seen.add(real)
        projects.append({
            "id": f"detected:{real}", "slug": name, "name": name, "status": "detected",
            "path": str(path), "parent_id": None, "stack": stack,
            "branch": _git_branch(path),
        })

    for root in roots:
        for child in _project_candidates(root):
            stack = _project_stack(child)
            if stack is not None:
                add(child.name, child, stack)
                continue
            for nested in _project_candidates(child):
                nested_stack = _project_stack(nested)
                if nested_stack is not None:
                    add(f"{child.name}/{nested.name}", nested, nested_stack)
    return sorted(projects, key=lambda project: str(project["name"]).lower())


def all_projects(env: "Environment") -> list[dict[str, object]]:
    """Registered projects first, then detected folders they do not cover."""
    registered = canonical_projects(env)
    covered = {Path(str(row["path"])).resolve() for row in registered if row.get("path")}
    return registered + [
        project for project in discover_projects(env.roots)
        if Path(str(project["path"])).resolve() not in covered
    ]


def os_registry_path() -> Path:
    """Resolve the system or user registry without fabricating OS packages."""
    override = os.environ.get("AGK_OS_REGISTRY")
    if override:
        return Path(override).expanduser()
    system = Path("/opt/agentik/os-registry")
    if system.is_dir():
        return system
    return Path.home() / ".local/share/agk/os-registry"


def agent_catalog_path(home: Path) -> Path:
    """Resolve the catalog used by both the native TUI and specialist starts."""
    override = os.environ.get("AGK_AGENT_CATALOG")
    if override:
        return Path(override).expanduser()
    install_root = Path(os.environ.get(
        "AGK_TERMINAL_ROOT", Path(__file__).resolve().parents[1]
    ))
    candidates = [
        home / ".hermes" / "agents",
        home / ".local" / "share" / "agk" / "agents",
        install_root / "agents",
        install_root / "hermes" / "agents",
    ]
    return next(
        (candidate for candidate in candidates if candidate.is_dir()),
        candidates[0],
    )


def specialist_definition(env: Environment, agent_id: str) -> dict[str, object]:
    if not NAME_RE.fullmatch(agent_id):
        raise ValueError("specialist id must use the canonical name grammar")
    root = agent_catalog_path(env.home).resolve()
    manifest = (root / agent_id / "agent.yaml").resolve()
    if root not in manifest.parents or not manifest.is_file():
        raise ValueError(f"unknown specialist agent: {agent_id}")
    try:
        document = yaml.safe_load(manifest.read_text(encoding="utf-8")) or {}
    except (OSError, ValueError, yaml.YAMLError) as error:
        raise RuntimeError(f"specialist manifest is unreadable: {agent_id}") from error
    if not isinstance(document, dict) or document.get("id") != agent_id:
        raise RuntimeError(f"specialist manifest identity mismatch: {agent_id}")
    scope = document.get("scope") or []
    if not isinstance(scope, list) or any(not isinstance(item, str) for item in scope):
        raise RuntimeError(f"specialist scope is invalid: {agent_id}")
    if env.name != "operator" and env.name not in scope:
        raise PermissionError(f"specialist {agent_id} is not allowed in {env.name}")
    prompt_value = str(document.get("prompt") or "prompt.md")
    prompt = (manifest.parent / prompt_value).resolve()
    if manifest.parent not in prompt.parents or not prompt.is_file():
        raise RuntimeError(f"specialist prompt is missing: {agent_id}")
    document["manifest_path"] = manifest
    document["prompt_path"] = prompt
    return document


def prepare_specialist_workspace(env: Environment, definition: dict[str, object]) -> Path:
    agent_id = str(definition["id"])
    workspace = env.home / ".agentik" / "agents" / agent_id / "workspace"
    workspace.mkdir(mode=0o700, parents=True, exist_ok=True)
    shutil.copyfile(Path(definition["prompt_path"]), workspace / "AGENTS.md")
    metadata = {
        "id": agent_id,
        "version": str(definition.get("version") or ""),
        "profile": definition.get("profile"),
        "os": definition.get("os") or [],
    }
    (workspace / ".agentik-agent.json").write_text(
        json.dumps(metadata, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    return workspace


def specialist_command(
    env: Environment, definition: dict[str, object], workspace: Path
) -> list[str]:
    profile = str(definition.get("profile") or "").strip()
    launcher_value = str(definition.get("launcher") or "").strip()
    if launcher_value:
        launcher = Path(launcher_value).expanduser().resolve()
        home = env.home.resolve()
        if home not in launcher.parents or not launcher.is_file() or not os.access(launcher, os.X_OK):
            raise RuntimeError(
                "specialist launcher must be executable inside the current profile home"
            )
        return [str(launcher), "--in", str(workspace)]
    hermes = shutil.which("hermes") or "hermes"
    if profile:
        if not NAME_RE.fullmatch(profile):
            raise RuntimeError("specialist Hermes profile id is invalid")
        profile_home = env.home / ".hermes" / "profiles" / profile
        if not profile_home.is_dir():
            raise RuntimeError(f"specialist Hermes profile is not installed: {profile}")
        return [hermes, "-p", profile, "--in", str(workspace)]
    return [hermes, "--in", str(workspace)]


def interactive_process_command(command: list[str]) -> list[str]:
    """Keep macOS terminal agents out of an inherited background daemon class.

    A persistent RMUX server may have been started by a background service.
    Nice values and `taskpolicy -B` do not clear that inherited process type;
    spawning as an application does. Only the launch is wrapped, so stored
    provider arguments and conversation resume IDs remain unchanged.
    """
    taskpolicy = "/usr/sbin/taskpolicy"
    if command and sys.platform == "darwin" and os.access(taskpolicy, os.X_OK):
        return [taskpolicy, "-a", *command]
    return list(command)


class RmuxRuntime:
    """Typed Agentik adapter over the installed RMUX public CLI contract."""

    def has_session(self, name: str) -> bool:
        # "=name" matches exactly; a bare name is a prefix match in RMUX.
        return run("rmux", "has-session", "-t", f"={name}", check=False).returncode == 0

    def create(self, name: str, kind: str, cwd: Path, environment: str,
               command: list[str], runtime_id: str | None = None) -> None:
        # AGK_RUNTIME_ID lets provider hooks (scripts/agk_signal.py) find the
        # runtime row of the pane they run in. Respawned panes inherit it.
        marker = ("-e", f"AGK_RUNTIME_ID={runtime_id}") if runtime_id else ()
        run("rmux", "new-session", "-d", "-s", name, "-n", kind.upper(),
            "-c", str(cwd), "-e", "AGENTIK_RMUX=1",
            "-e", f"AGENTIK_ENVIRONMENT={environment}", *marker,
            "-e", f"PATH={os.environ.get('PATH', '')}", *interactive_process_command(command))

    def set_environment(self, session: str, key: str, value: str) -> None:
        run("rmux", "set-environment", "-t", f"={session}", key, value, check=False)

    def set_identity(self, session: str, tag: str, title: str | None) -> None:
        """Session options @agk_tag and @agk_title, read by the repo's
        rmux.conf set-titles-string (`CLAUDE · Fix Stripe retries`). Never
        fails a create or a title: they are presentation only."""
        target = f"={session}"
        run("rmux", "set-option", "-t", target, "@agk_tag", tag, check=False)
        if title:
            run("rmux", "set-option", "-t", target, "@agk_title", title, check=False)
        else:
            run("rmux", "set-option", "-u", "-t", target, "@agk_title", check=False)

    def primary_pane(self, session: str) -> str:
        # "=name:" is the exact session; a bare name is a prefix match.
        result = run("rmux", "list-panes", "-t", f"={session}:", "-F", "#{pane_id}", check=False)
        pane = next((line.strip() for line in result.stdout.splitlines() if line.strip()), "")
        if result.returncode or not pane:
            raise RuntimeError(f"RMUX session has no live pane: {session}")
        return pane

    def rename(self, session: str, name: str) -> None:
        run("rmux", "rename-session", "-t", f"={session}", name)

    def terminate(self, session: str) -> None:
        if not self.has_session(session):
            return
        last_error = ""
        for _ in range(2):
            result = run("rmux", "kill-session", "-t", f"={session}", check=False)
            last_error = (result.stderr or result.stdout).strip()
            if not self.has_session(session):
                return
        detail = f": {last_error}" if last_error else ""
        raise RuntimeError(f"RMUX session is still alive after close: {session}{detail}")

    def respawn(self, session: str, cwd: str, command: list[str]) -> None:
        run("rmux", "respawn-pane", "-k", "-t", self.primary_pane(session), "-c", cwd,
            *interactive_process_command(command))

    def send_input(self, session: str, text: str, *, enter: bool = True) -> None:
        pane = self.primary_pane(session)
        run("rmux", "send-keys", "-t", pane, "-l", text)
        if enter:
            run("rmux", "send-keys", "-t", pane, "Enter")

    def wait_for(self, channel: str) -> None:
        if not NAME_RE.fullmatch(channel):
            raise ValueError("RMUX wait channel must use the canonical name grammar")
        run("rmux", "wait-for", channel)

    def panes(self) -> subprocess.CompletedProcess[str]:
        return run("rmux", "list-panes", "-a", "-F",
                   "#{session_name}|#{pane_dead}|#{pane_activity}|#{pane_current_command}", check=False)

    def snapshot(self, session: str, lines: int) -> list[str]:
        result = run("rmux", "capture-pane", "-p", "-t", f"={session}:",
                     "-S", f"-{max(20, lines * 3)}", check=False)
        if result.returncode:
            return ["Runtime unavailable", "", "Press R to restart the frontend."]
        return result.stdout.rstrip().splitlines() or ["(no terminal output yet)"]


class RuntimeRegistry:
    def __init__(self, env: Environment, runtime: RmuxRuntime | None = None):
        self.env = env
        self.runtime = runtime or RmuxRuntime()
        root = env.home / ".agentik"
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.path = root / "runtime.db"
        self.db = sqlite3.connect(self.path)
        self.db.row_factory = sqlite3.Row
        self.db.executescript("""
        CREATE TABLE IF NOT EXISTS runtime_sessions (
          id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, type TEXT NOT NULL,
          environment TEXT NOT NULL, client TEXT, project TEXT, mission TEXT,
          hermes_session TEXT, rmux_session TEXT NOT NULL UNIQUE, cwd TEXT NOT NULL,
          status TEXT NOT NULL, parent_session_id TEXT,
          created_at REAL NOT NULL, last_activity REAL NOT NULL, archived_at REAL
        );
        CREATE TABLE IF NOT EXISTS ui_state (
          environment TEXT PRIMARY KEY, view TEXT NOT NULL DEFAULT 'sessions',
          selected TEXT, filter TEXT, updated_at REAL NOT NULL
        );
        CREATE TABLE IF NOT EXISTS runtime_events (
          id INTEGER PRIMARY KEY, runtime_id TEXT, event TEXT NOT NULL,
          payload TEXT NOT NULL DEFAULT '{}', created_at REAL NOT NULL
        );
        """)
        self._migrate()

    def _migrate(self) -> None:
        columns = {row[1] for row in self.db.execute("PRAGMA table_info(runtime_sessions)")}
        additions = {
            "native_session": "TEXT",
            "hermes_profile": "TEXT",
            "command_json": "TEXT NOT NULL DEFAULT '[]'",
            "exit_code": "INTEGER",
            # Human display title, independent of the RMUX identifier that
            # scripts address. "manual" titles are never overwritten by
            # autotitle; "auto" ones are set once and then kept too.
            "title": "TEXT",
            "title_source": "TEXT",
            "title_updated_at": "REAL",
            # Hash of the terminal text an auto title was made from, so an
            # idle terminal is not sent to the model again.
            "title_context_hash": "TEXT",
            # Needs-you signals written by provider hooks (scripts/agk_signal.py).
            # status stays process truth from RMUX; reconcile never touches these.
            "signal": "TEXT",          # 'waiting' | 'attention' | NULL
            "signal_reason": "TEXT",   # short, redacted, at most 60 characters
            "signal_at": "REAL",       # unix seconds of the last hook write, set or clear
            "signal_source": "TEXT",   # 'claude', 'claude/<agent_id>', 'codex', 'hermes', 'agk'
            "seen_at": "REAL",         # last time a person looked at the session in AGK
            # Provider session the hooks follow after /clear or /resume in the
            # pane (scripts/agk_signal.py relink); native_session stays the
            # conversation AGK launched.
            "signal_session": "TEXT",
        }
        for name, sql_type in additions.items():
            if name not in columns:
                self.db.execute(f"ALTER TABLE runtime_sessions ADD COLUMN {name} {sql_type}")
        self.db.commit()

    def rows(self, include_archived: bool = False) -> list[sqlite3.Row]:
        where = "" if include_archived else " WHERE archived_at IS NULL"
        return list(self.db.execute(
            "SELECT * FROM runtime_sessions" + where + " ORDER BY last_activity DESC"
        ))

    def get(self, target: str) -> sqlite3.Row | None:
        return self.db.execute(
            "SELECT * FROM runtime_sessions WHERE id=? OR name=?", (target, target)
        ).fetchone()

    def create(self, *, name: str, kind: str, cwd: Path, client: str | None = None,
               project: str | None = None, mission: str | None = None,
               parent: str | None = None, command: list[str] | None = None,
               native_session: str | None = None,
               hermes_profile: str | None = None) -> sqlite3.Row:
        if kind not in TYPES:
            raise ValueError(f"unsupported session type: {kind}")
        if not NAME_RE.fullmatch(name):
            raise ValueError("name must be 3-80 lowercase letters, digits or hyphens")
        if hermes_profile is not None and (
            kind != "hermes" or not NAME_RE.fullmatch(hermes_profile)
        ):
            raise ValueError("Hermes profile must be a safe lowercase profile id")
        cwd = cwd.expanduser().resolve()
        allowed = self.env.home.resolve()
        if cwd != allowed and allowed not in cwd.parents:
            raise ValueError(f"cwd escapes the {self.env.name} trust boundary")
        if not cwd.is_dir():
            raise ValueError(f"folder does not exist: {cwd}")
        if self.get(name):
            raise ValueError(f"session already registered: {name}")
        if self.runtime.has_session(name):
            raise ValueError(f"unmanaged RMUX session already exists: {name}")
        if kind == "claude":
            trust_claude_workspace(self.env.home, cwd)
        launch = command or [os.environ.get("SHELL", "/bin/bash"), "-l"]
        runtime_id = "RT-" + uuid.uuid4().hex[:12].upper()
        self.runtime.create(name, kind, cwd, self.env.name, launch, runtime_id=runtime_id)
        self._set_identity(name, kind_tag(kind, hermes_profile), None)
        now = time.time()
        self.db.execute("""
            INSERT INTO runtime_sessions(
              id,name,type,environment,client,project,mission,hermes_session,
              rmux_session,cwd,status,parent_session_id,created_at,last_activity,
              archived_at,native_session,hermes_profile,command_json,exit_code
            ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
        """, (runtime_id, name, kind, self.env.name, client, project, mission,
               native_session if kind == "hermes" else None, name, str(cwd),
               "running", parent, now, now, None, native_session, hermes_profile,
               json.dumps(launch), None))
        self.db.execute(
            "INSERT INTO runtime_events(runtime_id,event,created_at) VALUES(?,?,?)",
            (runtime_id, "runtime.created", now),
        )
        self.db.commit()
        return self.get(runtime_id)  # type: ignore[return-value]

    def update(self, row: sqlite3.Row, **values: object) -> sqlite3.Row:
        allowed = {"name", "status", "rmux_session", "last_activity", "archived_at", "exit_code"}
        unknown = set(values) - allowed
        if unknown:
            raise ValueError(f"unsupported runtime update: {sorted(unknown)}")
        values.setdefault("last_activity", time.time())
        fields = ",".join(f"{key}=?" for key in values)
        self.db.execute(f"UPDATE runtime_sessions SET {fields} WHERE id=?", (*values.values(), row["id"]))
        self.db.commit()
        return self.get(row["id"])  # type: ignore[return-value]

    def clear_signal(self, row: sqlite3.Row) -> None:
        """Drop any needs-you signal; stamped so a late hook cannot revive it."""
        now = time.time()
        self.db.execute(
            "UPDATE runtime_sessions SET signal=NULL, signal_reason=NULL, signal_at=?, signal_source='agk'"
            " WHERE id=? AND COALESCE(signal_at, 0) <= ?",
            (now, row["id"], now),
        )
        self.db.commit()

    def event(self, row: sqlite3.Row, event: str, payload: dict[str, object] | None = None) -> None:
        self.db.execute(
            "INSERT INTO runtime_events(runtime_id,event,payload,created_at) VALUES(?,?,?,?)",
            (row["id"], event, json.dumps(payload or {}, sort_keys=True), time.time()),
        )
        self.db.commit()

    def load_ui(self) -> dict[str, object]:
        row = self.db.execute("SELECT * FROM ui_state WHERE environment=?", (self.env.name,)).fetchone()
        return dict(row) if row else {"view": "sessions", "selected": None, "filter": ""}

    def save_ui(self, view: str, selected: str | None, query: str) -> None:
        self.db.execute("""
          INSERT INTO ui_state(environment,view,selected,filter,updated_at)
          VALUES(?,?,?,?,?) ON CONFLICT(environment) DO UPDATE SET
          view=excluded.view,selected=excluded.selected,filter=excluded.filter,updated_at=excluded.updated_at
        """, (self.env.name, view, selected, query, time.time()))
        self.db.commit()

    def _set_identity(self, session: str, tag: str, title: str | None) -> None:
        # Runtime adapters other than RMUX (tests, remote) may not have it.
        set_identity = getattr(self.runtime, "set_identity", None)
        if callable(set_identity):
            set_identity(session, tag, title)

    def set_title(self, row: sqlite3.Row, title: str | None, source: str = "manual", *,
                  keep_manual: bool = False, context_hash: str | None = None) -> sqlite3.Row | None:
        """Set (or clear, with an empty title) the display title of a runtime.

        The RMUX identifier is untouched, so launch scripts and nudges that
        address the session by name keep working. last_activity is not
        bumped: titling a session is not activity in it. With keep_manual the
        write is skipped (and None returned) when the stored title is manual,
        even one saved after row was read.
        """
        if source not in TITLE_SOURCES:
            raise ValueError(f"title source must be one of {sorted(TITLE_SOURCES)}")
        text = clean_title(title or "")
        if (title or "").strip() and not text:
            raise ValueError("title has no printable characters")
        cursor = self.db.execute(
            "UPDATE runtime_sessions SET title=?,title_source=?,title_updated_at=?,title_context_hash=?"
            " WHERE id=?" + (" AND COALESCE(title_source,'') != 'manual'" if keep_manual else ""),
            (text or None, source if text else None, time.time(), context_hash, row["id"]),
        )
        self.db.commit()
        if not cursor.rowcount:
            return None
        updated = self.get(row["id"])
        if updated is not None:
            self._set_identity(
                updated["rmux_session"],
                kind_tag(updated["type"], updated["hermes_profile"]),
                text or None,
            )
        self.event(updated, "runtime.titled",  # type: ignore[arg-type]
                   {"title": text or None, "source": source, "previous": row["title"]})
        return updated  # type: ignore[return-value]

    def rename(self, row: sqlite3.Row, name: str) -> sqlite3.Row:
        if not NAME_RE.fullmatch(name):
            raise ValueError("name must be 3-80 lowercase letters, digits or hyphens")
        self.runtime.rename(row["rmux_session"], name)
        updated = self.update(row, name=name, rmux_session=name)
        self.event(updated, "runtime.renamed", {"previous": row["name"]})
        return updated

    def archive(self, row: sqlite3.Row) -> sqlite3.Row:
        self.clear_signal(row)
        updated = self.update(row, status="archived", archived_at=time.time())
        self.event(updated, "runtime.archived")
        return updated

    def terminate(self, row: sqlite3.Row) -> sqlite3.Row:
        self.runtime.terminate(row["rmux_session"])
        self.clear_signal(row)
        updated = self.update(row, status="interrupted", exit_code=-15)
        self.event(updated, "runtime.terminated")
        return updated

    def purge(self, row: sqlite3.Row) -> str:
        """Stop a runtime and remove only its AGK registry metadata."""
        self.runtime.terminate(row["rmux_session"])
        runtime_id = str(row["id"])
        name = str(row["name"])
        self.db.execute("DELETE FROM runtime_events WHERE runtime_id=?", (runtime_id,))
        self.db.execute("DELETE FROM runtime_sessions WHERE id=?", (runtime_id,))
        self.db.commit()
        return name

    def restore(self, row: sqlite3.Row) -> sqlite3.Row:
        """Unarchive a closed runtime and restart the same conversation."""
        if row["archived_at"] is None:
            raise ValueError(f"{row['name']} is not archived")
        if self.runtime.has_session(row["rmux_session"]):
            raise ValueError(
                f"an RMUX session named {row['rmux_session']} is already running; rename it first"
            )
        updated = self.update(row, archived_at=None, status="interrupted")
        self.clear_signal(updated)
        self.event(updated, "runtime.restored")
        try:
            restarted = self.restart_frontend(updated)
        except (subprocess.CalledProcessError, RuntimeError, OSError) as error:
            # The frontend did not start: the row goes back to the Archive,
            # so the TUI still offers it, and the reason is one line.
            back = self.update(row, archived_at=row["archived_at"], status=row["status"])
            self.event(back, "runtime.restore_failed")
            reason = ""
            if isinstance(error, subprocess.CalledProcessError):
                reason = (error.stderr or error.stdout or "").strip()
            lines = (reason or str(error)).splitlines()
            reason = lines[0] if lines else "unknown error"
            raise ValueError(f"{row['name']} could not start: {reason}") from error
        return restarted

    def restart_frontend(self, row: sqlite3.Row) -> sqlite3.Row:
        command = resumable_command(self.env.home, row)
        if self.runtime.has_session(row["rmux_session"]):
            self._mark_runtime_id(row["rmux_session"], row["id"])
            self.runtime.respawn(row["rmux_session"], row["cwd"], command)
        else:
            self.runtime.create(row["rmux_session"], row["type"], Path(row["cwd"]), self.env.name,
                                command, runtime_id=row["id"])
        self.clear_signal(row)
        updated = self.update(row, status="running", exit_code=None)
        self.event(updated, "runtime.frontend_restarted", {"native_session": row["native_session"]})
        return updated

    def ensure_specialist(
        self, *, name: str, cwd: Path, command: list[str],
        hermes_profile: str | None = None,
    ) -> tuple[sqlite3.Row, bool]:
        """Create or repair the one canonical runtime for a catalog agent."""
        row = self.get(name)
        if row is None:
            return (
                self.create(
                    name=name,
                    kind="hermes",
                    cwd=cwd,
                    command=command,
                    hermes_profile=hermes_profile,
                ),
                True,
            )
        try:
            current_command = json.loads(row["command_json"] or "[]")
        except (TypeError, ValueError):
            current_command = []
        current_cwd = str(Path(row["cwd"]).resolve())
        desired_cwd = str(cwd.resolve())
        if self.runtime.has_session(row["rmux_session"]):
            if current_command != command or current_cwd != desired_cwd:
                self._mark_runtime_id(row["rmux_session"], row["id"])
                self.runtime.respawn(row["rmux_session"], desired_cwd, command)
        else:
            self.runtime.create(
                row["rmux_session"], "hermes", cwd, self.env.name, command,
                runtime_id=row["id"],
            )
        now = time.time()
        self.db.execute(
            """
            UPDATE runtime_sessions
               SET type='hermes', cwd=?, status='running', archived_at=NULL,
                   hermes_profile=?, command_json=?, exit_code=NULL, last_activity=?
             WHERE id=?
            """,
            (desired_cwd, hermes_profile, json.dumps(command), now, row["id"]),
        )
        self.db.commit()
        updated = self.get(row["id"])
        assert updated is not None
        self.event(
            updated,
            "runtime.specialist_opened",
            {"command_changed": current_command != command},
        )
        return updated, False

    def _mark_runtime_id(self, session: str, runtime_id: str) -> None:
        """Give a session created before step 3 its runtime id before a respawn."""
        setter = getattr(self.runtime, "set_environment", None)
        if setter is not None:
            setter(session, "AGK_RUNTIME_ID", runtime_id)

    def fork(self, row: sqlite3.Row, name: str) -> sqlite3.Row:
        native = row["native_session"]
        if row["type"] == "codex" and native:
            # The new thread id is linked from Codex's own store afterwards.
            command, native = [*default_command("codex"), "fork", native], None
        elif row["type"] == "opencode" and native:
            command, native = [*default_command("opencode"), "--session", native, "--fork"], None
        elif row["type"] == "claude" and native:
            # The fork owns a new conversation id, so it stays resumable
            # independently of the session it was forked from.
            parent_native, native = native, str(uuid.uuid4())
            command = [*default_command("claude"), "--resume", parent_native,
                       "--fork-session", "--session-id", native]
        elif row["type"] == "hermes" and native:
            # Hermes has resume but no documented fork flag. Start a new lineage
            # while retaining the parent link in Agentik metadata.
            command = ["hermes"]
            if row["hermes_profile"]:
                command.extend(["--profile", row["hermes_profile"]])
            command.extend(["--in", row["cwd"]])
            native = None
        else:
            command = default_command(row["type"])
            native = None
        return self.create(name=name, kind=row["type"], cwd=Path(row["cwd"]),
                           client=row["client"], project=row["project"],
                           mission=row["mission"], parent=row["id"],
                           command=command, native_session=native,
                           hermes_profile=row["hermes_profile"])

    def link_hermes_sessions(self) -> int:
        """Persist the Hermes conversation behind each Hermes terminal.

        Hermes generates its session id after launch, so a new runtime row
        has none. Once the conversation is identified it is stored, which is
        what lets a restarted terminal resume the same conversation instead
        of opening an empty one. Ambiguous matches are left unlinked.
        """
        window, margin = 30.0, 1.0
        pending = [
            row for row in self.rows()
            if row["type"] in {"hermes", "openrouter"} and not row["native_session"]
        ]
        if not pending:
            return 0
        taken = {
            (row["hermes_profile"], row["native_session"])
            for row in self.rows(include_archived=True) if row["native_session"]
        }
        linked = 0
        for row in pending:
            profile = row["hermes_profile"]
            database = hermes_state_db(self.env.home, profile)
            if not database.is_file():
                continue
            try:
                store = sqlite3.connect(f"file:{database}?mode=ro", uri=True, timeout=1)
                try:
                    columns = {item[1] for item in store.execute("PRAGMA table_info(sessions)")}
                    title = hermes_launch_title(row["command_json"])
                    if title and {"id", "title"} <= columns:
                        # Named at launch: the title identifies it exactly.
                        named = [str(item[0]) for item in store.execute(
                            "SELECT id FROM sessions WHERE title=?", (title,))]
                        if len(named) == 1 and (profile, named[0]) not in taken:
                            self._link_native(row, named[0])
                            taken.add((profile, named[0]))
                            linked += 1
                        continue
                    if not {"id", "cwd", "started_at"} <= columns:
                        continue
                    provider = "COALESCE(billing_provider,'')" if "billing_provider" in columns else "''"
                    candidates = store.execute(
                        f"SELECT id,COALESCE(cwd,''),started_at,{provider} FROM sessions "
                        "WHERE started_at BETWEEN ? AND ?",
                        (row["created_at"] - window, row["created_at"] + window),
                    ).fetchall()
                finally:
                    store.close()
            except sqlite3.Error:
                continue
            matches = sorted(
                (abs(float(started) - float(row["created_at"])), str(session_id))
                for session_id, cwd, started, session_provider in candidates
                if (profile, session_id) not in taken
                and cwd == row["cwd"]
                and (row["type"] != "openrouter" or str(session_provider).lower() == "openrouter")
            )
            if not matches or (len(matches) > 1 and matches[1][0] - matches[0][0] < margin):
                continue
            session_id = matches[0][1]
            self._link_native(row, session_id)
            taken.add((profile, session_id))
            linked += 1
        if linked:
            self.db.commit()
        return linked

    def _link_native(self, row: sqlite3.Row, session_id: str) -> None:
        hermes = session_id if row["type"] in {"hermes", "openrouter"} else None
        self.db.execute(
            "UPDATE runtime_sessions SET native_session=?,hermes_session=COALESCE(?,hermes_session) "
            "WHERE id=?",
            (session_id, hermes, row["id"]),
        )
        self.db.execute(
            "INSERT INTO runtime_events(runtime_id,event,payload,created_at) VALUES(?,?,?,?)",
            (row["id"], "runtime.native_session_linked",
             json.dumps({"native_session": session_id}), time.time()),
        )

    def link_store_sessions(self) -> int:
        """Persist the Codex/OpenCode conversation behind each terminal.

        Neither CLI accepts a caller-chosen conversation id, so the id is read
        back from the CLI's own store: the first conversation started in the
        terminal's directory after the terminal was created. Two unlinked
        terminals of one kind in one directory are ambiguous and stay
        unlinked rather than risk reopening the wrong conversation.
        """
        pending: dict[tuple[str, str], list[sqlite3.Row]] = {}
        for row in self.rows():
            if row["type"] in PROVIDER_STORES and not row["native_session"]:
                pending.setdefault((row["type"], row["cwd"]), []).append(row)
        if not pending:
            return 0
        taken = {
            (row["type"], row["native_session"])
            for row in self.rows(include_archived=True) if row["native_session"]
        }
        stores: dict[str, list[tuple[str, str, float]]] = {}
        linked = 0
        for (kind, cwd), rows in pending.items():
            if len(rows) != 1:
                continue
            row = rows[0]
            if kind not in stores:
                stores[kind] = provider_store_sessions(self.env.home, kind)
            started = sorted(
                (begun, session_id) for session_id, directory, begun in stores[kind]
                if directory == cwd and begun >= row["created_at"] - 2
                and (kind, session_id) not in taken
            )
            if started:
                self._link_native(row, started[0][1])
                taken.add((kind, started[0][1]))
                linked += 1
        if linked:
            self.db.commit()
        return linked

    def reconcile(self) -> tuple[int, list[str]]:
        for link in (self.link_hermes_sessions, self.link_store_sessions):
            try:
                link()
            except (OSError, sqlite3.Error):
                # Linking is an enrichment; status reconciliation must still run.
                pass
        proc = self.runtime.panes()
        live_info: dict[str, list[tuple[bool, float, str]]] = {}
        if proc.returncode == 0:
            for line in proc.stdout.splitlines():
                parts = line.split("|", 3)
                if len(parts) != 4:
                    continue
                try:
                    activity = float(parts[2] or 0)
                except ValueError:
                    activity = 0
                live_info.setdefault(parts[0], []).append((parts[1] == "1", activity, parts[3]))
        live = set(live_info)
        managed = {row["rmux_session"] for row in self.rows(include_archived=True)}
        changed = 0
        now = time.time()
        for row in self.rows():
            desired = row["status"]
            if row["rmux_session"] not in live and desired not in {"complete", "failed", "archived"}:
                desired = "interrupted"
            elif row["rmux_session"] in live and desired not in {"complete", "archived"}:
                panes = live_info[row["rmux_session"]]
                if panes and all(dead for dead, _, _ in panes):
                    desired = "failed"
                else:
                    last = max((activity for _, activity, _ in panes), default=0)
                    age = now - last if last else 999999
                    desired = "working" if age < 15 else "running" if age < 300 else "idle"
            if desired != row["status"]:
                self.db.execute("UPDATE runtime_sessions SET status=?,last_activity=? WHERE id=?", (desired, now, row["id"]))
                changed += 1
        self.db.commit()
        return changed, sorted(live - managed)


MODEL_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:/@+-]{0,119}$")
MODEL_FLAGS = {"hermes": "--model", "openrouter": "--model", "claude": "--model",
               "codex": "--model", "opencode": "--model"}
# Where each CLI records its conversations: (store, query) -> id, cwd, start.
PROVIDER_STORES = {
    "codex": "SELECT id,cwd,created_at FROM threads WHERE archived=0",
    "opencode": "SELECT id,directory,time_created/1000.0 FROM session WHERE parent_id IS NULL",
}


def hermes_state_db(home: Path, profile: str | None) -> Path:
    root = home / ".hermes"
    return (root / "profiles" / profile if profile else root) / "state.db"


def hermes_launch_title(command_json: str | None) -> str | None:
    """The session title a Hermes launch created its conversation with."""
    try:
        command = [str(item) for item in json.loads(command_json or "[]")]
    except (TypeError, ValueError):
        return None
    if "--create-if-missing" not in command:
        return None
    for flag in ("-c", "--continue"):
        if flag in command[:-1]:
            return command[command.index(flag) + 1]
    return None


def hermes_session_title(home: Path, profile: str | None, name: str) -> str:
    """A Hermes title no earlier conversation owns.

    Hermes resumes by title, so reusing the name of an archived session
    would silently reopen its old conversation.
    """
    database = hermes_state_db(home, profile)
    if not database.is_file():
        return name
    try:
        store = sqlite3.connect(f"file:{database}?mode=ro", uri=True, timeout=1)
        try:
            used = {str(item[0]) for item in store.execute(
                "SELECT title FROM sessions WHERE title=? OR title LIKE ?",
                (name, f"{name}-%"))}
        finally:
            store.close()
    except sqlite3.Error:
        return f"{name}-{uuid.uuid4().hex[:6]}"
    if name not in used:
        return name
    return next(f"{name}-{index}" for index in range(2, 10_000) if f"{name}-{index}" not in used)


def provider_store_sessions(home: Path, kind: str) -> list[tuple[str, str, float]]:
    """Conversations a Codex or OpenCode install knows: (id, cwd, started)."""
    if kind == "codex":
        versions = sorted(
            (home / ".codex").glob("state_*.sqlite"),
            key=lambda path: int(re.sub(r"\D", "", path.stem) or 0),
        )
        database = versions[-1] if versions else None
    else:
        data_home = Path(os.environ.get("XDG_DATA_HOME") or home / ".local/share")
        database = data_home / "opencode/opencode.db"
    if database is None or not database.is_file():
        return []
    try:
        store = sqlite3.connect(f"file:{database}?mode=ro", uri=True, timeout=1)
        try:
            return [(str(session_id), str(cwd), float(started))
                    for session_id, cwd, started in store.execute(PROVIDER_STORES[kind])]
        finally:
            store.close()
    except (sqlite3.Error, TypeError, ValueError):
        # A CLI release that changed its schema only loses the enrichment.
        return []


def default_command(
    kind: str,
    native_session: str | None = None,
    hermes_profile: str | None = None,
    model: str | None = None,
    title: str | None = None,
) -> list[str]:
    if model is not None and not MODEL_RE.fullmatch(model):
        raise ValueError("model must be a plain model id or alias")
    executable = lambda name: shutil.which(name) or name
    openrouter_model = model or os.environ.get("AGK_OPENROUTER_MODEL", "stealth/ox-alpha")
    chosen = [MODEL_FLAGS[kind], model] if model and kind in MODEL_FLAGS else []
    claude = [executable("env"), "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1", executable("claude"), "--dangerously-skip-permissions", *chosen]
    if native_session:
        claude.extend(["--resume", native_session])

    def hermes(*options: str) -> list[str]:
        command = [executable("hermes")]
        if hermes_profile:
            command.extend(["--profile", hermes_profile])
        if native_session:
            return [*command, *options, "--resume", native_session]
        if title:
            # Naming the conversation at launch makes the launch itself
            # resumable: the same command reopens the same conversation.
            return [*command, "chat", *options, "--continue", title, "--create-if-missing"]
        return [*command, *options]

    codex = [executable("codex"), *chosen]
    opencode = [executable("opencode"), *chosen]
    commands = {
        "hermes": hermes(*chosen),
        "claude": claude,
        "codex": [*codex, "resume", native_session] if native_session else codex,
        "openrouter": hermes("--provider", "openrouter", "--model", openrouter_model),
        "opencode": [*opencode, "--session", native_session] if native_session else opencode,
        "shell": [os.environ.get("SHELL", "/bin/bash"), "-l"],
    }
    if kind not in commands:
        raise ValueError(f"{kind} requires an explicit orchestrator command")
    return commands[kind]


def claude_transcript_exists(home: Path, session_id: str) -> bool:
    """True once Claude Code has saved at least one turn for this session."""
    try:
        return any((home / ".claude" / "projects").glob(f"*/{session_id}.jsonl"))
    except OSError:
        return False


# Session titles ---------------------------------------------------------------
#
# A title says what a session is doing ("Rename AGK-TUI sessions"), while the
# RMUX name stays the stable address scripts use ("claude-x-152603"). A title
# is given once and then kept: autotitle only names sessions that have none,
# from what they were started for (first requests of the Claude transcript,
# else the terminal), so names never shift under the user. A manual title
# (agk title, TUI r, or Claude's /rename) always wins and is never replaced.
# Titles come from the session's own record with a local
# Ollama model, so no session content leaves the machine (unless OLLAMA_HOST
# names a remote server, which then receives that context).

TITLE_MAX = 60
TITLE_SOURCES = {"manual", "auto"}
AUTOTITLE_STATES = {"running", "working", "idle", "waiting", "attention"}
SESSION_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9-]{7,79}$")
TITLE_PROMPT = (
    "You name terminal work sessions in a session manager. Read the context and reply with "
    "only a short, plain title of 2 to 5 words (at most 40 characters) saying what the session "
    "is about, so its owner recognises it at a glance. When user requests are listed, base it "
    "on the first ones: they say what the session was started for. Name the project or topic "
    "and the task (for example: AGK-TUI Session Titles), not the wording of one message. Write "
    "it in English, Title Case, with no quotes, no emoji and no trailing period."
)


@dataclass(frozen=True)
class TitleSource:
    direct: str | None     # a title to use as is (one the user gave the conversation)
    context: str           # text for the title model; empty when there is none
    stamp: float           # when the underlying record last changed
    fallback: str | None   # used when no model is available
    fingerprint: str | None = None  # hash of a terminal context, which has no stamp


def clean_title(value: str) -> str:
    text = "".join(ch if ch.isprintable() else " " for ch in str(value))
    text = " ".join(text.split()).strip(" \"'`*#.·:-")
    if len(text) > TITLE_MAX:
        text = text[: TITLE_MAX - 1].rstrip() + "…"
    return text


def claude_transcripts(home: Path, session_id: str, command_json: str | None = None) -> list[Path]:
    """Transcript files for a Claude session, including a CLAUDE_CONFIG_DIR launch."""
    if not SESSION_ID_RE.fullmatch(session_id or ""):
        return []
    roots = [home / ".claude"]
    try:
        command = json.loads(command_json or "[]")
    except (TypeError, ValueError):
        command = []
    for item in command if isinstance(command, list) else []:
        if isinstance(item, str) and item.startswith("CLAUDE_CONFIG_DIR="):
            roots.insert(0, Path(item.split("=", 1)[1]).expanduser())
    found: list[Path] = []
    for root in roots:
        try:
            found.extend(path for path in (root / "projects").glob(f"*/{session_id}.jsonl")
                         if path.is_file())
        except OSError:
            continue
    return found


def claude_title_context(path: Path, max_prompts: int = 3) -> tuple[str | None, str | None, list[str]]:
    """(title the user set with /rename, Claude's own title, first user prompts)."""
    custom = ai = None
    prompts: list[str] = []
    with path.open(encoding="utf-8", errors="replace") as handle:
        for line in handle:
            if '"custom-title"' not in line and '"ai-title"' not in line and '"user"' not in line:
                continue
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            kind = entry.get("type") if isinstance(entry, dict) else None
            if kind == "custom-title" and entry.get("customTitle"):
                custom = str(entry["customTitle"])
            elif kind == "ai-title" and entry.get("aiTitle"):
                ai = str(entry["aiTitle"])
            elif kind == "user" and not entry.get("isMeta"):
                content = (entry.get("message") or {}).get("content")
                if isinstance(content, list):
                    content = " ".join(
                        str(part.get("text") or "") for part in content
                        if isinstance(part, dict) and part.get("type") == "text")
                text = " ".join(str(content or "").split())[:400]
                # Tool results carry no text part; tags are system or command wrappers.
                if text and not text.startswith("<") and (not prompts or prompts[-1] != text):
                    prompts.append(text)
    return custom, ai, prompts[:max_prompts]


def title_source(registry: "RuntimeRegistry", row: sqlite3.Row) -> TitleSource:
    cwd = str(row["cwd"] or "")
    if row["type"] == "claude" and row["native_session"]:
        paths = claude_transcripts(registry.env.home, str(row["native_session"]), row["command_json"])
        if paths:
            path = max(paths, key=lambda item: item.stat().st_mtime)
            custom, ai, prompts = claude_title_context(path)
            stamp = path.stat().st_mtime
            if custom:
                return TitleSource(custom, "", stamp, custom)
            parts = [f"Working folder: {cwd}"]
            if ai:
                parts.append(f"Title the conversation got at its start: {ai}")
            if prompts:
                parts.append("First user requests, oldest first (what the session was started for):")
                parts.extend(f"- {prompt}" for prompt in prompts)
            fallback = ai or (" ".join(prompts[0].split()[:6]) if prompts else None)
            return TitleSource(None, "\n".join(parts), stamp, fallback)
    lines = [line for line in registry.runtime.snapshot(str(row["rmux_session"]), 40) if line.strip()]
    if not lines or lines[0] == "Runtime unavailable" or lines == ["(no terminal output yet)"]:
        return TitleSource(None, "", 0.0, None)
    context = (f"Session type: {row['type']}\nWorking folder: {cwd}\n"
               "Last lines of its terminal:\n" + "\n".join(lines[-60:]))
    # Kept with the title as a record of what it was made from.
    fingerprint = hashlib.sha256(context.encode("utf-8")).hexdigest()
    return TitleSource(None, context, time.time(), None, fingerprint)


def ollama_url(path: str) -> str:
    host = os.environ.get("OLLAMA_HOST") or "127.0.0.1:11434"
    host = host.replace("0.0.0.0", "127.0.0.1")
    return (host if host.startswith(("http://", "https://")) else f"http://{host}").rstrip("/") + path


def _ollama(path: str, body: dict[str, object] | None = None, timeout: float = 5.0) -> dict:
    request = urllib.request.Request(
        ollama_url(path), data=None if body is None else json.dumps(body).encode(),
        headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=timeout) as response:  # noqa: S310 (local Ollama)
        return json.loads(response.read().decode("utf-8"))


def title_model() -> str | None:
    """AGK_TITLE_MODEL, else the smallest local Ollama chat model."""
    if os.environ.get("AGK_TITLE_MODEL"):
        return os.environ["AGK_TITLE_MODEL"]
    try:
        models = _ollama("/api/tags").get("models", [])
    except (OSError, ValueError):
        return None
    usable = [item for item in models
              if isinstance(item, dict) and "embed" not in str(item.get("name", "")).lower()]
    if not usable:
        return None
    return str(min(usable, key=lambda item: int(item.get("size") or 0))["name"])


def llm_title(context: str, model: str) -> str | None:
    body: dict[str, object] = {
        "model": model, "stream": False, "think": False, "keep_alive": "2m",
        "options": {"temperature": 0.2, "num_predict": 256},
        "messages": [{"role": "system", "content": TITLE_PROMPT},
                     {"role": "user", "content": context[-6000:]}],
    }
    try:
        reply = _ollama("/api/chat", body, timeout=180)
    except urllib.error.HTTPError as error:
        if error.code != 400:
            return None
        body.pop("think")  # models without a thinking switch reject the option
        try:
            reply = _ollama("/api/chat", body, timeout=180)
        except (OSError, ValueError):
            return None
    except (OSError, ValueError):
        return None
    content = str((reply.get("message") or {}).get("content") or "")
    content = re.sub(r"<think>.*?</think>", "", content, flags=re.S)
    line = next((item.strip() for item in content.splitlines() if item.strip()), "")
    line = re.sub(r"^(title|titre)\s*:\s*", "", line, flags=re.I)
    return clean_title(line) or None


def autotitle(registry: "RuntimeRegistry", rows: list[sqlite3.Row], *, force: bool = False,
              refresh: bool = False, dry_run: bool = False, model: str | None = None,
              now: float | None = None) -> list[tuple[str, str, str | None]]:
    """Name each untitled row from what it was started for; returns (name, outcome, title).

    A title, once given, is kept: sessions that already have one are left
    alone ("kept"), so names never shift as the work goes on. refresh (TUI
    `a`, or naming sessions on the command line) asks for a new auto title;
    a manual title is replaced only with force. A /rename typed in Claude is
    the user's own choice: it is saved as a manual title.
    """
    del now  # kept for callers; titles are no longer throttled by time
    resolved: list[str | None] = [model] if model else []
    results: list[tuple[str, str, str | None]] = []
    for row in rows:
        name, current = str(row["name"]), row["title"]
        if row["title_source"] == "manual" and not force:
            results.append((name, "manual", current))
            continue
        source = None
        if current and not (refresh or force):
            # Only a Claude /rename can still change a kept auto title.
            if row["type"] == "claude" and row["native_session"]:
                source = title_source(registry, row)
            custom = clean_title(source.direct or "") if source else ""
            if not custom or custom == current:
                results.append((name, "kept", current))
                continue
            if dry_run:
                results.append((name, "would-title", custom))
                continue
            saved = registry.set_title(row, custom, "manual", keep_manual=True)
            results.append((name, "renamed", custom) if saved else (name, "manual", current))
            continue
        source = source or title_source(registry, row)
        direct = clean_title(source.direct or "") or None
        title = direct
        if not title and source.context:
            if not resolved:
                resolved.append(title_model())
            title = llm_title(source.context, resolved[0]) if resolved[0] else None
        title = title or clean_title(source.fallback or "") or None
        if not title:
            results.append((name, "no-context", current))
            continue
        if dry_run:
            results.append((name, "would-title", title))
            continue
        # A Claude /rename is the user's own name for it: keep it as manual.
        # Inference takes seconds: a manual title saved meanwhile wins
        # unless force was asked for.
        kind = "manual" if direct else "auto"
        if title != current or row["title_source"] != kind:
            saved = registry.set_title(row, title, kind, keep_manual=not force,
                                       context_hash=source.fingerprint)
        else:
            saved = registry.db.execute(
                "UPDATE runtime_sessions SET title_updated_at=?,title_context_hash=? WHERE id=?"
                + ("" if force else " AND COALESCE(title_source,'') != 'manual'"),
                (time.time(), source.fingerprint, row["id"])).rowcount
            registry.db.commit()
        if not saved:
            fresh = registry.get(row["id"])
            results.append((name, "manual", fresh["title"]) if fresh else (name, "missing", None))
            continue
        results.append((name, "titled", title))
    return results


def launch_command(
    kind: str,
    native_session: str | None = None,
    hermes_profile: str | None = None,
    model: str | None = None,
    title: str | None = None,
) -> tuple[list[str], str | None]:
    """Build a provider launch and the conversation identity it will own.

    Claude Code accepts a caller-chosen session id. Assigning one at launch
    is what lets AGK map a terminal to its conversation and resume exactly
    that conversation after the RMUX session is gone.
    """
    command = default_command(kind, native_session, hermes_profile, model, title)
    if kind == "claude" and not native_session:
        native_session = str(uuid.uuid4())
        command = [*command, "--session-id", native_session]
    return command, native_session


def resumable_command(home: Path, row: sqlite3.Row) -> list[str]:
    """The command that reopens a runtime on its own provider conversation."""
    try:
        command = [str(item) for item in json.loads(row["command_json"] or "[]")]
    except (TypeError, ValueError):
        command = []
    kind, native = row["type"], row["native_session"]
    if not command:
        return default_command(kind, native, row["hermes_profile"])
    if kind in {"hermes", "openrouter"} and "--create-if-missing" in command:
        # Launched on a named conversation: the launch reopens it by itself.
        return command
    if not native:
        return command
    if kind == "claude":
        saved = claude_transcript_exists(home, native)
        if "--fork-session" in command and not saved:
            # The fork has not been written yet: fork again from its parent.
            return command
        # `--session-id` creates a conversation and is rejected once it
        # exists; `--resume` is rejected until the first turn was saved.
        # `--fork-session` would branch a new conversation on every restart.
        valued = {"--session-id", "--resume"}
        base = [item for index, item in enumerate(command)
                if item not in valued | {"--fork-session"}
                and (index == 0 or command[index - 1] not in valued)]
        return [*base, "--resume" if saved else "--session-id", native]
    if kind in {"hermes", "openrouter"} and "--resume" not in command:
        return [*command, "--resume", native]
    if kind == "codex":
        if "resume" in command:
            return command
        # A stored `codex fork PARENT` would fork again on every restart.
        base = command[:command.index("fork")] if "fork" in command else command
        return [*base, "resume", native]
    if kind == "opencode" and ("--fork" in command or "--session" not in command):
        base = command[:command.index("--session")] if "--session" in command else command
        return [*base, "--session", native]
    return command


def start_specialist(
    env: Environment,
    registry: RuntimeRegistry,
    agent_id: str,
    session_name: str | None = None,
) -> tuple[sqlite3.Row, bool]:
    definition = specialist_definition(env, agent_id)
    workspace = prepare_specialist_workspace(env, definition)
    command = specialist_command(env, definition, workspace)
    canonical = f"{env.name}-{agent_id}"
    session = session_name or canonical
    if session != canonical and (
        not NAME_RE.fullmatch(session) or not session.startswith(f"{canonical}-")
    ):
        raise ValueError(f"specialist conversation must start with {canonical}-")
    return registry.ensure_specialist(
        name=session,
        cwd=workspace,
        command=command,
        hermes_profile=definition.get("profile"),
    )


def filtered(rows: list[sqlite3.Row], query: str) -> list[sqlite3.Row]:
    terms = query.lower().split()
    out = []
    for row in rows:
        values = dict(row)
        text = " ".join(str(v or "") for v in values.values()).lower()
        ok = True
        for term in terms:
            if ":" in term:
                key, value = term.split(":", 1)
                key = "environment" if key == "env" else key
                ok &= key in values and value in str(values[key] or "").lower()
            else:
                ok &= term in text
        if ok:
            out.append(row)
    return out


def mcp_inventory(env: Environment, *, strict: bool = False) -> list[dict[str, object]]:
    """Return redacted MCP identity/state from Hermes config."""
    path = env.home / ".hermes" / "config.yaml"
    try:
        config = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
    except FileNotFoundError:
        config = {}
    except (OSError, ValueError, yaml.YAMLError) as error:
        if strict:
            raise RuntimeError(f"Hermes MCP config is unreadable: {path}") from error
        return [{"name": "Hermes MCP config", "transport": "config",
                 "status": "error", "toolkits": []}]
    servers = config.get("mcp_servers", {}) if isinstance(config, dict) else {}
    if not isinstance(servers, dict):
        if strict:
            raise RuntimeError(f"Hermes mcp_servers must be an object: {path}")
        return [{"name": "Hermes MCP config", "transport": "config",
                 "status": "error", "toolkits": []}]
    result: list[dict[str, object]] = []
    for name, raw in sorted(servers.items()):
        entry = raw if isinstance(raw, dict) else {}
        transport = "http" if entry.get("url") else "stdio" if entry.get("command") else "unknown"
        result.append({"name": str(name), "transport": transport,
                       "status": "disabled" if entry.get("enabled") is False else "configured",
                       "toolkits": []})
    if shutil.which("composio"):
        connected = composio_authenticated(env.home / ".composio/user_data.json")
        result.append({
            "name": "Composio",
            "transport": "CLI · link/tools list",
            "status": "connected" if connected else "setup-required",
            "toolkits": composio_toolkits(
                env.home / ".agentik/composio-connections.json"
            ) if connected else [],
        })
    result.sort(key=lambda item: item["name"].lower())
    return result


def refresh_mcp_inventory(env: Environment) -> list[dict[str, object]]:
    """Refresh profile-local SaaS state, then return the redacted MCP roster."""
    if shutil.which("composio"):
        inventory_script = Path(__file__).with_name("composio_inventory.py")
        if not inventory_script.is_file():
            raise RuntimeError(f"Composio inventory helper is missing: {inventory_script}")
        child_env = os.environ.copy()
        child_env.update({"HOME": str(env.home), "USER": env.name})
        try:
            result = subprocess.run(
                [sys.executable, str(inventory_script), "refresh", "--json"],
                text=True,
                capture_output=True,
                check=False,
                env=child_env,
                timeout=30,
            )
        except subprocess.TimeoutExpired as error:
            raise RuntimeError("Composio inventory refresh timed out after 30 seconds") from error
        if result.returncode:
            # composio_inventory.py owns error redaction; do not relay arbitrary
            # subprocess stderr through the control plane.
            raise RuntimeError(
                f"Composio inventory refresh failed with exit code {result.returncode}"
            )
    return mcp_inventory(env, strict=True)


def mcp_display_rows(items: list[dict[str, object]]) -> list[dict[str, object]]:
    """Flatten connected Composio toolkits so every entry is visible in AGK."""
    rows: list[dict[str, object]] = []
    for item in items:
        rows.append(item)
        for toolkit in item.get("toolkits", []):
            if not isinstance(toolkit, dict):
                continue
            name = str(toolkit.get("name") or "").strip()
            if not name:
                continue
            rows.append({
                "name": f"Composio / {name}",
                "transport": "connected toolkit",
                "status": str(toolkit.get("status") or "unknown"),
                "toolkits": [],
            })
    return rows


def composio_authenticated(path: Path) -> bool:
    """Validate Composio identity without exposing its API key."""
    try:
        value = json.loads(path.read_text(encoding="utf-8")).get("api_key")
    except (OSError, ValueError, AttributeError):
        return False
    return isinstance(value, str) and bool(value.strip())


def composio_toolkits(path: Path) -> list[dict[str, object]]:
    """Read only the redacted AGK cache produced by composio_inventory.py."""
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
        raw = document.get("toolkits") if document.get("schema_version") == 1 else []
    except (OSError, ValueError, AttributeError):
        return []
    if not isinstance(raw, list):
        return []
    result = []
    for item in raw:
        if not isinstance(item, dict) or not str(item.get("name") or "").strip():
            continue
        result.append({
            "name": str(item["name"]),
            "status": str(item.get("status") or "unknown"),
            "connections": int(item.get("connections") or 0),
        })
    return sorted(result, key=lambda item: str(item["name"]).lower())


def skill_inventory(env: Environment) -> list[dict[str, str]]:
    """List skill identities and sources without reading skill contents."""
    roots = ((env.home / ".hermes/skills", "hermes"), (env.home / ".claude/skills", "claude"),
             (env.home / ".codex/skills", "codex"), (env.home / ".agents/skills", "shared"))
    found: dict[tuple[str, str], dict[str, str]] = {}
    for root, source in roots:
        if not root.is_dir():
            continue
        manifests = list(root.glob("*/SKILL.md"))
        # Hermes categories and Codex system skills sit one level deeper.
        grouped = list(root.glob("*/*/SKILL.md")) if source in {"hermes", "codex"} else []
        categories = {manifest.parent.parent for manifest in grouped}
        manifests += grouped
        # A folder that only groups skills is a category, not a skill.
        manifests += [manifest for manifest in root.glob("*/DESCRIPTION.md")
                      if manifest.parent not in categories
                      and not (manifest.parent / "SKILL.md").exists()]
        for manifest in manifests[:500]:
            found[(manifest.parent.name, source)] = {
                "name": manifest.parent.name, "source": source, "status": "installed",
            }
    return sorted(found.values(), key=lambda item: (item["name"], item["source"]))


def _prompt(stdscr: "curses._CursesWindow", label: str) -> str:
    height, width = stdscr.getmaxyx()
    curses.echo(); curses.curs_set(1)
    stdscr.move(height - 1, 0); stdscr.clrtoeol(); stdscr.addnstr(height - 1, 0, label, width - 1)
    value = stdscr.getstr(height - 1, len(label), max(1, width - len(label) - 1)).decode(errors="replace").strip()
    curses.noecho(); curses.curs_set(0)
    return value


def _notice(stdscr: "curses._CursesWindow", message: str) -> None:
    height, width = stdscr.getmaxyx()
    stdscr.move(height - 1, 0); stdscr.clrtoeol(); stdscr.addnstr(height - 1, 0, message, width - 1)
    stdscr.getch()


def _create_from_tui(stdscr: "curses._CursesWindow", registry: RuntimeRegistry,
                     kind: str, cwd: Path | None = None, project: str | None = None) -> None:
    client = _prompt(stdscr, f"NEW {kind.upper()} · client (optional): ") if registry.env.name == "mission" else ""
    if project is None:
        project = _prompt(stdscr, "Project id/slug (optional): ") or None
        if project:
            match = next((item for item in canonical_projects(registry.env)
                          if project in {str(item["id"]), str(item["slug"])}), None)
            if match and match.get("path"):
                cwd = Path(str(match["path"]))
                project = str(match["id"])
    mission = _prompt(stdscr, "Mission id (optional): ") or None
    name = _prompt(stdscr, f"Session name ({registry.env.name}-scope-purpose): ")
    if not name:
        return
    try:
        registry.create(name=name, kind=kind, cwd=cwd or registry.env.home,
                        client=client or None, project=project, mission=mission,
                        command=launch_command(kind)[0])
    except Exception as exc:
        _notice(stdscr, f"Error: {exc}")


def _safe_add(stdscr: "curses._CursesWindow", y: int, x: int, value: object,
              limit: int, attr: int = 0) -> None:
    height, width = stdscr.getmaxyx()
    if 0 <= y < height and 0 <= x < width and limit > 0:
        try:
            stdscr.addnstr(y, x, str(value), min(limit, width - x - 1), attr)
        except curses.error:
            pass


def tui(stdscr: "curses._CursesWindow", registry: RuntimeRegistry) -> None:
    curses.curs_set(0)
    selected, query, view = 0, "", "sessions"
    views = {ord(str(index + 1)): view for index, view in enumerate(VIEWS)}
    while True:
        registry.reconcile()
        session_rows = filtered(registry.rows(), query)
        if view == "projects":
            rows: list[dict[str, object] | sqlite3.Row] = canonical_projects(registry.env)
        elif view == "agents":
            rows = [row for row in session_rows if row["type"] in {"hermes", "claude", "codex", "agent", "workflow"}]
        elif view == "sessions":
            rows = session_rows
        elif view in {"mcp", "skills"}:
            rows = mcp_inventory(registry.env) if view == "mcp" else skill_inventory(registry.env)
        elif view == "rules":
            rows = rules_inventory(registry.env.home)
        else:
            rows = []
        selected = max(0, min(selected, max(0, len(rows) - 1)))
        stdscr.erase()
        height, width = stdscr.getmaxyx()
        header = f" AGK · {registry.env.name.upper()} · CONTROL MODE "
        stdscr.addnstr(0, 0, header + " " * max(1, width - len(header) - 10) + "● ONLINE", width - 1, curses.A_BOLD)
        stdscr.addnstr(1, 0, " 1 SESSIONS  2 PROJECTS  3 AGENTS  4 OS  5 MCP  6 SKILLS  7 RULES  8 SETTINGS ", width - 1)
        stdscr.addnstr(3, 0, view.upper() + (f"  / {query}" if query else ""), width - 1, curses.A_BOLD)
        if view in {"sessions", "agents"}:
            for idx, row in enumerate(rows[: max(0, height - 9)]):
                marker = "▶" if idx == selected else " "
                state = {"running": "●", "working": "◉", "idle": "○", "waiting": "◌", "failed": "×", "complete": "✓"}.get(str(row["status"]), "!")
                context = row["project"] or row["client"] or registry.env.name
                label = f"{marker} {state} {str(row['name']):<38} {str(row['type']).upper():<9} {str(context):<18} {str(row['status']).upper()}"
                stdscr.addnstr(5 + idx, 0, label, width - 1, curses.A_REVERSE if idx == selected else 0)
        elif view == "projects":
            for idx, row in enumerate(rows[: max(0, height - 9)]):
                linked = sum(1 for item in registry.rows() if item["project"] in {row["id"], row["slug"]})
                label = f"{'▶' if idx == selected else ' '} {'●' if row['status']=='active' else '○'} {str(row['name']):<42} {linked} sessions · {row['status']}"
                stdscr.addnstr(5 + idx, 0, label, width - 1, curses.A_REVERSE if idx == selected else 0)
        elif view == "os":
            stdscr.addnstr(5, 0, "No Operative Systems installed. Registry is ready; packages are never invented.", width - 1)
        elif view in {"mcp", "skills"}:
            visible = max(0, height - 9)
            for idx, item in enumerate(rows[:visible]):
                detail = item.get("transport") or item.get("source") or ""
                stdscr.addnstr(
                    5 + idx,
                    0,
                    f"● {item['name']:<32} {detail:<10} {item['status']}",
                    width - 1,
                )
            if not rows:
                stdscr.addnstr(
                    5,
                    0,
                    f"No {view.upper()} entries configured in this environment",
                    width - 1,
                )
        elif view == "rules":
            for idx, rule in enumerate(rows[: max(0, height - 9)]):
                stdscr.addnstr(5 + idx, 0, f"● {rule.get('title') or rule.get('id')} · ALL PROVIDERS", width - 1)
        footer = "↑↓/jk Navigate  Enter Open  n New  / Search  Ctrl-p Palette  R Restart  f Fork  A Archive  K Kill  q Quit"
        stdscr.addnstr(height - 2, 0, footer, width - 1)
        stdscr.refresh()
        key = stdscr.getch()
        if key == ord("q"):
            return
        if key == 27:
            view, query, selected = "sessions", "", 0
        elif key in views:
            view, selected = views[key], 0
        elif key in (curses.KEY_DOWN, ord("j")) and rows:
            selected = min(len(rows) - 1, selected + 1)
        elif key in (curses.KEY_UP, ord("k")) and rows:
            selected = max(0, selected - 1)
        elif key in (10, 13) and rows:
            row = rows[selected]
            if view in {"sessions", "agents"}:
                curses.endwin(); subprocess.run(["rmux", "attach-session", "-t", str(row["rmux_session"])]); stdscr.refresh()
            elif view == "projects":
                related = [item for item in registry.rows() if item["project"] in {row["id"], row["slug"]}]
                if related:
                    curses.endwin(); subprocess.run(["rmux", "attach-session", "-t", related[0]["rmux_session"]]); stdscr.refresh()
        elif key == ord("/"):
            query, selected = _prompt(stdscr, "Search/filter: "), 0
        elif key == 16:  # Ctrl-p command palette / quick switcher
            palette = _prompt(stdscr, "> ")
            if palette.startswith("open "):
                query, view, selected = palette[5:].strip(), "sessions", 0
            elif palette.startswith("new ") and palette[4:].strip() in {"hermes", "claude", "codex", "shell"}:
                _create_from_tui(stdscr, registry, palette[4:].strip())
            else:
                query, view, selected = palette, "sessions", 0
        elif key in (ord("h"), ord("c"), ord("x"), ord("t")) and view in {"sessions", "projects"}:
            kind = {ord("h"): "hermes", ord("c"): "claude", ord("x"): "codex", ord("t"): "shell"}[key]
            project = rows[selected] if view == "projects" and rows else None
            _create_from_tui(stdscr, registry, kind,
                             Path(str(project["path"])) if project and project["path"] else None,
                             str(project["id"]) if project else None)
        elif key == ord("n"):
            choice = _prompt(stdscr, "New [h]ermes [c]laude code[x] [t]erminal: ").lower()[:1]
            kind = {"h": "hermes", "c": "claude", "x": "codex", "t": "shell"}.get(choice)
            if kind: _create_from_tui(stdscr, registry, kind)
        elif view in {"sessions", "agents"} and rows and key == ord("i"):
            stdscr.erase(); stdscr.addnstr(0, 0, json.dumps(dict(rows[selected]), indent=2), max(1, height * width - 2)); _notice(stdscr, "Press any key")
        elif view in {"sessions", "agents"} and rows and key == ord("R"):
            registry.restart_frontend(rows[selected])
        elif view == "sessions" and rows and key == ord("f"):
            name = _prompt(stdscr, "Fork name: ")
            if name:
                try: registry.fork(rows[selected], name)
                except Exception as exc: _notice(stdscr, f"Error: {exc}")
        elif view in {"sessions", "agents"} and rows and key == ord("A"):
            registry.archive(rows[selected])
        elif view in {"sessions", "agents"} and rows and key == ord("K"):
            if _prompt(stdscr, f"Kill {rows[selected]['name']}? type YES: ") == "YES": registry.terminate(rows[selected])
        elif key == ord("?"):
            _notice(stdscr, "CONTROL MODE. Enter attaches; Ctrl-b d detaches. q exits UI only. Uppercase K kills after confirmation.")


def tui_v2(stdscr: "curses._CursesWindow", registry: RuntimeRegistry) -> None:
    """AGK V2 control surface."""
    curses.curs_set(0); curses.mousemask(curses.ALL_MOUSE_EVENTS); stdscr.keypad(True)
    # Event-driven enough for a local control surface: redraw/reconcile once per
    # second while still reacting immediately to keyboard and mouse input.
    stdscr.timeout(1000)
    saved = registry.load_ui()
    view, query = str(saved.get("view") or "sessions"), str(saved.get("filter") or "")
    selected, wanted = 0, saved.get("selected")
    focus, fullscreen, scroll, follow, last_tab = "list", False, 0, True, 0.0
    split_enabled, selected_ids = True, set()
    mcp_refresh_needed, mcp_error = True, ""
    hotkeys = {ord(str(index + 1)): view for index, view in enumerate(VIEWS)}
    while True:
        registry.reconcile(); sessions = filtered(registry.rows(), query)
        if view == "projects": rows: list[dict[str, object] | sqlite3.Row] = canonical_projects(registry.env)
        elif view == "agents": rows = [r for r in sessions if r["type"] in {"hermes", "claude", "codex", "agent", "workflow"}]
        elif view == "sessions": rows = sessions
        elif view == "mcp":
            if mcp_refresh_needed:
                try:
                    mcp_items = refresh_mcp_inventory(registry.env)
                    mcp_error = ""
                except RuntimeError as error:
                    mcp_items = mcp_inventory(registry.env)
                    mcp_error = str(error)
                mcp_refresh_needed = False
            else:
                mcp_items = mcp_inventory(registry.env)
            rows = mcp_display_rows(mcp_items)
        elif view == "skills": rows = skill_inventory(registry.env)
        elif view == "rules": rows = rules_inventory(registry.env.home)
        else: rows = []
        if wanted and rows:
            selected = next((i for i, r in enumerate(rows) if str(r.get("id") if isinstance(r, dict) else r["id"]) == wanted), selected); wanted = None
        selected = min(max(0, selected), max(0, len(rows) - 1)); current = rows[selected] if rows else None
        current_id = str(current.get("id") if isinstance(current, dict) else current["id"]) if current else None
        registry.save_ui(view, current_id, query)
        stdscr.erase(); height, width = stdscr.getmaxyx(); mode = layout_mode(width, height)
        left, right = pane_widths(width, mode, fullscreen and focus == "detail")
        if not split_enabled:
            left, right = width, 0
        if fullscreen and focus == "list": left, right = width, 0
        _safe_add(stdscr, 0, 0, f" AGK · {registry.env.name.upper()} · CONTROL", width - 1, curses.A_BOLD)
        _safe_add(stdscr, 0, max(30, width - 11), "● ONLINE", 10, curses.A_BOLD)
        nav = " 1 SESSIONS  2 PROJECTS  3 AGENTS  4 OS  5 MCP  6 SKILLS  7 RULES  8 SETTINGS"
        _safe_add(stdscr, 1, 0, nav, width - 1)
        crumb = registry.env.name.upper()
        if current is not None and not isinstance(current, dict): crumb += f" › {current['client'] or '—'} › {current['project'] or '—'} › {current['name']}"
        _safe_add(stdscr, 2, 0, crumb, width - 1, curses.A_DIM); _safe_add(stdscr, 4, 0, view.upper() + (f"  / {query}" if query else ""), max(1, left - 1), curses.A_BOLD)
        if view == "mcp" and mcp_error:
            _safe_add(stdscr, 3, 0, f"Refresh error: {mcp_error}", width - 1, curses.A_BOLD)
        list_limit, visible = (max(1, left - 2) if right else width - 1), max(1, height - 9)
        start = max(0, selected - visible + 1)
        if view in {"sessions", "agents"}:
            previous_section = None
            for screen_i, row in enumerate(rows[start:start + visible]):
                idx = start + screen_i; icon = STATUS_GLYPHS.get(str(row["status"]), "!")
                marker = "◆" if row["id"] in selected_ids else "▶" if idx == selected else " "
                context = row["project"] or row["client"] or registry.env.name
                section = "ACTIVE" if row["status"] in ACTIVE_STATES else "ATTENTION" if row["status"] in {"failed", "interrupted"} else "RECENT"
                prefix = f"{section} · " if section != previous_section else ""
                previous_section = section
                age = format_age(float(row["last_activity"]))
                label = f"{marker} {icon} {prefix}{row['name']} · {str(row['type']).upper()}" if mode == "compact" else f"{marker} {icon} {prefix}{str(row['name']):<28} {str(row['type']).upper():<8} {str(context):<12} {age:>5}"
                _safe_add(stdscr, 5 + screen_i, 0, label, list_limit, curses.A_REVERSE if idx == selected and focus == "list" else 0)
        elif view == "projects":
            for screen_i, row in enumerate(rows[:visible]):
                linked = sum(1 for item in registry.rows() if item["project"] in {row["id"], row["slug"]})
                _safe_add(stdscr, 5 + screen_i, 0, f"{'▶' if screen_i == selected else ' '} {row['name']} · {linked} sessions · {row['status']}", list_limit, curses.A_REVERSE if screen_i == selected and focus == "list" else 0)
        elif view in {"mcp", "skills"}:
            for screen_i, row in enumerate(rows[start:start + visible]):
                idx = start + screen_i
                detail = row.get("transport") or row.get("source") or ""
                _safe_add(stdscr, 5 + screen_i, 0,
                          f"{'▶' if idx == selected else ' '} ● {row['name']:<30} {detail:<10} {row['status']}",
                          list_limit, curses.A_REVERSE if idx == selected and focus == "list" else 0)
            if not rows:
                _safe_add(stdscr, 5, 0, f"No {view.upper()} capabilities configured", width - 1)
        elif view == "rules":
            for screen_i, row in enumerate(rows[start:start + visible]):
                idx = start + screen_i
                scope = "ALL PROVIDERS" if "*" in (row.get("providers") or ["*"]) else ", ".join(row.get("providers") or [])
                _safe_add(
                    stdscr, 5 + screen_i, 0,
                    f"{'▶' if idx == selected else ' '} {'●' if row.get('enabled', True) else '○'} {row.get('title') or row.get('id')} · {scope}",
                    list_limit, curses.A_REVERSE if idx == selected and focus == "list" else 0,
                )
        else:
            messages = {"os": "Zero Operative Systems installed · registry ready · no package is invented", "mcp": "MCP inventory is scoped to this Hermes environment", "skills": "Skills are capabilities; OS remain separate methodologies", "settings": f"Appearance · Providers · Sessions · Runtime · System ({run('rmux','-V').stdout.strip()}) · Help · About"}
            _safe_add(stdscr, 5, 0, messages.get(view, ""), width - 1)
        max_scroll = 0
        if right and current is not None and not isinstance(current, dict) and view in {"sessions", "agents"}:
            x = left + 1; _safe_add(stdscr, 4, x, f"{str(current['name']).upper()} · DETAILS + LIVE", right - 1, curses.A_BOLD)
            details = session_detail_lines(current)
            detail_height = min(8, max(4, visible // 3))
            for n, line in enumerate(details[:detail_height]):
                _safe_add(stdscr, 5 + n, x, line, right - 1, curses.A_DIM)
            output_y = 5 + detail_height
            output_visible = max(1, visible - detail_height)
            content = registry.runtime.snapshot(str(current["rmux_session"]), max(20, output_visible * 4)); max_scroll = max(0, len(content) - output_visible)
            if follow: scroll = max_scroll
            scroll = min(max(0, scroll), max_scroll)
            for n, line in enumerate(content[scroll:scroll + output_visible]): _safe_add(stdscr, output_y + n, x, line, right - 1)
            _safe_add(stdscr, height - 3, x, "LIVE ↓" if follow else f"↑ SCROLLBACK · {max_scroll-scroll} lines from live", right - 1, curses.A_BOLD)
        context = f"AGK CORE │ {registry.env.name.upper()}"
        if current is not None and not isinstance(current, dict):
            context += f" │ {current['client'] or '—'} │ {current['project'] or '—'} │ rmux:{current['rmux_session']}"
        _safe_add(stdscr, height - 3, 0, context, max(1, left - 1), curses.A_DIM)
        footer = "↑↓ Navigate  Enter Open  Tab Focus  Ctrl-r Refresh  n New  / Search  Ctrl-p Palette  v Split  q Quit"
        _safe_add(stdscr, height - 2, 0, footer if mode != "compact" else "↑↓ Enter  n New  / Search  ? Help  q Quit", width - 1); stdscr.refresh(); key = stdscr.getch()
        if key == -1:
            continue
        if key == ord("q"): return
        if key == 27: view, query, selected, focus, fullscreen = "sessions", "", 0, "list", False
        elif key in hotkeys:
            view, selected, focus, fullscreen = hotkeys[key], 0, "list", False
            if view == "mcp":
                mcp_refresh_needed = True
        elif key in (18, ord("r")):  # Ctrl-r / r refresh the active AGK view.
            if view == "mcp":
                mcp_refresh_needed = True
            registry.reconcile()
        elif key in (9, curses.KEY_BTAB):
            now = time.monotonic()
            if key == 9 and (now - last_tab) * 1000 < TAB_DOUBLE_MS: fullscreen, last_tab = not fullscreen, 0.0
            else: focus, last_tab = ("detail" if focus == "list" else "list"), now
        elif key in (curses.KEY_DOWN, ord("j")) and rows:
            if focus == "detail" and right: scroll, follow = min(max_scroll, scroll + 1), scroll + 1 >= max_scroll
            else: selected = min(len(rows) - 1, selected + 1)
        elif key in (curses.KEY_UP, ord("k")) and rows:
            if focus == "detail" and right: scroll, follow = max(0, scroll - 1), False
            else: selected = max(0, selected - 1)
        elif key == curses.KEY_PPAGE and right: scroll, follow = max(0, scroll - visible), False
        elif key == curses.KEY_NPAGE and right: scroll, follow = min(max_scroll, scroll + visible), scroll + visible >= max_scroll
        elif key == ord("g") and focus == "detail": scroll, follow = 0, False
        elif key == ord("G") and focus == "detail": scroll, follow = max_scroll, True
        elif key == curses.KEY_MOUSE:
            try:
                _, mouse_x, mouse_y, _, mouse_state = curses.getmouse()
                if mouse_state & curses.BUTTON4_PRESSED:
                    if right and mouse_x > left: focus, scroll, follow = "detail", max(0, scroll - 3), False
                    elif rows: focus, selected = "list", max(0, selected - 1)
                elif mouse_state & curses.BUTTON5_PRESSED:
                    if right and mouse_x > left: focus, scroll, follow = "detail", min(max_scroll, scroll + 3), scroll + 3 >= max_scroll
                    elif rows: focus, selected = "list", min(len(rows) - 1, selected + 1)
                elif mouse_state & curses.BUTTON1_CLICKED and 5 <= mouse_y < 5 + visible:
                    if right and mouse_x > left: focus = "detail"
                    elif rows:
                        focus = "list"; selected = min(len(rows) - 1, start + mouse_y - 5)
            except curses.error:
                pass
        elif key == ord("v") and view in {"sessions", "agents"}:
            split_enabled, fullscreen = not split_enabled, False
        elif key == ord(" ") and current is not None and not isinstance(current, dict) and view in {"sessions", "agents"}:
            if current["id"] in selected_ids:
                selected_ids.remove(current["id"])
            else:
                selected_ids.add(current["id"])
        elif key in (10, 13) and current is not None and view in {"sessions", "agents"}:
            curses.def_prog_mode(); curses.endwin()
            subprocess.run(["rmux", "attach-session", "-t", str(current["rmux_session"])])
            curses.reset_prog_mode(); stdscr.clear(); stdscr.refresh()
        elif key == ord("/"): query, selected = _prompt(stdscr, "Search/filter: "), 0
        elif key == 16:
            palette = _prompt(stdscr, "> ")
            if palette.startswith("open "): query, view, selected = palette[5:].strip(), "sessions", 0
            elif palette.startswith("new ") and palette[4:].strip() in {"hermes", "claude", "codex", "shell"}: _create_from_tui(stdscr, registry, palette[4:].strip())
            else: query, view, selected = palette, "sessions", 0
        elif key in (ord("h"), ord("c"), ord("x"), ord("t")) and view in {"sessions", "projects"}:
            kind = {ord("h"): "hermes", ord("c"): "claude", ord("x"): "codex", ord("t"): "shell"}[key]; project = current if view == "projects" and isinstance(current, dict) else None
            _create_from_tui(stdscr, registry, kind, Path(str(project["path"])) if project and project["path"] else None, str(project["id"]) if project else None)
        elif key == ord("n"):
            choice = _prompt(stdscr, "New [h]ermes [c]laude code[x] [t]erminal: ").lower()[:1]; kind = {"h": "hermes", "c": "claude", "x": "codex", "t": "shell"}.get(choice)
            if kind: _create_from_tui(stdscr, registry, kind)
        elif view in {"sessions", "agents"} and current is not None and key == ord("R"): registry.restart_frontend(current)
        elif view == "agents" and current is not None and key == ord("f"):
            curses.def_prog_mode(); curses.endwin()
            subprocess.run(["rmux", "attach-session", "-r", "-t", str(current["rmux_session"])])
            curses.reset_prog_mode(); stdscr.clear(); stdscr.refresh()
        elif view == "sessions" and current is not None and key == ord("f"):
            name = _prompt(stdscr, "Fork name: ")
            if name:
                try: registry.fork(current, name)
                except Exception as exc: _notice(stdscr, f"Error: {exc}")
        elif view in {"sessions", "agents"} and current is not None and key == ord("A"): registry.archive(current)
        elif view in {"sessions", "agents"} and current is not None and key == ord("K") and _prompt(stdscr, f"Kill {current['name']}? type YES: ") == "YES": registry.terminate(current)
        elif view in {"sessions", "agents"} and current is not None and key == ord("i"):
            lines = session_detail_lines(current)
            stdscr.erase()
            for n, line in enumerate(lines[:max(1, height - 3)]):
                _safe_add(stdscr, n, 0, line, width - 1)
            _notice(stdscr, "Session info · press any key")


def doctor(env: Environment, registry: RuntimeRegistry) -> int:
    checks = []
    for label, command in (("RMUX", ["rmux", "-V"]), ("RMUX health", ["rmux", "diagnose", "--human"])):
        result = run(*command, check=False)
        checks.append((label, result.returncode == 0))
    _, unmanaged = registry.reconcile()
    checks.append(("Runtime registry", True))
    # Providers and extras are choices, not requirements: report them
    # without failing the health check of a machine that does not use them.
    optional = [(label, shutil.which(binary) is not None) for label, binary in (
        ("Hermes", "hermes"), ("Claude Code", "claude"), ("Codex", "codex"),
        ("OpenCode", "opencode"), ("Composio", "composio"), ("Tailscale", "tailscale"))]
    optional.append(("OS Registry", os_registry_path().is_dir()))
    if env.home.parent == Path("/home") and env.name == env.home.name:
        # Only the multi-user layout promises homes closed to other users.
        checks.append(("Isolated home", env.home.stat().st_mode & 0o077 == 0))
    print(f"AGK-TUI DOCTOR · {env.name.upper()}")
    for label, ok in checks:
        print(f"{'✓' if ok else '✗'} {label}")
    for label, ok in optional:
        print(f"{'✓' if ok else '·'} {label}{'' if ok else ' (not installed)'}")
    print(f"{'!' if unmanaged else '✓'} Unmanaged RMUX sessions: {', '.join(unmanaged) if unmanaged else 'none'}")
    return 0 if all(ok for _, ok in checks) else 1


def canonical_projects(env: Environment) -> list[dict[str, object]]:
    db_path = env.home / ".agentik" / "control.db"
    if not db_path.exists():
        return []
    db = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    db.row_factory = sqlite3.Row
    try:
        return [dict(row) for row in db.execute(
            "SELECT id,slug,name,status,path,parent_id FROM objects "
            "WHERE environment=? AND kind='project' ORDER BY updated_at DESC",
            (env.name,),
        )]
    finally:
        db.close()


def require_runtime(registry: RuntimeRegistry, target: str) -> sqlite3.Row:
    row = registry.get(target)
    if row is None:
        raise SystemExit(f"Runtime session not found: {target}")
    return row


def main() -> int:
    parser = argparse.ArgumentParser(prog="agk")
    sub = parser.add_subparsers(dest="command")
    sub.add_parser("status"); sub.add_parser("doctor"); sub.add_parser("sessions")
    new = sub.add_parser("new")
    new.add_argument("type", choices=sorted(TYPES)); new.add_argument("name")
    new.add_argument("--cwd", type=Path); new.add_argument("--client"); new.add_argument("--project"); new.add_argument("--mission"); new.add_argument("--native-session"); new.add_argument("--profile")
    new.add_argument("--model", help="model id or alias passed to the provider CLI")
    resume = sub.add_parser("resume"); resume.add_argument("target", nargs="?")
    open_p = sub.add_parser("open"); open_p.add_argument("target")
    agent = sub.add_parser("agent"); agent.add_argument("type", choices=("hermes", "claude", "codex")); agent.add_argument("name", nargs="?")
    specialist = sub.add_parser("specialist")
    specialist.add_argument("action", choices=("start",))
    specialist.add_argument("id")
    specialist.add_argument("--session")
    for action in ("info", "archive", "restart", "restore"):
        item = sub.add_parser(action); item.add_argument("target")
    for action in ("kill", "close"):
        destructive = sub.add_parser(action)
        destructive.add_argument("target")
        destructive.add_argument("--yes", action="store_true")
    purge = sub.add_parser("purge")
    purge.add_argument("target")
    purge.add_argument("--yes", action="store_true")
    rename = sub.add_parser("rename"); rename.add_argument("target"); rename.add_argument("name")
    title_p = sub.add_parser("title", help="show or set a session's display title (the RMUX name is kept)")
    title_p.add_argument("target"); title_p.add_argument("title", nargs="*")
    title_p.add_argument("--clear", action="store_true", help="remove the title")
    auto_p = sub.add_parser("autotitle", help="name untitled sessions once, from what they were started for (local Ollama)")
    auto_p.add_argument("targets", nargs="*", help="sessions to (re)title now; default: every active untitled one")
    auto_p.add_argument("--force", action="store_true", help="also replace manual titles")
    auto_p.add_argument("--dry-run", action="store_true", help="print titles without saving them")
    auto_p.add_argument("--model", help="Ollama model (default: AGK_TITLE_MODEL, else the smallest local one)")
    fork = sub.add_parser("fork"); fork.add_argument("target"); fork.add_argument("name")
    sub.add_parser("reconcile")
    sub.add_parser("projects"); sub.add_parser("agents"); sub.add_parser("os"); sub.add_parser("mcp"); sub.add_parser("skills"); sub.add_parser("rules"); sub.add_parser("system")
    args = parser.parse_args()
    env = Environment.current(); registry = RuntimeRegistry(env); registry.reconcile()
    if args.command is None:
        if not sys.stdin.isatty() or not sys.stdout.isatty():
            print("agk Control Shell requires a TTY; use `agk status` for non-interactive use.", file=sys.stderr); return 2
        curses.wrapper(tui_v2, registry); return 0
    if args.command in {"status", "sessions"}:
        print(f"AGK-TUI · {env.name.upper()}\nRMUX {run('rmux','-V').stdout.strip()}")
        for row in registry.rows():
            label = " · ".join(filter(None, [row["title"], row["project"]])) or "—"
            print(f"{effective_state(row):<12} {row['type']:<9} {row['name']:<26} {label}")
        return 0
    if args.command == "doctor": return doctor(env, registry)
    if args.command == "new":
        try:
            title = (hermes_session_title(env.home, args.profile, args.name)
                     if args.type in {"hermes", "openrouter"} else None)
            command, native_session = launch_command(
                args.type, args.native_session, args.profile, args.model, title)
        except ValueError as error:
            print(f"Session creation failed: {error}", file=sys.stderr)
            return 1
        try:
            row = registry.create(name=args.name, kind=args.type, cwd=args.cwd or env.home,
                                  client=args.client, project=args.project, mission=args.mission,
                                  command=command, native_session=native_session,
                                  hermes_profile=args.profile)
        except ValueError as error:
            print(f"Session creation failed: {error}", file=sys.stderr)
            return 1
        print(f"Created {row['id']} · {row['name']} · {row['type'].upper()}"); return 0
    if args.command == "agent":
        name = args.name or f"{env.name}-{args.type}-{time.strftime('%Y%m%d-%H%M%S')}"
        command, native_session = launch_command(args.type)
        row = registry.create(name=name, kind=args.type, cwd=env.projects if env.projects.exists() else env.home, command=command, native_session=native_session)
        print(f"Started {row['id']} · {row['name']}"); return 0
    if args.command == "specialist":
        try:
            row, created = start_specialist(env, registry, args.id, args.session)
        except (OSError, RuntimeError, ValueError, PermissionError) as error:
            print(f"Specialist start failed: {error}", file=sys.stderr)
            return 1
        verb = "Started" if created else "Opened"
        print(f"{verb} {args.id} · {row['name']}")
        return 0
    if args.command in {"resume", "open"}:
        target = getattr(args, "target", None)
        row = registry.get(target) if target else (registry.rows()[0] if registry.rows() else None)
        if not row: print("No resumable session.", file=sys.stderr); return 1
        os.execvp("rmux", ["rmux", "attach-session", "-t", row["rmux_session"]])
    if args.command == "info":
        # JSON stays machine-readable; the signal columns ride along, and the
        # effective state (signal when set, else status) is added for people.
        row = require_runtime(registry, args.target)
        print(json.dumps({**dict(row), "effective_state": effective_state(row)},
                         indent=2, sort_keys=True))
        return 0
    if args.command == "archive":
        row = registry.archive(require_runtime(registry, args.target)); print(f"Archived {row['name']}"); return 0
    if args.command in {"kill", "close"}:
        confirmed = args.yes or (
            sys.stdin.isatty()
            and input(f"Close runtime {args.target}? History remains. [y/N] ").lower() == "y"
        )
        if not confirmed:
            print("Cancelled."); return 1
        row = registry.terminate(require_runtime(registry, args.target))
        if args.command == "close":
            row = registry.archive(row)
            print(f"Closed {row['name']}")
        else:
            print(f"Stopped {row['name']}")
        return 0
    if args.command == "purge":
        confirmed = args.yes or (
            sys.stdin.isatty()
            and input(f"Purge runtime {args.target} and AGK metadata? [y/N] ").lower() == "y"
        )
        if not confirmed:
            print("Cancelled."); return 1
        name = registry.purge(require_runtime(registry, args.target))
        print(f"Purged {name}")
        return 0
    if args.command == "restore":
        try:
            row = registry.restore(require_runtime(registry, args.target))
        except ValueError as error:
            print(f"Restore failed: {error}", file=sys.stderr)
            return 1
        print(f"Restored {row['name']}")
        return 0
    if args.command == "restart":
        row = registry.restart_frontend(require_runtime(registry, args.target)); print(f"Restarted frontend {row['name']}"); return 0
    if args.command == "rename":
        row = registry.rename(require_runtime(registry, args.target), args.name); print(f"Renamed to {row['name']}"); return 0
    if args.command == "title":
        row = require_runtime(registry, args.target)
        text = " ".join(args.title).strip()
        # An explicit empty title clears it; no title at all shows it.
        if args.clear or (args.title and not text):
            registry.set_title(row, None); print(f"Cleared the title of {row['name']}"); return 0
        if not text:
            print(row["title"] or "—"); return 0
        try:
            row = registry.set_title(row, text)
        except ValueError as error:
            print(f"Title not set: {error}", file=sys.stderr); return 1
        print(f"{row['name']} · {row['title']}"); return 0
    if args.command == "autotitle":
        rows = ([require_runtime(registry, target) for target in args.targets] if args.targets
                else [row for row in registry.rows() if row["status"] in AUTOTITLE_STATES])
        # Naming sessions asks for a new auto title now; manual ones still need --force.
        for name, outcome, title in autotitle(registry, rows, force=args.force,
                                              refresh=bool(args.targets),
                                              dry_run=args.dry_run, model=args.model):
            print(f"{outcome:<12} {name:<26} {title or '—'}")
        return 0
    if args.command == "fork":
        row = registry.fork(require_runtime(registry, args.target), args.name); print(f"Forked {row['name']} from {row['parent_session_id']}"); return 0
    if args.command == "reconcile":
        changed, unmanaged = registry.reconcile(); print(f"Updated: {changed}\nUnmanaged: {', '.join(unmanaged) if unmanaged else 'none'}"); return 0
    if args.command == "projects":
        for row in all_projects(env):
            if row["status"] == "detected":
                facts = " · ".join(filter(None, ["/".join(row["stack"]), row["branch"]]))
                print(f"{row['status']:<10} {row['name']} · {facts or '—'} · {row['path']}")
            else:
                print(f"{row['status']:<10} {row['name']} · {row['id']} · {row['path'] or '—'}")
        return 0
    if args.command == "agents":
        for row in registry.rows():
            if row["type"] in {"hermes", "claude", "codex", "agent"}: print(f"{row['status']:<12} {row['type']:<8} {row['name']}")
        return 0
    if args.command == "os":
        index = os_registry_path() / "state/index.json"
        data = json.loads(index.read_text(encoding="utf-8")) if index.exists() else {"packages": []}
        print(f"Installed Operative Systems: {len(data.get('packages', []))}"); return 0
    if args.command == "mcp":
        try:
            items = refresh_mcp_inventory(env)
        except RuntimeError as error:
            print(f"MCP refresh failed for {env.name.upper()}: {error}", file=sys.stderr)
            return 1
        print(f"MCP · {env.name.upper()} · {len(items)} configured")
        for item in items:
            print(f"{item['status']:<14} {item['name']} · {item['transport']}")
            for toolkit in item.get("toolkits", []):
                print(
                    f"  {toolkit['status']:<12} {toolkit['name']} · "
                    f"{toolkit['connections']} connection(s)"
                )
        return 0
    if args.command == "skills":
        items = skill_inventory(env); print(f"SKILLS · {env.name.upper()} · {len(items)} installed")
        for item in items: print(f"{item['status']:<10} {item['name']} · {item['source']}")
        return 0
    if args.command == "rules":
        items = rules_inventory(env.home); print(f"RULES · {env.name.upper()} · {len(items)} installed")
        for item in items:
            scope = "ALL PROVIDERS" if "*" in (item.get("providers") or ["*"]) else ", ".join(item.get("providers") or [])
            print(f"{'ON' if item.get('enabled', True) else 'OFF':<4} {item.get('title') or item.get('id')} · {scope}")
        return 0
    if args.command == "system":
        print(f"SYSTEM · {env.name.upper()} · {run('rmux','-V').stdout.strip()}"); return 0
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
