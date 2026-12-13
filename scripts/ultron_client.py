"""HTTP and websocket client for the Rust Ultron service.

The Rust service owns the *decisions*: the speech recognition, the clap
detection, the search, the synthesis. This module only speaks the
protocol — it sends requests and renders the answers.

Only the standard library is used for HTTP, so the launcher works on a
bare Python install. The websocket client is optional: `websockets` is
listed in the requirements file, but the audio bridge degrades to a clear
error message when it is missing, instead of failing to start at all.
"""

from __future__ import annotations

import json
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from typing import Any

from ultron_protocol import AUDIO_PATH, parse_message
from ultron_token import redact

#: The default request timeout, in seconds.
DEFAULT_TIMEOUT = 30.0

#: The header that carries the bearer token.
AUTH_HEADER = "Authorization"


class ServiceError(Exception):
    """The service could not be reached, or answered with an error."""

    def __init__(self, message: str, status: int | None = None, body: str = "") -> None:
        super().__init__(message)
        self.status = status
        self.body = body
        self.code: str | None = None
        self.request_id: str | None = None
        try:
            envelope = json.loads(body).get("error", {})
            if isinstance(envelope, dict):
                if isinstance(envelope.get("code"), str):
                    self.code = envelope["code"]
                if isinstance(envelope.get("request_id"), str):
                    self.request_id = envelope["request_id"]
        except (ValueError, AttributeError):
            pass


@dataclass
class ServiceClient:
    """A thin HTTP client for the Rust service."""

    host: str = "127.0.0.1"
    port: int = 4760
    token: str = ""
    timeout: float = DEFAULT_TIMEOUT

    @property
    def base_url(self) -> str:
        """The root URL of the service."""
        return f"http://{self.host}:{self.port}"

    def url(self, path: str) -> str:
        """The absolute URL of a path."""
        return f"{self.base_url}/{path.lstrip('/')}"

    def headers(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        """The request headers, including the bearer token."""
        headers = {
            "Accept": "application/json",
            "User-Agent": "Ultron-Python/0.1",
        }
        if self.token:
            headers[AUTH_HEADER] = f"Bearer {self.token}"
        if extra:
            headers.update(extra)
        return headers

    # -- requests ----------------------------------------------------------

    def request(
        self,
        method: str,
        path: str,
        payload: dict[str, Any] | None = None,
        params: dict[str, Any] | None = None,
        timeout: float | None = None,
    ) -> tuple[int, Any]:
        """Perform a request and return `(status, decoded_body)`.

        A non-2xx status raises `ServiceError`, because a CLI that prints
        an error body as if it were a result is worse than one that fails
        loudly.
        """
        url = self.url(path)
        if params:
            query = urllib.parse.urlencode(
                {k: v for k, v in params.items() if v is not None}
            )
            if query:
                url = f"{url}?{query}"
        body = None
        headers = self.headers()
        if payload is not None:
            body = json.dumps(payload).encode("utf-8")
            headers["Content-Type"] = "application/json"
        request = urllib.request.Request(url, data=body, headers=headers, method=method)
        try:
            with urllib.request.urlopen(request, timeout=timeout or self.timeout) as response:
                raw = response.read()
                status = response.status
        except urllib.error.HTTPError as exc:
            raw = exc.read() if hasattr(exc, "read") else b""
            text = raw.decode("utf-8", errors="replace")
            raise ServiceError(
                f"the service answered {exc.code}: {_short(text)}",
                status=exc.code,
                body=text,
            ) from exc
        except urllib.error.URLError as exc:
            raise ServiceError(
                f"could not reach the Ultron service at {self.base_url}: {exc.reason}"
            ) from exc
        except OSError as exc:
            raise ServiceError(
                f"could not reach the Ultron service at {self.base_url}: {exc}"
            ) from exc
        return status, _decode(raw)

    def get(self, path: str, **kwargs: Any) -> Any:
        """A `GET` request."""
        _status, body = self.request("GET", path, **kwargs)
        return body

    def post(self, path: str, payload: dict[str, Any] | None = None, **kwargs: Any) -> Any:
        """A `POST` request."""
        _status, body = self.request("POST", path, payload=payload, **kwargs)
        return body

    # -- health ------------------------------------------------------------

    def ping(self) -> bool:
        """Whether the service answers at all."""
        try:
            self.get("/api/health", timeout=5)
        except ServiceError:
            return False
        return True

    def describe(self) -> dict[str, Any]:
        """A human-readable description of the connection."""
        return {
            "base_url": self.base_url,
            "token": redact(self.token) if self.token else None,
            "audio_path": AUDIO_PATH,
        }


def _decode(raw: bytes) -> Any:
    """Decode a response body as JSON, falling back to text."""
    if not raw:
        return None
    text = raw.decode("utf-8", errors="replace")
    try:
        return json.loads(text)
    except ValueError:
        return text


def _short(text: str, limit: int = 400) -> str:
    """Shorten a text for an error message."""
    text = text.strip()
    return text if len(text) <= limit else text[:limit] + "…"


def build_client(
    host: str | None = None,
    port: int | None = None,
    token: str | None = None,
    timeout: float = DEFAULT_TIMEOUT,
) -> ServiceClient:
    """Build a client from the environment and the persisted token."""
    from ultron_paths import default_host, default_port
    from ultron_token import resolve_token

    return ServiceClient(
        host=host or default_host(),
        port=port or default_port(),
        token=token if token is not None else resolve_token(),
        timeout=timeout,
    )


# --- Websocket ---------------------------------------------------------------


def websocket_available() -> bool:
    """Whether the `websockets` package is importable."""
    try:
        import websockets  # noqa: F401
    except ImportError:
        return False
    return True


def audio_ws_url(host: str, port: int) -> str:
    """The websocket URL of the audio channel."""
    return f"ws://{host}:{port}{AUDIO_PATH}"


async def open_audio_socket(
    host: str,
    port: int,
    token: str,
    extra_headers: dict[str, str] | None = None,
):
    """Open the audio websocket with the bearer token in the handshake.

    The token travels in the `Authorization` header of the HTTP upgrade,
    which is why the server needs the same token as the REST API.
    """
    try:
        import websockets
    except ImportError as exc:  # pragma: no cover - depends on the environment
        raise ServiceError(
            "the `websockets` package is missing; install the requirements with\n"
            "    python -m pip install -r requirements.txt"
        ) from exc

    headers = dict(extra_headers or {})
    if token:
        headers[AUTH_HEADER] = f"Bearer {token}"
    # `websockets` renamed the handshake argument across versions.
    try:
        return await websockets.connect(
            audio_ws_url(host, port),
            additional_headers=headers,
        )
    except TypeError:
        return await websockets.connect(
            audio_ws_url(host, port),
            extra_headers=headers,
        )


def parse_event(raw: str | bytes) -> dict[str, Any]:
    """Parse an event frame, raising `ProtocolError` when it is invalid."""
    return parse_message(raw)


__all__ = [
    "AUTH_HEADER",
    "DEFAULT_TIMEOUT",
    "ServiceClient",
    "ServiceError",
    "audio_ws_url",
    "build_client",
    "open_audio_socket",
    "parse_event",
    "websocket_available",
]
