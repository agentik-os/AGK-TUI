# Step 2 spec: the hub

Roadmap step 2 is "The hub: palette, launcher, Library, Settings, Archive". This spec turns that entry, the step-2 screens in `screens.json` (3 launcher, 4 palette, 5 library, 6 settings) and the "After step 2" column of `CONTROLS.md` into concrete changes to `apps/agk-tui` and `scripts/agk_control.py`. Line numbers refer to branch `feat/redesign-2` at commit 80b685e (step 1), 2026-12-05.

Inputs:
- `STEP1-SPEC.md`: the frame, keymap table, overlays and tests this step builds on.
- `proposal-data.json`: principles, keymap, add (palette hub, launcher, Library, Archive, Settings).
- `screens.json`: marked-up target rows. Where a screen shows step-3 data (◆, "asks: …", "connected" MCP rows, Health counters, `data 3s`), this spec says what step 2 draws instead.
- `CONTROLS.md`: the control registry. §11.4 below lists the rows this step changes and the rows it adds.

## 0. Rules for this step

1. **Step 3 stays out.**
   - No provider hooks, no `waiting` writer, no unread marker, no Space jump, no bell or notification, no `data Ns` badge, no Health counters (data age, RMUX link, key-to-pane, frame time, dropped keys), no persisted first frame.
   - ◆ and the "Needs you" palette group are drawn only from a real `waiting` / `attention` status (`row_state`, model.rs l.363). Nothing writes those values, so in step 2 they never appear. They are never faked.
   - MCP status is never "connected" from a guess. Without a real result, a server reads `not checked` (§4.4).
   - The Settings row "Alert on ◆" from screen 6 is not drawn in step 2.
2. **New data only where the scope names it**, each read off the input loop:
   - the archive (`archived_at IS NOT NULL` rows), read when the Archive opens;
   - the archived count, one `COUNT(*)` on the connection the background refresh already opens;
   - skill paths and frontmatter descriptions, read with the Library;
   - Unlock Agent and Terminal readiness, two `stat` calls in the background provider check.
3. **Performance invariants, kept and extended:**
   - The input loop never waits on I/O. Step 2 moves every `agk` / `rmux` subprocess started by an action, and the tui.conf save, onto a job runner (§1.1). Only `InstallProvider` stays in the foreground, because it leaves the screen by design.
   - Draw only when `dirty` is set (`needs_draw`, main.rs l.~864). A finished job sets `dirty`; nothing redraws on a timer except the existing minute tick, which step 2 extends to the Library (§4.6).
   - One send per typing burst (`typed` / `send_typed`) is unchanged. The launcher's first prompt goes through the atomic paste path, once (§3.6).
   - The Library and the host metrics are read in the background, only while their screen is open (§4.1, §5.6). The background registry refresh stops reading the Library at all, which removes the per-second skill scan.
4. **Approved behaviours that must not change** (from step 1 §0.4): titles (`r`, `a`, `R`), fixed list order by default, the seven launch targets in order, atomic bracketed paste, close archives after a confirmation, AGK refuses to close or mirror its own session, Ctrl-g leaves typing, every tui.conf key still loads. Saved `theme=midnight` keeps working.
5. **No feature loss.** Every control gets the home given in the "After step 2" column of `CONTROLS.md`, and a test proves it (§11).
6. **Language.** English, no emoji, sentence case. ALL CAPS only for `LIST`, `TYPING` and real acronyms.

## 1. Shared plumbing

### 1.1 Job runner (main.rs)

Today every action that runs `agk` or `rmux` blocks the UI task until the subprocess exits: `create_session` (l.1858), `open_agent` (l.1899), `resume_conversation` (l.1917), `rename_session` (l.1984), `set_session_title` (l.2001), `close_session` (l.2036), and `Preferences::save` (theme.rs l.1334, with fsync) behind `Action::PersistPreferences` (main.rs l.920). `agk new` can take several seconds (Claude workspace trust, provider start). Step 2 runs all of them on tokio's blocking pool.

```rust
enum JobKind {
    Create { kind: SessionKind, name: String, folder: String, project: Option<String>,
             prompt: Option<String> },
    Resume { target: SessionTarget },          // agk restart / agk new --native-session
    Restore { target: SessionTarget },         // agk restore (§6.4)
    OpenAgent { id: String, session: String },
    Close { target: SessionTarget },
    Rename { target: SessionTarget, name: String },
    Title { target: SessionTarget, title: String },
    SendPrompt { name: String, target: String },
    SavePreferences { seq: u64 },
    LoadLibrary,
    LoadArchive { names_only: bool },
}
struct Job { kind: JobKind, started: Instant,
             handle: tokio::task::JoinHandle<JobOutcome> }
struct Jobs { running: Vec<Job>, save_seq: u64 }
```

Rules:
- `run` (main.rs l.436) polls `jobs` once per loop pass, next to `refresh_job` (l.481): every finished handle is awaited (it is finished, so this does not wait), applied, and sets `dirty = true`.
- The `match action` block (l.910-1047) only queues jobs. Each arm keeps today's status texts, prefixed by the pending word ("Creating dusty-2…", "Closing raycast-audio…").
- **One job per session name.** `Jobs::busy(name)` is true while a job for that name runs. `x r a R ⏎` on a busy row, and the matching palette entries, return a status `"{name} is still {word}"` and queue nothing.
- **Pending words** use the existing `App::mark_pending` (model.rs l.550): `starting` for Create, Resume, Restore and OpenAgent; `closing` for Close; `titling` stays for `a`. `expire_pending_marks` (l.729) already drops `closing` when the row leaves the snapshot.
- **Watchdog:** a job older than 60 s is abandoned like `refresh_job` (l.519): status `"{verb} {name} did not finish in 60 s"`, pending mark dropped, the blocking thread left to end on its own.
- `PendingSession` (l.86) gets `prompt: Option<String>`. Its 8 s `SESSION_START_TIMEOUT` (l.63) now counts from the moment the `agk` job succeeded, not from the key press, so a slow `agk new` cannot time out a session that is still starting.
- **SavePreferences:** `Action::PersistPreferences` clones `app.preferences` and queues a save with `seq = jobs.save_seq + 1`. A finished save whose `seq` is older than the newest finished one is ignored, so two quick toggles land in order. The tui.conf write itself (atomic rename, fsync) is unchanged.
- `InstallProvider` (l.930) stays synchronous: it hands the terminal to the installer on purpose.

### 1.2 Library data leaves the registry snapshot (data.rs)

`RegistryClient::load` (data.rs l.529) reads agents, OS packages, MCP servers, skills and rules on every refresh, once per second. Step 2 splits it:

```rust
pub struct LibrarySnapshot {
    pub agents: Vec<AgentRecord>,          // catalog only; runtime fields filled by attach_agent_state
    pub os_packages: Vec<OsPackage>,
    pub mcp_servers: Vec<CapabilityRecord>,
    pub skills: Vec<SkillEntry>,           // one row per name (§4.3)
    pub rules: Vec<RuleRecord>,
    pub warnings: Vec<String>,
    pub read_at: f64,                       // unix seconds
}
impl RegistryClient {
    pub fn load(&self, live: &[String]) -> RegistrySnapshot;   // no Library fields
    pub fn load_library(&self) -> LibrarySnapshot;
    pub fn load_archived(&self) -> Result<Vec<RuntimeRecord>>; // §6.2
}
pub fn attach_agent_state(agents: &mut [AgentRecord], runtimes: &[RuntimeRecord]);
```

- `RegistrySnapshot` (l.279) loses `agents`, `os_packages`, `mcp_servers`, `skills`, `rules`. It keeps `runtimes`, `objects`, `providers`, `profiles`, `token_total`, `model_usage`, `warnings`, and gains `archived_count: usize` (§6.2).
- `load_agents` (l.1007) is split. Its catalog part stays in `load_library`. Its runtime part (l.1071-1124: the conversation match, `runtime_id`, `status`, `live`) becomes the pure `attach_agent_state`. `App` calls it when the Library arrives and in `set_snapshot` when the Library is loaded, so agent rows keep live state without re-reading the catalog. It is in-memory work over a few dozen agents.
- `agent_profile_runtime_prefixes` (l.1878), used by `load_synced_gateway_conversations`, stays in `load`: it describes sessions, not the Library.
- `App` (model.rs l.403) gains `library: Option<LibrarySnapshot>` and `library_loading: bool`. Accessors `agents()`, `os_packages()`, `mcp_servers()`, `skills()`, `rules()` return an empty slice while the Library is not loaded. The 24 current reads of `snapshot.agents` and friends (2 in input.rs, 8 in model.rs, 14 in ui.rs) move to these accessors.
- `set_snapshot` equality (l.693) is unaffected: the snapshot no longer carries the Library, so an identical refresh still changes nothing.

### 1.3 Placeholder rows for sessions that are starting (model.rs)

A launched session has no runtime row until `agk new` writes it, so a pending mark has nothing to attach to. Step 2 adds:

- `App.launching: Vec<RuntimeRecord>`: one synthetic record per Create job, with `id = "launch:{name}"`, `status = "starting"`, `kind` = the kind's slug, `cwd` and `project` from the launcher, `created_at = last_activity = now`, `managed = false`, `live = false`.
- `filtered_sessions()` (l.1048) chains `launching` before `snapshot.runtimes`. A new session is the newest in both orders, so the placeholder sits at the top, where the real row will appear. `visible_len`, `current_session`, click mapping and drawing all see it through this one iterator.
- `set_snapshot` removes a placeholder as soon as the snapshot holds a runtime with its name. If `selected_id == "launch:{name}"`, it becomes the real row's id before the index lookup (l.705), so the highlight stays on the session.
- A failed Create removes its placeholder. `count_states` (l.1399) reads `snapshot.runtimes` only, so placeholders never change the header counts.
- Actions on a placeholder are refused with `"{name} is still starting"`, through the `Jobs::busy` rule.

## 2. Command palette as the hub

### 2.1 Behaviour

`Ctrl-p` opens `Overlay::Palette { query, selected }`, as today (input.rs l.276). `palette_items` (input.rs l.99) is rewritten. `PaletteCommand` becomes `Clone` instead of `Copy` and gains:

```rust
Session(String /*runtime id*/), Project(String /*object id*/),
Library(View, String /*current_key*/), Setting(SettingsRow), Archive,
CopyText(String), LaunchWith(SessionKind),
```

**Empty query.** Groups in this order. Group labels are muted rows that cannot be selected.

| group | rows | shown when |
|---|---|---|
| Needs you | every runtime whose `row_state` is NeedsYou: glyph, display name, reason, age | at least one such runtime. **Never in step 2.** |
| This session · {display name} | Set title… `r`, Auto-title with the local model `a`, Rename session id… `R`, Close and archive… `x`, Copy session id, Open and type `⏎` (reads "Resume" when `resumable()`) | a session is selected in Sessions and it is not a placeholder |
| This archived session · {name} | Resume `⏎`, Copy session id | the Archive is open with a row selected |
| Create | New session… `n` (or "New session in {project}…" from Projects); New {last agent} session in {folder basename} | always; the second row only when `last_agent` is set |
| Go to | Sessions `1`, Projects `2`, Library `3`, Archive · {N} sessions `A`, Settings `,`, Health `s`, Keys `?` | always; the Archive row only when `archived_count > 0` |
| View | Toggle preview `v`, Hide list while typing `z`, List order: fixed / by activity | always |
| System | Colour depth `D`, Rescan `F5`, Reload AGK `ctrl-r`, Quit AGK `q q` | always |

Themes are not listed for an empty query. They appear as soon as the query matches.

**Typed query.** Every term must match (the existing `matches_query` rule, model.rs l.1451). Sources, in this group order:

| group | candidates | haystack | right column (faint) |
|---|---|---|---|
| Sessions | `filtered_sessions()` without the view filter, placeholders included | display name, name, kind, project, client, cwd | `kind · state word`, then the age |
| This session, Create, Go to, View, System | the action rows above | group, label, key | the key |
| Projects | `snapshot.objects` | name, slug, path | `project · N live` |
| Library | agents, OS packages, MCP servers, skills, rules from `App.library` | name, id, section | the section name (`MCP`, `skill`, …) |
| Settings | one row per `SettingsRow` (§5.2), labelled `{group} › {label}: {current value}` | label, every choice | none |
| Themes | `Theme: {name}` for each of the 18 `Theme::ALL` | name, slug | none |

- Within a group, rows whose label starts with the first term come first, then the original order.
- Sessions, Projects and Library show at most 6 rows each, followed by a faint row `N more · type more to narrow` that cannot be selected.
- **Library not loaded yet:** a typed query starts the Library job if `App.library` is `None` (§4.1). Until it arrives, the Library group is one muted row, `Reading the library…`.

**Executing:**

| command | effect |
|---|---|
| `Session(id)` | `set_view(Sessions)`, select by id, then the Enter path (`open_conversation_target`, input.rs l.661): live → typing, resumable → Resume job, otherwise only selected |
| `Project(id)` | `set_view(Projects)`, select that object |
| `Library(view, key)` | `set_view(view)`, select the row whose `current_key()` equals `key` |
| `Setting(row)` | open the Settings overlay with the cursor on `row` |
| `Archive` | open the Archive (§6) |
| `CopyText(text)` | `Action::Copy { text }` (main.rs uses `copy_to_clipboard`, l.2489) |
| `LaunchWith(kind)` | the launcher with that agent selected and the focus on Name |

Every other command keeps its step-1 meaning (`execute_palette`, input.rs l.1178).

**Cache.** Palette items are computed on every key, every draw and every mouse event (`overlay_rows`, ui.rs l.2503). Add `App.palette_cache: RefCell<Option<(String, u64, Vec<PaletteItem>)>>`, keyed by the query and `App.generation`. `generation` is bumped in `set_snapshot` when it returns true, when the Library or the archive arrives, when the selection changes, and when a preference changes.

**`y` in the palette.** The keymap (proposal) gives `y` to "Library, palette", but in the palette the prompt has the focus and `y` must type. Copying is therefore offered as palette rows ("Copy session id"), and `y` is a Library key only (§4.5). The keymap table records this (§8).

### 2.2 Keys

| key | effect |
|---|---|
| printable | append to the query, `selected = 0` |
| Backspace | remove the last character |
| ↑ ↓ | previous / next selectable row (group and "more" rows are skipped) |
| PgUp PgDn | 8 selectable rows up / down |
| ⏎ | run the selected row |
| Esc | close |
| paste | appended to the query, control characters dropped (unchanged, input.rs l.603) |
| Ctrl-r | reload (global, unchanged) |

Hint line: `↑↓ move   ⏎ run   esc close`. Right side, faint: `searches {S} sessions · {P} projects · {L} library items · settings`. While the Library is not loaded, `{L} library items` reads `library not read yet`.

### 2.3 Rendering

- **120x30:** screen 4 of `screens.json`, `PALETTE_WIDTH = 78` (ui.rs l.2340). There is no "Needs you" group and no ◆ row. The first group is "This session · …". The prompt placeholder reads `Search sessions, actions, projects, library, settings`.
- **Typed query at 120x30, `dus`:** `Sessions` with `○ Ship Dusty 1.2 release notes` and `claude · idle   2m` on the right; `Projects` with `▫ dusty` and `project · 1 live`; `Create` with `New session in dusty…`; then any matching Library and Settings rows.
- **48x27:** the overlay width is 46 (`overlay_outer_width`, compact). The right column of a session row keeps only the age, and the label is cut with `abbreviate`. Keys stay right-aligned. The rows scroll with the selection (`picker_first_row`). The hint line drops its right side.

## 3. One-step launcher

### 3.1 State

`Overlay::NewKind` and `Overlay::NewName` (model.rs l.281-287) are replaced by one overlay:

```rust
Overlay::Launcher(Box<LauncherState>)
pub struct LauncherState {
    pub kind: usize,               // index into SessionKind::ALL
    pub field: LauncherField,      // Agent, Folder, Name, Prompt
    pub folders: Vec<FolderChoice>,// candidates, computed once on open
    pub folder: usize,             // selected candidate
    pub folder_filter: String,     // typed text on the Folder field
    pub name: String,
    pub name_edited: bool,
    pub prompt: String,
    pub error: Option<String>,     // last validation or agk error, shown in the tail
}
pub struct FolderChoice { pub path: String /*absolute*/, pub label: String /*home-relative*/,
                          pub project: Option<String> /*slug*/ }
```

`Overlay::NewAgentConversation` (Agents and OS conversations, `n`) stays as it is (CONTROLS #43).

### 3.2 Opening

`open_launcher` (input.rs l.564) builds the state:

- **Agent:** `kind` is the index of `preferences.last_agent` (new tui.conf key, §7), else Claude (index 2). The focus starts on Agent.
- **Folders**, built from memory only, deduplicated by path:
  1. the origin: the selected project's path when opened from Projects (`project_origin`, model.rs l.1277), else the selected session's `cwd` when it is absolute;
  2. every `snapshot.objects` entry of kind `project` with a path, sorted by name;
  3. the home folder (`$HOME`, read once in `App::new`).
- **Project:** a candidate whose path equals a project object's path carries that slug, which is passed as `--project`. This replaces `App.session_origin` (model.rs l.462), which is removed.
- **Name:** `suggested_session_name` (l.1291) is generalised to `suggest_name(base, taken)`:
  - The base is the folder's project slug, else the folder's basename, lowercased to `[a-z0-9-]`, trimmed of `-`, cut at 70.
  - When the base is shorter than 3 characters, the agent's key (`claude`, `terminal`, `unlock`, …) is used instead.
  - `taken` is the union of the snapshot names, the placeholder names, and the archived names when known (§6.3).
  - The first free name in `base`, `base-2` … `base-99` is used.
  - The suggestion is recomputed when the agent or the folder changes, until the user types in Name (`name_edited`).
- **Archived names:** opening the launcher queues `LoadArchive { names_only: true }` when the archive was never read, because `agk new` refuses a name that an archived row still holds (agk_control.py l.578, `self.get(name)` covers archived rows). When the names arrive and `name_edited` is false, the suggestion is recomputed.

### 3.3 Keys

| field | key | effect |
|---|---|---|
| Agent | ↑ ↓ | previous / next agent (no wrap) |
| Agent | `h x c o r t u` | pick that agent (`LAUNCHER_LETTERS`, input.rs l.1225) and move the focus to Name |
| Agent | `1`-`7` (not compact) | alias of the letters |
| Agent | ⏎ | move the focus to Name |
| Folder | ← → | previous / next candidate among those matching `folder_filter` |
| Folder | printable | append to `folder_filter`. When the filter starts with `/` or `~` and matches no candidate, the typed path is used as the folder ("checked by agk"). |
| Folder | Backspace | edit the filter |
| Folder | ⏎ | move the focus to Name |
| Name | `[a-z0-9-]`, Backspace | edit, up to 80 characters; uppercase is lowered, as today |
| Name | ⏎ | create when `valid_session_name` (l.762), else `error = "a-z 0-9 - · 3 to 80 characters"` and stay |
| Prompt | printable, Backspace | edit, up to 4000 characters |
| Prompt | ⏎ | create (same validation of Name; on failure the focus moves to Name) |
| any | Tab / Shift-Tab | next / previous field: Agent → Folder → Name → Prompt → Agent |
| any | Esc | close; nothing is created |
| any | paste | into the focused text field. Folder and Name keep their character filters. Prompt keeps newlines and drops other control characters. Pasting on Agent does nothing. |
| any | Ctrl-r | reload (global) |

So `n ⏎ ⏎` creates the last-used agent with the suggested name in the origin folder, and `n c ⏎` creates Claude.

Letters only pick an agent while the Agent field has the focus. After that they type into Name, so a letter shortcut can never land in a text field.

### 3.4 Create

⏎ on Name or Prompt returns `Action::CreateSession { kind, name, folder, project, prompt }`:

1. `preferences.last_agent = kind`, and the save is queued (SavePreferences).
2. A placeholder row is added (§1.3) and selected, the overlay closes, and the status reads `Creating {name}…`.
3. A Create job runs `agk new {slug} {name} --cwd {folder} [--project {slug}] [--profile unlock-agent]` (`create_session_arguments`, main.rs l.1879, now always passing `--cwd`).
4. **Success:** `PendingSession::created(name)` with `prompt`, the pending mark `starting`, and `refresh_requested = true`. When the runtime is live, the existing Ready branch (l.557) enters typing, as today.
5. **Failure:** the placeholder is removed, and the launcher reopens with every value kept and `error` set to the agk message (today only NewName reopens, l.966). An `already registered` error recomputes the suggestion when the name was not edited.

`agk new` gains one check (§10.2): a `--cwd` that is not a directory fails with `Session creation failed: folder does not exist: …` before anything is created.

### 3.5 Readiness words

`launcher_readiness` (ui.rs l.2020) reads `snapshot.providers`. Step 2 adds two records in `load_providers` (data.rs l.1367), still read by the background refresh:

| id | installed | configured | word when ready |
|---|---|---|---|
| `terminal` | `$SHELL` is an executable file (else `/bin/zsh`, then `/bin/bash`) | always | `login shell` |
| `unlock` | `hermes` is on the PATH | `~/.hermes/profiles/unlock-agent` is a directory (`$HERMES_HOME` respected) | `local Qwen · no cloud` |

The words follow screen 3: `ready`, `ready · last used` (selected row only), `not installed` (faint), `setup required` (warn), `login shell`, `local Qwen · no cloud`. `SessionKind` gains `pref_key()` (`hermes codex claude opencode openrouter terminal unlock`), because `slug()` maps Unlock to `hermes`. Provider lookup uses `pref_key()`.

### 3.6 Optional first prompt

The prompt is sent once, after the session is live and its provider is ready to read it:

- After `PendingResolution::Ready` (main.rs l.557), a non-empty prompt becomes `pending_prompt: Option<PendingPrompt { name, text, live_at, last_change }>`.
- The preview is polled every 100 ms while typing (`PREVIEW_REFRESH_TIME`). Each time `preview_cache.fingerprint()` changes, `last_change = now`.
- The pure function `prompt_due(kind, facts, live_at, last_change, now) -> PromptDue { Wait, Send, GiveUp }` decides:
  - **Terminal:** Send when the pane has been unchanged for 300 ms.
  - **Other agents:** Send when `!facts.runs_shell()` (data.rs l.2007, the provider process owns the pane) and the pane has been unchanged for 800 ms.
  - **GiveUp:** 20 s after `live_at`.
- **Send** queues a `SendPrompt` job: `terminal::paste_into_pane(target, text)` (terminal.rs l.266, one atomic bracketed paste), then `send_cli_keys(target, false, &["Enter"])` (main.rs l.2149).
- **GiveUp** copies the prompt with `copy_to_clipboard` and sets the status `{Agent} was not ready after 20 s; the first prompt is in the clipboard`.
- A key typed by the user into that session before the prompt was sent cancels the pending prompt, with the status `First prompt not sent: you typed first`. This way AGK never interleaves its paste with the user's keys.

### 3.7 Rendering

`overlay_content` (ui.rs l.2055) gets one `Launcher` arm. The head is `New session`, a blank line, then `Agent` (accent when focused, muted otherwise). Then come seven rows (letter muted, label text, readiness right). Then a blank line and three field lines (`field_line`, l.2041; the label is accent when focused):

```
Folder   ~/Projects/dusty                main · 1 live here
Name     dusty-2▌                      a-z 0-9 - · 3 to 80
Prompt   optional · sent once the pane is live
```

- The Folder right side shows the branch (from `object.metadata.branch`, else `app.cwd_branches`) and the count of live sessions whose cwd equals the folder. It is dropped first when the line does not fit.
- When the Folder field has the focus and a filter is typed, the right side reads `{n} matches`.
- A Prompt with newlines is drawn on one line, with each newline as a faint `⏎`, cut at the end with `…`.
- `error`, when set, is one warn line in the tail.
- The agent rows are selectable rows (`OverlayRow.item`), so a click picks an agent (§9). The selection fill marks the chosen agent even while another field has the focus. The fill drops to `muted` text when the Agent field is not focused.

**120x30:** screen 3 of `screens.json`. The overlay width is 66. The height is 18 rows (border 2, padding 2, head 3, agents 7, blank 1, fields 3), centred in the 26-row body (24 rows since the navigation parity amendment, STEP1-SPEC §4.1: the box keeps one blank row off both rules).

**48x27:** width 46, inner 40. The readiness words are shortened: `ready · last used` becomes `ready · last`, and `local Qwen · no cloud` becomes `local · no cloud`. The Folder right side is dropped. The height is still 18, centred in the 23-row body (21 rows since STEP1-SPEC §4.1).

Hint line by focus:

| focus | hints (right side, faint) |
|---|---|
| Agent | `↑↓ or letter picks agent   ⏎ next, then create and open   tab field   esc cancel` (`n ⏎ ⏎ repeats the last agent`) |
| Folder | `←→ folder   type to filter   ⏎ next   tab field   esc cancel` |
| Name | `⏎ create and open   tab field   esc cancel` |
| Prompt | `⏎ create and open   paste arrives whole   tab field   esc cancel` |

The right side is dropped first at 48 columns.

## 4. Library

### 4.1 Loading on open

- A pure function `library_request(app, forced) -> bool` decides when to queue `LoadLibrary`:
  - `forced` (F5 while a Library section is shown); or
  - the view just entered a Library section from outside Library, and `App.library` is `None` or older than `LIBRARY_TTL = 60 s`; or
  - the palette has a non-empty query and `App.library` is `None`.
- At most one Library job runs at a time (`library_loading`).
- Staying in the Library never re-reads it. Leaving it never cancels a job that is already running.
- F5 elsewhere keeps its step-1 meaning (rescan sessions and projects). In the Library it also forces the Library read. `RegistryClient::forget_detected_projects` (data.rs l.500) still clears the MCP cache, so the forced read parses the configs again.
- **While the first read runs:** the section counts read `Agents ·  OS ·  MCP ·  Skills ·  Rules ·` with faint dots, and the list shows one muted line, `Reading the library…`.
- **When it arrives:** `attach_agent_state`, the counts, and `generation += 1`. A Library warning is appended to the Health warnings (§5.6), not shown in the list.

### 4.2 Sections and frame

The section row (`draw_sections`, ui.rs l.1011) and `Tab` / `Shift-Tab` (input.rs l.364) are kept from step 1. Changes:

- The counts come from `App.library`.
- At 48 columns the separators drop from 3 spaces to 2. If the row still does not fit, it shows only `‹ {Section} {n} ›`.
- A click on a section name switches to it. The hit ranges come from a pure `section_hits(width, compact) -> Vec<(Range<u16>, View)>`.
- `list_row_height` (ui.rs l.502) stays 1 for MCP and Skills and 2 for the other sections.

### 4.3 Skills: one row per skill

`SkillRecord { name, source, status }` (data.rs l.228) is replaced in the Library by:

```rust
pub struct SkillEntry {
    pub name: String,
    pub sources: Vec<SkillSource>,   // ordered C X H S
    pub description: Option<String>, // frontmatter `description:`, first match
}
pub struct SkillSource { pub letter: char /* C X H S */, pub source: &'static str, pub path: String }
```

- `load_skills` (l.1449) and `scan_skill_root` (l.2810) keep their roots and limits (500 per source). The `found` map is keyed by name instead of `(name, source)`. Each source's manifest path is pushed into `sources`.
- Source letters: `C` claude (`~/.claude/skills`), `X` codex (`~/.codex/skills`), `H` hermes (`~/.hermes/skills`), `S` shared (`~/.agents/skills`).
- **Description:** read the first 4 KiB of the first `SKILL.md` and, inside a leading `---` frontmatter block only, take the `description:` value. It is cut at 200 characters, single-line. `DESCRIPTION.md` categories (Hermes) take their first non-empty line instead. This is the only content read. The code comment "Skill contents are intentionally not read" (l.226) becomes "Only the frontmatter description is read".
- **Row (one line):** ` · {name:<24} {letters}`. The letters column is 8 wide and faint, for example `C X H`.
- **Detail:** `{name}  skill` (item title); `Sources` with the full source names joined by ` · `; `Paths` with one home-relative path per line; `About` with the description, or `No description in the frontmatter` in muted.
- **Footer row** (last list row, faint): `C Claude · X Codex · H Hermes · S shared`.
- The step-1 count `Skills N` now counts unique names. On the owner's Mac, composio-cli, listed twice before, is one row.

### 4.4 MCP: honest status

`CapabilityRecord.status` (data.rs l.213) keeps its raw values (`configured`, `disabled`, `connected` / `setup-required` for Composio). The display maps them, in a pure `mcp_display(record) -> (StateKind, &'static str)`:

| raw | glyph | word |
|---|---|---|
| configured | ○ muted | `not checked` (faint) |
| disabled | ⊘ muted | `disabled` |
| Composio `connected` | ○ muted | `signed in` |
| Composio `setup-required` | ✕ err | `needs sign-in` |

No row is green in step 2, because AGK has no connection result. Step 3 adds the reported status.

- `CapabilityRecord` gains `configs: Vec<McpConfig { source: String, file: String /*home-relative*/, key: String }>`, for example `Claude`, `~/.claude.json`, `mcpServers.dashlane`. It is filled where each `load_*_mcp_servers` already knows the file and key. Commands, arguments, URLs, headers and environment stay out. The test `public_mcp_record_has_no_place_for_secret_configuration` keeps guarding this.
- **Sort:** `needs sign-in` first, then by name, with `disabled` last. "Failing first" from screen 5 is kept for step 3, which will produce failing rows.
- **Row (one line):** ` {glyph} {name:<18} {letters:<7} {word}`. Letters: `C` Claude, `X` Codex, `H` Hermes, `O` OpenCode, `M` Composio.
- **Detail:** `{name}  MCP server · {transport}`, then:
  - `Status` with the word;
  - `Used by` with the source names;
  - `Config` with one `file → key` per line;
  - `Command` with `‹redacted›`;
  - a blank line, then two muted lines: `AGK does not probe servers. Status is the last result an agent session reported; "not checked" means no session has reported one yet.`
  - The Composio toolkit block (ui.rs l.1404-1440) stays.
- **Footer row:** `C Claude · X Codex · H Hermes · O OpenCode`.

### 4.5 `y` copies a name

`y` in any Library section (list or detail focus) returns `Action::Copy { text }` and sets the status `Copied {text}`:

| section | text |
|---|---|
| Agents | agent id; inside conversations, the conversation's RMUX name |
| OS | `id@version`; inside conversations, the RMUX name |
| MCP | server name |
| Skills | skill name |
| Rules | rule id |

`y` with no selection sets the status `Nothing selected`. In the Archive, `y` copies the session's RMUX name (§6.3). The copy uses the existing `copy_to_clipboard` (native or OSC 52).

### 4.6 Hint line and read age

- **Library hints:** `tab section   ↑↓ move   / filter   y copy name   F5 rescan   ctrl-p commands` (screen 5). `⏎ open` stays in the key sheet and leaves the hint line, as in screen 5.
- **Right side, faint:** `library read {age} ago`, using `age()` (ui.rs l.597). The transient status replaces it while shown.
- The minute tick (main.rs l.716) also sets `dirty` while a Library section is shown, so the age stays true without a new timer.

### 4.7 Agents, OS, Rules

- The renderers, conversation browsers and keys are unchanged (CONTROLS #41-46).
- The Agents status word comes from `attach_agent_state`.
- Rules keep two-line rows and the full text in the detail.

### 4.8 Rendering

- **120x30, MCP:** screen 5 of `screens.json`. Every row is `○ … not checked`, except Composio (`signed in`) and disabled servers. The detail shows the `Status` / `Used by` / `Config` / `Command` block. The bottom list row is `{n} more   C Claude · X Codex · H Hermes · O OpenCode` when rows are cut, else the legend alone.
- **120x30, Skills:** one-line rows with letters, and the detail with sources, paths and the description.
- **48x27:** one column. The section row is compact (§4.2). The rows keep glyph, name and status word; the letters column is dropped below 52 columns. ⏎ focuses the detail full-width, and Esc returns (step-1 compact rule).

## 5. Settings overlay

### 5.1 From a view to an overlay

`View::Settings` (model.rs l.25) is removed, along with `SettingsSection` (l.131), `App.settings_section`, `SETTINGS_LIST_WIDTH` (layout.rs l.12), `keymap::SETTINGS_NAV`, `in_settings_section` (keymap.rs l.190) and `draw_settings` / `draw_settings_content` (ui.rs l.1683, l.1719). In their place:

```rust
Overlay::Settings(Box<SettingsState>)
pub struct SettingsState {
    pub row: SettingsRow,
    pub agent: usize,            // chip on the Agents row, index into SessionKind::ALL
    pub scroll: u16,
    pub original: Preferences,   // reverted by Esc
}
pub enum SettingsRow { Theme, Rows, ColourDepth, ListOrder, Preview, WhileTyping,
                       ResizeSession, Agents }
```

- The overlay opens over the current view. The header keeps showing that view (dimmed), and the overlay's first line says `Settings`.
- `view_before_settings` (model.rs l.464) and `close_settings` (l.606) are removed: closing the overlay leaves the view untouched.
- **Theme preview:** `app.theme` changes live, as in step 1. Esc reverts it to `committed_theme`.

### 5.2 Groups and rows

| group | row | choices (in order) | source | effect of ←→ |
|---|---|---|---|---|
| Appearance | Theme | `Auto`, `Dark`, `Light`, `Custom…`, and the saved older theme as a fifth choice, for example `Midnight` | `App::picker_themes` (model.rs l.569) | live preview (`app.theme`) |
| Appearance | Rows | `Two lines`, `One line` | new pref `row_lines` (§7) | live |
| Appearance | Colour depth | `Auto`, `24-bit`, `256`, `16` | `ColorMode::ALL` (theme.rs l.798) | live |
| Sessions | List order | `Fixed`, `By activity` | `session_order` | live; re-sorts with the selection kept (`toggle_session_order`) |
| Sessions | Preview | `Beside the list`, `Off` | `split_preview` | live |
| Sessions | While typing | `Keep the list`, `Hide the list` | `hide_list_while_typing` | live |
| Sessions | Resize session | `Only while I type`, `Never` | new pref `resize_session` (§7) | live |
| Agents | Agents | the seven `SessionKind::ALL`, each with its readiness word (§3.5) | `snapshot.providers` | moves the chip; ⏎ sets up the chosen agent |
| Health | (read only) | see §5.6 | | |

- Under the Theme row there is one faint line: `{theme description} · 14 older themes stay in ctrl-p`. The count is computed (`Theme::ALL` minus `PICKER`). Screen 6 says 13; the code has 14.
- The Agents row draws all seven on two lines. ⏎ queues `InstallProvider { id }` for `hermes`, `claude`, `codex`, `openrouter` and `opencode` (unchanged path, main.rs l.930).
- ⏎ on Terminal sets the status `Terminal needs no setup`.
- ⏎ on Unlock Agent, when it is not ready, sets the status `Set up Unlock Agent with scripts/install-unlock-agent.sh` (owner decision O1: whether to add an `unlock` case to `scripts/provider.sh`).

### 5.3 Keys

| key | effect |
|---|---|
| ↑ ↓ | previous / next row (no wrap). ↓ on Agents scrolls the Health group into view; ↑ brings the cursor back. |
| ← → (and h l) | previous / next choice of the focused row, applied live (Agents: move the chip) |
| ⏎ / Space | Agents: set up the chosen agent. Any other row: save. That means `commit_theme`, a SavePreferences job and `original = preferences`, with the status `Saved to ~/.config/agk/tui.conf`. The overlay stays open. |
| Esc | revert every change since the last save (`preferences = original`, `theme = committed_theme`, sessions re-sorted if the order changed), then close. With nothing to revert, it closes. |
| C | on the Theme row: copy the theme on screen into Custom and open the colour editor (`customize_current_theme`, input.rs l.1333) |
| E | on the Theme row while Custom is shown: open the colour editor |
| D | anywhere in the overlay: cycle the colour depth (same as ←→ on Colour depth) |
| z | anywhere in the overlay: toggle While typing |
| `,` | close, like Esc |
| Ctrl-r | reload (global) |

- Both cases work for `c`/`C`, `e`/`E` and `d`/`D` (step-1 K6).
- **Colour editor:** `Overlay::CustomTheme` gains `back: Option<Box<SettingsState>>`. Its Enter and Esc reopen the Settings overlay from `back` instead of closing to the view.

### 5.4 Opening keys

| key | effect |
|---|---|
| `,` | open the overlay with the cursor on Theme |
| `8` | hidden alias of `,` |
| `s` | open the overlay scrolled to Health, with the cursor on Agents |
| palette `Setting(row)` | open with the cursor on `row` |

`?` is the key sheet (unchanged). Settings › Help is gone: the sheet is the one place.

### 5.5 Rendering

The overlay uses `overlay_block` (ui.rs l.2488), width 94 at 120 columns and `area.width - 2` when compact. The rows are `OverlayRow`s, so the click mapping and the selection fill reuse `overlay_rows`.

- **Head:** `Settings` in text, with `saved to ~/.config/agk/tui.conf` right-aligned in faint. While unsaved changes exist, it reads `unsaved · ⏎ saves, esc reverts` in warn.
- **Group labels:** muted, not selectable.
- **Rows:** a 17-column label, then the choices separated by 2 spaces.
  - The current choice is drawn in `text`, the others in `muted`.
  - On the focused row, the current choice is the chip (`chip_style`: chip_bg / chip_fg, reverse video at 16 colours), and the label uses `text`.
  - Unfocused labels are muted. No full-row fill: the chip is the cursor, as in screen 6.
- **Agents row:** `{Name} {word}` pairs. The word is in the readiness colour (ok `ready`, warn `setup required`, faint `not installed`). The chosen agent's name is the chip when the row is focused. A faint `⏎ sets up` sits at the right of the second line.
- **Theme choices:** the step-1 swatches leave the row. The preview is the screen behind the overlay, live. That removes the only one-off colours, so A8 now applies to the Settings screen too.

**120x30:** screen 6 of `screens.json` with two changes. There is no `Alert on ◆` row. The Health group is:

```
Health
  Host      CPU 44%   RAM 79%   disk 24%   read only while this page is open
  Library   read 2m ago · 141 items · 0 warnings          (or: not read yet)
  Tokens    1.2M across 3 models · most used claude-opus-4  (or: no attributed usage yet)
  Profiles  3 of 4 ready                                    (only when snapshot.profiles is not empty)
  Warnings  none                                            (or: the first warning, then "+N more")
  agk-tui 0.1.0 · sessions keep running when AGK quits
```

The content is 27 rows. The body has 24 rows inside the overlay (22 since STEP1-SPEC §4.1: one blank row off each rule), so the overlay scrolls by the cursor rule in §5.3. With the cursor on Theme, the head through the first Health line is visible.

**48x27:** width 46, inner 40. Each row becomes two lines: the label in its own line, then the choices indented by 2. Choices that do not fit wrap at a 2-space separator, never inside a word. The Agents group shows one agent per line. The overlay scrolls with the cursor. The hint line keeps `↑↓ row   ←→ change   ⏎ save   esc revert`.

### 5.6 Health and host metrics

- `footer_request` (main.rs l.1095) and the settings toggle (l.644) test `settings_open(app) = matches!(app.overlay, Overlay::Settings(_))` instead of `app.view == View::Settings`.
- The `FooterWorker` pause (`None`) and resume messages are unchanged, so CPU, RAM and disk are read only while the overlay is open.
- `draw_system` (ui.rs l.1547) is replaced by the six Health lines above. Fields that leave the screen:
  - `Working dir` and `Git branch`: the pane header shows them (step 1).
  - The per-model usage block: the `Tokens` line keeps the total and the most-used model. The detail stays in `agk system`.
  - The full warnings list: the first warning plus a count. The full list stays in `agk doctor`.
  - Each of these moves is a row in `CONTROLS.md` (#62).
- The About text becomes the version line (`env!("CARGO_PKG_VERSION")`).

## 6. Archive

### 6.1 Behaviour

- `A` (capital) in Sessions LIST switches the list to the archive. `View` gains `Archive`, whose `top()` is `Some(TopView::Sessions)`, so the header keeps `Sessions` in accent and `←`/`→` behave as from Sessions.
- `A` again, or Esc, returns to Sessions with the previous selection (`last_session`).
- Entering the Archive queues `LoadArchive { names_only: false }` every time, so it is always fresh. It is never read by the background refresh.

### 6.2 Data source

The Python registry exposes the archive as `RuntimeRegistry.rows(include_archived=True)` (agk_control.py l.550). The TUI reads `runtime.db` directly in Rust, as `load_runtimes` already does (data.rs l.624). The new reader mirrors that query, restricted to the archived rows:

```sql
SELECT id,name,type,environment,client,project,mission,native_session,hermes_profile,
       rmux_session,cwd,status,created_at,last_activity,title,archived_at
  FROM runtime_sessions
 WHERE environment=?1 AND archived_at IS NOT NULL
 ORDER BY archived_at DESC, name
```

- The optional-column fallbacks of `load_runtimes` are reused (`native_session`, `hermes_profile`, `title`). Without an `archived_at` column (legacy schema), the result is an empty archive.
- `RuntimeRecord` gains `#[serde(default)] archived_at: Option<f64>`. It is `None` for every active row, so snapshot equality is unchanged.
- **`archived_count`:** in `load_runtimes`, on the open connection and only when the column exists, `SELECT COUNT(*) FROM runtime_sessions WHERE environment=?1 AND archived_at IS NOT NULL`. This is the only new query in the background refresh.
- **Parity:** `tests/test_agk_control.py` gains a test where `rows(include_archived=True)` minus `rows()` equals the archived set. `apps/agk-tui/tests/data_registry.rs` gains a test that `load_archived` returns exactly the `archived_at IS NOT NULL` rows of a fixture database with the same schema (its fixture already has `archived_at`, data_registry.rs l.69).

### 6.3 Rows, detail and keys

The list column has a title row, then two-line rows:

```
 Archive · 14 sessions                                (muted title row)
 ⊘ Raycast audio routing                         3d   (faint age of archived_at)
   claude · raycast · ⏎ resumes                       (muted; "⏎ reopens" when not resumable)
```

- **Line 2:** `kind · project · ⏎ resumes` when `native_session` is set, else `kind · project · ⏎ reopens`. The state at archive time is not drawn, because `archive()` overwrites `status` with `archived` (agk_control.py l.672) and nothing stores the previous value (deviation D2).
- **Right column (no pane, no stored tail):** the item title `{display name}  archived session`, then these fields:
  - `Session id`: the RMUX name;
  - `Registry id`;
  - `Kind`;
  - `Folder`: home-relative;
  - `Project`;
  - `Created`: local date and time;
  - `Archived`: local date and time;
  - `Conversation`: `resumable` or `starts fresh`.
  - Then one muted line: `⏎ starts it again in a new RMUX session; history stays with the provider.`
- **Footer row of the Sessions list:** ` {N} archived   A` in faint, on the last list row when `archived_count > 0` (screen 1). A click on it opens the Archive.

| key | effect |
|---|---|
| ↑↓ / j k, PgUp PgDn | move |
| ⏎ | `Action::RestoreSession { target }` (§6.4) |
| `/` | inline filter over the archived rows (same matching as Sessions) |
| `y` | copy the RMUX name |
| `x` | status `Already archived` |
| `r` `a` `R` | status `Restore the session first (⏎)` |
| `A`, Esc | back to Sessions; Esc first clears a filter |
| Ctrl-p | the palette, with the "This archived session" group |

Hint line: `⏎ resume   / filter   y copy id   esc back`.

### 6.4 Resume from the Archive

- `RestoreSession` marks the row `starting` and queues a Restore job running `agk restore {id}`.
- **Success:** `set_view(Sessions)`, `PendingSession::created(name)` with `enter_terminal = true`, `refresh_requested = true`. When the runtime is live, the existing Ready branch enters typing.
- **Failure:** status `Restore failed: {agk message}`, mark dropped. If agk answers with argparse's `invalid choice: 'restore'`, which happens on a Mac whose scripts are older than the TUI, the status reads `This Mac's agk is older than AGK-TUI; update the repo to restore sessions`.

A plain `agk restart` cannot be used. `restart_frontend` (agk_control.py l.692) sets `status = running` but leaves `archived_at` set. The restarted session would then be live in RMUX, but missing from the managed list (`load_runtimes` filters `archived_at IS NULL`). It would come back as an unmanaged row without its title. §10.1 adds `agk restore`.

### 6.5 Rendering

- **120x30:** the frame of screen 1, header `Sessions` in accent. The list column (49 wide) has the title row, then archived rows (2 lines each, 12 rows visible in the 25 rows under the title). The hairline is at column 49, and the detail fields are on the right. The hint line reads `LIST  ⏎ resume   / filter   y copy id   esc back`.
- **48x27:** one column with the title row and rows. ⏎ resumes directly (no detail step). `y` and `/` as at 120 columns.
- **While loading:** the title row reads `Archive · reading…` and the list is empty. An empty archive reads `No archived sessions`.

## 7. Saved choices and tui.conf

| key | step 2 | default | written by |
|---|---|---|---|
| `split_preview` (`v`) | unchanged: `v` and the Preview row both persist (SavePreferences job) | true | `toggle_preview` |
| `hide_list_while_typing` (`z`) | unchanged: `z` and the While typing row both persist | false | `toggle_hide_list` |
| `theme` | every step-1 slug and alias still loads (`from_slug`, theme.rs l.330). A saved older theme is the fifth Theme choice and is written back unchanged unless the user picks another. | auto | Theme row |
| `refresh_ms` | still parsed and written back as read, still ignored (step-1 P1) | 1000 | — |
| `last_agent` | **new**: `hermes`, `codex`, `claude`, `opencode`, `openrouter`, `terminal`, `unlock`; unknown values are ignored | unset | Create |
| `row_lines` | **new**: `2` or `1` | 2 | Rows row |
| `resize_session` | **new**: `typing` or `never` | typing | Resize session row |

- Older builds ignore the three new keys (`parse` skips unknown keys, theme.rs l.1375).
- `save_to` (l.1341) writes every existing key, plus the new ones when they differ from the default, the same as `host_label`.
- **`row_lines = 1`:** each Sessions row is one line: ` {glyph} {display name}  {kind · project · state}` with the age right-aligned. Line 2 is gone. `list_row_height` returns 1 for Sessions and Archive, and the click mapping follows through it (step-1 §5 uses `list_row_height`).
- **`resize_session = never`:** the resize gate in `refresh_preview` (main.rs l.1494-1505) adds `&& app.preferences.resize_session == ResizePolicy::Typing`. With Never, AGK never resizes an rmux window. The pane shows the session at its own size, cut or padded by the existing snapshot path (`crop_snapshot_to_height`, l.1718). CONTROLS #96 points here.

## 8. Keymap table changes

`keymap.rs` (KEYMAP l.112) changes as follows. Every row below has a `keymap_matches_dispatch` case (K1).

| change | binding |
|---|---|
| add | `Cmd::Archive`, `A`, hint "", sheet `Show or hide archived sessions; ⏎ resumes one`, ctx SESSIONS \| ARCHIVE |
| add | `Cmd::Copy`, `y`, hint `copy name` (Library) / `copy id` (Archive), ctx LIBRARY \| ARCHIVE, rank 5 in Library |
| add | `Cmd::Restore`, `⏎`, hint `resume`, ctx ARCHIVE, rank 1 |
| add | `Cmd::Field`, `tab`, hint `field`, sheet `Next field in the launcher; shift-tab goes back`, ctx LAUNCHER |
| add | `Cmd::FolderPick`, `←→`, hint `folder`, ctx LAUNCHER (Folder focus only) |
| change | `PICKER` is renamed `LAUNCHER`; `Cmd::Confirm` ⏎ hint becomes `next, then create and open` |
| change | Settings rows use one context, `SETTINGS` (the overlay). `SETTINGS_NAV` is removed. `in_settings_section` becomes `in_settings_row(cmd, row)`: C and E only on Theme; ⏎ reads `sets up` on Agents and `save` elsewhere |
| change | `Cmd::Settings` sheet: `Settings; 8 works too` (unchanged text). `Cmd::Health` sheet: `Settings at Health: host metrics, read only while open` |
| change | `Cmd::Open` in LIBRARY: hint "" (sheet only), matching screen 5 |
| change | `Cmd::Back` sheet: `Close the overlay, then clear the filter, then leave the archive or a conversation list; never quits` |
| keep | step-1 SESSIONS hints exactly: `⏎ type · n new · r title · a auto-title · x close · / filter · ctrl-p commands · ? keys`. `space next ◆` stays out until step 3. |
| note | proposal keymap gives `y` to "Library, palette"; in the palette `y` types, so copying is a palette row (§2.1) |

New contexts: `ARCHIVE = 1 << 15`; `LAUNCHER` replaces `PICKER`. `hint_context` (ui.rs l.371) maps `Overlay::Launcher` to LAUNCHER, `Overlay::Settings` to SETTINGS and `View::Archive` to ARCHIVE.

Hint lines after step 2:

| context | hints |
|---|---|
| LIST, Sessions | unchanged from step 1 |
| LIST, Archive | `⏎ resume   / filter   y copy id   esc back` |
| LIST, Projects | unchanged (`⏎ open` now goes to the live session, §10.3) |
| LIST, Library | `tab section   ↑↓ move   / filter   y copy name   F5 rescan   ctrl-p commands` (right: `library read Nm ago`) |
| Launcher | by focus, §3.7 |
| Palette | `↑↓ move   ⏎ run   esc close` (right: search scope) |
| Settings | `↑↓ row   ←→ change, live preview   ⏎ save   esc revert and close`, plus `C customize   E edit custom colours   D depth` on the Theme row |

## 9. Mouse

All hit-testing stays pure and shared with drawing (step-1 §5).

| target | effect |
|---|---|
| Launcher agent row | first click selects the agent and focuses Agent; second click on the same row moves to Name (like ⏎) |
| Launcher field line | focuses that field |
| Palette row | first click selects, second runs (unchanged, `overlay_rows`) |
| Settings row | first click focuses the row; a click on a choice (`settings_choice_hits(area, state) -> Vec<(Rect, SettingsRow, usize)>`) sets it live |
| Settings Agents name | moves the chip; a second click sets up |
| Click outside any overlay | the overlay's Esc (Settings reverts, the launcher cancels, the palette closes) |
| Library section name | switches section (`section_hits`) |
| `N archived A` row | opens the Archive |
| Archive row | selects; a second click restores (like ⏎) |
| Wheel over an overlay | moves its selection (palette, launcher agents) or scrolls it (Settings) by 3 |

## 10. Script and smaller code changes

### 10.1 `agk restore` (scripts/agk_control.py)

```python
def restore(self, row: sqlite3.Row) -> sqlite3.Row:
    if row["archived_at"] is None:
        raise ValueError(f"{row['name']} is not archived")
    if self.runtime.has_session(row["rmux_session"]):
        raise ValueError(f"an RMUX session named {row['rmux_session']} is already running; rename it first")
    updated = self.update(row, archived_at=None, status="interrupted")
    self.event(updated, "runtime.restored")
    return self.restart_frontend(updated)
```

- The CLI adds `restore` to the `("info", "archive", "restart")` loop (l.1989). The handler prints `Restored {name}`, and on `ValueError` prints `Restore failed: {error}` to stderr and returns 1.
- The `has_session` guard matters: `restart_frontend` respawns an existing RMUX session of that name (l.694), which would take over an unrelated live session that reused the name.
- `restart` keeps its meaning for active rows.

### 10.2 `agk new --cwd` must exist

`RuntimeRegistry.create` (l.561) resolves `cwd` and checks the trust boundary, but not that it exists. Add `if not cwd.is_dir(): raise ValueError(f"folder does not exist: {cwd}")` after the boundary check. The `new` handler catches `ValueError` around `registry.create` as it already does for `launch_command`.

### 10.3 Projects ⏎ goes to the live session (CONTROLS #48)

`⏎` on a project selects the newest live session whose cwd equals the project path, or whose `project` equals its slug (`project_sessions`, ui.rs l.1045), in Sessions.

- With none, the status reads `No live session in {name} · n starts one`, and the focus moves to the detail as before.
- Every step-1 key in Projects is otherwise unchanged.

### 10.4 Esc chain

The Esc chain is: close overlay, then clear filter, then leave the Archive or a conversation list, then focus the list. It never quits. The Archive step is added in input.rs Esc (l.537-555).

## 11. Tests

All Rust tests use ratatui `TestBackend` and the step-1 fixture (`test_app_redesign`, ui.rs l.3049). No snapshot crate is added. The gate is `scripts/test.sh` (cargo fmt, clippy `-D warnings`, cargo test, pytest).

### 11.1 Fixture additions

- **`App.library`:** 32 MCP servers. 3 have `disabled`. Composio has `connected` and 2 toolkits. Each server has `configs`.
- **Skills:** 104 skills, 3 present in C, X and H. `composio-cli` is in C and X with different paths. One has a frontmatter description.
- **Library contents:** 1 agent, 0 OS packages, 4 rules, `read_at = clock - 120`.
- **Archive:** `archived_count = 14`, and `App.archived` with 3 records: one resumable Claude, one shell (not resumable), one Hermes with a profile.
- **Providers:** the step-1 providers, plus `terminal` (ready) and `unlock` (ready).
- **Preferences:** `last_agent = claude`.

### 11.2 Screens × 2 sizes × 2 themes

`redesign_screens_render` (ui.rs l.3313) gains screens. `Screen::Picker` becomes `Screen::Launcher`. Shared assertions A1–A8 apply to every render. A8 now also covers Settings, because the swatches left (§5.5).

| screen | state | checks at 120x30 | checks at 48x27 |
|---|---|---|---|
| 3 launcher | `n` from Sessions, Claude preselected | rounded corners. The seven labels are in `SessionKind::ALL` order and start in one column. The Claude row is filled and reads `ready · last used`. `Unlock Agent` reads `local Qwen · no cloud`. `Folder`, `Name`, `Prompt` lines exist and `Agent` is accent. Name holds a suggestion not in the snapshot or archive. The hint row contains `letter picks agent` and `repeats the last agent`. | width 46. Every label is visible. `Unlock Agent` reads `local · no cloud`. The overlay fits in rows 2..h-3. |
| 3b launcher, Name focus | after `c` | `Name` is accent and `Agent` muted. The hint row contains `create and open`. | same |
| 4 palette | empty query | no row contains `◆` or `Needs you`. The first group label is `This session · …`. `Set title…` has `r` at the right edge, `Archive · 14 sessions` has `A`, `Rescan` has `F5`. The right side of the hint row contains `searches 9 sessions`. | keys right-aligned; labels cut, never wrapped |
| 4b palette | query `dus` | groups `Sessions` then `Projects`. The session row shows `Ship Dusty`. No theme row. | same |
| 5 library, MCP | `View::Mcp` | the section row is `Agents 1   OS 0   MCP 32   Skills 104   Rules 4`. No row contains `connected`. A `not checked` row exists. Composio reads `signed in`. Disabled rows are last. No `●` glyph in the list. The hint row contains `y copy name` and, on the right, `library read 2m ago`. | the section row fits (2-space form). The letters column is absent. |
| 5b library, Skills | `View::Skills` | `composio-cli` appears once with `C X`. The detail has `Paths` with two lines. The legend row contains `S shared`. | one column |
| 6 settings | `,` from Sessions | rounded corners. The rows appear in order: `Theme`, `Rows`, `Colour depth`, `List order`, `Preview`, `While typing`, `Resize session`. The Theme choices are `Auto  Dark  Light  Custom…`. The chip cells (chip_bg) are on the current Theme choice. No `Alert` text. The `Agents` group lists all seven names. `Health` contains `CPU` and `read only while this page is open`. No `Data` / `dropped keys` text. The header row still shows the underlying view, dimmed. | labels and choices on separate lines; the overlay scrolls; the chip is visible on the focused row |
| 6b settings, midnight | saved theme midnight | a fifth Theme choice `Midnight` exists. Saving with ⏎ keeps `theme=midnight` in the written file. | same |
| 8 archive | `A` from Sessions | the title row is `Archive · 14 sessions`. The first row has `⊘` and `⏎ resumes`. The shell row has `⏎ reopens`. The hairline is at column 49. The detail contains `Archived` and `Conversation`. The hint row is `LIST  ⏎ resume …`. | one column; the title row and rows only |
| 1 home (extended) | Sessions | the last list row is ` 14 archived   A` in faint | same |

Snapshot text files of every render go to `docs/redesign-2026-12/snapshots-step2/`, written by an ignored test, `write_step2_snapshots`, when `AGK_WRITE_SNAPSHOTS=<dir>` is set (`cargo test -- --ignored write_step2_snapshots`). The same layout as `snapshots-step1/` is used.

### 11.3 Focused tests

| id | test name | file | proves |
|---|---|---|---|
| J1 | `creating_a_session_never_blocks_the_input_loop` | main.rs | `CreateSession` queues a job and returns at once. The placeholder row reads `starting`. Tested with a pure `Jobs` state machine and a fake runner. |
| J2 | `a_launch_placeholder_hands_its_selection_to_the_real_row` | model.rs | the highlight stays on the session when the snapshot brings the real row, in both list orders |
| J3 | `busy_rows_refuse_a_second_action` | input.rs | `x r a R ⏎` and palette actions on a busy or placeholder row only set a status |
| J4 | `failed_creation_reopens_the_launcher_with_its_values` | main.rs | agent, folder, name and prompt kept, and `error` set |
| J5 | `preferences_are_saved_off_the_input_loop_in_order` | main.rs | two saves finishing out of order leave the newest on disk (seq rule) |
| J6 | `a_job_that_never_ends_is_abandoned_after_a_minute` | main.rs | the watchdog drops the mark and reports it |
| N1 | `launcher_letters_and_digits_pick_the_same_kinds_and_move_to_name` | input.rs | rewrite of *launcher_digits_and_letters_pick_the_same_kinds* |
| N2 | `n_enter_enter_repeats_the_last_agent_with_a_free_name` | input.rs | returns `CreateSession` with `last_agent` and the suggestion |
| N3 | `launcher_fields_cycle_with_tab_and_folder_arrows_cycle_candidates` | input.rs | Tab order; ←→ on Folder; typed `~/x` accepted as a custom folder |
| N4 | `launcher_suggests_a_name_free_among_live_placeholder_and_archived_sessions` | model.rs | `suggest_name` |
| N5 | `a_project_prefills_the_launcher_folder` | main.rs | rewrite of *a_session_opened_from_a_project_starts_inside_it*: `--cwd` and `--project` are passed |
| N6 | `first_prompt_waits_for_a_quiet_provider_pane_then_arrives_whole` | main.rs | `prompt_due` for Terminal and for an agent (`runs_shell` true → Wait) |
| N7 | `first_prompt_falls_back_to_the_clipboard_after_twenty_seconds` | main.rs | GiveUp; also cancelled when the user types first |
| N8 | `invalid_launcher_name_keeps_the_overlay_open` | input.rs | rewrite of *invalid_new_session_name_keeps_the_dialog_open_with_feedback* |
| N9 | `launcher_paste_keeps_each_field_filter` | input.rs | Name filters, Prompt keeps newlines (extends *bracketed_paste_populates_active_overlays_without_control_characters*) |
| H1 | `palette_empty_query_never_invents_a_needs_you_group` | input.rs | no NeedsYou group without a waiting status; with one runtime set to `waiting` in the test, the group appears first |
| H2 | `palette_searches_sessions_projects_library_settings_and_themes` | input.rs | each source contributes rows; groups in order; at most 6 per group plus a "more" row |
| H3 | `palette_session_entries_open_resume_or_select` | input.rs | live → EnterTerminal, resumable → ResumeConversation, else selected only |
| H4 | `palette_results_are_cached_per_query_and_generation` | input.rs | a second call with the same key reuses the cache; `set_snapshot` invalidates |
| H5 | `palette_reads_the_library_once_when_a_query_needs_it` | main.rs | `library_request` true once for a query with no Library |
| B1 | `library_is_read_on_open_and_never_by_the_background_refresh` | tests/data_registry.rs + main.rs | `load()` has no Library fields; `library_request` on entering, F5, the TTL; false while staying |
| B2 | `skills_are_one_row_per_name_with_merged_sources` | tests/data_registry.rs | rewrite of *installed_skills_are_deduplicated_by_name_and_source_with_codex_namespaces* |
| B3 | `skill_descriptions_come_from_bounded_frontmatter_only` | tests/data_registry.rs | a description past 4 KiB or outside `---` is not read |
| B4 | `mcp_rows_read_not_checked_unless_a_real_result_exists` | ui.rs | `mcp_display` table; no green MCP glyph |
| B5 | `mcp_records_name_their_config_without_arguments` | tests/data_registry.rs | `configs` filled; no argument text (extends *mcp_inventory_is_redacted_and_reports_only_identity_transport_and_status*) |
| B6 | `agent_state_is_attached_from_the_session_snapshot` | data.rs or tests/data_registry.rs | `attach_agent_state` gives the step-1 statuses (keeps *agent_catalog_validates_prompts_scopes_and_runtime_status* green) |
| B7 | `y_copies_the_selected_library_name` | input.rs | the table in §4.5 |
| E1 | `settings_overlay_has_four_groups_and_all_seven_agents` | ui.rs | groups and agents, including Terminal and Unlock Agent |
| E2 | `settings_rows_change_live_save_on_enter_and_revert_on_esc` | input.rs | every row; Esc restores `preferences` and `theme`; ⏎ returns PersistPreferences |
| E3 | `comma_8_and_s_open_the_settings_overlay` | input.rs | replaces the Settings parts of *every_advertised_view_shortcut_opens_its_view* |
| E4 | `host_metrics_are_read_only_while_settings_is_open` | main.rs | rewrite of P2 for the overlay |
| E5 | `saved_midnight_is_a_fifth_theme_choice_and_survives_a_save` | input.rs | Theme choices and the written file |
| E6 | `custom_editor_returns_to_the_settings_overlay` | input.rs | `back` restored on Enter and Esc |
| E7 | `resize_policy_never_leaves_the_session_size_alone` | main.rs | the pure gate `should_resize(app)` |
| E8 | `one_line_rows_keep_click_mapping` | main.rs | `row_lines = 1`: G2 with height 1 |
| E9 | `settings_agents_enter_sets_up_only_installable_agents` | input.rs | InstallProvider for five; status for Terminal and Unlock |
| V1 | `archived_sessions_are_read_only_on_request` | tests/data_registry.rs | `load_archived` order and content; `load` excludes them; legacy schema → empty |
| V2 | `archived_count_comes_from_the_same_registry_read` | tests/data_registry.rs | count equals the archived rows |
| V3 | `capital_a_toggles_the_archive_and_esc_leaves_it` | input.rs | also restores the Sessions selection |
| V4 | `archive_enter_restores_then_opens_the_session` | main.rs | Restore job → `PendingSession` with `enter_terminal` |
| V5 | `archive_refuses_actions_that_need_a_live_row` | input.rs | `x r a R` statuses |
| K1 | `keymap_matches_dispatch` (extended) | input.rs | every new binding of §8 |
| K7 | `hint_lines_match_the_step_two_screens` | keymap.rs | rewrite of *hint_lines_match_the_step_one_screens* with the §8 table |
| O1 | `overlays_have_rounded_borders_and_aligned_rows` (extended) | ui.rs | Launcher and Settings variants at 120x30 and 48x27 |
| P4 | `preferences_round_trip_through_the_real_file_format` (extended) | theme.rs | `last_agent`, `row_lines`, `resize_session`; *a_legacy_preference_file_loads_without_the_new_keys* still passes |

Python (`tests/test_agk_control.py`):

| test | proves |
|---|---|
| `test_restore_unarchives_and_restarts_the_same_conversation` | `archived_at` cleared, `runtime.restored` event, `restart_frontend` command resumes the native session, row back in `rows()` |
| `test_restore_refuses_a_row_that_is_not_archived` | ValueError, nothing changed |
| `test_restore_refuses_when_the_rmux_name_is_taken` | the `has_session` guard; no respawn call |
| `test_new_refuses_a_folder_that_does_not_exist` | exit 1, no row, no RMUX session |
| `test_rows_include_archived_lists_closed_sessions` | after `close --yes`, the row is in `rows(include_archived=True)` and not in `rows()` |

Registry check (`tests/test_controls_registry.py`, new):
- R1 `test_every_control_has_a_step_two_home`: every data row of `CONTROLS.md` tables A–J has a non-empty "After step 2" cell.
- R2 `test_controls_registry_names_only_existing_tests`: every test name in a Test cell (in `*…*`, `**…**` or backticks) exists as `fn name` under `apps/agk-tui` or `def name` under `tests/`. Every ID (G1, K3, J2, …) is defined in `STEP1-SPEC.md` §11.3 or `STEP2-SPEC.md` §11.3.

### 11.4 CONTROLS.md updates

The "After step 2" column must be true after this step. Changes:

- **Rewritten Test cells:**
  - #9, #10, #11 → E3.
  - #12: the key sheet only; Settings › Help is gone.
  - #28–#31 → N1, N2, N8, launcher screen 3.
  - #39 and #59 → E2.
  - #47 → N5.
  - #48 → `projects_enter_goes_to_the_live_session` (input.rs, new).
  - #50–#56 → E2, E5, E6, K6.
  - #58 → E9.
  - #62 → E4, plus the field moves of §5.6.
  - #63, #64, #65: Help and About gone, version line under Health; tested by screen 6.
  - #96 → E7.
  - #101 → O1.
  - #112 → E4.
  - #114 → E8.
- **#68–#76 palette rows:** "Library section search" becomes the concrete groups of §2.1; test H2.
- **#20 Esc:** add the Archive step; test V3.
- **#80:** add Copy session id, New {agent} in {folder}, Archive; test H1, H3.
- **New rows**, in a new table **K. Step 2 controls**:

| # | Control | After step 2 | Test |
|---|---|---|---|
| 125 | `A` archive toggle | Sessions ↔ Archive | V3 |
| 126 | ⏎ in the Archive | `agk restore`, then opens | V4, Python restore tests |
| 127 | `y` copy | Library name, Archive id | B7 |
| 128 | Launcher Folder field (←→, typing) | candidates from memory, custom path checked by agk | N3, `test_new_refuses_a_folder_that_does_not_exist` |
| 129 | Launcher Prompt field | sent once when the provider is quiet; clipboard fallback | N6, N7 |
| 130 | `n ⏎ ⏎` | repeats `last_agent` | N2 |
| 131 | Palette search across sources | §2.1 | H2, H4, H5 |
| 132 | Settings Rows row | one-line rows | E8 |
| 133 | Settings Resize session row | Typing / Never | E7 |
| 134 | Pending words starting / closing on rows | job runner | J1, J3 |
| 135 | Library read age in the hint line | minute tick | B7, screen 5 |
| 136 | `N archived A` row and click | Sessions footer row | screen 1 (extended), V3 |
| 137 | Library section-name click | `section_hits` | `library_section_names_are_clickable` (main.rs, new) |

- **Table J:** adds `last_agent`, `row_lines`, `resize_session`.
- **Count check:** updated to "Rows 1–137", and the removed list adds Settings › Runtime, Help and About, each pointing to its new home.
- **A new column, "Clicked (step 2)"**, filled from §12.

## 12. Click-through on a built binary

Run against `target/release/agk-tui` from `cargo build --release -p agk-tui`. Nothing is installed. The click-through runs in a throwaway RMUX server with its own `RMUX_TMPDIR` and `HOME`, never the user's server, sessions or tui.conf:

```sh
export SANDBOX=$(mktemp -d)                 # scratch, removed at the end
export HOME=$SANDBOX/home RMUX_TMPDIR=$SANDBOX/rmux AGK_HOST_LABEL=SANDBOX
mkdir -p "$HOME/.config/agk" "$RMUX_TMPDIR" "$HOME/Projects/demo/.git"
printf 'theme=midnight\nrefresh_ms=250\n' > "$HOME/.config/agk/tui.conf"
rmux new-session -d -s zz-hub -x 120 -y 30 "$PWD/target/release/agk-tui"
```

Each row of `CONTROLS.md` A–K is exercised with `rmux send-keys -t zz-hub …` and checked with `rmux capture-pane -p -e -t zz-hub`. Then:

1. The saved midnight theme shows as the fifth Theme choice. `refresh_ms=250` is still in tui.conf after a save.
2. Run `n t ⏎`, then `zz-probe` as the name. The row reads `starting`, the session opens in typing, and Tab completes in the shell.
3. With the prompt `echo hi`, the shell runs it once.
4. Run `x y` on `zz-probe`. It leaves the list, and ` 1 archived   A` appears.
5. `A` shows it. ⏎ restores it, and it opens.
6. `3`: the Library reads once. `y` copies.
7. `,`: the host metrics appear. Esc reverts and closes. `s` lands on Health.
8. Repeat at 48x27 (`rmux resize-window -t zz-hub -x 48 -y 27`).
9. At the end, kill only the `zz-*` sessions in that server, stop that server (it is the sandbox's own), and remove `$SANDBOX`.

The column "Clicked (step 2)" records the date and the result. The owner repeats the same list on the installed build on each Mac after merge.

## 13. Riskiest parts

1. **Actions leave the input loop (§1.1).** Today the UI blocks while `agk` runs, which also serialises every action. With jobs, two actions can race: close while starting, title while renaming. The `Jobs::busy` rule, the placeholder rows and the pending marks are the guard. The 8 s pending timeout now starts after `agk` returns. A wrong start point would report a slow but healthy start as failed. J1–J6 cover the state machine; the real subprocesses are covered only by §12.
2. **First prompt timing (§3.6).** The pane is "live" before Claude or Codex can read input. Sent too early, the prompt goes to the login shell or is dropped. The `runs_shell` plus quiet-pane rule is a heuristic. A provider that redraws a spinner forever never goes quiet, so the user gets the clipboard fallback after 20 s. Nothing is lost, but nothing arrives either. This is acceptable for step 2. Step 3's hooks can replace it with a real ready signal.
3. **Settings becomes an overlay (§5.1).** `View::Settings` is used by the footer worker gate, the theme preview revert in `set_view`, the Esc chain, `←/→` from the Settings list, digits, the mouse, `hint_context` and step-1 tests. A missed path either leaves the host metrics running after the overlay closes (the 61% CPU problem again) or never starts them. E4 and the pure `footer_request` test are the guard. Stacking the colour editor on top of Settings (`back`) is new overlay logic.
4. **The Library leaves the snapshot (§1.2).** Code that assumed `snapshot.agents` is always filled now sees empty slices until the first read: OS conversations, agent conversations, the palette, Health counts, and the Agents status. Each access goes through an accessor, and every empty state has a drawn line. The `Agents` status must still match step 1 once attached (B6).
5. **Restore needs the new `agk restore` (§6.4, §10.1).** The three Macs sync the repo, but a Mac whose scripts lag the TUI gets `invalid choice`, which is detected and explained. Without the `has_session` guard, a restore could respawn over an unrelated live session that reused the name.
6. **Placeholder rows in `filtered_sessions` (§1.3).** Every index-based path (`selected`, `list_offset`, click mapping, `current_session`) now includes rows that are not in the registry. A placeholder must never reach `SessionTarget` for an action, the preview, or the auto-title. J2 and J3 cover the paths with tests. The preview refuses a non-live row already (`preview_is_visible`).
7. **Palette cost.** Searching about 300 candidates on every key is cheap, but `overlay_content` is also built on every draw and on every mouse event. The generation-keyed cache (H4) keeps it to one build per change.
8. **New file reads with the Library.** Skill frontmatter (up to 4 KiB × up to 2000 skills) runs on the blocking pool, only on open. It must stay out of `load()`; B1 asserts that.

## 14. Owner decisions and deviations

| id | item | proposal | step 2 |
|---|---|---|---|
| O1 | Unlock Agent setup from Settings | "⏎ sets up" for all seven | status pointing to `scripts/install-unlock-agent.sh`; adding an `unlock` case to `provider.sh` needs the owner's yes (it pulls about 17 GB with `--pull`) |
| O2 | `last_agent` saved in tui.conf | "last used preselected" | saved, so `n ⏎ ⏎` survives a restart |
| D1 | `y` in the palette | "y: Library, palette" | palette rows instead; the prompt owns `y` |
| D2 | Archive "state at archive time" | shown on line 2 | not stored by `archive()`, so not drawn. Optional later: record the previous status in the `runtime.archived` event payload. |
| D3 | Theme hint "13 older themes" | screen 6 | computed, 14 |
| D4 | Settings "Alert on ◆", Health counters, MCP "connected", palette "Needs you" | screens 4, 5, 6 | step 3; absent in step 2, never faked |
| D5 | Swatches in the Theme row | step-1 picker | removed; the live screen behind the overlay is the preview |
