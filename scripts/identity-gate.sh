#!/usr/bin/env bash
# Block the operator's personal name, handle, and Gmail addresses.
#
#   scripts/identity-gate.sh [--digests FILE] files [repo]
#   scripts/identity-gate.sh [--digests FILE] commits <base> <head> [repo]
#
# `files` reads every blob in the HEAD tree. It refuses either half of the
# name, the handle, and a Gmail address.
#
# `commits` inspects base..head only; the base commit itself is not inspected.
# It reads the author and committer name and email of each commit, and every
# Co-authored-by trailer line, and refuses the full name (one half directly
# followed by the other), the handle, and a Gmail address.
#
# GitHub noreply addresses, the web-flow account, and bot accounts are allowed.
# The operator's own address is additionally allowed in the author and
# committer EMAIL fields of a commit (operator's ruling, 2026-11-27): GitHub
# authors a merge commit with it, and a landing that goes through a pull
# request must not be refused for that. A Co-authored-by trailer claiming it,
# and the same address in a tracked file, are still findings.
#
# The identifiers are matched by SHA-256 digest (scripts/identity-match.mjs),
# so this public repository holds neither them nor fragments of them. Text is
# lowercased and reduced to [a-z0-9] before every window is hashed, so a value
# split into pieces, or embedded in a longer word, is still caught.
# --digests FILE swaps in a test digest set; a malformed set exits 2.
#
# Findings name the commit SHA or path:line and the kind of match. They never
# include the matched text. Exit 0 clean, 1 on a finding, 2 on a usage error.
set -euo pipefail
exec node "$(cd "$(dirname "$0")" && pwd)/identity-gate.mjs" "$@"
