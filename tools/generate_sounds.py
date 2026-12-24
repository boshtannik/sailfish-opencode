#!/usr/bin/env python3
"""Procedurally generate the bundled notification WAV sounds.

Same style as the quick-app framework template's generated sounds (no audio
assets edited by hand). Run from anywhere:

    python3 tools/generate_sounds.py
"""
import math
import struct
import wave
from pathlib import Path

SAMPLE_RATE = 44100
CHANNELS = 2
SAMPLE_WIDTH = 2
MAX_AMPLITUDE = 32767

ATTACK_SECONDS = 0.006
RELEASE_SECONDS = 0.012

# name: (frequency_hz, beep_seconds, repeat_count, gap_seconds, amplitude)
SOUNDS = {
    "select": (660.0, 0.045, 1, 0.0, 0.30),
    "good_action": (880.0, 0.070, 1, 0.0, 0.35),
    "bad_action": (587.0, 0.070, 1, 0.0, 0.35),
    "error": (392.0, 0.070, 2, 0.060, 0.35),
    "chime": (740.0, 0.090, 1, 0.0, 0.30),
}


def render(frequency, beep_seconds, repeat_count, gap_seconds, amplitude):
    samples = []
    beep_frames = int(beep_seconds * SAMPLE_RATE)
    gap_frames = int(gap_seconds * SAMPLE_RATE)
    attack_frames = max(1, int(ATTACK_SECONDS * SAMPLE_RATE))
    release_frames = max(1, int(RELEASE_SECONDS * SAMPLE_RATE))
    for repeat in range(repeat_count):
        if repeat:
            samples.extend([0] * gap_frames)
        for frame in range(beep_frames):
            envelope = 1.0
            if frame < attack_frames:
                envelope = frame / attack_frames
            elif frame >= beep_frames - release_frames:
                envelope = max(0.0, (beep_frames - frame) / release_frames)
            value = amplitude * envelope * math.sin(2.0 * math.pi * frequency * frame / SAMPLE_RATE)
            pcm = int(max(-1.0, min(1.0, value)) * MAX_AMPLITUDE)
            samples.extend([pcm, pcm])
    return samples


def write_wav(path, samples):
    with wave.open(str(path), "wb") as wav:
        wav.setnchannels(CHANNELS)
        wav.setsampwidth(SAMPLE_WIDTH)
        wav.setframerate(SAMPLE_RATE)
        wav.writeframes(b"".join(struct.pack("<h", sample) for sample in samples))


def main():
    output_dir = Path(__file__).resolve().parent.parent / "opencode-client" / "assets" / "sounds"
    output_dir.mkdir(parents=True, exist_ok=True)
    for name, params in SOUNDS.items():
        path = output_dir / f"{name}.wav"
        write_wav(path, render(*params))
        print(path)


if __name__ == "__main__":
    main()
