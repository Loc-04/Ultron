"""Docker orchestration for the Ultron service.

Responsibilities:

* Make sure **Docker Desktop** is running (on Windows it is a GUI
  application, not a Windows service, so it has to be started by hand).
* Make sure the **runtime image** exists. The launcher never builds it:
  building is slow, and `docker compose up` without a build step is what
  keeps the daily start-up fast. A missing image is *diagnosed*, with the
  exact command that fixes it.
* Make sure the **`server` service** is running, with the right token and
  port.
* **Stop only the application.** `docker compose stop server` is used;
  `docker compose down` is never used, because it would also tear down the
  volumes and the other services the user may be running.

Every external command is run through [`run`], so the unit tests can
replace the whole Docker layer with a stub.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Sequence

from ultron_paths import REPO_ROOT, TOKEN_ENV

#: The compose service that runs the Rust service.
SERVICE_NAME = "server"

#: The compose file.
COMPOSE_FILE = REPO_ROOT / "docker-compose.yml"

#: The compose project name, pinned so that a renamed folder does not
#: create a second stack.
COMPOSE_PROJECT = "ultron"

#: How long to wait for Docker Desktop to become responsive, in seconds.
DOCKER_READY_TIMEOUT = 180.0

#: How long to wait for the container to become healthy, in seconds.
SERVICE_READY_TIMEOUT = 120.0

#: The name of the Windows process that hosts Docker Desktop.
DOCKER_DESKTOP_PROCESS = "Docker Desktop.exe"

#: The message printed when the runtime image is missing.
MISSING_IMAGE_HINT = (
    "The Ultron runtime image is missing. Build it once with:\n"
    "    docker compose build server\n"
    "or run the explicit setup script:\n"
    "    powershell -ExecutionPolicy Bypass -File scripts\\setup.ps1"
)


class DockerError(Exception):
    """A Docker operation failed."""


@dataclass
class CommandResult:
    """The outcome of one external command."""

    args: Sequence[str]
    returncode: int
    stdout: str = ""
    stderr: str = ""

    @property
    def ok(self) -> bool:
        """Whether the command succeeded."""
        return self.returncode == 0

    @property
    def output(self) -> str:
        """The combined output, for error messages."""
        return (self.stdout + "\n" + self.stderr).strip()


@dataclass
class DockerStatus:
    """A snapshot of the Docker state."""

    docker_installed: bool = False
    docker_running: bool = False
    image_present: bool = False
    service_running: bool = False
    detail: dict[str, object] = field(default_factory=dict)


def run(
    args: Sequence[str],
    cwd: Path | None = None,
    timeout: float | None = None,
    env: dict[str, str] | None = None,
) -> CommandResult:
    """Run an external command and capture its output.

    The command is run without a shell, so no argument is ever
    interpreted by a shell.
    """
    merged_env = dict(os.environ)
    if env:
        merged_env.update(env)
    try:
        completed = subprocess.run(  # noqa: S603 - arguments are a list, no shell
            list(args),
            cwd=str(cwd) if cwd else None,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            env=merged_env,
            check=False,
        )
    except FileNotFoundError as exc:
        return CommandResult(args=args, returncode=127, stderr=str(exc))
    except subprocess.TimeoutExpired:
        return CommandResult(args=args, returncode=124, stderr="timed out")
    return CommandResult(
        args=args,
        returncode=completed.returncode,
        stdout=completed.stdout or "",
        stderr=completed.stderr or "",
    )


def docker_exe() -> str | None:
    """The path of the Docker CLI, when it is installed."""
    return shutil.which("docker")


def compose_base() -> list[str]:
    """The base arguments of every compose invocation."""
    docker = docker_exe()
    if not docker:
        raise DockerError(
            "the Docker CLI was not found on PATH; install Docker Desktop and try again"
        )
    return [
        docker,
        "compose",
        "--project-name",
        COMPOSE_PROJECT,
        "--file",
        str(COMPOSE_FILE),
    ]


def compose(*args: str, timeout: float | None = None, env: dict[str, str] | None = None) -> CommandResult:
    """Run a `docker compose` sub-command."""
    return run(compose_base() + list(args), timeout=timeout, env=env)


# --- Docker Desktop ----------------------------------------------------------


def docker_desktop_running() -> bool:
    """Whether the Docker engine answers a trivial command."""
    docker = docker_exe()
    if not docker:
        return False
    result = run([docker, "info", "--format", "{{.ServerVersion}}"], timeout=30)
    return result.ok


def start_docker_desktop(wait: float = DOCKER_READY_TIMEOUT) -> bool:
    """Start Docker Desktop and wait until it answers.

    Returns `True` when the engine became responsive, `False` when the
    deadline passed. The function never raises for a *missing* Docker
    Desktop — the caller decides how loudly to complain.
    """
    if docker_desktop_running():
        return True

    # Docker Desktop is a GUI application on Windows. Starting it means
    # running its executable; the path is not standardised, so a few
    # well-known locations are tried before giving up.
    candidates = [
        Path(os.environ.get("ProgramFiles", r"C:\Program Files"))
        / "Docker"
        / "Docker"
        / DOCKER_DESKTOP_PROCESS,
        Path(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"))
        / "Docker"
        / "Docker"
        / DOCKER_DESKTOP_PROCESS,
        Path(os.environ.get("LOCALAPPDATA", "")) / "Docker" / DOCKER_DESKTOP_PROCESS,
    ]
    started = False
    for candidate in candidates:
        if candidate.exists():
            try:
                subprocess.Popen(  # noqa: S603 - a fixed path, no shell
                    [str(candidate)],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    stdin=subprocess.DEVNULL,
                )
                started = True
                break
            except OSError:
                continue

    deadline = time.monotonic() + wait
    while time.monotonic() < deadline:
        if docker_desktop_running():
            return True
        time.sleep(2.0)
    return started and docker_desktop_running()


# --- Image and service ------------------------------------------------------


def image_names() -> list[str]:
    """Every service image the compose file declares, in service order."""
    result = compose("config", "--images", timeout=60)
    if not result.ok:
        return []
    return [line.strip() for line in result.stdout.splitlines() if line.strip()]


def image_name() -> str:
    """The name of the runtime image the `server` service uses.

    `config --images` lists one image per service. The last entry is the
    `server` service, which is declared after `build` in the compose file.
    Reading the wrong end reports the *builder* image as the runtime one
    and hides a missing runtime image behind a present build image.
    """
    names = image_names()
    return names[-1] if names else f"{COMPOSE_PROJECT}-server"


def image_present(image: str | None = None) -> bool:
    """Whether the runtime image exists locally."""
    docker = docker_exe()
    if not docker:
        return False
    name = image or image_name()
    result = run([docker, "image", "inspect", name], timeout=60)
    return result.ok


def service_running(service: str = SERVICE_NAME) -> bool:
    """Whether the compose service is currently running."""
    result = compose("ps", "--status", "running", "--services", timeout=60)
    if not result.ok:
        return False
    for line in result.stdout.splitlines():
        if line.strip() == service:
            return True
    return False


def service_state(service: str = SERVICE_NAME) -> str:
    """The compose state of the service: `running`, `exited`, `absent` …"""
    result = compose("ps", "--all", "--format", "json", timeout=60)
    if not result.ok:
        return "unknown"
    for line in result.stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        if entry.get("Service") == service:
            return str(entry.get("State", "unknown"))
    return "absent"


def ensure_image(build_hint: bool = True) -> None:
    """Make sure the runtime image exists.

    The image is **not** built here. A daily start-up must be fast, and
    building the Rust image takes many minutes. When the image is
    missing, the error message names the exact command that fixes it.
    """
    if image_present():
        return
    hint = MISSING_IMAGE_HINT if build_hint else ""
    raise DockerError(f"the runtime image is missing.\n{hint}".strip())


def up_server(token: str, port: int, env: dict[str, str] | None = None) -> CommandResult:
    """Start the `server` service.

    `docker compose up -d server` is used **without** `--build`, so an
    existing image is reused and no daily rebuild happens.
    """
    merged = dict(env or {})
    merged[TOKEN_ENV] = token
    merged["ULTRON_PORT"] = str(port)
    merged.setdefault("ULTRON_HOST", "127.0.0.1")
    result = compose("up", "-d", "--no-build", SERVICE_NAME, timeout=300, env=merged)
    if not result.ok:
        raise DockerError(
            f"`docker compose up -d {SERVICE_NAME}` failed:\n{result.output}"
        )
    return result


def stop_server(service: str = SERVICE_NAME) -> CommandResult:
    """Stop the application container.

    Only the `server` service is stopped. `docker compose down` is never
    called, because that would also remove the volumes and any other
    service the user has running.
    """
    return compose("stop", service, timeout=120)


def service_logs(service: str = SERVICE_NAME, tail: int = 100) -> str:
    """The recent logs of the service."""
    result = compose("logs", "--no-color", "--tail", str(tail), service, timeout=60)
    return result.output


def wait_for_service(
    service: str = SERVICE_NAME, timeout: float = SERVICE_READY_TIMEOUT
) -> bool:
    """Wait until the compose service reports itself as running.

    A container that is merely `running` may still be starting its HTTP
    listener, so this is *not* proof of readiness. Callers that need the
    service to answer must follow this with a readiness probe.
    """
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if service_running(service):
            return True
        time.sleep(1.0)
    return False


def process_on_port(port: int, host: str = "127.0.0.1") -> bool:
    """Whether something already accepts connections on `host:port`.

    This is a *diagnostic* probe, not a reservation. It distinguishes
    "the port is busy before Ultron starts" from "Ultron failed to come
    up". It never tries to terminate the process that owns the port.
    """
    import socket

    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.settimeout(1.0)
        try:
            probe.connect((host, port))
        except OSError:
            return False
        return True


def service_port(service: str = SERVICE_NAME) -> int | None:
    """The host port the service is published on, when it is published."""
    result = compose("port", service, "4760", timeout=60)
    if not result.ok:
        return None
    for line in result.stdout.splitlines():
        line = line.strip()
        if ":" in line:
            try:
                return int(line.rsplit(":", 1)[1])
            except ValueError:
                return None
    return None


def status(service: str = SERVICE_NAME) -> DockerStatus:
    """A snapshot of the whole Docker state, for the `status` command."""
    docker = docker_exe()
    snapshot = DockerStatus(docker_installed=docker is not None)
    if not snapshot.docker_installed:
        snapshot.detail["reason"] = "the Docker CLI was not found on PATH"
        return snapshot
    snapshot.docker_running = docker_desktop_running()
    if not snapshot.docker_running:
        snapshot.detail["reason"] = "Docker Desktop is not running"
        return snapshot
    snapshot.image_present = image_present()
    snapshot.service_running = service_running(service)
    snapshot.detail["service_state"] = service_state(service)
    snapshot.detail["image"] = image_name()
    return snapshot


def container_id(service: str = SERVICE_NAME) -> str | None:
    """The id of the container of the service, when there is one."""
    result = compose("ps", "--all", "--format", "json", timeout=60)
    if not result.ok:
        return None
    for line in result.stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        if entry.get("Service") == service:
            container = entry.get("ID") or entry.get("Name")
            return str(container) if container else None
    return None
