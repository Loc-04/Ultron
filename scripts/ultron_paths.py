"""Shared filesystem layout for the Python side of Ultron.

Every path the Python launcher, CLI and audio bridge use is resolved here,
so there is exactly one answer to "where does that file live?".

The layout mirrors the Rust side (`ultron/src/paths.rs`):

    <data dir>/runtime-token     the bearer token for the HTTP/WS service
    <data dir>/runtime/          lock files, pid files, logs

The data directory is `ULTRON_HOME` when that variable is set, and
`<repo>/data` otherwise. `ULTRON_HOME` is deliberately **not** forwarded to
the Docker container: inside the container the data directory is the mounted
`/data`, and the launcher must not overwrite that with a Windows path.
"""

from __future__ import annotations

import os
from pathlib import Path

# Repository root — the parent of the `scripts` directory.
REPO_ROOT = Path(__file__).resolve().parents[1]

# The default port of the Rust service. `ULTRON_PORT` overrides it.
DEFAULT_PORT = 4760

# Environment variables shared with the Rust service.
PORT_ENV = "ULTRON_PORT"
TOKEN_ENV = "ULTRON_TOKEN"
UI_URL_ENV = "ULTRON_UI_URL"

# The token file lives next to the models and the database.
TOKEN_FILENAME = "runtime-token"

# The sub-directory holding runtime state (locks, pids, logs).
RUNTIME_DIRNAME = "runtime"


def data_dir() -> Path:
    """Resolve the Ultron data directory without creating it."""
    override = os.environ.get("ULTRON_HOME")
    if override:
        return Path(override)
    return REPO_ROOT / "data"


def runtime_dir() -> Path:
    """The directory holding locks, pid files and logs."""
    return data_dir() / RUNTIME_DIRNAME


def token_path() -> Path:
    """The file that persists the bearer token."""
    return data_dir() / TOKEN_FILENAME


def launcher_lock_path() -> Path:
    """The lock that guarantees a single launcher instance."""
    return runtime_dir() / "launcher.lock"


def bridge_lock_path() -> Path:
    """The lock that guarantees a single audio bridge instance."""
    return runtime_dir() / "bridge.lock"


def bridge_pid_path() -> Path:
    """The pid file of the audio bridge started by the launcher."""
    return runtime_dir() / "bridge.pid"


def log_dir() -> Path:
    """The directory holding the launcher and bridge logs."""
    return runtime_dir() / "logs"


def ensure_dir(path: Path) -> Path:
    """Create a directory (and its parents) if it does not exist yet."""
    path.mkdir(parents=True, exist_ok=True)
    return path


def default_port() -> int:
    """The port of the Rust service, honouring `ULTRON_PORT`."""
    raw = os.environ.get(PORT_ENV)
    if raw:
        try:
            value = int(raw)
        except ValueError:
            return DEFAULT_PORT
        if 1 <= value <= 65535:
            return value
    return DEFAULT_PORT


def default_host() -> str:
    """The host of the Rust service. Loopback only, by design."""
    return os.environ.get("ULTRON_HOST", "127.0.0.1")


def default_ui_url(port: int | None = None) -> str:
    """The URL that is opened in the browser when a wake event arrives."""
    override = os.environ.get(UI_URL_ENV)
    if override:
        return override
    return f"http://{default_host()}:{port or default_port()}/"
