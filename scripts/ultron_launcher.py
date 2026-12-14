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
    bridge_status,
    start_bridge,
)
from ultron_client import ServiceClient, ServiceError, build_client
from ultron_docker import (
    DockerError,
    SERVICE_NAME,
    ensure_image,
    process_on_port,
    service_running,
    start_docker_desktop,
    up_server,
    wait_for_service,
)
from ultron_lock import FileLock, LockError, owner_matches, read_owner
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

#: How long to wait for the service's HTTP readiness probe, in seconds.
READY_TIMEOUT = 120.0

#: The role recorded in the launcher lock file.
LAUNCHER_ROLE = "ultron-launcher"


class LauncherError(Exception):
    """The launcher could not start everything."""


class LauncherReuse(LauncherError):
    """A live launcher already owns the stack; reuse it."""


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
        self.reused: bool = False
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

        A second launcher must not start another microphone stream. It
        reports that Ultron is already running and leaves the stack alone.
        After a hard crash the OS lock is released but its diagnostic
        metadata still names the dead pid; that is a stale record, not a
        live owner, so it is replaced in place before retrying.
        """
        ensure_dir(runtime_dir())
        lock = FileLock(launcher_lock_path(), role=LAUNCHER_ROLE)
        try:
            lock.acquire()
        except LockError as exc:
            owner = read_owner(launcher_lock_path())
            if owner is not None and owner_matches(owner):
                # A live launcher owns the stack. Reuse it instead of
                # fighting over the microphone.
                raise LauncherReuse(str(exc)) from exc
            if self._reset_abandoned_lock(owner):
                try:
                    lock.acquire()
                except LockError as retry_exc:
                    # The lock became owned between the two attempts.
                    retry_owner = read_owner(launcher_lock_path())
                    if retry_owner is not None and owner_matches(retry_owner):
                        raise LauncherReuse(str(retry_exc)) from retry_exc
                    raise LauncherError(str(retry_exc)) from retry_exc
            else:
                raise LauncherError(
                    "the launcher lock is held by a process that could not be"
                    f" identified: {exc}\n"
                    "  Remove the stale lock or stop the old launcher first."
                ) from exc
        self._lock = lock

    @staticmethod
    def _reset_abandoned_lock(owner: Any) -> bool:
        """Clear metadata from a launcher that is known to be dead.

        The OS file lock is the authority, so this is safe only after
        `FileLock.acquire` failed and the recorded owner is demonstrably
        dead. An unknown or unidentifiable owner is never overwritten:
        another process may still own the lock.
        """
        if owner is None or not owner.known or owner.role != LAUNCHER_ROLE:
            return False
        if owner_matches(owner):
            return False
        path = launcher_lock_path()
        # Replace through an exclusive create: if any process is holding the
        # old file, os.replace on Windows fails with PermissionError and the
        # launcher reports the conflict instead of racing it.
        scratch = path.with_name(path.name + ".recovery")
        try:
            with scratch.open("x", encoding="utf-8") as handle:
                handle.write("")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(scratch, path)
            return True
        except (OSError, ValueError):
            try:
                scratch.unlink()
            except OSError:
                pass
            return False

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

    def check_port(self) -> str:
        """Classify the configured port before starting anything.

        Returns `"ultron"` when this Ultron service already answers,
        `"other"` when an unrelated process owns the port and `"free"`
        otherwise. A busy port is diagnosed and never "fixed" by killing
        whatever happens to own it.
        """
        if service_running(SERVICE_NAME):
            return "ultron"
        if process_on_port(self.options.port, self.options.host):
            return "other"
        return "free"

    def start_service(self) -> None:
        """Start the `server` compose service and wait until it answers."""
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
                "the Ultron service container did not start in time."
                " Check the logs with:\n"
                "    docker compose logs server"
            )
        self.wait_until_ready(self.options.port)

    def wait_until_ready(self, port: int) -> None:
        """Wait until the HTTP readiness probe answers.

        A running container is not a ready service: the listener may not
        be bound yet. The readiness probe is the gate that decides when
        the audio bridge may open the microphone.
        """
        client = ServiceClient(host=self.options.host, port=port, token=self.token)
        deadline = time.monotonic() + READY_TIMEOUT
        last_error = "no answer"
        while time.monotonic() < deadline:
            try:
                body = client.get("/api/ready", timeout=5)
            except ServiceError as exc:
                last_error = str(exc)
            else:
                if isinstance(body, dict):
                    voice = body.get("voice") if isinstance(body.get("voice"), dict) else {}
                    if voice and not voice.get("ready", True):
                        # The service is up but its voice engines are not.
                        # This is reported rather than hidden: starting the
                        # bridge against a degraded service would look like
                        # a working stack that silently cannot hear.
                        self.warn(
                            "  warning: the service is up but its voice engines"
                            f" are not ready (asr: {voice.get('asr_error')},"
                            f" tts: {voice.get('tts_error')})"
                        )
                    return
            time.sleep(0.5)
        raise LauncherError(
            f"the Ultron service never became ready on http://"
            f"{self.options.host}:{port}/api/ready ({last_error})."
            " Check the logs with:\n"
            "    docker compose logs server"
        )

    def make_client(self) -> ServiceClient:
        """Build the HTTP client for the service."""
        self.client = build_client(
            host=self.options.host,
            port=self.options.port,
            token=self.token,
        )
        return self.client

    def check_bridge_dependencies(self) -> None:
        """Fail early, with the exact fix, when the bridge cannot run.

        The bridge is a *child* of this interpreter, so the launcher can
        test the very imports the bridge will need. Discovering this after
        spawning produces "the bridge did not report itself in 5s", which
        hides the real cause.
        """
        import importlib.util

        missing = [
            name
            for name in ("sounddevice", "websockets")
            if importlib.util.find_spec(name) is None
        ]
        if missing:
            raise LauncherError(
                "the audio bridge cannot start: "
                + ", ".join(missing)
                + " is not importable by "
                + sys.executable
                + ".\n  Install the pinned runtime dependencies with:\n"
                f'    "{sys.executable}" -m pip install -r '
                + str(Path(__file__).resolve().parent / "requirements.txt")
            )

    def start_bridge(self) -> None:
        """Start the background audio bridge.

        The bridge owns the wake → browser step, so it is given the UI URL.
        Starting it only after the readiness probe means the microphone is
        never opened against a service that cannot answer.
        """
        self.say("• audio bridge …")
        metrics_path = log_dir() / "bridge-metrics.json"
        ui_url = default_ui_url(self.options.port) if self.options.open_browser else ""
        try:
            self.bridge_pid = start_bridge(
                host=self.options.host,
                port=self.options.port,
                token=self.token,
                device=self.options.device,
                sample_rate=self.options.sample_rate,
                metrics_path=metrics_path,
                ui_url=ui_url,
            )
        except BridgeControlError as exc:
            raise LauncherError(str(exc)) from exc
        self.say(f"  running (pid {self.bridge_pid})")

    # -- the whole thing --------------------------------------------------

    def start(self) -> None:
        """Start everything, in order."""
        try:
            self.acquire_lock()
        except LauncherReuse:
            self.reused = True
            self.prepare_token()
            self.make_client()
            self.say("• another Ultron launcher is already running; reusing it")
            return
        self.prepare_token()
        self.ensure_docker()
        self.ensure_service_image()

        state = self.check_port()
        if state == "other":
            raise LauncherError(
                f"port {self.options.port} on {self.options.host} is already used"
                " by another process.\n"
                "  Ultron does not stop unrelated processes."
                " Choose another port with:\n"
                f"    rusty-ultron --port {self.options.port + 1}"
            )
        if state == "ultron":
            # This Ultron is already up. Do not start a second capture
            # stream: say what is running and let the user talk to it.
            self.reused = True
            self.prepare_token()
            self.make_client()
            self.say("• an Ultron service is already running; reusing it")
            return

        if self.options.start_service:
            self.start_service()
        self.make_client()
        if self.options.start_bridge:
            self.check_bridge_dependencies()
            self.start_bridge()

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
        if self.reused:
            # Another launcher owns the microphone. This process must not
            # supervise or restart anything: it reports what exists and
            # leaves, so a repeated start never creates a second capture.
            bridge = bridge_status()
            self.say("")
            self.say(f"  Ultron is already running: http://{self.options.host}:{self.options.port}")
            self.say(f"  audio bridge: {'running' if bridge.get('running') else 'not running'}")
            self.say("")
            return 0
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
