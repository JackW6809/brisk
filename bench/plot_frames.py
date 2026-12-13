"""Draws bench/results/frame_times.png from a results file.

    python3 bench/plot_frames.py bench/results/runs_YYYY-MM-DD.json

Plots one run per editor, the median run by frames over 12.5 ms (a
skipped refresh at 120 Hz), and writes the run it chose to
brisk_frames.json and id_frames.json beside the picture. Needs matplotlib.
"""

import json
import os
import sys

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt

BRISK = "#257de0"
ID = "#f47230"
INK = "#1f1f1f"
MUTED = "#6b6b6b"
GRID = "#e6e6e6"
STUTTER_MS = 33.3  # below 30 fps: a stutter you can see


def median_run(runs):
    """The run in the middle by frames over 12.5 ms."""
    return sorted(runs, key=lambda d: sum(v > 12.5 for v in d))[len(runs) // 2]


def stats(d):
    s = sorted(d)
    return {
        "p95": s[int(len(s) * 0.95)],
        "worst": s[-1],
        "stutters": sum(v > STUTTER_MS for v in d),
    }


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    if len(sys.argv) < 2:
        sys.exit("usage: plot_frames.py RUNS.json")
    path = sys.argv[1]
    res = json.load(open(path))
    out_dir = os.path.dirname(os.path.abspath(path))

    brisk_run = res["brisk"]["runs"]
    brisk = median_run([r["frames"] for r in brisk_run])
    bench = next(r["bench"] for r in brisk_run if r["frames"] is brisk)
    idf = median_run(res["id_all"]["runs"])
    json.dump(brisk, open(os.path.join(out_dir, "brisk_frames.json"), "w"))
    json.dump(idf, open(os.path.join(out_dir, "id_frames.json"), "w"))

    b, i = stats(brisk), stats(idf)
    plt.rcParams.update({"font.family": "Helvetica Neue", "font.size": 12, "text.color": INK})
    fig, ax = plt.subplots(figsize=(14, 6.6), dpi=125)
    ax.plot(range(len(idf)), idf, color=ID, lw=2, solid_joinstyle="round",
            label=f"iD 2.42.3 (Chrome): p95 {i['p95']:.1f} ms, worst {i['worst']:.0f} ms, {i['stutters']} stutters")
    ax.plot(range(len(brisk)), brisk, color=BRISK, lw=2, solid_joinstyle="round",
            label=f"Brisk (Rust, GPU): p95 {b['p95']:.1f} ms, worst {b['worst']:.0f} ms, {b['stutters']} stutters")

    top = max(i["worst"], b["worst"]) * 1.08
    ax.set_ylim(0, top)
    ax.set_xlim(0, max(len(idf), len(brisk)))
    ax.axhline(STUTTER_MS, color=MUTED, lw=1.2, ls=(0, (4, 3)))
    ax.text(1.008, STUTTER_MS, "visible stutter\n(below 30 fps)", transform=ax.get_yaxis_transform(),
            va="bottom", color=MUTED, fontsize=11)

    k = max(range(len(idf)), key=lambda n: idf[n])
    ax.annotate(f"iD freezes for {idf[k]:.0f} ms", xy=(k, idf[k]), xytext=(k - 140, idf[k] * 0.9),
                color=INK, fontsize=12, ha="right", arrowprops={"arrowstyle": "-", "color": MUTED, "lw": 1})

    ax.set_title(f"Frame times while panning and zooming: iD stutters {i['stutters']} times, Brisk "
                 + ("never" if b["stutters"] == 0 else f"{b['stutters']} times"),
                 loc="left", fontsize=16, pad=14)
    ax.set_ylabel("Time per frame (ms)  —  lower is better", color=MUTED)
    ax.set_xlabel("Frame (same 600-frame pan and zoom loop over the same area)", color=MUTED)
    ax.grid(axis="y", color=GRID, lw=1)
    ax.set_axisbelow(True)
    for s in ("top", "right"):
        ax.spines[s].set_visible(False)
    for s in ("left", "bottom"):
        ax.spines[s].set_color("#bdbdbd")
    ax.tick_params(colors=MUTED)
    ax.legend(loc="upper left", frameon=False, fontsize=13, handlelength=2.2)

    fig.text(0.012, 0.012,
             f"{res['date']}. M4 Pro, 120 Hz display, local OSM copy, vsync on. Brisk: {bench['nodes']:,} nodes / "
             f"{bench['ways']:,} ways, {bench['segments'] // 1000}k segments, frames stamped at the display refresh.\n"
             f"iD: {res['id_all']['entities']:,} entities, every feature drawn, frames stamped by requestAnimationFrame. "
             "Median of 3 runs each.",
             color=MUTED, fontsize=9.5)
    fig.tight_layout(rect=(0, 0.05, 1, 1))
    fig.savefig(os.path.join(out_dir, "frame_times.png"))
    print("wrote", os.path.join(out_dir, "frame_times.png"))


if __name__ == "__main__":
    main()
