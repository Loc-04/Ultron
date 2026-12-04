"""Local bridge spike: capture Windows audio, send PCM to Rust, print its reply.
Python performs no speech recognition or search. No recording is saved.
"""
import argparse
import json
import socket
import struct
import time
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--host', default='127.0.0.1')
    parser.add_argument('--port', type=int, default=4758)
    parser.add_argument('--device', type=int)
    parser.add_argument('--seconds', type=float, default=6)
    parser.add_argument('--list-devices', action='store_true')
    parser.add_argument('--report', type=Path)
    args = parser.parse_args()
    import sounddevice as sd
    if args.list_devices:
        print(sd.query_devices())
        return
    if not 0 < args.seconds <= 60:
        parser.error('--seconds must be between 0 and 60')
    info = sd.query_devices(args.device, 'input')
    rate = int(info['default_samplerate'])
    # Connect first: do not record if the Rust worker is unavailable.
    with socket.create_connection((args.host, args.port), timeout=10) as connection:
        connection.settimeout(120)
        print(f'Recording {args.seconds}s from {info["name"]}. Speak English now.', flush=True)
        audio = sd.rec(int(rate * args.seconds), samplerate=rate, channels=1,
                       dtype='float32', device=args.device, blocking=True)
        status = str(sd.get_status())
        if status:
            raise RuntimeError(f'Capture reported a stream error: {status}')
        header = json.dumps({'sample_rate': rate, 'frames': len(audio),
                             'format': 'f32le-mono'}).encode('utf-8')
        started = time.perf_counter()
        connection.sendall(struct.pack('!I', len(header)) + header)
        connection.sendall(audio.astype('<f4', copy=False).tobytes())
        with connection.makefile('rb') as response:
            line = response.readline(65537)
        if not line.endswith(b'\n') or len(line) > 65536:
            raise RuntimeError('Missing or oversized worker response')
        result = json.loads(line)
        result['transport_and_worker_seconds'] = time.perf_counter() - started
        result['capture_device'] = info['name']
        print(json.dumps(result, indent=2, ensure_ascii=False))
        if args.report:
            args.report.parent.mkdir(parents=True, exist_ok=True)
            args.report.write_text(json.dumps(result, indent=2, ensure_ascii=False), encoding='utf-8')
        if not result.get('ok'):
            raise RuntimeError(result.get('error', 'Worker failed'))


if __name__ == '__main__':
    main()
