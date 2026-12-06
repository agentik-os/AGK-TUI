mod burst;
mod data;
mod identity;
mod input;
mod jobs;
mod keymap;
mod layout;
mod lease;
mod model;
mod paste;
mod providers;
mod selection;
mod snapshot_cache;
mod system_info;
mod terminal;
mod theme;
mod ui;

use std::{
    cell::RefCell,
    env,
    io::{self, Write},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use crossterm::{
    cursor::Show,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
        MouseButton, MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use data::RegistryClient;
use input::Action;
use jobs::{JobKind, JobOutcome, Jobs, PendingPrompt, PromptDue};
use model::{
    App, DataSource, Density, Focus, Mode, Overlay, SessionKind, SessionTarget, View, density,
};
use ratatui::{Terminal, backend::CrosstermBackend};
use ratatui_rmux::PaneState;
use rmux_sdk::{Pane, PaneCursor, PaneId, PaneSnapshot, Rmux};
use selection::Selection;
use system_info::SystemInfoService;
use theme::Preferences;
use ui::SessionPreview;

const FRAME_TIME: Duration = Duration::from_millis(33);
const INPUT_DRAIN_BUDGET: Duration = Duration::from_millis(8);
const PREVIEW_REFRESH_TIME: Duration = Duration::from_millis(100);
/// Preview cadence while the Sessions list, not the provider, has focus.
const PREVIEW_IDLE_REFRESH_TIME: Duration = Duration::from_millis(250);
const FOOTER_CONTEXT_REFRESH_TIME: Duration = Duration::from_millis(250);
/// Registry refresh cadence. `refresh_ms` in tui.conf is accepted and
/// ignored; the background refresh is automatic.
const REGISTRY_REFRESH_TIME: Duration = Duration::from_millis(1000);
const SESSION_START_TIMEOUT: Duration = Duration::from_secs(8);
const DOUBLE_CLICK_TIME: Duration = Duration::from_millis(400);
/// Two Tabs this close together zoom the typing pane (perf build: 320 ms).
const DOUBLE_TAB_TIME: Duration = Duration::from_millis(320);
/// Consecutive failed refreshes before the RMUX connection is rebuilt.
const RECONNECT_AFTER_FAILURES: u32 = 3;
/// How often a healthy preview re-reads which pane currently owns the session.
/// A session recreated under the same name gets a new pane id; the cached
/// handle must not outlive that generation.
const PANE_IDENTITY_INTERVAL: Duration = Duration::from_secs(2);
/// Backoff between SDK pane lookups after a miss, so a detached session that
/// does not resolve yet cannot stall the UI on the default RPC timeout.
const RESOLVE_BACKOFF: Duration = Duration::from_millis(400);
/// SDK misses while the CLI can see the pane before the connection is replaced.
const PREVIEW_RECONNECT_AFTER: u32 = 3;
const PREVIEW_RECONNECT_BACKOFF: Duration = Duration::from_secs(15);
/// More recoveries than this inside the window mean a real fault, not a blip.
const MAX_RECOVERIES: usize = 5;
const RECOVERY_WINDOW: Duration = Duration::from_secs(60);

/// Set once the terminal accepted the kitty keyboard protocol, so it is
/// popped again on every exit path (including panics).
static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
struct PendingSession {
    name: String,
    /// When the `agk` job succeeded; the start timeout counts from here, so
    /// a slow `agk new` cannot time out a session that is still starting.
    started_at: Instant,
    enter_terminal: bool,
    /// The launcher's first prompt and the agent it is for.
    prompt: Option<(SessionKind, String)>,
}

impl PendingSession {
    fn created(name: String) -> Self {
        Self {
            name,
            started_at: Instant::now(),
            enter_terminal: true,
            prompt: None,
        }
    }

    fn renamed(name: String) -> Self {
        Self {
            name,
            started_at: Instant::now(),
            enter_terminal: false,
            prompt: None,
        }
    }
}

/// What a finished job asks the event loop to do.
#[derive(Debug, Default)]
struct JobEffects {
    pending: Option<PendingSession>,
    refresh: bool,
    clear_preview: bool,
}

/// The status of a failed `agk restore`; an older agk has no such command.
fn restore_error(error: &str) -> String {
    if error.contains("invalid choice: 'restore'") {
        "This Mac's agk is older than AGK-TUI; update the repo to restore sessions".into()
    } else {
        // `agk restore` already names the failure; say it once.
        let reason = error
            .trim()
            .trim_start_matches("Restore failed:")
            .trim_start();
        format!("Restore failed: {reason}")
    }
}

/// Applies a finished job to the app. Pure apart from `app`, so the state
/// machine is tested without subprocesses.
fn apply_job(app: &mut App, kind: JobKind, outcome: JobOutcome) -> JobEffects {
    let mut effects = JobEffects::default();
    match (kind, outcome) {
        (JobKind::LoadLibrary, JobOutcome::Library(library)) => app.set_library(*library),
        (JobKind::LoadProviders, JobOutcome::Providers(snapshot)) => app.set_providers(*snapshot),
        (JobKind::ProviderCommand { .. }, JobOutcome::Done(result)) => {
            app.status = Some(match result {
                Ok(message) => message,
                Err(error) => providers::mask_text(&error),
            });
        }
        (JobKind::LoadArchive { .. }, JobOutcome::Archive(result)) => {
            match result {
                Ok(rows) => app.set_archived(rows),
                Err(error) => {
                    app.set_archived(Vec::new());
                    app.status = Some(format!("The archive could not be read: {error}"));
                }
            }
            if let Overlay::Launcher(mut state) = std::mem::replace(&mut app.overlay, Overlay::None)
            {
                app.refresh_launcher_name(&mut state);
                app.overlay = Overlay::Launcher(state);
            }
        }
        // Seen marks and snapshot saves are quiet: the local state is
        // already right, a failure is only logged.
        (
            JobKind::MarkSeen { .. } | JobKind::SaveSnapshot { .. } | JobKind::ClearAnswered { .. },
            JobOutcome::Quiet(result),
        ) => {
            if let Err(error) = result {
                log_event(&format!("background write failed: {error}"));
            }
        }
        (JobKind::SavePreferences { .. }, JobOutcome::Saved(result)) => match result {
            Ok(()) => {
                if app.status.is_none() {
                    app.status = Some("Preferences saved".into());
                }
            }
            Err(error) => app.status = Some(format!("Could not save preferences: {error}")),
        },
        (
            JobKind::Create {
                kind,
                name,
                folder,
                project,
                prompt,
                delegated,
            },
            JobOutcome::Done(result),
        ) => match result {
            Ok(message) => {
                app.status = Some(format!("{message} · opening provider terminal…"));
                app.mark_pending(&name, "starting");
                let mut pending = PendingSession::created(name);
                pending.prompt = prompt.map(|text| (kind, text));
                effects.pending = Some(pending);
                effects.refresh = true;
            }
            Err(error) => {
                app.remove_launch_placeholder(&name);
                app.pending_marks.remove(&name);
                if delegated {
                    // A provider command never lands in the launcher: Enter
                    // there would remember Shell as the last agent and show
                    // the command line with its address.
                    app.status = Some(providers::mask_text(&format!(
                        "Session creation failed: {error}"
                    )));
                } else {
                    app.status = Some(format!("Session creation failed: {error}"));
                }
                if !delegated && !app.overlay.is_open() {
                    let mut state = app.launcher_with(
                        kind,
                        &name,
                        &folder,
                        project.as_deref(),
                        prompt.as_deref(),
                        &error,
                    );
                    if error.contains("already registered") {
                        // The cached archive missed this name; read it again
                        // and never suggest the refused name meanwhile.
                        app.refused_names.insert(name.clone());
                        app.archived = None;
                        state.name_edited = false;
                        app.refresh_launcher_name(&mut state);
                    }
                    app.overlay = Overlay::Launcher(Box::new(state));
                }
            }
        },
        (JobKind::Resume { target }, JobOutcome::Done(result)) => match result {
            Ok(message) => {
                app.status = Some(format!("{message} · opening synced conversation…"));
                effects.pending = Some(PendingSession::created(target.name));
                effects.refresh = true;
            }
            Err(error) => {
                app.pending_marks.remove(&target.name);
                app.status = Some(format!("Conversation resume failed: {error}"));
            }
        },
        (JobKind::Restore { target }, JobOutcome::Done(result)) => match result {
            Ok(_) => {
                app.set_view(View::Sessions);
                app.status = Some(format!("Restored {} · opening it…", target.name));
                app.archived = None;
                effects.pending = Some(PendingSession::created(target.name));
                effects.refresh = true;
            }
            Err(error) => {
                app.pending_marks.remove(&target.name);
                app.status = Some(restore_error(&error));
            }
        },
        (JobKind::OpenAgent { session, .. }, JobOutcome::Done(result)) => match result {
            Ok(message) => {
                app.status = Some(format!("{message} · opening agent terminal…"));
                effects.pending = Some(PendingSession::created(session));
                effects.refresh = true;
            }
            Err(error) => {
                app.pending_marks.remove(&session);
                app.status = Some(format!("Agent launch failed: {error}"));
            }
        },
        (JobKind::Close { target }, JobOutcome::Done(result)) => match result {
            Ok(message) => {
                // The closed session is archived now: the launcher's taken
                // names must read the archive again.
                app.archived = None;
                app.status = Some(message);
                effects.refresh = true;
                effects.clear_preview = true;
            }
            Err(error) => {
                app.pending_marks.remove(&target.name);
                app.status = Some(format!("Session close failed: {error}"));
            }
        },
        (JobKind::Rename { target, name }, JobOutcome::Done(result)) => match result {
            Ok(message) => {
                if app.current_rmux_session.as_deref() == Some(target.rmux_session.as_str()) {
                    app.current_rmux_session = Some(name.clone());
                }
                app.status = Some(message);
                effects.pending = Some(PendingSession::renamed(name));
                effects.refresh = true;
                effects.clear_preview = true;
            }
            Err(error) => app.status = Some(format!("Session rename failed: {error}")),
        },
        (JobKind::Title { .. }, JobOutcome::Done(result)) => match result {
            Ok(message) => {
                app.status = Some(message);
                effects.refresh = true;
            }
            Err(error) => app.status = Some(format!("Session title failed: {error}")),
        },
        (JobKind::OpenExternal { name, .. }, JobOutcome::Done(result)) => {
            app.status = Some(match result {
                Ok(message) => message,
                Err(error) => format!("Could not open {name} in T3: {error}"),
            });
        }
        (JobKind::SendPrompt { name, .. }, JobOutcome::Done(result)) => {
            app.status = Some(match result {
                Ok(_) => format!("Sent the first prompt to {name}"),
                Err(error) => format!("First prompt not sent: {error}"),
            });
        }
        (kind, outcome) => {
            app.status = Some(format!(
                "{} {}: unexpected result {outcome:?}",
                kind.verb(),
                kind.subject()
            ));
        }
    }
    effects
}

/// Queues the job of an action. The input loop never waits on it.
fn queue_action_job(app: &mut App, jobs: &mut Jobs, registry: &Arc<RegistryClient>, kind: JobKind) {
    let job = kind.clone();
    match &kind {
        JobKind::LoadLibrary => app.library_loading = true,
        JobKind::LoadArchive { .. } => app.archive_loading = true,
        _ => {}
    }
    let registry = Arc::clone(registry);
    jobs.spawn(app, kind, move || run_job(&job, &registry));
}

/// The blocking work of a job, on tokio's blocking pool.
fn run_job(kind: &JobKind, registry: &RegistryClient) -> JobOutcome {
    let done =
        |result: Result<String>| JobOutcome::Done(result.map_err(|error| format!("{error:#}")));
    match kind {
        JobKind::Create {
            kind,
            name,
            folder,
            project,
            ..
        } => done(create_session(*kind, name, folder, project.as_deref())),
        JobKind::Resume { target } => done(resume_conversation(target)),
        JobKind::Restore { target } => done(restore_session(target)),
        JobKind::OpenAgent { id, session } => done(open_agent(id, session)),
        JobKind::Close { target } => done(close_session(target)),
        JobKind::Rename { target, name } => done(rename_session(target, name)),
        JobKind::Title { target, title } => done(set_session_title(target, title)),
        JobKind::SendPrompt { target, text, .. } => {
            let sent =
                terminal::paste_into_pane(target, text) && send_cli_keys(target, false, &["Enter"]);
            JobOutcome::Done(if sent {
                Ok(String::new())
            } else {
                Err("the pane did not accept the paste".into())
            })
        }
        JobKind::OpenExternal { thread_id, .. } => done(open_t3_thread(
            &registry.paths,
            thread_id,
            under_ssh(),
            &system_open,
        )),
        JobKind::LoadLibrary => JobOutcome::Library(Box::new(registry.load_library())),
        // Queued with its inputs by `queue_providers`, never through here.
        JobKind::LoadProviders => JobOutcome::Quiet(Ok(())),
        JobKind::ProviderCommand { command } => {
            JobOutcome::Done(run_provider_command(command, &home_dir(), under_ssh()))
        }
        JobKind::LoadArchive { .. } => JobOutcome::Archive(
            registry
                .load_archived()
                .map_err(|error| format!("{error:#}")),
        ),
        // Saves and seen marks run through `Jobs`.
        JobKind::SavePreferences { .. } => JobOutcome::Saved(Ok(())),
        JobKind::MarkSeen { .. } | JobKind::SaveSnapshot { .. } | JobKind::ClearAnswered { .. } => {
            JobOutcome::Quiet(Ok(()))
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
enum PendingResolution {
    Waiting,
    Ready { name: String, enter_terminal: bool },
    TimedOut { name: String, registered: bool },
}

#[tokio::main]
async fn main() -> Result<()> {
    install_panic_hook();
    let environment = std::env::var("AGK_ENVIRONMENT")
        .unwrap_or_else(|_| std::env::var("USER").unwrap_or_else(|_| "agentik".into()));
    let (preferences, preference_warning) = match Preferences::load() {
        Ok(preferences) => (preferences, None),
        Err(error) => (
            Preferences::default(),
            Some(format!("Preferences could not be loaded: {error}")),
        ),
    };
    let registry = Arc::new(RegistryClient::discover(environment.clone()));
    // The instant first frame (STEP3-SPEC §8): the saved snapshot is read
    // before the screen exists, a few milliseconds; the registry is read in
    // the background once the loop runs.
    let cache_path = snapshot_path(&environment);
    let cached = cache_path.as_deref().and_then(|path| {
        match snapshot_cache::load(path, &environment, unix_now()) {
            Ok(cached) => cached,
            Err(error) => {
                log_event(&format!("snapshot cache ignored: {error}"));
                None
            }
        }
    });
    let mut rmux = connect_rmux().await?;

    let mut app = App::new(preferences);
    // The first Providers read waits until the first frames and the
    // registry are on screen (STEP4-SPEC §7.2).
    app.providers_first_due = unix_now() + 10.0;
    app.current_rmux_session = current_rmux_session();
    app.status = preference_warning;
    if let Some(cached) = cached {
        apply_cached_snapshot(&mut app, cached);
    }

    enable_raw_mode().context("enable terminal raw mode")?;
    let _restore = RestoreTerminal;
    // Ask the terminal for its real colors before the event reader exists,
    // so the replies cannot be mistaken for key presses.
    app.terminal = terminal::probe();
    let mut stdout = io::stdout();
    enter_screen(&mut stdout)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
    terminal.clear()?;

    // A dropped RMUX connection or a transient terminal error must not drop
    // the user back to a bare shell: reconnect and keep the same UI state.
    let mut recoveries: Vec<Instant> = Vec::new();
    loop {
        let error = match run(&mut terminal, &mut rmux, &registry, &mut app).await {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        log_event(&format!("recovering from: {error:#}"));
        let now = Instant::now();
        recoveries.retain(|at| now.duration_since(*at) < RECOVERY_WINDOW);
        recoveries.push(now);
        if recoveries.len() > MAX_RECOVERIES {
            return Err(error.context("AGK could not recover; see ~/.agentik/logs/agk-tui.log"));
        }
        app.status = Some(format!("Recovered · {error:#}"));
        app.health.recovered_at = Some(Instant::now());
        app.selection = None;
        tokio::time::sleep(Duration::from_millis(400)).await;
        match connect_rmux().await {
            Ok(connection) => rmux = connection,
            Err(reconnect) => {
                log_event(&format!("reconnect failed: {reconnect:#}"));
                app.status = Some(format!("RMUX is unreachable · retrying · {reconnect:#}"));
            }
        }
        let _ = terminal.clear();
    }
}

async fn connect_rmux() -> Result<Rmux> {
    Rmux::builder()
        .default_timeout(Duration::from_secs(3))
        .connect_or_start()
        .await
        .context("connect to RMUX")
}

/// Puts the host terminal into AGK's interactive state.
fn enter_screen(stdout: &mut impl Write) -> Result<()> {
    terminal::push_title();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    // The kitty keyboard protocol is what makes Shift-Enter, Ctrl-Space and
    // Esc distinguishable; terminals without it keep the legacy encoding.
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false)
        && execute!(
            stdout,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok()
    {
        KEYBOARD_ENHANCED.store(true, Ordering::SeqCst);
    }
    Ok(())
}

/// Returns the host terminal to the state AGK found it in.
fn leave_screen(stdout: &mut impl Write) -> io::Result<()> {
    if KEYBOARD_ENHANCED.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout, PopKeyboardEnhancementFlags);
    }
    let result = execute!(
        stdout,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show
    );
    terminal::pop_title();
    result
}

struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = leave_screen(&mut io::stdout());
    }
}

/// A panic must leave a usable terminal and a trace of what happened.
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Worker threads (registry refresh, footer metrics) must not hand the
        // terminal back while the UI keeps running; their panics are re-raised
        // on the main thread, which restores it there.
        if std::thread::current().name() == Some("main") {
            let _ = disable_raw_mode();
            let _ = leave_screen(&mut io::stdout());
        }
        log_event(&format!("panic: {info}"));
        default_hook(info);
    }));
}

thread_local! {
    /// Tests point the log at a temporary directory so they do not append to
    /// the operator's `~/.agentik/logs/agk-tui.log`.
    static LOG_DIR_OVERRIDE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn log_path() -> Option<PathBuf> {
    let override_dir = LOG_DIR_OVERRIDE.with(|slot| slot.borrow().clone());
    if let Some(dir) = override_dir {
        return Some(dir.join("agk-tui.log"));
    }
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".agentik/logs/agk-tui.log"))
}

/// Appends one line to the local AGK log; never fails the caller.
fn log_event(message: &str) {
    let Some(path) = log_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Keep the log bounded without a rotation dependency.
    if std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > 512 * 1024) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(
            file,
            "{} pid={} {message}",
            unix_now() as u64,
            std::process::id()
        );
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// `~/.agentik/agk-tui/snapshot-{environment}.json`, when HOME is known.
fn snapshot_path(environment: &str) -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| snapshot_cache::path_for(std::path::Path::new(&home), environment))
}

/// Shows a saved snapshot as the first frame: its rows, its selection and
/// its age. Session actions wait for the first fresh read (§8.3).
fn apply_cached_snapshot(app: &mut App, cached: snapshot_cache::CachedSnapshot) {
    app.selected_id = cached.selected_id.clone();
    app.set_snapshot(cached.snapshot);
    let index = cached
        .selected_id
        .and_then(|id| app.filtered_sessions().position(|runtime| runtime.id == id));
    if let Some(index) = index {
        app.select_index(index);
    }
    app.data = DataSource::Cached {
        saved_at: cached.saved_at,
    };
}

/// The startup plan, in order (F5): nothing reads the registry before the
/// first frame is drawn. `main` follows it; the test pins it.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StartupStep {
    LoadPreferences,
    LoadCachedSnapshot,
    ConnectRmux,
    EnterScreen,
    FirstDraw,
    /// The first background registry read, on the first loop pass.
    BackgroundRefresh,
}

#[cfg(test)]
const fn startup_steps() -> [StartupStep; 6] {
    [
        StartupStep::LoadPreferences,
        StartupStep::LoadCachedSnapshot,
        StartupStep::ConnectRmux,
        StartupStep::EnterScreen,
        StartupStep::FirstDraw,
        StartupStep::BackgroundRefresh,
    ]
}

/// True when the event loop starts with a registry refresh requested.
const INITIAL_REFRESH_REQUESTED: bool = true;

/// The snapshot to save after a refresh, with the current selection.
fn snapshot_to_save(app: &App, environment: &str, now: f64) -> snapshot_cache::CachedSnapshot {
    snapshot_cache::CachedSnapshot::new(
        &app.snapshot,
        environment,
        &app.host_label,
        app.selected_id.clone(),
        now,
    )
}

/// Health and the input mark after a send (§3.2, §7.3): a delivered send
/// records its key-to-pane time and marks the session as answered here; an
/// undelivered one counts its keys as dropped.
fn record_send(app: &mut App, session: &str, delivered: bool, keys: u64, read_at: Instant) {
    let now = Instant::now();
    if delivered {
        app.health
            .key_to_pane
            .push(now, now.saturating_duration_since(read_at));
        app.note_input(session);
    } else {
        app.health.dropped_keys = app.health.dropped_keys.saturating_add(keys);
        app.status = Some("Provider pane is not ready; that input was not delivered".into());
    }
}

/// How long the selection must rest on a row, with the person present,
/// before an unread turn end counts as read (§5.2).
const SEEN_DWELL: Duration = Duration::from_secs(2);
/// "Present": a key or mouse event reached AGK this recently.
const PRESENT_WINDOW: Duration = Duration::from_secs(60);

/// The session to mark seen now, from in-memory state only (§5.2): the
/// TYPING session, or the row the selection rested on for `SEEN_DWELL`
/// with its preview visible while the person is present. Updates the dwell
/// tracker.
fn seen_due(app: &mut App, now: Instant, preview_visible: bool) -> Option<String> {
    if app.view != View::Sessions {
        app.dwell = None;
        return None;
    }
    let id = app.current_session().map(|runtime| runtime.id.clone())?;
    // The TYPING session is seen at once; a session browsed under the list
    // focus (Tab while typing) is seen by dwell, like a LIST selection.
    if app.typing_in_pane() {
        app.dwell = None;
        return Some(id);
    }
    match &app.dwell {
        Some((dwelling, _)) if *dwelling == id => {}
        _ => app.dwell = Some((id.clone(), now)),
    }
    let rested = app
        .dwell
        .as_ref()
        .is_some_and(|(_, since)| now.saturating_duration_since(*since) >= SEEN_DWELL);
    let present = app
        .last_user_input
        .is_some_and(|at| now.saturating_duration_since(at) <= PRESENT_WINDOW);
    (rested && present && preview_visible && !app.overlay.is_open()).then_some(id)
}

/// The badge redraw rule (§7.2): redraw only when its text changes.
fn badge_changed(drawn: Option<&str>, current: Option<&str>) -> bool {
    drawn != current
}

/// One cheap CLI call that tells what every session is really doing.
fn pane_facts() -> Option<std::collections::HashMap<String, data::PaneFacts>> {
    let output = Command::new("rmux")
        .args(["list-panes", "-a", "-F", data::PANE_FACTS_FORMAT])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| data::parse_pane_facts(&String::from_utf8_lossy(&output.stdout)))
}

/// Everything a registry refresh reads from disk and from the RMUX CLI.
/// It is produced on a blocking worker so the keyboard never waits for it.
struct RefreshOutcome {
    snapshot: data::RegistrySnapshot,
    pane_facts: std::collections::HashMap<String, data::PaneFacts>,
    /// Git branch by working directory, for the pane header.
    branches: std::collections::HashMap<String, String>,
    newest_buffer: Option<terminal::BufferStamp>,
    /// Text of `newest_buffer`, read here so the UI task never runs `rmux`.
    newest_text: Option<String>,
}

/// A refresh that has not finished by now is abandoned (its blocking thread
/// ends on its own) and counted as a failure, so one wedged `rmux` call cannot
/// stop refreshes, reconnects and pending-session timeouts.
const REFRESH_WATCHDOG: Duration = Duration::from_secs(10);
/// The live session list is one RPC on the UI task; it may not hold input.
const LIST_SESSIONS_TIMEOUT: Duration = Duration::from_millis(500);

/// Reads the registries, the pane facts and the newest RMUX buffer. Runs on
/// tokio's blocking pool: SQLite, YAML and `rmux` subprocesses can take
/// hundreds of milliseconds and must never sit in front of typed input.
fn read_refresh(
    registry: &RegistryClient,
    live_names: &[String],
    seen_buffer: Option<terminal::BufferStamp>,
) -> RefreshOutcome {
    let mut snapshot = registry.load(live_names);
    // Without fresh facts the modes are unknown, which reads as "plain pane".
    let pane_facts = pane_facts().unwrap_or_default();
    data::apply_pane_facts(&mut snapshot, &pane_facts, unix_now());
    // The pane header shows the branch of the session's directory; reading
    // `.git/HEAD` belongs here, off the UI thread.
    let branches = data::cwd_branches(&snapshot.runtimes);
    let newest_buffer = terminal::newest_buffer();
    let newest_text = newest_buffer
        .as_ref()
        .filter(|stamp| Some(*stamp) != seen_buffer.as_ref())
        .and_then(|stamp| terminal::buffer_text(&stamp.name));
    RefreshOutcome {
        snapshot,
        pane_facts,
        branches,
        newest_buffer,
        newest_text,
    }
}

/// What the footer needs from the UI to describe the current context.
#[derive(Clone, Debug, PartialEq)]
struct FooterContext {
    tokens: Option<u64>,
    model: Option<String>,
    runtimes: usize,
    directory: Option<PathBuf>,
}

/// Host metrics (CPU, RAM, disks, git branch) on their own thread. Reading
/// every disk and spawning `git` costs up to a second; the UI only sends the
/// context when it changes and copies the latest snapshot when it is ready.
struct FooterWorker {
    /// `None` pauses the worker: host metrics are read only while Settings
    /// is open.
    context: mpsc::Sender<Option<FooterContext>>,
    latest: Arc<Mutex<Option<system_info::FooterSnapshot>>>,
}

impl FooterWorker {
    fn start() -> Self {
        let (context, requests) = mpsc::channel::<Option<FooterContext>>();
        let latest = Arc::new(Mutex::new(None));
        let published = Arc::clone(&latest);
        std::thread::Builder::new()
            .name("agk-footer".into())
            .spawn(move || {
                let mut host = SystemInfoService::new();
                let mut current: Option<FooterContext> = None;
                loop {
                    match requests.recv_timeout(system_info::DEFAULT_REFRESH_INTERVAL) {
                        Ok(mut next) => {
                            // Only the newest context matters.
                            while let Ok(newer) = requests.try_recv() {
                                next = newer;
                            }
                            current = next;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                    let Some(context) = current.as_ref() else {
                        continue;
                    };
                    host.refresh_for_context(
                        context.tokens,
                        context.model.as_deref(),
                        context.runtimes,
                        context.directory.as_deref(),
                    );
                    if let Ok(mut slot) = published.lock() {
                        *slot = Some(host.snapshot().clone());
                    }
                }
            })
            .expect("spawn the footer thread");
        Self { context, latest }
    }

    fn take(&self) -> Option<system_info::FooterSnapshot> {
        self.latest.lock().ok()?.take()
    }
}

async fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    rmux: &mut Rmux,
    registry: &Arc<RegistryClient>,
    app: &mut App,
) -> Result<()> {
    let footer = FooterWorker::start();
    let mut footer_context: Option<FooterContext> = None;
    let mut last_refresh = Instant::now();
    // The first frame never waits for the registry: the first read starts
    // on the first loop pass (§8.3).
    let mut refresh_requested = INITIAL_REFRESH_REQUESTED;
    let mut refresh_job: Option<(Instant, tokio::task::JoinHandle<RefreshOutcome>)> = None;
    let mut manual_refresh_in_flight = false;
    // The screen is drawn only when something it shows has changed.
    let mut dirty = true;
    let mut pending_session: Option<PendingSession> = None;
    let mut preview_cache = PreviewCache::default();
    // Window resizes and lease writes run on their own thread (§3.4).
    let sizes = lease::SizeWorker::spawn();
    let mut held_lease: Option<lease::HeldLease> = None;
    let mut observed_status = app.status.clone();
    let mut status_since = Instant::now();
    let mut last_preview_refresh = Instant::now() - PREVIEW_REFRESH_TIME;
    let mut last_footer_refresh = Instant::now() - FOOTER_CONTEXT_REFRESH_TIME;
    let mut preview_refresh_requested = true;
    let mut rendered_layout = None;
    let mut refresh_failures = 0u32;
    let mut last_click: Option<(u16, u16, Instant)> = None;
    let mut last_tab_at: Option<Instant> = None;
    let mut grid_capture_pending = false;
    let mut shown_title: Option<String> = None;
    // Text a provider copied (OSC 52, copy-mode) lands in an RMUX buffer.
    // AGK mirrors panes without attaching a client, so it relays new buffers
    // to the real clipboard itself. The buffer present at startup is old.
    let mut seen_buffer = terminal::newest_buffer();
    let open_request = open_request_path();
    // Row ages are whole minutes; one redraw when the minute turns keeps
    // them true on an idle screen without drawing on every tick.
    let mut drawn_minute = age_minute(unix_now());
    let environment = registry.environment.clone();
    let runtime_db = registry.paths.runtime_db.clone();
    let answered_db = runtime_db.clone();
    let cache_path = snapshot_path(&environment);
    let mut jobs = Jobs::default()
        .with_writers(
            Arc::new(move |id: &str, at: f64| {
                data::write_seen(&runtime_db, id, at).map_err(|error| format!("{error:#}"))
            }),
            Arc::new(
                move |cached: &snapshot_cache::CachedSnapshot| match &cache_path {
                    Some(path) => {
                        snapshot_cache::save(path, cached).map_err(|error| error.to_string())
                    }
                    None => Ok(()),
                },
            ),
        )
        .with_answered_writer(Arc::new(move |id: &str, at: f64| {
            data::clear_answered(&answered_db, id, at).map_err(|error| format!("{error:#}"))
        }));
    // The `data Ns` badge text last drawn; it redraws only when it changes.
    let mut drawn_badge: Option<String> = None;
    // An alert waiting for the frame to be drawn first.
    let mut pending_alert: Option<model::Alert> = None;
    let mut pending_prompt: Option<PendingPrompt> = None;
    let mut previous_view = app.view;
    let mut library_forced = false;

    'event_loop: loop {
        // Jobs: abandon the stale, apply the finished. Neither waits.
        for kind in jobs.abandon_stale(app, Instant::now()) {
            app.status = Some(format!(
                "{} {} did not finish in 60 s",
                kind.verb(),
                kind.subject()
            ));
            dirty = true;
        }
        if !jobs.is_empty() {
            for (kind, outcome) in jobs.take_finished(app).await {
                dirty = true;
                let effects = apply_job(app, kind, outcome);
                if let Some(pending) = effects.pending {
                    replace_pending_session(app, &mut pending_session, Some(pending));
                }
                refresh_requested |= effects.refresh;
                if effects.clear_preview {
                    preview_cache.clear();
                    preview_refresh_requested = true;
                }
            }
        }
        // Background reads, only for the screen that shows them.
        if jobs::providers_request(app, unix_now()) {
            queue_providers(app, &mut jobs, unix_now());
            dirty = true;
        }
        if jobs::library_request(app, previous_view, library_forced) {
            queue_action_job(app, &mut jobs, registry, JobKind::LoadLibrary);
            dirty = true;
        }
        library_forced = false;
        // Entering the Archive, or showing it after a close dropped the cache.
        let archive_entered =
            app.view == View::Archive && (previous_view != View::Archive || app.archived.is_none());
        let launcher_needs_names =
            matches!(app.overlay, Overlay::Launcher(_)) && app.archived.is_none();
        if !app.archive_loading && (archive_entered || launcher_needs_names) {
            queue_action_job(
                app,
                &mut jobs,
                registry,
                JobKind::LoadArchive {
                    names_only: !archive_entered,
                },
            );
            dirty = true;
        }
        previous_view = app.view;
        if let Some(prompt) = pending_prompt.as_ref() {
            let runs_shell = app
                .pane_facts
                .get(&prompt.name)
                .is_none_or(data::PaneFacts::runs_shell);
            match jobs::prompt_due(
                prompt.kind,
                runs_shell,
                prompt.live_at,
                prompt.last_change,
                Instant::now(),
            ) {
                PromptDue::Wait => {}
                PromptDue::Send => {
                    let prompt = pending_prompt.take().expect("checked above");
                    let target = app
                        .snapshot
                        .runtimes
                        .iter()
                        .find(|runtime| runtime.name == prompt.name)
                        .map_or_else(
                            || prompt.name.clone(),
                            |runtime| runtime.rmux_session.clone(),
                        );
                    queue_action_job(
                        app,
                        &mut jobs,
                        registry,
                        JobKind::SendPrompt {
                            name: prompt.name,
                            target,
                            text: prompt.text,
                        },
                    );
                }
                PromptDue::GiveUp => {
                    let prompt = pending_prompt.take().expect("checked above");
                    give_up_prompt(app, &prompt);
                    dirty = true;
                }
            }
        }
        if app.status != observed_status {
            observed_status.clone_from(&app.status);
            status_since = Instant::now();
            dirty = true;
        } else if app.status.is_some() && status_since.elapsed() >= Duration::from_secs(4) {
            app.status = None;
            observed_status = None;
            dirty = true;
        }
        if refresh_job.is_none()
            && (refresh_requested || last_refresh.elapsed() >= REGISTRY_REFRESH_TIME)
        {
            // The live list is one fast RPC; the slow disk and CLI reads run
            // on the blocking pool and are applied when they finish.
            let listed = tokio::time::timeout(LIST_SESSIONS_TIMEOUT, rmux.list_sessions())
                .await
                .map_err(|_| anyhow::anyhow!("RMUX did not answer within 500 ms"))
                .and_then(|result| result.context("list RMUX sessions"));
            match listed {
                Ok(names) => {
                    let live_names = names
                        .into_iter()
                        .map(|name| name.as_ref().to_owned())
                        .collect::<Vec<_>>();
                    let registry = Arc::clone(registry);
                    let seen = seen_buffer.clone();
                    refresh_job = Some((
                        Instant::now(),
                        tokio::task::spawn_blocking(move || {
                            read_refresh(&registry, &live_names, seen)
                        }),
                    ));
                    manual_refresh_in_flight = refresh_requested;
                    refresh_requested = false;
                }
                Err(error) => {
                    refresh_failures += 1;
                    if refresh_failures >= RECONNECT_AFTER_FAILURES {
                        return Err(error.context("lost the RMUX connection"));
                    }
                    app.status = Some(format!("Refresh failed: {error:#}"));
                    last_refresh = Instant::now();
                    refresh_requested = false;
                    dirty = true;
                }
            }
        }
        if refresh_job
            .as_ref()
            .is_some_and(|(started, _)| started.elapsed() >= REFRESH_WATCHDOG)
        {
            refresh_job = None;
            manual_refresh_in_flight = false;
            refresh_failures += 1;
            if refresh_failures >= RECONNECT_AFTER_FAILURES {
                return Err(anyhow::anyhow!("the registry refresh stopped answering")
                    .context("lost the RMUX connection"));
            }
            app.status = Some("Refresh is taking too long; retrying".into());
            last_refresh = Instant::now();
            dirty = true;
        }
        if refresh_job
            .as_ref()
            .is_some_and(|(_, job)| job.is_finished())
        {
            let (_, job) = refresh_job.take().expect("checked above");
            match job.await {
                Ok(outcome) => {
                    refresh_failures = 0;
                    app.data = DataSource::Fresh { at: Instant::now() };
                    if app.pane_facts != outcome.pane_facts {
                        app.pane_facts = outcome.pane_facts;
                        dirty = true;
                    }
                    if app.cwd_branches != outcome.branches {
                        app.cwd_branches = outcome.branches;
                        dirty = true;
                    }
                    let changed = app.set_snapshot(outcome.snapshot);
                    if changed {
                        dirty = true;
                    }
                    if let Some(alert) = app.collect_alerts() {
                        pending_alert = Some(alert);
                    }
                    if snapshot_cache::save_due(changed, jobs.last_snapshot_save, Instant::now()) {
                        let cached = snapshot_to_save(app, &environment, unix_now());
                        jobs.save_snapshot(app, cached);
                    }
                    let resolution = pending_session
                        .as_ref()
                        .map(|pending| resolve_pending_session(app, pending, Instant::now()));
                    match resolution {
                        Some(PendingResolution::Ready {
                            name,
                            enter_terminal,
                        }) => {
                            if let Some((kind, text)) =
                                pending_session.take().and_then(|pending| pending.prompt)
                            {
                                let now = Instant::now();
                                if let Some(old) = pending_prompt.replace(PendingPrompt {
                                    name: name.clone(),
                                    kind,
                                    text,
                                    live_at: now,
                                    last_change: now,
                                }) {
                                    give_up_prompt(app, &old);
                                }
                            }
                            pending_session = None;
                            dirty = true;
                            if enter_terminal {
                                app.typed_session = Some(name.clone());
                                app.mode = Mode::Terminal;
                                app.focus = Focus::Detail;
                                app.expanded = false;
                                app.scroll_preview_live();
                                preview_cache.clear();
                                preview_refresh_requested = true;
                                app.status = Some(format!("Created and opened {name}"));
                            } else {
                                app.status = Some(format!("Renamed and selected {name}"));
                            }
                        }
                        Some(PendingResolution::TimedOut { name, registered }) => {
                            let why = if registered {
                                "was created but its provider terminal did not stay live"
                            } else {
                                "did not appear in RMUX after creation"
                            };
                            app.status = Some(format!("Session {name} {why}"));
                            if let Some((kind, text)) =
                                pending_session.take().and_then(|pending| pending.prompt)
                            {
                                give_up_text(app, kind, &text, &format!("session {name} {why}"));
                            }
                        }
                        Some(PendingResolution::Waiting) | None => {}
                    }
                    if manual_refresh_in_flight {
                        app.status
                            .get_or_insert_with(|| "RMUX and MCP registries refreshed".into());
                    }
                    let newest = outcome.newest_buffer;
                    if newest.is_some() && newest != seen_buffer {
                        if let Some(text) = outcome.newest_text {
                            copy_to_clipboard(app, &text, "Provider copy");
                        }
                        seen_buffer = newest;
                    }
                }
                Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
                Err(error) => {
                    app.status = Some(format!("Refresh failed: {error}"));
                }
            }
            manual_refresh_in_flight = false;
            last_refresh = Instant::now();
        }

        if let Some(path) = open_request.as_deref()
            && let Some(name) = read_open_request(path)
        {
            if app
                .snapshot
                .runtimes
                .iter()
                .any(|runtime| runtime.name == name)
            {
                let _ = std::fs::remove_file(path);
                dirty = true;
                if app.select_session_by_name(&name) && enter_selected_terminal(app) {
                    preview_cache.clear();
                    preview_cache.invalidate_layout();
                    preview_refresh_requested = true;
                    app.status = Some(format!("Opened {name} from the Stream Deck"));
                } else {
                    app.status = Some(format!("Stream Deck: {name} is not live"));
                }
            } else if last_refresh.elapsed() >= Duration::from_millis(500) {
                // A session created a moment ago is not in the snapshot yet.
                refresh_requested = true;
            }
        }

        let title =
            identity::window_title(app.current_session().filter(|_| app.view == View::Sessions));
        if shown_title.as_deref() != Some(title.as_str()) {
            terminal::set_title(&title);
            shown_title = Some(title);
        }

        // Entering or leaving Settings is sent at once; context changes
        // inside Settings are throttled.
        let settings_toggled = footer_context.is_some() != app.settings_open();
        if settings_toggled || last_footer_refresh.elapsed() >= FOOTER_CONTEXT_REFRESH_TIME {
            if let Some(request) = footer_request(app, footer_context.as_ref()) {
                let _ = footer.context.send(request.clone());
                footer_context = request;
            }
            last_footer_refresh = Instant::now();
        }
        if let Some(snapshot) = footer.take() {
            app.footer = snapshot;
            dirty = true;
        }
        let size = terminal.size()?;
        // The drawn geometry itself: Tab between the typing pane and the
        // list beside it changes nothing here, so it never forces a clear;
        // a zoom, `z` or a resize does.
        let layout = (app.mode, app.view, frame_layout_of(app, size));
        if rendered_layout != Some(layout) {
            // Mode changes and responsive pane transitions rewrite large areas.
            // Force the physical terminal to match Ratatui's model instead of
            // trusting a stale differential buffer after an alternate-screen
            // transition or resize.
            terminal.clear()?;
            preview_cache.invalidate_layout();
            preview_refresh_requested = true;
            rendered_layout = Some(layout);
            dirty = true;
        }
        if app.view == View::Sessions {
            // One geometry for preview and typing: the rmux window is sized
            // to exactly the pane the renderer draws.
            let pane = frame_layout_of(app, size).pane;
            app.preview_width = pane.width;
            app.preview_height = pane.height;
        }
        // Size ownership (§3.4): finished resizes become this client's
        // lease; a lease on a session no longer typed into is released.
        // Neither waits: the worker thread runs every rmux call.
        for resized in sizes.finished() {
            if resized.ok {
                if preview_cache.session.as_deref() == Some(resized.session.as_str()) {
                    preview_cache.size = Some(resized.size);
                }
                if let Some(previous) = held_lease
                    .take()
                    .filter(|previous| previous.session != resized.session)
                {
                    sizes.send(previous.release(jobs::should_resize(app)));
                }
                // The floor is the resized session's own kind, not the
                // one typed into now (the typed session may have changed
                // while the resize was in flight).
                let kind = app
                    .snapshot
                    .runtimes
                    .iter()
                    .find(|runtime| runtime.rmux_session == resized.session)
                    .map_or_else(
                        || app.pane_kind(),
                        |runtime| identity::ProviderFamily::of_runtime(runtime).pane_kind(),
                    );
                held_lease = Some(lease::HeldLease {
                    kind,
                    session: resized.session,
                    size: resized.size,
                });
            }
        }
        if let Some(held) = held_lease.take() {
            if lease_still_held(app, &held) {
                held_lease = Some(held);
            } else {
                sizes.send(held.release(jobs::should_resize(app)));
            }
        }
        // A pane snapshot is an RPC and must never sit in front of queued
        // keyboard input. Capture only a visible preview. The pane handle is
        // reused between frames, but its identity is re-checked so a session
        // created or recreated after startup does not stay offline.
        let input_pending = event::poll(Duration::ZERO)?;
        let history_requested = app.preview_scroll > 0 && preview_cache.history.is_none();
        // A live provider is polled fast while it is in front of the user;
        // a preview beside the list can lag a little and costs less.
        let preview_interval = if app.mode == Mode::Terminal {
            PREVIEW_REFRESH_TIME
        } else {
            PREVIEW_IDLE_REFRESH_TIME
        };
        // The pane is frozen while the pointer is selecting, otherwise the
        // text would scroll away from under the highlight.
        if !app.selecting()
            && preview_is_visible(app)
            && (preview_refresh_requested
                || history_requested
                || (!input_pending && last_preview_refresh.elapsed() >= preview_interval))
        {
            let before = preview_cache.fingerprint();
            refresh_preview(rmux, app, &mut preview_cache, &sizes).await;
            if preview_cache.fingerprint() != before {
                dirty = true;
                if let Some(prompt) = pending_prompt.as_mut()
                    && app.selected_session_name() == Some(prompt.name.as_str())
                {
                    prompt.last_change = Instant::now();
                }
            }
            last_preview_refresh = Instant::now();
            preview_refresh_requested = false;
        } else if app.view != View::Sessions && preview_cache.session.is_some() {
            preview_cache.clear();
            dirty = true;
        }
        app.preview_source = preview_cache.source();
        app.health.refresh_failures = refresh_failures;
        // Seen marks: the TYPING session, or a rested selection (§5.2).
        // In-memory only; the runtime.db write is a job.
        let visible = preview_is_visible(app);
        if let Some(id) = seen_due(app, Instant::now(), visible)
            && let Some((id, at)) = app.mark_seen(&id)
        {
            jobs.mark_seen(app, id, at);
            dirty = true;
        }
        // Questions answered through AGK: the runtime.db clear is a job.
        for (id, at) in std::mem::take(&mut app.answered) {
            jobs.clear_answered(app, id, at);
        }
        let badge = model::data_age(app.data, Instant::now(), unix_now());
        if badge_changed(drawn_badge.as_deref(), badge.as_deref()) {
            dirty = true;
        }
        let minute = age_minute(unix_now());
        if minute != drawn_minute {
            drawn_minute = minute;
            // Row ages and the Library read age are whole minutes.
            if matches!(app.view, View::Sessions | View::Archive) || app.view.is_library() {
                dirty = true;
            }
        }
        if needs_draw(dirty, grid_capture_pending, app.selecting()) {
            input::settle_palette(app);
            let draw_started = Instant::now();
            let frame = terminal.draw(|frame| ui::draw(frame, app, preview_cache.view()))?;
            if grid_capture_pending || app.selecting() {
                app.preview_grid = app
                    .preview_rect
                    .map(|rect| ui::capture_preview_grid(frame.buffer, rect));
                grid_capture_pending = false;
            }
            let drawn_at = Instant::now();
            app.health
                .frame
                .push(drawn_at, drawn_at.saturating_duration_since(draw_started));
            drawn_badge = badge;
            dirty = false;
        }
        // An alert goes out after the frame, never inside `terminal.draw`.
        if let Some(alert) = pending_alert.take() {
            terminal::ring(app.preferences.alert, &alert.names);
        }

        if !input_pending && !event::poll(FRAME_TIME)? {
            continue;
        }
        // Any input can change what is shown.
        dirty = true;
        let drain_started = Instant::now();
        let mut queued_events = vec![event::read()?];
        while drain_started.elapsed() < INPUT_DRAIN_BUDGET && event::poll(Duration::ZERO)? {
            queued_events.push(event::read()?);
        }
        if queued_events
            .iter()
            .any(|event| matches!(event, Event::Key(_) | Event::Mouse(_) | Event::Paste(_)))
        {
            app.last_user_input = Some(drain_started);
        }
        if app.mode == Mode::Terminal && app.focus == Focus::Detail {
            // A drop or paste the host terminal typed instead of bracketing
            // reaches the provider as the paste it was (see burst.rs).
            queued_events = burst::coalesce(queued_events);
        }

        let mut typed = String::new();
        for mut event in queued_events {
            if !typed.is_empty() && typed_character(&event).is_none() {
                send_typed(rmux, app, &mut preview_cache, &mut typed, drain_started).await;
            }
            if let Event::Mouse(mouse) = &event
                && let Some(wheel) = program_wheel(app, mouse)
            {
                // A full-screen program has no RMUX scrollback: the wheel is
                // its own, exactly as in a directly attached terminal.
                let target = preview_cache
                    .target
                    .clone()
                    .or_else(|| app.current_session().map(|run| run.rmux_session.clone()));
                if let Some(target) = target {
                    send_wheel(&target, &wheel);
                    app.scroll_preview_live();
                    preview_refresh_requested = true;
                }
                continue;
            }
            if let Event::Mouse(mouse) = &event {
                match select_with_mouse(app, mouse, &mut last_click, Instant::now()) {
                    SelectionOutcome::Ignored => {}
                    SelectionOutcome::Started => grid_capture_pending = true,
                    SelectionOutcome::Consumed => continue,
                    SelectionOutcome::Copy(text) => {
                        copy_to_clipboard(app, &text, "Copied");
                        preview_refresh_requested = true;
                        continue;
                    }
                }
            }
            if !matches!(&event, Event::Key(key) if key.kind == KeyEventKind::Release)
                && !matches!(&event, Event::Key(key) if accepts_key(key) && key.code == KeyCode::Tab)
            {
                last_tab_at = None;
            }
            let mut replay_enter = false;
            if app.mode == Mode::Terminal {
                match &event {
                    Event::Key(key) if accepts_key(key) && key.code == KeyCode::Tab => {
                        // Tab is AGK's while typing, as in the perf build:
                        // the list beside the pane takes the focus, a quick
                        // double Tab zooms the pane, Tab again restores.
                        let double = register_tab(&mut last_tab_at, Instant::now());
                        let size = terminal.size()?;
                        let selected_before = app.selected_session_name().map(str::to_owned);
                        typing_tab(app, double, list_beside_pane(size));
                        if selected_before.as_deref() != app.selected_session_name() {
                            preview_cache.clear();
                        }
                        preview_cache.invalidate_layout();
                        preview_refresh_requested = true;
                        continue;
                    }
                    Event::Key(key) if accepts_key(key) => match typing_key_route(app, key) {
                        TypingKey::LeaveTyping => {
                            leave_typing(app);
                            preview_cache.invalidate_layout();
                            preview_refresh_requested = true;
                            continue;
                        }
                        TypingKey::Scroll => {
                            preview_refresh_requested = true;
                            continue;
                        }
                        TypingKey::ListMoved => {
                            // Another session under the list focus: its
                            // preview is live at once.
                            preview_cache.clear();
                            preview_refresh_requested = true;
                            continue;
                        }
                        TypingKey::ListEntered => {
                            preview_cache.invalidate_layout();
                            preview_refresh_requested = true;
                            continue;
                        }
                        TypingKey::Swallow => continue,
                        TypingKey::Control => {
                            // Enter on an ended row lands here too: the
                            // LIST dispatcher resumes it.
                            // Every other LIST key works from the list focus:
                            // AGK leaves typing and the normal dispatcher
                            // below runs it (n, x, r, q, ←/→, space, …).
                            app.mode = Mode::Control;
                            app.view = View::Sessions;
                            app.expanded = false;
                            preview_cache.invalidate_layout();
                            preview_refresh_requested = true;
                        }
                        TypingKey::Forward => {}
                    },
                    Event::Mouse(mouse) => {
                        let size = terminal.size()?;
                        match typing_mouse(app, mouse, size) {
                            TypingMouse::Ignore => continue,
                            TypingMouse::LeftTyping
                            | TypingMouse::Switched
                            | TypingMouse::ListMoved => {
                                preview_cache.clear();
                                preview_cache.invalidate_layout();
                                preview_refresh_requested = true;
                                continue;
                            }
                            TypingMouse::Focused => {
                                preview_cache.invalidate_layout();
                                preview_refresh_requested = true;
                                continue;
                            }
                            TypingMouse::Scrolled => {
                                preview_refresh_requested = true;
                                continue;
                            }
                            TypingMouse::FocusedForward => {
                                // Falls through to the provider below.
                                preview_cache.invalidate_layout();
                                preview_refresh_requested = true;
                            }
                            TypingMouse::Resume => {
                                // typing_mouse left typing; the LIST
                                // dispatcher below runs Enter on the row.
                                replay_enter = true;
                                preview_cache.invalidate_layout();
                                preview_refresh_requested = true;
                            }
                            TypingMouse::Forward => {}
                        }
                    }
                    Event::Paste(_) if app.focus == Focus::List => {
                        app.status =
                            Some("The list has the focus; tab returns to the session".into());
                        continue;
                    }
                    Event::Resize(width, height) => {
                        // The focus never stays on a list that is not drawn:
                        // too narrow for it, back to LIST as Tab would go.
                        if app.typing_list_focus()
                            && !list_beside_pane(ratatui::layout::Size::new(*width, *height))
                        {
                            leave_typing(app);
                        }
                        preview_cache.invalidate_layout();
                        preview_refresh_requested = true;
                        continue;
                    }
                    _ => {}
                }
            }
            if replay_enter {
                event = Event::Key(enter_key());
            }
            if app.mode == Mode::Terminal {
                // Every other key, Esc, shift-Tab and ctrl-r included, goes
                // to the provider. Tab and Ctrl-g are the keys AGK keeps.
                if app.focus != Focus::Detail {
                    continue;
                }
                {
                    // AGK never interleaves its paste with the user's keys.
                    if pending_prompt
                        .as_ref()
                        .is_some_and(|prompt| typed_first(app, prompt, &event))
                    {
                        pending_prompt = None;
                        app.status = Some("First prompt not sent: you typed first".into());
                    }
                    if app.preview_scroll > 0 {
                        app.scroll_preview_live();
                        preview_refresh_requested = true;
                    }
                    // Another viewer resized the session: the client typing
                    // takes it back on the next preview refresh, at most
                    // once per backoff, never with a spawn here.
                    reclaim_size(app, &mut preview_cache);
                    if let Some(character) = typed_character(&event) {
                        // Characters typed in one burst leave as one RPC.
                        typed.push(character);
                        preview_refresh_requested = true;
                        continue;
                    }
                    let session = app
                        .current_session()
                        .map(|runtime| runtime.rmux_session.clone());
                    let counts = matches!(event, Event::Key(_) | Event::Paste(_));
                    let undelivered =
                        send_terminal_event(rmux, app, &mut preview_cache, event.clone()).await;
                    if let Some(session) = session.filter(|_| counts || undelivered) {
                        record_send(app, &session, !undelivered, 1, drain_started);
                    } else if undelivered {
                        app.status =
                            Some("Provider pane is not ready; that input was not delivered".into());
                    }
                }
                continue;
            }

            let detail_available = detail_available(app);
            let preview_scroll_before = app.preview_scroll;
            let selected_session_before = app.selected_session_name().map(str::to_owned);
            let action = {
                match event {
                    Event::Mouse(mouse) => {
                        let size = terminal.size()?;
                        let outcome = handle_mouse(app, mouse, size);
                        if outcome.preview_scrolled {
                            preview_refresh_requested = true;
                        }
                        if let Some(key) = outcome.key {
                            // A second click acts exactly like its key.
                            input::handle_key_for_layout(
                                app,
                                key,
                                detail_available,
                                density(size.width, size.height) == Density::Compact,
                            )
                        } else if outcome.activate_session {
                            Action::EnterTerminal
                        } else {
                            Action::None
                        }
                    }
                    Event::Key(key)
                        if accepts_key(&key)
                            && key.code == KeyCode::Tab
                            && app.view == View::Sessions
                            && !app.overlay.is_open() =>
                    {
                        let double = register_tab(&mut last_tab_at, Instant::now());
                        if session_tab(app, detail_available, double) {
                            Action::EnterTerminal
                        } else {
                            Action::None
                        }
                    }
                    Event::Key(key) if accepts_key(&key) => {
                        let size = terminal.size()?;
                        input::handle_key_for_layout(
                            app,
                            key,
                            detail_available,
                            density(size.width, size.height) == Density::Compact,
                        )
                    }
                    Event::Paste(text) => input::handle_paste(app, &text),
                    Event::Resize(_, _) => {
                        preview_cache.invalidate_layout();
                        preview_refresh_requested = true;
                        Action::None
                    }
                    _ => Action::None,
                }
            };
            if app.preview_scroll != preview_scroll_before {
                preview_refresh_requested = true;
            }
            if selected_session_before.as_deref() != app.selected_session_name() {
                preview_cache.clear();
                preview_refresh_requested = true;
            }
            match action {
                Action::None => {}
                Action::Quit => {
                    release_at_exit(app, held_lease.take());
                    jobs.flush_saves().await;
                    save_snapshot_at_quit(app, &environment, &jobs).await;
                    break 'event_loop;
                }
                Action::Reload => {
                    release_at_exit(app, held_lease.take());
                    jobs.flush_saves().await;
                    return reload_agk(terminal);
                }
                Action::Refresh => {
                    registry.forget_detected_projects();
                    refresh_requested = true;
                    library_forced = app.view.is_library();
                    preview_cache.clear();
                    preview_refresh_requested = true;
                }
                Action::PersistPreferences => jobs.save(app),
                Action::InstallProvider { id } => match install_provider(terminal, &id) {
                    Ok(true) => {
                        app.status = Some(format!("Provider {id} installed and verified"));
                        refresh_requested = true;
                        rendered_layout = None;
                        preview_refresh_requested = true;
                    }
                    Ok(false) => {
                        app.status = Some(format!("Provider {id} setup did not complete"));
                        refresh_requested = true;
                        rendered_layout = None;
                        preview_refresh_requested = true;
                    }
                    Err(error) => {
                        app.status = Some(format!("Provider setup failed: {error:#}"));
                        rendered_layout = None;
                        preview_refresh_requested = true;
                    }
                },
                Action::EnterTerminal => {
                    if enter_selected_terminal(app) {
                        preview_cache.invalidate_layout();
                        preview_refresh_requested = true;
                    }
                }
                Action::Copy { text } => {
                    // A status that already explains the copy is kept.
                    let verb = app
                        .status
                        .clone()
                        .filter(|status| status.starts_with(&format!("Copied {text} ·")))
                        .unwrap_or_else(|| format!("Copied {text}"));
                    copy_to_clipboard(app, &text, &verb);
                }
                Action::AutoTitle { target } => match spawn_auto_title(&target) {
                    Ok(()) => {
                        app.mark_pending(&target.name, "titling");
                        app.status = Some(format!(
                            "Titling {} from its work (local model); it appears on the next refresh",
                            target.name
                        ));
                    }
                    Err(error) => {
                        app.status = Some(format!("Auto-title failed: {error:#}"));
                    }
                },
                other => {
                    if let Some(kind) = action_job(app, &mut jobs, other) {
                        queue_action_job(app, &mut jobs, registry, kind);
                    }
                }
            }
        }
        if !typed.is_empty() {
            send_typed(rmux, app, &mut preview_cache, &mut typed, drain_started).await;
        }
    }
    Ok(())
}

/// True when the user types into the session that still waits for its
/// first prompt: AGK then drops the prompt instead of mixing it in.
fn typed_first(app: &App, prompt: &PendingPrompt, event: &Event) -> bool {
    matches!(event, Event::Key(_) | Event::Paste(_))
        && app.selected_session_name() == Some(prompt.name.as_str())
}

/// The clipboard fallback of a first prompt that never found a ready pane.
fn give_up_prompt(app: &mut App, prompt: &PendingPrompt) {
    give_up_text(app, prompt.kind, &prompt.text, "was not ready after 20 s");
}

/// Puts a first prompt AGK will not send on the clipboard, and says so only
/// when the copy worked. A failed copy keeps the text in the status line.
fn give_up_text(app: &mut App, kind: SessionKind, text: &str, why: &str) {
    let label = kind.label();
    if copy_to_clipboard(app, text, "First prompt") {
        app.status = Some(format!(
            "{label} {why}; the first prompt is in the clipboard"
        ));
    } else {
        let failure = app.status.take().unwrap_or_default();
        app.status = Some(not_kept_status(label, why, &failure, text));
    }
}

/// The status of a first prompt the clipboard did not take. Addresses stay
/// masked even here: a delegated provider command carries one in its
/// command line.
fn not_kept_status(label: &str, why: &str, failure: &str, text: &str) -> String {
    let flat = providers::mask_text(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    format!("{label} {why}; {failure}, so the first prompt was not kept: {flat}")
}

/// Replaces the single pending-session slot; a prompt the old one still
/// carried goes to the clipboard instead of being dropped.
fn replace_pending_session(
    app: &mut App,
    slot: &mut Option<PendingSession>,
    next: Option<PendingSession>,
) {
    if let Some(PendingSession {
        prompt: Some((kind, text)),
        name,
        ..
    }) = std::mem::replace(slot, next)
    {
        give_up_text(
            app,
            kind,
            &text,
            &format!("session {name} was replaced before it was live"),
        );
    }
}

/// The session name an action's job will hold.
fn action_session(action: &Action) -> Option<&str> {
    match action {
        Action::CreateSession { name, .. } => Some(name),
        Action::OpenAgent { session, .. } => Some(session),
        Action::ResumeConversation { target }
        | Action::RestoreSession { target }
        | Action::RenameSession { target, .. }
        | Action::SetTitle { target, .. }
        | Action::CloseSession { target } => Some(&target.name),
        Action::OpenExternal { name, .. } => Some(name),
        _ => None,
    }
}

/// True for a row with no RMUX session behind it: read from another app's
/// store and not live.
fn preview_is_external(runtime: &data::RuntimeRecord) -> bool {
    !runtime.live && runtime.source.store_only()
}

fn home_dir() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// A delegated, non-interactive provider command (STEP4-SPEC §7.4). Only
/// whitelisted argv run; over SSH nothing is opened on the remote Mac.
fn run_provider_command(
    command: &providers::ProviderCommand,
    home: &std::path::Path,
    ssh: bool,
) -> std::result::Result<String, String> {
    use providers::ProviderCommand;
    match command {
        ProviderCommand::OpenLlmUsage => {
            if ssh {
                return Ok(
                    "LLM Usage opens on the Mac that runs it; nothing opened over SSH".into(),
                );
            }
            let argv = command.argv(home)?;
            match providers::run_capture(&argv, None, Duration::from_secs(5))? {
                (0, _) => Ok("Opened LLM Usage · pick the account, then Use in Claude Code".into()),
                (code, _) => Err(format!("open -a \"LLM Usage\" failed (exit {code})")),
            }
        }
        ProviderCommand::SwitchClaude { account_id } => {
            if !providers::switch_cli_available(&providers::llm_usage_binary(home)) {
                return Err("LLM Usage has no --switch-claude yet · nothing was switched".into());
            }
            providers::switch_then_sync(account_id, home, &|argv: &[String]| {
                providers::run_capture(argv, None, Duration::from_secs(30)).map(|(code, _)| code)
            })
        }
        _ => Err("this command runs in a visible session".into()),
    }
}

/// The session of a delegated provider command: a shell in `$HOME` that
/// types the whitelisted argv, so the person sees and answers it
/// (claude-add-account's sign-in code, codex login). Never the launcher's
/// remembered agent.
fn provider_session_job(app: &mut App, command: &providers::ProviderCommand) -> Option<JobKind> {
    let argv = match command.argv(std::path::Path::new(&app.home)) {
        Ok(argv) => argv,
        Err(error) => {
            app.status = Some(error);
            return None;
        }
    };
    let base = command.session_name();
    let taken = |name: &str| {
        app.snapshot
            .runtimes
            .iter()
            .chain(app.launching.iter())
            .any(|runtime| runtime.name == name)
            || app.refused_names.contains(name)
    };
    let name = std::iter::once(base.clone())
        .chain((2..100).map(|index| format!("{base}-{index}")))
        .find(|name| !taken(name))?;
    let folder = app.home.clone();
    app.add_launch_placeholder(SessionKind::Shell, &name, &folder, None);
    Some(JobKind::Create {
        kind: SessionKind::Shell,
        name,
        folder,
        project: None,
        prompt: Some(providers::shell_line(&argv)),
        delegated: true,
    })
}

/// Queues one Providers read with the session list and the last read
/// (a failed source keeps its rows). The input loop never waits on it.
fn queue_providers(app: &mut App, jobs: &mut Jobs, now: f64) {
    let sessions = app
        .snapshot
        .runtimes
        .iter()
        .map(|runtime| providers::SessionProbe {
            name: runtime.name.clone(),
            rmux_session: runtime.rmux_session.clone(),
            family: identity::ProviderFamily::of_runtime(runtime),
            profile: runtime.hermes_profile.clone(),
            system: match runtime.source {
                data::Source::T3 => "T3",
                data::Source::HermesChat(_) | data::Source::HermesCli => "Hermes",
                _ => "rmux",
            },
            live: runtime.live,
        })
        .collect::<Vec<_>>();
    queue_providers_with(app, jobs, now, sessions, |sessions, previous, now| {
        let env = providers::ProviderEnv::discover();
        providers::load(&env, &sessions, previous.as_ref(), now)
    });
}

/// `queue_providers` with the loader given; tests pass a slow fake.
fn queue_providers_with(
    app: &mut App,
    jobs: &mut Jobs,
    now: f64,
    sessions: Vec<providers::SessionProbe>,
    loader: impl FnOnce(
        Vec<providers::SessionProbe>,
        Option<providers::ProvidersSnapshot>,
        f64,
    ) -> providers::ProvidersSnapshot
    + Send
    + 'static,
) {
    let previous = app.providers.clone();
    app.providers_loading = true;
    app.providers_requested_at = Some(now);
    app.providers_forced = false;
    jobs.spawn(app, JobKind::LoadProviders, move || {
        JobOutcome::Providers(Box::new(loader(sessions, previous, now)))
    });
}

/// True when AGK runs over SSH: nothing is opened on the remote Mac.
fn under_ssh() -> bool {
    ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"]
        .iter()
        .any(|name| env::var_os(name).is_some())
}

/// `/usr/bin/open <url>`: the default browser shows the thread. The error
/// never repeats the link.
fn system_open(url: &str) -> Result<()> {
    let status = Command::new("/usr/bin/open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|_| anyhow::anyhow!("/usr/bin/open could not start"))?;
    if !status.success() {
        anyhow::bail!("/usr/bin/open failed ({status})");
    }
    Ok(())
}

/// Opens a T3 thread in T3 (STEP4-SPEC §6.3). The link (T3S_URL, the
/// environment id and the thread id) is built here, inside the job, and is
/// never returned, stored in the snapshot cache or shown: the status line
/// only says what happened. Over SSH nothing is spawned.
fn open_t3_thread(
    paths: &data::RegistryPaths,
    thread_id: &str,
    ssh: bool,
    opener: &dyn Fn(&str) -> Result<()>,
) -> Result<String> {
    if ssh {
        return Ok("T3 threads open on the Mac that runs T3; nothing opened over SSH".into());
    }
    let url = data::sources::t3_open_url(&paths.t3_env_file, &paths.t3_environment_id, thread_id);
    opener(&url)?;
    Ok("Opened in T3".into())
}

/// Turns an action into its job: status, pending word and placeholder now,
/// the subprocess later. Returns `None` when the action is refused.
fn action_job(app: &mut App, jobs: &mut Jobs, action: Action) -> Option<JobKind> {
    // A busy row is refused before any mark, placeholder or preference
    // change (§1.1): nothing is queued and nothing on the row changes.
    if let Some(name) = action_session(&action)
        && jobs.busy(name)
    {
        app.status = Some(format!(
            "{name} is still {}",
            app.busy_word(name).unwrap_or("busy")
        ));
        return None;
    }
    let kind = match action {
        Action::CreateSession {
            kind,
            name,
            folder,
            project,
            prompt,
        } => {
            app.preferences.last_agent = Some(kind.pref_key().to_owned());
            jobs.save(app);
            app.add_launch_placeholder(kind, &name, &folder, project.as_deref());
            app.status = Some(format!("Creating {name}…"));
            JobKind::Create {
                kind,
                name,
                folder,
                project,
                prompt,
                delegated: false,
            }
        }
        Action::OpenAgent { id, session } => {
            app.mark_pending(&session, "starting");
            app.status = Some(format!("Opening {session}…"));
            JobKind::OpenAgent { id, session }
        }
        Action::OpenExternal { name, thread_id } => {
            app.status = Some(format!("Opening {name} in T3…"));
            JobKind::OpenExternal { name, thread_id }
        }
        Action::ProviderSession { command } => provider_session_job(app, &command)?,
        Action::ProviderRun { command } => {
            if jobs.any(|kind| matches!(kind, JobKind::ProviderCommand { .. })) {
                app.status = Some("A provider command is still running".into());
                return None;
            }
            JobKind::ProviderCommand { command }
        }
        Action::ResumeConversation { target } => {
            app.mark_pending(&target.name, "starting");
            app.status = Some(format!("Resuming {}…", target.name));
            JobKind::Resume { target }
        }
        Action::RestoreSession { target } => {
            app.mark_pending(&target.name, "starting");
            app.status = Some(format!("Restoring {}…", target.name));
            JobKind::Restore { target }
        }
        Action::RenameSession { target, name } => {
            app.status = Some(format!("Renaming {}…", target.name));
            JobKind::Rename { target, name }
        }
        Action::SetTitle { target, title } => {
            app.status = Some(format!("Titling {}…", target.name));
            JobKind::Title { target, title }
        }
        Action::CloseSession { target } => {
            if app.current_rmux_session.as_deref() == Some(target.rmux_session.as_str()) {
                app.status =
                    Some("AGK cannot close the RMUX session that is running this interface".into());
                return None;
            }
            app.mark_pending(&target.name, "closing");
            app.status = Some(format!("Closing {}…", target.name));
            JobKind::Close { target }
        }
        _ => return None,
    };
    Some(kind)
}

fn reload_agk(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    disable_raw_mode().context("leave raw mode before AGK reload")?;
    leave_screen(terminal.backend_mut()).context("restore terminal before AGK reload")?;
    let executable = env::current_exe().context("resolve the running AGK executable")?;
    let error = Command::new(&executable).exec();
    Err(error).with_context(|| format!("reload AGK from {}", executable.display()))
}

fn install_provider(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    provider: &str,
) -> Result<bool> {
    disable_raw_mode().context("leave raw mode for provider setup")?;
    leave_screen(terminal.backend_mut()).context("leave AGK screen for provider setup")?;

    let installer = env::var_os("AGK_TERMINAL_BIN").unwrap_or_else(|| "agk-terminal".into());
    let result = Command::new(installer)
        .args(["provider", "install", provider])
        .status()
        .context("run AGK-TUI provider installer");

    enable_raw_mode().context("restore raw mode after provider setup")?;
    enter_screen(terminal.backend_mut()).context("restore AGK screen after provider setup")?;
    terminal.clear().context("clear restored AGK screen")?;
    result.map(|status| status.success())
}

fn footer_context_of(app: &App) -> FooterContext {
    let usage = footer_model_usage(app);
    FooterContext {
        tokens: usage.map(data::ModelUsageRecord::io_tokens),
        model: usage.map(|usage| usage.model.clone()),
        runtimes: app.snapshot.runtimes.len(),
        directory: footer_directory(app),
    }
}

/// What to send the footer worker, if anything: the context while Settings
/// is open, `None` (pause) once it closes.
fn footer_request(app: &App, previous: Option<&FooterContext>) -> Option<Option<FooterContext>> {
    if app.settings_open() {
        let context = footer_context_of(app);
        (previous != Some(&context)).then_some(Some(context))
    } else {
        previous.is_some().then_some(None)
    }
}

/// The whole minute of a unix time; the session ages change only when it
/// does.
fn age_minute(now: f64) -> u64 {
    (now.max(0.0) / 60.0) as u64
}

/// Draw only when something on screen changed, while a grid capture for
/// copy is pending, or while the pointer is selecting.
fn needs_draw(dirty: bool, grid_capture_pending: bool, selecting: bool) -> bool {
    dirty || grid_capture_pending || selecting
}

fn frame_layout_of(app: &App, size: ratatui::layout::Size) -> layout::FrameLayout {
    app.frame_layout(size)
}

fn footer_model_usage(app: &App) -> Option<&data::ModelUsageRecord> {
    let session = app.selected_session_name()?;
    app.snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.name == session)
        .and_then(|runtime| runtime.model_usage.first())
}

fn footer_directory(app: &App) -> Option<PathBuf> {
    if app.view == View::Projects {
        return app
            .current_object()
            .filter(|object| object.kind.eq_ignore_ascii_case("project"))
            .and_then(|object| object.path.as_deref())
            .map(PathBuf::from);
    }

    let session = app.selected_session_name()?;
    app.snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.name == session)
        .map(|runtime| PathBuf::from(&runtime.cwd))
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
enum PreviewState {
    Live,
    History,
    /// Plain `capture-pane` text used when the SDK grid cannot be read.
    Captured,
    CurrentSession,
    #[default]
    Unavailable,
}

#[derive(Default)]
struct PreviewCache {
    session: Option<String>,
    handle: Option<Pane>,
    target: Option<String>,
    pane: Option<PaneState>,
    history: Option<Vec<String>>,
    captured: Option<Vec<String>>,
    size: Option<(u16, u16)>,
    /// Creation time of the RMUX session the handle was resolved for.
    created: Option<f64>,
    /// `%N` id of the pane the handle was resolved for.
    pane_id: Option<String>,
    /// Last time the CLI pane id was read. A recreated session changes id
    /// without the TUI restarting, so this cannot be cached for the process
    /// lifetime.
    checked_at: Option<Instant>,
    /// Last SDK resolve attempt, including a miss. Failures back off instead
    /// of pinning the preview to offline.
    resolve_attempted_at: Option<Instant>,
    /// Consecutive SDK misses while the CLI has confirmed this pane is live.
    failures: u32,
    /// Shared across session changes: reconnecting replaces the one RMUX
    /// client, so the cooldown must not reset when the selection changes.
    reconnected_at: Option<Instant>,
    /// Last targeted `list-panes` result for this pane generation.
    /// `None` means this generation has not been checked; that is not "dead".
    cli_live: Option<bool>,
    resize_attempted_at: Option<Instant>,
    /// SDK and capture failures stay separate so a repeated capture error
    /// cannot be appended onto a message that already includes it.
    sdk_error: Option<String>,
    capture_error: Option<String>,
    /// Composed notice, logged once per distinct text.
    error: Option<String>,
    state: PreviewState,
    /// Revision and crop height of the grid held in `pane`. An unchanged
    /// revision means an unchanged screen: no rebuild and no redraw.
    revision: Option<(u64, u16)>,
    /// The session's own size from its last live snapshot, before the
    /// crop: the pane header says when it differs from the pane.
    source_size: Option<(u16, u16)>,
    /// The heal (back to automatic sizing) ran for this generation.
    healed: bool,
}

impl PreviewCache {
    /// Cheap identity of what the preview would draw now.
    fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.state.hash(&mut hasher);
        self.session.hash(&mut hasher);
        self.revision.hash(&mut hasher);
        self.pane.is_some().hash(&mut hasher);
        self.captured.hash(&mut hasher);
        self.history.as_ref().map(Vec::len).hash(&mut hasher);
        self.error.hash(&mut hasher);
        self.source_size.hash(&mut hasher);
        hasher.finish()
    }

    /// The session's size, only while a live grid is shown.
    fn source(&self) -> Option<(u16, u16)> {
        self.source_size
            .filter(|_| self.state == PreviewState::Live && self.pane.is_some())
    }

    fn clear(&mut self) {
        self.revision = None;
        self.session = None;
        self.handle = None;
        self.target = None;
        self.pane = None;
        self.history = None;
        self.captured = None;
        self.size = None;
        self.created = None;
        self.pane_id = None;
        self.checked_at = None;
        self.resolve_attempted_at = None;
        self.failures = 0;
        self.cli_live = None;
        self.resize_attempted_at = None;
        self.sdk_error = None;
        self.capture_error = None;
        self.error = None;
        self.state = PreviewState::Unavailable;
        self.source_size = None;
        self.healed = false;
    }

    /// A session restarted under the same name is a new pane: forget the
    /// old handle instead of typing into a process that no longer exists.
    fn follow_session(&mut self, created: Option<f64>) {
        if created.is_some() && self.created != created {
            if self.created.is_some() {
                self.invalidate_generation();
            }
            self.created = created;
        }
    }

    /// Bind the cache to the pane id `rmux list-panes` just reported.
    ///
    /// The first id replaces a handle that was opened before any id was
    /// known (the session appeared, or replaced another process, after the
    /// TUI connected). A later id is a new process under the same name.
    fn bind_pane_id(&mut self, pane_id: &str) {
        let decision = bind_decision(self.pane_id.as_deref(), pane_id, self.handle.is_some());
        self.pane_id = Some(decision.pane_id);
        if decision.drop_handle {
            self.invalidate_generation();
        }
    }

    fn identity_check_due(&self, now: Instant) -> bool {
        let interval = identity_interval(self.handle.is_some());
        self.checked_at
            .is_none_or(|at| now.duration_since(at) >= interval)
    }

    fn resolve_due(&self, now: Instant) -> bool {
        self.handle.is_none()
            && self
                .resolve_attempted_at
                .is_none_or(|at| now.duration_since(at) >= RESOLVE_BACKOFF)
    }

    fn should_reconnect(&self, now: Instant) -> bool {
        self.failures >= PREVIEW_RECONNECT_AFTER
            && self
                .reconnected_at
                .is_none_or(|at| now.duration_since(at) >= PREVIEW_RECONNECT_BACKOFF)
    }

    fn set_sdk_error(&mut self, session: &str, error: impl Into<String>) {
        self.sdk_error = Some(error.into());
        self.publish_preview_error(session);
    }

    fn set_capture_error(&mut self, session: &str, error: impl Into<String>) {
        self.capture_error = Some(error.into());
        self.publish_preview_error(session);
    }

    fn publish_preview_error(&mut self, session: &str) {
        let Some(composed) =
            compose_preview_error(self.sdk_error.as_deref(), self.capture_error.as_deref())
        else {
            return;
        };
        if self.error.as_deref() == Some(composed.as_str()) {
            return;
        }
        log_event(&format!("preview {session}: {composed}"));
        self.error = Some(composed);
    }

    /// A reconnect is only useful when the CLI has already shown the pane is
    /// alive. A registry row with no listing must not churn the shared client.
    fn count_confirmed_failure(&mut self) {
        if self.cli_live == Some(true) {
            self.failures = self.failures.saturating_add(1);
        }
    }

    fn select(&mut self, session: &str) {
        if self.session.as_deref() != Some(session) {
            self.clear();
            self.session = Some(session.to_owned());
        }
    }

    fn invalidate_layout(&mut self) {
        // Keep the last correct frame visible while the resized snapshot is
        // fetched. Dropping the whole cache here produces a visible offline
        // flash every time focus or fullscreen changes.
        self.size = None;
        self.resize_attempted_at = None;
    }

    fn view(&self) -> SessionPreview<'_> {
        match self.state {
            PreviewState::Live => self
                .pane
                .as_ref()
                .map(SessionPreview::Live)
                .unwrap_or(SessionPreview::Unavailable(self.error.as_deref())),
            PreviewState::History => self
                .history
                .as_deref()
                .map(SessionPreview::History)
                .unwrap_or(SessionPreview::Unavailable(self.error.as_deref())),
            PreviewState::Captured => self
                .captured
                .as_deref()
                .map(SessionPreview::Captured)
                .unwrap_or(SessionPreview::Unavailable(self.error.as_deref())),
            PreviewState::CurrentSession => SessionPreview::CurrentSession,
            PreviewState::Unavailable => SessionPreview::Unavailable(self.error.as_deref()),
        }
    }

    fn invalidate_handle(&mut self) {
        self.handle = None;
        self.target = None;
        self.resolve_attempted_at = None;
    }

    /// Drop the handle and the remembered window size. The next pane is a
    /// different process and still has the detached 80x24 window until AGK
    /// resizes it.
    fn invalidate_generation(&mut self) {
        self.invalidate_handle();
        self.size = None;
        self.resize_attempted_at = None;
        // Paused scrollback and the previous capture belong to the process
        // that just went away. The next refresh reads the replacement pane.
        self.history = None;
        self.captured = None;
        self.cli_live = None;
        self.healed = false;
    }
}

fn preview_is_visible(app: &App) -> bool {
    app.view == View::Sessions
        && (app.mode == Mode::Terminal
            || (app.preview_width > 1
                && app.preview_height > 1
                && (app.focus == Focus::Detail || app.preferences.split_preview)))
}

async fn cached_primary_pane(
    rmux: &Rmux,
    session_name: &str,
    cache: &mut PreviewCache,
) -> Option<Pane> {
    cache.select(session_name);
    if let Some(pane) = cache.handle.clone() {
        return Some(pane);
    }
    // A missing pane is retried on the preview cadence. Resolving again on
    // every keystroke would sit on the SDK timeout and freeze input.
    if !cache.resolve_due(Instant::now()) {
        return None;
    }
    cache.resolve_attempted_at = Some(Instant::now());
    let listed = list_primary_pane(session_name).ok();
    if let Some(listed) = listed.as_ref() {
        cache.bind_pane_id(&listed.pane_id);
    }
    let pane = resolve_primary_pane(rmux, session_name, listed.as_ref())
        .await
        .ok()?;
    store_resolved_pane(cache, pane.clone(), session_name, listed.as_ref()).await;
    Some(pane)
}

async fn refresh_preview(
    rmux: &mut Rmux,
    app: &App,
    cache: &mut PreviewCache,
    sizes: &lease::SizeWorker,
) {
    let Some(runtime) = app.current_session() else {
        cache.clear();
        return;
    };
    let session_name = runtime.rmux_session.clone();
    cache.select(&session_name);
    let facts = app.pane_facts.get(&session_name);
    cache.follow_session(
        facts
            .map(|facts| facts.created)
            .filter(|created| *created > 0.0),
    );
    if app.selected_is_current_rmux_session() {
        cache.invalidate_handle();
        cache.pane = None;
        cache.history = None;
        cache.captured = None;
        cache.error = None;
        cache.state = PreviewState::CurrentSession;
        return;
    }
    // A row read from another app's store (a T3 thread, a Hermes chat or
    // CLI session, a Pi session) has no RMUX session: no RMUX call is made
    // and the pane shows its placeholder line (STEP4-SPEC §6.5).
    if preview_is_external(runtime) {
        cache.invalidate_handle();
        cache.pane = None;
        cache.history = None;
        cache.captured = None;
        cache.error = None;
        cache.capture_error = None;
        cache.state = PreviewState::Unavailable;
        return;
    }

    let now = Instant::now();
    let mut listed = None;
    let mut list_error = None;
    // While a pane handle is held and the background facts (refreshed every
    // registry cycle, including the session's creation time) say the session
    // is alive, `follow_session` already catches a recreate; the blocking CLI
    // listing is then only needed when the handle is missing.
    let facts_confirm_live = cache.handle.is_some()
        && facts.is_some_and(|facts| {
            !facts.dead
                && !facts.pane_id.is_empty()
                && cache.pane_id.as_deref() == Some(facts.pane_id.as_str())
        });
    if !facts_confirm_live && cache.identity_check_due(now) {
        cache.checked_at = Some(now);
        match list_primary_pane(&session_name) {
            Ok(pane) => {
                cache.bind_pane_id(&pane.pane_id);
                if let Some(created) = pane.created {
                    cache.follow_session(Some(created));
                }
                // After bind/follow, which drop the previous generation.
                cache.cli_live = Some(!pane.dead);
                listed = Some(pane);
            }
            Err(error) => list_error = Some(error),
        }
    }

    let facts_alive = facts.is_some_and(|facts| !facts.dead);
    // A skipped check is not a dead pane. Keep the last confirmation for this
    // generation until the next listing, or until the selection changes.
    let cli_alive = cache.cli_live == Some(true);
    // The registry's live bit comes from the SDK session list and can lag a
    // session created after this process connected. The CLI listing is the
    // same source `rmux list-panes` shows, so a live pane there is previewable
    // even when the cached registry row still says offline.
    if preview_blocked(runtime.live, cli_alive, facts_alive) {
        cache.invalidate_handle();
        cache.pane = None;
        cache.history = None;
        cache.captured = None;
        let detail =
            list_error.unwrap_or_else(|| "session is not in the live RMUX list".to_owned());
        cache.capture_error = None;
        cache.set_sdk_error(&session_name, detail);
        cache.state = PreviewState::Unavailable;
        return;
    }

    let width = app.preview_width;
    let height = app.preview_height;
    // Only the session whose pane owns the keys is resized. Under the list
    // focus (Tab while typing) and in a preview beside the list the pane is
    // drawn cropped instead, with the crop marker: resizing on mere
    // selection made two AGK windows of different sizes fight over the same
    // session, and every resize forces the provider (Claude, Codex) to
    // reflow its whole screen (STEP4-SPEC §3.2).
    if follows_pane_size(app, &session_name)
        && jobs::should_resize(app)
        && width > 1
        && height > 1
        && cache.size != Some((width, height))
    {
        // A pane cannot grow beyond its window. The SDK's pane.resize() is
        // therefore a no-op for the usual one-pane AGK sessions; resize the
        // owning rmux window so the agent receives SIGWINCH. Target the
        // session name: a cached pane id belongs to the previous process
        // after a same-name recreate, and a never-attached window is 80x24
        // until this runs. The worker thread runs it with the lease write
        // in one invocation; the size is remembered when it lands, and a
        // new attempt waits out the backoff.
        let retry_due = cache
            .resize_attempted_at
            .is_none_or(|at| now.duration_since(at) >= RESOLVE_BACKOFF);
        if retry_due {
            cache.resize_attempted_at = Some(now);
            sizes.send(lease::SizeJob::Resize {
                session: session_name.clone(),
                width,
                height,
            });
        }
    } else if let Some(listed) = listed.as_ref()
        && !follows_pane_size(app, &session_name)
        && lease::heal_needed(
            identity::ProviderFamily::of_runtime(runtime).pane_kind(),
            listed.window,
            listed.lease,
            runtime.managed,
            jobs::should_resize(app),
            cache.healed,
            lease::pid_alive,
        )
    {
        // A managed agent left under the floor by a client that is gone:
        // back to its own size and automatic sizing, once per generation.
        cache.healed = true;
        sizes.send(lease::SizeJob::Heal {
            session: session_name.clone(),
        });
    }
    if app.preview_scroll > 0 {
        if cache.history.is_none() {
            cache.history = capture_history(&session_name);
        }
        if cache.history.is_some() {
            cache.pane = None;
            cache.state = PreviewState::History;
            return;
        }
    }
    cache.history = None;

    if cache.resolve_due(now) {
        cache.resolve_attempted_at = Some(now);
        if listed.is_none() && list_error.is_none() {
            match list_primary_pane(&session_name) {
                Ok(pane) => {
                    cache.bind_pane_id(&pane.pane_id);
                    cache.cli_live = Some(!pane.dead);
                    listed = Some(pane);
                }
                Err(error) => list_error = Some(error),
            }
        }
        // A CLI miss still tries the SDK inventory. The id path is preferred
        // when list-panes succeeded, because find_panes drops panes whose
        // info snapshot does not include them.
        match resolve_primary_pane(rmux, &session_name, listed.as_ref()).await {
            Ok(pane) => {
                store_resolved_pane(cache, pane, &session_name, listed.as_ref()).await;
            }
            Err(error) => {
                let detail = match list_error {
                    Some(list_error) if !list_error.is_empty() => {
                        format!("{list_error}; {error}")
                    }
                    _ => error,
                };
                cache.set_sdk_error(&session_name, detail);
                cache.count_confirmed_failure();
            }
        }
    }

    if let Some(pane) = cache.handle.clone() {
        match pane.snapshot().await {
            Ok(snapshot) if snapshot_is_live(&snapshot) => {
                let revision = (snapshot.revision, height);
                cache.source_size = Some((snapshot.cols, snapshot.rows));
                if cache.pane.is_none() || cache.revision != Some(revision) {
                    cache.pane = Some(PaneState::from_snapshot(crop_snapshot_to_height(
                        snapshot, height,
                    )));
                    cache.revision = Some(revision);
                }
                cache.captured = None;
                cache.sdk_error = None;
                cache.capture_error = None;
                cache.error = None;
                cache.failures = 0;
                cache.state = PreviewState::Live;
                return;
            }
            Ok(snapshot) => {
                // The connection can see the pane. A revision-0 grid is a stale
                // slot, not a dead daemon, so drop the handle and try again
                // after the backoff instead of reconnecting.
                cache.invalidate_handle();
                cache.resolve_attempted_at = Some(now);
                cache.set_sdk_error(
                    &session_name,
                    format!(
                        "pane snapshot was unresolved (revision {})",
                        snapshot.revision
                    ),
                );
            }
            Err(error) => {
                cache.invalidate_handle();
                cache.resolve_attempted_at = Some(now);
                cache.set_sdk_error(&session_name, format!("pane snapshot failed: {error}"));
                cache.count_confirmed_failure();
            }
        }
    }

    match capture_visible(&session_name) {
        Ok(lines) => {
            cache.captured = Some(lines);
            cache.capture_error = None;
            cache.pane = None;
            cache.state = PreviewState::Captured;
        }
        Err(error) => {
            cache.set_capture_error(&session_name, error);
            cache.captured = None;
            cache.pane = None;
            cache.state = PreviewState::Unavailable;
        }
    }

    if cache.should_reconnect(now) {
        cache.failures = 0;
        cache.reconnected_at = Some(now);
        match connect_rmux().await {
            Ok(fresh) => {
                *rmux = fresh;
                cache.invalidate_handle();
                log_event(&format!(
                    "preview {session_name}: reconnected to RMUX to see sessions created after startup"
                ));
            }
            Err(error) => {
                log_event(&format!(
                    "preview {session_name}: reconnect failed: {error:#}"
                ));
            }
        }
    }
}

/// True when neither the registry nor a fresh pane listing can see the session.
async fn store_resolved_pane(
    cache: &mut PreviewCache,
    pane: Pane,
    session_name: &str,
    listed: Option<&PrimaryPane>,
) {
    // The id on the handle we just opened, not the id cached for the previous
    // generation. A failed listing must not leave wheel and paste input aimed
    // at a pane that no longer exists.
    let resolved_id = pane.id().await.ok().flatten().map(|id| id.to_string());
    if listed.is_none()
        && let Some(id) = resolved_id.clone()
    {
        cache.pane_id = Some(id);
    }
    cache.target = listed
        .map(|pane| pane.pane_id.clone())
        .or(resolved_id)
        .or_else(|| Some(session_name.to_owned()));
    cache.handle = Some(pane);
}

fn preview_blocked(runtime_live: bool, cli_alive: bool, facts_alive: bool) -> bool {
    !runtime_live && !cli_alive && !facts_alive
}

struct PaneBind {
    pane_id: String,
    drop_handle: bool,
}

/// A new pane id means the named session is a different process. A handle
/// opened before any id was known is dropped on the first id too, so a
/// session created after the TUI connected is not stuck on a stale slot.
fn bind_decision(previous: Option<&str>, next: &str, holding: bool) -> PaneBind {
    if previous == Some(next) {
        PaneBind {
            pane_id: next.to_owned(),
            drop_handle: false,
        }
    } else {
        PaneBind {
            pane_id: next.to_owned(),
            drop_handle: holding,
        }
    }
}

fn compose_preview_error(sdk: Option<&str>, capture: Option<&str>) -> Option<String> {
    let sdk = sdk.filter(|error| !error.is_empty());
    let capture = capture.filter(|error| !error.is_empty());
    match (sdk, capture) {
        (Some(sdk), Some(capture)) if sdk != capture => Some(format!("{sdk}; {capture}")),
        (Some(sdk), _) => Some(sdk.to_owned()),
        (_, Some(capture)) => Some(capture.to_owned()),
        _ => None,
    }
}

fn identity_interval(holding_pane: bool) -> Duration {
    if holding_pane {
        PANE_IDENTITY_INTERVAL
    } else {
        RESOLVE_BACKOFF
    }
}

/// A revision of 0 is the SDK's stale-slot snapshot, not a live pane. Detached
/// sessions that the client resolved by window index used to render that empty
/// grid as if it were the provider.
fn snapshot_is_live(snapshot: &PaneSnapshot) -> bool {
    snapshot.revision != 0
}

fn crop_snapshot_to_height(snapshot: PaneSnapshot, height: u16) -> PaneSnapshot {
    if height == 0 || snapshot.rows <= height || snapshot.cols == 0 {
        return snapshot;
    }
    let first_row = snapshot.rows - height;
    let first_cell = usize::from(first_row) * usize::from(snapshot.cols);
    // A snapshot whose cell count disagrees with its geometry is rendered
    // as-is rather than sliced out of bounds.
    let Some(tail) = snapshot.cells.get(first_cell..) else {
        return snapshot;
    };
    let cells = tail.to_vec();
    let cursor_in_view = snapshot.cursor.row >= first_row;
    let cursor = PaneCursor::new(
        snapshot.cursor.row.saturating_sub(first_row),
        snapshot.cursor.col,
        snapshot.cursor.visible && cursor_in_view,
        snapshot.cursor.style,
    );
    PaneSnapshot {
        cols: snapshot.cols,
        rows: height,
        cells,
        cursor,
        revision: snapshot.revision,
    }
}

fn capture_history(target: &str) -> Option<Vec<String>> {
    capture_pane(target, &["-S", "-500000"]).ok()
}

fn capture_visible(target: &str) -> Result<Vec<String>, String> {
    capture_pane(target, &[])
}

fn capture_pane(target: &str, extra: &[&str]) -> Result<Vec<String>, String> {
    let target = terminal::pane_target(target);
    let mut args = vec!["capture-pane", "-p", "-t", target.as_str()];
    args.extend(extra);
    let output = Command::new("rmux")
        .args(args)
        .output()
        .map_err(|error| format!("rmux capture-pane: {error}"))?;
    if !output.status.success() {
        return Err(command_error(&output));
    }
    let mut lines = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if lines.is_empty() {
        lines.push(String::new());
    }
    Ok(lines)
}

/// One primary pane as reported by `rmux list-panes -F`.
struct PrimaryPane {
    pane_id: String,
    raw_id: u32,
    created: Option<f64>,
    window_index: u32,
    pane_index: u32,
    dead: bool,
    /// The window's size; (0, 0) from a legacy five-field listing.
    window: (u16, u16),
    /// The size lease in `@agk_typing`, when one is written.
    lease: Option<lease::Lease>,
}

const PRIMARY_PANE_FORMAT: &str = "#{pane_id}\t#{session_created}\t#{window_index}\t#{pane_index}\t#{pane_dead}\t#{window_width}\t#{window_height}\t#{@agk_typing}";

fn list_primary_pane(session: &str) -> Result<PrimaryPane, String> {
    let output = Command::new("rmux")
        .args([
            "list-panes",
            "-t",
            &terminal::pane_target(session),
            "-F",
            PRIMARY_PANE_FORMAT,
        ])
        .output()
        .map_err(|error| format!("rmux list-panes: {error}"))?;
    if !output.status.success() {
        return Err(command_error(&output));
    }
    parse_primary_pane(&String::from_utf8_lossy(&output.stdout))
        .ok_or_else(|| format!("rmux list-panes returned no pane for {session}"))
}

fn parse_primary_pane(listing: &str) -> Option<PrimaryPane> {
    let line = listing.lines().find(|line| !line.trim().is_empty())?;
    let fields = line.split('\t').collect::<Vec<_>>();
    if fields.len() < 5 {
        return None;
    }
    let raw_id = fields
        .first()?
        .trim()
        .strip_prefix('%')?
        .parse::<u32>()
        .ok()?;
    let created = fields
        .get(1)?
        .parse::<f64>()
        .ok()
        .filter(|value| *value > 0.0);
    let window_index = fields.get(2)?.parse().ok()?;
    let pane_index = fields.get(3)?.parse().ok()?;
    let dead = fields.get(4)?.trim() == "1";
    let number = |index: usize| {
        fields
            .get(index)
            .and_then(|field| field.trim().parse::<u16>().ok())
            .unwrap_or(0)
    };
    Some(PrimaryPane {
        pane_id: format!("%{raw_id}"),
        raw_id,
        created,
        window_index,
        pane_index,
        dead,
        window: (number(5), number(6)),
        lease: fields.get(7).and_then(|field| lease::Lease::parse(field)),
    })
}

/// Resolve the pane the CLI just named.
///
/// `find_panes` also loads pane info and titles, then drops any pane whose
/// info snapshot does not include it. Detached sessions that have never been
/// attached — and sessions created after the SDK client connected — fall
/// through that path and the preview stays offline even though
/// `rmux list-panes` and `capture-pane` succeed. Addressing the id directly
/// skips that enrichment.
async fn resolve_primary_pane(
    rmux: &Rmux,
    session_name: &str,
    listed: Option<&PrimaryPane>,
) -> Result<Pane, String> {
    if let Some(listed) = listed {
        return rmux
            .get_pane_by_id(session_name, PaneId::new(listed.raw_id))
            .await
            .map_err(|error| {
                format!(
                    "pane {} (window {} pane {}): {error}",
                    listed.pane_id, listed.window_index, listed.pane_index
                )
            });
    }
    primary_pane(rmux, session_name)
        .await
        .ok_or_else(|| "RMUX SDK did not return a pane".to_owned())
}

fn create_session(
    kind: SessionKind,
    name: &str,
    folder: &str,
    project: Option<&str>,
) -> Result<String> {
    let output = Command::new("agk")
        .args(create_session_arguments(kind, name, folder, project))
        .output()
        .context("run `agk new`")?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        anyhow::bail!(if error.is_empty() {
            format!("agk exited with {}", output.status)
        } else {
            error
        });
    }
    let message = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(if message.is_empty() {
        format!("Created {name}")
    } else {
        message
    })
}

/// `agk new {slug} {name} --cwd {folder} [--project {slug}] [--profile …]`.
/// The folder is always passed; `agk new` refuses one that does not exist.
fn create_session_arguments(
    kind: SessionKind,
    name: &str,
    folder: &str,
    project: Option<&str>,
) -> Vec<String> {
    let mut arguments = vec!["new".to_owned(), kind.slug().to_owned(), name.to_owned()];
    if let Some(profile) = kind.hermes_profile() {
        arguments.extend(["--profile".to_owned(), profile.to_owned()]);
    }
    arguments.extend(["--cwd".to_owned(), folder.to_owned()]);
    if let Some(project) = project {
        arguments.extend(["--project".to_owned(), project.to_owned()]);
    }
    arguments
}

/// `agk restore {id}`: unarchive, then restart the same conversation.
fn restore_session(target: &SessionTarget) -> Result<String> {
    let output = Command::new("agk")
        .args(["restore", target.id.as_str()])
        .output()
        .context("run `agk restore`")?;
    if !output.status.success() {
        anyhow::bail!(command_error(&output));
    }
    let message = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(if message.is_empty() {
        format!("Restored {}", target.name)
    } else {
        message
    })
}

fn open_agent(id: &str, session: &str) -> Result<String> {
    let mut command = Command::new("agk");
    command.args(["specialist", "start", id]);
    if !session.is_empty() {
        command.args(["--session", session]);
    }
    let output = command.output().context("run `agk specialist start`")?;
    if !output.status.success() {
        anyhow::bail!(command_error(&output));
    }
    let message = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(if message.is_empty() {
        format!("Opened {id}")
    } else {
        message
    })
}

fn resume_conversation(target: &SessionTarget) -> Result<String> {
    let mut command = Command::new("agk");
    if target.managed {
        command.args(["restart", target.id.as_str()]);
    } else {
        let native = target
            .native_session
            .as_deref()
            .context("synced conversation has no Hermes session id")?;
        command.args([
            "new",
            "hermes",
            target.name.as_str(),
            "--native-session",
            native,
        ]);
        if !target.cwd.is_empty() {
            command.args(["--cwd", target.cwd.as_str()]);
        }
        if let Some(profile) = target.hermes_profile.as_deref() {
            command.args(["--profile", profile]);
        }
    }
    let output = command
        .output()
        .context("resume Hermes conversation through AGK")?;
    if !output.status.success() {
        anyhow::bail!(command_error(&output));
    }
    let message = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(if message.is_empty() {
        format!("Resumed {}", target.name)
    } else {
        message
    })
}

fn resolve_pending_session(
    app: &mut App,
    pending: &PendingSession,
    now: Instant,
) -> PendingResolution {
    let runtime = app
        .snapshot
        .runtimes
        .iter()
        .find(|runtime| runtime.name == pending.name);
    let registered = runtime.is_some();
    let ready = runtime.is_some_and(|runtime| !pending.enter_terminal || runtime.live);
    if ready && app.select_session_by_name(&pending.name) {
        return PendingResolution::Ready {
            name: pending.name.clone(),
            enter_terminal: pending.enter_terminal,
        };
    }
    if now.duration_since(pending.started_at) >= SESSION_START_TIMEOUT {
        if registered {
            app.select_session_by_name(&pending.name);
        }
        return PendingResolution::TimedOut {
            name: pending.name.clone(),
            registered,
        };
    }
    PendingResolution::Waiting
}

fn rename_session(target: &SessionTarget, name: &str) -> Result<String> {
    let mut command = if target.managed {
        let mut command = Command::new("agk");
        command.args(["rename", &target.name, name]);
        command
    } else {
        let mut command = Command::new("rmux");
        // "=name" is exact; a bare name is a prefix match in RMUX.
        command.args([
            "rename-session",
            "-t",
            &format!("={}", target.rmux_session),
            name,
        ]);
        command
    };
    let output = command.output().context("rename selected session")?;
    if !output.status.success() {
        anyhow::bail!(command_error(&output));
    }
    Ok(format!("Renamed {} to {name}", target.name))
}

fn set_session_title(target: &SessionTarget, title: &str) -> Result<String> {
    let mut command = Command::new("agk");
    command.args(["title", &target.name]);
    if title.is_empty() {
        command.arg("--clear");
    } else {
        command.args(["--", title]);
    }
    let output = command.output().context("set session title")?;
    if !output.status.success() {
        anyhow::bail!(command_error(&output));
    }
    Ok(if title.is_empty() {
        format!("Cleared the title of {}", target.name)
    } else {
        format!("Titled {} · {title}", target.name)
    })
}

/// A model call takes seconds, so it runs detached and the next refresh shows
/// the result instead of freezing the interface.
fn spawn_auto_title(target: &SessionTarget) -> Result<()> {
    let mut child = Command::new("agk")
        .args(["autotitle", &target.name])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("start agk autotitle")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn close_session(target: &SessionTarget) -> Result<String> {
    if !target.managed && !rmux_session_exists(&target.rmux_session) {
        return Ok(format!("{} was already closed", target.name));
    }
    let mut command = if target.managed {
        let mut command = Command::new("agk");
        command.args(["close", "--yes", &target.name]);
        command
    } else {
        let mut command = Command::new("rmux");
        // "=name" is exact: a session that already ended must not take a
        // live one whose name starts the same way with it.
        command.args(["kill-session", "-t", &format!("={}", target.rmux_session)]);
        command
    };
    let output = command.output().context("close selected session")?;
    if !output.status.success() {
        anyhow::bail!(command_error(&output));
    }
    if rmux_session_exists(&target.rmux_session) {
        anyhow::bail!("RMUX session {} is still running", target.rmux_session);
    }
    Ok(format!("Closed {}", target.name))
}

fn rmux_session_exists(name: &str) -> bool {
    Command::new("rmux")
        .args(["has-session", "-t", &format!("={name}")])
        .output()
        .is_ok_and(|output| output.status.success())
}

fn command_error(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("command exited with {}", output.status)
    }
}

/// Returns true when input could not be delivered. A fresh CLI pane identity
/// can accept input while the SDK preview is reconnecting. Never retry an
/// SDK write: a timeout does not prove that the provider missed the input.
async fn send_terminal_event(
    rmux: &Rmux,
    app: &App,
    cache: &mut PreviewCache,
    event: Event,
) -> bool {
    let Some(runtime) = app.current_session() else {
        return false;
    };
    let deliverable =
        matches!(event, Event::Paste(_)) || matches!(event, Event::Key(key) if accepts_key(&key));
    let Some(pane) = cached_primary_pane(rmux, &runtime.rmux_session, cache).await else {
        return deliverable && !send_terminal_event_cli(app, event);
    };
    let result = match event {
        Event::Paste(text) => {
            // RMUX's paste path honors the pane's own bracketed-paste mode.
            // The manual path remains for an empty paste (how agent CLIs
            // learn that the clipboard holds an image) and as a fallback.
            let target = cache
                .target
                .clone()
                .unwrap_or_else(|| runtime.rmux_session.clone());
            if terminal::paste_into_pane(&target, &text) {
                Ok(())
            } else {
                paste::send(&pane, &text).await
            }
        }
        Event::Key(key) if accepts_key(&key) => {
            if key.code == KeyCode::Enter
                && key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
            {
                if current_pane_facts(app).is_some_and(data::PaneFacts::runs_shell) {
                    // A shell continues the command line after a backslash.
                    match pane.send_text("\\").await {
                        Ok(_) => pane.send_key("Enter").await.map(|_| ()),
                        Err(error) => Err(error),
                    }
                } else {
                    // Ctrl-J is the one "new line without sending" key that
                    // Hermes, Claude Code, Codex and OpenCode all accept.
                    pane.send_key("C-j").await.map(|_| ())
                }
            } else if let KeyCode::Char(character) = key.code
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                pane.send_text(character.to_string()).await.map(|_| ())
            } else if let Some(token) = rmux_key_token(key) {
                pane.send_key(token).await.map(|_| ())
            } else {
                return false;
            }
        }
        Event::Mouse(_) => return false,
        _ => return false,
    };
    if result.is_err() {
        cache.invalidate_handle();
        return true;
    }
    false
}

fn send_cli_keys(target: &str, literal: bool, keys: &[&str]) -> bool {
    let mut command = Command::new("rmux");
    command.args(["send-keys", "-t", &terminal::pane_target(target)]);
    if literal {
        command.arg("-l");
    }
    command.arg("--").args(keys);
    command.output().is_ok_and(|output| output.status.success())
}

fn live_input_target(session: &str) -> Option<String> {
    let pane = list_primary_pane(session).ok()?;
    (!pane.dead).then_some(pane.pane_id)
}

fn send_terminal_event_cli(app: &App, event: Event) -> bool {
    let Some(target) = app
        .current_session()
        .and_then(|runtime| live_input_target(&runtime.rmux_session))
    else {
        return false;
    };
    match event {
        Event::Paste(text) if text.is_empty() => {
            send_cli_keys(&target, true, &["\u{1b}[200~\u{1b}[201~"])
        }
        Event::Paste(text) => terminal::paste_into_pane(&target, &text),
        Event::Key(key) if accepts_key(&key) => {
            if key.code == KeyCode::Enter
                && key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
            {
                if current_pane_facts(app).is_some_and(data::PaneFacts::runs_shell) {
                    send_cli_keys(&target, true, &["\\"])
                        && send_cli_keys(&target, false, &["Enter"])
                } else {
                    send_cli_keys(&target, false, &["C-j"])
                }
            } else if let Some(character) = typed_character(&Event::Key(key)) {
                send_cli_keys(&target, true, &[&character.to_string()])
            } else {
                rmux_key_token(key).is_some_and(|token| send_cli_keys(&target, false, &[&token]))
            }
        }
        _ => true,
    }
}

/// A plain printable key that the provider receives as text.
fn typed_character(event: &Event) -> Option<char> {
    match event {
        Event::Key(key)
            if accepts_key(key)
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            match key.code {
                KeyCode::Char(character) => Some(character),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Sends the characters typed since the last special key as one RPC, in
/// order, then empties the buffer. One keystroke used to cost one round trip.
async fn send_typed(
    rmux: &Rmux,
    app: &mut App,
    cache: &mut PreviewCache,
    typed: &mut String,
    read_at: Instant,
) {
    let text = std::mem::take(typed);
    let Some(runtime) = app.current_session() else {
        return;
    };
    let session = runtime.rmux_session.clone();
    let keys = text.chars().count() as u64;
    let Some(pane) = cached_primary_pane(rmux, &session, cache).await else {
        let delivered = live_input_target(&session)
            .is_some_and(|target| send_cli_keys(&target, true, &[&text]));
        record_send(app, &session, delivered, keys, read_at);
        return;
    };
    let delivered = pane.send_text(text).await.is_ok();
    if !delivered {
        cache.invalidate_handle();
    }
    record_send(app, &session, delivered, keys, read_at);
}

/// The snapshot save when AGK quits: bounded to 200 ms on the blocking
/// pool, skipped if it does not finish (§8.2).
async fn save_snapshot_at_quit(app: &App, environment: &str, jobs: &Jobs) {
    if !app.data.is_fresh() {
        return;
    }
    let cached = snapshot_to_save(app, environment, unix_now());
    let writer = jobs.snapshot_writer();
    let _ = tokio::time::timeout(
        Duration::from_millis(200),
        tokio::task::spawn_blocking(move || writer(&cached)),
    )
    .await;
}

async fn primary_pane(rmux: &Rmux, session_name: &str) -> Option<Pane> {
    rmux.find_panes()
        .session(session_name)
        .all()
        .await
        .ok()?
        .into_iter()
        .next()
        .map(|discovered| discovered.pane)
}

fn rmux_key_token(key: KeyEvent) -> Option<String> {
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    if matches!(key.code, KeyCode::Backspace) && (shift || alt || control) {
        return Some("C-w".into());
    }
    if matches!(key.code, KeyCode::Delete) && (shift || alt) {
        return Some("M-d".into());
    }
    if matches!(key.code, KeyCode::Left) && (alt || control) {
        return Some("M-b".into());
    }
    if matches!(key.code, KeyCode::Right) && (alt || control) {
        return Some("M-f".into());
    }
    let base = match key.code {
        // rmux's canonical token is `BSpace`; unknown names are sent as
        // literal text, which is why AGK previously typed "Backspace" into
        // the selected agent instead of deleting a character.
        KeyCode::Backspace => "BSpace".into(),
        KeyCode::Enter => "Enter".into(),
        KeyCode::Left => "Left".into(),
        KeyCode::Right => "Right".into(),
        KeyCode::Up => "Up".into(),
        KeyCode::Down => "Down".into(),
        KeyCode::Home => "Home".into(),
        KeyCode::End => "End".into(),
        KeyCode::PageUp => "PageUp".into(),
        KeyCode::PageDown => "PageDown".into(),
        KeyCode::Tab => "Tab".into(),
        KeyCode::BackTab => "BTab".into(),
        KeyCode::Delete => "Delete".into(),
        KeyCode::Insert => "IC".into(),
        KeyCode::F(number) => format!("F{number}"),
        // With the kitty keyboard protocol Ctrl-Space arrives as a real
        // space plus a modifier instead of NUL.
        KeyCode::Char(' ') if control => return Some("C-Space".into()),
        KeyCode::Char(character) => character.to_string(),
        KeyCode::Null => "C-Space".into(),
        KeyCode::Esc => "Escape".into(),
        _ => return None,
    };
    if matches!(key.code, KeyCode::Null) {
        return Some(base);
    }
    let mut prefixes = Vec::new();
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        prefixes.push("C");
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        prefixes.push("M");
    }
    if key.modifiers.contains(KeyModifiers::SHIFT)
        && !matches!(key.code, KeyCode::Char(_) | KeyCode::BackTab)
    {
        prefixes.push("S");
    }
    if prefixes.is_empty() {
        Some(base)
    } else {
        Some(format!("{}-{base}", prefixes.join("-")))
    }
}

fn current_rmux_session() -> Option<String> {
    let own_tty = own_tty();
    resolve_current_rmux_session_with(
        |name| std::env::var(name).ok(),
        |pane| {
            let output = Command::new("rmux")
                .args([
                    "display-message",
                    "-p",
                    "-t",
                    pane,
                    "#{pane_tty}\t#{session_name}",
                ])
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        },
        own_tty.as_deref(),
    )
}

/// The terminal device AGK draws on (`/dev/ttys003`), if it has one.
fn own_tty() -> Option<String> {
    // SAFETY: ttyname returns a pointer to a static buffer or null; it is copied at once.
    unsafe {
        let ptr = libc::ttyname(0);
        if ptr.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned())
    }
}

/// The RMUX session AGK runs inside, so its own row is never mirrored into
/// itself. `display` answers `{pane_tty}\t{session_name}` for `$RMUX_PANE`.
///
/// AGK opened in a `display-popup` (the owner's C-Space) is not inside any
/// pane: the popup has its own terminal, and an inherited `RMUX_PANE`
/// names the pane under the popup. That session must stay enterable, so a
/// pane whose terminal is not AGK's own is not AGK's session.
fn resolve_current_rmux_session_with<E, D>(
    mut env_var: E,
    mut display: D,
    own_tty: Option<&str>,
) -> Option<String>
where
    E: FnMut(&str) -> Option<String>,
    D: FnMut(&str) -> Option<String>,
{
    fn nonempty(value: &str) -> Option<String> {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    }

    if let Some(pane) = env_var("RMUX_PANE").and_then(|pane| nonempty(&pane))
        && let Some(answer) = display(&pane)
    {
        let answer = answer.trim_end_matches(['\n', '\r']);
        let (tty, session) = answer.split_once('\t').unwrap_or(("", answer));
        let tty = tty.trim();
        if own_tty.is_some_and(|own| !tty.is_empty() && own != tty) {
            return None;
        }
        if let Some(session) = nonempty(session) {
            return Some(session);
        }
    }
    env_var("RMUX_SESSION")
        .and_then(|value| nonempty(&value))
        .or_else(|| env_var("TMUX_SESSION").and_then(|value| nonempty(&value)))
}

fn current_pane_facts(app: &App) -> Option<&data::PaneFacts> {
    app.current_session()
        .filter(|runtime| runtime.live)
        .and_then(|runtime| app.pane_facts.get(&runtime.rmux_session))
}

/// True while a full-screen program (not RMUX) owns scrolling in the pane.
fn program_owns_screen(app: &App) -> bool {
    app.program_owns_screen()
}

/// How one wheel notch is delivered to a full-screen program.
#[derive(Clone, Debug, Eq, PartialEq)]
enum WheelInput {
    /// A real mouse report, for programs that asked for the mouse.
    Report(String),
    /// Arrow keys, for pagers and editors that did not.
    Keys(&'static str),
}

const WHEEL_LINES: &str = "3";

/// Translates a wheel event over the mirrored pane of a full-screen program.
fn program_wheel(app: &App, mouse: &MouseEvent) -> Option<WheelInput> {
    let up = match mouse.kind {
        MouseEventKind::ScrollUp => true,
        MouseEventKind::ScrollDown => false,
        _ => return None,
    };
    if app.view != View::Sessions || app.overlay.is_open() || !program_owns_screen(app) {
        return None;
    }
    let rect = app
        .preview_rect
        .filter(|rect| selection::inside(*rect, mouse.column, mouse.row))?;
    let facts = current_pane_facts(app)?;
    let keys = WheelInput::Keys(if up { "Up" } else { "Down" });
    if !facts.mouse {
        return Some(keys);
    }
    let button = if up { 64u16 } else { 65 };
    let column = mouse.column - rect.x + 1;
    let row = mouse.row - rect.y + 1;
    if facts.mouse_sgr {
        return Some(WheelInput::Report(format!(
            "\x1b[<{button};{column};{row}M"
        )));
    }
    // The legacy encoding is one byte per value; stay inside ASCII.
    let byte = |value: u16| u8::try_from(value + 32).ok().filter(u8::is_ascii);
    Some(match (byte(button), byte(column), byte(row)) {
        (Some(button), Some(column), Some(row)) => WheelInput::Report(format!(
            "\x1b[M{}{}{}",
            button as char, column as char, row as char
        )),
        _ => keys,
    })
}

fn send_wheel(target: &str, wheel: &WheelInput) {
    let mut command = Command::new("rmux");
    command.args(["send-keys", "-t", &terminal::pane_target(target)]);
    match wheel {
        WheelInput::Report(report) => command.args(["-l", report.as_str()]),
        WheelInput::Keys(key) => command.args(["-N", WHEEL_LINES, key]),
    };
    let _ = command.output();
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SelectionOutcome {
    /// Not a selection gesture; normal click and scroll handling applies.
    Ignored,
    /// A press inside the pane: it may become a drag, and still focuses.
    Started,
    Consumed,
    Copy(String),
}

/// Select-to-copy inside the mirrored pane: drag for a range, double-click
/// for the word under the pointer.
fn select_with_mouse(
    app: &mut App,
    mouse: &MouseEvent,
    last_click: &mut Option<(u16, u16, Instant)>,
    now: Instant,
) -> SelectionOutcome {
    let rect = app
        .preview_rect
        .filter(|_| app.view == View::Sessions && !app.overlay.is_open());
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            let Some(rect) = rect.filter(|rect| selection::inside(*rect, mouse.column, mouse.row))
            else {
                app.selection = None;
                *last_click = None;
                return SelectionOutcome::Ignored;
            };
            let double = last_click.is_some_and(|(column, row, at)| {
                column == mouse.column
                    && row == mouse.row
                    && now.duration_since(at) <= DOUBLE_CLICK_TIME
            });
            if double
                && let Some(grid) = app.preview_grid.as_ref().filter(|grid| grid.rect == rect)
                && let Some(word) = selection::word_at(grid, mouse.column, mouse.row)
            {
                *last_click = None;
                app.selection = None;
                return SelectionOutcome::Copy(selection::extract(grid, &word));
            }
            *last_click = Some((mouse.column, mouse.row, now));
            app.selection = Some(Selection::at(mouse.column, mouse.row));
            SelectionOutcome::Started
        }
        MouseEventKind::Drag(MouseButton::Left) => match (app.selection.as_mut(), rect) {
            (Some(selection), Some(rect)) => {
                selection.drag_to(mouse.column, mouse.row, rect);
                SelectionOutcome::Consumed
            }
            _ => SelectionOutcome::Ignored,
        },
        MouseEventKind::Up(MouseButton::Left) => match app.selection.take() {
            Some(selection) if selection.moved => {
                let text = app
                    .preview_grid
                    .as_ref()
                    .map(|grid| selection::extract(grid, &selection))
                    .unwrap_or_default();
                if text.is_empty() {
                    SelectionOutcome::Consumed
                } else {
                    SelectionOutcome::Copy(text)
                }
            }
            _ => SelectionOutcome::Ignored,
        },
        _ => SelectionOutcome::Ignored,
    }
}

/// Copies `text` and reports it in the status. Returns false when the copy
/// failed (the status then says why).
fn copy_to_clipboard(app: &mut App, text: &str, verb: &str) -> bool {
    let lines = text.lines().count().max(1);
    let size = if lines > 1 {
        format!("{lines} lines")
    } else {
        format!("{} characters", text.chars().count())
    };
    let copied = terminal::copy(text);
    let ok = copied.is_ok();
    app.status = Some(match copied {
        Ok(terminal::CopyRoute::Native) => format!("{verb} · {size} on your clipboard"),
        // Over SSH only the terminal itself can reach the clipboard, and it
        // does not confirm: say what was done, not what cannot be known.
        Ok(terminal::CopyRoute::Osc52) => {
            format!("{verb} · {size} sent to your terminal's clipboard (OSC 52)")
        }
        Err(error) => format!("Copy failed: {error}"),
    });
    ok
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct MouseOutcome {
    preview_scrolled: bool,
    activate_session: bool,
    /// A key the click stands for: a second click on the selected row is
    /// Enter, so it goes through the same dispatch as the key.
    key: Option<KeyEvent>,
}

fn enter_key() -> KeyEvent {
    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
}

/// Providers: a click on a group label switches group, on a row selects
/// it, a second click on the selected row opens its action sheet (Enter);
/// the wheel moves the selection by 3.
fn providers_mouse(app: &mut App, mouse: MouseEvent, outcome: &mut MouseOutcome) {
    match mouse.kind {
        MouseEventKind::ScrollUp => (0..3).for_each(|_| app.select_previous()),
        MouseEventKind::ScrollDown => (0..3).for_each(|_| app.select_next()),
        _ => {
            let hit = app
                .provider_hits
                .borrow()
                .iter()
                .find(|hit| match hit {
                    model::ProviderHit::Group { row, columns, .. } => {
                        *row == mouse.row && columns.contains(&mouse.column)
                    }
                    model::ProviderHit::Account { row, .. } => *row == mouse.row,
                })
                .cloned();
            match hit {
                Some(model::ProviderHit::Group { group, .. }) => {
                    app.providers_group = group;
                    app.select_index(0);
                }
                Some(model::ProviderHit::Account { index, .. }) if index == app.selected => {
                    outcome.key = Some(enter_key());
                }
                Some(model::ProviderHit::Account { index, .. }) => app.select_index(index),
                None => {}
            }
        }
    }
}

/// Mouse handling in LIST mode. Every target comes from `frame_layout`,
/// `header_hits` and the list offset the renderer wrote back.
fn handle_mouse(
    app: &mut App,
    mouse: MouseEvent,
    terminal_size: ratatui::layout::Size,
) -> MouseOutcome {
    let mut outcome = MouseOutcome::default();
    let click = matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left));
    let wheel = matches!(
        mouse.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    );
    if !click && !wheel {
        return outcome;
    }
    let point = ratatui::layout::Position::new(mouse.column, mouse.row);
    if app.overlay.is_open() {
        overlay_mouse(app, mouse, terminal_size, &mut outcome);
        return outcome;
    }
    let frame = frame_layout_of(app, terminal_size);
    if click && app.view.is_library() && frame.sections.height > 0 && mouse.row == frame.sections.y
    {
        let hit = layout::section_hits(
            frame.sections.width,
            frame.sections.width < 72,
            ui::library_counts(app),
        )
        .into_iter()
        .find(|(range, _)| range.contains(&mouse.column));
        if let Some((_, section)) = hit {
            app.set_view(section);
        }
        return outcome;
    }
    if click
        && let Some(footer) = ui::list_footer(app, frame.list)
        && app.view == View::Sessions
        && footer.contains(point)
    {
        app.set_view(View::Archive);
        return outcome;
    }
    if mouse.row == frame.header.y {
        if click {
            let hit = layout::header_hits(
                terminal_size.width,
                app.view,
                frame.compact,
                app.counts.needs_you,
            )
            .into_iter()
            .find(|(range, _)| range.contains(&mouse.column));
            if let Some((_, top)) = hit {
                app.set_top_view(top);
            } else if frame.compact {
                app.focus = Focus::List;
            }
        }
        return outcome;
    }
    if app.view == View::Providers {
        providers_mouse(app, mouse, &mut outcome);
        return outcome;
    }
    if frame.list.width > 0 && frame.list.contains(point) {
        app.focus = Focus::List;
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                for _ in 0..3 {
                    app.select_previous();
                }
            }
            MouseEventKind::ScrollDown => {
                for _ in 0..3 {
                    app.select_next();
                }
            }
            _ => {
                let rows = ui::list_rows(app, frame.list);
                let (len, current) = (app.visible_len(), app.selected);
                if let Some(index) = layout::row_at(
                    rows,
                    mouse.row,
                    app.list_offset.get(),
                    ui::list_row_height(app),
                )
                .filter(|index| *index < len)
                {
                    if index == current {
                        outcome.key = Some(enter_key());
                    } else {
                        app.select_index(index);
                    }
                }
            }
        }
        return outcome;
    }
    if frame.detail.width > 0 && frame.detail.contains(point) {
        app.focus = Focus::Detail;
        outcome.activate_session = click && app.view == View::Sessions;
        match mouse.kind {
            MouseEventKind::ScrollUp if app.view == View::Sessions => {
                app.scroll_preview_up(3);
                outcome.preview_scrolled = true;
            }
            MouseEventKind::ScrollDown if app.view == View::Sessions => {
                app.scroll_preview_down(3);
                outcome.preview_scrolled = true;
            }
            MouseEventKind::ScrollUp => app.detail_scroll = app.detail_scroll.saturating_sub(3),
            MouseEventKind::ScrollDown => {
                app.detail_scroll = app.detail_scroll.saturating_add(3);
            }
            _ => {}
        }
    }
    outcome
}

/// Mouse over an open overlay (§9): a row selects, a second click acts;
/// a Settings choice is set live; a click outside is the overlay's Esc;
/// the wheel moves the selection or scrolls Settings.
fn overlay_mouse(
    app: &mut App,
    mouse: MouseEvent,
    terminal_size: ratatui::layout::Size,
    outcome: &mut MouseOutcome,
) {
    let area = ratatui::layout::Rect::new(0, 0, terminal_size.width, terminal_size.height);
    let point = ratatui::layout::Position::new(mouse.column, mouse.row);
    let up = matches!(mouse.kind, MouseEventKind::ScrollUp);
    if matches!(
        mouse.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    ) {
        let key = KeyEvent::new(
            if up { KeyCode::Up } else { KeyCode::Down },
            KeyModifiers::NONE,
        );
        match &mut app.overlay {
            Overlay::Settings(state) => {
                let scroll = app.settings_scroll.get();
                state.scroll = if up {
                    scroll.saturating_sub(3)
                } else {
                    scroll.saturating_add(3)
                };
            }
            Overlay::Palette { .. }
            | Overlay::Launcher(_)
            | Overlay::KeySheet { .. }
            | Overlay::ProviderSheet { .. } => {
                if matches!(&app.overlay, Overlay::Launcher(state) if state.field != model::LauncherField::Agent)
                {
                    return;
                }
                for _ in 0..3 {
                    input::handle_key_for_layout(app, key, false, false);
                }
            }
            _ => {}
        }
        return;
    }
    if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
        return;
    }
    if !ui::overlay_outer(area, app).is_some_and(|outer| outer.contains(point)) {
        outcome.key = Some(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        return;
    }
    if let Some((_, row, index)) = ui::settings_choice_hits(area, app)
        .into_iter()
        .find(|(rect, _, _)| rect.contains(point))
    {
        if let Overlay::Settings(mut state) = std::mem::replace(&mut app.overlay, Overlay::None) {
            let second = state.row == row
                && row == model::SettingsRow::Agents
                && app.settings_value(&state, row) == index;
            state.row = row;
            app.settings_set(&mut state, row, index);
            app.overlay = Overlay::Settings(state);
            if second {
                outcome.key = Some(enter_key());
            }
        }
        return;
    }
    if let Some(field) = ui::launcher_field_hits(area, app)
        .into_iter()
        .find(|(rect, _)| rect.contains(point))
        .map(|(_, field)| field)
    {
        if let Overlay::Launcher(state) = &mut app.overlay {
            state.field = field;
        }
        return;
    }
    if let Some((_, index)) = ui::overlay_rows(area, app)
        .into_iter()
        .find(|(rect, _)| rect.contains(point))
    {
        let settings = matches!(app.overlay, Overlay::Settings(_));
        let launcher_on_agent = matches!(&app.overlay, Overlay::Launcher(state) if state.field == model::LauncherField::Agent);
        if ui::overlay_selected(app) == Some(index)
            && !settings
            && (launcher_on_agent || !matches!(app.overlay, Overlay::Launcher(_)))
        {
            outcome.key = Some(enter_key());
        } else {
            ui::set_overlay_selected(app, index);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TypingMouse {
    /// Nothing to do with this event.
    Ignore,
    /// Typing ended (a header click).
    LeftTyping,
    /// A row click switched to another session and stayed in typing.
    Switched,
    /// The list took the focus, or its selection moved under it.
    ListMoved,
    /// The focus moved between the list and the pane, same session.
    Focused,
    /// The pane history scrolled.
    Scrolled,
    /// A pane click under the list focus typed into the session: the
    /// focus moved to the pane and the click goes on to the provider too.
    FocusedForward,
    /// A second click on an ended row: AGK leaves typing and the LIST
    /// dispatcher runs Enter on it (resume), exactly as in LIST.
    Resume,
    /// The event belongs to the provider.
    Forward,
}

/// Leaves typing exactly as Ctrl-g does.
fn leave_typing(app: &mut App) {
    app.mode = Mode::Control;
    app.view = View::Sessions;
    app.focus = Focus::List;
    app.expanded = false;
    app.scroll_preview_live();
}

/// Puts the focus on the list beside the pane while typing (Terminal mode
/// stays): the session keeps its live preview and nothing is sent to it.
fn focus_list_while_typing(app: &mut App) {
    app.focus = Focus::List;
    app.expanded = false;
    app.scroll_preview_live();
}

/// Mouse handling while typing, as in the perf build plus the redesign's
/// row clicks:
/// - a header click leaves typing (a view name also opens that view);
/// - with the pane focused, a click on another row switches the typing to
///   it; a click on the selected row or on empty list space, or the wheel
///   over the list, moves the focus to the list (the wheel also moves the
///   selection by 3);
/// - with the list focused, a row click selects (live preview) and a
///   second click types into it (an ended row resumes, as in LIST); a
///   click on the pane types into the selected session and reaches the
///   provider too, and the wheel over the pane gives it the focus and
///   scrolls its history (both as in the perf build);
/// - a refused row click (the row running AGK, an ended row) leaves the
///   focus on the list with that row selected, and the status says why;
/// - the pane's wheel scrolls its history.
fn typing_mouse(
    app: &mut App,
    mouse: &MouseEvent,
    terminal_size: ratatui::layout::Size,
) -> TypingMouse {
    let frame = frame_layout_of(app, terminal_size);
    let point = ratatui::layout::Position::new(mouse.column, mouse.row);
    let click = matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left));
    let wheel = matches!(
        mouse.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    );
    if mouse.row == frame.header.y {
        if !click {
            return TypingMouse::Ignore;
        }
        let hit = layout::header_hits(
            terminal_size.width,
            app.view,
            frame.compact,
            app.counts.needs_you,
        )
        .into_iter()
        .find(|(range, _)| range.contains(&mouse.column));
        leave_typing(app);
        if let Some((_, top)) = hit {
            app.set_top_view(top);
        }
        return TypingMouse::LeftTyping;
    }
    // The rail left where the list hid for an agent's floor: a click there
    // focuses the list as a click on empty list space does, and the wheel
    // moves the selection as over the list (NAV-PARITY).
    if let Some(rail) = frame.rail
        && rail.contains(point)
    {
        if wheel {
            focus_list_while_typing(app);
            for _ in 0..3 {
                if mouse.kind == MouseEventKind::ScrollUp {
                    app.select_previous();
                } else {
                    app.select_next();
                }
            }
            return TypingMouse::ListMoved;
        }
        if click {
            focus_list_while_typing(app);
            return TypingMouse::Focused;
        }
        return TypingMouse::Ignore;
    }
    if frame.list.width > 0 && frame.list.contains(point) {
        if wheel {
            focus_list_while_typing(app);
            for _ in 0..3 {
                if mouse.kind == MouseEventKind::ScrollUp {
                    app.select_previous();
                } else {
                    app.select_next();
                }
            }
            return TypingMouse::ListMoved;
        }
        if !click {
            return TypingMouse::Ignore;
        }
        let rows = ui::list_rows(app, frame.list);
        let index = layout::row_at(
            rows,
            mouse.row,
            app.list_offset.get(),
            ui::list_row_height(app),
        )
        .filter(|index| *index < app.visible_len());
        let before = app.selected;
        if app.focus == Focus::List {
            return match index {
                Some(index) if index == before => {
                    if selected_needs_resume(app) {
                        leave_typing(app);
                        TypingMouse::Resume
                    } else if enter_selected_terminal(app) {
                        TypingMouse::Focused
                    } else {
                        TypingMouse::Ignore
                    }
                }
                Some(index) => {
                    app.select_index(index);
                    TypingMouse::ListMoved
                }
                None => TypingMouse::Ignore,
            };
        }
        return match index {
            Some(index) if index != before => {
                app.select_index(index);
                if enter_selected_terminal(app) {
                    TypingMouse::Switched
                } else {
                    // The same refusals as Enter apply: the list takes the
                    // focus on the clicked row and the status says why, so
                    // ⏎ there acts on that row (resume), never on the
                    // program of the session typed into before.
                    focus_list_while_typing(app);
                    TypingMouse::ListMoved
                }
            }
            // The selected row or empty list space: the list takes the
            // focus, as a click on the list did in the perf build.
            _ => {
                focus_list_while_typing(app);
                TypingMouse::Focused
            }
        };
    }
    if frame.pane.contains(point) || frame.pane_header.contains(point) {
        if app.focus == Focus::List {
            if wheel {
                // As in the perf build: the pane takes the focus back and
                // its history scrolls. A refused entry only scrolls.
                let entered = enter_selected_terminal(app);
                if mouse.kind == MouseEventKind::ScrollUp {
                    app.scroll_preview_up(3);
                } else {
                    app.scroll_preview_down(3);
                }
                return if entered {
                    TypingMouse::Focused
                } else {
                    TypingMouse::Scrolled
                };
            }
            if !click || !enter_selected_terminal(app) {
                return TypingMouse::Ignore;
            }
            // The click also reaches the program (a cursor move, a TUI
            // button), as in the perf build; the pane header only focuses.
            return if frame.pane.contains(point) {
                TypingMouse::FocusedForward
            } else {
                TypingMouse::Focused
            };
        }
        if !frame.pane.contains(point) {
            return TypingMouse::Ignore;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                app.scroll_preview_up(3);
                TypingMouse::Scrolled
            }
            MouseEventKind::ScrollDown => {
                app.scroll_preview_down(3);
                TypingMouse::Scrolled
            }
            _ => TypingMouse::Forward,
        }
    } else {
        TypingMouse::Ignore
    }
}

fn accepts_key(key: &KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TypingKey {
    LeaveTyping,
    Scroll,
    /// List focus: the selection moved; the new session previews live.
    ListMoved,
    /// List focus: Enter typed into the selected session.
    ListEntered,
    /// List focus: a key with no meaning there (refused Enter included).
    Swallow,
    /// List focus: a LIST key; AGK leaves typing and dispatches it.
    Control,
    Forward,
}

/// Where a key goes while typing (Tab is handled before, by `typing_tab`).
/// With the pane focused, Ctrl-g leaves, the history keys move the local
/// mirror (unless a full-screen program owns the screen) and everything
/// else, Esc, shift-Tab and ctrl-r included, goes to the provider. With the
/// list focused (after one Tab), ↑↓ and j/k switch sessions with a live
/// preview, Enter types into the selected one, and every other LIST key (n,
/// x, r, q, ←/→, space, …) runs as it does in LIST; an ended row resumes on
/// Enter as in LIST; Esc and keys with no meaning there are swallowed.
fn typing_key_route(app: &mut App, key: &KeyEvent) -> TypingKey {
    if terminal_returns_to_control(key) {
        return TypingKey::LeaveTyping;
    }
    if app.focus == Focus::List {
        return terminal_sidebar_route(app, key);
    }
    if !program_owns_screen(app) && terminal_scroll_key(app, key) {
        TypingKey::Scroll
    } else {
        TypingKey::Forward
    }
}

/// The list focus while typing (old `terminal_sidebar_key`).
fn terminal_sidebar_route(app: &mut App, key: &KeyEvent) -> TypingKey {
    if terminal_sidebar_key(app, key) {
        return TypingKey::ListMoved;
    }
    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
        // An ended row resumes exactly as in LIST.
        if selected_needs_resume(app) {
            return TypingKey::Control;
        }
        return if enter_selected_terminal(app) {
            TypingKey::ListEntered
        } else {
            TypingKey::Swallow
        };
    }
    if terminal_sidebar_control_key(key) || terminal_top_nav_key(key) || list_command_key(key) {
        TypingKey::Control
    } else {
        TypingKey::Swallow
    }
}

/// ↑↓ and j/k move the selection under the list focus.
fn terminal_sidebar_key(app: &mut App, key: &KeyEvent) -> bool {
    if !key.modifiers.is_empty() && key.modifiers != KeyModifiers::SHIFT {
        return false;
    }
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => app.select_previous(),
        KeyCode::Down | KeyCode::Char('j') => app.select_next(),
        _ => return false,
    }
    true
}

/// The session actions the perf build routed out of provider input.
fn terminal_sidebar_control_key(key: &KeyEvent) -> bool {
    (key.modifiers.is_empty() && matches!(key.code, KeyCode::Char('n' | 'x' | 'r' | 'q')))
        || (key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('r'))
}

/// ←/→ stay the top-menu axis under the list focus.
fn terminal_top_nav_key(key: &KeyEvent) -> bool {
    key.modifiers.is_empty() && matches!(key.code, KeyCode::Left | KeyCode::Right)
}

/// The other LIST keys, usable from the list focus too: the redesign's
/// commands (space next ◆, a, R, /, ctrl-p, ?, A, v, z, digits, ",", s,
/// F5). Esc is not one: it is swallowed, as in the perf build, so a habit
/// Esc never drops the terminal view.
fn list_command_key(key: &KeyEvent) -> bool {
    let plain = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
    match key.code {
        KeyCode::Char(character) if plain => {
            matches!(
                character,
                ' ' | 'a' | 'R' | '/' | '?' | 'A' | 'v' | 'z' | ',' | 's'
            ) || character.is_ascii_digit()
        }
        KeyCode::Char('p') => key.modifiers == KeyModifiers::CONTROL,
        KeyCode::F(5) => true,
        _ => false,
    }
}

fn terminal_returns_to_control(key: &KeyEvent) -> bool {
    key.code == KeyCode::Char('g') && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// `~/.local/state/agk/open-request-<tty>` for the terminal AGK runs in, if it has one.
fn open_request_path() -> Option<std::path::PathBuf> {
    let tty = own_tty()?;
    let tty = tty.rsplit('/').next()?.to_owned();
    let home = std::env::var_os("HOME")?;
    Some(
        std::path::Path::new(&home)
            .join(".local/state/agk")
            .join(format!("open-request-{tty}")),
    )
}

/// A pending open request: a plain session name written less than 20 s ago.
/// Anything older or malformed is removed so it can never fire later.
fn read_open_request(path: &std::path::Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let fresh = meta
        .modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age <= Duration::from_secs(20));
    let name = std::fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let valid = !name.is_empty()
        && name.len() <= 120
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if fresh && valid {
        Some(name)
    } else {
        let _ = std::fs::remove_file(path);
        None
    }
}

/// True when the selected session has ended (and is not the one running
/// AGK): Enter on it belongs to the LIST dispatcher, which resumes it.
fn selected_needs_resume(app: &App) -> bool {
    !app.selected_is_current_rmux_session()
        && app.current_session().is_some_and(|runtime| !runtime.live)
}

/// Types into the selected session. A refusal says why in the status and
/// never leaves the focus on a pane that takes no keys: in LIST it goes
/// back to the list (old regression: the arrows then scrolled an empty
/// preview), and while typing it stays where it was.
fn enter_selected_terminal(app: &mut App) -> bool {
    let refusal = if app.selected_is_current_rmux_session() {
        Some("This session is running AGK itself; it cannot be typed into from here".to_owned())
    } else if let Some(runtime) = app.current_session().filter(|runtime| !runtime.live) {
        Some(
            if runtime.native_session.is_some() {
                "This session has ended; ⏎ resumes it"
            } else {
                "This session has ended; archive it with x"
            }
            .into(),
        )
    } else if app.current_session().is_none() {
        Some("No session selected".into())
    } else {
        None
    };
    if let Some(refusal) = refusal {
        app.status = Some(refusal);
        if app.mode != Mode::Terminal {
            app.focus = Focus::List;
            app.expanded = false;
        }
        return false;
    }
    app.typed_session = app.selected_session_name().map(str::to_owned);
    app.mode = Mode::Terminal;
    app.view = View::Sessions;
    app.focus = Focus::Detail;
    app.expanded = false;
    app.scroll_preview_live();
    true
}

/// True for the second of two Tabs within `DOUBLE_TAB_TIME`. A third Tab
/// starts a new pair.
fn register_tab(last_tab_at: &mut Option<Instant>, now: Instant) -> bool {
    let double =
        last_tab_at.is_some_and(|previous| now.duration_since(previous) <= DOUBLE_TAB_TIME);
    *last_tab_at = (!double).then_some(now);
    double
}

/// Tab in LIST and in the compact pane view. Returns true when the pane
/// should own input next (the caller enters typing, with its refusals).
fn session_tab(app: &mut App, detail_available: bool, double: bool) -> bool {
    if double && detail_available {
        app.focus = Focus::Detail;
        return true;
    }
    if app.expanded {
        app.expanded = false;
        app.focus = Focus::List;
        return false;
    }
    app.focus = if app.focus == Focus::List && detail_available {
        Focus::Detail
    } else {
        Focus::List
    };
    app.focus == Focus::Detail
}

/// True when `session` is resized to the pane: the pane owns the keys and
/// shows it. Under the list focus nothing is resized; the pane is drawn
/// cropped (STEP4-SPEC §3.2), so Tab never sends a SIGWINCH.
fn follows_pane_size(app: &App, session: &str) -> bool {
    app.typing_in_pane()
        && app
            .current_session()
            .is_some_and(|runtime| runtime.rmux_session == session)
}

/// The lease stays while Terminal mode lasts on the session it was taken
/// for, under the list focus too (Tab back re-enters at that size).
fn lease_still_held(app: &App, held: &lease::HeldLease) -> bool {
    app.typed_runtime()
        .is_some_and(|runtime| runtime.rmux_session == held.session)
}

/// Before quit and reload: the lease is released now, on this thread (the
/// one blocking rmux call AGK makes on purpose, after the last frame,
/// each step bounded by the lease deadline so a dead server cannot freeze
/// the quit).
fn release_at_exit(app: &App, held: Option<lease::HeldLease>) {
    if let Some(held) = held {
        lease::run_job(&held.release(jobs::should_resize(app)));
    }
}

/// A forwarded key or paste while the session's own size differs from the
/// pane: forget the remembered size, so the next preview refresh resizes
/// (rate-limited by the resize backoff, run by the worker thread).
fn reclaim_size(app: &App, cache: &mut PreviewCache) -> bool {
    let pane = (app.preview_width, app.preview_height);
    let differs = app
        .preview_source
        .is_some_and(|source| source != pane && pane.0 > 1 && pane.1 > 1);
    if differs && cache.size.is_some() {
        cache.size = None;
        return true;
    }
    false
}

/// True when the list can stand beside the typing pane under the list
/// focus: every terminal at least `TYPING_LIST_MIN_WIDTH` wide, compact and
/// split-off included (the perf build kept it there too). Only narrower,
/// Tab while typing returns to LIST.
fn list_beside_pane(size: ratatui::layout::Size) -> bool {
    layout::typing_list_fits(
        size.width,
        density(size.width, size.height) == Density::Compact,
    )
}

/// Tab while typing (Terminal mode), as in the perf build:
/// - pane focused: the list beside it takes the focus; the terminal view,
///   the session and its live preview stay;
/// - list focused: the pane takes the focus again, on the session now
///   selected (the same refusals as Enter);
/// - a quick double Tab zooms the pane full width and keeps typing; it is
///   temporary (never saved) and the next Tab brings the list back.
///
/// Returns true when the pane owns input afterwards.
fn typing_tab(app: &mut App, double: bool, list_beside: bool) -> bool {
    if double {
        if app.focus == Focus::Detail || enter_selected_terminal(app) {
            app.focus = Focus::Detail;
            app.expanded = true;
            return true;
        }
        return false;
    }
    if !list_beside {
        leave_typing(app);
        return false;
    }
    if app.focus == Focus::Detail {
        focus_list_while_typing(app);
        return false;
    }
    enter_selected_terminal(app)
}

fn terminal_scroll_key(app: &mut App, key: &KeyEvent) -> bool {
    let modified_vertical = key
        .modifiers
        .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT)
        && !key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::PageUp => app.scroll_preview_up(app.preview_height.max(8)),
        KeyCode::PageDown => app.scroll_preview_down(app.preview_height.max(8)),
        KeyCode::Home if key.modifiers.is_empty() => app.scroll_preview_home(),
        KeyCode::End if key.modifiers.is_empty() => app.scroll_preview_live(),
        KeyCode::Up if modified_vertical => app.scroll_preview_up(3),
        KeyCode::Down if modified_vertical => app.scroll_preview_down(3),
        _ => return false,
    }
    true
}

fn detail_available(app: &App) -> bool {
    match app.view {
        View::Sessions => app.current_session().is_some(),
        View::Projects => app.current_object().is_some(),
        View::Agents => app.current_agent().is_some(),
        View::Os => app.current_os().is_some(),
        View::Mcp => app.current_mcp().is_some(),
        View::Skills => app.current_skill().is_some(),
        View::Rules => app.current_rule().is_some(),
        View::Archive => app.current_archived().is_some(),
        View::Providers => app.current_provider_row().is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{RegistrySnapshot, RuntimeRecord};
    use rmux_sdk::{PaneCell, PaneGlyph};

    fn runtime(name: &str, live: bool) -> RuntimeRecord {
        RuntimeRecord {
            archived_at: None,
            signal: None,
            seen_at: None,
            signal_stamp: None,
            external: None,
            source: Default::default(),
            id: format!("runtime-{name}"),
            name: name.into(),
            title: None,
            kind: "hermes".into(),
            environment: "operator".into(),
            client: None,
            project: None,
            mission: None,
            native_session: None,
            hermes_profile: None,
            rmux_session: name.into(),
            cwd: "/home/operator".into(),
            status: if live { "running" } else { "interrupted" }.into(),
            created_at: 1.0,
            last_activity: 2.0,
            tokens: 0,
            model_usage: Vec::new(),
            managed: true,
            live,
        }
    }

    #[test]
    fn preview_refreshes_only_when_the_pane_is_rendered() {
        let mut app = App::new(Preferences::default());
        app.preview_width = 80;
        app.preview_height = 20;
        app.focus = Focus::List;
        app.preferences.split_preview = false;
        assert!(!preview_is_visible(&app));

        app.focus = Focus::Detail;
        assert!(preview_is_visible(&app));
        app.mode = Mode::Terminal;
        assert!(preview_is_visible(&app));
        app.view = View::Projects;
        assert!(!preview_is_visible(&app));
    }

    #[test]
    fn terminal_key_mapping_forwards_navigation_function_and_modifiers() {
        let cases = [
            (
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                "BSpace",
            ),
            (KeyEvent::new(KeyCode::Insert, KeyModifiers::NONE), "IC"),
            (KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), "Escape"),
            (KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), "Tab"),
            (KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT), "BTab"),
            (KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), "PageUp"),
            (KeyEvent::new(KeyCode::F(11), KeyModifiers::NONE), "F11"),
            (
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                "C-c",
            ),
            (KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT), "M-x"),
            (
                KeyEvent::new(
                    KeyCode::Char('x'),
                    KeyModifiers::CONTROL | KeyModifiers::ALT,
                ),
                "C-M-x",
            ),
            (KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT), "S-Up"),
            (
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
                "C-w",
            ),
            (KeyEvent::new(KeyCode::Left, KeyModifiers::ALT), "M-b"),
            (
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                "C-r",
            ),
        ];
        for (key, expected) in cases {
            assert_eq!(rmux_key_token(key).as_deref(), Some(expected));
        }
    }

    #[test]
    fn terminal_escape_keys_do_not_capture_provider_control_r() {
        assert!(!terminal_returns_to_control(&KeyEvent::new(
            KeyCode::Tab,
            KeyModifiers::NONE,
        )));
        assert!(terminal_returns_to_control(&KeyEvent::new(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
        )));
        assert!(!terminal_returns_to_control(&KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::CONTROL,
        )));
    }

    /// K3 (perf-build parity): while typing, Tab and Ctrl-g are AGK's;
    /// every other key, Esc, shift-Tab, ctrl-r and the arrows included,
    /// goes to the agent.
    #[test]
    fn typing_keeps_tab_and_ctrl_g_and_forwards_every_other_key() {
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("live", true)],
            ..RegistrySnapshot::default()
        });
        app.focus = Focus::List;
        assert!(session_tab(&mut app, true, false));
        assert!(enter_selected_terminal(&mut app));
        for key in [
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
        ] {
            assert_eq!(
                typing_key_route(&mut app, &key),
                TypingKey::Forward,
                "{key:?}"
            );
        }
        assert_eq!(
            typing_key_route(
                &mut app,
                &KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)
            ),
            TypingKey::LeaveTyping
        );
        app.preview_height = 20;
        assert_eq!(
            typing_key_route(
                &mut app,
                &KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)
            ),
            TypingKey::Scroll
        );
        assert_eq!(app.mode, Mode::Terminal);
        // Tab is AGK's: it moves the focus to the list, never to the agent.
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::List));
    }

    #[test]
    fn session_preview_focus_requests_immediate_provider_input() {
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("live", true)],
            ..RegistrySnapshot::default()
        });
        app.focus = Focus::List;

        assert!(session_tab(&mut app, true, false));
        assert!(enter_selected_terminal(&mut app));
        assert_eq!(app.focus, Focus::Detail);
        assert_eq!(app.mode, Mode::Terminal);
    }

    /// Restored from the perf build.
    #[test]
    fn only_two_rapid_consecutive_tabs_form_a_double_tab() {
        let started = Instant::now();
        let mut previous = None;
        assert!(!register_tab(&mut previous, started));
        assert!(register_tab(
            &mut previous,
            started + DOUBLE_TAB_TIME.saturating_sub(Duration::from_millis(1))
        ));
        assert!(previous.is_none());
        assert!(!register_tab(
            &mut previous,
            started + DOUBLE_TAB_TIME + Duration::from_millis(10)
        ));
        assert!(!register_tab(
            &mut previous,
            started + DOUBLE_TAB_TIME.saturating_mul(3)
        ));
    }

    /// Restored from the perf build: while typing, one Tab alternates the
    /// pane and the list beside it (the terminal view stays), a double Tab
    /// expands the pane, and a Tab while expanded returns to the list.
    #[test]
    fn terminal_single_tab_only_alternates_panels_and_double_tab_expands() {
        let mut app = typing_app();

        assert!(!typing_tab(&mut app, false, true));
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::List));
        assert!(!app.expanded);

        assert!(typing_tab(&mut app, false, true));
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::Detail));
        assert!(!app.expanded);

        assert!(typing_tab(&mut app, true, true));
        assert_eq!(app.focus, Focus::Detail);
        assert!(app.expanded);

        assert!(!typing_tab(&mut app, false, true));
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::List));
        assert!(!app.expanded);

        // From LIST, a single Tab enters the pane (row 25).
        let mut app = typing_app();
        leave_typing(&mut app);
        assert!(session_tab(&mut app, true, false));
        assert!(enter_selected_terminal(&mut app));
        assert!(app.typing_in_pane());
        // Where the list cannot stand beside the pane (compact, or no split
        // preview), Tab while typing returns to LIST instead.
        assert!(!typing_tab(&mut app, false, false));
        assert_eq!((app.mode, app.focus), (Mode::Control, Focus::List));
    }

    /// The double-Tab zoom hides the list for this visit only: it is never
    /// written to the preferences, and leaving typing ends it.
    #[test]
    fn double_tab_zoom_is_temporary_and_never_saved() {
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = typing_app();
        assert!(!typing_tab(&mut app, false, true));
        assert!(typing_tab(&mut app, true, true));
        assert!(app.expanded && app.list_hidden_while_typing());
        assert!(!app.preferences.hide_list_while_typing);
        let frame = frame_layout_of(&app, size);
        assert_eq!(
            (frame.list.width, frame.pane.x, frame.pane.width),
            (0, 1, 118)
        );
        // Keys still go to the agent while zoomed.
        assert_eq!(
            typing_key_route(
                &mut app,
                &KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)
            ),
            TypingKey::Forward
        );
        assert_eq!(
            typing_key_route(&mut app, &ctrl_g()),
            TypingKey::LeaveTyping
        );
        leave_typing(&mut app);
        assert!(!app.expanded);
        // With `z` saved, the list focus (Tab) still shows the list.
        let mut app = typing_app();
        app.preferences.hide_list_while_typing = true;
        assert_eq!(frame_layout_of(&app, size).list.width, 0);
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!(frame_layout_of(&app, size).list.width, 48);
    }

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn clicking_the_session_pane_activates_input_without_a_nav_focus_stop() {
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("live", true)],
            ..RegistrySnapshot::default()
        });
        let size = ratatui::layout::Size::new(90, 24);

        let pane = handle_mouse(&mut app, click(50, 10), size);
        assert_eq!(app.focus, Focus::Detail);
        assert!(pane.activate_session);

        // Row 1 is blank: a click there changes nothing.
        app.focus = Focus::List;
        let blank = handle_mouse(&mut app, click(2, 1), size);
        assert_eq!(app.focus, Focus::List);
        assert!(!blank.activate_session);
    }

    #[test]
    fn click_maps_rows_and_view_names() {
        let size = ratatui::layout::Size::new(120, 30);
        let hits = layout::header_hits(120, View::Sessions, false, 0);
        assert_eq!(
            hits.iter()
                .map(|(range, _)| range.clone())
                .collect::<Vec<_>>(),
            [7..15, 18..26, 29..36, 39..48]
        );
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: (0..20)
                .map(|index| runtime(&format!("s{index:02}"), true))
                .collect(),
            ..RegistrySnapshot::default()
        });
        // Header names switch views; Library opens at its last section.
        handle_mouse(&mut app, click(30, 0), size);
        assert_eq!(app.view, View::Agents);
        handle_mouse(&mut app, click(8, 0), size);
        assert_eq!(app.view, View::Sessions);
        // Rows are two lines; the renderer's offset shifts the mapping.
        app.list_offset.set(3);
        let outcome = handle_mouse(&mut app, click(5, 2 + 2 * 2), size);
        assert_eq!(app.selected, 5);
        assert_eq!(outcome.key, None);
        // A second click on the selected row stands for Enter.
        let outcome = handle_mouse(&mut app, click(5, 2 + 2 * 2 + 1), size);
        assert_eq!(outcome.key, Some(enter_key()));
        assert_eq!(
            layout::row_at(ratatui::layout::Rect::new(0, 2, 49, 26), 7, 3, 2),
            Some(5)
        );
    }

    fn ctrl_g() -> KeyEvent {
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)
    }

    /// Typing on the first live session, as after Enter.
    fn typing_app() -> App {
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("one", true), runtime("two", true)],
            ..RegistrySnapshot::default()
        });
        assert!(enter_selected_terminal(&mut app));
        app
    }

    /// With the list focused while typing, ⏎ on an ended row resumes it as
    /// in LIST (the key goes to the LIST dispatcher), and the refusal text
    /// never says "press Enter" where Enter would not resume. Esc is
    /// swallowed there, as in the perf build: the terminal view stays.
    #[test]
    fn list_focus_enter_on_an_ended_row_resumes_it_as_in_list() {
        let mut app = App::new(Preferences::default());
        let mut ended = runtime("ended", false);
        ended.native_session = Some("native-1".into());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("one", true), ended],
            ..RegistrySnapshot::default()
        });
        assert!(app.select_session_by_name("one"));
        assert!(enter_selected_terminal(&mut app));
        assert!(!typing_tab(&mut app, false, true));
        assert!(app.select_session_by_name("ended"));
        // Tab on it is refused and points at ⏎, which works from here.
        app.status = None;
        assert!(!typing_tab(&mut app, false, true));
        assert!(app.typing_list_focus());
        assert_eq!(
            app.status.as_deref(),
            Some("This session has ended; ⏎ resumes it")
        );
        assert_eq!(typing_key_route(&mut app, &enter_key()), TypingKey::Control);
        app.mode = Mode::Control;
        assert!(matches!(
            input::handle_key_for_layout(&mut app, enter_key(), true, false),
            Action::ResumeConversation { .. }
        ));
        // A second click on the ended row does the same.
        let size = ratatui::layout::Size::new(120, 30);
        assert!(app.select_session_by_name("one"));
        assert!(enter_selected_terminal(&mut app));
        assert!(!typing_tab(&mut app, false, true));
        assert!(app.select_session_by_name("ended"));
        let row = 2 + 2 * u16::try_from(app.selected).unwrap();
        assert_eq!(
            typing_mouse(&mut app, &click(5, row), size),
            TypingMouse::Resume
        );
        assert_eq!((app.mode, app.focus), (Mode::Control, Focus::List));
        // Esc under the list focus is swallowed.
        let mut app = typing_app();
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!(
            typing_key_route(&mut app, &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            TypingKey::Swallow
        );
        assert!(app.typing_list_focus());
    }

    /// Tab while typing keeps the terminal view on a compact terminal and
    /// with the split preview off (perf build): the list stands beside the
    /// pane under the list focus. Only below 36 columns does Tab return to
    /// LIST.
    #[test]
    fn tab_while_typing_keeps_the_terminal_view_at_every_size() {
        for (width, height) in [(48u16, 27u16), (120, 30), (160, 45)] {
            assert!(list_beside_pane(ratatui::layout::Size::new(width, height)));
        }
        assert!(!list_beside_pane(ratatui::layout::Size::new(30, 27)));
        for split in [true, false] {
            let mut app = typing_app();
            app.preferences.split_preview = split;
            let size = ratatui::layout::Size::new(48, 27);
            assert!(!typing_tab(&mut app, false, list_beside_pane(size)));
            assert!(app.typing_list_focus());
            let frame = frame_layout_of(&app, size);
            assert!(frame.list.width > 0 && frame.pane.width > 0, "{frame:?}");
            assert_eq!(
                typing_key_route(&mut app, &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
                TypingKey::ListMoved
            );
            assert_eq!(app.selected_session_name(), Some("two"));
        }
    }

    /// Only the session whose pane owns the keys follows the pane size.
    /// Under the list focus nothing is resized (STEP4-SPEC §3.2): the
    /// pane is drawn cropped, so Tab never sends a SIGWINCH; the lease on
    /// the typed session stays until typing ends.
    #[test]
    fn only_the_typed_session_follows_the_pane_size() {
        let mut app = typing_app();
        assert!(follows_pane_size(&app, "one"));
        assert!(!follows_pane_size(&app, "two"));
        assert!(!typing_tab(&mut app, false, true));
        assert!(!follows_pane_size(&app, "one"));
        assert!(!follows_pane_size(&app, "two"));
        let held = lease::HeldLease {
            session: "one".into(),
            size: (67, 25),
            kind: layout::PaneKind::Shell,
        };
        assert!(lease_still_held(&app, &held));
        leave_typing(&mut app);
        assert!(!follows_pane_size(&app, "one"));
        assert!(!lease_still_held(&app, &held));
    }

    /// Restored (perf build): with the list focused while typing, n, x, r,
    /// q and ctrl-r leave provider input and run through the normal
    /// dispatcher; with the pane focused they go to the agent.
    #[test]
    fn terminal_sidebar_routes_session_actions_out_of_provider_input() {
        for character in ['n', 'x', 'r', 'q'] {
            assert!(terminal_sidebar_control_key(&KeyEvent::new(
                KeyCode::Char(character),
                KeyModifiers::NONE,
            )));
        }
        assert!(terminal_sidebar_control_key(&KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::CONTROL,
        )));
        assert!(!terminal_sidebar_control_key(&KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
        )));
        let plain = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        let mut app = typing_app();
        for character in ['n', 'x', 'r', 'q', 'a', 'R'] {
            assert_eq!(
                typing_key_route(&mut app, &plain(character)),
                TypingKey::Forward
            );
        }
        for (character, expected) in [
            ('n', "Launcher"),
            ('x', "ConfirmClose"),
            ('r', "TitleSession"),
            ('R', "RenameSession"),
            ('q', "ConfirmQuit"),
        ] {
            let mut app = typing_app();
            assert!(!typing_tab(&mut app, false, true));
            assert_eq!(
                typing_key_route(&mut app, &plain(character)),
                TypingKey::Control,
                "{character}"
            );
            // The loop switches to LIST, then dispatches the same key.
            app.mode = Mode::Control;
            input::handle_key_for_layout(&mut app, plain(character), true, false);
            assert!(
                format!("{:?}", app.overlay).starts_with(expected),
                "{character}"
            );
        }
        let mut app = typing_app();
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!(typing_key_route(&mut app, &plain('a')), TypingKey::Control);
        app.mode = Mode::Control;
        assert!(matches!(
            input::handle_key_for_layout(&mut app, plain('a'), true, false),
            Action::AutoTitle { .. }
        ));
        let mut app = typing_app();
        assert!(!typing_tab(&mut app, false, true));
        let reload = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(typing_key_route(&mut app, &reload), TypingKey::Control);
        app.mode = Mode::Control;
        assert_eq!(
            input::handle_key_for_layout(&mut app, reload, true, false),
            Action::Reload
        );
        // A key with no meaning on the list is swallowed, never sent.
        let mut app = typing_app();
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!(typing_key_route(&mut app, &plain('w')), TypingKey::Swallow);
    }

    /// Restored (perf build): with the list focused while typing, ←/→ move
    /// the global top menu at once and leave typing; Ctrl-g then the arrows
    /// and a view name clicked while typing do the same.
    #[test]
    fn terminal_sidebar_arrows_move_the_global_top_menu_without_a_middle_step() {
        let arrow = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut app = typing_app();
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!(
            typing_key_route(&mut app, &arrow(KeyCode::Right)),
            TypingKey::Control
        );
        app.mode = Mode::Control;
        app.expanded = false;
        input::handle_key_for_layout(&mut app, arrow(KeyCode::Right), true, false);
        assert_eq!(
            (app.mode, app.view, app.focus),
            (Mode::Control, View::Projects, Focus::List)
        );
        input::handle_key_for_layout(&mut app, arrow(KeyCode::Left), true, false);
        assert_eq!(app.view, View::Sessions);
        input::handle_key_for_layout(&mut app, arrow(KeyCode::Left), true, false);
        assert_eq!(app.view, View::Providers);
        // With the pane focused the arrows are the agent's.
        let mut app = typing_app();
        assert_eq!(
            typing_key_route(&mut app, &arrow(KeyCode::Left)),
            TypingKey::Forward
        );
        // Ctrl-g then the arrows.
        leave_typing(&mut app);
        input::handle_key_for_layout(&mut app, arrow(KeyCode::Right), true, false);
        assert_eq!(app.view, View::Projects);
        // A view name clicked while typing leaves typing and switches.
        let mut app = typing_app();
        let size = ratatui::layout::Size::new(120, 30);
        assert_eq!(
            typing_mouse(&mut app, &click(30, 0), size),
            TypingMouse::LeftTyping
        );
        assert_eq!((app.mode, app.view), (Mode::Control, View::Agents));
    }

    /// Ctrl-g leaves typing from the pane and from the list focus alike.
    #[test]
    fn ctrl_g_leaves_typing_from_the_pane_and_from_the_list() {
        let mut app = typing_app();
        assert_eq!(
            typing_key_route(&mut app, &ctrl_g()),
            TypingKey::LeaveTyping
        );
        let mut app = typing_app();
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!(
            typing_key_route(&mut app, &ctrl_g()),
            TypingKey::LeaveTyping
        );
        leave_typing(&mut app);
        assert_eq!((app.mode, app.focus), (Mode::Control, Focus::List));
    }

    /// Regression 4: a refused entry (AGK's own row, an ended row) never
    /// leaves the focus on a pane that takes no keys, and says why.
    #[test]
    fn a_refused_entry_puts_the_focus_back_on_the_list_and_says_why() {
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![
                runtime("agk", true),
                runtime("off", false),
                runtime("one", true),
            ],
            ..RegistrySnapshot::default()
        });
        app.current_rmux_session = Some("agk".into());
        // Tab on AGK's own row.
        assert!(app.select_session_by_name("agk"));
        assert!(session_tab(&mut app, true, false));
        assert!(!enter_selected_terminal(&mut app));
        assert_eq!((app.mode, app.focus), (Mode::Control, Focus::List));
        assert!(app.status.as_deref().unwrap().contains("running AGK"));
        // The arrows move the selection again, not an empty preview.
        input::handle_key_for_layout(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            true,
            false,
        );
        assert_eq!(app.selected_session_name(), Some("off"));
        // A pane click on an ended row.
        app.status = None;
        let outcome = handle_mouse(&mut app, click(80, 10), size);
        assert!(outcome.activate_session);
        assert!(!enter_selected_terminal(&mut app));
        assert_eq!(app.focus, Focus::List);
        assert!(app.status.as_deref().unwrap().contains("ended"));
        // Enter under the list focus while typing: refused, the focus stays
        // on the list and typing goes on.
        let mut app = typing_app();
        app.current_rmux_session = Some("two".into());
        assert!(!typing_tab(&mut app, false, true));
        app.select_next();
        assert_eq!(
            typing_key_route(&mut app, &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            TypingKey::Swallow
        );
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::List));
        assert!(app.status.is_some());
        // Tab back to the pane is refused the same way.
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!(app.focus, Focus::List);
    }

    /// Rewritten: Ctrl-g, ↓ selects, Enter returns to direct input.
    #[test]
    fn terminal_sidebar_selects_a_session_then_returns_to_direct_input() {
        let mut app = typing_app();
        leave_typing(&mut app);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        input::handle_key_for_layout(&mut app, key(KeyCode::Down), true, false);
        assert_eq!(app.selected_session_name(), Some("two"));
        assert_eq!(
            input::handle_key_for_layout(&mut app, key(KeyCode::Enter), true, false),
            Action::EnterTerminal
        );
        assert!(enter_selected_terminal(&mut app));
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::Detail));
        assert!(!app.expanded);
    }

    #[test]
    fn a_row_click_while_typing_switches_session_and_stays_typing() {
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![
                runtime("one", true),
                runtime("two", true),
                runtime("off", false),
            ],
            ..RegistrySnapshot::default()
        });
        // Rows sort by name here: off, one, two.
        assert!(app.select_session_by_name("one"));
        assert!(enter_selected_terminal(&mut app));
        assert_eq!(
            typing_mouse(&mut app, &click(5, 6), size),
            TypingMouse::Switched
        );
        assert_eq!(app.mode, Mode::Terminal);
        assert_eq!(app.selected_session_name(), Some("two"));
        // A session that is not live is refused and says why; the list
        // takes the focus on that row (regression 4), so the next ⏎ acts on
        // it instead of reaching the program typed into before.
        app.status = None;
        assert_eq!(
            typing_mouse(&mut app, &click(5, 2), size),
            TypingMouse::ListMoved
        );
        assert_eq!(app.selected_session_name(), Some("off"));
        assert!(app.typing_list_focus());
        assert!(app.status.as_deref().unwrap().contains("ended"));
        // Back to "two" and typing, for the header checks below.
        assert!(app.select_session_by_name("two"));
        assert!(enter_selected_terminal(&mut app));
        // A header click leaves typing and opens that view.
        assert_eq!(
            typing_mouse(&mut app, &click(19, 0), size),
            TypingMouse::LeftTyping
        );
        assert_eq!(app.mode, Mode::Control);
        assert_eq!(app.view, View::Projects);
        // Any header click leaves typing, a name or not.
        let mut app = typing_app();
        assert_eq!(
            typing_mouse(&mut app, &click(60, 0), size),
            TypingMouse::LeftTyping
        );
        assert_eq!((app.mode, app.view), (Mode::Control, View::Sessions));
    }

    /// Regression 3 (perf-build parity): a click on the selected row or on
    /// empty list space while typing moves the focus to the list; then a
    /// row click selects with a live preview, a second click or a pane
    /// click types into it.
    #[test]
    fn a_click_on_the_list_while_typing_moves_the_focus_to_it() {
        let size = ratatui::layout::Size::new(120, 30);
        // The selected row ("one", rows 2-3).
        let mut app = typing_app();
        assert_eq!(
            typing_mouse(&mut app, &click(5, 3), size),
            TypingMouse::Focused
        );
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::List));
        // Empty list space under the two rows.
        let mut app = typing_app();
        assert_eq!(
            typing_mouse(&mut app, &click(5, 20), size),
            TypingMouse::Focused
        );
        assert_eq!(app.focus, Focus::List);
        // List focused: a row click selects without typing into it.
        assert_eq!(
            typing_mouse(&mut app, &click(5, 4), size),
            TypingMouse::ListMoved
        );
        assert_eq!(app.selected_session_name(), Some("two"));
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::List));
        // A second click on it types into it.
        assert_eq!(
            typing_mouse(&mut app, &click(5, 4), size),
            TypingMouse::Focused
        );
        assert!(app.typing_in_pane());
        // List focused again, a pane click types into the selected session
        // and goes on to the program (perf build); a click on the pane
        // header only focuses.
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!(
            typing_mouse(&mut app, &click(80, 10), size),
            TypingMouse::FocusedForward
        );
        assert!(app.typing_in_pane());
        assert_eq!(app.selected_session_name(), Some("two"));
        assert!(!typing_tab(&mut app, false, true));
        assert_eq!(
            typing_mouse(&mut app, &click(80, 2), size),
            TypingMouse::Focused
        );
        assert!(app.typing_in_pane());
        // The wheel over the pane under the list focus gives the pane the
        // focus back and scrolls its history.
        assert!(!typing_tab(&mut app, false, true));
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 80,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(typing_mouse(&mut app, &wheel, size), TypingMouse::Focused);
        assert!(app.typing_in_pane());
        assert_eq!(app.preview_scroll, 3);
    }

    #[test]
    fn a_library_click_with_a_filter_lands_on_the_row_drawn() {
        use ratatui::{Terminal, backend::TestBackend};
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = App::new(Preferences::default());
        app.set_library(data::LibrarySnapshot {
            mcp_servers: (0..32)
                .map(|index| data::CapabilityRecord {
                    report: None,
                    name: format!("server-{index:02}"),
                    sources: vec!["Claude".into()],
                    transport: "stdio".into(),
                    status: "configured".into(),
                    toolkits: Vec::new(),
                    configs: Vec::new(),
                })
                .collect(),
            read_at: app.now(),
            ..data::LibrarySnapshot::default()
        });
        app.set_view(View::Mcp);
        app.query = "server-1".into();
        app.reset_selection();
        let mut terminal = Terminal::new(TestBackend::new(size.width, size.height)).unwrap();
        terminal
            .draw(|frame| ui::draw(frame, &mut app, ui::SessionPreview::Unavailable(None)))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let row_text = |y: u16| {
            (0..size.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let y_of = |needle: &str| (0..size.height).find(|y| row_text(*y).contains(needle));
        // The filter is drawn as the first list row, the items under it.
        let filter = y_of("/server-1").expect("the inline filter row");
        let eleven = y_of("server-11").expect("server-11 is drawn");
        assert_eq!(
            eleven,
            filter + 2,
            "server-10 then server-11 under the filter"
        );
        // A click on the filter row selects nothing.
        handle_mouse(&mut app, click(5, filter), size);
        assert_eq!(app.selected, 0);
        // A click on the row that reads server-11 selects server-11.
        handle_mouse(&mut app, click(5, eleven), size);
        assert_eq!(
            app.current_mcp().map(|record| record.name.as_str()),
            Some("server-11")
        );
    }

    /// Perf-build parity: the wheel over the list while typing moves the
    /// focus to the list and the selection by 3; typing resumes with Tab,
    /// Enter or a click.
    #[test]
    fn the_wheel_over_the_list_while_typing_moves_the_focus_and_the_selection() {
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: (0..8)
                .map(|index| runtime(&format!("s{index}"), true))
                .collect(),
            ..RegistrySnapshot::default()
        });
        assert!(app.select_session_by_name("s1"));
        assert!(enter_selected_terminal(&mut app));
        assert_eq!(
            typing_mouse(&mut app, &mouse(MouseEventKind::ScrollDown, 5, 6), size),
            TypingMouse::ListMoved
        );
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::List));
        assert_eq!(app.selected_session_name(), Some("s4"));
        assert_eq!(
            typing_mouse(&mut app, &mouse(MouseEventKind::ScrollUp, 5, 6), size),
            TypingMouse::ListMoved
        );
        assert_eq!(app.selected_session_name(), Some("s1"));
        assert!(typing_tab(&mut app, false, true));
        assert!(app.typing_in_pane());
        // The wheel over the pane still scrolls its history.
        app.preview_max_scroll = 100;
        assert_eq!(
            typing_mouse(&mut app, &mouse(MouseEventKind::ScrollUp, 80, 10), size),
            TypingMouse::Scrolled
        );
        assert_eq!(app.preview_scroll, 3);
        assert!(app.typing_in_pane());
    }

    #[test]
    fn an_expired_pending_mark_redraws_an_unchanged_snapshot() {
        let mut app = App::new(Preferences::default());
        let snapshot = RegistrySnapshot {
            runtimes: vec![runtime("one", true)],
            ..RegistrySnapshot::default()
        };
        assert!(app.set_snapshot(snapshot.clone()));
        // A `starting` mark on a session that is already live is dropped by
        // the next snapshot, even an identical one, and that row changes.
        app.pending_marks.insert(
            "one".into(),
            model::PendingMark {
                word: "starting",
                since: Instant::now(),
                title_before: None,
            },
        );
        assert!(app.set_snapshot(snapshot.clone()));
        assert!(app.pending_marks.is_empty());
        assert!(!app.set_snapshot(snapshot));
        assert_eq!(age_minute(119.0), 1);
        assert_eq!(age_minute(120.0), 2);
    }

    #[test]
    fn agk_host_session_is_never_mirrored_or_entered() {
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("one", true), runtime("agk", true)],
            ..RegistrySnapshot::default()
        });
        let host = app.snapshot.runtimes[1].rmux_session.clone();
        app.current_rmux_session = Some(host);
        assert!(enter_selected_terminal(&mut app));
        // A click on the host row while typing is refused; the list takes
        // the focus on it and the status says why.
        assert_eq!(
            typing_mouse(&mut app, &click(5, 4), size),
            TypingMouse::ListMoved
        );
        assert_eq!(app.selected, 1);
        assert!(app.typing_list_focus());
        assert!(app.status.as_deref().unwrap().contains("running AGK"));
        app.mode = Mode::Control;
        assert!(!enter_selected_terminal(&mut app));
        assert!(!preview_is_visible(&app) || app.selected_is_current_rmux_session());
        let action = input::handle_key_for_layout(
            &mut app,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            true,
            false,
        );
        assert_eq!(action, Action::None);
        assert!(!app.overlay.is_open());
    }

    #[test]
    fn refresh_ms_is_accepted_ignored_and_preserved() {
        assert_eq!(REGISTRY_REFRESH_TIME, Duration::from_millis(1000));
        let path = std::env::temp_dir().join(format!("agk-refresh-{}.conf", std::process::id()));
        std::fs::write(&path, "theme=ares\nrefresh_ms=250\n").unwrap();
        let preferences = Preferences::load_from(&path).unwrap();
        assert_eq!(preferences.refresh_ms, 250);
        preferences.save_to(&path).unwrap();
        let reloaded = Preferences::load_from(&path).unwrap();
        assert_eq!(reloaded.refresh_ms, 250);
        assert_eq!(reloaded.theme, theme::Theme::HermesDark);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn host_metrics_are_read_only_while_settings_is_open() {
        let mut app = App::new(Preferences::default());
        assert_eq!(footer_request(&app, None), None);
        input::open_settings(&mut app, model::SettingsRow::Theme, false);
        let Some(Some(context)) = footer_request(&app, None) else {
            panic!("opening Settings sends the context at once");
        };
        assert_eq!(footer_request(&app, Some(&context)), None);
        // The custom editor opened from Settings keeps the metrics.
        let Overlay::Settings(state) = std::mem::replace(&mut app.overlay, Overlay::None) else {
            panic!("Settings is open");
        };
        input::open_custom_theme_editor(&mut app, Some(state));
        assert!(app.settings_open());
        app.overlay = Overlay::None;
        assert_eq!(footer_request(&app, Some(&context)), Some(None));
        assert_eq!(footer_request(&app, None), None);
    }

    #[test]
    fn draw_happens_only_when_dirty() {
        assert!(!needs_draw(false, false, false));
        assert!(needs_draw(true, false, false));
        assert!(needs_draw(false, true, false));
        assert!(needs_draw(false, false, true));
        let mut app = App::new(Preferences::default());
        let snapshot = RegistrySnapshot {
            runtimes: vec![runtime("one", true)],
            ..RegistrySnapshot::default()
        };
        assert!(app.set_snapshot(snapshot.clone()));
        let counts = app.counts;
        app.counts.working = 99;
        assert!(!app.set_snapshot(snapshot));
        assert_eq!(
            app.counts.working, 99,
            "an identical snapshot leaves the cache alone"
        );
        app.counts = counts;
    }

    #[test]
    fn terminal_history_keys_move_the_local_mirror_not_the_provider() {
        let mut app = App::new(Preferences::default());
        app.preview_height = 20;
        assert!(terminal_scroll_key(
            &mut app,
            &KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)
        ));
        assert_eq!(app.preview_scroll, 20);
        assert!(terminal_scroll_key(
            &mut app,
            &KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)
        ));
        assert_eq!(app.preview_scroll, 17);
        assert!(!terminal_scroll_key(
            &mut app,
            &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
        ));
    }

    #[test]
    fn pending_creation_waits_for_a_live_runtime_then_selects_it_for_direct_open() {
        let mut app = App::new(Preferences::default());
        let started_at = Instant::now();
        let pending = PendingSession {
            name: "fresh-hermes".into(),
            started_at,
            enter_terminal: true,
            prompt: None,
        };

        assert_eq!(
            resolve_pending_session(&mut app, &pending, started_at),
            PendingResolution::Waiting
        );
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("fresh-hermes", false)],
            ..RegistrySnapshot::default()
        });
        assert_eq!(
            resolve_pending_session(&mut app, &pending, started_at + Duration::from_secs(1)),
            PendingResolution::Waiting
        );
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("fresh-hermes", true)],
            ..RegistrySnapshot::default()
        });
        assert_eq!(
            resolve_pending_session(&mut app, &pending, started_at + Duration::from_secs(2)),
            PendingResolution::Ready {
                name: "fresh-hermes".into(),
                enter_terminal: true,
            }
        );
        assert_eq!(app.selected_session_name(), Some("fresh-hermes"));
    }

    #[test]
    fn pending_creation_reports_a_provider_that_exits_during_startup() {
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("dead-provider", false)],
            ..RegistrySnapshot::default()
        });
        let started_at = Instant::now();
        let pending = PendingSession {
            name: "dead-provider".into(),
            started_at,
            enter_terminal: true,
            prompt: None,
        };

        assert_eq!(
            resolve_pending_session(&mut app, &pending, started_at + SESSION_START_TIMEOUT),
            PendingResolution::TimedOut {
                name: "dead-provider".into(),
                registered: true,
            }
        );
    }

    #[test]
    fn media_and_lock_keys_are_ignored_safely() {
        assert_eq!(
            rmux_key_token(KeyEvent::new(KeyCode::CapsLock, KeyModifiers::NONE)),
            None
        );
    }

    #[test]
    fn current_session_resolution_uses_the_stable_rmux_pane_identity() {
        let mut queried = Vec::new();
        let resolved = resolve_current_rmux_session_with(
            |name| {
                queried.push(name.to_owned());
                match name {
                    "RMUX_PANE" => Some(" %42 ".into()),
                    "RMUX_SESSION" => Some("fallback".into()),
                    _ => None,
                }
            },
            |pane| {
                assert_eq!(pane, "%42");
                Some("/dev/ttys004\toperator-control\n".into())
            },
            Some("/dev/ttys004"),
        );
        assert_eq!(resolved.as_deref(), Some("operator-control"));
        assert_eq!(queried, vec!["RMUX_PANE"]);
        // Without a known own terminal the pane is trusted as before.
        let resolved = resolve_current_rmux_session_with(
            |name| (name == "RMUX_PANE").then(|| "%42".into()),
            |_| Some("/dev/ttys004\toperator-control\n".into()),
            None,
        );
        assert_eq!(resolved.as_deref(), Some("operator-control"));
    }

    /// AGK in an rmux `display-popup` (C-Space, prefix g) has its own
    /// terminal. A `RMUX_PANE` it inherited names the pane under the popup;
    /// that session is not AGK's and must stay enterable.
    #[test]
    fn agk_in_a_popup_never_takes_the_session_under_it_as_its_own() {
        let env = |name: &str| (name == "RMUX_PANE").then(|| "%7".to_owned());
        let resolved = resolve_current_rmux_session_with(
            env,
            |_| Some("/dev/ttys001\tunder\n".into()),
            Some("/dev/ttys009"),
        );
        assert_eq!(resolved, None);
        // rmux 0.10 sets no RMUX_PANE in a popup at all: nothing is AGK's.
        assert_eq!(
            resolve_current_rmux_session_with(|_| None, |_| None, Some("/dev/ttys009")),
            None
        );
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("under", true)],
            ..RegistrySnapshot::default()
        });
        app.current_rmux_session = resolved;
        assert!(enter_selected_terminal(&mut app));
        assert!(app.typing_in_pane());
    }

    #[test]
    fn oversized_live_snapshot_keeps_the_tail_and_cursor() {
        let cells = ['a', 'b', 'c', 'd']
            .into_iter()
            .flat_map(|character| {
                [
                    PaneCell::new(PaneGlyph::new(character.to_string(), 1)),
                    PaneCell::blank(),
                ]
            })
            .collect();
        let snapshot = PaneSnapshot::new(2, 4, cells, PaneCursor::new(3, 1, true, 2))
            .unwrap()
            .with_revision(17);

        let cropped = crop_snapshot_to_height(snapshot, 2);

        assert_eq!((cropped.cols, cropped.rows), (2, 2));
        assert_eq!(cropped.cell(0, 0).map(PaneCell::text), Some("c"));
        assert_eq!(cropped.cell(1, 0).map(PaneCell::text), Some("d"));
        assert_eq!(cropped.cursor, PaneCursor::new(1, 1, true, 2));
        assert_eq!(cropped.revision, 17);
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn selectable_app() -> App {
        let mut app = App::new(Preferences::default());
        let rect = ratatui::layout::Rect::new(10, 2, 12, 2);
        app.preview_rect = Some(rect);
        app.preview_grid = Some(selection::PreviewGrid {
            rect,
            rows: ["cargo test  ", "all green   "]
                .iter()
                .map(|line| line.chars().map(String::from).collect())
                .collect(),
        });
        app
    }

    #[test]
    fn a_project_prefills_the_launcher_folder() {
        assert_eq!(
            create_session_arguments(
                SessionKind::Claude,
                "fix-copy",
                "/home/a/projects/AGK-TUI",
                Some("AGK-TUI")
            ),
            [
                "new",
                "claude",
                "fix-copy",
                "--cwd",
                "/home/a/projects/AGK-TUI",
                "--project",
                "AGK-TUI"
            ]
        );
        // The folder is always passed, so `agk new` can check it.
        assert_eq!(
            create_session_arguments(SessionKind::Hermes, "anywhere", "/home/a", None),
            ["new", "hermes", "anywhere", "--cwd", "/home/a"]
        );
        // Unlock Agent is a Hermes session pinned to the local unlock profile.
        assert_eq!(
            create_session_arguments(SessionKind::Unlock, "uncensored", "/home/a", None),
            [
                "new",
                "hermes",
                "uncensored",
                "--profile",
                "unlock-agent",
                "--cwd",
                "/home/a"
            ]
        );

        // `n` on a project row opens the launcher on that project's folder,
        // with a free name derived from it.
        let mut app = App::new(Preferences::default());
        app.home = "/home/a".into();
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("agk-tui-claude", true)],
            objects: vec![data::ControlObject {
                id: "project-agk".into(),
                environment: "operator".into(),
                kind: "project".into(),
                slug: "AGK-TUI".into(),
                name: "AGK-TUI".into(),
                parent_id: None,
                status: "active".into(),
                path: Some("/home/a/projects/AGK-TUI".into()),
                metadata: serde_json::json!({}),
                created_at: 0.0,
                updated_at: 0.0,
            }],
            ..RegistrySnapshot::default()
        });
        app.set_view(View::Projects);
        let state = app.new_launcher();
        let folder = state.chosen_folder(&app.home).unwrap();
        assert_eq!(folder.path, "/home/a/projects/AGK-TUI");
        assert_eq!(folder.project.as_deref(), Some("AGK-TUI"));
        assert_eq!(folder.label, "~/projects/AGK-TUI");
        assert!(!state.name.is_empty());
        assert_ne!(state.name, "agk-tui-claude", "the suggestion is free");
    }

    #[test]
    fn a_session_restarted_under_the_same_name_gets_a_fresh_pane_handle() {
        let mut cache = PreviewCache::default();
        cache.select("work");
        cache.target = Some("%1".into());
        cache.follow_session(Some(100.0));
        assert_eq!(cache.target.as_deref(), Some("%1"));
        // Unknown facts or an unchanged session keep the handle.
        cache.follow_session(None);
        cache.follow_session(Some(100.0));
        assert_eq!(cache.target.as_deref(), Some("%1"));
        cache.follow_session(Some(250.0));
        assert_eq!(cache.target, None);
        assert_eq!(cache.created, Some(250.0));
    }

    #[test]
    fn a_pane_id_change_replaces_a_handle_cached_before_any_id_was_known() {
        let first = bind_decision(None, "%34", true);
        assert_eq!(first.pane_id, "%34");
        assert!(first.drop_handle);

        let same = bind_decision(Some("%34"), "%34", true);
        assert!(!same.drop_handle);

        // Recreating the session under the same name issues a new pane id.
        let recreated = bind_decision(Some("%34"), "%35", true);
        assert_eq!(recreated.pane_id, "%35");
        assert!(recreated.drop_handle);

        let mut cache = PreviewCache::default();
        cache.select("ai-digger");
        cache.bind_pane_id("%34");
        assert_eq!(cache.pane_id.as_deref(), Some("%34"));
        assert!(cache.resolve_due(Instant::now()));
        cache.bind_pane_id("%35");
        assert_eq!(cache.pane_id.as_deref(), Some("%35"));
        assert!(cache.size.is_none());
    }

    #[test]
    fn open_request_accepts_a_fresh_session_name_and_drops_bad_ones() {
        let dir = std::env::temp_dir().join(format!("agk-open-request-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good");
        std::fs::write(&good, "claude-x-013546\n").unwrap();
        assert_eq!(
            super::read_open_request(&good).as_deref(),
            Some("claude-x-013546")
        );
        let bad = dir.join("bad");
        std::fs::write(&bad, "rm -rf /; x").unwrap();
        assert_eq!(super::read_open_request(&bad), None);
        assert!(!bad.exists(), "a malformed request is removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_is_not_sticky_when_the_cli_or_registry_can_see_the_pane() {
        assert!(preview_blocked(false, false, false));
        assert!(!preview_blocked(true, false, false));
        assert!(!preview_blocked(false, true, false));
        assert!(!preview_blocked(false, false, true));
    }

    #[test]
    fn pane_identity_is_rechecked_and_failures_back_off_then_reconnect() {
        assert_eq!(identity_interval(true), PANE_IDENTITY_INTERVAL);
        assert_eq!(identity_interval(false), RESOLVE_BACKOFF);

        let mut cache = PreviewCache::default();
        let now = Instant::now();
        assert!(cache.identity_check_due(now));
        assert!(cache.resolve_due(now));
        assert!(!cache.should_reconnect(now));

        cache.checked_at = Some(now);
        cache.resolve_attempted_at = Some(now);
        assert!(!cache.identity_check_due(now));
        assert!(
            cache.identity_check_due(now + RESOLVE_BACKOFF),
            "a miss is retried after the backoff instead of staying offline"
        );
        assert!(!cache.resolve_due(now));
        assert!(cache.resolve_due(now + RESOLVE_BACKOFF));

        cache.failures = PREVIEW_RECONNECT_AFTER;
        assert!(cache.should_reconnect(now));
        cache.reconnected_at = Some(now);
        cache.failures = PREVIEW_RECONNECT_AFTER;
        assert!(!cache.should_reconnect(now));
        assert!(cache.should_reconnect(now + PREVIEW_RECONNECT_BACKOFF));
    }

    #[test]
    fn unresolved_snapshots_are_not_treated_as_a_live_preview() {
        let stale = PaneSnapshot::new(
            1,
            1,
            vec![PaneCell::blank()],
            PaneCursor::new(0, 0, true, 0),
        )
        .unwrap();
        assert!(!snapshot_is_live(&stale));
        assert!(snapshot_is_live(&stale.with_revision(1)));
    }

    #[test]
    fn parse_primary_pane_new_fields() {
        let pane =
            parse_primary_pane("%34\t1733256241\t1\t1\t0\t28\t22\t4242:1765000000\n").unwrap();
        assert_eq!(pane.window, (28, 22));
        assert_eq!(
            pane.lease,
            Some(lease::Lease {
                pid: 4242,
                started: 1_765_000_000
            })
        );
        let unleased = parse_primary_pane("%34\t1733256241\t1\t1\t0\t200\t50\t\n").unwrap();
        assert_eq!((unleased.window, unleased.lease), ((200, 50), None));
        // The old five-field line still parses, with no size and no lease.
        let legacy = parse_primary_pane("%34\t1733256241\t1\t1\t0\n").unwrap();
        assert_eq!((legacy.window, legacy.lease), ((0, 0), None));
    }

    fn agent_typing_app(size: ratatui::layout::Size) -> App {
        let mut app = typing_app();
        for runtime in &mut app.snapshot.runtimes {
            runtime.kind = "claude".into();
        }
        app.set_snapshot(app.snapshot.clone());
        let pane = frame_layout_of(&app, size).pane;
        app.preview_width = pane.width;
        app.preview_height = pane.height;
        app
    }

    /// App::frame_layout is the one geometry: what ui::draw paints is what
    /// the PTY size and the mouse use, for an agent and for a shell.
    #[test]
    fn frame_layout_of_matches_ui() {
        use ratatui::{Terminal, backend::TestBackend};
        for kind in ["claude", "shell"] {
            for (width, height) in [(48u16, 27u16), (80, 24), (120, 30), (160, 45)] {
                for (mode, focus) in [
                    (Mode::Control, Focus::List),
                    (Mode::Terminal, Focus::Detail),
                    (Mode::Terminal, Focus::List),
                ] {
                    let size = ratatui::layout::Size::new(width, height);
                    let mut app = typing_app();
                    for runtime in &mut app.snapshot.runtimes {
                        runtime.kind = kind.into();
                    }
                    app.set_snapshot(app.snapshot.clone());
                    app.mode = mode;
                    app.focus = focus;
                    let frame = frame_layout_of(&app, size);
                    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                    terminal
                        .draw(|f| ui::draw(f, &mut app, ui::SessionPreview::Unavailable(None)))
                        .unwrap();
                    let label = format!("{kind} {width}x{height} {mode:?} {focus:?}");
                    if frame.detail.width > 0 {
                        assert_eq!(app.preview_rect, Some(frame.pane), "{label}");
                    }
                    if mode == Mode::Terminal
                        && focus == Focus::Detail
                        && kind == "claude"
                        && width - 2 >= layout::MIN_AGENT_PANE_WIDTH
                    {
                        assert!(frame.pane.width >= 60, "{label}: {:?}", frame.pane);
                    }
                }
            }
        }
    }

    /// STEP4-SPEC §3.2: Tab while typing an agent at 80x24 keeps the list
    /// beside the pane with no resize; Tab again re-enters at the same size.
    #[test]
    fn tab_keeps_list_without_resize() {
        let size = ratatui::layout::Size::new(80, 24);
        let mut app = agent_typing_app(size);
        let typing = frame_layout_of(&app, size);
        assert_eq!((typing.list.width, typing.pane.width), (15, 60));
        assert!(follows_pane_size(&app, "one"));
        assert!(!typing_tab(&mut app, false, list_beside_pane(size)));
        assert_eq!(app.mode, Mode::Terminal);
        assert_eq!(app.focus, Focus::List);
        let listed = frame_layout_of(&app, size);
        assert!(listed.list.width > 0);
        assert_eq!(listed.pane, typing.pane);
        assert!(!follows_pane_size(&app, "one"));
        assert!(typing_tab(&mut app, false, list_beside_pane(size)));
        assert_eq!(frame_layout_of(&app, size).pane, typing.pane);
        // At 48x27 the list comes back beside a cropped pane: Tab still
        // focuses it, never resizing (the perf build's 36-column rule).
        let size = ratatui::layout::Size::new(48, 27);
        let mut app = agent_typing_app(size);
        assert!(frame_layout_of(&app, size).rail.is_some());
        assert!(!typing_tab(&mut app, false, list_beside_pane(size)));
        assert_eq!(app.focus, Focus::List);
        assert_eq!(frame_layout_of(&app, size).list.width, 15);
        assert!(!follows_pane_size(&app, "one"));
    }

    /// Double Tab zooms (one resize while the pane owns the keys); the
    /// next Tab shows the list beside a cropped pane and resizes nothing.
    #[test]
    fn double_tab_zoom_single_resize() {
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = agent_typing_app(size);
        assert!(typing_tab(&mut app, true, list_beside_pane(size)));
        assert_eq!(frame_layout_of(&app, size).pane.width, 118);
        assert!(follows_pane_size(&app, "one"));
        assert!(!typing_tab(&mut app, false, list_beside_pane(size)));
        let listed = frame_layout_of(&app, size);
        assert_eq!((listed.list.width, listed.pane.width), (48, 67));
        assert!(!follows_pane_size(&app, "one"));
    }

    /// NAV-PARITY on the rail: a click there focuses the list, the wheel
    /// moves the selection, as on the list itself.
    #[test]
    fn the_rail_keeps_the_click_and_wheel_exits() {
        let size = ratatui::layout::Size::new(48, 27);
        let mut app = agent_typing_app(size);
        let rail = frame_layout_of(&app, size).rail.unwrap();
        let mouse = |kind| MouseEvent {
            kind,
            column: rail.x,
            row: rail.y + 3,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            typing_mouse(
                &mut app,
                &mouse(MouseEventKind::Down(MouseButton::Left)),
                size
            ),
            TypingMouse::Focused
        );
        assert_eq!((app.mode, app.focus), (Mode::Terminal, Focus::List));
        let mut app = agent_typing_app(size);
        assert_eq!(
            typing_mouse(&mut app, &mouse(MouseEventKind::ScrollDown), size),
            TypingMouse::ListMoved
        );
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.selected_session_name(), Some("two"));
    }

    /// A key forwarded while another viewer changed the session size drops
    /// the remembered size once: the next refresh resizes, through the
    /// worker and the backoff; the key path itself spawns nothing.
    #[test]
    fn forwarded_key_reclaims_once_per_backoff() {
        let size = ratatui::layout::Size::new(160, 45);
        let mut app = agent_typing_app(size);
        assert_eq!((app.preview_width, app.preview_height), (104, 40));
        let mut cache = PreviewCache {
            size: Some((104, 40)),
            ..PreviewCache::default()
        };
        app.preview_source = Some((104, 40));
        assert!(!reclaim_size(&app, &mut cache));
        app.preview_source = Some((28, 22));
        assert!(reclaim_size(&app, &mut cache));
        assert_eq!(cache.size, None);
        // Ten more keys before the refresh: nothing more to drop.
        for _ in 0..10 {
            assert!(!reclaim_size(&app, &mut cache));
        }
        // The refresh then waits out the resize backoff between attempts.
        let now = Instant::now();
        cache.resize_attempted_at = Some(now);
        assert!(
            cache
                .resize_attempted_at
                .is_some_and(|at| now.duration_since(at) < RESOLVE_BACKOFF)
        );
    }

    #[test]
    fn primary_pane_listing_parses_a_detached_never_attached_pane() {
        let pane = parse_primary_pane("%34\t1733256241\t1\t1\t0\n").unwrap();
        assert_eq!(pane.pane_id, "%34");
        assert_eq!(pane.raw_id, 34);
        assert_eq!(pane.created, Some(1_733_256_241.0));
        assert_eq!((pane.window_index, pane.pane_index), (1, 1));
        assert!(!pane.dead);

        let unparsed = parse_primary_pane("%34\tThu Dec 3\t1\t1\t0\n").unwrap();
        assert_eq!(unparsed.created, None);
        assert!(parse_primary_pane("").is_none());
        assert!(parse_primary_pane("1: [80x24] %34 (active)\n").is_none());
    }

    #[test]
    fn preview_errors_are_remembered_once_until_the_message_changes() {
        let temp = tempfile::TempDir::new().unwrap();
        let _guard = LogDirGuard::set(temp.path());
        let mut cache = PreviewCache::default();
        cache.set_sdk_error("ai-digger", "pane %34: session not found");
        assert_eq!(cache.error.as_deref(), Some("pane %34: session not found"));
        cache.set_sdk_error("ai-digger", "pane %34: session not found");
        cache.set_capture_error("ai-digger", "rmux capture-pane: no server running");
        assert_eq!(
            cache.error.as_deref(),
            Some("pane %34: session not found; rmux capture-pane: no server running")
        );
        // The same capture error must not be appended onto the composed text.
        cache.set_capture_error("ai-digger", "rmux capture-pane: no server running");
        assert_eq!(
            cache.error.as_deref(),
            Some("pane %34: session not found; rmux capture-pane: no server running")
        );
        let log = std::fs::read_to_string(temp.path().join("agk-tui.log")).unwrap();
        assert_eq!(
            log.lines().count(),
            2,
            "a duplicate error must not append another log line: {log}"
        );
    }

    #[test]
    fn a_confirmed_pane_stays_previewable_until_the_next_listing() {
        let mut cache = PreviewCache {
            cli_live: Some(true),
            history: Some(vec!["old process".into()]),
            reconnected_at: Some(Instant::now()),
            ..PreviewCache::default()
        };
        assert!(!preview_blocked(false, cache.cli_live == Some(true), false));
        let cooldown = cache.reconnected_at;
        cache.invalidate_generation();
        assert_eq!(cache.cli_live, None);
        assert!(cache.history.is_none());
        assert_eq!(cache.reconnected_at, cooldown);
        cache.reconnected_at = cooldown;
        cache.clear();
        assert_eq!(
            cache.reconnected_at, cooldown,
            "changing sessions must not reset the shared reconnect cooldown"
        );
    }

    struct LogDirGuard;

    impl LogDirGuard {
        fn set(path: &std::path::Path) -> Self {
            LOG_DIR_OVERRIDE.with(|slot| *slot.borrow_mut() = Some(path.to_owned()));
            Self
        }
    }

    impl Drop for LogDirGuard {
        fn drop(&mut self) {
            LOG_DIR_OVERRIDE.with(|slot| *slot.borrow_mut() = None);
        }
    }

    #[test]
    fn the_wheel_belongs_to_a_full_screen_program_and_to_history_otherwise() {
        let mut app = selectable_app();
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("tui", true)],
            ..RegistrySnapshot::default()
        });
        let up = mouse(MouseEventKind::ScrollUp, 12, 3);
        let down = mouse(MouseEventKind::ScrollDown, 12, 3);
        let facts = |alternate, mouse, mouse_sgr| data::PaneFacts {
            alternate,
            mouse,
            mouse_sgr,
            command: "node".into(),
            ..data::PaneFacts::default()
        };

        // An inline agent keeps RMUX scrollback: AGK scrolls its history.
        app.pane_facts
            .insert("tui".into(), facts(false, true, true));
        assert_eq!(program_wheel(&app, &up), None);
        assert!(!program_owns_screen(&app));

        // A pager on the alternate screen receives arrow keys.
        app.pane_facts
            .insert("tui".into(), facts(true, false, false));
        assert!(program_owns_screen(&app));
        assert_eq!(program_wheel(&app, &up), Some(WheelInput::Keys("Up")));
        assert_eq!(program_wheel(&app, &down), Some(WheelInput::Keys("Down")));

        // A mouse-aware TUI receives a real report at pane-relative cells.
        app.pane_facts.insert("tui".into(), facts(true, true, true));
        assert_eq!(
            program_wheel(&app, &up),
            Some(WheelInput::Report("\x1b[<64;3;2M".into()))
        );
        app.pane_facts
            .insert("tui".into(), facts(true, true, false));
        assert_eq!(
            program_wheel(&app, &down),
            Some(WheelInput::Report("\x1b[Ma#\"".into()))
        );

        // Outside the pane, on other gestures or under a dialog it is AGK's.
        assert_eq!(
            program_wheel(&app, &mouse(MouseEventKind::ScrollUp, 1, 1)),
            None
        );
        assert_eq!(
            program_wheel(&app, &mouse(MouseEventKind::Down(MouseButton::Left), 12, 3)),
            None
        );
        app.overlay = Overlay::ConfirmQuit;
        assert_eq!(program_wheel(&app, &up), None);
    }

    #[test]
    fn dragging_in_the_pane_selects_then_copies_on_release() {
        let mut app = selectable_app();
        let mut click = None;
        let now = Instant::now();
        let left = MouseButton::Left;

        assert_eq!(
            select_with_mouse(
                &mut app,
                &mouse(MouseEventKind::Down(left), 16, 2),
                &mut click,
                now
            ),
            SelectionOutcome::Started
        );
        assert!(app.selecting());
        assert_eq!(
            select_with_mouse(
                &mut app,
                &mouse(MouseEventKind::Drag(left), 12, 3),
                &mut click,
                now
            ),
            SelectionOutcome::Consumed
        );
        assert_eq!(
            select_with_mouse(
                &mut app,
                &mouse(MouseEventKind::Up(left), 12, 3),
                &mut click,
                now
            ),
            SelectionOutcome::Copy("test\nall".into())
        );
        assert!(!app.selecting());
    }

    #[test]
    fn a_plain_click_still_focuses_and_a_double_click_copies_the_word() {
        let mut app = selectable_app();
        let mut click = None;
        let now = Instant::now();
        let left = MouseButton::Left;

        assert_eq!(
            select_with_mouse(
                &mut app,
                &mouse(MouseEventKind::Down(left), 11, 2),
                &mut click,
                now
            ),
            SelectionOutcome::Started
        );
        assert_eq!(
            select_with_mouse(
                &mut app,
                &mouse(MouseEventKind::Up(left), 11, 2),
                &mut click,
                now
            ),
            SelectionOutcome::Ignored
        );
        assert_eq!(
            select_with_mouse(
                &mut app,
                &mouse(MouseEventKind::Down(left), 11, 2),
                &mut click,
                now + Duration::from_millis(150),
            ),
            SelectionOutcome::Copy("cargo".into())
        );

        // Outside the pane, or with a dialog open, the mouse is not a selection.
        assert_eq!(
            select_with_mouse(
                &mut app,
                &mouse(MouseEventKind::Down(left), 1, 1),
                &mut click,
                now
            ),
            SelectionOutcome::Ignored
        );
        app.overlay = Overlay::ConfirmQuit;
        assert_eq!(
            select_with_mouse(
                &mut app,
                &mouse(MouseEventKind::Down(left), 11, 2),
                &mut click,
                now
            ),
            SelectionOutcome::Ignored
        );
    }

    #[test]
    fn kitty_protocol_control_space_and_malformed_snapshots_are_handled() {
        assert_eq!(
            rmux_key_token(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)).as_deref(),
            Some("C-Space")
        );
        let mut snapshot = PaneSnapshot::new(
            2,
            2,
            vec![PaneCell::blank(); 4],
            PaneCursor::new(0, 0, true, 0),
        )
        .unwrap();
        snapshot.rows = 9;
        let cropped = crop_snapshot_to_height(snapshot, 2);
        assert_eq!(cropped.cells.len(), 4);
    }

    // ------------------------------------------------------- step 3

    fn signalled(name: &str, state: data::SignalState, reason: &str, at: f64) -> RuntimeRecord {
        let mut runtime = runtime(name, true);
        runtime.kind = "claude".into();
        runtime.signal = Some(data::Signal {
            state,
            reason: reason.into(),
            at,
            source: "claude".into(),
        });
        runtime
    }

    fn signal_app(runtimes: Vec<RuntimeRecord>) -> App {
        let mut app = App::new(Preferences::default());
        app.clock = Some(1_000.0);
        app.set_snapshot(RegistrySnapshot {
            runtimes,
            signal_columns: true,
            ..RegistrySnapshot::default()
        });
        app
    }

    type SeenLog = Arc<Mutex<Vec<(String, f64)>>>;

    fn recording_jobs(delay: Duration) -> (Jobs, SeenLog) {
        let seen: SeenLog = Arc::default();
        let log = Arc::clone(&seen);
        let jobs = test_jobs().with_writers(
            Arc::new(move |id: &str, at: f64| {
                std::thread::sleep(delay);
                log.lock().unwrap().push((id.to_owned(), at));
                Ok(())
            }),
            Arc::new(|_: &snapshot_cache::CachedSnapshot| Ok(())),
        );
        (jobs, seen)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn entering_typing_marks_the_session_seen_and_persists_it_off_the_loop() {
        let mut app = signal_app(vec![signalled(
            "stripe",
            data::SignalState::Attention,
            "done",
            900.0,
        )]);
        assert_eq!(app.counts.needs_you, 1);
        let (mut jobs, seen) = recording_jobs(Duration::from_millis(80));
        app.select_index(0);
        app.mode = Mode::Terminal;
        app.focus = Focus::Detail;
        let started = Instant::now();
        let id = seen_due(&mut app, Instant::now(), true).expect("typing marks seen");
        let (id, at) = app.mark_seen(&id).expect("a newer signal");
        jobs.mark_seen(&mut app, id, at);
        // The local mark is set at once; the write is a job, not awaited.
        assert!(
            started.elapsed() < Duration::from_millis(40),
            "the loop waited"
        );
        assert_eq!(app.counts.needs_you, 0);
        assert_eq!(
            app.row_state_of(&app.snapshot.runtimes[0]).word,
            "your turn"
        );
        assert!(jobs.any(|kind| matches!(kind, JobKind::MarkSeen { .. })));
        assert!(seen.lock().unwrap().is_empty());
        // A newer mark while the write runs is queued, then written.
        jobs.mark_seen(&mut app, "runtime-stripe".into(), 1_200.0);
        finish(&mut app, &mut jobs).await;
        assert_eq!(
            *seen.lock().unwrap(),
            [
                ("runtime-stripe".to_owned(), 1_000.0),
                ("runtime-stripe".to_owned(), 1_200.0)
            ]
        );
        // Nothing new to read: no further mark.
        assert_eq!(app.mark_seen("runtime-stripe"), None);
    }

    #[test]
    fn selection_dwell_marks_seen_only_when_the_user_is_present() {
        let mut app = signal_app(vec![signalled(
            "stripe",
            data::SignalState::Attention,
            "done",
            900.0,
        )]);
        app.select_index(0);
        let start = Instant::now();
        // Present: a key 5 s ago. The dwell starts on the first check.
        app.last_user_input = Some(start);
        assert_eq!(seen_due(&mut app, start, true), None);
        assert_eq!(
            seen_due(&mut app, start + Duration::from_millis(1_500), true),
            None
        );
        assert_eq!(
            seen_due(&mut app, start + SEEN_DWELL, true),
            Some("runtime-stripe".into())
        );
        // Without a visible preview, nothing.
        assert_eq!(seen_due(&mut app, start + SEEN_DWELL, false), None);
        // Away: the last input was over a minute ago.
        app.dwell = None;
        app.last_user_input = Some(start);
        let later = start + PRESENT_WINDOW + Duration::from_secs(5);
        assert_eq!(seen_due(&mut app, later, true), None);
        assert_eq!(seen_due(&mut app, later + SEEN_DWELL, true), None);
        app.last_user_input = None;
        assert_eq!(seen_due(&mut app, later + SEEN_DWELL * 2, true), None);
        // Another view never marks.
        app.last_user_input = Some(later);
        app.view = View::Projects;
        assert_eq!(seen_due(&mut app, later + SEEN_DWELL * 3, true), None);
        assert_eq!(app.dwell, None);
    }

    /// A session browsed under the list focus (Tab while typing) is not
    /// the TYPING session: it is seen by dwell, like a LIST selection.
    #[test]
    fn a_session_browsed_under_the_list_focus_is_seen_by_dwell_not_at_once() {
        let mut app = signal_app(vec![runtime("stripe", true)]);
        app.select_index(0);
        app.mode = Mode::Terminal;
        app.focus = Focus::List;
        let now = Instant::now();
        app.last_user_input = Some(now);
        assert_eq!(seen_due(&mut app, now, true), None);
        assert_eq!(
            seen_due(&mut app, now + SEEN_DWELL, true).as_deref(),
            Some("runtime-stripe")
        );
    }

    #[test]
    fn the_typing_session_reads_its_own_turn_end_at_once() {
        let mut app = signal_app(vec![runtime("stripe", true)]);
        app.select_index(0);
        app.mode = Mode::Terminal;
        app.focus = Focus::Detail;
        assert_eq!(
            seen_due(&mut app, Instant::now(), true).as_deref(),
            Some("runtime-stripe")
        );
        assert_eq!(app.mark_seen("runtime-stripe"), None, "no signal, no write");
        // A refresh brings a newer turn end while the person types here.
        app.clock = Some(1_010.0);
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![signalled(
                "stripe",
                data::SignalState::Attention,
                "done",
                1_005.0,
            )],
            signal_columns: true,
            ..RegistrySnapshot::default()
        });
        let id = seen_due(&mut app, Instant::now(), true).unwrap();
        assert_eq!(app.mark_seen(&id), Some(("runtime-stripe".into(), 1_010.0)));
        assert_eq!(
            app.row_state_of(&app.snapshot.runtimes[0]).word,
            "your turn"
        );
        assert_eq!(app.counts.needs_you, 0);
    }

    #[test]
    fn alert_fires_once_per_new_needs_you_and_never_for_the_typing_session() {
        let mut app = signal_app(Vec::new());
        app.preferences.alert = theme::AlertMode::Bell;
        app.data = DataSource::Fresh { at: Instant::now() };
        assert_eq!(app.collect_alerts(), None, "the first fresh snapshot seeds");
        let refresh = |app: &mut App, runtimes: Vec<RuntimeRecord>| {
            app.set_snapshot(RegistrySnapshot {
                runtimes,
                signal_columns: true,
                ..RegistrySnapshot::default()
            });
            app.data = DataSource::Fresh { at: Instant::now() };
            app.collect_alerts()
        };
        let mut dusty = signalled(
            "dusty",
            data::SignalState::Waiting,
            "allow Bash(git push)?",
            950.0,
        );
        dusty.title = Some("Ship Dusty".into());
        let stripe = signalled("stripe", data::SignalState::Attention, "done", 960.0);
        // Two new rows coalesce into one alert.
        let alert = refresh(&mut app, vec![dusty.clone(), stripe.clone()]).expect("alert");
        assert_eq!(alert.names.len(), 2);
        assert!(alert.names.contains(&"Ship Dusty".to_owned()));
        // The same signals do not ring again.
        assert_eq!(refresh(&mut app, vec![dusty.clone(), stripe.clone()]), None);
        // A newer question on the same row rings once more.
        let mut asked_again = dusty.clone();
        asked_again.signal.as_mut().unwrap().at = 990.0;
        let alert = refresh(&mut app, vec![asked_again.clone(), stripe.clone()]).unwrap();
        assert_eq!(alert.names, ["Ship Dusty"]);
        // The TYPING session never rings, but is recorded.
        let fresh_stripe = signalled("stripe", data::SignalState::Attention, "done", 995.0);
        let index = app
            .filtered_sessions()
            .position(|runtime| runtime.name == "stripe")
            .unwrap();
        app.select_index(index);
        app.mode = Mode::Terminal;
        app.focus = Focus::Detail;
        assert_eq!(
            refresh(&mut app, vec![asked_again.clone(), fresh_stripe.clone()]),
            None
        );
        app.mode = Mode::Control;
        assert_eq!(
            refresh(&mut app, vec![asked_again.clone(), fresh_stripe.clone()]),
            None
        );
        // Off records everything and rings nothing; turning it on later
        // never replays old signals.
        app.preferences.alert = theme::AlertMode::Off;
        let mut newer = asked_again.clone();
        newer.signal.as_mut().unwrap().at = 999.0;
        assert_eq!(refresh(&mut app, vec![newer.clone()]), None);
        app.preferences.alert = theme::AlertMode::Notification;
        assert_eq!(refresh(&mut app, vec![newer]), None);
    }

    #[test]
    fn first_snapshot_never_alerts() {
        let waiting = signalled("dusty", data::SignalState::Waiting, "allow a tool?", 950.0);
        // A cached first frame seeds.
        let mut app = App::new(Preferences::default());
        app.preferences.alert = theme::AlertMode::Bell;
        apply_cached_snapshot(
            &mut app,
            snapshot_cache::CachedSnapshot::new(
                &RegistrySnapshot {
                    runtimes: vec![waiting.clone()],
                    signal_columns: true,
                    ..RegistrySnapshot::default()
                },
                "operator",
                "OLED",
                None,
                900.0,
            ),
        );
        assert_eq!(app.collect_alerts(), None);
        assert!(app.alerted.contains_key("runtime-dusty"));
        // The first fresh snapshot seeds too, with a signal new since the cache.
        let other = signalled("stripe", data::SignalState::Attention, "done", 960.0);
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![waiting.clone(), other.clone()],
            signal_columns: true,
            ..RegistrySnapshot::default()
        });
        app.data = DataSource::Fresh { at: Instant::now() };
        assert_eq!(app.collect_alerts(), None);
        assert!(app.alerted.contains_key("runtime-stripe"));
        // From then on, new signals ring.
        let third = signalled("nova", data::SignalState::Waiting, "allow a tool?", 970.0);
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![waiting, other, third],
            signal_columns: true,
            ..RegistrySnapshot::default()
        });
        assert_eq!(app.collect_alerts().map(|alert| alert.names.len()), Some(1));
    }

    #[test]
    fn space_in_typing_goes_to_the_agent() {
        let mut app = signal_app(vec![
            runtime("stripe", true),
            signalled("dusty", data::SignalState::Waiting, "allow a tool?", 900.0),
        ]);
        assert!(app.select_session_by_name("stripe"));
        app.mode = Mode::Terminal;
        app.focus = Focus::Detail;
        let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(typing_key_route(&mut app, &space), TypingKey::Forward);
        assert_eq!(app.current_session().unwrap().name, "stripe");
    }

    #[test]
    fn badge_redraws_only_when_its_text_changes() {
        assert!(!badge_changed(None, None));
        assert!(badge_changed(None, Some("3s")));
        assert!(!badge_changed(Some("3s"), Some("3s")));
        assert!(badge_changed(Some("3s"), Some("4s")));
        assert!(badge_changed(Some("4s"), None));
        // The badge text is whole seconds, so within a second nothing changes.
        let at = Instant::now();
        let wall = 1_000.0;
        let data = DataSource::Fresh { at };
        let a = model::data_age(data, at + Duration::from_millis(3_100), wall);
        let b = model::data_age(data, at + Duration::from_millis(3_900), wall);
        assert_eq!(a.as_deref(), Some("3s"));
        assert!(!badge_changed(a.as_deref(), b.as_deref()));
        let c = model::data_age(data, at + Duration::from_millis(4_000), wall);
        assert!(badge_changed(b.as_deref(), c.as_deref()));
    }

    #[test]
    fn undelivered_keys_are_counted() {
        let mut app = signal_app(vec![signalled(
            "dusty",
            data::SignalState::Waiting,
            "allow a tool?",
            900.0,
        )]);
        let read_at = Instant::now();
        // The send_text path (one typed batch of 5 characters).
        record_send(&mut app, "dusty", false, 5, read_at);
        assert_eq!(app.health.dropped_keys, 5);
        assert!(app.status.as_deref().unwrap().contains("not delivered"));
        assert_eq!(
            app.counts.needs_you, 1,
            "an undelivered key answers nothing"
        );
        // The key path (one special key).
        record_send(&mut app, "dusty", false, 1, read_at);
        assert_eq!(app.health.dropped_keys, 6);
        assert_eq!(app.health.key_to_pane.slowest(Instant::now()), None);
        // A delivered key records its latency and answers the question.
        app.clock = Some(1_001.0);
        record_send(&mut app, "dusty", true, 1, read_at);
        assert_eq!(app.health.dropped_keys, 6);
        assert!(app.health.key_to_pane.slowest(Instant::now()).is_some());
        assert_eq!(app.counts.needs_you, 0);
    }

    #[test]
    fn cached_snapshot_round_trips_and_rejects_stale_or_foreign_files() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = snapshot_cache::path_for(directory.path(), "operator");
        assert!(path.ends_with(".agentik/agk-tui/snapshot-operator.json"));
        // Missing: nothing, no error.
        assert_eq!(snapshot_cache::load(&path, "operator", 1_000.0), Ok(None));

        let mut snapshot = RegistrySnapshot {
            runtimes: vec![signalled(
                "dusty",
                data::SignalState::Waiting,
                "allow a tool?",
                900.0,
            )],
            signal_columns: true,
            ..RegistrySnapshot::default()
        };
        snapshot.warnings.push("transient".into());
        let cached = snapshot_cache::CachedSnapshot::new(
            &snapshot,
            "operator",
            "OLED",
            Some("runtime-dusty".into()),
            1_000.0,
        );
        snapshot_cache::save(&path, &cached).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let folder = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(folder, 0o700);
        // No temporary file is left behind.
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );

        let loaded = snapshot_cache::load(&path, "operator", 2_000.0)
            .unwrap()
            .unwrap();
        assert_eq!(loaded.selected_id.as_deref(), Some("runtime-dusty"));
        assert_eq!(loaded.snapshot.runtimes, snapshot.runtimes);
        assert!(
            loaded.snapshot.warnings.is_empty(),
            "warnings are never saved"
        );
        // Foreign environment, older than a day: ignored.
        assert_eq!(snapshot_cache::load(&path, "mission", 2_000.0), Ok(None));
        let day_later = 1_000.0 + snapshot_cache::MAX_AGE + 1.0;
        assert_eq!(snapshot_cache::load(&path, "operator", day_later), Ok(None));
        // Another version: ignored.
        let mut future = cached.clone();
        future.version = snapshot_cache::VERSION + 1;
        snapshot_cache::save(&path, &future).unwrap();
        assert_eq!(snapshot_cache::load(&path, "operator", 2_000.0), Ok(None));
        // Corrupt: an error the caller logs.
        std::fs::write(&path, "{not json").unwrap();
        assert!(snapshot_cache::load(&path, "operator", 2_000.0).is_err());

        // The selection comes back with the rows and the age.
        snapshot_cache::save(&path, &cached).unwrap();
        let loaded = snapshot_cache::load(&path, "operator", 2_000.0)
            .unwrap()
            .unwrap();
        let mut app = App::new(Preferences::default());
        apply_cached_snapshot(&mut app, loaded);
        assert_eq!(app.data, DataSource::Cached { saved_at: 1_000.0 });
        assert_eq!(
            app.current_session().map(|runtime| runtime.name.as_str()),
            Some("dusty")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn snapshot_is_saved_off_the_input_loop_at_most_every_fifteen_seconds() {
        use snapshot_cache::{SAVE_INTERVAL, save_due};
        let start = Instant::now();
        assert!(save_due(true, None, start));
        assert!(
            !save_due(false, None, start),
            "an unchanged snapshot is not saved"
        );
        assert!(!save_due(
            true,
            Some(start),
            start + Duration::from_secs(14)
        ));
        assert!(save_due(true, Some(start), start + SAVE_INTERVAL));

        let saved: Arc<Mutex<Vec<f64>>> = Arc::default();
        let log = Arc::clone(&saved);
        let mut jobs = test_jobs().with_writers(
            Arc::new(|_: &str, _: f64| Ok(())),
            Arc::new(move |cached: &snapshot_cache::CachedSnapshot| {
                std::thread::sleep(Duration::from_millis(60));
                log.lock().unwrap().push(cached.saved_at);
                Ok(())
            }),
        );
        let mut app = App::new(Preferences::default());
        let started = Instant::now();
        for at in [1.0, 2.0, 3.0] {
            let cached = snapshot_to_save(&app, "operator", at);
            jobs.save_snapshot(&mut app, cached);
        }
        assert!(
            started.elapsed() < Duration::from_millis(40),
            "the loop waited"
        );
        assert_eq!(jobs.snapshot_seq, 3);
        assert!(jobs.last_snapshot_save.is_some());
        finish(&mut app, &mut jobs).await;
        // The running save finishes, then only the newest queued one runs.
        assert_eq!(*saved.lock().unwrap(), [1.0, 3.0]);
        // A snapshot job never marks a session busy.
        assert!(app.busy.is_empty());
    }

    #[test]
    fn startup_draws_before_the_first_registry_read() {
        let steps = startup_steps();
        let draw = steps
            .iter()
            .position(|step| *step == StartupStep::FirstDraw)
            .unwrap();
        let read = steps
            .iter()
            .position(|step| *step == StartupStep::BackgroundRefresh)
            .unwrap();
        assert!(draw < read);
        assert!(
            steps
                .iter()
                .position(|step| *step == StartupStep::LoadCachedSnapshot)
                .unwrap()
                < draw
        );
        assert_eq!(steps[0], StartupStep::LoadPreferences);
        const { assert!(INITIAL_REFRESH_REQUESTED) };
        // The first frame without a cache: no counts, "Reading sessions…".
        let app = App::new(Preferences::default());
        assert_eq!(app.data, DataSource::None);
        assert_eq!(app.counts, model::Counts::default());
    }

    fn test_jobs() -> Jobs {
        Jobs::with_saver(Arc::new(|_: &Preferences| Ok(())))
    }

    /// Waits (in test time) until every queued job has finished.
    async fn finish(app: &mut App, jobs: &mut Jobs) -> Vec<(JobKind, JobOutcome)> {
        let mut done = Vec::new();
        for _ in 0..400 {
            done.extend(jobs.take_finished(app).await);
            if jobs.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        done
    }

    fn create_action(name: &str) -> input::Action {
        input::Action::CreateSession {
            kind: SessionKind::Shell,
            name: name.into(),
            folder: "/tmp".into(),
            project: None,
            prompt: Some("echo hi".into()),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn creating_a_session_never_blocks_the_input_loop() {
        let mut app = App::new(Preferences::default());
        let mut jobs = test_jobs();
        let started = Instant::now();
        let kind = action_job(&mut app, &mut jobs, create_action("zz-probe")).expect("queued");
        // A fake `agk new` that takes a while.
        jobs.spawn(&mut app, kind, || {
            std::thread::sleep(Duration::from_millis(150));
            JobOutcome::Done(Ok("Created zz-probe".into()))
        });
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "the loop waited"
        );
        assert_eq!(app.status.as_deref(), Some("Creating zz-probe…"));
        assert_eq!(app.preferences.last_agent.as_deref(), Some("terminal"));
        assert_eq!(app.selected_session_name(), Some("zz-probe"));
        assert_eq!(app.busy_word("zz-probe"), Some("starting"));
        let row = app.current_session().unwrap();
        assert_eq!(app.row_state_of(row).word, "starting");
        // A second action on the same name is refused while it runs.
        assert_eq!(
            action_job(&mut app, &mut jobs, create_action("zz-probe")),
            None
        );
        assert_eq!(app.status.as_deref(), Some("zz-probe is still starting"));
        for (kind, outcome) in finish(&mut app, &mut jobs).await {
            let effects = apply_job(&mut app, kind, outcome);
            if let Some(pending) = effects.pending {
                assert!(pending.enter_terminal);
                assert_eq!(pending.prompt, Some((SessionKind::Shell, "echo hi".into())));
                assert!(effects.refresh);
            }
        }
        // The job mark is gone; the row keeps `starting` until the pane is live.
        assert!(!app.busy.contains_key("zz-probe"));
        assert_eq!(app.busy_word("zz-probe"), Some("starting"));
    }

    #[test]
    fn failed_creation_reopens_the_launcher_with_its_values() {
        let mut app = App::new(Preferences::default());
        app.home = "/home/a".into();
        app.add_launch_placeholder(SessionKind::Codex, "zz-fail", "/nope", None);
        let effects = apply_job(
            &mut app,
            JobKind::Create {
                kind: SessionKind::Codex,
                name: "zz-fail".into(),
                folder: "/nope".into(),
                project: None,
                prompt: Some("fix it".into()),
                delegated: false,
            },
            JobOutcome::Done(Err("folder does not exist: /nope".into())),
        );
        assert!(effects.pending.is_none());
        assert!(app.launching.is_empty(), "the placeholder leaves");
        let Overlay::Launcher(state) = &app.overlay else {
            panic!("the launcher reopens");
        };
        assert_eq!(state.session_kind(), SessionKind::Codex);
        assert_eq!(state.chosen_folder(&app.home).unwrap().path, "/nope");
        assert_eq!(state.name, "zz-fail");
        assert_eq!(state.prompt, "fix it");
        assert_eq!(state.field, model::LauncherField::Folder);
        assert_eq!(state.error.as_deref(), Some("folder does not exist: /nope"));
        // A taken name gets a fresh suggestion.
        app.overlay = Overlay::None;
        apply_job(
            &mut app,
            JobKind::Create {
                kind: SessionKind::Codex,
                name: "zz-fail".into(),
                folder: "/home/a".into(),
                project: None,
                prompt: None,
                delegated: false,
            },
            JobOutcome::Done(Err("session zz-fail is already registered".into())),
        );
        let Overlay::Launcher(state) = &app.overlay else {
            panic!("the launcher reopens");
        };
        assert!(!state.name_edited);
        assert_ne!(state.name, "zz-fail");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn preferences_are_saved_off_the_input_loop_in_order() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("tui.conf");
        let target = path.clone();
        // The first save is slow; the second must still land last.
        let mut jobs = Jobs::with_saver(Arc::new(move |preferences: &Preferences| {
            if preferences.theme == theme::Theme::AgentikLight {
                std::thread::sleep(Duration::from_millis(80));
            }
            preferences
                .save_to(&target)
                .map_err(|error| error.to_string())
        }));
        let mut app = App::new(Preferences::default());
        let started = Instant::now();
        app.preferences.theme = theme::Theme::AgentikLight;
        jobs.save(&mut app);
        app.preferences.theme = theme::Theme::AgentikDark;
        jobs.save(&mut app);
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "the loop waited"
        );
        let done = finish(&mut app, &mut jobs).await;
        assert!(!done.is_empty());
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("theme=agentik-dark"), "{written}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_job_that_never_ends_is_abandoned_after_a_minute() {
        let mut app = App::new(Preferences::default());
        let mut jobs = test_jobs();
        app.add_launch_placeholder(SessionKind::Claude, "zz-stuck", "/tmp", None);
        app.mark_pending("zz-stuck", "starting");
        jobs.spawn(
            &mut app,
            JobKind::Create {
                kind: SessionKind::Claude,
                name: "zz-stuck".into(),
                folder: "/tmp".into(),
                project: None,
                prompt: None,
                delegated: false,
            },
            || {
                std::thread::sleep(Duration::from_millis(50));
                JobOutcome::Done(Ok(String::new()))
            },
        );
        assert!(jobs.abandon_stale(&mut app, Instant::now()).is_empty());
        jobs.age_all(jobs::JOB_WATCHDOG);
        let stale = jobs.abandon_stale(&mut app, Instant::now());
        assert_eq!(stale.len(), 1);
        assert_eq!(
            format!(
                "{} {} did not finish in 60 s",
                stale[0].verb(),
                stale[0].subject()
            ),
            "Creating zz-stuck did not finish in 60 s"
        );
        assert!(jobs.is_empty());
        assert_eq!(app.busy_word("zz-stuck"), None);
        assert!(app.launching.is_empty());
        assert!(!app.pending_marks.contains_key("zz-stuck"));
    }

    #[test]
    fn first_prompt_waits_for_a_quiet_provider_pane_then_arrives_whole() {
        let live = Instant::now();
        let at = |millis| live + Duration::from_millis(millis);
        // A terminal is ready after 300 ms of quiet.
        assert_eq!(
            jobs::prompt_due(SessionKind::Shell, true, live, at(0), at(200)),
            PromptDue::Wait
        );
        assert_eq!(
            jobs::prompt_due(SessionKind::Shell, true, live, at(0), at(300)),
            PromptDue::Send
        );
        // An agent waits while the shell still owns the pane.
        assert_eq!(
            jobs::prompt_due(SessionKind::Claude, true, live, at(0), at(5_000)),
            PromptDue::Wait
        );
        // Then for 800 ms of quiet.
        assert_eq!(
            jobs::prompt_due(SessionKind::Claude, false, live, at(4_500), at(5_000)),
            PromptDue::Wait
        );
        assert_eq!(
            jobs::prompt_due(SessionKind::Claude, false, live, at(4_000), at(5_000)),
            PromptDue::Send
        );
        // The whole text is pasted in one job, then Enter.
        let job = JobKind::SendPrompt {
            name: "zz".into(),
            target: "zz".into(),
            text: "line one\nline two".into(),
        };
        assert_eq!(job.session(), Some("zz"));
    }

    #[test]
    fn first_prompt_falls_back_to_the_clipboard_after_twenty_seconds() {
        let live = Instant::now();
        assert_eq!(
            jobs::prompt_due(
                SessionKind::Claude,
                true,
                live,
                live,
                live + Duration::from_secs(20)
            ),
            PromptDue::GiveUp
        );
        // Typing into that session first cancels the prompt.
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("zz", true)],
            ..RegistrySnapshot::default()
        });
        let prompt = PendingPrompt {
            name: "zz".into(),
            kind: SessionKind::Claude,
            text: "hi".into(),
            live_at: live,
            last_change: live,
        };
        let key = Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert!(typed_first(&app, &prompt, &key));
        assert!(typed_first(&app, &prompt, &Event::Paste("x".into())));
        assert!(!typed_first(&app, &prompt, &Event::FocusGained));
        let other = PendingPrompt {
            name: "elsewhere".into(),
            ..prompt
        };
        assert!(!typed_first(&app, &other, &key));
    }

    #[test]
    fn palette_reads_the_library_once_when_a_query_needs_it() {
        let mut app = App::new(Preferences::default());
        app.overlay = Overlay::Palette {
            query: String::new(),
            selected: 0,
        };
        assert!(!jobs::library_request(&app, View::Sessions, false));
        app.overlay = Overlay::Palette {
            query: "moon".into(),
            selected: 0,
        };
        assert!(jobs::library_request(&app, View::Sessions, false));
        app.library_loading = true;
        assert!(!jobs::library_request(&app, View::Sessions, false), "once");
        app.library_loading = false;
        app.set_library(data::LibrarySnapshot {
            read_at: app.now(),
            ..data::LibrarySnapshot::default()
        });
        assert!(!jobs::library_request(&app, View::Sessions, false));
    }

    #[test]
    fn library_is_read_on_open_and_never_by_the_background_refresh() {
        let mut app = App::new(Preferences::default());
        app.clock = Some(1_000.0);
        // Never outside the Library.
        assert!(!jobs::library_request(&app, View::Sessions, false));
        assert!(!jobs::library_request(&app, View::Sessions, true));
        // Entering a Library section with nothing read.
        app.set_view(View::Mcp);
        assert!(jobs::library_request(&app, View::Sessions, false));
        // Staying inside the Library never reads again by itself.
        assert!(!jobs::library_request(&app, View::Agents, false));
        app.set_library(data::LibrarySnapshot {
            read_at: 1_000.0 - 10.0,
            ..data::LibrarySnapshot::default()
        });
        assert!(!jobs::library_request(&app, View::Sessions, false), "fresh");
        // F5 in the Library reads now.
        assert!(jobs::library_request(&app, View::Mcp, true));
        // A read older than the TTL is refreshed on entry.
        app.clock = Some(1_000.0 + model::LIBRARY_TTL);
        assert!(jobs::library_request(&app, View::Projects, false));
        // Never while a read runs.
        app.library_loading = true;
        assert!(!jobs::library_request(&app, View::Projects, true));
    }

    #[test]
    fn resize_policy_never_leaves_the_session_size_alone() {
        let mut app = App::new(Preferences::default());
        assert!(jobs::should_resize(&app));
        app.preferences.resize_session = theme::ResizePolicy::Never;
        assert!(!jobs::should_resize(&app));
    }

    #[test]
    fn one_line_rows_keep_click_mapping() {
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = App::new(Preferences::default());
        app.preferences.row_lines = theme::RowLines::One;
        app.set_snapshot(RegistrySnapshot {
            runtimes: (0..20)
                .map(|index| runtime(&format!("s{index:02}"), true))
                .collect(),
            ..RegistrySnapshot::default()
        });
        assert_eq!(ui::list_row_height(&app), 1);
        handle_mouse(&mut app, click(5, 2 + 7), size);
        assert_eq!(app.selected, 7);
        app.list_offset.set(3);
        handle_mouse(&mut app, click(5, 2 + 2), size);
        assert_eq!(app.selected, 5);
        let outcome = handle_mouse(&mut app, click(5, 2 + 2), size);
        assert_eq!(outcome.key, Some(enter_key()));
    }

    /// STEP4-SPEC §6.3: the T3 link is built inside the job and never
    /// reaches the status line; over SSH nothing is spawned.
    #[test]
    fn open_external_builds_the_link_in_the_job_only() {
        let home = tempfile::tempdir().unwrap();
        let paths = data::RegistryPaths::for_home(home.path(), home.path(), home.path());
        std::fs::create_dir_all(paths.t3_env_file.parent().unwrap()).unwrap();
        std::fs::write(&paths.t3_env_file, "T3S_URL=https://t3.host.test\n").unwrap();
        std::fs::create_dir_all(paths.t3_environment_id.parent().unwrap()).unwrap();
        std::fs::write(&paths.t3_environment_id, "env-9\n").unwrap();
        let opened = std::cell::RefCell::new(Vec::new());
        let opener = |url: &str| -> Result<()> {
            opened.borrow_mut().push(url.to_owned());
            Ok(())
        };
        let message = open_t3_thread(&paths, "mcp:abc", true, &opener).unwrap();
        assert!(opened.borrow().is_empty(), "nothing spawned over SSH");
        assert!(
            !message.contains("http") && !message.contains("env-9"),
            "{message}"
        );
        let message = open_t3_thread(&paths, "mcp:abc", false, &opener).unwrap();
        assert_eq!(message, "Opened in T3");
        assert_eq!(
            opened.borrow().as_slice(),
            ["https://t3.host.test/env-9/mcp%3Aabc"]
        );

        // The action queues the job and the status names the row only.
        let mut app = App::new(Preferences::default());
        let mut jobs = test_jobs();
        let kind = action_job(
            &mut app,
            &mut jobs,
            input::Action::OpenExternal {
                name: "operator-t3-x".into(),
                thread_id: "mcp:abc".into(),
            },
        )
        .expect("queued");
        assert_eq!(
            kind,
            JobKind::OpenExternal {
                name: "operator-t3-x".into(),
                thread_id: "mcp:abc".into()
            }
        );
        apply_job(
            &mut app,
            kind,
            JobOutcome::Done(Err("/usr/bin/open failed (exit status: 1)".into())),
        );
        let status = app.status.clone().unwrap();
        assert!(
            status.starts_with("Could not open operator-t3-x in T3"),
            "{status}"
        );
        assert!(!status.contains("t3.host.test"));
    }

    /// STEP4-SPEC §6.5: rows read from another app's store make no RMUX
    /// call in the preview; a live external RMUX session still does.
    #[test]
    fn store_only_rows_skip_the_rmux_preview() {
        let mut t3 = runtime("t3-row", false);
        t3.source = data::Source::T3;
        assert!(preview_is_external(&t3));
        let mut chat = runtime("chat-row", false);
        chat.source = data::Source::HermesChat("discord".into());
        assert!(preview_is_external(&chat));
        let mut external = runtime("ext", true);
        external.source = data::Source::External;
        assert!(!preview_is_external(&external));
        assert!(!preview_is_external(&runtime("agk", false)));
    }

    #[test]
    fn archive_enter_restores_then_opens_the_session() {
        let mut app = App::new(Preferences::default());
        let mut archived = runtime("zz-old", false);
        archived.archived_at = Some(1.0);
        app.set_archived(vec![archived.clone()]);
        app.set_view(View::Archive);
        let target = SessionTarget::from(&archived);
        let mut jobs = test_jobs();
        let kind = action_job(
            &mut app,
            &mut jobs,
            input::Action::RestoreSession {
                target: target.clone(),
            },
        )
        .expect("queued");
        assert_eq!(app.status.as_deref(), Some("Restoring zz-old…"));
        let effects = apply_job(&mut app, kind.clone(), JobOutcome::Done(Ok(String::new())));
        assert_eq!(app.view, View::Sessions);
        let pending = effects.pending.expect("pending");
        assert!(pending.enter_terminal);
        assert_eq!(pending.name, "zz-old");
        assert!(effects.refresh);
        assert!(app.archived.is_none(), "the archive is read again");
        // An older agk has no restore command.
        apply_job(
            &mut app,
            kind.clone(),
            JobOutcome::Done(Err("agk: error: invalid choice: 'restore'".into())),
        );
        assert_eq!(
            app.status.as_deref(),
            Some("This Mac's agk is older than AGK-TUI; update the repo to restore sessions")
        );
        apply_job(
            &mut app,
            kind.clone(),
            JobOutcome::Done(Err("RMUX name taken".into())),
        );
        assert_eq!(
            app.status.as_deref(),
            Some("Restore failed: RMUX name taken")
        );
        // agk's own "Restore failed:" is not repeated.
        apply_job(
            &mut app,
            kind,
            JobOutcome::Done(Err("Restore failed: RMUX name taken".into())),
        );
        assert_eq!(
            app.status.as_deref(),
            Some("Restore failed: RMUX name taken")
        );
    }

    #[test]
    fn library_section_names_are_clickable() {
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = App::new(Preferences::default());
        app.set_library(data::LibrarySnapshot::default());
        app.set_view(View::Mcp);
        let frame = frame_layout_of(&app, size);
        let hits = layout::section_hits(frame.sections.width, false, ui::library_counts(&app));
        for (range, section) in hits {
            app.set_view(View::Mcp);
            handle_mouse(&mut app, click(range.start, frame.sections.y), size);
            assert_eq!(app.view, section);
        }
        // The archived footer row opens the Archive.
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("one", true)],
            archived_count: 3,
            ..RegistrySnapshot::default()
        });
        let frame = frame_layout_of(&app, size);
        let footer = ui::list_footer(&app, frame.list).unwrap();
        handle_mouse(&mut app, click(footer.x + 2, footer.y), size);
        assert_eq!(app.view, View::Archive);
    }

    #[test]
    fn a_click_outside_an_overlay_is_its_esc() {
        let size = ratatui::layout::Size::new(120, 30);
        let mut app = App::new(Preferences::default());
        input::open_settings(&mut app, model::SettingsRow::Theme, false);
        let outcome = handle_mouse(&mut app, click(0, 5), size);
        assert_eq!(
            outcome.key,
            Some(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        );
        // A Settings choice is set by a click.
        let area = ratatui::layout::Rect::new(0, 0, 120, 30);
        let (rect, row, index) = ui::settings_choice_hits(area, &app)
            .into_iter()
            .find(|(_, row, index)| *row == model::SettingsRow::Rows && *index == 1)
            .expect("the One line choice");
        assert_eq!(row, model::SettingsRow::Rows);
        handle_mouse(&mut app, click(rect.x, rect.y), size);
        assert_eq!(app.preferences.row_lines, theme::RowLines::One);
        assert_eq!(index, 1);
    }

    #[test]
    fn a_close_drops_the_cached_archive_and_a_refused_name_is_never_suggested_again() {
        let mut app = App::new(Preferences::default());
        app.home = "/home/a".into();
        app.set_archived(Vec::new());
        let target = SessionTarget::from(&runtime("agk-tui", true));
        apply_job(
            &mut app,
            JobKind::Close { target },
            JobOutcome::Done(Ok("Closed agk-tui".into())),
        );
        assert!(
            app.archived.is_none(),
            "the launcher reads the archive again"
        );
        // agk refuses a name the stale cache missed: never suggest it again.
        app.set_archived(Vec::new());
        apply_job(
            &mut app,
            JobKind::Create {
                kind: SessionKind::Shell,
                name: "a".into(),
                folder: "/home/a".into(),
                project: None,
                prompt: None,
                delegated: false,
            },
            JobOutcome::Done(Err("session already registered: terminal".into())),
        );
        assert!(app.archived.is_none());
        let Overlay::Launcher(state) = &app.overlay else {
            panic!("the launcher reopens");
        };
        assert!(app.refused_names.contains("a"));
        assert_ne!(state.name, "a");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_busy_row_is_refused_before_any_mark_or_placeholder() {
        let mut app = App::new(Preferences::default());
        app.set_snapshot(RegistrySnapshot {
            runtimes: vec![runtime("zz-busy", true)],
            ..RegistrySnapshot::default()
        });
        let mut jobs = test_jobs();
        let target = SessionTarget::from(&runtime("zz-busy", true));
        jobs.spawn(
            &mut app,
            JobKind::Title {
                target: target.clone(),
                title: "x".into(),
            },
            || {
                std::thread::sleep(Duration::from_millis(30));
                JobOutcome::Done(Ok(String::new()))
            },
        );
        let marks = app.pending_marks.clone();
        let refused = action_job(&mut app, &mut jobs, input::Action::CloseSession { target });
        assert_eq!(refused, None);
        assert_eq!(app.pending_marks, marks, "no closing mark");
        assert_eq!(app.busy_word("zz-busy"), Some("titling"));
        let saves = jobs.save_seq;
        assert_eq!(
            action_job(&mut app, &mut jobs, create_action("zz-busy")),
            None
        );
        assert_eq!(jobs.save_seq, saves, "no preference save queued");
        assert!(app.launching.is_empty(), "no placeholder");
        finish(&mut app, &mut jobs).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_waiting_save_is_written_before_quit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("tui.conf");
        let target = path.clone();
        let mut jobs = Jobs::with_saver(Arc::new(move |preferences: &Preferences| {
            std::thread::sleep(Duration::from_millis(40));
            preferences
                .save_to(&target)
                .map_err(|error| error.to_string())
        }));
        let mut app = App::new(Preferences::default());
        app.preferences.theme = theme::Theme::AgentikLight;
        jobs.save(&mut app);
        app.preferences.theme = theme::Theme::AgentikDark;
        jobs.save(&mut app);
        // Quit right away: the second save waited behind the first.
        jobs.flush_saves().await;
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("theme=agentik-dark"), "{written}");
    }

    // ------------------------------------------------------- step 4c

    #[test]
    fn providers_request_never_queues_two_loads_and_refreshes_30s_shown_120s_hidden() {
        let mut app = App::new(Preferences::default());
        app.providers_first_due = 1_010.0;
        // Hidden, before the first due time: nothing; after it: a read.
        assert!(!jobs::providers_request(&app, 1_000.0));
        assert!(jobs::providers_request(&app, 1_010.0));
        // Shown: at once.
        app.set_view(View::Providers);
        assert!(jobs::providers_request(&app, 1_000.0));
        app.providers_requested_at = Some(1_000.0);
        app.providers_loading = true;
        assert!(!jobs::providers_request(&app, 5_000.0), "one at a time");
        app.providers_forced = true;
        assert!(!jobs::providers_request(&app, 1_001.0), "not even F5");
        app.providers_loading = false;
        assert!(jobs::providers_request(&app, 1_001.0), "F5 while shown");
        app.providers_forced = false;
        assert!(!jobs::providers_request(&app, 1_029.0));
        assert!(jobs::providers_request(&app, 1_030.0));
        app.set_view(View::Sessions);
        assert!(!jobs::providers_request(&app, 1_100.0));
        assert!(jobs::providers_request(&app, 1_120.0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn load_providers_runs_as_a_job_and_input_is_handled_while_it_runs() {
        let mut app = App::new(Preferences::default());
        let mut jobs = test_jobs();
        app.set_view(View::Providers);
        let started = Instant::now();
        queue_providers_with(
            &mut app,
            &mut jobs,
            1_000.0,
            Vec::new(),
            |_, previous, now| {
                assert!(previous.is_none());
                std::thread::sleep(Duration::from_millis(150));
                let mut snapshot = providers::fixtures::snapshot();
                snapshot.read_at = now;
                snapshot
            },
        );
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "the loop waited"
        );
        assert!(app.providers_loading);
        assert!(!jobs::providers_request(&app, 2_000.0));
        // Keys apply while the read runs.
        input::handle_key_for_layout(
            &mut app,
            KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
            true,
            false,
        );
        assert_eq!(app.view, View::Sessions);
        assert!(app.providers.is_none());
        for (kind, outcome) in finish(&mut app, &mut jobs).await {
            apply_job(&mut app, kind, outcome);
        }
        assert!(!app.providers_loading);
        assert_eq!(
            app.providers.as_ref().map(|snapshot| snapshot.read_at),
            Some(1_000.0)
        );
        assert!(app.busy.is_empty(), "a read marks no session busy");
    }

    #[test]
    fn provider_sessions_type_the_whitelisted_line_in_a_new_shell() {
        let mut app = App::new(Preferences::default());
        app.home = "/home/test".into();
        let mut jobs = test_jobs();
        let kind = action_job(
            &mut app,
            &mut jobs,
            input::Action::ProviderSession {
                command: providers::ProviderCommand::ClaudeAdd {
                    email: "cc13@agentik-os.com".into(),
                },
            },
        )
        .expect("queued");
        assert_eq!(
            kind,
            JobKind::Create {
                kind: SessionKind::Shell,
                name: "add-cc13".into(),
                folder: "/home/test".into(),
                project: None,
                prompt: Some(
                    "ssh -t agk-shell 'BROWSER=/usr/bin/true ~/.local/bin/claude-add-account cc13@agentik-os.com cc13'"
                        .into()
                ),
                delegated: true,
            }
        );
        // The launcher's remembered agent is untouched.
        assert_eq!(app.preferences.last_agent, None);
        assert!(
            app.launching
                .iter()
                .any(|runtime| runtime.name == "add-cc13")
        );
        // A second one gets its own name; a refused address queues nothing.
        let again = action_job(
            &mut app,
            &mut jobs,
            input::Action::ProviderSession {
                command: providers::ProviderCommand::ClaudeAdd {
                    email: "cc13@agentik-os.com".into(),
                },
            },
        );
        assert!(matches!(again, Some(JobKind::Create { name, .. }) if name == "add-cc13-2"));
        assert!(
            action_job(
                &mut app,
                &mut jobs,
                input::Action::ProviderSession {
                    command: providers::ProviderCommand::ClaudeAdd {
                        email: "x@gmail.com".into(),
                    },
                },
            )
            .is_none()
        );
        assert!(app.status.as_deref().unwrap().contains("agentik-os.com"));
    }

    #[test]
    fn provider_commands_open_nothing_over_ssh_and_never_switch_without_the_cli() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            run_provider_command(&providers::ProviderCommand::OpenLlmUsage, home.path(), true),
            Ok("LLM Usage opens on the Mac that runs it; nothing opened over SSH".into())
        );
        assert_eq!(
            run_provider_command(
                &providers::ProviderCommand::SwitchClaude {
                    account_id: "B-2".into()
                },
                home.path(),
                false
            ),
            Err("LLM Usage has no --switch-claude yet · nothing was switched".into())
        );
        assert!(
            run_provider_command(&providers::ProviderCommand::CodexLogin, home.path(), false)
                .is_err()
        );
    }

    #[test]
    fn horizontal_arrows_cycle_four_tabs_and_header_click_opens_providers() {
        let mut app = App::new(Preferences::default());
        let size = ratatui::layout::Size::new(120, 30);
        handle_mouse(&mut app, click(40, 0), size);
        assert_eq!(app.view, View::Providers);
        app.set_view(View::Sessions);
        // 48 columns: the short label `Prov` at 26..30.
        handle_mouse(&mut app, click(27, 0), ratatui::layout::Size::new(48, 27));
        assert_eq!(app.view, View::Providers);
        for expected in [
            View::Sessions,
            View::Projects,
            View::Agents,
            View::Providers,
        ] {
            input::handle_key_for_layout(
                &mut app,
                KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
                true,
                false,
            );
            assert_eq!(app.view, expected);
        }
    }

    #[test]
    fn providers_rows_and_groups_answer_clicks_and_the_wheel() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = App::new(Preferences::default());
        app.set_providers(providers::fixtures::snapshot());
        app.set_view(View::Providers);
        let size = ratatui::layout::Size::new(120, 30);
        let mut terminal = Terminal::new(TestBackend::new(size.width, size.height)).unwrap();
        let mut draw = |app: &mut App| {
            terminal
                .draw(|frame| ui::draw(frame, app, ui::SessionPreview::Unavailable(None)))
                .unwrap();
        };
        draw(&mut app);
        let (row, index) = app
            .provider_hits
            .borrow()
            .iter()
            .find_map(|hit| match hit {
                model::ProviderHit::Account { row, index } if *index == 2 => Some((*row, *index)),
                _ => None,
            })
            .expect("row 2 drawn");
        let first = handle_mouse(&mut app, click(10, row), size);
        assert_eq!(app.selected, index);
        assert_eq!(first.key, None);
        draw(&mut app);
        let second = handle_mouse(&mut app, click(10, row), size);
        assert_eq!(second.key, Some(enter_key()), "a second click is ⏎");
        let codex = app
            .provider_hits
            .borrow()
            .iter()
            .find_map(|hit| match hit {
                model::ProviderHit::Group {
                    row,
                    columns,
                    group: providers::ProviderGroup::Codex,
                } => Some((*row, columns.start)),
                _ => None,
            })
            .expect("group row");
        handle_mouse(&mut app, click(codex.1, codex.0), size);
        assert_eq!(app.providers_group, providers::ProviderGroup::Codex);
        app.providers_group = providers::ProviderGroup::All;
        app.select_index(0);
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 8,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, wheel, size);
        assert_eq!(app.selected, 3);
    }

    #[test]
    fn providers_group_hits_match_the_drawn_labels_at_every_width() {
        use ratatui::{Terminal, backend::TestBackend};
        for width in [48u16, 72, 80, 90, 100, 120] {
            let mut app = App::new(Preferences::default());
            app.set_providers(providers::fixtures::snapshot());
            app.set_view(View::Providers);
            let size = ratatui::layout::Size::new(width, 24);
            let mut terminal = Terminal::new(TestBackend::new(size.width, size.height)).unwrap();
            terminal
                .draw(|frame| ui::draw(frame, &mut app, ui::SessionPreview::Unavailable(None)))
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            let groups = app
                .provider_hits
                .borrow()
                .iter()
                .filter_map(|hit| match hit {
                    model::ProviderHit::Group {
                        row,
                        columns,
                        group,
                    } => Some((*row, columns.clone(), *group)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if width >= 72 {
                // Every group is drawn and clickable at standard density.
                assert_eq!(groups.len(), providers::ProviderGroup::ALL.len(), "{width}");
            }
            for (row, columns, group) in groups {
                let drawn = columns
                    .clone()
                    .map(|x| buffer[(x, row)].symbol().to_owned())
                    .collect::<String>();
                assert!(
                    drawn.starts_with(group.label()),
                    "{width}: {group:?} hit over {drawn:?}"
                );
                // A click on a label selects its group, never anything else.
                handle_mouse(&mut app, click(columns.start, row), size);
                assert_eq!(app.providers_group, group, "{width}");
                app.providers_group = providers::ProviderGroup::All;
            }
        }
    }

    #[test]
    fn provider_sheet_rows_answer_clicks_and_the_wheel() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = App::new(Preferences::default());
        app.set_providers(providers::fixtures::snapshot());
        app.set_view(View::Providers);
        app.overlay = Overlay::ProviderSheet {
            id: "claude:cc9".into(),
            selected: 0,
        };
        let size = ratatui::layout::Size::new(120, 30);
        let mut terminal = Terminal::new(TestBackend::new(size.width, size.height)).unwrap();
        terminal
            .draw(|frame| ui::draw(frame, &mut app, ui::SessionPreview::Unavailable(None)))
            .unwrap();
        let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
        let rows = ui::overlay_rows(area, &app);
        let (rect, index) = rows
            .iter()
            .find(|(_, index)| *index == 1)
            .cloned()
            .expect("a second sheet row");
        let first = handle_mouse(&mut app, click(rect.x + 2, rect.y), size);
        assert_eq!(first.key, None);
        assert_eq!(ui::overlay_selected(&app), Some(index));
        let second = handle_mouse(&mut app, click(rect.x + 2, rect.y), size);
        assert_eq!(second.key, Some(enter_key()), "a second click is ⏎");
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: rect.x + 2,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, wheel, size);
        assert_eq!(ui::overlay_selected(&app), Some(0));
    }

    #[test]
    fn a_failed_provider_session_reopens_no_launcher_and_masks_the_address() {
        let mut app = App::new(Preferences::default());
        let line = "ssh -t agk-shell 'BROWSER=/usr/bin/true ~/.local/bin/claude-add-account cc13@agentik-os.com cc13'";
        apply_job(
            &mut app,
            JobKind::Create {
                kind: SessionKind::Shell,
                name: "add-cc13".into(),
                folder: "/home/test".into(),
                project: None,
                prompt: Some(line.into()),
                delegated: true,
            },
            JobOutcome::Done(Err(format!("rmux refused: {line}"))),
        );
        assert!(!app.overlay.is_open(), "no launcher with the command line");
        let status = app.status.clone().unwrap();
        assert!(!status.contains("cc13@"), "{status}");
        assert!(status.contains("c***@agentik-os.com"), "{status}");
        assert_eq!(app.preferences.last_agent, None);
        // The status fallback of a first prompt masks it too.
        let status = not_kept_status("Shell", "was not ready after 20 s", "Copy failed", line);
        assert!(!status.contains("cc13@"), "{status}");
        assert!(status.contains("c***@agentik-os.com cc13"), "{status}");
    }
}
