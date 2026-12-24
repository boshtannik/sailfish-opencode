#!/usr/bin/env python3
"""Procedurally generate the bundled notification WAV sounds.

Same approach as the quick-app framework template's generated sounds (no audio
assets edited by hand), with an opencode-specific set:

  ding.wav  - two overlapping bell hits, A5 + C#6 (soft two-note chime)
  jump.wav  - G4 -> D6, exact 3:1 perfect twelfth, soft attention getter
  ask.wav   - D5 -> A5, exact 3:2 perfect fifth, gentle question chime
  error.wav - G4 -> E4, exact 6:5 descending minor third, soft "uh-oh"
  tick.wav  - very short soft A5 blip for subtle UI acknowledgement

Run from anywhere:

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


def _clamp(v):
    return max(-1.0, min(1.0, v))


def tone(freq, dur, amp, attack=0.006, release=0.012, decay=None, harmonics=()):
    """One tone with linear attack/release, optional exponential decay and
    additive sine harmonics as (frequency_multiplier, relative_amplitude)."""
    n = int(dur * SAMPLE_RATE)
    a = max(1, int(attack * SAMPLE_RATE))
    r = max(1, int(release * SAMPLE_RATE))
    out = []
    for i in range(n):
        t = i / SAMPLE_RATE
        env = 1.0
        if i < a:
            env = i / a
        elif i >= n - r:
            env = max(0.0, (n - i) / r)
        if decay is not None:
            env *= math.exp(-t / decay)
        v = math.sin(2.0 * math.pi * freq * t)
        for mult, level in harmonics:
            v += level * math.sin(2.0 * math.pi * freq * mult * t)
        pcm = int(_clamp(v * amp * env) * MAX_AMPLITUDE)
        out.append((pcm, pcm))
    return out


def silence(dur):
    return [(0, 0)] * int(dur * SAMPLE_RATE)


def mix(length, *parts):
    """Mix (offset_seconds, samples) parts into one buffer."""
    out = [(0, 0)] * length
    for offset, samples in parts:
        start = int(offset * SAMPLE_RATE)
        for i, (l, r) in enumerate(samples):
            j = start + i
            if j >= len(out):
                break
            pl, pr = out[j]
            out[j] = (
                max(-MAX_AMPLITUDE, min(MAX_AMPLITUDE, pl + l)),
                max(-MAX_AMPLITUDE, min(MAX_AMPLITUDE, pr + r)),
            )
    return out


def generate():
    sounds = {}

    # ding: A5 880 Hz + C#6 1108.73 Hz overlapping bell chime.
    h1 = tone(880.0, 0.36, 0.32, attack=0.005, release=0.055, decay=0.125,
              harmonics=((2, 0.28), (3, 0.07)))
    h2 = tone(1108.73, 0.36, 0.30, attack=0.008, release=0.055, decay=0.140,
              harmonics=((2, 0.24), (3, 0.06)))
    total = int(0.14 * SAMPLE_RATE) + len(h2)
    sounds["ding"] = mix(max(total, len(h1)), (0.0, h1), (0.14, h2))

    # jump: G4 392 Hz -> D6 1176 Hz, exact 3:1 perfect twelfth.
    sounds["jump"] = (
        tone(392.0, 0.070, 0.34, attack=0.005, release=0.014,
             harmonics=((2, 0.13),))
        + silence(0.035)
        + tone(1176.0, 0.105, 0.24, attack=0.005, release=0.014,
               harmonics=((2, 0.06),))
    )

    # ask: D5 587.33 Hz -> A5 880 Hz, ~3:2 perfect fifth question chime.
    sounds["ask"] = (
        tone(587.33, 0.18, 0.29, attack=0.006, release=0.045, decay=0.11,
             harmonics=((2, 0.18), (3, 0.04)))
        + silence(0.030)
        + tone(880.0, 0.24, 0.27, attack=0.006, release=0.045, decay=0.15,
               harmonics=((2, 0.16), (3, 0.04)))
    )

    # error: G4 392 Hz -> E4 326.67 Hz, exact 6:5 descending minor third.
    sounds["error"] = (
        tone(392.0, 0.120, 0.28, attack=0.006, release=0.050, decay=0.10,
             harmonics=((2, 0.14), (3, 0.03)))
        + silence(0.025)
        + tone(392.0 * 5 / 6, 0.240, 0.30, attack=0.006, release=0.050,
               decay=0.16, harmonics=((2, 0.12), (3, 0.025)))
    )

    # tick: very short soft A5 blip for UI acknowledgement.
    sounds["tick"] = tone(880.0, 0.035, 0.18, attack=0.004, release=0.008,
                          harmonics=((2, 0.15),))

    return sounds


def write_wav(path, samples):
    with wave.open(str(path), "wb") as wav:
        wav.setnchannels(CHANNELS)
        wav.setsampwidth(SAMPLE_WIDTH)
        wav.setframerate(SAMPLE_RATE)
        wav.writeframes(b"".join(struct.pack("<hh", l, r) for l, r in samples))


def main():
    output_dir = Path(__file__).resolve().parent.parent / "opencode-client" / "assets" / "sounds"
    output_dir.mkdir(parents=True, exist_ok=True)
    for name, samples in generate().items():
        path = output_dir / f"{name}.wav"
        write_wav(path, samples)
        print(path)


if __name__ == "__main__":
    main()
