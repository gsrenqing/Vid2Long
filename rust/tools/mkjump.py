"""生成「长时间静止 + 整段跳变」合成素材（真值已知），用来判定取帧密度对内容完整度的影响。

内容设计：
- 900x4600 长图，每 92 行一条带，带内画「行号标尺 + 随机色块 + 随机短线」，
  保证任意两带都不会互相冒充（避免周期纹理让匹配错锁）。
- 帧 = 长图上高 1104 的窗口。节奏：静止 8 帧 → 2 帧内跳 300px（150px/帧），
  一直到窗口底沿长图底部。
用法: python mkjump.py <输出目录>
"""
import os
import sys
import random
import numpy as np
from PIL import Image, ImageDraw, ImageFont

out = sys.argv[1] if len(sys.argv) > 1 else "."
os.makedirs(out, exist_ok=True)
random.seed(20261227)
np.random.seed(20261227)

W, TALL, FH = 900, 4600, 1104
tall = Image.new("RGB", (W, TALL), (250, 250, 248))
d = ImageDraw.Draw(tall)
try:
    font = ImageFont.truetype("C:/Windows/Fonts/consola.ttf", 22)
except Exception:
    font = ImageFont.load_default()

y = 0
band = 0
while y < TALL:
    h = min(92, TALL - y)
    # 带底色：浅色随机
    d.rectangle([0, y, W, y + h - 1], fill=(random.randint(200, 255), random.randint(200, 255), random.randint(200, 255)))
    # 行号标尺（每带唯一）
    d.text((8, y + 6), f"{band:03d}", fill=(20, 20, 20), font=font)
    d.text((70, y + 6), f"y={y}", fill=(20, 20, 20), font=font)
    # 随机色块 + 短线：解决「同底色带之间只有文字不同」
    for _ in range(6):
        x0 = random.randint(160, W - 90)
        w0 = random.randint(18, 80)
        col = (random.randint(0, 220), random.randint(0, 220), random.randint(0, 220))
        d.rectangle([x0, y + 8, x0 + w0, y + 20], fill=col)
    for _ in range(10):
        x0 = random.randint(160, W - 40)
        yy = y + random.randint(24, max(25, h - 6))
        d.line([x0, yy, x0 + random.randint(10, 38), yy], fill=(30, 30, 30), width=2)
    y += h
    band += 1
tall.save(os.path.join(out, "jump_tall.png"))

frames = []
off = 0
step_px = 300
while True:
    for _ in range(8):  # 静止 8 帧
        frames.append(off)
    if off >= TALL - FH:
        break
    # 2 帧内跳 300px
    off1 = min(off + step_px // 2, TALL - FH)
    frames.append(off1)
    off2 = min(off + step_px, TALL - FH)
    frames.append(off2)
    off = off2
print(f"帧数 {len(frames)}，最大偏移 {max(frames)}，真值高度 {max(frames) + FH}")

fdir = os.path.join(out, "jump_frames")
os.makedirs(fdir, exist_ok=True)
for i, o in enumerate(frames):
    tall.crop((0, o, W, o + FH)).save(os.path.join(fdir, f"f{i:04d}.png"))
print("帧已写出：", fdir)
