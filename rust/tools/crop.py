import sys
from PIL import Image

p = sys.argv[1]
im = Image.open(p).convert("RGB")
w, h = im.size
print(w, h)
specs = sys.argv[2:]
for i, s in enumerate(specs):
    y0, hh, out = s.split(",")
    y0 = int(y0)
    hh = int(hh)
    if y0 < 0:
        y0 = h + y0
    im.crop((0, max(0, y0), w, min(h, y0 + hh))).save(out)
    print(out)
