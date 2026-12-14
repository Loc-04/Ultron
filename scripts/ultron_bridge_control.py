"""Control of the background audio bridge, and the browser wake behaviour.

The bridge is a **child process** of the launcher: it opens the
microphone and holds the websocket open. The launcher supervises it and
restarts it when it dies.

Single instance
---------------
The bridge takes an exclusive lock on `<data dir>/runtime/bridge.lock`
before it opens the microphone. A second bridge therefore cannot open
the same device, even if the launcher is started twice.

The browser
-----------
The browser is opened **only** when a wake event arrives. Repeated wake
events must not pile up tabs, so the opener keeps a short "already
opened" window and reuses a browser window when one is already showing
the UI.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

from ultron_lock import FileLock, read_owner
from ultron_paths import (
    bridge_lock_path,
    bridge_pid_path,
    ensure_dir,
    log_dir,
    runtime_dir,
)

#: How long a browser tab is considered "recently opened", in seconds.
#: A second wake inside this window does not open a new tab.
BROWSER_REUSE_SECONDS = 10.0

#: The name of the bridge process, used in messages and in the lock file.
BRIDGE_ROLE = "ultron-bridge"


class BridgeControlError(Exception):
    """The bridge could not be controlled."""


# --- Status -----------------------------------------------------------------


def bridge_status() -> dict[str, Any]:
    """A description of the bridge's state."""
    status: dict[str, Any] = {
        "running": False,
        "pid": None,
        "role": BRIDGE_ROLE,
        "lock_path": str(bridge_lock_path()),
        "pid_path": str(bridge_pid_path()),
    }
    owner = read_owner(bridge_lock_path())
    if owner is not None:
        status["owner"] = owner.raw
        status["pid"] = owner.pid
    pid_file = bridge_pid_path()
    if pid_file.exists():
        try:
            pid = int(pid_file.read_text(encoding="utf-8").strip())
            status["pid"] = pid
        except (OSError, ValueError):
            pass
    status["running"] = _bridge_running(status.get("pid"))
    return status


def _bridge_running(pid: Any) -> bool:
    from ultron_lock import process_alive

    if not isinstance(pid, int) or pid <= 0:
        return False
    return process_alive(pid)


# --- Starting and stopping --------------------------------------------------


def bridge_command(
    host: str,
    port: int,
    token: str,
    device: int | None = None,
    sample_rate: int | None = None,
    metrics_path: Path | None = None,
    ui_url: str = "",
) -> list[str]:
    """The command that starts the bridge as a separate process.

    The bridge owns the wake → browser step: it is the process that
    receives the wake event, so it opens the UI itself and the launcher
    does not need a second watcher.
    """
    args = [
        sys.executable,
        str(Path(__file__).resolve().parent / "ultron_bridge_main.py"),
        "--host",
        host,
        "--port",
        str(port),
        "--token",
        token,
    ]
    if ui_url:
        args += ["--ui-url", ui_url]
    else:
        args.append("--no-browser")
    if device is not None:
        args += ["--device", str(device)]
    if sample_rate is not None:
        args += ["--sample-rate", str(sample_rate)]
    if metrics_path is not None:
        args += ["--metrics", str(metrics_path)]
    return args


def start_bridge(
    host: str,
    port: int,
    token: str,
    device: int | None = None,
    sample_rate: int | None = None,
    metrics_path: Path | None = None,
    ui_url: str = "",
    wait: float = 5.0,
) -> int:
    """Start the bridge in the background and return its pid.

    Raises [`BridgeControlError`] when a bridge is already running — the
    caller decides whether that is an error or a no-op.
    """
    ensure_dir(runtime_dir())
    ensure_dir(log_dir())

    existing = bridge_status()
    if existing.get("running"):
        raise BridgeControlError(
            f"the audio bridge is already running (pid {existing.get('pid')})"
        )

    args = bridge_command(host, port, token, device, sample_rate, metrics_path, ui_url)
    stdout_path = log_dir() / "bridge.log"
    try:
        handle = open(stdout_path, "a", encoding="utf-8")
    except OSError:
        handle = subprocess.DEVNULL  # type: ignore[assignment]

    env = dict(os.environ)
    env["PYTHONUNBUFFERED"] = "1"
    try:
        creation_flags = 0
        if os.name == "nt":
            # The bridge must survive the launcher. Without this flag the
            # child is killed when the parent's console closes.
            creation_flags = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
        process = subprocess.Popen(  # noqa: S603 - a fixed argument list, no shell
            args,
            stdout=handle,
            stderr=subprocess.STDOUT,
            stdin=subprocess.DEVNULL,
            env=env,
            creationflags=creation_flags,
        )
    except OSError as exc:
        raise BridgeControlError(f"could not start the audio bridge: {exc}") from exc

    try:
        bridge_pid_path().write_text(str(process.pid), encoding="utf-8")
    except OSError:
        pass

    # Wait for the bridge to either take its lock or die.
    deadline = time.monotonic() + wait
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise BridgeControlError(
                f"the audio bridge exited immediately (code {process.returncode});"
                f" see {stdout_path}"
            )
        owner = read_owner(bridge_lock_path())
        if owner is not None and owner.pid == process.pid:
            return process.pid
        time.sleep(0.1)

    raise BridgeControlError(
        f"the audio bridge did not report itself within {wait:.0f}s;"
        f" see {stdout_path}"
    )


def stop_bridge(timeout: float = 10.0) -> dict[str, Any]:
    """Stop the background bridge.

    Only the bridge that Ultron itself started is stopped: the pid is
    read from the pid file **and** cross-checked against the lock owner.
    A process that merely happens to have the same pid is never touched.
    """
    result: dict[str, Any] = {"stopped": False, "pid": None}
    owner = read_owner(bridge_lock_path())
    pid_file = bridge_pid_path()
    pid: int | None = owner.pid if owner else None
    if pid is None and pid_file.exists():
        try:
            pid = int(pid_file.read_text(encoding="utf-8").strip())
        except (OSError, ValueError):
            pid = None
    result["pid"] = pid
    if pid is None:
        return result

    # Only stop the process that actually holds the lock. If the pid was
    # reused by an unrelated process, the lock owner will not match.
    from ultron_lock import owner_matches

    if owner is not None and not owner_matches(owner):
        result["reason"] = "the recorded owner is no longer the running process"
        return result

    if not _terminate(pid, timeout=timeout):
        result["reason"] = "the bridge did not exit in time"
        return result

    result["stopped"] = True
    try:
        pid_file.unlink()
    except OSError:
        pass
    return result


def _terminate(pid: int, timeout: float = 10.0) -> bool:
    """Ask a process to exit, then insist."""
    from ultron_lock import process_alive

    if not process_alive(pid):
        return True
    try:
        if os.name == "nt":
            subprocess.run(  # noqa: S603 - fixed argument list, no shell
                ["taskkill", "/PID", str(pid), "/T", "/F"],
                capture_output=True,
                timeout=timeout,
                check=False,
            )
        else:
            os.kill(pid, 15)  # SIGTERM
    except (OSError, subprocess.SubprocessError):
        return not process_alive(pid)

    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not process_alive(pid):
            return True
        time.sleep(0.2)

    if process_alive(pid):
        try:
            if os.name == "nt":
                subprocess.run(  # noqa: S603
                    ["taskkill", "/PID", str(pid), "/T", "/F"],
                    capture_output=True,
                    timeout=timeout,
                    check=False,
                )
            else:
                os.kill(pid, 9)  # SIGKILL
        except (OSError, subprocess.SubprocessError):
            pass
        time.sleep(0.5)
    return not process_alive(pid)


# --- The browser ------------------------------------------------------------


class BrowserOpener:
    """Opens the UI in the browser, without piling up tabs.

    A wake event opens the UI. A second wake inside
    `BROWSER_REUSE_SECONDS` does *not* open a second tab; the existing
    window is reused instead.
    """

    def __init__(self, url: str, reuse_seconds: float = BROWSER_REUSE_SECONDS, url_factory=None) -> None:
        self.url = url
        self._url_factory = url_factory
        self.reuse_seconds = reuse_seconds
        self._last_open = 0.0
        self._opened = False

    @property
    def opened(self) -> bool:
        """Whether a tab has been opened by this object."""
        return self._opened

    def should_open(self) -> bool:
        """Whether a wake event should open a tab right now."""
        if not self._opened:
            return True
        return (time.monotonic() - self._last_open) > self.reuse_seconds

    def open(self, force: bool = False) -> bool:
        """Open the UI. Returns whether a tab was actually opened."""
        if not force and not self.should_open():
            return False
        url = self._url_factory() if self._url_factory else self.url
        opened = _open_url(url)
        if not opened:
            return False
        self._last_open = time.monotonic()
        self._opened = True
        return opened


def _open_url(url: str) -> bool:
    """Open a URL in the default browser."""
    if not url:
        return False
    try:
        if os.name == "nt":
            os.startfile(url)  # noqa: S606 - the platform's default handler
            return True
        opener = shutil.which("xdg-open") or shutil.which("open")
        if not opener:
            return False
        subprocess.Popen(  # noqa: S603 - a fixed argument list, no shell
            [opener, url],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        return True
    except OSError:
        return False


def acquire_bridge_lock(role: str = BRIDGE_ROLE) -> FileLock:
    """Take the exclusive bridge lock, raising `LockError` when taken."""
    lock = FileLock(bridge_lock_path(), role=role)
    lock.acquire()
    return lock


__all__ = [
    "BRIDGE_ROLE",
    "BROWSER_REUSE_SECONDS",
    "BridgeControlError",
    "BrowserOpener",
    "acquire_bridge_lock",
    "bridge_command",
    "bridge_status",
    "start_bridge",
    "stop_bridge",
]
