"""Windows off-screen regression for the official island plugin.
Run with python tests/island_customization.py ../deskglaze-island
"""
from collections import Counter
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
SCALE = 1.25


def geometry(app, name):
    bmp = app / f"{name}-island.bmp"
    width = struct.unpack_from("<I", bmp.read_bytes(), 18)[0]
    x = int(bmp.with_suffix(".txt").read_text().split()[0])
    return x + width / 2, width


def check(plugin, hidden):
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as root:
        app = Path(root) / "DeskGlaze"
        dest = app / "plugins" / "island"
        dest.mkdir(parents=True)
        for file in ("plugin.ini", "main.js"):
            shutil.copyfile(plugin / file, dest / file)
        settings = dict(idle=1, shape=1, avoid=0, blend=1, look=3, online=0,
                        show="{lyric}", lyric_width=440, bg_color="#173148", bg_alpha=75,
                        offset=60 if hidden else -60, layout=1 if hidden else 4,
                        left=1, right=8, third=4, fourth=5, cover=1, anim=1,
                        mic=0, hist=0, clip=0, note=0, headset=0, device=0, jobs=0)
        if hidden:
            settings.update(show_music=0, show_timer=0, show_watch=0, show_audio=0,
                            show_files=0, show_notes=0, forecast=0)
        (app / "config.ini").write_text(
            "plugin=island\nbar=1\nbar_gap=0\nbar_h=32\nstyle=2\ndock=0\nlang=0\n"
            "hide_taskbar=0\ntray_host=0\nadmin=0\nupdate=0\nown_toasts=0\ngenie=0\nwobble=0\n"
            + "".join(f"set=island|{key}|{value}\n" for key, value in settings.items()),
            encoding="utf-8")
        if hidden:
            steps = "fake:1 isles:hidden save:idle act:timer isles:timer isle:1 isles:open"
        else:
            steps = ("fake:1 save:lyric isle:1 save:player isle:0 act:timer save:timer "
                     "act:watch save:watch isles:watch islenotes:remove")
        subprocess.run([ROOT / "target/debug/deskglaze.exe", "--shot", *steps.split()],
                       cwd=ROOT, env=dict(os.environ, APPDATA=root, DESKGLAZE_DPI="120"),
                       creationflags=subprocess.CREATE_NO_WINDOW, check=True, timeout=60)
        log = (app / "log.txt").read_text(encoding="utf-8")
        if hidden:
            assert "hidden: ([Tools], [Tools]," in log, log
            assert "timer: ([Tools], [Tools]," in log, log
            assert "open: ([Timer], [Tools, Timer]," in log, log
            return geometry(app, "idle")[0]
        assert "watch: ([Watch, Music(" in log, log
        assert "islenotes remove ok" in log, log
        center, width = geometry(app, "lyric")
        # The native window reserves an extra 24 logical pixels on each side.
        assert abs(width - (440 + 48) * SCALE) <= 1, width
        for name in ("player", "timer", "watch"):
            assert abs(geometry(app, name)[0] - center) <= 1, name
        assert geometry(app, "timer")[1] == geometry(app, "watch")[1]
        # Premultiplied BGRA with 75% opacity. Allow one level for the input surface.
        pixels = (app / "lyric-island.bmp").read_bytes()[54:]
        colors = Counter(px for px in struct.iter_unpack("4B", pixels) if px[3] > 16)
        color = colors.most_common(1)[0][0]
        assert all(abs(a - b) <= 1 for a, b in zip(color, (54, 37, 17, 191))), color
        return center


if __name__ == "__main__":
    source = Path(sys.argv[1]).resolve()
    subprocess.run(["cargo", "build", "--locked", "--features", "shot", "--bin", "deskglaze"],
                   cwd=ROOT, check=True, timeout=900)
    left, right = check(source, False), check(source, True)
    assert left < right, (left, right)
