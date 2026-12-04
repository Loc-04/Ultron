"""The bearer token that protects the local Ultron service.

The token is a random 256-bit string. It is created once, persisted in
`<data dir>/runtime-token` and handed to the Rust service through the
`ULTRON_TOKEN` environment variable, so the Python side and the Rust side
always agree.

The file is written with restrictive permissions where the platform allows
it (POSIX `0600`). On Windows the ACL of the user's profile directory is
already restrictive enough, and the file lives next to the database, which
has the same exposure.
"""

from __future__ import annotations

import os
import secrets
import threading
from pathlib import Path

from ultron_paths import TOKEN_ENV, ensure_dir, token_path

_LOCK = threading.Lock()


class TokenError(Exception):
    """The token could not be created or read."""


def _generate() -> str:
    return secrets.token_urlsafe(32)


def read_token() -> str | None:
    """Read the persisted token, or `None` when there is none.

    A file that exists but is empty or whitespace is treated as *absent*,
    because an empty token would make the service unauthenticated.
    """
    try:
        text = token_path().read_text(encoding="utf-8").strip()
    except FileNotFoundError:
        return None
    except OSError:
        return None
    return text or None


def ensure_token() -> str:
    """Return the persisted token, creating it when it does not exist.

    The creation is race-safe: two processes that call this at the same
    time end up with the *same* token, because the loser of the race
    re-reads the file the winner just wrote.
    """
    with _LOCK:
        existing = read_token()
        if existing:
            return existing

        path = token_path()
        ensure_dir(path.parent)
        candidate = _generate()
        try:
            # `x` fails when the file exists, which is the atomic part.
            with path.open("x", encoding="utf-8") as handle:
                handle.write(candidate)
        except FileExistsError:
            # Somebody else won the race; use their token.
            existing = read_token()
            if existing:
                return existing
            raise TokenError(
                f"{path} exists but holds no token; delete the file and retry"
            )
        except OSError as exc:
            raise TokenError(f"could not write the token to {path}: {exc}") from exc

        try:
            os.chmod(path, 0o600)
        except OSError:
            # Not every filesystem supports POSIX modes. The token still
            # works; it is just not additionally protected by them.
            pass
        return candidate


def token_from_env() -> str | None:
    """The token from the environment, when it is set."""
    value = os.environ.get(TOKEN_ENV)
    return value.strip() if value else None


def resolve_token() -> str:
    """The token to use for talking to the service.

    The environment wins (`ULTRON_TOKEN`), because the launcher passes the
    token it already has to the Rust service. Without it, the persisted
    token is created and returned.
    """
    from_env = token_from_env()
    if from_env:
        return from_env
    return ensure_token()


def redact(text: str) -> str:
    """Hide a token in a log line."""
    if not text:
        return text
    return f"{text[:4]}…{text[-4:]}" if len(text) > 12 else "…"


def token_path_for_display() -> Path:
    """The path of the token file, for status output."""
    return token_path()
