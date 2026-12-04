"""The Ultron launcher: start everything, then wait for the claps.

The launcher is the *only* thing the user starts. It:

1. takes the single-instance lock (a second launcher refuses to run);
2. makes sure Docker Desktop is up and the runtime image exists;
3. starts the `server` compose service with the token and the port;
4. starts the background audio bridge, which owns the microphone;
5. prints `WAITING_FOR_CLAPS` and then **supervises**: it keeps the
   bridge alive and it opens the browser the first time a wake event
   arrives.

The launcher is a *supervisor*, not a daemon: it stays in the foreground
so the user can see what it is doing and stop it with Ctrl+C. A second
launcher therefore must not start another copy of anything, and it says
so instead of fighting over the microphone.
"""

from __future__ import annotations

import json
import os
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from ultron_bridge_control import (
    BridgeControlError,
    BrowserOpener,
    bridge_status,
    start_bridge,
)
from ultron_client import ServiceClient, ServiceError, build_client
from ultron_docker import (
    DockerError,
    SERVICE_NAME,
    ensure_image,
    service_running,
    start_docker_desktop,
    up_server,
    wait_for_service,
)
from ultron_lock import FileLock, LockError
from ultron_paths import (
    default_host,
    default_port,
    default_ui_url,
    ensure_dir,
    launcher_lock_path,
    log_dir,
    runtime_dir,
)
from ultron_token import ensure_token, redact

#: The exact line the launcher prints when it is ready.
WAITING_MARKER = "WAITING_FOR_CLAPS"

#: The role recorded in the launcher lock file.
LAUNCHER_ROLE = "ultron-launcher"


class LauncherError(Exception):
    """The launcher could not start everything."""


@dataclass
class LauncherOptions:
    """How the launcher should behave."""

    host: str = field(default_factory=default_host)
    port: int = field(default_factory=default_port)
    device: int | None = None
    sample_rate: int | None = None
    open_browser: bool = True
    supervise: bool = True
    start_service: bool = True
    start_bridge: bool = True
    build_image: bool = False
    quiet: bool = False


class Launcher:
    """Starts and supervises the Ultron stack."""

    def __init__(self, options: LauncherOptions | None = None) -> None:
        self.options = options or LauncherOptions()
        self.token: str = ""
        self.client: ServiceClient | None = None
        self.bridge_pid: int | None = None
        self.browser: BrowserOpener | None = None
        self._lock: FileLock | None = None

    # -- output ------------------------------------------------------------

    def say(self, text: str = "") -> None:
        """Print a line of progress."""
        if not self.options.quiet:
            print(text, flush=True)

    def warn(self, text: str) -> None:
        """Print a warning to stderr."""
        print(text, file=sys.stderr, flush=True)

    # -- steps -------------------------------------------------------------

    def acquire_lock(self) -> None:
        """Take the single-instance lock.

        A second launcher must not start another microphone stream, so it
        refuses to run and reports who holds the lock.
        """
        ensure_dir(runtime_dir())
        lock = FileLock(launcher_lock_path(), role=LAUNCHER_ROLE)
        try:
            lock.acquire()
        except LockError as exc:
            raise LauncherError(
                "another Ultron launcher is already running.\n"
                f"  {exc}\n"
                "  Use `rusty-ultron status` to inspect it, or stop it first."
            ) from exc
        self._lock = lock

    def prepare_token(self) -> str:
        """Create or read the bearer token."""
        try:
            self.token = ensure_token()
        except Exception as exc:
            raise LauncherError(f"could not prepare the runtime token: {exc}") from exc
        return self.token

    def ensure_docker(self) -> None:
        """Make sure Docker Desktop is running."""
        self.say("• Docker Desktop …")
        if not start_docker_desktop():
            raise LauncherError(
                "Docker Desktop is not running and could not be started.\n"
                "  Start Docker Desktop manually and try again."
            )
        self.say("  ready")

    def ensure_service_image(self) -> None:
        """Make sure the runtime image exists.

        The image is **not** built by default. A daily start-up must be
        fast, and building the Rust image takes many minutes. The error
        message names the exact command that fixes it.
        """
        self.say("• runtime image …")
        try:
            ensure_image(build_hint=not self.options.build_image)
        except DockerError as exc:
            if self.options.build_image:
                raise LauncherError(str(exc)) from exc
            raise LauncherError(str(exc)) from exc
        self.say("  present")

    def start_service(self) -> None:
        """Start the `server` compose service."""
        self.say(f"• Ultron service on {self.options.host}:{self.options.port} …")
        try:
            up_server(
                self.token,
                self.options.port,
                env={
                    "ULTRON_PORT": str(self.options.port),
                    "ULTRON_HOST": self.options.host,
                },
            )
        except DockerError as exc:
            raise LauncherError(str(exc)) from exc
        if not wait_for_service(SERVICE_NAME):
            raise LauncherError(
                "the Ultron service did not come up in time."
                " Check the logs with:\n"
                "    docker compose logs server"
            )
        self.say("  running")

    def make_client(self) -> ServiceClient:
        """Build the HTTP client for the service."""
        self.client = build_client(
            host=self.options.host,
            port=self.options.port,
            token=self.token,
        )
        return self.client

    def start_bridge(self) -> None:
        """Start the background audio bridge."""
        self.say("• audio bridge …")
        metrics_path = log_dir() / "bridge-metrics.json"
        try:
            self.bridge_pid = start_bridge(
                host=self.options.host,
                port=self.options.port,
                token=self.token,
                device=self.options.device,
                sample_rate=self.options.sample_rate,
                metrics_path=metrics_path,
            )
        except BridgeControlError as exc:
            raise LauncherError(str(exc)) from exc
        self.say(f"  running (pid {self.bridge_pid})")

    def make_browser(self) -> BrowserOpener:
        """Build the browser opener for the wake event."""
        url = default_ui_url(self.options.port)
        self.browser = BrowserOpener(url)
        return self.browser

    # -- the whole thing --------------------------------------------------

    def start(self) -> None:
        """Start everything, in order."""
        self.acquire_lock()
        self.prepare_token()
        self.ensure_docker()
        self.ensure_service_image()
        if self.options.start_service:
            self.start_service()
        self.make_client()
        if self.options.start_bridge:
            self.start_bridge()
        self.make_browser()

    def announce(self) -> None:
        """Print the ready banner."""
        self.say("")
        self.say("══════════════════════════════════════════════════")
        self.say(f"  {WAITING_MARKER}")
        self.say("══════════════════════════════════════════════════")
        self.say(f"  service   http://{self.options.host}:{self.options.port}")
        self.say(f"  token     {redact(self.token)}")
        self.say(f"  ui        {default_ui_url(self.options.port)}")
        self.say("")
        self.say("  Clap twice to wake Ultron.")
        self.say("  Press Ctrl+C to stop.")
        self.say("")

    def supervise(self) -> int:
        """Watch the stack and restart the bridge when it dies.

        The launcher stays in the foreground. It does nothing clever: it
        checks the bridge every few seconds and starts a new one when the
        old one is gone.
        """
        if not self.options.supervise:
            return 0
        self.say("• supervising …")
        while True:
            time.sleep(3.0)
            status = bridge_status()
            if not status.get("running"):
                self.warn("• the audio bridge stopped; restarting it …")
                try:
                    self.start_bridge()
                except LauncherError as exc:
                    self.warn(f"  could not restart the bridge: {exc}")
                    time.sleep(5.0)

    def run(self) -> int:
        """Start everything and supervise it."""
        try:
            self.start()
        except LauncherError as exc:
            self.warn(f"Error: {exc}")
            return 1
        self.announce()
        try:
            return self.supervise()
        except KeyboardInterrupt:
            self.say("")
            self.say("• stopping …")
            return 0


def main(argv: list[str] | None = None) -> int:
    """The launcher entry point."""
    argv = list(sys.argv[1:] if argv is None else argv)
    options = LauncherOptions()

    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--no-browser":
            options.open_browser = False
        elif arg == "--no-supervise":
            options.supervise = False
        elif arg == "--no-service":
            options.start_service = False
        elif arg == "--no-bridge":
            options.start_bridge = False
        elif arg == "--build-image":
            options.build_image = True
        elif arg == "--device" and i + 1 < len(argv):
            i += 1
            try:
                options.device = int(argv[i])
            except ValueError:
                print("--device needs a number", file=sys.stderr)
                return 2
        elif arg == "--port" and i + 1 < len(argv):
            i += 1
            try:
                options.port = int(argv[i])
            except ValueError:
                print("--port needs a number", file=sys.stderr)
                return 2
        elif arg == "--host" and i + 1 < len(argv):
            i += 1
            options.host = argv[i]
        elif arg in ("--help", "-h"):
            print(__doc__)
            return 0
        i += 1

    launcher = Launcher(options)
    try:
        return launcher.run()
    except KeyboardInterrupt:
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
