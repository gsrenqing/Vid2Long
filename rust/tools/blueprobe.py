import sys
import numpy as np
from PIL import Image

p = sys.argv[1]
im = np.asarray(Image.open(p).convert("RGB")).astype(int)
r, g, b = im[:, :, 0], im[:, :, 1], im[:, :, 2]
mask = (b > 90) & (b - r > 55) & (b - g > 30)
ys, xs = np.nonzero(mask)
print("blue px", len(xs))
if len(xs):
    print("x", xs.min(), xs.max(), "y", ys.min(), ys.max())
    # 按 y 聚类
    order = np.argsort(ys)
    ys = ys[order]
    xs = xs[order]
    groups = []
    start = 0
    for i in range(1, len(ys) + 1):
        if i == len(ys) or ys[i] - ys[i - 1] > 12:
            seg = slice(start, i)
            groups.append((ys[seg].min(), ys[seg].max(), xs[seg].min(), xs[seg].max(), i - start))
            start = i
    for gr in groups[:40]:
        print("y %4d..%4d x %3d..%3d n=%d" % gr)
