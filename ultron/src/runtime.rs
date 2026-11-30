//! Locating the ONNX Runtime shared library.
//!
//! # The problem
//!
//! Ultron runs two ONNX models: the speech recogniser (`sherpa-onnx`) and
//! the text embedder (`ort`). Both need an ONNX Runtime, and the process
//! must use **one** runtime instance — two instances would each hold their
//! own allocator, thread pool and graph cache.
//!
//! Two link strategies would achieve that, but only one is clean:
//!
//! | `sherpa-onnx` | `ort`                | Outcome                          |
//! |---------------|----------------------|----------------------------------|
//! | `static`      | `static`             | Two copies bundled → duplicate symbols at link time |
//! | `static`      | `load-dynamic`       | The static copy is invisible to `ort`, which loads a *second* runtime |
//! | `shared`      | `load-dynamic`       | **One runtime, loaded twice by path** ✅ |
//!
//! With the `shared` feature, `sherpa-onnx-c-api.so` depends on
//! `libonnxruntime.so` and the dynamic loader resolves it from its own
//! directory (`$ORIGIN`). The `ort` crate, however, needs the *absolute*
//! path of the library, which it reads from the `ORT_DYLIB_PATH`
//! environment variable.
//!
//! So this module's job is small but essential: find the library that the
//! ASR runtime already uses and point `ort` at the very same file. The
//! loader keys loaded objects by their resolved path, so both models end up
//! in **one** runtime instance.
//!
//! # Where the library lives
//!
//! * Next to the executable — the portable bundle layout, and where the
//!   `sherpa-onnx` build script copies the DLLs on Windows.
//! * In the `sherpa-onnx` prebuilt cache under the cargo target directory,
//!   which is where the build script unpacks them on Linux.
//! * On the system loader path, if the distribution packages it.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The environment variable the `ort` crate reads to find the runtime.
pub const ORT_DYLIB_PATH_ENV: &str = "ORT_DYLIB_PATH";

/// The file names of the ONNX Runtime library, per platform.
#[cfg(target_os = "windows")]
const LIB_NAMES: &[&str] = &["onnxruntime.dll"];
#[cfg(target_os = "macos")]
const LIB_NAMES: &[&str] = &["libonnxruntime.dylib"];
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const LIB_NAMES: &[&str] = &["libonnxruntime.so"];

/// The directory that contains the running executable.
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// The candidate directories that may hold the runtime library.
fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    // 1. Next to the executable — the portable bundle, and where the
    //    `sherpa-onnx` build script copies the shared libraries on Windows.
    if let Some(dir) = exe_dir() {
        dirs.push(dir.clone());
        dirs.push(dir.join("lib"));
    }

    // 2. The cargo target directory, where the `sherpa-onnx` build script
    //    unpacks its prebuilt libraries on Linux/macOS.
    if let Ok(dir) = std::env::var("CARGO_TARGET_DIR") {
        let base = PathBuf::from(dir);
        dirs.push(base.clone());
        dirs.push(base.join("release"));
        dirs.push(base.join("debug"));
    }

    // 3. The `sherpa-onnx-prebuilt` cache, relative to the target
    //    directory. The exact version segment is unknown, so the directory
    //    is scanned.
    for base in dirs.clone() {
        let cache = base.join("sherpa-onnx-prebuilt");
        if let Ok(entries) = std::fs::read_dir(&cache) {
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            found.sort();
            for p in found {
                dirs.push(p.join("lib"));
            }
        }
    }

    dirs
}

/// Find the ONNX Runtime library, if it is anywhere obvious.
///
/// The search order is deterministic: the executable's own directory first,
/// then the cargo target directory, then the prebuilt cache.
pub fn find_runtime() -> Option<PathBuf> {
    for dir in candidate_dirs() {
        for name in LIB_NAMES {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Point `ort` at the shared ONNX Runtime library.
///
/// This is **idempotent** and safe to call from anywhere: the environment
/// variable is only set when it is not already set, so an explicit override
/// from the user always wins.
///
/// It must be called *before* the first `ort` API call, because the `ort`
/// crate reads the variable once, when it initialises.
pub fn ensure_ort_dylib_path() -> Option<PathBuf> {
    static ONCE: OnceLock<Option<PathBuf>> = OnceLock::new();
    ONCE.get_or_init(|| {
        // An explicit override always wins.
        if let Ok(existing) = std::env::var(ORT_DYLIB_PATH_ENV) {
            if !existing.is_empty() {
                let path = PathBuf::from(existing);
                if path.is_file() {
                    return Some(path);
                }
            }
        }

        let found = find_runtime()?;
        // Safety: this runs before any other thread touches the ONNX
        // Runtime, and the embedder is loaded during start-up.
        unsafe { std::env::set_var(ORT_DYLIB_PATH_ENV, &found) };
        Some(found)
    })
    .clone()
}

/// Whether the ONNX Runtime library can be found.
pub fn is_available() -> bool {
    ensure_ort_dylib_path().is_some()
}

/// A human-readable description of where the runtime was found, for the
/// diagnostics screen.
pub fn describe() -> String {
    match ensure_ort_dylib_path() {
        Some(p) => format!("{}", p.display()),
        None => "not installed".to_string(),
    }
}

/// The path of the runtime library that `ort` will load, if any.
pub fn runtime_path() -> Option<PathBuf> {
    ensure_ort_dylib_path()
}

/// Whether the given directory looks like it holds a runtime library.
pub fn dir_has_runtime(dir: &Path) -> bool {
    LIB_NAMES.iter().any(|n| dir.join(n).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_variable_name_is_the_one_ort_reads() {
        assert_eq!(ORT_DYLIB_PATH_ENV, "ORT_DYLIB_PATH");
    }

    #[test]
    fn the_candidate_search_never_panics() {
        // The search must be safe even when nothing is installed.
        let _ = find_runtime();
    }

    #[test]
    fn ensure_is_idempotent() {
        let a = ensure_ort_dylib_path();
        let b = ensure_ort_dylib_path();
        assert_eq!(a.is_some(), b.is_some());
        assert_eq!(a, b);
    }

    #[test]
    fn describing_an_absent_runtime_is_not_an_error() {
        // `describe` must always return something printable.
        assert!(!describe().is_empty());
    }
}
