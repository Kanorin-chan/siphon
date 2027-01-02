"""Dev only: opens each page, saves target/shots/<page>.png.
Pages: mixer game chat media aux mic list broken (the self check on a good and a bad day), plus scripted ones: drag dot speaker flip pick choose gate thresh smart stuck lowlat.
All but drag and lowlat use made-up apps and levels, so they are safe while the app is open.
Add a window size in points, like 1000x600, to get <page>-1000x600.png instead."""
import concurrent.futures, os, shutil, struct, subprocess, sys, time
from PIL import Image
root = os.path.dirname(os.path.abspath(__file__))
exe = os.path.join(root, "target", "debug", "siphon.exe")
out = os.path.join(root, "target", "shots")
os.makedirs(out, exist_ok=True)
sizes = [a for a in sys.argv[1:] if a[0].isdigit()] or [""]
def shoot(page, size=""):
    name = f"{page}-{size}" if size else page
    raw = os.path.join(out, name + ".raw")
    app = None
    if page in ("drag", "lowlat"):
        fake = os.path.join(os.path.dirname(exe), "tone-child.exe")
        shutil.copy(exe, fake)
        app = subprocess.Popen([fake, "tone", "default", "40", "440", "0.02"])
        time.sleep(1)
        print("before:", subprocess.run([exe, "routes", str(app.pid)], capture_output=True, text=True).stdout.split("\n")[2].strip()[-70:] or "default")
    r = subprocess.run([exe, "shot", page, raw, size], timeout=90, capture_output=True, text=True)
    if app:
        print("after we quit:", subprocess.run([exe, "routes", str(app.pid)], capture_output=True, text=True).stdout.split("\n")[2].strip()[-70:])
        app.kill()
    if not os.path.exists(raw):
        print(name, "FAILED", r.stderr[-600:])
        return
    b = open(raw, "rb").read()
    w, h = struct.unpack("<II", b[:8])
    Image.frombytes("RGBA", (w, h), b[8:]).convert("RGB").save(os.path.join(out, name + ".png"))
    os.remove(raw)
    print(name, w, h, r.stderr[-300:])

pages = [a for a in sys.argv[1:] if not a[0].isdigit()] or ["mixer", "game", "media", "mic", "list"]
# These two move a real app, so they run alone. The rest use the demo engine and can share the screen.
real = [p for p in pages if p in ("drag", "lowlat")]
with concurrent.futures.ThreadPoolExecutor(4) as pool:
    jobs = [(p, s) for s in sizes for p in pages if p not in real]
    list(pool.map(lambda j: shoot(*j), jobs))
for page in real:
    shoot(page)
