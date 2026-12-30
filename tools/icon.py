# Makes the app icon from assets/icon.png. Needs Pillow. Run from the main folder: python tools/icon.py
# icon.res is what Windows shows for the exe, icon.rgba is for the window and the taskbar.
import io, struct
from PIL import Image

art = Image.open('assets/icon.png').convert('RGBA')
box = art.getchannel('A').point(lambda v: 255 * (v > 24)).getbbox()  # leave out the empty edge
side = max(box[2] - box[0], box[3] - box[1]) + 4
square = Image.new('RGBA', (side, side))
square.paste(art.crop(box), ((side - box[2] + box[0]) // 2, (side - box[3] + box[1]) // 2))

def at(n):  # shrunk with the see-through parts weighed properly, or the edges turn dark
    return square.convert('RGBa').resize((n, n), Image.LANCZOS).convert('RGBA')

def png(n):
    file = io.BytesIO()
    at(n).save(file, 'PNG', optimize=True)
    return file.getvalue()

def res(kind, name, data):
    head = struct.pack('<HHHH', 0xffff, kind, 0xffff, name) + struct.pack('<IHHII', 0, 0x1030, 0, 0, 0)
    out = struct.pack('<II', len(data), len(head) + 8) + head + data
    return out + b'\0' * (-len(out) % 4)

sizes = [16, 20, 24, 32, 40, 48, 64, 256]
out = struct.pack('<II', 0, 32) + struct.pack('<HHHH', 0xffff, 0, 0xffff, 0) + b'\0' * 16
group = struct.pack('<HHH', 0, 1, len(sizes))
for i, n in enumerate(sizes, 1):
    data = png(n)
    out += res(3, i, data)
    group += struct.pack('<BBBBHHIH', n % 256, n % 256, 0, 0, 1, 32, len(data), i)
open('assets/icon.res', 'wb').write(out + res(14, 1, group))
open('assets/icon.rgba', 'wb').write(at(64).tobytes())
