"""逐像素比两张同尺寸图（灰度），报平均差与 99 分位差。
用法: python imgdiff.py a.png b.png
"""
import sys
import numpy as np
from PIL import Image

a = np.asarray(Image.open(sys.argv[1]).convert("L"), dtype=np.float32)
b = np.asarray(Image.open(sys.argv[2]).convert("L"), dtype=np.float32)
if a.shape != b.shape:
    print(f"尺寸不符：{a.shape} vs {b.shape}")
    sys.exit(1)
d = np.abs(a - b)
print(f"尺寸 {a.shape[1]}x{a.shape[0]}  平均差 {d.mean():.2f}  99分位 {np.percentile(d, 99):.1f}  最大 {d.max():.0f}")
