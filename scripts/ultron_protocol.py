"""The wire protocol between the Python audio bridge and the Rust service.

This module is the **single source of truth** for the protocol. The Rust
side implements the same contract; if one side changes, both change.

Transport
---------
* HTTP on `127.0.0.1`, port `4760` by default (`ULTRON_PORT` overrides it).
* Every HTTP request carries `Authorization: Bearer <token>`.
* The token is persisted in `<data dir>/runtime-token` and handed to the
  Rust service through the `ULTRON_TOKEN` environment variable.

Audio websocket
---------------
* Path: `/api/audio`.
* The websocket handshake carries the same `Authorization` header.
* The **first** message is a JSON text frame:

      {"type": "configure", "sample_rate": 48000, "channels": 1}

* Every following **binary** frame is one chunk of mono float32 PCM:

      [u64 sequence LE][u32 sample_rate LE][u16 channels LE][u16 reserved=0][PCM]

  The payload is little-endian float32, **interleaved** according to
  `channels` (so `channels == 1` means mono). At most `MAX_FRAMES_PER_CHUNK`
  frames are sent per binary message; a longer capture is split.

Events (Rust -> Python, JSON text frames)
------------------------------------------
      {"type": "state",    "state": "idle" | "listening" | "speaking" | ...}
      {"type": "wake"}
      {"type": "transcript", "text": "..."}
      {"type": "playback", "sample_rate": 22050, "samples": [...], "playback_id": "..."}

Replies (Python -> Rust, JSON text frames)
------------------------------------------
      {"type": "playback_done", "playback_id": "...", "ok": true, "error": null}

The `playback_done` reply is **mandatory**: the Rust service keeps a reply
timeout, and a missing reply makes it treat the playback as failed.
"""

from __future__ import annotations

import struct
from dataclasses import dataclass
from typing import Any, Final

# --- Constants --------------------------------------------------------------

#: The websocket path of the audio channel.
AUDIO_PATH: Final = "/api/audio"

#: The size of the binary frame header, in bytes.
#: u64 sequence + u32 sample_rate + u16 channels + u16 reserved.
HEADER_SIZE: Final = 16

#: The maximum number of frames (samples per channel) in one binary message.
#: At 48 kHz this is 100 ms of audio, which keeps a frame comfortably inside
#: the MTU budget of a loopback socket and gives the server a bounded unit
#: of work per message.
MAX_FRAMES_PER_CHUNK: Final = 4800

#: The nominal capture chunk size, in milliseconds.
CHUNK_MS: Final = 100

#: The header layout: `<` little-endian, no padding.
HEADER_STRUCT: Final = struct.Struct("<QIHH")

# --- Event / message type names ---------------------------------------------

TYPE_CONFIGURE: Final = "configure"
TYPE_STATE: Final = "state"
TYPE_WAKE: Final = "wake"
TYPE_TRANSCRIPT: Final = "transcript"
TYPE_PLAYBACK: Final = "playback"
TYPE_PLAYBACK_DONE: Final = "playback_done"


# --- Errors -----------------------------------------------------------------


class ProtocolError(Exception):
    """A frame that does not obey the protocol."""


# --- Binary chunk codec ----------------------------------------------------


@dataclass(frozen=True)
class AudioChunk:
    """One decoded binary audio frame."""

    sequence: int
    sample_rate: int
    channels: int
    samples: bytes

    @property
    def frames(self) -> int:
        """The number of frames (samples per channel) in the payload."""
        if self.channels <= 0:
            return 0
        return len(self.samples) // (4 * self.channels)

    @property
    def duration_seconds(self) -> float:
        """The duration of the chunk, in seconds."""
        if self.sample_rate <= 0:
            return 0.0
        return self.frames / self.sample_rate


def encode_chunk(
    samples: bytes,
    sequence: int,
    sample_rate: int,
    channels: int = 1,
) -> bytes:
    """Encode a PCM payload into a binary protocol frame.

    `samples` is the raw little-endian float32 payload, already interleaved.
    """
    if channels <= 0:
        raise ProtocolError("channels must be positive")
    if sample_rate <= 0:
        raise ProtocolError("sample_rate must be positive")
    if len(samples) % (4 * channels) != 0:
        raise ProtocolError("PCM payload is not a whole number of frames")
    frames = len(samples) // (4 * channels)
    if frames > MAX_FRAMES_PER_CHUNK:
        raise ProtocolError(
            f"chunk holds {frames} frames, the limit is {MAX_FRAMES_PER_CHUNK}"
        )
    header = HEADER_STRUCT.pack(sequence, sample_rate, channels, 0)
    return header + samples


def decode_chunk(payload: bytes) -> AudioChunk:
    """Decode a binary protocol frame.

    Raises [`ProtocolError`] when the frame is too short, misaligned or
    declares an impossible channel count.
    """
    if len(payload) < HEADER_SIZE:
        raise ProtocolError(
            f"audio frame is {len(payload)} bytes, the header alone needs {HEADER_SIZE}"
        )
    sequence, sample_rate, channels, reserved = HEADER_STRUCT.unpack_from(payload, 0)
    if reserved != 0:
        raise ProtocolError(f"reserved header field must be 0, got {reserved}")
    if channels == 0:
        raise ProtocolError("audio frame declares 0 channels")
    if sample_rate == 0:
        raise ProtocolError("audio frame declares a sample rate of 0")
    body = payload[HEADER_SIZE:]
    if len(body) % (4 * channels) != 0:
        raise ProtocolError("audio payload is not a whole number of frames")
    return AudioChunk(
        sequence=sequence,
        sample_rate=sample_rate,
        channels=channels,
        samples=body,
    )


def split_payload(payload: bytes, channels: int) -> list[bytes]:
    """Split a PCM payload into chunks of at most `MAX_FRAMES_PER_CHUNK`.

    The last chunk may be shorter.
    """
    if channels <= 0:
        raise ProtocolError("channels must be positive")
    frame_bytes = 4 * channels
    if len(payload) % frame_bytes != 0:
        raise ProtocolError("PCM payload is not a whole number of frames")
    total_frames = len(payload) // frame_bytes
    limit_frames = MAX_FRAMES_PER_CHUNK
    pieces: list[bytes] = []
    start = 0
    while start < total_frames:
        end = min(start + limit_frames, total_frames)
        pieces.append(payload[start * frame_bytes : end * frame_bytes])
        start = end
    return pieces


# --- JSON message helpers ---------------------------------------------------


def configure_message(sample_rate: int, channels: int = 1) -> dict[str, Any]:
    """The first message of the audio websocket."""
    return {
        "type": TYPE_CONFIGURE,
        "sample_rate": int(sample_rate),
        "channels": int(channels),
    }


def playback_done_message(
    playback_id: str, ok: bool = True, error: str | None = None
) -> dict[str, Any]:
    """The reply that closes a playback round trip."""
    return {
        "type": TYPE_PLAYBACK_DONE,
        "playback_id": playback_id,
        "ok": bool(ok),
        "error": error,
    }


def parse_message(raw: str | bytes) -> dict[str, Any]:
    """Parse a JSON text frame into a dictionary.

    Raises [`ProtocolError`] when the frame is not a JSON object.
    """
    import json

    if isinstance(raw, bytes):
        try:
            raw = raw.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise ProtocolError(f"text frame is not UTF-8: {exc}") from exc
    try:
        message = json.loads(raw)
    except ValueError as exc:
        raise ProtocolError(f"text frame is not valid JSON: {exc}") from exc
    if not isinstance(message, dict):
        raise ProtocolError("a protocol message must be a JSON object")
    return message


def message_type(message: dict[str, Any]) -> str:
    """The `type` field of a message, or an empty string."""
    value = message.get("type")
    return value if isinstance(value, str) else ""
