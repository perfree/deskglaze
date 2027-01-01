"""Run the Windows runtime regression suite on a desktop with hardware graphics."""
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]


def build():
    result = subprocess.run(
        ["cargo", "test", "--locked", "--release", "--bin", "deskglaze",
         "--no-run", "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, check=True)
    for line in result.stdout.splitlines():
        item = json.loads(line)
        if (item["reason"] == "compiler-artifact" and item["target"]["name"] == "deskglaze"
                and item["profile"]["test"] and item["executable"]):
            return item["executable"]
    raise RuntimeError("Cargo did not report the DeskGlaze test binary")


def run(exe, folder):
    env = dict(os.environ, APPDATA=folder, LOCALAPPDATA=folder, TEMP=folder, TMP=folder,
               DESKGLAZE_RENDER="gpu", SWITCHER_STRESS="1")
    env.pop("DG_FX_COLD", None)

    def case(name, *, ignored=False, cold=False):
        args = [exe, "--exact", name, "--test-threads=1", "--nocapture"]
        if ignored:
            args.append("--ignored")
        result = subprocess.run(args, cwd=ROOT, env=dict(env, DG_FX_COLD="1") if cold else env,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        output = result.stdout.decode("utf-8", errors="replace")
        print(output, end="", flush=True)
        result.check_returncode()
        if "test result: ok. 1 passed;" not in output:
            raise RuntimeError(f"Missing test: {name}")
        return output

    for name in [
        "launcher::tests::apps_cache_list_reads_only_bounded_metadata",
        "app::tests::apps_inbox_discards_closed_sessions_and_waits_for_shell",
        "layer::tests::layout_events_coalesce_and_window_bounds_expire",
        "layer::worker::tests::idle_canvas_waits_for_messages_without_polling",
        "raster::tests::closing_panel_keeps_island_and_rejects_late_pixels",
        "tasks::tests::shot_cache_fifty_full_frames_stay_within_runtime_budget",
        "tasks::tests::shot_cache_bounds_bytes_and_tracks_reads_replacements_and_removals",
        "tasks::tests::shot_cache_prefers_currently_minimized_windows_over_newer_visible_frames",
        "wincard::tests::shot_bitmap_reuses_only_the_same_frame_and_does_not_pin_pixels",
    ]:
        case(name)

    case("launcher::tests::apps_cache_first_frame_benchmark", ignored=True)
    case("app::switcher_bench::display_power_pauses_frames_and_respects_capture_settings_on_wake", ignored=True)
    case("app::switcher_bench::dock_and_switcher_request_dwm_even_with_cached_frames", ignored=True)
    case("app::switcher_bench::dock_preview_profile", ignored=True)
    timings = {True: [], False: []}
    # Each first submission needs a fresh device. Alternate the order to limit drift.
    for i in range(3):
        for cold in (i % 2 == 0, i % 2 != 0):
            log = case("fx::tests::minimize_first_frame_profile", ignored=True, cold=cold)
            timings[cold].append(int(re.search(r"first_submit_us=(\d+)", log)[1]))
    print("FX median first_submit_us", "cold", median(timings[True]), "warm", median(timings[False]))
    log = case("app::switcher_bench::switcher_profile", ignored=True)
    for stage in ("closed", "repeat"):
        if not re.search(rf"RES {stage} .* shots=0\b", log):
            raise RuntimeError(f"Missing sample or retained preview bitmaps at {stage}")


if __name__ == "__main__":
    binary = build()
    with TemporaryDirectory(prefix="deskglaze-perf-") as temp:
        run(binary, temp)
