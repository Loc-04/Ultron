//! Path resolution — the single source of truth for *where things live*.
//!
//! # The problem this solves
//!
//! The product must contain **no absolute path to any machine-specific
//! location**. Everything it reads or writes hangs off one *data directory*,
//! which is resolved in this order:
//!
//! 1. `--data-dir <path>` — an explicit command-line override.
//! 2. `ULTRON_HOME` — an environment override, used by the Docker tooling.
//! 3. A `.ultron-portable` marker file sitting next to the executable — the
//!    **portable mode**. The data directory *is* the executable's directory,
//!    so copying the folder copies everything, including the database.
//! 4. `%LOCALAPPDATA%\Ultron` (or the XDG equivalent) — the default.
//!
//! # Why the working directory is not an anchor
//!
//! Windows launches an application with the current working directory set to
//! wherever the user happened to double-click from (`Downloads\`, the desktop,
//! a File Explorer window). Anything resolved relative to the CWD therefore
//! breaks the moment the bundle is unpacked elsewhere. The executable's own
//! directory is the only stable anchor, and it is used *only* for the portable
//! marker.
//!
//! The model directory is resolved separately (see [`crate::config::locate_model`])
//! because a bundled release keeps `models/` next to the executable while an
//! installed copy keeps them in the shared local-app-data folder.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The marker file that switches the app into portable mode.
pub const PORTABLE_MARKER: &str = ".ultron-portable";

/// The environment variable that overrides the data directory.
pub const HOME_ENV: &str = "ULTRON_HOME";

/// The directory that contains the running executable.
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// The command-line `--data-dir` override, set once at startup.
///
/// This is a process-wide global because the CLI parses its arguments before
/// any subsystem is constructed, and every subsystem needs to agree on the
/// data directory.
static CLI_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Install the `--data-dir` override. Must be called before anything
/// resolves a path. Calling it twice is a no-op, the first value wins.
pub fn set_cli_data_dir(path: Option<PathBuf>) {
    if let Some(p) = path {
        let _ = CLI_DATA_DIR.set(p);
    }
}

/// The `--data-dir` override, if one was installed.
pub fn cli_data_dir() -> Option<&'static Path> {
    CLI_DATA_DIR.get().map(|p| p.as_path())
}

/// The `ULTRON_HOME` environment override, if it is set and non-empty.
pub fn env_data_dir() -> Option<PathBuf> {
    std::env::var_os(HOME_ENV)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// Whether the executable's directory is in portable mode.
pub fn is_portable() -> bool {
    exe_dir()
        .map(|d| d.join(PORTABLE_MARKER).exists())
        .unwrap_or(false)
}

/// The default data directory: `%LOCALAPPDATA%\Ultron` on Windows,
/// `$XDG_DATA_HOME/Ultron` (or `~/.local/share/Ultron`) elsewhere.
pub fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Ultron")
}

/// Resolve the data directory **without** creating it.
///
/// The precedence is: `--data-dir` → `ULTRON_HOME` → portable marker →
/// platform default.
pub fn resolve_data_dir() -> PathBuf {
    if let Some(p) = cli_data_dir() {
        return p.to_path_buf();
    }
    if let Some(p) = env_data_dir() {
        return p;
    }
    if is_portable() {
        if let Some(dir) = exe_dir() {
            return dir;
        }
    }
    default_data_dir()
}

/// Resolve the data directory, creating it if it does not exist yet.
pub fn data_dir() -> PathBuf {
    let dir = resolve_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The path of the SQLite database.
pub fn database_path() -> PathBuf {
    data_dir().join("ultron.db")
}

/// The path of the SQLite database with an explicit override.
pub fn database_path_in(dir: &Path) -> PathBuf {
    dir.join("ultron.db")
}

/// The directory the offline models live in.
///
/// The models are *large* and are therefore kept next to the executable in a
/// portable bundle, and in the shared local-app-data folder for an installed
/// copy. This helper only reports the canonical location; the actual
/// resolution (with its fallback chain) lives in `config::locate_model`.
pub fn models_dir() -> PathBuf {
    data_dir().join("models")
}

/// The path of the settings file.
pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

/// A human-readable description of where things live, used by `--stats` and
/// by the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// The resolved data directory.
    pub data_dir: PathBuf,
    /// The resolved database path.
    pub database: PathBuf,
    /// The resolved models directory.
    pub models: PathBuf,
    /// Whether portable mode is active.
    pub portable: bool,
    /// Which rule decided the data directory.
    pub origin: &'static str,
}

/// Describe the resolved layout without touching the filesystem.
pub fn describe() -> Layout {
    let portable = is_portable();
    let origin = if cli_data_dir().is_some() {
        "--data-dir"
    } else if env_data_dir().is_some() {
        HOME_ENV
    } else if portable {
        "portable"
    } else {
        "default"
    };
    let data_dir = resolve_data_dir();
    Layout {
        database: data_dir.join("ultron.db"),
        models: data_dir.join("models"),
        data_dir,
        portable,
        origin,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_marker_constant_is_the_documented_name() {
        assert_eq!(PORTABLE_MARKER, ".ultron-portable");
        assert_eq!(HOME_ENV, "ULTRON_HOME");
    }

    #[test]
    fn database_path_is_inside_the_data_dir() {
        let dir = PathBuf::from("/tmp/ultron-test-data");
        assert_eq!(
            database_path_in(&dir),
            dir.join("ultron.db"),
            "the database must live directly inside the data directory"
        );
    }

    #[test]
    fn describe_reports_an_origin() {
        let layout = describe();
        assert!(
            ["--data-dir", HOME_ENV, "portable", "default"].contains(&layout.origin),
            "unexpected origin: {}",
            layout.origin
        );
        assert_eq!(layout.database.parent(), Some(layout.data_dir.as_path()));
        assert_eq!(layout.models.parent(), Some(layout.data_dir.as_path()));
    }

    #[test]
    fn default_data_dir_ends_with_ultron() {
        let dir = default_data_dir();
        assert_eq!(
            dir.file_name().and_then(|s| s.to_str()),
            Some("Ultron"),
            "the default data directory must be named Ultron"
        );
    }

    #[test]
    fn resolve_data_dir_never_returns_an_empty_path() {
        let dir = resolve_data_dir();
        assert!(!dir.as_os_str().is_empty());
    }
}
