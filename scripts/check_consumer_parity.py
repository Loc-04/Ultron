#!/usr/bin/env python3
"""P1 consumer parity: one corpus, read by the API, the CLI and the browser.

Why this exists
---------------
The contract tests compare source text, the CLI tests use mocked clients and
the browser test's real-service mode reads an *empty* corpus. None of them
proves that a populated corpus survives the whole path:

    seeded SQLite corpus -> packaged Rust service over HTTP
        -> the real Python CLI process
        -> the real Web client in a real Edge

This script does exactly that, against throws-away data:

1. it starts the packaged Rust runtime image in Docker, with only a temporary
   data directory mounted (never the user's `data/`);
2. it waits for `/api/health`, then runs the real
   `scripts/check_web_client.py --url … --expected …` which drives headless
   Edge, calls `/api/recall` and offline `/api/search` over HTTP, runs
   `scripts/ultron_cli.py` as a subprocess and reads the rendered DOM;
3. it stops the container and removes the temporary directory.

What it does *not* prove
------------------------
Offline search is a corpus read: the service answers it from the recall path
and returns hits, not an answer. The live extractive answer, its citations,
evidence and comparisons are *not* exercised here; that serialized contract
is covered by the Rust `search_response_contract` tests and the Web
normalizer contract tests. A network search would also make this gate depend
on scraped engines, which is exactly what the project's gate policy forbids.

The seed is built by `ultron/examples/seed_consumer_fixture.rs` through the
production `db::open` + `ingest::ingest_search` path. There is no test-only
route in the service.

Usage
-----
    python scripts/check_consumer_parity.py --seed-json seed.json

`seed.json` is the fixture example's output. The runtime image defaults to
`ultron-parity-runtime:local`; `--image` overrides it.
"""

from __future__ import annotations

import argparse
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

SCRIPTS = Path(__file__).resolve().parent
REPO = SCRIPTS.parent
CHECK_WEB = SCRIPTS / "check_web_client.py"
CONTAINER = f"ultron-p1-parity-{secrets.token_hex(6)}"
#: The port the server listens on *inside* the container.
CONTAINER_PORT = 4760


def free_port() -> int:
    """A loopback port the host is not using right now."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        return int(probe.getsockname()[1])


def docker(*arguments: str, check: bool = True, timeout: float = 300) -> subprocess.CompletedProcess[str]:
    """Run one docker command and return its completed process.

    A timeout is returned as a failed result instead of an exception: a hung
    `docker logs` must not hide the parity result or skip the cleanup.
    """
    command = ["docker", *arguments]
    display = ["ULTRON_TOKEN=<redacted>" if arg.startswith("ULTRON_TOKEN=") else arg for arg in command]
    print(f"+ {' '.join(display)}", flush=True)
    try:
        return subprocess.run(  # noqa: S603 - a fixed argument list, no shell
            command, capture_output=True, text=True, encoding="utf-8", errors="replace", check=check, timeout=timeout
        )
    except subprocess.TimeoutExpired as expired:
        print(f"docker timed out after {timeout}s: {' '.join(display)}", file=sys.stderr, flush=True)
        return subprocess.CompletedProcess(
            command,
            124,
            (expired.stdout or b"").decode(errors="replace") if isinstance(expired.stdout, bytes) else (expired.stdout or ""),
            (expired.stderr or b"").decode(errors="replace") if isinstance(expired.stderr, bytes) else (expired.stderr or ""),
        )


def wait_for_health(url: str, timeout: float = 120) -> bool:
    """Poll `/api/health` until the service answers or the time is up."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(f"{url}/api/health", timeout=2) as reply:
                if json.loads(reply.read()).get("status") == "ok":
                    return True
        except (urllib.error.URLError, OSError, ValueError):
            time.sleep(0.5)
    return False


def expected_fixture(seed: dict[str, Any]) -> dict[str, Any]:
    """Turn the seed's ground truth into the browser script's fixture.

    Every expected value comes from the database the service is about to
    read: the stored title, url, source, snippet and origin query of each
    chunk. Nothing is copied from an API response.
    """
    units = seed["units"]
    page = seed["page"]
    query = seed["query"]
    hits = [
        {
            "title": unit["title"],
            "url": unit["url"],
            "source": unit["source"],
            "snippet": unit["snippet"],
            "body_contains": seed["marker"],
            "origin_query": unit["origin_query"],
        }
        for unit in units
    ]
    assert page["url"] == units[0]["url"], "the seed reports one url for every chunk"
    return {
        "recall": {"query": query, "hits": hits},
        "offline_search": {
            "query": query,
            "hits": hits,
            # Offline search is the recall path: it is a read over the corpus
            # and answers with hits, not with an extractive answer.
            "absent_fields": ["answer", "citations", "evidence", "comparisons"],
        },
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="P1 consumer parity over a seeded corpus.")
    parser.add_argument("--seed-json", required=True, help="the seed_consumer_fixture output")
    parser.add_argument(
        "--database",
        default="",
        help="the seeded ultron.db (default: the host path recorded in the seed, or ./ultron.db next to it)",
    )
    parser.add_argument("--image", default="ultron-parity-runtime:local", help="the runtime image")
    parser.add_argument("--browser", default="", help="path to Edge or Chrome")
    parser.add_argument("--keep", action="store_true", help="keep the temporary data directory")
    args = parser.parse_args(argv)

    seed = json.loads(Path(args.seed_json).read_text(encoding="utf-8-sig"))
    expected = expected_fixture(seed)

    data_root = Path(tempfile.mkdtemp(prefix="ultron-p1-parity-"))
    # The seed was written inside a container, so the path it recorded is a
    # container path. --database names the host copy explicitly; otherwise
    # the file next to the seed JSON is used.
    source_db = Path(args.database) if args.database else Path(seed["database"])
    if not source_db.is_file():
        source_db = Path(args.seed_json).resolve().parent / "ultron.db"
    (data_root / "ultron.db").write_bytes(source_db.read_bytes())
    # WAL companions only exist when the database was copied mid-checkpoint.
    for suffix in ("-wal", "-shm"):
        companion = Path(str(source_db) + suffix)
        if companion.is_file():
            (data_root / f"ultron.db{suffix}").write_bytes(companion.read_bytes())

    expected_path = data_root / "expected.json"
    expected_path.write_text(json.dumps(expected, indent=2), encoding="utf-8")

    token = secrets.token_urlsafe(32)
    port = free_port()
    url = f"http://127.0.0.1:{port}"
    exit_code = 1
    try:
        started = docker(
            "run",
            "--rm",
            "--name",
            CONTAINER,
            "--detach",
            "-p",
            f"127.0.0.1:{port}:{CONTAINER_PORT}",
            "-v",
            f"{data_root}:/data",
            "-e",
            "ULTRON_HOME=/data",
            "-e",
            f"ULTRON_TOKEN={token}",
            "-e",
            f"ULTRON_PORT={CONTAINER_PORT}",
            "-e",
            "ULTRON_WEB_DIR=/app/web/dist",
            "--entrypoint",
            "/usr/local/bin/ultron-server",
            args.image,
            "--bind",
            "0.0.0.0",
            "--port",
            str(CONTAINER_PORT),
            check=False,
        )
        if started.returncode:
            print("the parity container failed to start", file=sys.stderr)
            return 1
        if not wait_for_health(url):
            print("the service never answered /api/health", file=sys.stderr)
            docker("logs", CONTAINER, check=False)
            return 1

        command = [
            sys.executable,
            str(CHECK_WEB),
            "--url",
            url,
            "--token-env",
            "ULTRON_TOKEN",
            "--expected",
            str(expected_path),
            "--cli-root",
            str(SCRIPTS),
        ]
        if args.browser:
            command += ["--browser", args.browser]
        print(f"+ {' '.join(command)}", flush=True)
        exit_code = subprocess.run(  # noqa: S603 - a fixed argument list, no shell
            command,
            env={**os.environ, "ULTRON_TOKEN": token},
            timeout=600,
        ).returncode
        # The container log is the service's own account of the requests.
        log = docker("logs", CONTAINER, check=False, timeout=60)
        print("--- service log ---")
        print((log.stdout or "")[-4000:])
        print((log.stderr or "")[-4000:])
    finally:
        docker("rm", "-f", CONTAINER, check=False, timeout=120)
        if not args.keep:
            shutil.rmtree(data_root, ignore_errors=True)
        else:
            print(f"kept: {data_root}")
    return exit_code


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
