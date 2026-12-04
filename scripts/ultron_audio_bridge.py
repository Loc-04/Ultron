"""The continuous Python audio bridge.

Python does the things a Python process does well on Windows:

* **capture** the microphone with `sounddevice`, at the device's *native*
  sample rate and in 100 ms chunks;
* **transport** the PCM to the Rust service over a websocket;
* **play back** the synthesised answer on the speakers.

Python does **not** decide anything. The clap detection, the speech
recognition, the search and the synthesis all happen in Rust. Python
never writes the microphone audio to disk — the samples live in memory
for the duration of one chunk and are then dropped.

Privacy rules that are not negotiable
-------------------------------------
* No raw audio is ever persisted.
* No transcript is ever persisted by the bridge.
* The only thing written to disk is a *metric* summary (counters, no
  audio, no text).

Bounded stream
--------------
The capture stream is bounded: the bridge sends at most
`MAX_FRAMES_PER_CHUNK` frames per binary message and drops whatever
exceeds the configured budget, counting the drops. A device that
misbehaves — or a server that stops reading — must not turn into an
unbounded memory growth or an unbounded queue.
"""

from __future__ import annotations

import asyncio
import json
import os
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

from ultron_protocol import (
    CHUNK_MS,
    MAX_FRAMES_PER_CHUNK,
    TYPE_PLAYBACK,
    TYPE_STATE,
    TYPE_TRANSCRIPT,
    TYPE_WAKE,
    AudioChunk,
    ProtocolError,
    configure_message,
    decode_chunk,
    encode_chunk,
    message_type,
    playback_done_message,
)

#: How many audio messages may be in flight before the sender waits.
#: A bounded queue is what keeps a stalled server from piling up audio.
MAX_PENDING_CHUNKS = 16

#: The default reconnect backoff, in seconds.
RECONNECT_BACKOFF_MIN = 1.0
RECONNECT_BACKOFF_MAX = 15.0

#: The default number of reconnect attempts before giving up.
#: `None` means "keep trying forever", which is what a background
#: service wants.
DEFAULT_RECONNECT_ATTEMPTS: int | None = None


class AudioBridgeError(Exception):
    """The bridge could not run."""


@dataclass
class BridgeMetrics:
    """Counters describing what the bridge has done.

    These contain **no audio and no text** — only counts and timings — so
    they can be written to disk without recording anything the user said.
    """

    chunks_sent: int = 0
    frames_sent: int = 0
    bytes_sent: int = 0
    chunks_dropped: int = 0
    frames_dropped: int = 0
    connections: int = 0
    reconnects: int = 0
    transcripts: int = 0
    wakes: int = 0
    playbacks: int = 0
    playbacks_ok: int = 0
    playbacks_failed: int = 0
    errors: int = 0
    started_at: float = field(default_factory=time.time)
    last_error: str | None = None

    def as_dict(self) -> dict[str, Any]:
        """The metrics as a plain dictionary."""
        return {
            "chunks_sent": self.chunks_sent,
            "frames_sent": self.frames_sent,
            "bytes_sent": self.bytes_sent,
            "chunks_dropped": self.chunks_dropped,
            "frames_dropped": self.frames_dropped,
            "connections": self.connections,
            "reconnects": self.reconnects,
            "transcripts": self.transcripts,
            "wakes": self.wakes,
            "playbacks": self.playbacks,
            "playbacks_ok": self.playbacks_ok,
            "playbacks_failed": self.playbacks_failed,
            "errors": self.errors,
            "uptime_seconds": round(time.time() - self.started_at, 3),
            "last_error": self.last_error,
        }


@dataclass
class BridgeConfig:
    """How the bridge should behave."""

    host: str = "127.0.0.1"
    port: int = 4760
    token: str = ""
    device: int | None = None
    sample_rate: int | None = None
    channels: int = 1
    chunk_ms: int = CHUNK_MS
    max_chunk_frames: int = MAX_FRAMES_PER_CHUNK
    reconnect_attempts: int | None = DEFAULT_RECONNECT_ATTEMPTS
    reconnect_backoff_min: float = RECONNECT_BACKOFF_MIN
    reconnect_backoff_max: float = RECONNECT_BACKOFF_MAX
    ui_url: str = ""
    open_browser: bool = True
    metrics_path: Path | None = None

    @property
    def frame_budget(self) -> int:
        """The maximum number of frames in one chunk."""
        return max(1, min(self.max_chunk_frames, MAX_FRAMES_PER_CHUNK))


class AudioCapture:
    """A `sounddevice` input stream that hands 100 ms chunks to a callback.

    The class is deliberately small and has no protocol knowledge, so the
    unit tests can drive it with a fake device.
    """

    def __init__(
        self,
        callback: Callable[[bytes, int], None],
        device: int | None = None,
        sample_rate: int | None = None,
        channels: int = 1,
        chunk_ms: int = CHUNK_MS,
    ) -> None:
        self.callback = callback
        self.device = device
        self.requested_sample_rate = sample_rate
        self.channels = max(1, channels)
        self.chunk_ms = chunk_ms
        self.sample_rate = 0
        self.device_name = ""
        self._stream = None
        self._sd = None

    def _import_sounddevice(self):
        try:
            import sounddevice
        except ImportError as exc:
            raise AudioBridgeError(
                "the `sounddevice` package is missing; install the requirements with\n"
                "    python -m pip install -r requirements.txt"
            ) from exc
        return sounddevice

    def open(self) -> None:
        """Open the capture stream."""
        import numpy as np

        sd = self._import_sounddevice()
        self._sd = sd

        if self.device is None:
            info = sd.query_devices(kind="input")
        else:
            info = sd.query_devices(self.device, "input")
        self.device_name = str(info.get("name", "unknown"))
        native_rate = int(info.get("default_samplerate") or 48000)
        # The device's *native* rate is used unless the caller asked for
        # something else. Resampling is the service's job, not the
        # bridge's, so the default is to send what the device produces.
        self.sample_rate = self.requested_sample_rate or native_rate

        frames = max(1, int(self.sample_rate * self.chunk_ms / 1000))

        def _callback(indata, frames_count, time_info, status):  # noqa: ANN001
            if status:
                # A stream status is reported, not raised: a single
                # glitch must not kill the bridge.
                return
            try:
                mono = indata
                if getattr(indata, "ndim", 1) > 1:
                    mono = indata.mean(axis=1)
                payload = np.ascontiguousarray(mono, dtype="<f4").tobytes()
            except Exception:
                return
            self.callback(payload, self.sample_rate)

        self._stream = sd.InputStream(
            device=self.device,
            channels=self.channels,
            samplerate=self.sample_rate,
            blocksize=frames,
            dtype="float32",
            callback=_callback,
        )
        self._stream.start()

    def close(self) -> None:
        """Stop and release the capture stream."""
        if self._stream is not None:
            try:
                self._stream.stop()
                self._stream.close()
            except Exception:
                pass
            self._stream = None

    def __enter__(self) -> "AudioCapture":
        self.open()
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()


class PlaybackSink:
    """Plays mono float32 samples through the default output device."""

    def __init__(self) -> None:
        self._sd = None

    def _import_sounddevice(self):
        try:
            import sounddevice
        except ImportError as exc:
            raise AudioBridgeError(
                "the `sounddevice` package is missing; install the requirements with\n"
                "    python -m pip install -r requirements.txt"
            ) from exc
        return sounddevice

    def play(self, samples: list[float], sample_rate: int) -> None:
        """Play the samples, blocking until they are done."""
        import numpy as np

        if not samples:
            return
        sd = self._import_sounddevice()
        self._sd = sd
        data = np.asarray(samples, dtype="float32")
        sd.play(data, samplerate=sample_rate, blocking=True)

    def stop(self) -> None:
        """Stop whatever is playing."""
        if self._sd is None:
            return
        try:
            self._sd.stop()
        except Exception:
            pass


class AudioBridge:
    """The continuous capture → websocket → playback loop."""

    def __init__(
        self,
        config: BridgeConfig,
        on_wake: Callable[[], None] | None = None,
        on_transcript: Callable[[str], None] | None = None,
        on_state: Callable[[str], None] | None = None,
        socket_factory: Callable[..., Any] | None = None,
        capture_factory: Callable[[Callable[[bytes, int], None]], AudioCapture] | None = None,
        playback_factory: Callable[[], PlaybackSink] | None = None,
    ) -> None:
        self.config = config
        self.metrics = BridgeMetrics()
        self.on_wake = on_wake
        self.on_transcript = on_transcript
        self.on_state = on_state
        self.socket_factory = socket_factory
        self.capture_factory = capture_factory
        self.playback_factory = playback_factory or PlaybackSink

        self._sequence = 0
        self._socket = None
        self._capture: AudioCapture | None = None
        self._playback: PlaybackSink | None = None
        self._running = False
        self._pending: asyncio.Queue[bytes] = asyncio.Queue(maxsize=MAX_PENDING_CHUNKS)
        self._dropped_while_playing = 0

    # -- helpers -----------------------------------------------------------

    def _next_sequence(self) -> int:
        value = self._sequence
        self._sequence = (self._sequence + 1) % (2**64)
        return value

    def _on_audio(self, payload: bytes, sample_rate: int) -> None:
        """The capture callback. Never blocks, never raises."""
        if not self._running:
            return
        frames = len(payload) // (4 * self.config.channels)
        limit = self.config.frame_budget
        if frames > limit:
            # Bounded stream: an oversized chunk is cut, and the cut part
            # is counted as dropped rather than silently ignored.
            keep = limit * 4 * self.config.channels
            self.metrics.chunks_dropped += 1
            self.metrics.frames_dropped += frames - limit
            payload = payload[:keep]
            frames = limit
        try:
            self._pending.put_nowait(payload)
        except asyncio.QueueFull:
            # The server is not reading fast enough. Dropping is the
            # correct behaviour: buffering without bound is how a
            # service eats all the memory of the machine.
            self.metrics.chunks_dropped += 1
            self.metrics.frames_dropped += frames

    def _metrics_snapshot(self) -> str:
        return json.dumps(self.metrics.as_dict(), ensure_ascii=False)

    # -- the loop ----------------------------------------------------------

    async def run(self) -> int:
        """Run the bridge until it is stopped.

        Returns the number of connections that were established.
        """
        from ultron_client import open_audio_socket

        attempts = 0
        backoff = self.config.reconnect_backoff_min
        max_attempts = self.config.reconnect_attempts

        while self._running:
            try:
                self._socket = await open_audio_socket(
                    self.config.host,
                    self.config.port,
                    self.config.token,
                )
            except Exception as exc:
                self.metrics.errors += 1
                self.metrics.last_error = f"connect failed: {exc}"
                attempts += 1
                if max_attempts is not None and attempts >= max_attempts:
                    return attempts
                await asyncio.sleep(backoff)
                backoff = min(backoff * 2, self.config.reconnect_backoff_max)
                continue

            attempts = 0
            backoff = self.config.reconnect_backoff_min
            self.metrics.connections += 1
            if self.metrics.connections > 1:
                self.metrics.reconnects += 1

            try:
                await self._serve_connection(self._socket)
            except Exception as exc:
                self.metrics.errors += 1
                self.metrics.last_error = f"connection lost: {exc}"
            finally:
                await self._close_socket()

            if not self._running:
                break
            attempts += 1
            if max_attempts is not None and attempts >= max_attempts:
                return attempts
            await asyncio.sleep(backoff)
            backoff = min(backoff * 2, self.config.reconnect_backoff_max)

        return self.metrics.connections

    async def _close_socket(self) -> None:
        socket = self._socket
        self._socket = None
        if socket is None:
            return
        try:
            await socket.close()
        except Exception:
            pass

    async def _serve_connection(self, socket: Any) -> None:
        """Run one connection until it fails or the bridge stops."""
        sender = asyncio.create_task(self._sender_loop(socket))
        receiver = asyncio.create_task(self._receiver_loop(socket))
        try:
            await asyncio.wait(
                {sender, receiver},
                return_when=asyncio.FIRST_COMPLETED,
            )
        finally:
            for task in (sender, receiver):
                if not task.done():
                    task.cancel()
            for task in (sender, receiver):
                try:
                    await task
                except (asyncio.CancelledError, Exception):
                    pass

    async def _sender_loop(self, socket: Any) -> None:
        """Stream captured audio to the server."""
        # The configure message must be the very first frame.
        await socket.send(
            json.dumps(
                configure_message(self._capture.sample_rate if self._capture else 48000,
                                  self.config.channels)
            )
        )

        while self._running:
            try:
                payload = await asyncio.wait_for(self._pending.get(), timeout=0.5)
            except asyncio.TimeoutError:
                continue
            except asyncio.CancelledError:
                raise

            sequence = self._next_sequence()
            sample_rate = self._capture.sample_rate if self._capture else 48000
            frame = encode_chunk(
                payload,
                sequence=sequence,
                sample_rate=sample_rate,
                channels=self.config.channels,
            )
            await socket.send(frame)
            self.metrics.chunks_sent += 1
            self.metrics.frames_sent += len(payload) // (4 * self.config.channels)
            self.metrics.bytes_sent += len(frame)

    async def _receiver_loop(self, socket: Any) -> None:
        """Handle the events the server sends."""
        async for raw in socket:
            if not self._running:
                break
            if isinstance(raw, (bytes, bytearray)):
                # The server does not send binary frames, but a stray one
                # must not kill the bridge.
                try:
                    decode_chunk(bytes(raw))
                except ProtocolError:
                    pass
                continue
            try:
                message = json.loads(raw)
            except ValueError:
                continue
            if not isinstance(message, dict):
                continue
            await self._handle_event(message)

    async def _handle_event(self, message: dict[str, Any]) -> None:
        """Dispatch one event."""
        kind = message_type(message)
        if kind == TYPE_STATE:
            state = str(message.get("state", ""))
            if self.on_state:
                self.on_state(state)
        elif kind == TYPE_WAKE:
            self.metrics.wakes += 1
            if self.on_wake:
                self.on_wake()
        elif kind == TYPE_TRANSCRIPT:
            text = str(message.get("text", ""))
            self.metrics.transcripts += 1
            if self.on_transcript:
                self.on_transcript(text)
        elif kind == TYPE_PLAYBACK:
            await self._handle_playback(socket=self._socket, message=message)

    async def _handle_playback(self, socket: Any, message: dict[str, Any]) -> None:
        """Play the synthesised answer and confirm it."""
        playback_id = str(message.get("playback_id", ""))
        sample_rate = int(message.get("sample_rate") or 22050)
        samples = message.get("samples") or []
        if not isinstance(samples, list):
            samples = []
        ok = True
        error: str | None = None
        try:
            if samples:
                if self._playback is None:
                    self._playback = self.playback_factory()
                await asyncio.to_thread(self._playback.play, samples, sample_rate)
        except Exception as exc:
            ok = False
            error = str(exc)
        self.metrics.playbacks += 1
        if ok:
            self.metrics.playbacks_ok += 1
        else:
            self.metrics.playbacks_failed += 1
        if socket is None:
            return
        try:
            await socket.send(
                json.dumps(playback_done_message(playback_id, ok=ok, error=error))
            )
        except Exception:
            pass

    # -- lifecycle ---------------------------------------------------------

    def start(self) -> None:
        """Open the capture stream."""
        if self._capture is None:
            factory = self.capture_factory
            if factory is not None:
                self._capture = factory(self._on_audio)
            else:
                self._capture = AudioCapture(
                    self._on_audio,
                    device=self.config.device,
                    sample_rate=self.config.sample_rate,
                    channels=self.config.channels,
                    chunk_ms=self.config.chunk_ms,
                )
        self._capture.open()
        self._running = True

    def stop(self) -> None:
        """Stop the bridge and release the capture stream."""
        self._running = False
        if self._capture is not None:
            self._capture.close()
        if self._playback is not None:
            self._playback.stop()

    def write_metrics(self) -> None:
        """Write the metric summary to disk.

        Only counters and timings are written. No audio, no transcript.
        """
        path = self.config.metrics_path
        if path is None:
            return
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(self._metrics_snapshot(), encoding="utf-8")
        except OSError:
            pass


def select_capture_device(sounddevice_module: Any, device: int | None) -> dict[str, Any]:
    """Describe the capture device that would be used.

    `None` means the system default input device.
    """
    if device is None:
        info = sounddevice_module.query_devices(kind="input")
    else:
        info = sounddevice_module.query_devices(device, "input")
    return {
        "device": device,
        "name": str(info.get("name", "unknown")),
        "default_samplerate": int(info.get("default_samplerate") or 0),
        "max_input_channels": int(info.get("max_input_channels") or 0),
    }


def environment_report() -> dict[str, Any]:
    """A report about the audio environment, without recording anything."""
    report: dict[str, Any] = {"platform": os.name, "inputs": [], "outputs": []}
    try:
        import sounddevice
    except ImportError as exc:
        report["error"] = f"sounddevice is missing: {exc}"
        return report
    report["portaudio"] = sounddevice.get_portaudio_version()
    for device in sounddevice.query_devices():
        entry = {
            "name": str(device.get("name", "")),
            "max_input_channels": int(device.get("max_input_channels") or 0),
            "max_output_channels": int(device.get("max_output_channels") or 0),
            "default_samplerate": int(device.get("default_samplerate") or 0),
        }
        if entry["max_input_channels"] > 0:
            report["inputs"].append(entry)
        if entry["max_output_channels"] > 0:
            report["outputs"].append(entry)
    return report


__all__ = [
    "AudioBridge",
    "AudioBridgeError",
    "AudioCapture",
    "BridgeConfig",
    "BridgeMetrics",
    "PlaybackSink",
    "environment_report",
    "select_capture_device",
]
