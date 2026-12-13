"""Build the GitHub figures from the recorded CSVs, using Python 3.10+."""

import argparse
import csv
from collections import defaultdict
from html import escape
from pathlib import Path
from statistics import median

DOCS = Path(__file__).resolve().parent
BLUE, TEAL, ORANGE = "#325BAB", "#00776D", "#B95A14"
INK, MUTED, GRID = "#122C43", "#425C70", "#D5E1E9"
WIDTH = 1040


def read(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        return list(csv.DictReader(stream))


def medians(name, keys, metrics, expected):
    groups = defaultdict(dict)
    for row in read(DOCS / "data" / name):
        key = tuple(row[k] for k in keys)
        run = int(row["run"])
        if run in groups[key] or int(row["peers"]) != 8192:
            raise ValueError(f"{name} has a duplicate trial or wrong peer count")
        groups[key][run] = [float(row[m]) for m in metrics]
    if len(groups) != expected or any(set(g) != {1, 2, 3} for g in groups.values()):
        raise ValueError(f"{name} needs three trials for every configuration")
    return {key: list(map(median, zip(*group.values()))) for key, group in groups.items()}


class Figure:
    def __init__(self, height, title, description):
        self.items = [
            f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" '
            f'viewBox="0 0 {WIDTH} {height}" role="img" aria-labelledby="title desc" '
            'font-family="Segoe UI, Helvetica, Arial, sans-serif">',
            f'<title id="title">{escape(title)}</title>',
            f'<desc id="desc">{escape(description)}</desc>',
            '<rect width="100%" height="100%" fill="#FFFFFF"/>',
        ]
        self.text(30, 43, title, 28, bold=True)

    def text(self, x, y, label, size=17, color=INK, bold=False, anchor="start"):
        self.items.append(
            f'<text x="{x:.2f}" y="{y:.2f}" text-anchor="{anchor}" font-size="{size}" '
            f'fill="{color}" font-weight="{600 if bold else 400}">{escape(str(label))}</text>'
        )

    def rect(self, x, y, w, h, color, radius=0):
        self.items.append(
            f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{h:.2f}" '
            f'rx="{radius}" fill="{color}"/>'
        )

    def output(self):
        return "\n".join([*self.items, "</svg>", ""])


def matrix():
    reports = read(DOCS.parent / "crates/diagonal-bench/data/warehouse.csv")
    sites = list(dict.fromkeys(r[key] for r in reports for key in ("reporter", "peer")))
    fig = Figure(490, "The main diagonal counts unresolved partners",
                 "Paris corrects 118 to 120 cases and Berlin confirms 70. "
                 "The four counts change from 1, 2, 1, 0 to all zeros.")
    fig.text(30, 76, "Each row reports cases with the sites across the top. A dash means no statement.", 18, MUTED)
    for x, batch, label in [(30, 1, "Initial reports"), (548, 3, "After both corrections")]:
        values = {(r["reporter"], r["peer"]): r["cases"] for r in reports if int(r["batch"]) <= batch}
        fig.text(x, 123, label, 22, bold=True)
        for i, site in enumerate(sites):
            fig.text(x + 143 + 92*i, 165, site, bold=True, anchor="middle")
            fig.text(x, 210 + 53*i, site, bold=True)
            count = 0
            for j, peer in enumerate(sites):
                if i == j:
                    continue
                a, b = values.get((site, peer)), values.get((peer, site))
                count += a != b
                fill = "#FFE5CC" if a != b else ("#E0F3EF" if a else "#F1F5F8")
                fig.rect(x + 99 + 92*j, 179 + 53*i, 88, 49, fill, 6)
                fig.text(x + 143 + 92*j, 210 + 53*i, a or "—", 20, anchor="middle")
            fig.rect(x + 99 + 92*i, 179 + 53*i, 88, 49, INK, 6)
            fig.text(x + 143 + 92*i, 211 + 53*i, count, 23, "#FFFFFF", True, "middle")
    for x, fill, name in [(30, INK, "Peer count"), (230, "#FFE5CC", "Unresolved pair"),
                          (475, "#E0F3EF", "Agreement"), (686, "#F1F5F8", "Neither site reported")]:
        fig.rect(x, 419, 19, 19, fill, 4)
        fig.text(x + 30, 435, name)
    fig.text(30, 471, "Paris revises 118 to 120 cases. Berlin then confirms 70. The number of unresolved pairs falls from 2 to 1 to 0.", 17, MUTED)
    return fig.output()


def costs():
    keys = ["differences", "placement", "query"]
    metrics = ["read_p50_us", "read_p99_us", "commit_p50_us", "commit_p99_us", "bytes"]
    data = medians("paired.csv", keys, metrics, 18)
    fig = Figure(478, "Sparse differences cost less to read and more to write",
                 "With 82 differences, reads took 32.70 versus 2681.19 microseconds. "
                 "With 8192 differences a scan was faster and took less space.")
    fig.text(30, 77, "Diagonal placement  /  8,192 peers per row  /  Median of three trials  /  Lower is better", 18, MUTED)
    panels = [
        (30, 130, "82 differences · list time", "82", 0, 3000, 1, "µs"),
        (548, 130, "82 differences · one commit", "82", 2, 5, 1, "µs"),
        (30, 317, "All differ · list time", "8192", 0, 4.5, 1000, "ms"),
        (548, 317, "All differ · sealed size", "8192", 4, 3, 1_000_000, "MB"),
    ]
    for x, y, title, k, metric, limit, divisor, unit in panels:
        fig.text(x, y, title, 21, bold=True)
        for j, (key, label, color) in enumerate([("scan", "Plain", BLUE), ("index", "Indexed", TEAL)]):
            value = data[k, "diagonal", key][metric] / divisor
            top = y + 24 + j*44
            fig.text(x, top + 19, label, 18)
            fig.rect(x + 85, top, 258, 25, "#EDF2F6")
            fig.rect(x + 85, top, 258*value/limit, 25, color)
            fig.text(x + 465, top + 19, f"{value:,.2f} {unit}", 18, bold=True, anchor="end")
        fig.text(x + 85, y + 121, "0", 15, MUTED)
        fig.text(x + 343, y + 121, f"{limit:,} {unit}", 15, MUTED, anchor="end")
    fig.rect(30, 275, 980, 1, GRID)
    return fig.output()


def density(snapshot=False):
    source = "snapshot-density.csv" if snapshot else "density.csv"
    data = medians(source, ["differences", "query"], ["read_p50_us"], 30)
    if snapshot:
        fig = Figure(670, "Three ways to list differences on the same paired matrix",
                     "The index wins at 50% disagreement. The single-snapshot scan wins "
                     "at 75%. At 90% the two read times differ by less than 2%.")
        labels = [("index", "Index", TEAL), ("paired_scan", "Two calls", ORANGE),
                  ("snapshot_scan", "Snapshot", BLUE)]
        note = "The index and the native scan each use one snapshot. Separate row and column calls require a quiet store."
    else:
        fig = Figure(670, "How much does the fraction of differences matter?",
                     "The index wins at half the peers in disagreement. Near 100% a full "
                     "row and column scan takes less time. All values are milliseconds.")
        labels = [("index", "Index", TEAL), ("paired_scan", "Paired", ORANGE), ("plain_scan", "Plain", BLUE)]
        note = "Paired scans read both axes of the indexed store. Plain scans read the same reports in a separate table."
    fig.text(30, 78, "Time to list differences for one row, in milliseconds  /  8,192 peers  /  Median of three p50s", 18, MUTED)
    fig.text(30, 130, "Differing", 16, MUTED, True)
    fig.text(119, 130, "Peers", 16, MUTED, True)
    for i in range(5):
        x = 206 + i*105
        fig.text(x, 130, str(i), 16, MUTED, anchor="middle")
        fig.rect(x, 146, 1, 455, GRID)

    def mark(i, x, y):
        color = labels[i][2]
        if i == 0:
            fig.items.append(f'<circle cx="{x:.2f}" cy="{y}" r="6" fill="{color}"/>')
        elif i == 1:
            fig.items.append(f'<path d="M{x:.2f} {y-7}l7 7-7 7-7-7z" fill="{color}"/>')
        else:
            fig.rect(x-5, y-5, 10, 10, color)

    for i, (_, label, color) in enumerate(labels):
        mark(i, 704 + i*111, 123)
        fig.text(718 + i*111, 130, label, 17, color, True)

    for row, k in enumerate(sorted(set(k for k, _ in data), key=int)):
        y = 167 + row*46
        fig.text(91, y+6, f"{100*int(k)/8192:.0f}%", 17, anchor="end")
        fig.text(164, y+6, f"{int(k):,}", 17, MUTED, anchor="end")
        fig.rect(30, y+23, 980, 1, GRID)
        for i, (query, _, color) in enumerate(labels):
            ms = data[k, query][0]/1000
            mark(i, 206 + ms*105, y + (i-1)*11)
            fig.text(774 + i*111, y+6, f"{ms:.3f}" if ms >= 0.001 else "<0.001",
                     17, color, True, "end")
    fig.text(30, 645, note, 17, MUTED)
    return fig.output()


def pressure():
    groups = defaultdict(list)
    for row in read(DOCS / "data/cpu-pressure.csv"):
        key = row["durability"], int(row["cpus"]), row["version"]
        count = int(row["commits"])
        groups[key].append((count * 1e6 / int(row["elapsed_us"]), int(row["cpu_us"]) / count))

    fig = Figure(753, "Four writers on one, two or four logical CPUs",
                 "Before and current throughput and CPU time per commit. Each pair of bars "
                 "compares the two versions on the same CPUs. Write and Sync use separate scales.")
    fig.text(30, 78, "Median of 12 runs per configuration   /   One indexed read per eight commits", 18, MUTED)
    for mode, top, rate_max, cpu_max in [("write", 122, 400000, 40), ("sync", 445, 1000, 120)]:
        fig.text(30, top, mode.capitalize(), 22, bold=True)
        fig.text(210, top, "Commits per second", 19, bold=True)
        fig.text(620, top, "CPU time per commit (µs)", 19, bold=True)
        fig.text(30, top + 29, "CPUs", 16, MUTED)
        fig.text(104, top + 29, "Version", 16, MUTED)
        for x, maximum in [(210, rate_max), (620, cpu_max)]:
            fig.text(x, top + 29, "0", 16, MUTED)
            fig.text(x + 265, top + 29, f"{maximum:,}", 16, MUTED, anchor="end")
        for i, cpus in enumerate((1, 2, 4)):
            y = top + 44 + i * 81
            fig.text(52, y + 34, str(cpus), 21, bold=True, anchor="middle")
            for j, (version, color) in enumerate([("before", BLUE), ("current", TEAL)]):
                samples = groups[mode, cpus, version]
                if len(samples) != 12:
                    raise ValueError(f"Expected 12 trials for {mode}, {cpus}, {version}")
                rate, cpu = map(median, zip(*samples))
                v = y + 32*j
                fig.text(104, v + 17, version.capitalize(), 17, color, True)
                for x, value, limit, label in [(210, rate, rate_max, f"{rate:,.0f}"),
                                                (620, cpu, cpu_max, f"{cpu:.2f}")]:
                    if not 0 < value <= limit:
                        raise ValueError(f"Update the {mode} axis limit for {value}")
                    fig.rect(x, v, 265, 20, "#EDF2F6")
                    fig.rect(x, v, 265*value/limit, 20, color)
                    fig.text(x + 381, v + 17, label, 18, bold=True, anchor="end")
            if i < 2:
                fig.rect(30, y + 66, 980, 1, GRID)
    return fig.output()


def sync_overlap():
    rows = read(DOCS / "data/sync-commits.csv")
    fig = Figure(436, "Whose synchronization overlaps each commit?",
                 "Share of elapsed commit time during a sync_data call by the same writer, "
                 "another writer or neither. Both groups include twelve instrumented runs.")
    fig.text(30, 77, "Share of total commit time across 12 runs per configuration", 18, MUTED)
    colors = (BLUE, TEAL, GRID)
    for x, color, label in zip((30, 266, 524), colors,
                               ("Same writer", "Another writer", "No sync in progress")):
        fig.rect(x, 100, 19, 19, color, 3)
        fig.text(x + 28, 116, label)
    for prefix, top, label in [("", 163, "All commits"), ("tail_", 310, "Slowest 1% in each run")]:
        fig.text(30, top, label, 21, bold=True)
        fig.text(1008, top, "Any sync", 17, MUTED, anchor="end")
        for i, writers in enumerate((1, 4)):
            subset = [r for r in rows if int(r["writers"]) == writers and r["timed"] == "true"]
            total, own, overlap = (sum(float(r[prefix + k + "_us"]) for r in subset)
                                   for k in ("total", "sync", "overlap"))
            if len(subset) != 12 or not 0 < own <= overlap <= total:
                raise ValueError(f"Invalid sync data for {writers} writers")
            x, y = 154, top + 16 + 44*i
            fig.text(30, y + 23, "1 writer" if writers == 1 else "4 writers", 18)
            for value, color in zip((own, overlap - own, total - overlap), colors):
                width = 738 * value / total
                fig.rect(x, y, width, 33, color)
                if width > 70:
                    fig.text(x + width / 2, y + 23, f"{value / total:.2%}", 18,
                             INK if color == GRID else "#FFFFFF", True, "middle")
                x += width
            fig.text(1008, y + 23, f"{overlap / total:.2%}", 19, bold=True, anchor="end")
    return fig.output()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if any committed figure is stale")
    args = parser.parse_args()
    for name, render in [
        ("warehouse", matrix), ("paired-costs", costs), ("density", density),
        ("snapshot-density", lambda: density(snapshot=True)),
        ("cpu-pressure", pressure),
        ("sync-overlap", sync_overlap),
    ]:
        path = DOCS / "img" / f"{name}.svg"
        content = render()
        if args.check:
            if content != path.read_text(encoding="utf-8"):
                raise SystemExit(f"Regenerate {path} with python docs/figures.py")
        else:
            path.write_text(content, encoding="utf-8", newline="\n")
