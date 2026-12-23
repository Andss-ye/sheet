"""Summarize powermetrics GPU samples inside each times.txt window."""

import argparse
from datetime import datetime
import json
from pathlib import Path
import re
from statistics import mean


def samples(log):
    for block in log.split("*** Sampled system activity (")[1:]:
        stamp = block.split(")", 1)[0]
        fields = [re.search(pattern, block) for pattern in (
            r"GPU Power:\s+(\d+) mW",
            r"GPU HW active frequency:\s+(\d+) MHz",
            r"GPU idle residency:\s+([\d.]+)%",
        )]
        if all(fields):
            timestamp = datetime.strptime(stamp, "%a %b %d %H:%M:%S %Y %z")
            yield timestamp, *(float(field[1]) for field in fields)


def reduce(log, times, highest=None):
    rows = list(samples(log))
    if not rows:
        raise ValueError("No GPU power samples")
    windows = {}
    failed = set()
    for line in times.splitlines():
        event, name, *stamp = line.split()
        if event == "FAIL":
            failed.add(name)
            windows.setdefault(name, {})
        else:
            value = stamp[0]
            if "T" in value:
                timestamp = datetime.fromisoformat(value)
            else:
                clock = datetime.strptime(value, "%H:%M:%S").time()
                timestamp = datetime.combine(rows[0][0].date(), clock, rows[0][0].tzinfo)
            windows.setdefault(name, {})[event] = timestamp
    for name, window in windows.items():
        if name in failed:
            yield dict(run=name, valid=False)
            continue
        selected = [row for row in rows if window["start"] < row[0] <= window["end"]]
        if highest:
            selected = sorted(selected, key=lambda row: row[1], reverse=True)[:highest]
        if not selected:
            raise ValueError(f"No samples inside {name}")
        yield dict(run=name, valid=True, samples=len(selected),
                   **{key: round(mean(row[i] for row in selected), 2)
                      for i, key in enumerate(("power_mw", "active_mhz", "idle_pct"), 1)})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("times", type=Path)
    parser.add_argument("--highest", type=int, help="report only the N highest-power samples per run")
    args = parser.parse_args()
    if args.highest is not None and args.highest < 1:
        parser.error("--highest must be positive")
    for row in reduce(args.log.read_text(), args.times.read_text(), args.highest):
        print(json.dumps(row))


if __name__ == "__main__":
    main()
