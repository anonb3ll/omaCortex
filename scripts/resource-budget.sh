#!/usr/bin/env bash
# Print what the running omaCortex recorder costs: average CPU since it
# started, resident memory, and how much disk the database takes per day of
# history. Reads /proc and file sizes, plus row counts and the first and last
# day from the database when sqlite3 is installed. It never reads a title or
# any other recorded text.
set -euo pipefail

pid=""
for p in $(pgrep -x omacortex || true); do
  if tr '\0' ' ' <"/proc/$p/cmdline" | grep -q ' daemon'; then
    pid=$p
    break
  fi
done
if [ -z "$pid" ]; then
  echo "no running omacortex daemon" >&2
  exit 1
fi

read -r utime stime start < <(awk '{ print $14, $15, $22 }' "/proc/$pid/stat")
ticks=$(getconf CLK_TCK)
uptime=$(cut -d' ' -f1 /proc/uptime)
awk -v u="$utime" -v s="$stime" -v st="$start" -v t="$ticks" -v up="$uptime" 'BEGIN {
  cpu = (u + s) / t; ran = up - st / t
  printf "cpu       %.1f s in %.1f h running = %.3f%% of one core\n", cpu, ran / 3600, 100 * cpu / ran
}'
awk '/^VmRSS|^VmHWM|^Threads/ { printf "%-9s %s %s\n", $1, $2, $3 }' "/proc/$pid/status"

data=${XDG_DATA_HOME:-$HOME/.local/share}/omacortex
db=$data/cortex.db
[ -f "$db" ] || { echo "no database at $db" >&2; exit 1; }
size=$(stat -c %s "$db")
wal=$(stat -c %s "$db-wal" 2>/dev/null || echo 0)
awk -v d="$size" -v w="$wal" 'BEGIN { printf "database  %.2f MB, write-ahead log %.2f MB\n", d / 1048576, w / 1048576 }'
if command -v sqlite3 >/dev/null; then
  sqlite3 -readonly "file:$db?mode=ro" \
    "SELECT count(*), count(DISTINCT date(started_at, 'unixepoch', 'localtime')),
            date(min(started_at), 'unixepoch', 'localtime'), date(max(started_at), 'unixepoch', 'localtime')
     FROM activity;" |
    awk -F'|' -v size="$size" '{
      printf "history   %d rows over %d days (%s to %s)\n", $1, $2, $3, $4
      if ($2 > 0) printf "per day   %.0f rows, %.0f KB\n", $1 / $2, size / $2 / 1024
    }'
fi
