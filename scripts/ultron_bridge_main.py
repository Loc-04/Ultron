"""The entry point of the background audio bridge.

`scripts/ultron_bridge_control.py` starts this file as a *separate process*
so the bridge survives the launcher and owns the microphone exclusively.
Keeping the process entry point here — rather than adding a `main()` to
`ultron_audio_bridge.py` — keeps the library free of argument parsing.

The bridge:

* takes the single-instance `bridge.lock` before it opens the microphone,
  so a second launcher cannot open a second capture stream;
* connects to the Rust audio websocket with the bearer token;
* streams bounded PCM chunks, plays synthesised answers and reports events;
* writes only a counters-only metric summary, never audio or transcripts.

It exits non-zero with a clear message when the microphone, the
`websockets` package or the service is missing. A failure must be
attributable rather than look like a healthy silence.
"""

from __future__ import annotations

import argparse
import asyncio
import os
import signal
import sys
from pathlib import Path

from ultron_audio_bridge import AudioBridge, BridgeConfig
from ultron_bridge_control import BROWSER_REUSE_SECONDS, BrowserOpener
from ultron_lock import FileLock, LockError
from ultron_paths import bridge_lock_path, default_host, default_port, ensure_dir, log_dir, runtime_dir

#: The role recorded in the bridge lock file.
BRIDGE_ROLE = "ultron-bridge"


def parse_args(argv: list[str] | None = None) -> BridgeConfig:
    """Parse the command line into a bridge configuration."""
    parser = argparse.ArgumentParser(
        prog="ultron-bridge",
        description="Capture Windows audio and stream it to the Rust service.",
    )
    parser.add_argument("--host", default=default_host(), help="service host")
    parser.add_argument("--port", type=int, default=default_port(), help="service port")
    parser.add_argument("--token", default=os.environ.get("ULTRON_TOKEN", ""), help="bearer token")
    parser.add_argument("--device", type=int, default=None, help="input device index")
    parser.add_argument("--sample-rate", type=int, default=None, help="capture sample rate")
    parser.add_argument("--metrics", default=None, help="write a metric summary here")
    parser.add_argument("--ui-url", default="", help="UI URL to open on a wake event")
    parser.add_argument(
        "--no-browser",
        action="store_true",
        help="do not open the UI when a wake event arrives",
    )
    args = parser.parse_args(argv)

    metrics_path = Path(args.metrics) if args.metrics else None
    return BridgeConfig(
        host=args.host,
        port=args.port,
        token=args.token,
        device=args.device,
        sample_rate=args.sample_rate,
        ui_url=args.ui_url,
        open_browser=not args.no_browser,
        metrics_path=metrics_path,
    )


def main(argv: list[str] | None = None) -> int:
    """Run the bridge until it is stopped."""
    config = parse_args(argv)

    if not config.token:
        print("the bridge needs the service token (--token or ULTRON_TOKEN)", file=sys.stderr)
        return 2

    from ultron_client import websocket_available

    if not websocket_available():
        print(
            "the `websockets` package is missing; install the requirements with\n"
            "    python -m pip install -r requirements.txt",
            file=sys.stderr,
        )
        return 2

    ensure_dir(runtime_dir())
    ensure_dir(log_dir())

    # One bridge per data directory. The lock is released by the kernel when
    # the process dies, so there is no stale lock to clean up.
    lock = FileLock(bridge_lock_path(), role=BRIDGE_ROLE)
    try:
        lock.acquire()
    except LockError as exc:
        print(f"another audio bridge is already running: {exc}", file=sys.stderr)
        return 3

    from ultron_client import ServiceClient
    from urllib.parse import urlsplit, urlunsplit, urlencode

    client = ServiceClient(host=config.host, port=config.port, token=config.token)

    def authenticated_ui_url() -> str:
        # Mint immediately before opening: codes expire and can only be used once.
        target = urlsplit(config.ui_url)
        service = urlsplit(client.base_url)
        if (target.scheme, target.netloc) != (service.scheme, service.netloc):
            raise ValueError("the UI must use the same origin as the Ultron service")
        body = client.post("/api/session/handoff", {})
        if not isinstance(body, dict) or not isinstance(body.get("code"), str) or not body["code"]:
            raise ValueError("the service did not issue a browser sign-in code")
        return urlunsplit((target.scheme, target.netloc, target.path, target.query,
                           urlencode({"handoff": body["code"]})))

    opener = BrowserOpener(config.ui_url, url_factory=authenticated_ui_url) if config.open_browser and config.ui_url else None
    async def open_browser() -> None:
        try:
            if opener and not await asyncio.to_thread(opener.open):
                print("could not open the Ultron browser window", file=sys.stderr)
        except Exception:
            # Errors may contain request payloads; never print a sign-in code.
            print("could not prepare the browser session; wake Ultron to retry", file=sys.stderr)

    browser_tasks: set[asyncio.Task] = set()

    def on_wake() -> None:
        if browser_tasks:
            return
        task = asyncio.create_task(open_browser())
        browser_tasks.add(task)
        task.add_done_callback(browser_tasks.discard)

    bridge = AudioBridge(
        config,
        on_wake=on_wake if opener else None,
    )

    def _stop(*_args: object) -> None:
        bridge.stop()

    try:
        signal.signal(signal.SIGINT, _stop)
        signal.signal(signal.SIGTERM, _stop)
    except (OSError, ValueError):
        pass

    bridge.start()
    try:
        asyncio.run(bridge.run())
    except Exception as exc:
        print(f"the audio bridge failed: {exc}", file=sys.stderr)
        return 1
    finally:
        bridge.stop()
        bridge.write_metrics()
        lock.release()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
