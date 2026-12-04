"""Single-instance locking for the launcher and the audio bridge.

Ultron must never run two launchers or two bridges on one machine: two
bridges would open the microphone twice, and two launchers would race to
start the same container.

The lock has two layers:

1. **An operating-system file lock.** This is the authority. The kernel
   releases it when the owning process dies, however it dies — a crash,
   a `kill -9`, or a closed laptop lid. There is no stale lock to clean
   up by hand.
2. **Ownership metadata** (pid + process start time) written into the
   lock file. This is *diagnostic only*. It tells a human which process
   holds the lock, and it lets the code notice that the recorded pid was
   reused by an unrelated process (which happens after a reboot or a
   long uptime).

The metadata is deliberately **not** used to decide whether to take the
lock: a pid alone is not proof of ownership, and killing a process
because a pid file says so would be exactly the "kill an arbitrary
process" bug that must not happen. The lock file is never used to kill
anything.

Platform support
----------------
* Windows: `msvcrt.locking` with `LK_NBLCK`.
* POSIX: `fcntl.flock` with `LOCK_EX | LOCK_NB`.

Both are advisory, whole-file locks that are released automatically when
the file handle is closed — including when the process dies. The
Windows implementation locks byte 0 of the file, so the file must be at
least one byte long.
"""

from __future__ import annotations

import errno
import json
import os
import platform
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

IS_WINDOWS = os.name == "nt"


class LockError(Exception):
    """The lock could not be acquired."""


@dataclass
class LockOwner:
    """Who holds a lock, according to the metadata in the lock file."""

    pid: int | None
    start_time: float | None
    created_at: float | None
    role: str | None
    raw: dict[str, Any]

    @property
    def known(self) -> bool:
        """Whether the metadata carries a usable pid."""
        return isinstance(self.pid, int) and self.pid > 0

    def describe(self) -> str:
        """A human-readable description of the owner."""
        if not self.known:
            return "an unknown process"
        return f"pid {self.pid}"


def _process_start_time(pid: int) -> float | None:
    """The start time of a process, as a POSIX timestamp.

    The start time — not just the pid — is what makes the identity
    check sound: a pid is reused after a reboot, but a pid *plus* its
    start time identifies one specific process run.
    """
    if IS_WINDOWS:
        return _windows_start_time(pid)
    return _posix_start_time(pid)


def _windows_start_time(pid: int) -> float | None:
    """The creation time of a Windows process, via `GetProcessTimes`."""
    try:
        import ctypes
        from ctypes import wintypes
    except ImportError:  # pragma: no cover - Windows always has ctypes
        return None

    PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
    FILETIME = wintypes.FILETIME

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if not handle:
        return None
    try:
        creation = FILETIME()
        exit_time = FILETIME()
        kernel = FILETIME()
        user = FILETIME()
        ok = kernel32.GetProcessTimes(
            handle,
            ctypes.byref(creation),
            ctypes.byref(exit_time),
            ctypes.byref(kernel),
            ctypes.byref(user),
        )
        if not ok:
            return None
        # FILETIME counts 100-nanosecond intervals since 1601-01-01.
        ticks = (creation.dwHighDateTime << 32) | creation.dwLowDateTime
        epoch = 11644473600.0  # seconds between 1601 and 1970
        return ticks / 10_000_000.0 - epoch
    finally:
        kernel32.CloseHandle(handle)


def _posix_start_time(pid: int) -> float | None:
    """The start time of a POSIX process, from `/proc`."""
    try:
        with open(f"/proc/{pid}/stat", "rb") as handle:
            fields = handle.read().rsplit(b")", 1)[1].split()
        # After the comm field: state(3) ppid(4) ... starttime(22)
        return float(fields[19]) / os.sysconf("SC_CLK_TCK")
    except (OSError, IndexError, ValueError):
        return None


def process_alive(pid: int) -> bool:
    """Whether a process with this pid currently exists."""
    if pid <= 0:
        return False
    if IS_WINDOWS:
        try:
            import ctypes

            PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
            kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
            handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
            if not handle:
                # The process does not exist, or it is inaccessible. Either
                # way it cannot be the owner of a lock we care about.
                return False
            kernel32.CloseHandle(handle)
            return True
        except Exception:  # pragma: no cover - defensive
            return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        # It exists, we just may not signal it.
        return True
    except OSError:
        return False
    return True


def read_owner(path: Path) -> LockOwner | None:
    """Read the ownership metadata of a lock file, if it has any."""
    try:
        text = path.read_text(encoding="utf-8").strip()
    except (OSError, UnicodeDecodeError):
        return None
    if not text:
        return None
    try:
        data = json.loads(text)
    except ValueError:
        return None
    if not isinstance(data, dict):
        return None
    pid = data.get("pid")
    start = data.get("start_time")
    created = data.get("created_at")
    role = data.get("role")
    return LockOwner(
        pid=pid if isinstance(pid, int) else None,
        start_time=start if isinstance(start, (int, float)) else None,
        created_at=created if isinstance(created, (int, float)) else None,
        role=role if isinstance(role, str) else None,
        raw=data,
    )


def owner_matches(owner: LockOwner | None) -> bool:
    """Whether the recorded owner is still the process that took the lock.

    This is a *diagnostic* check. It never grants permission to kill a
    process; it only explains to a human who holds the lock.
    """
    if owner is None or not owner.known:
        return False
    if not process_alive(owner.pid or -1):
        return False
    if owner.start_time is None:
        # Without a start time the pid alone is weak evidence, but the
        # operating-system lock is still the authority.
        return True
    current = _process_start_time(owner.pid or -1)
    if current is None:
        return True
    # A restart of the same pid is a different process.
    return abs(current - owner.start_time) < 1.0


class FileLock:
    """An exclusive, process-scoped lock on a file.

    Usage::

        with FileLock(path, role="bridge"):
            ...  # only one process at a time gets here
    """

    def __init__(self, path: Path, role: str = "ultron") -> None:
        self.path = Path(path)
        self.role = role
        self._handle = None
        self._acquired = False

    # -- internals ---------------------------------------------------------

    def _open(self):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        # The lock file must exist before it is locked, and it must be at
        # least one byte long on Windows, because `msvcrt.locking` locks a
        # byte range starting at the current file position.
        if not self.path.exists():
            try:
                with self.path.open("xb") as handle:
                    handle.write(b" ")
            except FileExistsError:
                pass
        return open(self.path, "r+b")

    def _try_lock(self, handle) -> bool:
        """Try to take the OS lock. Returns False when it is held."""
        if IS_WINDOWS:
            import msvcrt

            handle.seek(0)
            try:
                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            except OSError as exc:
                if exc.errno in (errno.EACCES, errno.EAGAIN, errno.EDEADLOCK):
                    return False
                raise
            return True

        import fcntl

        try:
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            if exc.errno in (errno.EACCES, errno.EAGAIN):
                return False
            raise
        return True

    def _unlock(self, handle) -> None:
        try:
            if IS_WINDOWS:
                import msvcrt

                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                import fcntl

                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
        except OSError:
            # The lock is released when the handle closes anyway.
            pass

    def _write_metadata(self, handle) -> None:
        """Record the owner. Best effort — the OS lock is the authority."""
        payload = {
            "pid": os.getpid(),
            "start_time": _process_start_time(os.getpid()),
            "created_at": time.time(),
            "role": self.role,
            "platform": platform.platform(),
        }
        try:
            handle.seek(0)
            handle.truncate(0)
            handle.write(json.dumps(payload).encode("utf-8")[:400])
            handle.flush()
            os.fsync(handle.fileno())
        except OSError:
            pass

    # -- public API --------------------------------------------------------

    def acquire(self) -> None:
        """Take the lock or raise [`LockError`]."""
        handle = self._open()
        try:
            if not self._try_lock(handle):
                owner = read_owner(self.path)
                raise LockError(self._describe_conflict(owner))
        except Exception:
            handle.close()
            raise
        self._handle = handle
        self._acquired = True
        self._write_metadata(handle)

    def _describe_conflict(self, owner: LockOwner | None) -> str:
        if owner is None:
            return f"{self.path} is already locked by another process"
        if owner_matches(owner):
            return (
                f"{self.path} is already held by {owner.describe()}"
                f" (role={owner.role or 'unknown'})"
            )
        return (
            f"{self.path} is already held by {owner.describe()}"
            f" (role={owner.role or 'unknown'}),"
            " but that process is no longer running"
        )

    def release(self) -> None:
        """Release the lock. Safe to call more than once."""
        if self._handle is None:
            return
        handle, self._handle = self._handle, None
        self._acquired = False
        try:
            self._unlock(handle)
        finally:
            handle.close()

    @property
    def acquired(self) -> bool:
        """Whether this object currently holds the lock."""
        return self._acquired

    def __enter__(self) -> "FileLock":
        self.acquire()
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.release()


def try_lock(path: Path, role: str = "ultron") -> tuple[FileLock | None, LockOwner | None]:
    """Try to take a lock.

    Returns `(lock, None)` when the lock was taken and `(None, owner)`
    when it is held by somebody else. The caller owns the lock and must
    release it.
    """
    lock = FileLock(path, role=role)
    try:
        lock.acquire()
    except LockError:
        return None, read_owner(Path(path))
    return lock, None


def is_locked(path: Path) -> bool:
    """Whether a lock file is currently held by any process."""
    probe = FileLock(Path(path))
    handle = probe._open()
    try:
        return not probe._try_lock(handle)
    finally:
        handle.close()
