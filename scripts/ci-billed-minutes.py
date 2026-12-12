#!/usr/bin/env python3
"""Sum GitHub Actions billed-equivalent minutes (stdlib + the `gh` CLI).

    ci-billed-minutes.py START END

START and END are UTC timestamps such as 2026-12-02T19:44:45Z; it counts runs
created in [START, END). Each job's minutes are rounded up and weighted by the
runner's rate (Linux 1x, Windows 2x, macOS 10x), then totalled per workflow
file, event and OS. A job that never got a runner (no steps) is skipped, as it
isn't billed. The totals come from the jobs API, so they won't match the Usage
page exactly. Use the same window length when comparing two periods.

See docs/ci-costs.md. The "before" baseline for #96 was 791 billed-equivalent
minutes over 65 runs (2026-12-01 to 2026-12-02 19:30 UTC).
"""
import collections
import json
import math
import os
import subprocess
import sys
from datetime import datetime

REPO = "doyler/LanShare"
MULT = {"ubuntu": 1, "windows": 2, "macos": 10}


def gh(path):
    """Return every page of a `gh api --paginate` call as a list of documents."""
    out = subprocess.run(["gh", "api", "--paginate", path], check=True,
                         capture_output=True, text=True).stdout
    dec, i, docs = json.JSONDecoder(), 0, []
    while True:
        while i < len(out) and out[i].isspace():
            i += 1
        if i >= len(out):
            return docs
        doc, i = dec.raw_decode(out, i)
        docs.append(doc)


def ts(s):
    return datetime.strptime(s, "%Y-%m-%dT%H:%M:%SZ")


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    start, end = sys.argv[1], sys.argv[2]
    runs = [r for d in gh(f"repos/{REPO}/actions/runs?per_page=100")
            for r in d["workflow_runs"] if start <= r["created_at"] < end]
    tot = collections.defaultdict(lambda: [0, 0])  # key -> [job minutes, billed]
    for r in runs:
        wf = os.path.basename(r["path"].split("@")[0])
        for d in gh(f"repos/{REPO}/actions/runs/{r['id']}/jobs?per_page=100"):
            for j in d["jobs"]:
                if not (j["started_at"] and j["completed_at"] and j["steps"]):
                    continue
                labels = " ".join(j["labels"]).lower()
                os_ = next((k for k in MULT if k in labels), "ubuntu")
                m = max(1, math.ceil(
                    (ts(j["completed_at"]) - ts(j["started_at"])).total_seconds() / 60))
                for key in ((wf, r["event"], os_), ("TOTAL", "", os_)):
                    tot[key][0] += m
                    tot[key][1] += m * MULT[os_]
    print(f"{len(runs)} runs created in [{start}, {end})")
    print(f"{'workflow':14} {'event':18} {'os':8} {'job min':>8} {'billed':>8}")
    for k in sorted(tot, key=lambda k: (k[0] == "TOTAL", k)):
        print(f"{k[0]:14} {k[1]:18} {k[2]:8} {tot[k][0]:8} {tot[k][1]:8}")
    print("BILLED TOTAL", sum(v[1] for k, v in tot.items() if k[0] == "TOTAL"))


if __name__ == "__main__":
    main()
