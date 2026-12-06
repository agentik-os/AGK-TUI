//! The instant first frame (STEP3-SPEC §8): the last registry snapshot,
//! saved on the job runner and read once before the screen exists.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::data::RegistrySnapshot;

pub const VERSION: u32 = 2;
/// A snapshot older than this is not shown.
pub const MAX_AGE: f64 = 24.0 * 3_600.0;
/// Snapshot saves are at most this often, plus one when AGK quits.
pub const SAVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CachedSnapshot {
    pub version: u32,
    pub saved_at: f64,
    pub environment: String,
    pub host: String,
    #[serde(default)]
    pub selected_id: Option<String>,
    pub snapshot: RegistrySnapshot,
}

impl CachedSnapshot {
    /// What is saved: the registry rows without warnings (pane facts,
    /// branches, the Library and the archive are never saved).
    pub fn new(
        snapshot: &RegistrySnapshot,
        environment: &str,
        host: &str,
        selected_id: Option<String>,
        saved_at: f64,
    ) -> Self {
        let mut snapshot = snapshot.clone();
        snapshot.warnings.clear();
        Self {
            version: VERSION,
            saved_at,
            environment: environment.to_owned(),
            host: host.to_owned(),
            selected_id,
            snapshot,
        }
    }
}

/// `~/.agentik/agk-tui/snapshot-{environment}.json`.
pub fn path_for(home: &Path, environment: &str) -> PathBuf {
    let safe = environment
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    home.join(".agentik/agk-tui")
        .join(format!("snapshot-{safe}.json"))
}

/// Reads the cached snapshot. `Ok(None)` for a missing, foreign, wrong
/// version or stale file; `Err` for a corrupt one, so the caller can log it.
pub fn load(path: &Path, environment: &str, now: f64) -> Result<Option<CachedSnapshot>, String> {
    let text = match fs::read(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    let cached: CachedSnapshot = serde_json::from_slice(&text)
        .map_err(|error| format!("parse {}: {error}", path.display()))?;
    let fresh = cached.saved_at.is_finite() && now - cached.saved_at <= MAX_AGE;
    if cached.version != VERSION || cached.environment != environment || !fresh {
        return Ok(None);
    }
    Ok(Some(cached))
}

/// Writes the snapshot: directory 0700, file 0600, a temporary file renamed
/// into place, no fsync (it is a cache).
pub fn save(path: &Path, cached: &CachedSnapshot) -> io::Result<()> {
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(directory, fs::Permissions::from_mode(0o700));
    }
    let bytes = serde_json::to_vec(cached).map_err(io::Error::other)?;
    let temporary = directory.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "snapshot".into()),
        std::process::id()
    ));
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&bytes)?;
    }
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// When to queue a snapshot save: after an applied refresh that changed the
/// snapshot, at most once per `SAVE_INTERVAL`.
pub fn save_due(
    changed: bool,
    last_save: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    changed && last_save.is_none_or(|at| now.duration_since(at) >= SAVE_INTERVAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Step 4 bumped the version: a step-3 cache (rows with `discord ·
    /// synced` statuses and no source) is discarded, never drawn.
    #[test]
    fn a_version_1_cache_is_discarded() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("snapshot.json");
        let mut cached =
            CachedSnapshot::new(&RegistrySnapshot::default(), "x", "OLED", None, 100.0);
        save(&path, &cached).unwrap();
        assert!(load(&path, "x", 110.0).unwrap().is_some());
        assert_eq!(VERSION, 2);
        cached.version = 1;
        save(&path, &cached).unwrap();
        assert!(load(&path, "x", 110.0).unwrap().is_none());
    }
}
