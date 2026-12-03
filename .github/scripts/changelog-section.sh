#!/usr/bin/env bash
# Print the release notes for one version: the body of its `## [X.Y.Z]`
# section in CHANGELOG.md, followed by the link definitions that body uses
# (they sit at the bottom of the file, outside every section, so without them
# `[#35]` would show up literally in the GitHub Release). Lines wrapped in the
# file are joined, because GitHub shows each newline in a Release as a line
# break.
#
#   changelog-section.sh X.Y.Z [CHANGELOG.md]
#
# X.Y.Z has no `v` prefix. Exits 1, printing nothing to stdout, when the
# version is malformed or has no section, or its section is empty.
set -euo pipefail

version=${1:-}
file=${2:-"$(dirname "$0")/../../CHANGELOG.md"}

if ! [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$ ]]; then
  echo "::error::'$version' is not a version like 1.2.3 (no 'v' prefix)" >&2
  exit 1
fi
if [ ! -f "$file" ]; then
  echo "::error::$file not found" >&2
  exit 1
fi

notes=$(awk -v ver="$version" '
  BEGIN { head = "## [" ver "]" }
  # Link definitions: remember them, and they end any section.
  /^\[[^]]+\]:[ \t]/ {
    inside = 0
    label = $0
    sub(/^\[/, "", label); sub(/\]:.*$/, "", label)
    defs[++ndefs] = $0; labels[ndefs] = label
    next
  }
  /^## / {
    inside = (substr($0, 1, length(head)) == head &&
              (length($0) == length(head) || substr($0, length(head) + 1, 1) ~ /[ \t]/))
    if (inside) found = 1
    next
  }
  inside { body[++nbody] = $0 }
  END {
    if (!found) exit 2
    # Trim blank lines at both ends of the body.
    first = 1; last = nbody
    while (first <= last && body[first] ~ /^[ \t]*$/) first++
    while (last >= first && body[last] ~ /^[ \t]*$/) last--
    if (first > last) exit 3
    # GitHub shows every newline in a Release body as a line break, so an
    # entry wrapped in the file would look ragged there. Join the lines
    # Markdown itself would join: a line that is not blank, a list item, a
    # heading, a quote, a table row or a code fence continues the line before
    # it. Code fences are copied as they are, and a line ending in two spaces
    # or a backslash keeps its break.
    nout = 0; fence = 0; joinable = 0
    for (i = first; i <= last; i++) {
      line = body[i]
      sub(/\r$/, "", line)
      if (line ~ /^[ \t]*(```|~~~)/) {
        out[++nout] = line; fence = !fence; joinable = 0; continue
      }
      if (fence) { out[++nout] = line; continue }
      if (line ~ /^[ \t]*$/) { out[++nout] = ""; joinable = 0; continue }
      if (joinable && line !~ /^[ \t]*([-*+]|[0-9]+[.)])[ \t]/ && line !~ /^[ \t]*[>|]/ &&
          line !~ /^[ \t]*(#|##|###|####|#####|######)([ \t]|$)/) {
        sub(/[ \t]+$/, "", out[nout])
        sub(/^[ \t]+/, "", line)
        out[nout] = out[nout] " " line
      } else {
        out[++nout] = line
      }
      joinable = (line !~ /(  |\\)$/ && line !~ /^[ \t]*\|/ &&
                  line !~ /^[ \t]*(#|##|###|####|#####|######)([ \t]|$)/)
    }
    text = ""
    for (i = 1; i <= nout; i++) { print out[i]; text = text out[i] "\n" }
    sep = 0
    for (i = 1; i <= ndefs; i++) {
      if (index(text, "[" labels[i] "]") > 0 && !(labels[i] in seen)) {
        seen[labels[i]] = 1
        if (!sep) { print ""; sep = 1 }
        print defs[i]
      }
    }
  }
' "$file") && rc=0 || rc=$?

case $rc in
  0) printf '%s\n' "$notes" ;;
  2) echo "::error::$file has no '## [$version]' section; add one before tagging v$version" >&2; exit 1 ;;
  3) echo "::error::the '## [$version]' section of $file is empty" >&2; exit 1 ;;
  *) echo "::error::could not read $file" >&2; exit 1 ;;
esac
