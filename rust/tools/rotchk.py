"""判定旋转方向：把「原始帧」分别顺时针/逆时针转 90°，与 ffmpeg autorotate 的参考图比。
哪边平均差小，就说明该文件应显示为那个方向。
用法: python rotchk.py 原始.png 参考.png
"""
import sys
import numpy as np
from PIL import Image

raw = Image.open(sys.argv[1]).convert("L")
ref = Image.open(sys.argv[2]).convert("L")
if ref.size != (raw.height, raw.width):
    print(f"尺寸不符：原始 {raw.size}、参考 {ref.size}")
    sys.exit(1)
a = np.asarray(raw, dtype=np.float32)
r = np.asarray(ref, dtype=np.float32)

# PIL: ROTATE_270 = 顺时针 90
cw = np.asarray(raw.rotate(-90, expand=True), dtype=np.float32)
ccw = np.asarray(raw.rotate(90, expand=True), dtype=np.float32)
print(f"原始 {raw.size} → 参考 {ref.size}")
print(f"顺时针 90° 平均差 = {np.abs(cw - r).mean():.2f}")
print(f"逆时针 90° 平均差 = {np.abs(ccw - r).mean():.2f}")
