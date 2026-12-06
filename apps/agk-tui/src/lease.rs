//! Size ownership for typed sessions (STEP4-SPEC §3.4).
//!
//! The client typing into a session resizes its window to the pane it
//! draws and writes a lease, `pid:start`, in the window option
//! `@agk_typing`, in the same rmux invocation. When typing ends (Ctrl-g,
//! another session, quit) the lease is released; a window left under the
//! pane floor goes back to its own size and to automatic sizing, so no
//! other viewer inherits a 28-column provider. A managed session found
//! under the floor with no live lease is healed once per generation.
//!
//! Every rmux spawn runs on one worker thread, never on the event loop:
//! nothing here sits in front of a keystroke.

use std::{
    sync::{
        OnceLock,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{layout::PaneKind, terminal};

/// The window option that holds the lease.
pub const LEASE_OPTION: &str = "@agk_typing";

/// A lease as written in `@agk_typing`: the AGK process and when it
/// started (the start time tells a reused pid apart in the log).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lease {
    pub pid: u32,
    pub started: u64,
}

impl Lease {
    pub fn parse(text: &str) -> Option<Self> {
        let (pid, started) = text.trim().split_once(':')?;
        Some(Self {
            pid: pid.parse().ok().filter(|pid| *pid > 0)?,
            started: started.parse().ok()?,
        })
    }

    pub fn text(self) -> String {
        format!("{}:{}", self.pid, self.started)
    }

    /// This AGK process's lease.
    pub fn own() -> Self {
        static STARTED: OnceLock<u64> = OnceLock::new();
        let started = *STARTED.get_or_init(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs())
        });
        Self {
            pid: std::process::id(),
            started,
        }
    }
}

/// True while the process that wrote the lease is alive.
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// On release: whether the window also goes back to its own size and to
/// automatic sizing. Only this client's lease, only under the `typing`
/// resize policy, and only when the size it left is under the floor:
/// a wider session keeps its size, which saves a reflow on re-entry.
pub fn restore_needed(kind: PaneKind, size: (u16, u16), owned_by_me: bool, typing: bool) -> bool {
    owned_by_me && typing && size.0 < kind.min_width()
}

/// Whether a previewed session is healed (auto-sized again): an agent
/// window under the floor whose lease is stale, or a managed AGK session
/// with no lease at all. Never under the `never` policy, never twice per
/// generation, never a window someone pinned outside AGK (unmanaged, no
/// lease).
pub fn heal_needed(
    kind: PaneKind,
    window: (u16, u16),
    lease: Option<Lease>,
    managed: bool,
    typing: bool,
    healed: bool,
    alive: impl Fn(u32) -> bool,
) -> bool {
    if !typing || healed || kind != PaneKind::Agent || window.0 == 0 {
        return false;
    }
    if window.0 >= kind.min_width() {
        return false;
    }
    match lease {
        Some(lease) => !alive(lease.pid),
        None => managed,
    }
}

/// A job for the worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SizeJob {
    /// Resize the window and write this client's lease.
    Resize {
        session: String,
        width: u16,
        height: u16,
    },
    /// Release this client's lease, if it is still ours; `restore` also
    /// puts the window back to automatic sizing.
    Release { session: String, restore: bool },
    /// Put a window with a stale lease back to automatic sizing.
    Heal { session: String },
}

/// What a resize did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resized {
    pub session: String,
    pub size: (u16, u16),
    pub ok: bool,
}

/// The rmux arguments for a job, as one invocation (`;` separates the
/// commands). `Release` is preceded by a lease read, done by the worker.
pub fn job_arguments(job: &SizeJob, lease: Lease) -> Vec<String> {
    let commands: Vec<Vec<String>> = match job {
        SizeJob::Resize {
            session,
            width,
            height,
        } => {
            let target = terminal::pane_target(session);
            vec![
                vec![
                    "resize-window".into(),
                    "-t".into(),
                    target.clone(),
                    "-x".into(),
                    width.to_string(),
                    "-y".into(),
                    height.to_string(),
                ],
                vec![
                    "set-option".into(),
                    "-w".into(),
                    "-t".into(),
                    target,
                    LEASE_OPTION.into(),
                    lease.text(),
                ],
            ]
        }
        SizeJob::Release { session, restore } => {
            let target = terminal::pane_target(session);
            let mut commands = vec![vec![
                "set-option".into(),
                "-w".into(),
                "-u".into(),
                "-t".into(),
                target.clone(),
                LEASE_OPTION.into(),
            ]];
            if *restore {
                commands.extend(auto_size(&target));
            }
            commands
        }
        SizeJob::Heal { session } => auto_size(&terminal::pane_target(session)),
    };
    let mut arguments = Vec::new();
    for (index, command) in commands.into_iter().enumerate() {
        if index > 0 {
            arguments.push(";".into());
        }
        arguments.extend(command);
    }
    arguments
}

/// `resize-window -A` puts the window back to its own size; unsetting
/// `window-size` afterwards (in that order) brings automatic sizing back.
fn auto_size(target: &str) -> Vec<Vec<String>> {
    vec![
        vec![
            "resize-window".into(),
            "-A".into(),
            "-t".into(),
            target.to_owned(),
        ],
        vec![
            "set-option".into(),
            "-w".into(),
            "-u".into(),
            "-t".into(),
            target.to_owned(),
            "window-size".into(),
        ],
    ]
}

/// The longest one rmux call of a size job may take: the release at quit
/// runs on the event-loop thread, so a server that stops answering must
/// not freeze the quit (the preferences and the snapshot save after it).
const RMUX_DEADLINE: Duration = Duration::from_secs(2);

/// Runs one job now (the worker, and the release at quit), every rmux
/// call under `RMUX_DEADLINE`.
pub fn run_job(job: &SizeJob) -> bool {
    let lease = Lease::own();
    let rmux = |arguments: Vec<String>| {
        let argv = std::iter::once("rmux".to_owned())
            .chain(arguments)
            .collect::<Vec<_>>();
        crate::providers::run_capture(&argv, None, RMUX_DEADLINE)
    };
    if let SizeJob::Release { session, .. } = job {
        // Another client may have taken the session since: its lease stays.
        let Ok((_, current)) = rmux(vec![
            "display-message".into(),
            "-p".into(),
            "-t".into(),
            terminal::pane_target(session),
            format!("#{{{LEASE_OPTION}}}"),
        ]) else {
            return false;
        };
        if Lease::parse(&current) != Some(lease) {
            return false;
        }
    }
    rmux(job_arguments(job, lease)).is_ok_and(|(code, _)| code == 0)
}

/// The worker thread and its result channel.
pub struct SizeWorker {
    jobs: Sender<SizeJob>,
    done: Receiver<Resized>,
}

impl SizeWorker {
    pub fn spawn() -> Self {
        let (jobs, inbox) = mpsc::channel::<SizeJob>();
        let (report, done) = mpsc::channel();
        thread::Builder::new()
            .name("agk-size".into())
            .spawn(move || {
                while let Ok(job) = inbox.recv() {
                    let ok = run_job(&job);
                    if let SizeJob::Resize {
                        session,
                        width,
                        height,
                    } = job
                        && report
                            .send(Resized {
                                session,
                                size: (width, height),
                                ok,
                            })
                            .is_err()
                    {
                        break;
                    }
                }
            })
            .ok();
        Self { jobs, done }
    }

    pub fn send(&self, job: SizeJob) {
        let _ = self.jobs.send(job);
    }

    /// Resizes that finished since the last call; never blocks.
    pub fn finished(&self) -> Vec<Resized> {
        self.done.try_iter().collect()
    }
}

/// The lease this client holds: the session and the size it set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeldLease {
    pub session: String,
    pub size: (u16, u16),
    pub kind: PaneKind,
}

impl HeldLease {
    /// The release job for this lease.
    pub fn release(&self, typing_policy: bool) -> SizeJob {
        SizeJob::Release {
            session: self.session.clone(),
            restore: restore_needed(self.kind, self.size, true, typing_policy),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leases_parse_and_round_trip() {
        let lease = Lease {
            pid: 4242,
            started: 1_765_000_000,
        };
        assert_eq!(Lease::parse(&lease.text()), Some(lease));
        assert_eq!(Lease::parse(" 4242:1765000000\n"), Some(lease));
        assert_eq!(Lease::parse(""), None);
        assert_eq!(Lease::parse("0:1"), None);
        assert_eq!(Lease::parse("abc"), None);
        assert_eq!(Lease::own().pid, std::process::id());
        assert!(pid_alive(std::process::id()));
    }

    #[test]
    fn restore_needed_only_for_an_own_lease_under_the_floor() {
        assert!(restore_needed(PaneKind::Agent, (28, 22), true, true));
        assert!(!restore_needed(PaneKind::Agent, (104, 40), true, true));
        // A foreign lease never restores; neither does the `never` policy.
        assert!(!restore_needed(PaneKind::Agent, (28, 22), false, true));
        assert!(!restore_needed(PaneKind::Agent, (28, 22), true, false));
        // A shell's floor is 20 columns.
        assert!(!restore_needed(PaneKind::Shell, (28, 22), true, true));
        assert!(restore_needed(PaneKind::Shell, (16, 22), true, true));
    }

    #[test]
    fn heal_needed_only_for_stale_or_missing_leases_on_managed_agents() {
        let dead = |_| false;
        let alive = |_| true;
        let stale = Some(Lease {
            pid: 99_999,
            started: 1,
        });
        // A stale lease on an agent under the floor heals once.
        assert!(heal_needed(
            PaneKind::Agent,
            (28, 22),
            stale,
            true,
            true,
            false,
            dead
        ));
        assert!(!heal_needed(
            PaneKind::Agent,
            (28, 22),
            stale,
            true,
            true,
            true,
            dead
        ));
        // A live foreign lease is someone typing: never.
        assert!(!heal_needed(
            PaneKind::Agent,
            (28, 22),
            stale,
            true,
            true,
            false,
            alive
        ));
        // No lease: managed sessions only, never a window pinned outside AGK.
        assert!(heal_needed(
            PaneKind::Agent,
            (28, 22),
            None,
            true,
            true,
            false,
            dead
        ));
        assert!(!heal_needed(
            PaneKind::Agent,
            (28, 22),
            None,
            false,
            true,
            false,
            dead
        ));
        // The `never` policy, a wide window and a shell never heal.
        assert!(!heal_needed(
            PaneKind::Agent,
            (28, 22),
            stale,
            true,
            false,
            false,
            dead
        ));
        assert!(!heal_needed(
            PaneKind::Agent,
            (104, 40),
            stale,
            true,
            true,
            false,
            dead
        ));
        assert!(!heal_needed(
            PaneKind::Shell,
            (16, 22),
            stale,
            true,
            true,
            false,
            dead
        ));
    }

    #[test]
    fn resize_and_lease_leave_in_one_invocation() {
        let lease = Lease { pid: 7, started: 9 };
        let resize = job_arguments(
            &SizeJob::Resize {
                session: "claude-x".into(),
                width: 60,
                height: 25,
            },
            lease,
        );
        assert_eq!(
            resize.join(" "),
            "resize-window -t =claude-x: -x 60 -y 25 ; set-option -w -t =claude-x: @agk_typing 7:9"
        );
        let release = job_arguments(
            &SizeJob::Release {
                session: "claude-x".into(),
                restore: true,
            },
            lease,
        );
        assert_eq!(
            release.join(" "),
            "set-option -w -u -t =claude-x: @agk_typing ; resize-window -A -t =claude-x: ; \
             set-option -w -u -t =claude-x: window-size"
        );
        let keep = job_arguments(
            &SizeJob::Release {
                session: "claude-x".into(),
                restore: false,
            },
            lease,
        );
        assert_eq!(keep.join(" "), "set-option -w -u -t =claude-x: @agk_typing");
        let held = HeldLease {
            session: "claude-x".into(),
            size: (28, 22),
            kind: PaneKind::Agent,
        };
        assert_eq!(
            held.release(true),
            SizeJob::Release {
                session: "claude-x".into(),
                restore: true
            }
        );
    }
}
