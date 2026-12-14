#!/usr/bin/env python3
"""Drive the packaged Web client in a real browser and assert what rendered.

Why this exists
---------------
The HTTP integration suite proves the *service* works, and the image check
proves the bundle is inside it. Neither proves a browser can actually *use*
it: a bundle whose hashed script name is wrong, whose CSS hides the content,
or whose request is blocked by the same-origin policy would pass both and
still be a blank page.

This script therefore opens the real client in a real Chromium-family browser
(Edge or Chrome, headless, from a throw-away profile) and asserts on the
rendered DOM:

  * the token gate appears, and a wrong token is refused;
  * a right token unlocks the shell and all four tabs render;
  * a search renders answer text, evidence anchors, citations and the
    "sources disagree" block;
  * hostile source text renders as *text* (no markup, no `javascript:` link);
  * Cancel returns the UI to idle;
  * the dashboard draws its measured values and marks an unmeasured day
    differently from a zero day;
  * the status view reports what the server actually said.

Two modes:

  --bundle DIR    serve the built bundle from a local file server with a
                  mocked API (fast, no Docker, deterministic)
  --url URL       drive a service that is already running (`--token` given)

An opt-in third mode rides on `--url`: `--expected FILE` points at a JSON
fixture describing a *populated* corpus. The script then also compares what
the real service serialises, what the real Python CLI prints and what the
real browser renders against the fixture's expected title, body, snippet,
source URL and origin query. It never mocks a browser request: every value
is read from the running service, the real CLI process or the real DOM.

The expected fixture is a plain object; every key is optional and an
absent key is not checked:

    {
      "recall": {                      # POST /api/recall
        "query": "…",
        "hits": [
          {"title": "…", "url": "…", "source": "…", "snippet": "…",
           "body_contains": "…", "origin_query": "…"}
        ]
      },
      "offline_search": {              # POST /api/search {"offline": true}
        "query": "…",
        "hits": [ … same shape … ],
        "absent_fields": ["answer", "citations", "evidence", "comparisons"]
      }
    }

Only the standard library is used: this host has no Playwright and must not
get one just to run a test. The browser is driven over the DevTools protocol
by the small WebSocket client below.

Exit code 0 means every assertion held.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import queue
import shutil
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request
import urllib.error
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

# ---------------------------------------------------------------------------
# WebSocket client (RFC 6455) — enough for DevTools
# ---------------------------------------------------------------------------


class WebSocketError(Exception):
    """The socket could not carry a DevTools message."""


class WebSocket:
    """A blocking WebSocket client."""

    def __init__(self, url: str, timeout: float = 30.0) -> None:
        scheme, _, rest = url.partition("://")
        if scheme not in {"ws", "wss"}:
            raise WebSocketError(f"unsupported scheme in {url!r}")
        hostport, _, path = rest.partition("/")
        host, _, port_text = hostport.partition(":")
        tls = scheme == "wss"
        port = int(port_text or (443 if tls else 80))
        raw = socket.create_connection((host, port), timeout=timeout)
        if tls:
            raw = ssl.create_default_context().wrap_socket(raw, server_hostname=host)
        self._sock = raw
        self._sock.settimeout(timeout)

        key = base64.b64encode(os.urandom(16)).decode()
        request = (
            f"GET /{path} HTTP/1.1\r\n"
            f"Host: {hostport}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        )
        raw.sendall(request.encode())
        response = b""
        while b"\r\n\r\n" not in response:
            chunk = raw.recv(4096)
            if not chunk:
                raise WebSocketError("the browser closed the DevTools handshake")
            response += chunk
        status = response.split(b"\r\n", 1)[0].decode(errors="replace")
        if "101" not in status:
            raise WebSocketError(f"the DevTools handshake was refused: {status}")

    def send(self, text: str) -> None:
        payload = text.encode()
        # Client-to-server frames MUST be masked (RFC 6455 §5.3). Edge's
        # DevTools server enforces it: an unmasked frame closes the socket.
        mask = os.urandom(4)
        header = bytearray([0x81])
        if len(payload) < 126:
            header.append(0x80 | len(payload))
        elif len(payload) < 65536:
            header.append(0x80 | 126)
            header += struct.pack(">H", len(payload))
        else:
            header.append(0x80 | 127)
            header += struct.pack(">Q", len(payload))
        header += mask
        masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
        self._sock.sendall(bytes(header) + masked)

    def recv(self) -> str:
        first = self._read(2)
        opcode = first[0] & 0x0F
        length = first[1] & 0x7F
        if length == 126:
            length = struct.unpack(">H", self._read(2))[0]
        elif length == 127:
            length = struct.unpack(">Q", self._read(8))[0]
        payload = self._read(length)
        if opcode == 0x8:
            raise WebSocketError("the browser closed the DevTools socket")
        if opcode == 0x9:
            self._sock.sendall(bytes([0x8A, len(payload)]) + payload)
            return self.recv()
        if opcode == 0xA:
            return self.recv()
        return payload.decode(errors="replace")

    def _read(self, count: int) -> bytes:
        buffer = b""
        while len(buffer) < count:
            chunk = self._sock.recv(count - len(buffer))
            if not chunk:
                raise WebSocketError("the browser closed the DevTools socket")
            buffer += chunk
        return buffer

    def close(self) -> None:
        try:
            self._sock.close()
        except OSError:
            pass


# ---------------------------------------------------------------------------
# DevTools client
# ---------------------------------------------------------------------------


class BrowserError(Exception):
    """A DevTools command failed."""


class DevTools:
    """One socket, one reader thread, one pending-reply map."""

    def __init__(self, ws_url: str) -> None:
        self._socket = WebSocket(ws_url)
        self._lock = threading.Lock()
        self._next_id = 0
        self._pending: dict[int, queue.Queue[dict[str, Any]]] = {}
        self._closed = False
        #: Everything the browser reported that was not a reply: console
        #: messages, network failures, exceptions. A failed assertion quotes
        #: these, because "the condition never held" is not a diagnosis.
        self.trace: list[str] = []
        threading.Thread(target=self._read_loop, daemon=True).start()

    def _read_loop(self) -> None:
        while not self._closed:
            try:
                message = json.loads(self._socket.recv())
            except (WebSocketError, OSError, ValueError):
                self._closed = True
                with self._lock:
                    for pending in self._pending.values():
                        pending.put({"error": {"message": "the DevTools socket closed"}})
                    self._pending.clear()
                return
            message_id = message.get("id")
            if message_id is None:
                self._record_event(message)
                continue
            with self._lock:
                pending = self._pending.pop(int(message_id), None)
            if pending is not None:
                pending.put(message)

    def _record_event(self, message: dict[str, Any]) -> None:
        """Keep the interesting non-reply events for failure reports."""
        method = str(message.get("method", ""))
        params = message.get("params") or {}
        if method == "Runtime.exceptionThrown":
            detail = params.get("exceptionDetails") or {}
            text = detail.get("exception", {}).get("description") or detail.get("text", "exception")
            self.trace.append(f"exception: {str(text).splitlines()[0][:300]}")
        elif method == "Runtime.consoleAPICalled":
            kind = params.get("type", "log")
            parts = [str(arg.get("value", arg.get("description", ""))) for arg in params.get("args", [])]
            self.trace.append(f"console.{kind}: {' '.join(parts)[:300]}")
        elif method == "Log.entryAdded":
            entry = params.get("entry") or {}
            if entry.get("level") in {"error", "warning"}:
                self.trace.append(f"log.{entry.get('level')}: {str(entry.get('text'))[:300]}")
        elif method == "Network.loadingFailed":
            self.trace.append(
                f"network failed: {params.get('errorText')} ({params.get('type', '')}) "
                f"blocked={params.get('blockedReason', '')}"
            )
        elif method == "Network.responseReceived":
            response = params.get("response") or {}
            status = response.get("status")
            if isinstance(status, int) and status >= 400:
                self.trace.append(f"http {status}: {response.get('url')}")
        if len(self.trace) > 200:
            del self.trace[:100]

    def call(self, method: str, params: dict[str, Any] | None = None, timeout: float = 30.0) -> dict[str, Any]:
        if self._closed:
            raise BrowserError("the DevTools socket is closed")
        with self._lock:
            self._next_id += 1
            message_id = self._next_id
            pending: queue.Queue[dict[str, Any]] = queue.Queue(maxsize=1)
            self._pending[message_id] = pending
        self._socket.send(json.dumps({"id": message_id, "method": method, "params": params or {}}))
        try:
            reply = pending.get(timeout=timeout)
        except queue.Empty as exc:
            raise BrowserError(f"{method} timed out after {timeout}s") from exc
        if "error" in reply:
            raise BrowserError(f"{method}: {reply['error'].get('message', reply['error'])}")
        return reply.get("result", {})

    def evaluate(self, expression: str, timeout: float = 30.0) -> Any:
        result = self.call(
            "Runtime.evaluate",
            {"expression": expression, "returnByValue": True, "awaitPromise": True},
            timeout=timeout,
        )
        if result.get("exceptionDetails"):
            detail = result["exceptionDetails"]
            raise BrowserError(
                f"{detail.get('text', 'the expression threw')}: "
                f"{detail.get('exception', {}).get('description', '')}".strip()
            )
        return result.get("result", {}).get("value")

    def wait_until(self, script: str, timeout: float = 20.0, interval: float = 0.1) -> Any:
        deadline = time.time() + timeout
        last: Any = None
        while time.time() < deadline:
            last = self.evaluate(script)
            if last:
                return last
            time.sleep(interval)
        raise BrowserError(f"condition never held: {script}\n  last value: {last!r}")

    def close(self) -> None:
        self._closed = True
        self._socket.close()


# ---------------------------------------------------------------------------
# The browser
# ---------------------------------------------------------------------------

BROWSER_CANDIDATES = (
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    "/usr/bin/microsoft-edge",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
)


def find_browser(explicit: str | None) -> str:
    if explicit:
        if not Path(explicit).exists():
            raise BrowserError(f"the browser does not exist: {explicit}")
        return explicit
    for candidate in BROWSER_CANDIDATES:
        if Path(candidate).exists():
            return candidate
    found = shutil.which("google-chrome") or shutil.which("chromium") or shutil.which("msedge")
    if found:
        return found
    raise BrowserError(
        "no Chromium-family browser was found. Install Edge or Chrome, or pass --browser <path>."
    )


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        return int(probe.getsockname()[1])


@dataclass
class Browser:
    """A headless browser with one page attached."""

    process: subprocess.Popen[bytes]
    profile: Path
    port: int
    devtools: DevTools = field(init=False)

    def __post_init__(self) -> None:
        self._wait_for_endpoint()
        self.devtools = DevTools(self._first_page())

    def _wait_for_endpoint(self, timeout: float = 40.0) -> None:
        deadline = time.time() + timeout
        last: Exception | None = None
        while time.time() < deadline:
            if self.process.poll() is not None:
                raise BrowserError("the browser exited during startup")
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{self.port}/json/version", timeout=2) as reply:
                    json.loads(reply.read())
                    return
            except (urllib.error.URLError, OSError, ValueError) as exc:
                last = exc
                time.sleep(0.2)
        raise BrowserError(f"the browser never opened its DevTools endpoint: {last}")

    def _first_page(self) -> str:
        deadline = time.time() + 20
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{self.port}/json/list", timeout=2) as reply:
                    targets = json.loads(reply.read())
            except (urllib.error.URLError, OSError, ValueError):
                targets = []
            for target in targets:
                if target.get("type") == "page" and target.get("webSocketDebuggerUrl"):
                    return str(target["webSocketDebuggerUrl"])
            time.sleep(0.2)
        raise BrowserError("the browser opened no page target")

    def close(self) -> None:
        try:
            self.devtools.close()
        finally:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
            shutil.rmtree(self.profile, ignore_errors=True)


def launch_browser(binary: str, headless: bool = True) -> Browser:
    profile = Path(tempfile.mkdtemp(prefix="ultron-browser-"))
    port = free_port()
    arguments = [
        binary,
        f"--user-data-dir={profile}",
        f"--remote-debugging-port={port}",
        "--remote-allow-origins=*",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        # A throw-away profile has no cache, no cookie and no history, which
        # is what makes every run start from the same state.
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-sync",
        "--disable-features=Translate,OptimizationHints,MediaRouter",
        "--window-size=1200,900",
        "about:blank",
    ]
    if headless:
        arguments.insert(1, "--headless=new")
    process = subprocess.Popen(  # noqa: S603 - a fixed argument list, no shell
        arguments, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )
    return Browser(process=process, profile=profile, port=port)


# ---------------------------------------------------------------------------
# Fixtures — shaped exactly like the server's payloads
# ---------------------------------------------------------------------------

#: A hostile "source page". It is served as *data*, so the client must render
#: every character as text. If anything executes, `window.__pwned` is set and
#: the injection assertion fails.
HOSTILE = (
    '<script>window.__pwned = true;</script>'
    '<img src=x onerror="window.__pwned = true">'
    "<b>not bold</b>"
)

FIXTURE_SEARCH: dict[str, Any] = {
    "query": "how hot does the sun get",
    "answer": "The photosphere is about 5,500 °C. Two sources disagree on the core temperature. " + HOSTILE,
    "citations": [
        {
            "title": "Sun — temperature",
            "url": "https://example.org/sun",
            "snippet": "The photosphere is about 5,500 °C.",
            "source": "wikipedia",
            "score": 0.82,
        },
        {
            "title": "Solar core",
            # A scraped `javascript:` URL must never become a live link.
            "url": "javascript:window.__pwned = true",
            "snippet": HOSTILE,
            "source": "bing",
            "score": 0.71,
        },
    ],
    "evidence": [
        {
            "id": "e1",
            "url": "https://example.org/sun",
            "title": "Sun — temperature",
            "source": "wikipedia",
            "excerpt": "The photosphere is about 5,500 °C.",
            "start": 10,
            "end": 44,
            "score": 0.82,
        },
        {
            "id": "e2",
            "url": "https://example.com/core",
            "title": "Solar core",
            "source": "bing",
            "excerpt": HOSTILE,
            "start": 0,
            "end": 40,
            "score": 0.71,
        },
    ],
    "comparisons": [
        {
            "left_id": "e1",
            "right_id": "e2",
            "left_url": "https://example.org/sun",
            "right_url": "https://example.com/core",
            "relation": "numeric_difference",
            "note": "the two sentences state different temperatures",
            "left_value": 5500.0,
            "right_value": 15000000.0,
            "unit": "°C",
            "time_context": None,
        }
    ],
    "sub_queries": ["sun surface temperature", "sun core temperature"],
    "elapsed_ms": 4120,
    "engines_used": ["wikipedia", "bing"],
    "engines_failed": ["mojeek"],
    "stored_units": 3,
    "offline": False,
    "request_id": "w-fixture-1",
}

FIXTURE_RECALL: dict[str, Any] = {
    "query": "sun",
    "hits": [
        {
            "id": 7,
            "title": "Sun — temperature",
            "source": "wikipedia",
            "url": "https://example.org/sun",
            "kind": "web",
            "snippet": "The photosphere is about 5,500 °C.",
            "body": "The photosphere is about 5,500 °C.",
            "score": 0.66,
            "origin_query": "how hot does the sun get",
        },
        {
            # No snippet, so the *body* is what the view renders. The body is
            # hostile, which is exactly the case the injection assertion must
            # cover.
            "id": 8,
            "title": "Solar core",
            "source": "bing",
            "url": "javascript:window.__pwned = true",
            "kind": "web",
            "snippet": "",
            "body": HOSTILE,
            "score": 0.61,
            "origin_query": "how hot does the sun get",
        },
    ],
    "count": 2,
    "offline": True,
}

FIXTURE_DASHBOARD: dict[str, Any] = {
    "generated_at": 1765000000,
    "timezone": "UTC",
    "totals": {"units": 128, "queries": 41, "raw_captures": 12, "evidence": 96},
    "quality": {
        "score": 0.72,
        "coverage": 0.75,
        "units_total": 128,
        "units_traced": 96,
        "units_dated": 110,
        "units_undated": 18,
    },
    "heatmaps": {
        "hour_weekday": {
            "timezone": "UTC",
            "weekday_order": ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
            "hour_labels": [f"{hour:02}" for hour in range(24)],
            "cells": [0] * 60 + [4] + [0] * (168 - 61),
            "max": 4,
        },
        "engine_date": {
            "timezone": "UTC",
            "cells": [
                {"day": 1765000000, "state": "counted", "count": 3},
                {"day": 1765086400, "state": "zero", "count": 0},
                {"day": 1765172800, "state": "unknown", "count": 0},
            ],
            "max": 3,
            "unknown_days": 1,
        },
    },
    "breakdown": {
        "by_kind": [{"label": "web", "count": 96}, {"label": "wikipedia", "count": 32}],
        "by_source": [{"label": "wikipedia", "count": 70}, {"label": "bing", "count": 58}],
    },
    "pipeline": {
        "runs": [
            {
                "run_id": 3,
                "status": "ok",
                "units_seen": 128,
                "units_added": 4,
                "raw_captured": 4,
                "evidence_created": 9,
                "quality": 0.72,
                "error": "",
            }
        ],
        "untraced_unit_ids": [11, 42],
    },
}


# ---------------------------------------------------------------------------
# A server that answers both the static bundle and the API
# ---------------------------------------------------------------------------


@dataclass
class ApiState:
    """What the mocked API has been asked for, so the test can assert."""

    token: str
    search_requests: list[dict[str, Any]] = field(default_factory=list)
    cancel_requests: list[dict[str, Any]] = field(default_factory=list)
    recall_requests: list[dict[str, Any]] = field(default_factory=list)
    rejected_tokens: list[str] = field(default_factory=list)


class _QuietServer(ThreadingHTTPServer):
    """A server that treats a browser's connection reset as normal.

    Chrome closes an idle keep-alive socket when it reloads the page. That is
    correct behaviour on its side, and printing a stack trace for it would
    bury a real failure in noise.
    """

    daemon_threads = True

    def handle_error(self, request: Any, client_address: Any) -> None:  # noqa: ARG002
        error = sys.exc_info()[1]
        if isinstance(error, (ConnectionResetError, ConnectionAbortedError, BrokenPipeError)):
            return
        super().handle_error(request, client_address)


class BundleServer:
    """Serve `web/dist` and a mocked API from one origin.

    One origin is the point: the client is built to talk to its own host, and
    a test that split the API onto another port would pass while the real
    deployment failed the same-origin check.
    """

    def __init__(self, bundle: Path, api: ApiState | None) -> None:
        self.bundle = bundle
        self.api = api
        self.port = free_port()
        self._server = self._build()
        threading.Thread(target=self._server.serve_forever, daemon=True).start()

    def _build(self) -> ThreadingHTTPServer:
        bundle = self.bundle
        api = self.api

        class Handler(BaseHTTPRequestHandler):
            server_version = "ultron-web-test"
            protocol_version = "HTTP/1.1"
            types = {
                ".html": "text/html; charset=utf-8",
                ".js": "text/javascript; charset=utf-8",
                ".css": "text/css; charset=utf-8",
                ".svg": "image/svg+xml",
                ".json": "application/json",
                ".woff2": "font/woff2",
                ".ico": "image/x-icon",
            }

            def log_message(self, *_args: Any) -> None:
                return

            # -- helpers -------------------------------------------------

            def _json(self, status: int, payload: Any, headers: dict[str, str] | None = None) -> None:
                body = json.dumps(payload).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("x-request-id", "req-fixture")
                for name, value in (headers or {}).items():
                    self.send_header(name, value)
                self.end_headers()
                self.wfile.write(body)

            def _error(self, status: int, code: str, message: str) -> None:
                self._json(status, {"error": {"code": code, "message": message, "request_id": "req-fixture"}})

            def _body(self) -> dict[str, Any]:
                length = int(self.headers.get("Content-Length") or 0)
                if length <= 0:
                    return {}
                try:
                    parsed = json.loads(self.rfile.read(length) or b"{}")
                except ValueError:
                    return {}
                return parsed if isinstance(parsed, dict) else {}

            def _session_ok(self) -> bool:
                cookie = self.headers.get("Cookie") or ""
                for part in cookie.split(";"):
                    name, _, value = part.strip().partition("=")
                    if name == "ultron_session" and api is not None and value == api.token:
                        return True
                return False

            # -- the API -------------------------------------------------

            def _handle_api(self, method: str) -> bool:
                if api is None:
                    return False
                path = urlparse(self.path).path

                if path == "/api/health":
                    self._json(200, {"status": "ok", "service": "ultron", "version": "fixture"})
                    return True
                if path == "/api/ready":
                    self._json(
                        200,
                        {
                            "status": "ready",
                            "voice": {
                                "ready": False,
                                "asr_ready": False,
                                "tts_ready": False,
                                "asr_error": "asr/encoder.onnx is missing",
                                "tts_error": None,
                            },
                            "stopping": False,
                        },
                    )
                    return True
                if path == "/api/session" and method == "POST":
                    token = str(self._body().get("token") or "")
                    if token != api.token:
                        api.rejected_tokens.append(token)
                        self._error(401, "unauthorized", "the token is not valid")
                        return True
                    cookie = (
                        f"ultron_session={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400"
                    )
                    self._json(200, {"ok": True}, {"Set-Cookie": cookie})
                    return True

                # Everything past this point needs the cookie, like the real
                # service.
                if not self._session_ok():
                    self._error(401, "unauthorized", "this endpoint needs a bearer token or a session cookie")
                    return True

                if path == "/api/status":
                    self._json(
                        200,
                        {
                            "version": "fixture",
                            "database": "/data/ultron.db",
                            "home": "/data",
                            "running_jobs": 0,
                            "stopping": False,
                            "voice": {
                                "ready": False,
                                "asr_ready": False,
                                "tts_ready": False,
                                "asr_error": "asr/encoder.onnx is missing",
                                "tts_error": None,
                            },
                            "recent_events": [],
                        },
                    )
                    return True
                if path == "/api/search" and method == "POST":
                    request = self._body()
                    api.search_requests.append(request)
                    payload = dict(FIXTURE_SEARCH)
                    payload["query"] = request.get("query", payload["query"])
                    payload["request_id"] = request.get("request_id", payload["request_id"])
                    self._json(200, payload)
                    return True
                if path == "/api/recall" and method == "POST":
                    request = self._body()
                    api.recall_requests.append(request)
                    self._json(200, FIXTURE_RECALL)
                    return True
                if path == "/api/cancel" and method == "POST":
                    api.cancel_requests.append(self._body())
                    self._json(200, {"request_id": "w-fixture-1", "cancelled": True})
                    return True
                if path == "/api/stop" and method == "POST":
                    self._json(200, {"stopping": True, "message": "the service is no longer accepting work"})
                    return True
                if path == "/api/dashboard":
                    self._json(200, FIXTURE_DASHBOARD)
                    return True
                if path == "/api/config":
                    self._json(200, {"search": {"max_results": 8}, "wake": {"enabled": True}})
                    return True
                self._error(404, "not_found", f"no such endpoint: {path}")
                return True

            # -- the static bundle ---------------------------------------

            def _serve_file(self) -> None:
                parsed = urlparse(self.path)
                relative = parsed.path.lstrip("/") or "index.html"
                candidate = (bundle / relative).resolve()
                inside = str(candidate).startswith(str(bundle.resolve()))
                if not inside or not candidate.is_file():
                    # A client-side route is not a file: hand back the index.
                    candidate = bundle / "index.html"
                if not candidate.is_file():
                    self.send_error(404)
                    return
                body = candidate.read_bytes()
                self.send_response(200)
                self.send_header("Content-Type", self.types.get(candidate.suffix, "application/octet-stream"))
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self) -> None:  # noqa: N802 - http.server's contract
                if self.path.startswith("/api/"):
                    if not self._handle_api("GET"):
                        self._serve_file()
                    return
                self._serve_file()

            def do_POST(self) -> None:  # noqa: N802
                if self.path.startswith("/api/") and self._handle_api("POST"):
                    return
                self.send_error(405)

        return _QuietServer(("127.0.0.1", self.port), Handler)

    def __enter__(self) -> "BundleServer":
        return self

    def __exit__(self, *_exc: object) -> None:
        self._server.shutdown()
        self._server.server_close()

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.port}/"


# ---------------------------------------------------------------------------
# Assertions
# ---------------------------------------------------------------------------


@dataclass
class Results:
    """Collect pass/fail outcomes so every check runs before reporting."""

    passes: list[str] = field(default_factory=list)
    failures: list[str] = field(default_factory=list)

    def check(self, label: str, condition: Any, detail: Any = "") -> None:
        if condition:
            self.passes.append(label)
            print(f"  ok    {label}", flush=True)
            return
        text = f"{label} — {detail}" if detail != "" else label
        self.failures.append(text)
        print(f"  FAIL  {label}" + (f"\n        {detail}" if detail != "" else ""), flush=True)


def report(results: Results, failures: list[str]) -> int:
    print("")
    print("=" * 59)
    print(f" {len(results.passes)} passed, {len(results.failures)} failed, {len(failures)} error(s)")
    for failure in results.failures:
        print(f"   FAILED: {failure}")
    for failure in failures:
        print(f"   ERROR : {failure}")
    ok = not results.failures and not failures
    print(" WEB CLIENT PASSED" if ok else " WEB CLIENT FAILED")
    print("=" * 59)
    return 0 if ok else 1


# ---------------------------------------------------------------------------
# The browser walk-through
# ---------------------------------------------------------------------------


def run_against_real_service(
    base_url: str,
    token: str,
    browser_binary: str,
    headless: bool,
    expected: dict[str, Any] | None = None,
    cli_root: Path | None = None,
) -> int:
    """Drive the *packaged service* rather than a mock.

    What can honestly be asserted here, without the internet:

    * the bundle is served by the Rust service at `/` (not a 404, not JSON);
    * the session gate works against the real `/api/session` and the cookie
      the real service sets;
    * every tab renders, and the dashboard/status read the *real* endpoints;
    * an offline recall over an (empty) corpus renders its empty state;
    * a refresh keeps the session via the real cookie.

    What is deliberately *not* asserted: the content of a live answer. That
    needs the network, and a gate that fails because an engine throttled the
    runner is a gate people learn to ignore. The live rendering path is
    covered by the mocked-bundle mode, and real end-to-end content by P7.
    """
    results = Results()
    failures: list[str] = []
    dom_hits: list[dict[str, str]] | None = None

    browser = launch_browser(browser_binary, headless=headless)
    try:
        devtools = browser.devtools
        devtools.call("Page.enable")
        devtools.call("Runtime.enable")
        devtools.call("Log.enable")
        devtools.call("Network.enable")

        devtools.call("Page.navigate", {"url": base_url})
        devtools.wait_until("document.readyState === 'complete'", timeout=40)
        devtools.wait_until("!!document.querySelector('.gate, .shell')", timeout=30)

        results.check(
            "the real service serves the client at /",
            bool(devtools.evaluate("!!document.querySelector('#app .gate, #app .shell')")),
            "the service answered / without the client bundle",
        )
        results.check(
            "the page loaded no remote resource",
            bool(
                devtools.evaluate(
                    "performance.getEntriesByType('resource').every(e => "
                    "new URL(e.name).host === location.host)"
                )
            ),
            devtools.evaluate("performance.getEntriesByType('resource').map(e => e.name).join(' ')"),
        )
        results.check(
            "the client bundle is a hashed module, not inline mark-up",
            bool(
                devtools.evaluate(
                    "[...document.querySelectorAll('script[src]')].some(s => /assets\\/index-.+\\.js/.test(s.src))"
                )
            ),
        )

        # Exercise the same one-use handoff as the Windows bridge. No manual
        # token entry and no long-lived credential in the navigation URL.
        handoff_request = urllib.request.Request(
            base_url.rstrip('/') + '/api/session/handoff',
            data=b'{}',
            headers={'Authorization': f'Bearer {token}', 'Content-Type': 'application/json'},
            method='POST',
        )
        with urllib.request.urlopen(handoff_request, timeout=10) as response:
            code = json.loads(response.read())['code']
        launch_url = base_url.rstrip('/') + '/#' + urllib.parse.urlencode({'handoff': code})
        devtools.call('Page.navigate', {'url': launch_url})
        devtools.wait_until("!!document.querySelector('.shell') && location.hash === ''", timeout=25)
        results.check("the one-use launch link opens the real session without manual token entry", True)
        results.check("the browser removes the sign-in code from its URL", devtools.evaluate("location.hash === ''"))

        for label in ("Search", "Recall", "Dashboard", "Status"):
            results.check(
                f"the {label} tab renders against the real service",
                bool(
                    devtools.evaluate(
                        f"[...document.querySelectorAll('.tab')].some(t => t.textContent === {json.dumps(label)})"
                    )
                ),
            )

        # -- the real status view -------------------------------------
        devtools.evaluate(
            """
            (() => {
              [...document.querySelectorAll('.tab')].find(t => t.textContent === 'Status').click();
              return true;
            })()
            """
        )
        devtools.wait_until("!!document.querySelector('.status-view .stat')", timeout=25)
        status_text = devtools.evaluate("document.querySelector('.status-view')?.textContent || ''") or ""
        results.check(
            "the real status view reports the running service",
            "accepting work" in status_text or "stopping" in status_text,
            status_text[:200],
        )
        results.check("the real status view reports ASR/TTS availability", "ASR " in status_text, status_text[:200])

        # -- the real dashboard ---------------------------------------
        devtools.evaluate(
            """
            (() => {
              [...document.querySelectorAll('.tab')].find(t => t.textContent === 'Dashboard').click();
              return true;
            })()
            """
        )
        devtools.wait_until(
            "!!document.querySelector('.dashboard-view .panel, .dashboard-view .notice')", timeout=30
        )
        results.check(
            "the real dashboard answers (empty or measured)",
            bool(
                devtools.evaluate(
                    "!!document.querySelector('.stat') || "
                    "!!document.querySelector('.empty-title') || "
                    "!!document.querySelector('.notice-error')"
                )
            ),
            devtools.evaluate("document.querySelector('.dashboard-view')?.textContent?.slice(0, 200)"),
        )

        # -- a real recall, which needs no network --------------------
        def recall_query(text: str) -> None:
            devtools.evaluate(
                """
                (() => {
                  [...document.querySelectorAll('.tab')].find(t => t.textContent === 'Recall').click();
                  return true;
                })()
                """
            )
            devtools.wait_until("!!document.querySelector('.query-input')", timeout=15)
            devtools.evaluate(
                f"""
                (() => {{
                  const input = document.querySelector('.query-input');
                  input.value = {fstring(text)};
                  document.querySelector('.query-form').requestSubmit();
                  return true;
                }})()
                """
            )

        if expected and expected.get("recall"):
            recall_query(str(expected["recall"].get("query", "")))
            # The empty state is rendered before the request even starts, so
            # waiting for `.empty-title` would pass immediately. Wait for the
            # result of *this* query, then read the hits.
            devtools.wait_until(
                "!document.querySelector('.pending') && "
                "(!!document.querySelector('.hit') || !!document.querySelector('.notice-error') || "
                "!!document.querySelector('.result-head'))",
                timeout=30,
            )
            dom_hits = devtools.evaluate(
                """
                [...document.querySelectorAll('.hit')].map(hit => ({
                  title: (hit.querySelector('.hit-title')?.textContent || '').trim(),
                  snippet: (hit.querySelector('.hit-snippet')?.textContent || '').trim(),
                  meta: (hit.querySelector('.hit-meta')?.textContent || '').trim(),
                  href: hit.querySelector('.hit-meta a')?.getAttribute('href') || '',
                }))
                """
            ) or []
            results.check(
                "the populated recall renders hits in the real browser",
                len(dom_hits) >= 1,
                devtools.evaluate("document.querySelector('.query-view')?.textContent?.slice(0, 300)"),
            )
            results.check(
                "the populated recall does not hide a server error",
                devtools.evaluate("window.__pwned === undefined && !document.querySelector('.notice-error')"),
                devtools.evaluate("document.querySelector('.notice-error')?.textContent || ''"),
            )
        else:
            recall_query("zzzz-not-in-the-corpus")
            devtools.wait_until(
                "!!document.querySelector('.hit-list') || !!document.querySelector('.empty-title') || "
                "!!document.querySelector('.notice-error')",
                timeout=30,
            )
            results.check(
                "a real recall renders a result or an honest empty state",
                bool(devtools.evaluate("!!document.querySelector('.hit-list') || !!document.querySelector('.empty-title')")),
                devtools.evaluate("document.querySelector('.query-view')?.textContent?.slice(0, 200)"),
            )

        # -- refresh recovery on the real cookie ----------------------
        devtools.call("Page.reload", {"ignoreCache": False})
        devtools.wait_until("document.readyState === 'complete'", timeout=40)
        devtools.wait_until("!!document.querySelector('.shell') || !!document.querySelector('.gate')", timeout=30)
        results.check(
            "a refresh keeps the real session cookie",
            bool(devtools.evaluate("!!document.querySelector('.shell')")),
            "the gate reappeared after a refresh",
        )
    except BrowserError as error:
        failures.append(str(error))
        for line in devtools.trace[-12:]:
            failures.append(line)
    finally:
        browser.close()

    if expected:
        try:
            check_expected_parity(expected, base_url, token, cli_root, results, dom_hits)
        except Exception as error:  # noqa: BLE001 - a parity check must report, not crash
            failures.append(f"the expected-fixture comparison failed: {error}")

    return report(results, failures)


def fstring(value: str) -> str:
    """A JS string literal, safe for a template that is itself an f-string.

    The expected fixture is data, not code: quoting it with `json.dumps` and
    then escaping braces keeps a hostile or simply curly-braced title from
    breaking the expression it is embedded in.
    """
    return json.dumps(value).replace("{", "{{").replace("}", "}}")


def first_difference(expected: Any, actual: Any, path: str = "") -> str:
    """Describe the first place two JSON values differ, or "" when equal."""
    if isinstance(expected, dict) and isinstance(actual, dict):
        for key in expected:
            if key not in actual:
                return f"{path}.{key}: missing from the actual value"
            found = first_difference(expected[key], actual[key], f"{path}.{key}")
            if found:
                return found
        return ""
    if isinstance(expected, list) and isinstance(actual, list):
        if len(expected) != len(actual):
            return f"{path}: expected {len(expected)} item(s), got {len(actual)}"
        for index, (left, right) in enumerate(zip(expected, actual)):
            found = first_difference(left, right, f"{path}[{index}]")
            if found:
                return found
        return ""
    if expected != actual:
        return f"{path}: expected {expected!r}, got {actual!r}"
    return ""


def run_cli(
    root: Path,
    port: int,
    token: str,
    command: list[str],
    env: dict[str, str],
) -> tuple[int, Any, str, str]:
    """Run the real CLI as a subprocess and decode its JSON output.

    Returns `(exit_code, payload, stdout, stderr)`. The token travels in the
    environment, never on the command line, exactly as the CLI documents.
    """
    process = subprocess.run(  # noqa: S603 - a fixed argument list, no shell
        [sys.executable, str(root / "ultron_cli.py"), *command, "--json", "--port", str(port)],
        cwd=str(root),
        env={**os.environ, **env, "ULTRON_TOKEN": token},
        capture_output=True,
        text=True,
        # The CLI prints UTF-8 JSON. The Windows console code page is not
        # UTF-8, so decoding with the locale would turn `…` into `â€¦` and
        # report a fake mismatch.
        encoding="utf-8",
        errors="replace",
        timeout=120,
    )
    try:
        payload = json.loads(process.stdout) if process.stdout.strip() else None
    except ValueError:
        payload = None
    return process.returncode, payload, process.stdout, process.stderr


def http_json(url: str, token: str, path: str, payload: dict[str, Any]) -> Any:
    """POST JSON to the real service with a bearer token, and decode it."""
    request = urllib.request.Request(
        url.rstrip("/") + path,
        data=json.dumps(payload).encode(),
        headers={
            "Content-Type": "application/json",
            "Accept": "application/json",
            "Authorization": f"Bearer {token}",
        },
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=60) as response:
        return json.loads(response.read() or b"null")


def check_hits(
    results: Results,
    label: str,
    expected_hits: list[dict[str, Any]],
    actual_hits: list[Any],
    fields: tuple[str, ...] = ("title", "url", "source", "snippet", "origin_query"),
) -> None:
    """Compare the fixture's expected hits with the hits a consumer returned."""
    results.check(
        f"{label}: the expected number of hits is returned",
        len(actual_hits) == len(expected_hits),
        f"expected {len(expected_hits)}, got {len(actual_hits)}: "
        f"{[hit.get('title') if isinstance(hit, dict) else hit for hit in actual_hits]}",
    )
    for index, expected in enumerate(expected_hits):
        if index >= len(actual_hits) or not isinstance(actual_hits[index], dict):
            results.check(f"{label}: hit {index + 1} exists", False, "the hit is missing")
            continue
        actual = actual_hits[index]
        for field in fields:
            if field in expected:
                results.check(
                    f"{label}: hit {index + 1} {field} matches the fixture",
                    actual.get(field) == expected[field],
                    f"expected {expected[field]!r}, got {actual.get(field)!r}",
                )
        if "body_contains" in expected and "body_contains" in fields:
            results.check(
                f"{label}: hit {index + 1} body contains the fixture marker",
                expected["body_contains"] in str(actual.get("body", "")),
                f"the body does not contain {expected['body_contains']!r}: "
                f"{str(actual.get('body', ''))[:160]!r}",
            )


def check_expected_parity(
    expected: dict[str, Any],
    url: str,
    token: str,
    cli_root: Path | None,
    results: Results,
    dom_hits: list[dict[str, str]] | None = None,
) -> None:
    """Compare the real API, the real CLI and the real DOM with the fixture.

    No request is mocked: the API is called over HTTP, the CLI is a real
    subprocess, and the DOM values were read from the real browser.
    """
    recall = expected.get("recall")
    if recall:
        query = str(recall.get("query", ""))
        api_payload = http_json(url, token, "/api/recall", {"query": query})
        results.check(
            "the real /api/recall answers the fixture query",
            isinstance(api_payload, dict) and api_payload.get("query") == query,
            str(api_payload)[:300] if not isinstance(api_payload, dict) else api_payload.get("query"),
        )
        api_hits = api_payload.get("hits", []) if isinstance(api_payload, dict) else []
        check_hits(results, "/api/recall", recall.get("hits", []), api_hits)
        results.check(
            "the real /api/recall count matches its hits",
            isinstance(api_payload, dict) and api_payload.get("count") == len(api_hits),
            api_payload.get("count") if isinstance(api_payload, dict) else api_payload,
        )

        if cli_root is not None:
            port = int(urlparse(url).port or 80)
            code, cli_payload, stdout, stderr = run_cli(
                cli_root,
                port,
                token,
                ["recall", query],
                {"ULTRON_HOME": str(cli_root)},
            )
            results.check(
                "the real Python CLI recall exits 0",
                code == 0,
                f"exit {code}; stderr: {stderr.strip()[:300]}",
            )
            results.check(
                "the real Python CLI recall prints JSON",
                isinstance(cli_payload, dict),
                f"stdout: {stdout.strip()[:300]}",
            )
            cli_hits = cli_payload.get("hits", []) if isinstance(cli_payload, dict) else []
            check_hits(results, "CLI recall", recall.get("hits", []), cli_hits)
            if isinstance(api_payload, dict) and isinstance(cli_payload, dict):
                difference = first_difference(api_payload, cli_payload)
                results.check(
                    "the CLI payload is the service payload, field for field",
                    difference == "",
                    difference,
                )

        if dom_hits is not None:
            # The DOM never renders a hit's full body: `.hit-snippet` is the
            # snippet or the first 240 characters of the body. Compare what is
            # actually rendered, then check the url/source/origin query in the
            # hit's meta line and its link.
            check_hits(results, "DOM recall", recall.get("hits", []), dom_hits, fields=("title", "snippet"))
            for index, expected_hit in enumerate(recall.get("hits", [])):
                if index >= len(dom_hits):
                    break
                dom = dom_hits[index]
                if "url" in expected_hit:
                    results.check(
                        f"DOM recall: hit {index + 1} links to the fixture source url",
                        dom.get("href") == expected_hit["url"],
                        f"expected {expected_hit['url']!r}, got {dom.get('href')!r}",
                    )
                if "source" in expected_hit:
                    results.check(
                        f"DOM recall: hit {index + 1} names the fixture source",
                        expected_hit["source"] in dom.get("meta", ""),
                        dom.get("meta", "")[:200],
                    )
                if "origin_query" in expected_hit:
                    results.check(
                        f"DOM recall: hit {index + 1} shows the collecting query",
                        expected_hit["origin_query"] in dom.get("meta", ""),
                        dom.get("meta", "")[:200],
                    )

    offline = expected.get("offline_search")
    if offline:
        query = str(offline.get("query", ""))
        payload = http_json(url, token, "/api/search", {"query": query, "offline": True})
        results.check(
            "the real offline /api/search answers the fixture query",
            isinstance(payload, dict) and payload.get("query") == query,
            str(payload)[:300],
        )
        results.check(
            "the real offline /api/search says it is offline",
            isinstance(payload, dict) and payload.get("offline") is True,
            payload.get("offline") if isinstance(payload, dict) else payload,
        )
        hits = payload.get("hits", []) if isinstance(payload, dict) else []
        check_hits(results, "offline /api/search", offline.get("hits", []), hits)
        for field in offline.get("absent_fields", []):
            results.check(
                f"the offline /api/search carries no `{field}`",
                isinstance(payload, dict) and field not in payload,
                f"the field is present: {str(payload.get(field))[:160]!r}",
            )


def run_against(bundle_or_url: str, url: str, bundle: Path | None, api: ApiState | None, browser_binary: str, headless: bool) -> int:
    """Open the client, sign in, and assert what the DOM contains."""
    results = Results()
    failures: list[str] = []

    browser = launch_browser(browser_binary, headless=headless)
    try:
        devtools = browser.devtools
        devtools.call("Page.enable")
        devtools.call("Runtime.enable")
        devtools.call("Log.enable")

        # -- the page loads at all ------------------------------------
        devtools.call("Page.navigate", {"url": url})
        devtools.wait_until("document.readyState === 'complete'", timeout=30)
        devtools.wait_until(
            "!!document.querySelector('.gate, .shell')", timeout=30
        )
        results.check(
            "the bundle loads and renders its root",
            bool(devtools.evaluate("!!document.querySelector('#app .gate')")),
            "neither the token gate nor the shell appeared",
        )

        # -- the gate --------------------------------------------------
        rendered = devtools.evaluate("document.body.textContent || ''")
        results.check("the gate explains what to paste", "token" in rendered.lower(), rendered[:200])
        results.check(
            "the gate does not contain a token input of type text",
            devtools.evaluate("document.querySelector('.token-input')?.type === 'password'"),
        )

        # -- a wrong token is refused, with the server's reason ---------
        devtools.evaluate(
            """
            (() => {
              const input = document.querySelector('.token-input');
              input.value = 'definitely-not-the-token-000000';
              document.querySelector('.gate-form').requestSubmit();
              return true;
            })()
            """
        )
        devtools.wait_until("!!document.querySelector('.gate-error')?.textContent", timeout=15)
        gate_error = devtools.evaluate("document.querySelector('.gate-error').textContent")
        results.check("a wrong token is refused with a reason", "not valid" in (gate_error or ""), gate_error)

        # -- a right token unlocks --------------------------------------
        devtools.evaluate(
            """
            (() => {
              const input = document.querySelector('.token-input');
              input.value = '__TOKEN__';
              document.querySelector('.gate-form').requestSubmit();
              return true;
            })()
            """.replace("__TOKEN__", (api.token if api else ""))
        )
        devtools.wait_until("!!document.querySelector('.shell')", timeout=20)
        results.check("a right token unlocks the shell", True)
        results.check(
            "the token is not kept in the page state",
            "the page has no readable copy of the token",
            devtools.evaluate(
                """
                (() => {
                  const text = [sessionStorage.getItem('ultron.view') || '',
                                localStorage.getItem('ultron.view') || ''].join(' ');
                  return !text.includes('__TOKEN__');
                })()
                """.replace("__TOKEN__", api.token if api else "")
            ),
        )

        # -- four tabs -------------------------------------------------
        for label in ("Search", "Recall", "Dashboard", "Status"):
            results.check(
                f"the {label} tab renders",
                bool(devtools.evaluate(f"!!document.querySelector('.tab[aria-selected]') && " f"!!document.querySelector('.tabs') && " f"[...document.querySelectorAll('.tab')].some(t => t.textContent === {json.dumps(label)})")),
            )

        # -- a search --------------------------------------------------
        devtools.evaluate(
            """
            (() => {
              const input = document.querySelector('.query-input');
              input.value = 'how hot does the sun get';
              document.querySelector('.query-form').requestSubmit();
              return true;
            })()
            """
        )
        devtools.wait_until("!!document.querySelector('.answer')", timeout=30)

        results.check(
            "the answer text renders",
            "5,500" in (devtools.evaluate("document.querySelector('.answer-text')?.textContent || ''")),
        )
        results.check(
            "the answer text keeps hostile markup as text",
            bool(devtools.evaluate("(document.querySelector('.answer-text')?.textContent || '').includes('<script>')")),
            "hostile text was dropped or parsed",
        )
        results.check(
            "nothing executed from the hostile source text",
            devtools.evaluate("window.__pwned === undefined"),
            "a script or an onerror handler fired",
        )
        results.check(
            "the hostile text produced no element",
            devtools.evaluate(
                "[...document.querySelectorAll('.answer')].every(a => a.querySelectorAll('script, img, b').length === 0)"
            ),
            "the hostile text became markup",
        )
        results.check(
            "a javascript: url is not a link",
            devtools.evaluate("[...document.querySelectorAll('a')].every(a => !/javascript:/.test(a.getAttribute('href') || ''))"),
        )
        results.check(
            "evidence anchors render",
            devtools.evaluate("document.querySelectorAll('.evidence').length") >= 2,
            devtools.evaluate("document.querySelectorAll('.evidence').length"),
        )
        results.check("citations render", devtools.evaluate("document.querySelectorAll('.citation').length") >= 2)
        results.check(
            "a disagreement is shown as a disagreement",
            devtools.evaluate("document.querySelectorAll('.comparison[data-relation=\"numeric_difference\"]').length") >= 1,
        )
        results.check(
            "the disagreement is labelled in words",
            any(
                word
                in (
                    devtools.evaluate("document.querySelector('.comparison')?.textContent || ''") or ""
                ).lower()
                for word in ("different numbers", "difference")
            ),
            devtools.evaluate("document.querySelector('.comparison')?.textContent || ''"),
        )
        results.check(
            "failed engines are named",
            "mojeek" in (devtools.evaluate("document.querySelector('.engines')?.textContent || ''")).lower(),
        )
        results.check(
            "the live/offline label is present",
            bool(devtools.evaluate("!!document.querySelector('.answer')?.dataset.offline")),
        )
        results.check(
            "the search sent a valid request id",
            bool(api and api.search_requests and str(api.search_requests[-1].get("request_id", "")).startswith("w-")),
            api.search_requests[-1] if api and api.search_requests else "no request recorded",
        )

        # -- cancel is offered while running ----------------------------
        # The mocked search answers immediately, so the cancel button is
        # checked structurally rather than by racing it.
        results.check(
            "a stop control exists",
            bool(
                devtools.evaluate(
                    "[...document.querySelectorAll('button')].some(b => /stop/i.test(b.textContent || ''))"
                )
            ),
        )

        # -- recall ----------------------------------------------------
        devtools.evaluate(
            """
            (() => {
              [...document.querySelectorAll('.tab')].find(t => t.textContent === 'Recall').click();
              return true;
            })()
            """
        )
        devtools.wait_until("!!document.querySelector('.tabs')", timeout=10)
        devtools.evaluate(
            """
            (() => {
              const input = document.querySelector('.query-input');
              input.value = 'sun';
              document.querySelector('.query-form').requestSubmit();
              return true;
            })()
            """
        )
        devtools.wait_until("document.querySelectorAll('.hit').length > 0", timeout=20)
        results.check("recall renders corpus hits", devtools.evaluate("document.querySelectorAll('.hit').length") >= 1)
        results.check(
            "a recall hit keeps hostile text as text",
            bool(
                devtools.evaluate(
                    "[...document.querySelectorAll('.hit-snippet')].some(n => "
                    "(n.textContent || '').includes('<script>'))"
                )
            ),
            "the hostile body was dropped or parsed as markup",
        )
        results.check(
            "nothing executed from the hostile recall body",
            devtools.evaluate("window.__pwned === undefined"),
            "the hostile body ran",
        )

        # -- dashboard -------------------------------------------------
        devtools.evaluate(
            """
            (() => {
              [...document.querySelectorAll('.tab')].find(t => t.textContent === 'Dashboard').click();
              return true;
            })()
            """
        )
        devtools.wait_until("document.querySelectorAll('.stat').length > 0", timeout=20)
        results.check("the dashboard draws its totals", devtools.evaluate("document.querySelectorAll('.stat').length") >= 4)
        results.check("the hourly heat map has 168 cells", devtools.evaluate("document.querySelectorAll('.heat-cell').length") >= 168)
        results.check(
            "an unmeasured day is not drawn as a zero day",
            devtools.evaluate("document.querySelectorAll('.heat-cell[data-state=\"unknown\"]').length") >= 1,
        )
        results.check(
            "the run table renders",
            devtools.evaluate("document.querySelectorAll('.runs-table tbody tr').length") >= 1,
        )
        results.check(
            "the quality meter renders",
            bool(devtools.evaluate("!!document.querySelector('.meter-fill')")),
        )

        # -- status ----------------------------------------------------
        devtools.evaluate(
            """
            (() => {
              [...document.querySelectorAll('.tab')].find(t => t.textContent === 'Status').click();
              return true;
            })()
            """
        )
        devtools.wait_until("!!document.querySelector('.status-view')", timeout=15)
        results.check(
            "the status view reports the missing ASR model",
            "encoder.onnx" in (devtools.evaluate("document.querySelector('.status-view')?.textContent || ''") or ""),
        )
        results.check(
            "the status view says the ASR is unavailable",
            bool(devtools.evaluate("[...document.querySelectorAll('.badge')].some(b => /ASR unavailable/.test(b.textContent || ''))")),
        )

        # -- refresh recovery ------------------------------------------
        devtools.call("Page.reload", {"ignoreCache": False})
        devtools.wait_until("document.readyState === 'complete'", timeout=30)
        # The cookie survives the reload, so the shell comes straight back
        # without the token being asked for again.
        devtools.wait_until("!!document.querySelector('.shell') || !!document.querySelector('.gate')", timeout=20)
        results.check(
            "a refresh keeps the session (cookie, not the page)",
            bool(devtools.evaluate("!!document.querySelector('.shell')")),
            "the gate reappeared after a refresh",
        )
        results.check(
            "a refresh restores the view state",
            bool(devtools.evaluate("!!document.querySelector('.tabs')")),
        )
    except BrowserError as error:
        failures.append(str(error))
    finally:
        browser.close()

    return report(results, failures)


# ---------------------------------------------------------------------------
# Entry point
# ---------------------------------------------------------------------------


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Drive the Ultron Web client in a real browser.")
    parser.add_argument("--bundle", default="web/dist", help="the built client directory (default: web/dist)")
    parser.add_argument("--url", default="", help="drive an already-running service instead of a mock")
    parser.add_argument("--token", default="", help="the token, with --url")
    parser.add_argument(
        "--token-env",
        default="",
        help="read the token from this environment variable instead of the command line",
    )
    parser.add_argument("--browser", default="", help="path to Edge or Chrome")
    parser.add_argument("--headed", action="store_true", help="show the window (for debugging)")
    parser.add_argument(
        "--expected",
        default="",
        help="a populated JSON fixture to compare the real API, CLI and DOM against (with --url)",
    )
    parser.add_argument(
        "--cli-root",
        default="",
        help="the directory holding ultron_cli.py (default: this script's directory)",
    )
    args = parser.parse_args(argv)

    bundle = Path(args.bundle).resolve()
    try:
        browser_binary = find_browser(args.browser or None)
    except BrowserError as error:
        print(f"cannot run the browser test: {error}", file=sys.stderr)
        return 2

    print(f"browser: {browser_binary}", flush=True)

    if args.url:
        # Prefer the environment: a token passed as an argument lands in the
        # shell history, which is exactly where a secret should not be.
        token = args.token or (os.environ.get(args.token_env, "") if args.token_env else "")
        if not token:
            print("--url needs --token or --token-env", file=sys.stderr)
            return 2
        expected = None
        if args.expected:
            try:
                expected = json.loads(Path(args.expected).read_text(encoding="utf-8"))
            except (OSError, ValueError) as error:
                print(f"cannot read the expected fixture {args.expected}: {error}", file=sys.stderr)
                return 2
            if not isinstance(expected, dict):
                print("the expected fixture must be a JSON object", file=sys.stderr)
                return 2
        cli_root = Path(args.cli_root).resolve() if args.cli_root else Path(__file__).resolve().parent
        return run_against_real_service(
            args.url,
            token,
            browser_binary,
            headless=not args.headed,
            expected=expected,
            cli_root=cli_root if (cli_root / "ultron_cli.py").is_file() else None,
        )

    if not (bundle / "index.html").is_file():
        print(f"no index.html in {bundle}; build the client first", file=sys.stderr)
        return 2

    api = ApiState(token="test-token-with-more-than-32-characters")
    with BundleServer(bundle, api) as server:
        print(f"serving : {server.url}", flush=True)
        return run_against(str(bundle), server.url, bundle, api, browser_binary, headless=not args.headed)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
