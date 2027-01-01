"""检查长图里是否存在「整段重复」：对全图做自相似扫描，看最优 lag 处的平均差。
用法: python selfsim.py 图.png [最小块高]
判据：最优 lag 的平均差 <3 才算真的重复片段（同一内容出现两次）。
纯噪点/纹理相似不会低于 3。
"""
import sys
import numpy as np
from PIL import Image

path = sys.argv[1]
min_h = int(sys.argv[2]) if len(sys.argv) > 2 else 60
im = Image.open(path).convert("L")
w, h = im.size
# 缩到宽 300 以内，扫描成本可控
if w > 300:
    im = im.resize((300, max(1, int(h * 300 / w))), Image.LANCZOS)
a = np.asarray(im, dtype=np.float32)
h2, w2 = a.shape
print(f"原图 {w}x{h} → 扫描 {w2}x{h2}")

best = []
for lag in range(max(20, min_h // 2), h2 // 2):
    d = np.abs(a[:-lag] - a[lag:]).mean(axis=1)
    # 滑动窗口，找最像的一段
    k = max(4, min(min_h, len(d) // 4))
    c = np.convolve(d, np.ones(k) / k, mode="valid")
    i = int(np.argmin(c))
    best.append((float(c[i]), lag, i, i + lag))
best.sort()
print("最优 8 个 lag（平均差 越小越像重复）:")
for v, lag, i, j in best[:8]:
    print(f"  lag={lag:5d} 平均差={v:7.2f} 行 {i*int(h/h2)}~{(i+lag)*int(h/h2)}")
