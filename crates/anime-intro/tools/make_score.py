"""Synthesizes assets/eclipse-score.wav, the intro's soundtrack: ethereal, celestial, gentle.

Fully synthesized (no samples), 48 kHz stereo, 7.000 s, on the film's unchanged beats:
  0.05-2.40  a soft pad (D lydian: D3 A3 E4 F#4) breathes in with the light, no pitch glides
  0.70-2.45  delicate shimmer: soft mid-register grains that thicken as the arcs travel,
             blurred into a cloud by a long dark reverb
  2.45       a celestial chime as the ring completes: A4 · D5 · F#5, gently staggered
  3.35       the pad blooms upward under the title (A4, then the lydian G#4)
  4.35       one quiet echo chime under the tagline
  5.90-6.97  everything fades naturally with the picture

Design rules from the brief: no sustained tone above ~1.5 kHz, nothing louder than the
chime, no noise risers, no impacts, every attack at least 8 ms and every level change slow.
Run:  python -I tools/make_score.py [out.wav]   (needs numpy; the output is byte-identical to the shipped file)
"""
import sys
import wave
from pathlib import Path

import numpy as np
from scipy.signal import butter, fftconvolve, sosfilt

SR = 48_000
DUR = 7.0
CONVERGE = 2.45
TITLE_IN = 3.35
TAG_IN = 4.35
EXIT = 5.90

n = int(SR * DUR)
t = np.arange(n) / SR
rng = np.random.default_rng(11)


def smooth(x, a, b):
    u = np.clip((x - a) / (b - a), 0.0, 1.0)
    return u * u * (3 - 2 * u)


def lp(x, hz, order=2):
    return sosfilt(butter(order, hz, "low", fs=SR, output="sos"), x)


def hp(x, hz, order=2):
    return sosfilt(butter(order, hz, "high", fs=SR, output="sos"), x)


def db(g):
    return 10 ** (g / 20)


# ------------------------------------------------------------------------ reverb --
def impulse(seed, seconds=3.2, rt60=2.9):
    r = np.random.default_rng(seed)
    m = int(SR * seconds)
    tt = np.arange(m) / SR
    ir = r.standard_normal(m) * np.exp(-6.91 * tt / rt60)
    # the tail darkens as it decays: mix a bright early part into a dark late part
    ir = lp(ir, 5200) * np.exp(-tt / 0.35) + lp(ir, 1900) * (1 - np.exp(-tt / 0.35))
    ir[: int(0.022 * SR)] = 0.0  # pre-delay
    return ir / np.sqrt((ir**2).sum())


IR_L, IR_R = impulse(1), impulse(2)


def reverb(x):
    return np.stack([fftconvolve(x, IR_L)[:n], fftconvolve(x, IR_R)[:n]], axis=1)


# -------------------------------------------------------------------------- tones --
def soft_voice(freq, seed):
    """A warm sustained voice: three slightly detuned oscillators, a gentle 2nd and 3rd
    harmonic, slow independent breathing, low-passed well below anything piercing."""
    r = np.random.default_rng(seed)
    out = np.zeros(n)
    for cents in (-5.0, 0.0, 4.0):
        f = freq * 2 ** (cents / 1200)
        ph = r.uniform(0, 2 * np.pi)
        w = 2 * np.pi * f * t + ph
        out += np.sin(w) + 0.22 * np.sin(2 * w) + 0.06 * np.sin(3 * w)
    breathe = 1 + 0.10 * np.sin(2 * np.pi * r.uniform(0.11, 0.19) * t + r.uniform(0, 6.28))
    return lp(out * breathe / 3.0, 2600)


def chime(freq, start, level, decay=2.2):
    """A soft glass-celesta strike: an 8 ms raised-cosine attack, a pure fundamental and a
    few quiet bell partials that die quickly, so it rings rather than clicks."""
    x = t - start
    on = x >= 0
    xp = np.clip(x, 0, None)
    attack = np.where(xp < 0.008, 0.5 - 0.5 * np.cos(np.pi * xp / 0.008), 1.0)
    tone = np.zeros(n)
    for ratio, amp, tau in [(1.0, 1.0, decay), (2.0, 0.28, decay * 0.45), (2.76, 0.10, decay * 0.25), (4.07, 0.035, decay * 0.12)]:
        tone += amp * np.sin(2 * np.pi * freq * ratio * xp) * np.exp(-xp / tau)
    return lp(tone * attack * on * level, 5200, order=4)


# ---------------------------------------------------------------------- the pad --
D3, A3, E4, FS4, GS4, A4 = 146.83, 220.00, 329.63, 369.99, 415.30, 440.00
pad_l = np.zeros(n)
pad_r = np.zeros(n)
for k, (f, lvl, pan) in enumerate([(D3, 0.62, 0.45), (A3, 0.78, 0.62), (E4, 0.60, 0.35), (FS4, 0.44, 0.68)]):
    v = soft_voice(f, 100 + k) * lvl
    pad_l += v * np.sqrt(1 - pan)
    pad_r += v * np.sqrt(pan)
# the title bloom: A4 then the lydian G#4, entering slowly
for k, (f, lvl, pan, a, b) in enumerate([(A4, 0.30, 0.40, TITLE_IN - 0.1, TITLE_IN + 1.0), (GS4, 0.20, 0.66, TITLE_IN + 0.3, TITLE_IN + 1.4)]):
    v = soft_voice(f, 200 + k) * lvl * smooth(t, a, b)
    pad_l += v * np.sqrt(1 - pan)
    pad_r += v * np.sqrt(pan)
# a whisper of low warmth an octave under the root (TV speakers mostly hear its overtones)
sub = lp(np.sin(2 * np.pi * 73.42 * t) + 0.3 * np.sin(2 * np.pi * 146.83 * t), 400) * 0.12
pad_l += sub
pad_r += sub

# the swell: breathes in from silence in the dB domain, so it never jumps; a soft lift
# carries it into the convergence, and it settles under the title
swell_db = -54 + 48 * smooth(t, 0.05, 2.40) ** 0.62 + 3.0 * smooth(t, 2.10, 2.90) - 1.5 * smooth(t, 3.0, 4.0)
pad_gain = db(swell_db) * (smooth(t, 0.05, 0.40))
pad = np.stack([pad_l * pad_gain, pad_r * pad_gain], axis=1)

# a faint breath of air: dark noise, more texture than sound
air = lp(hp(rng.standard_normal(n), 180), 900, order=4)
air_gain = db(-36) * smooth(t, 0.3, 2.2) * (1 - 0.4 * smooth(t, 3.0, 4.5))
pad[:, 0] += air * air_gain
pad[:, 1] += np.roll(air, 211) * air_gain

# ---------------------------------------------------------------- the shimmer --
# soft grains on D lydian pitches in the middle register, thickening with the arcs
SCALE = [587.33, 659.26, 739.99, 880.00, 987.77, 1174.66, 1318.51, 1479.98, 1760.00]
shimmer = np.zeros((n, 2))
g_t = 0.55
while g_t < 5.6:
    density = 4 + 18 * smooth(np.array(g_t), 0.7, 2.4) - 10 * smooth(np.array(g_t), 2.6, 4.2)
    g_t += rng.exponential(1.0 / float(density))
    f = rng.choice(SCALE) * (2 ** (rng.uniform(-6, 6) / 1200))
    length = rng.uniform(0.10, 0.22)
    i0, m = int(g_t * SR), int(length * SR)
    if i0 + m >= n:
        break
    tt = np.arange(m) / SR
    grain = np.sin(2 * np.pi * f * tt) * np.hanning(m) * rng.uniform(0.4, 1.0)
    pan = rng.uniform(0.15, 0.85)
    shimmer[i0 : i0 + m, 0] += grain * np.sqrt(1 - pan)
    shimmer[i0 : i0 + m, 1] += grain * np.sqrt(pan)
shimmer *= (db(-15) * smooth(t, 0.6, 1.6))[:, None]

# ------------------------------------------------------------------ the chimes --
ring = chime(440.00, CONVERGE - 0.01, 1.0) + chime(587.33, CONVERGE + 0.045, 0.75) + chime(739.99, CONVERGE + 0.10, 0.50)
echo = chime(880.00, TAG_IN + 0.02, 0.22, decay=1.6) + chime(659.26, TAG_IN + 0.11, 0.16, decay=1.6)
chimes = np.stack([ring * 0.92 + echo * 0.75, ring * 0.80 + echo * 0.95], axis=1) * db(-9)

# ---------------------------------------------------------------------- the mix --
dry = pad * db(-1) + shimmer * 0.35 + chimes * 0.70
wet = reverb(pad.mean(1)) * 0.30 + reverb(shimmer.mean(1)) * 0.95 + reverb(chimes.mean(1)) * 0.55
mix = dry + wet

# natural fade with the picture, fully silent by the last frames
mix *= ((1 - smooth(t, EXIT, 6.96)) ** 1.3)[:, None]
mix[t > 6.97] = 0.0

# master: clean the sub, keep the top gentle (12 dB/oct above 7 kHz)
mix = np.stack([lp(hp(mix[:, c], 32), 7000) for c in range(2)], axis=1)
peak = np.abs(mix).max()
mix *= db(-5.6) / peak  # about -18 LUFS integrated: comfortable on TV speakers

dest = Path(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent / "assets" / "eclipse-score.wav")
pcm = (np.clip(mix, -1, 1) * 32767).astype("<i2")
with wave.open(str(dest), "wb") as w:
    w.setnchannels(2)
    w.setsampwidth(2)
    w.setframerate(SR)
    w.writeframes(pcm.tobytes())
print(f"wrote {dest}")
