//! The job runner: every `agk` / `rmux` subprocess an action starts, the
//! tui.conf save and the Library and archive reads run on tokio's blocking
//! pool, so the input loop never waits on them (STEP2-SPEC §1.1).

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::task::JoinHandle;

use crate::{
    data::{LibrarySnapshot, RuntimeRecord},
    model::{App, LIBRARY_TTL, Overlay, SessionKind, SessionTarget, View},
    theme::{Preferences, ResizePolicy},
};

/// A job older than this is abandoned, like the registry refresh.
pub const JOB_WATCHDOG: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
pub enum JobKind {
    Create {
        kind: SessionKind,
        name: String,
        folder: String,
        project: Option<String>,
        prompt: Option<String>,
    },
    /// `agk restart` / `agk new --native-session`.
    Resume {
        target: SessionTarget,
    },
    /// `agk restore` (§6.4).
    Restore {
        target: SessionTarget,
    },
    OpenAgent {
        id: String,
        session: String,
    },
    Close {
        target: SessionTarget,
    },
    Rename {
        target: SessionTarget,
        name: String,
    },
    Title {
        target: SessionTarget,
        title: String,
    },
    SendPrompt {
        name: String,
        target: String,
        text: String,
    },
    SavePreferences {
        seq: u64,
    },
    LoadLibrary,
    LoadArchive {
        names_only: bool,
    },
}

impl JobKind {
    /// The session a job acts on; one job per session name runs at a time.
    pub fn session(&self) -> Option<&str> {
        match self {
            Self::Create { name, .. }
            | Self::OpenAgent { session: name, .. }
            | Self::Rename {
                target: SessionTarget { name, .. },
                ..
            }
            | Self::Resume {
                target: SessionTarget { name, .. },
            }
            | Self::Restore {
                target: SessionTarget { name, .. },
            }
            | Self::Close {
                target: SessionTarget { name, .. },
            }
            | Self::Title {
                target: SessionTarget { name, .. },
                ..
            }
            | Self::SendPrompt { name, .. } => Some(name),
            Self::SavePreferences { .. } | Self::LoadLibrary | Self::LoadArchive { .. } => None,
        }
    }

    /// The pending word shown on the row while the job runs.
    pub const fn word(&self) -> &'static str {
        match self {
            Self::Create { .. } | Self::Resume { .. } | Self::Restore { .. } => "starting",
            Self::OpenAgent { .. } => "starting",
            Self::Close { .. } => "closing",
            Self::Rename { .. } => "renaming",
            Self::Title { .. } => "titling",
            Self::SendPrompt { .. } => "sending",
            Self::SavePreferences { .. } | Self::LoadLibrary | Self::LoadArchive { .. } => "busy",
        }
    }

    /// The verb of the watchdog status.
    pub const fn verb(&self) -> &'static str {
        match self {
            Self::Create { .. } => "Creating",
            Self::Resume { .. } => "Resuming",
            Self::Restore { .. } => "Restoring",
            Self::OpenAgent { .. } => "Opening",
            Self::Close { .. } => "Closing",
            Self::Rename { .. } => "Renaming",
            Self::Title { .. } => "Titling",
            Self::SendPrompt { .. } => "Sending the first prompt to",
            Self::SavePreferences { .. } => "Saving",
            Self::LoadLibrary => "Reading",
            Self::LoadArchive { .. } => "Reading",
        }
    }

    /// What the watchdog names: the session, else the store.
    pub fn subject(&self) -> &str {
        self.session().unwrap_or(match self {
            Self::SavePreferences { .. } => "tui.conf",
            Self::LoadLibrary => "the library",
            _ => "the archive",
        })
    }
}

#[derive(Debug)]
pub enum JobOutcome {
    /// A subprocess: its message, or the error text.
    Done(Result<String, String>),
    Library(Box<LibrarySnapshot>),
    Archive(Result<Vec<RuntimeRecord>, String>),
    Saved(Result<(), String>),
}

struct Job {
    kind: JobKind,
    started: Instant,
    handle: JoinHandle<JobOutcome>,
}

/// Writes the preferences; tests swap it for a temporary file.
pub type Saver = Arc<dyn Fn(&Preferences) -> Result<(), String> + Send + Sync>;

pub struct Jobs {
    running: Vec<Job>,
    /// Newest save queued.
    pub save_seq: u64,
    /// Newest save applied.
    saved_seq: u64,
    /// A save waiting for the running one, so writes land in order.
    pending_save: Option<(u64, Preferences)>,
    saver: Saver,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Jobs")
            .field("running", &self.running.len())
            .field("save_seq", &self.save_seq)
            .finish_non_exhaustive()
    }
}

impl Default for Jobs {
    fn default() -> Self {
        Self::with_saver(Arc::new(|preferences: &Preferences| {
            preferences.save().map_err(|error| error.to_string())
        }))
    }
}

impl Jobs {
    pub fn with_saver(saver: Saver) -> Self {
        Self {
            running: Vec::new(),
            save_seq: 0,
            saved_seq: 0,
            pending_save: None,
            saver,
        }
    }

    /// True while a job for `name` runs.
    pub fn busy(&self, name: &str) -> bool {
        self.running
            .iter()
            .any(|job| job.kind.session() == Some(name))
    }

    pub fn any(&self, predicate: impl Fn(&JobKind) -> bool) -> bool {
        self.running.iter().any(|job| predicate(&job.kind))
    }

    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }

    /// Runs `work` on the blocking pool and marks its session busy.
    pub fn spawn(
        &mut self,
        app: &mut App,
        kind: JobKind,
        work: impl FnOnce() -> JobOutcome + Send + 'static,
    ) {
        if let Some(name) = kind.session() {
            app.busy.insert(name.to_owned(), kind.word());
        }
        self.running.push(Job {
            kind,
            started: Instant::now(),
            handle: tokio::task::spawn_blocking(work),
        });
    }

    /// Queues a tui.conf save of the current preferences. Saves run one at
    /// a time, newest last, so two quick toggles land in order.
    pub fn save(&mut self, app: &mut App) {
        self.save_seq += 1;
        let seq = self.save_seq;
        let preferences = app.preferences.clone();
        if self.any(|kind| matches!(kind, JobKind::SavePreferences { .. })) {
            self.pending_save = Some((seq, preferences));
            return;
        }
        self.spawn_save(app, seq, preferences);
    }

    fn spawn_save(&mut self, app: &mut App, seq: u64, preferences: Preferences) {
        let saver = Arc::clone(&self.saver);
        self.spawn(app, JobKind::SavePreferences { seq }, move || {
            JobOutcome::Saved(saver(&preferences))
        });
    }

    /// Finished jobs, awaited (they are finished, so this does not wait).
    /// A save older than the newest applied one is dropped.
    pub async fn take_finished(&mut self, app: &mut App) -> Vec<(JobKind, JobOutcome)> {
        let mut done = Vec::new();
        let mut index = 0;
        while index < self.running.len() {
            if !self.running[index].handle.is_finished() {
                index += 1;
                continue;
            }
            let job = self.running.remove(index);
            if let Some(name) = job.kind.session()
                && !self.busy(name)
            {
                app.busy.remove(name);
            }
            let outcome = match job.handle.await {
                Ok(outcome) => outcome,
                Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
                Err(error) => JobOutcome::Done(Err(error.to_string())),
            };
            if let JobKind::SavePreferences { seq } = job.kind {
                if let Some((next, preferences)) = self.pending_save.take() {
                    self.spawn_save(app, next, preferences);
                }
                if seq < self.saved_seq {
                    continue;
                }
                self.saved_seq = seq;
            }
            done.push((job.kind, outcome));
        }
        done
    }

    /// Before quit or reload (exec): awaits the running save, then writes a
    /// save still waiting behind it, so the newest preferences reach
    /// tui.conf. One small atomic write at exit; the loop is ending.
    pub async fn flush_saves(&mut self) {
        let mut index = 0;
        while index < self.running.len() {
            if !matches!(self.running[index].kind, JobKind::SavePreferences { .. }) {
                index += 1;
                continue;
            }
            let job = self.running.remove(index);
            let _ = job.handle.await;
            if let JobKind::SavePreferences { seq } = job.kind {
                self.saved_seq = self.saved_seq.max(seq);
            }
        }
        if let Some((seq, preferences)) = self.pending_save.take() {
            let _ = (self.saver)(&preferences);
            self.saved_seq = self.saved_seq.max(seq);
        }
    }

    /// Abandons jobs older than the watchdog; their threads end on their
    /// own. Returns them so the caller can report each one.
    pub fn abandon_stale(&mut self, app: &mut App, now: Instant) -> Vec<JobKind> {
        let mut stale = Vec::new();
        let mut index = 0;
        while index < self.running.len() {
            if now.duration_since(self.running[index].started) < JOB_WATCHDOG {
                index += 1;
                continue;
            }
            let job = self.running.remove(index);
            if let Some(name) = job.kind.session() {
                app.busy.remove(name);
                app.pending_marks.remove(name);
                app.remove_launch_placeholder(name);
            }
            if matches!(job.kind, JobKind::LoadLibrary) {
                app.library_loading = false;
            }
            if matches!(job.kind, JobKind::LoadArchive { .. }) {
                app.archive_loading = false;
            }
            if let JobKind::SavePreferences { .. } = job.kind
                && let Some((next, preferences)) = self.pending_save.take()
            {
                self.spawn_save(app, next, preferences);
            }
            stale.push(job.kind);
        }
        stale
    }

    #[cfg(test)]
    pub fn age_all(&mut self, by: Duration) {
        for job in &mut self.running {
            job.started -= by;
        }
    }
}

/// When to read the Library (§4.1): F5 in a Library section, entering a
/// Library section from outside with no read or a stale one, or a palette
/// query while the Library was never read. Never while a read runs.
pub fn library_request(app: &App, previous: View, forced: bool) -> bool {
    if app.library_loading {
        return false;
    }
    if forced && app.view.is_library() {
        return true;
    }
    let stale = app
        .library
        .as_ref()
        .is_none_or(|library| app.now() - library.read_at >= LIBRARY_TTL);
    if app.view.is_library() && !previous.is_library() && stale {
        return true;
    }
    matches!(&app.overlay, Overlay::Palette { query, .. } if !query.trim().is_empty())
        && app.library.is_none()
}

/// Whether AGK may resize the session's window (§7, `resize_session`).
pub fn should_resize(app: &App) -> bool {
    app.preferences.resize_session == ResizePolicy::Typing
}

/// What to do with a pending first prompt (§3.6).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromptDue {
    Wait,
    Send,
    GiveUp,
}

/// A terminal is ready after 300 ms of quiet; an agent once its process owns
/// the pane and it has been quiet for 800 ms. After 20 s AGK gives up.
pub fn prompt_due(
    kind: SessionKind,
    runs_shell: bool,
    live_at: Instant,
    last_change: Instant,
    now: Instant,
) -> PromptDue {
    if now.duration_since(live_at) >= Duration::from_secs(20) {
        return PromptDue::GiveUp;
    }
    let quiet = now.duration_since(last_change);
    match kind {
        SessionKind::Shell if quiet >= Duration::from_millis(300) => PromptDue::Send,
        SessionKind::Shell => PromptDue::Wait,
        _ if !runs_shell && quiet >= Duration::from_millis(800) => PromptDue::Send,
        _ => PromptDue::Wait,
    }
}

/// A first prompt waiting for its pane.
#[derive(Clone, Debug)]
pub struct PendingPrompt {
    pub name: String,
    pub kind: SessionKind,
    pub text: String,
    pub live_at: Instant,
    pub last_change: Instant,
}
