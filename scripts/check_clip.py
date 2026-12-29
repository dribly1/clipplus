#!/usr/bin/env python3
"""Checks a clip made by `clipplus --selftest`: frame pacing, colour accuracy, audio sync.
usage: check_clip.py clip.mp4 game_fps"""
import json, subprocess, sys
import numpy as np
path, game_fps = sys.argv[1], float(sys.argv[2])
info = json.loads(subprocess.check_output(["ffprobe", "-v", "error", "-show_streams", "-of", "json", path]))["streams"]
v = next(s for s in info if s["codec_type"] == "video")
W, H = v["width"], v["height"]
fps = eval(v["r_frame_rate"])
print(f'{v["codec_name"]} {W}x{H} r={v["r_frame_rate"]} avg={v["avg_frame_rate"]} {v.get("color_range")}/{v.get("color_space")} chroma={v.get("chroma_location")} frames={v["nb_frames"]}')
raw = subprocess.check_output(["ffmpeg", "-v", "error", "-i", path, "-an", "-vsync", "passthrough", "-vf", "scale=in_color_matrix=bt709:in_range=tv:out_range=pc:flags=accurate_rnd+full_chroma_int", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"])
f = np.frombuffer(raw, np.uint8).reshape(-1, H, W, 3)
s = H / 720
at = lambda x, y: f[:, int(y * s) - 4:int(y * s) + 4, int(x * s) - 4:int(x * s) + 4].mean(axis=(1, 2))
nums = sum((at(40 + 80 * b, 40).mean(axis=1) > 128).astype(int) << b for b in range(16))
want = game_fps / fps
step = np.diff(nums)
rep = int((step == 0).sum())
bad = int((abs(step - want) >= max(1.01, want * 0.5)).sum())
print(f"pacing: {len(nums)} frames, repeated={rep}, uneven steps={bad}, step mean={step.mean():.3f} (ideal {want:.3f}), histogram={dict(zip(*map(list, np.unique(step, return_counts=True))))}")
P = [[255,0,0],[0,255,0],[0,0,255],[255,255,255],[128,128,128],[0,0,0],[90,140,60],[120,85,60]]
err = max(abs(at(80 + 160 * i, 640).mean(axis=0) - p).max() for i, p in enumerate(P))
print(f"colour: worst channel error {err:.1f} of 255")
cur = f if s == 1 else None
if cur is not None:
    worst = 0
    for i, n in enumerate(nums):
        x = 170 + n % 64
        for dx, dy, c in [(8, 8, [0,0,0]), (24, 8, [255]*3), (8, 24, [0,255,0]), (24, 24, [255,0,255])]:
            worst = max(worst, abs(f[i, 570+dy-3:570+dy+3, x+dx-3:x+dx+3].mean(axis=(0, 1)) - c).max())
    print(f"cursor: worst error {worst:.1f} of 255 across all frames (black, white, see-through, inverted)")
a = np.frombuffer(subprocess.check_output(["ffmpeg", "-v", "error", "-i", path, "-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "f32le", "-"]), np.float32)
lit = at(100, 150).mean(axis=1) > 128
flashes = (np.flatnonzero(lit[1:] & ~lit[:-1]) + 1) / fps
loud = abs(a) > 0.1
idx = np.flatnonzero(loud)
beeps = np.array([idx[0]] + [idx[i] for i in range(1, len(idx)) if idx[i] - idx[i - 1] > 24000]) / 48000
off = [1000 * (beeps[abs(beeps - x).argmin()] - x) for x in flashes]
print(f"sync: sound minus picture = {np.round(off, 1)} ms; lengths video {len(f) / fps:.3f}s audio {len(a) / 48000:.3f}s")
