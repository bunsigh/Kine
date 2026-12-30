# Makes the app icon from assets/icon.png. Needs Pillow. Run from the main folder: python tools/icon.py
# icon.ico is what Windows shows for the exe, icon.rgba is for the window and the taskbar.
from PIL import Image

art = Image.open('assets/icon.png').convert('RGBA')
box = art.getchannel('A').point(lambda v: 255 * (v > 24)).getbbox()  # leave out the empty edge
side = max(box[2] - box[0], box[3] - box[1]) + 4
square = Image.new('RGBA', (side, side))
square.paste(art.crop(box), ((side - box[2] + box[0]) // 2, (side - box[3] + box[1]) // 2))

def at(n):  # shrunk with the see-through parts weighed properly, or the edges turn dark
    return square.convert('RGBa').resize((n, n), Image.LANCZOS).convert('RGBA')

sizes = [16, 20, 24, 32, 40, 48, 64, 256]
at(256).save('assets/icon.ico', sizes=[(n, n) for n in sizes], append_images=[at(n) for n in sizes])
open('assets/icon.rgba', 'wb').write(at(64).tobytes())
