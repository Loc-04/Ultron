"""Throwaway Windows audio feasibility probe; does not connect to Ultron."""
import argparse
import json
import platform
import sys
import time
import wave
from pathlib import Path


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--capture', action='store_true')
    parser.add_argument('--device', type=int)
    parser.add_argument('--seconds', type=float, default=4)
    args = parser.parse_args()
    result = {'python': sys.version, 'platform': platform.platform(), 'steps': {}}
    output = Path(__file__).resolve().parents[1] / 'data' / 'audio-probe'
    output.mkdir(parents=True, exist_ok=True)
    try:
        import numpy as np
        import sounddevice as sd
        result['steps']['dependencies'] = {'status': 'pass', 'sounddevice': sd.__version__, 'numpy': np.__version__, 'portaudio': sd.get_portaudio_version()}
        result['devices'] = [dict(device) for device in sd.query_devices()]
        result['hostapis'] = [dict(api) for api in sd.query_hostapis()]
        result['default_devices'] = list(sd.default.device)
        print(json.dumps(result, indent=2, ensure_ascii=False), flush=True)
        if args.capture:
            device = sd.query_devices(args.device, 'input')
            rate = int(device['default_samplerate'])
            sd.check_input_settings(device=args.device, channels=1, dtype='float32', samplerate=rate)
            start = time.perf_counter()
            audio = sd.rec(int(args.seconds * rate), samplerate=rate, channels=1, dtype='float32', device=args.device, blocking=True)
            status = str(sd.get_status())
            rms = float(np.sqrt(np.mean(audio ** 2)))
            peak = float(np.max(np.abs(audio)))
            pcm = (np.clip(audio, -1, 1) * 32767).astype('<i2')
            wav = output / 'microphone.wav'
            with wave.open(str(wav), 'wb') as stream:
                stream.setnchannels(1)
                stream.setsampwidth(2)
                stream.setframerate(rate)
                stream.writeframes(pcm.tobytes())
            result['steps']['capture'] = {'status': 'signal_present_unvalidated' if rms >= 1e-4 else 'inconclusive_low_signal', 'device': device['name'], 'sample_rate': rate, 'frames': len(audio), 'rms': rms, 'peak': peak, 'stream_status': status, 'elapsed_seconds': time.perf_counter() - start, 'wav': str(wav)}
            sd.check_output_settings(channels=1, dtype='float32', samplerate=rate)
            sd.play(audio, samplerate=rate, blocking=True)
            result['steps']['playback'] = {'status': 'api_pass', 'stream_status': str(sd.get_status()), 'audibility': 'Requires human confirmation; API success does not prove audible playback.'}
    except Exception as exc:
        result['error'] = {'type': type(exc).__name__, 'message': str(exc)}
        print(json.dumps(result['error'], ensure_ascii=False), flush=True)
    finally:
        report = output / (f'capture-{args.device if args.device is not None else "default"}-report.json' if args.capture else 'environment-report.json')
        report.write_text(json.dumps(result, indent=2, ensure_ascii=False), encoding='utf-8')
        print('REPORT:', report, flush=True)
        if args.capture:
            print(json.dumps(result.get('steps', {}), indent=2, ensure_ascii=False), flush=True)
    return 1 if 'error' in result else 0


if __name__ == '__main__':
    raise SystemExit(main())
