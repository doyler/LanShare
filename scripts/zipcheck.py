#!/usr/bin/env python3
"""Validate a ZIP archive with Python's zipfile (stdlib only).

Used by tests/zip64.rs so that LanShare's ZIP64 output is checked by a reader
other than the `zip` crate.

    zipcheck.py ARCHIVE [--count N] [--entry NAME=SIZE ...]

`ZipFile.testzip()` reads every entry and verifies its CRC-32. `--count` checks
the number of entries, and each `--entry` checks one entry's uncompressed size.
Exits 0 and prints "OK ..." on success, otherwise exits 1 with the reason on
stderr.
"""

import argparse
import sys
import zipfile


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("archive")
    ap.add_argument("--count", type=int, help="expected number of entries")
    ap.add_argument(
        "--entry",
        action="append",
        default=[],
        metavar="NAME=SIZE",
        help="expected uncompressed size of one entry (repeatable)",
    )
    args = ap.parse_args()

    try:
        with zipfile.ZipFile(args.archive) as z:
            infos = z.infolist()
            if args.count is not None and len(infos) != args.count:
                print(f"expected {args.count} entries, found {len(infos)}", file=sys.stderr)
                return 1
            sizes = {i.filename: i.file_size for i in infos}
            for spec in args.entry:
                name, _, want = spec.rpartition("=")
                if not name or not want.isdigit():
                    print(f"bad --entry {spec!r}, expected NAME=SIZE", file=sys.stderr)
                    return 1
                if name not in sizes:
                    print(f"missing entry {name!r}", file=sys.stderr)
                    return 1
                if sizes[name] != int(want):
                    print(
                        f"entry {name!r}: expected {want} bytes, found {sizes[name]}",
                        file=sys.stderr,
                    )
                    return 1
            bad = z.testzip()
            if bad is not None:
                print(f"CRC or read error in entry {bad!r}", file=sys.stderr)
                return 1
            print(f"OK {len(infos)} entries")
    except (zipfile.BadZipFile, OSError, NotImplementedError, RuntimeError) as e:
        print(f"invalid archive: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
