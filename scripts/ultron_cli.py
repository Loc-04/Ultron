"""The Ultron command line interface.

Every command talks to the Rust service over HTTP and forwards the
request. Python performs **no** search, no recall, no ingestion and no
synthesis — those decisions stay in Rust. The CLI is a thin, honest
forwarder that adds authentication, JSON output and readable formatting.

Commands
--------
    status                 the state of the launcher, the service and the bridge
    doctor                 diagnose the installation, step by step
    stop                   stop the application container (and the bridge)
    search "<query>"       a web search
    recall "<query>"       a search of the collected corpus
    pipeline               run the corpus pipeline
    export [path]          export the corpus

Every command accepts `--json`, which prints the raw JSON answer instead
of the formatted text.
"""

from __future__ import annotations

import json
import sys
from dataclasses import dataclass
from typing import Any, Callable

from ultron_client import ServiceClient, ServiceError, build_client
from ultron_wire_generated import SearchRequest, RecallRequest
from ultron_paths import default_host, default_port, default_ui_url

#: The exit code used when the service cannot be reached.
EXIT_UNREACHABLE = 3

#: The exit code used when the service answers with an error.
EXIT_SERVICE_ERROR = 4

#: The exit code used when the arguments are wrong.
EXIT_USAGE = 2


@dataclass
class Command:
    """One CLI sub-command."""

    name: str
    run: Callable[["CliContext", list[str]], int]
    help: str
    needs_query: bool = False
    optional_query: bool = False


@dataclass
class CliContext:
    """Everything a command needs to do its job."""

    client: ServiceClient
    as_json: bool = False
    ui_url: str = ""
    stream: Any = None

    def out(self, text: str = "") -> None:
        """Print a line of plain text."""
        if not self.as_json:
            print(text)

    def emit(self, payload: Any) -> None:
        """Print the answer, as JSON or as formatted text."""
        if self.as_json:
            print(json.dumps(payload, indent=2, ensure_ascii=False))
            return
        self._render(payload)

    def _render(self, payload: Any) -> None:
        if isinstance(payload, str):
            print(payload)
            return
        if isinstance(payload, dict):
            for key in ("text", "answer", "message", "summary"):
                value = payload.get(key)
                if isinstance(value, str) and value.strip():
                    print(value)
                    print()
                    break
            for key in ("citations", "results", "hits", "items"):
                value = payload.get(key)
                if isinstance(value, list) and value:
                    print(f"── {key} ({len(value)}) ──")
                    for entry in value:
                        print(_render_entry(entry))
                    print()
            print(json.dumps(payload, indent=2, ensure_ascii=False))
            return
        print(json.dumps(payload, indent=2, ensure_ascii=False))


def _render_entry(entry: Any) -> str:
    """Render one result entry."""
    if not isinstance(entry, dict):
        return str(entry)
    title = entry.get("title") or entry.get("text") or entry.get("url") or ""
    url = entry.get("url")
    body = entry.get("snippet") or entry.get("body") or ""
    line = f"• {str(title).strip()}"
    if url:
        line += f"\n  {url}"
    if body:
        line += f"\n  {str(body).strip()[:200]}"
    return line


# --- Commands ---------------------------------------------------------------


def cmd_status(ctx: CliContext, args: list[str]) -> int:
    """Report the state of everything."""
    from ultron_bridge_control import bridge_status
    from ultron_docker import status as docker_status

    docker = docker_status()
    bridge = bridge_status()
    service_up = ctx.client.ping()
    payload = {
        "service": {
            "url": ctx.client.base_url,
            "reachable": service_up,
            "auth": bool(ctx.client.token),
        },
        "docker": {
            "installed": docker.docker_installed,
            "running": docker.docker_running,
            "image_present": docker.image_present,
            "service_running": docker.service_running,
            **docker.detail,
        },
        "bridge": bridge,
        "ui_url": ctx.ui_url,
    }
    ctx.emit(payload)
    return 0 if service_up else EXIT_UNREACHABLE


def cmd_doctor(ctx: CliContext, args: list[str]) -> int:
    """Diagnose the installation step by step."""
    from ultron_bridge_control import bridge_status
    from ultron_docker import status as docker_status
    from ultron_paths import token_path
    from ultron_token import read_token

    checks: list[dict[str, Any]] = []

    def add(name: str, ok: bool, detail: str = "") -> None:
        checks.append({"check": name, "ok": bool(ok), "detail": detail})

    docker = docker_status()
    add("docker_cli", docker.docker_installed, "the Docker CLI is on PATH")
    add("docker_running", docker.docker_running, "Docker Desktop is answering")
    add("runtime_image", docker.image_present, str(docker.detail.get("image", "")))
    add(
        "token",
        read_token() is not None,
        f"token file: {token_path()}",
    )
    service_up = ctx.client.ping()
    add(
        "service",
        service_up,
        f"{ctx.client.base_url} answered",
    )
    bridge = bridge_status()
    add("bridge", bool(bridge.get("running")), f"bridge pid {bridge.get('pid')}")
    add(
        "python_audio",
        _sounddevice_available(),
        "sounddevice is importable",
    )
    add(
        "python_websocket",
        _websockets_available(),
        "websockets is importable",
    )

    failed = [c for c in checks if not c["ok"]]
    payload = {"checks": checks, "ok": not failed, "failed": len(failed)}
    ctx.emit(payload)
    return 0 if not failed else EXIT_SERVICE_ERROR


def cmd_stop(ctx: CliContext, args: list[str]) -> int:
    """Stop the application container and the bridge.

    Only the `server` service is stopped. `docker compose down` is never
    used: it would remove the volumes and every other service.
    """
    from ultron_bridge_control import stop_bridge
    from ultron_docker import stop_server

    result: dict[str, Any] = {"bridge": stop_bridge()}
    try:
        outcome = stop_server()
        result["container"] = {
            "stopped": outcome.ok,
            "output": outcome.output,
        }
    except Exception as exc:
        result["container"] = {"stopped": False, "error": str(exc)}
    ctx.emit(result)
    return 0 if result["container"].get("stopped") else EXIT_SERVICE_ERROR


def cmd_search(ctx: CliContext, args: list[str]) -> int:
    """Forward a web search to the service."""
    offline = "--offline" in args
    query = " ".join(arg for arg in args if arg != "--offline").strip()
    if not query:
        print("search needs a query", file=sys.stderr)
        return EXIT_USAGE
    request: SearchRequest = {"query": query}
    if offline:
        request["offline"] = True
    payload = ctx.client.post("/api/search", request)
    ctx.emit(payload)
    return 0


def cmd_recall(ctx: CliContext, args: list[str]) -> int:
    """Forward a corpus recall to the service."""
    query = " ".join(args).strip()
    if not query:
        print("recall needs a query", file=sys.stderr)
        return EXIT_USAGE
    request: RecallRequest = {"query": query}
    payload = ctx.client.post("/api/recall", request)
    ctx.emit(payload)
    return 0


def cmd_pipeline(ctx: CliContext, args: list[str]) -> int:
    """Run the incremental corpus pipeline.

    The service refuses a query-scoped run, because the pipeline works on the
    whole corpus; passing a query here would only produce an error the user
    cannot act on. Arguments are therefore rejected explicitly.
    """
    if args:
        print(
            "pipeline takes no arguments: it runs over the whole corpus",
            file=sys.stderr,
        )
        return EXIT_USAGE
    payload = ctx.client.post("/api/pipeline/run", {})
    ctx.emit(payload)
    return 0


def cmd_export(ctx: CliContext, args: list[str]) -> int:
    """Export the corpus as JSON.

    The service writes the export itself and returns it; the CLI never writes
    a file, so a `path` argument would be a promise the service does not keep.
    """
    if args:
        print(
            "export takes no arguments: the service streams the JSON export",
            file=sys.stderr,
        )
        return EXIT_USAGE
    payload = ctx.client.get("/api/pipeline/export")
    ctx.emit(payload)
    return 0


def _sounddevice_available() -> bool:
    try:
        import sounddevice  # noqa: F401
    except ImportError:
        return False
    return True


def _websockets_available() -> bool:
    from ultron_client import websocket_available

    return websocket_available()


#: The command table.
COMMANDS: list[Command] = [
    Command("status", cmd_status, "show the state of the service, Docker and the bridge"),
    Command("doctor", cmd_doctor, "diagnose the installation"),
    Command("stop", cmd_stop, "stop the application container and the bridge"),
    Command("search", cmd_search, "run a web search", needs_query=True),
    Command("recall", cmd_recall, "search the collected corpus", needs_query=True),
    Command("pipeline", cmd_pipeline, "run the incremental corpus pipeline"),
    Command("export", cmd_export, "export the corpus as JSON"),
]

USAGE = """Ultron — local-first personal intelligence

USAGE:
    rusty-ultron <command> [options]

COMMANDS:
    status                 show the state of the service, Docker and the bridge
    doctor                 diagnose the installation
    stop                   stop the application container and the bridge
    search "<query>"       run a web search
    recall "<query>"       search the collected corpus
    pipeline               run the incremental corpus pipeline
    export                 export the corpus as JSON

OPTIONS:
    --json                 print the raw JSON answer
    --offline              search the local corpus only (search command)
    --port <n>             the service port (default 4760, or $ULTRON_PORT)
    --host <name>          the service host (default 127.0.0.1)
    --help                 show this help
"""


def find_command(name: str) -> Command | None:
    """Find a command by name."""
    for command in COMMANDS:
        if command.name == name:
            return command
    return None


def main(argv: list[str] | None = None) -> int:
    """The CLI entry point."""
    argv = list(sys.argv[1:] if argv is None else argv)
    as_json = False
    port: int | None = None
    host: str | None = None
    rest: list[str] = []

    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg in ("--json", "-j"):
            as_json = True
        elif arg == "--port" and i + 1 < len(argv):
            i += 1
            try:
                port = int(argv[i])
            except ValueError:
                print("--port needs a number", file=sys.stderr)
                return EXIT_USAGE
        elif arg.startswith("--port="):
            try:
                port = int(arg.split("=", 1)[1])
            except ValueError:
                print("--port needs a number", file=sys.stderr)
                return EXIT_USAGE
        elif arg == "--host" and i + 1 < len(argv):
            i += 1
            host = argv[i]
        elif arg.startswith("--host="):
            host = arg.split("=", 1)[1]
        elif arg in ("--help", "-h"):
            print(USAGE)
            return 0
        else:
            rest.append(arg)
        i += 1

    if not rest:
        print(USAGE)
        return EXIT_USAGE

    name, args = rest[0], rest[1:]
    command = find_command(name)
    if command is None:
        print(f"unknown command: {name}\n", file=sys.stderr)
        print(USAGE, file=sys.stderr)
        return EXIT_USAGE

    resolved_port = port or default_port()
    resolved_host = host or default_host()
    try:
        client = build_client(host=resolved_host, port=resolved_port)
    except Exception as exc:
        if as_json:
            print(json.dumps({"ok": False, "error": str(exc)}, ensure_ascii=False))
        else:
            print(f"Error: {exc}", file=sys.stderr)
        return EXIT_SERVICE_ERROR

    ctx = CliContext(
        client=client,
        as_json=as_json,
        ui_url=default_ui_url(resolved_port),
    )

    try:
        return command.run(ctx, args)
    except ServiceError as exc:
        if as_json:
            print(
                json.dumps(
                    {"ok": False, "error": str(exc), "status": exc.status,
                     "code": exc.code, "request_id": exc.request_id},
                    ensure_ascii=False,
                )
            )
        else:
            print(f"Error: {exc}", file=sys.stderr)
        return EXIT_UNREACHABLE if exc.status is None else EXIT_SERVICE_ERROR
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
