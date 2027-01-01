"""Windows off-screen regression for #212. Run with python tests/island_bar_shape.py."""
import os
from pathlib import Path
import struct
import subprocess
import tempfile


def top_row(path):
    # Surface::save writes top-down BGRA. Ignore the 1% opacity mouse target.
    bmp = path.read_bytes()
    offset = struct.unpack_from("<I", bmp, 10)[0]
    width = struct.unpack_from("<I", bmp, 18)[0]
    alpha = bmp[offset + 3:offset + 4 * width:4]
    # Measure each silhouette at half its own opacity, including translucent plates.
    peak = max(alpha)
    assert max(bmp[offset + 3::4]) > 8, "island is missing"
    return sum(a > max(8, peak / 2) for a in alpha), peak


def check(shape):
    with tempfile.TemporaryDirectory() as root:
        app = Path(root) / "DeskGlaze"
        plugin = app / "plugins" / "fixture"
        plugin.mkdir(parents=True)
        (plugin / "plugin.ini").write_text(
            "api=11\nprovides=island-host\nflash_idle=1\nopt_min_width=150\n"
            f"opt_shape={shape}\nopt_blend=0\n", encoding="utf-8")
        (app / "config.ini").write_text(
            "plugin=fixture\nstyle=2\nalpha=0\nbar_h=36\n"
            "hide_taskbar=0\ntray_host=0\nadmin=0\nupdate=0\nown_toasts=0\n", encoding="utf-8")
        subprocess.run(["cargo", "run", "--locked", "--quiet", "--features", "shot",
                        "--bin", "deskglaze", "--", "--shot", "save:clear",
                        "over:1", "save:start", "wait:400", "save:darker",
                        "over:2,FFFFFF", "save:window", "over:3", "save:black"],
                       cwd=Path(__file__).resolve().parents[1],
                       env=dict(os.environ, APPDATA=root), check=True, timeout=900)
        rows = {name: top_row(app / f"{name}-island.bmp")
                for name in ("clear", "darker", "window", "black")}
        if shape == 0:
            width, opacity = rows["clear"]
            assert width > 0, rows
            for name in ("darker", "window", "black"):
                # Only antialiasing at the two ends may change the visible span.
                span, blended = rows[name]
                assert abs(span - width) <= 2 and blended < opacity, rows
        else:
            assert all(span == 0 for span, _ in rows.values()), rows


if __name__ == "__main__":
    for shape in (0, 1):
        check(shape)
