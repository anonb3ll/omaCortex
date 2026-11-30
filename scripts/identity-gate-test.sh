#!/usr/bin/env bash
# Proves scripts/identity-gate.sh. Every planted case runs against a test digest
# set built from neutral sample tokens (--digests), so the real identifiers
# never appear here, whole or in pieces.
#
# Covered: Gmail authors, committers and trailers are refused and older history
# is not scanned; bots, web-flow and noreply accounts pass; the operator's own
# address passes in the author and committer email fields only, and its
# look-alikes do not; the full name and the handle are refused in commit
# metadata, also when split; in tracked files either half of the name, the
# handle and a Gmail address are refused, also when split into pieces or
# across lines; no report echoes the matched text; a malformed digest set is a
# usage error; the real tree passes under the production set; and CI still runs
# the gate and this suite.
set -euo pipefail

LC_ALL=C
export LC_ALL

root=$(cd "$(dirname "$0")/.." && pwd)
gate=$root/scripts/identity-gate.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Ambient signing, hooks or templates must not change what a fixture commit does.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1

fail() {
  printf 'identity-gate-test: %s\n' "$1" >&2
  exit 1
}

for f in identity-gate.sh identity-gate.mjs identity-match.mjs; do
  [ -f "$root/scripts/$f" ] || fail "scripts/$f is missing"
done

first=zzsamplefirst
surname=zzsamplelast
handle=zzsamplehandle
digests=$work/digests.json
node "$root/scripts/identity-match.mjs" sample "$first" "$surname" "$handle" >"$digests"

# Split so this tracked file does not itself contain a Gmail address.
gmail() {
  printf '%s@%s' "$1" 'gmail.com'
}

full_name() {
  printf '%s %s' Zzsamplefirst Zzsamplelast
}

new_repo() {
  local dir=$1
  git init -q "$dir"
  git -C "$dir" config user.name anonb3ll
  git -C "$dir" config user.email anonb3ll@pm.me
  git -C "$dir" config commit.gpgsign false
  git -C "$dir" commit -q --allow-empty -m 'base'
}

commit_as() {
  local dir=$1 name=$2 email=$3 message=$4
  GIT_AUTHOR_NAME=$name \
    GIT_AUTHOR_EMAIL=$email \
    GIT_COMMITTER_NAME=$name \
    GIT_COMMITTER_EMAIL=$email \
    git -C "$dir" commit -q --allow-empty -m "$message"
}

run_gate() { # args... -> sets output, code
  set +e
  output=$("$gate" --digests "$digests" "$@" 2>&1)
  code=$?
  set -e
}

no_echo() { # label secret
  if grep -qiF -- "$2" <<<"$output"; then
    fail "$1 printed the matched text"
  fi
  if grep -qi 'zzsample' <<<"$output"; then
    fail "$1 printed a sample identifier"
  fi
}

commits_rejected() { # label repo base sha secret [category]
  local label=$1 repo=$2 base=$3 sha=$4 secret=$5 category=${6:-}
  run_gate commits "$base" "$sha" "$repo"
  [ "$code" -eq 1 ] || fail "$label was not rejected (exit $code): $output"
  grep -q "$sha" <<<"$output" || fail "$label did not print the offending SHA"
  if [ -n "$category" ]; then
    grep -qF "$category" <<<"$output" || fail "$label had no '$category' category"
  fi
  no_echo "$label" "$secret"
}

commits_accepted() { # label repo base head
  run_gate commits "$3" "$4" "$2"
  [ "$code" -eq 0 ] || fail "$1 was rejected: $output"
}

# --- commit metadata ---------------------------------------------------------

# A planted Gmail author is rejected, and the report names the SHA only.
repo=$work/planted
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
secret=$(gmail planted-gate)
commit_as "$repo" anonb3ll "$secret" 'planted author'
commits_rejected 'planted Gmail author' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)" "$secret" \
  'forbidden gmail address'

# The same address in a Co-authored-by trailer is rejected.
repo=$work/trailer
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
secret=$(gmail planted-trailer)
git -C "$repo" commit -q --allow-empty -m 'note' -m "Co-authored-by: Someone <$secret>"
commits_rejected 'planted Gmail trailer' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)" "$secret" \
  'Co-authored-by forbidden gmail address'

# A Gmail commit that is the base, not part of base..head, is left alone.
repo=$work/history
git init -q "$repo"
git -C "$repo" config commit.gpgsign false
commit_as "$repo" anonb3ll "$(gmail old-history)" 'old'
old=$(git -C "$repo" rev-parse HEAD)
commit_as "$repo" anonb3ll anonb3ll@pm.me 'new'
commits_accepted 'older history' "$repo" "$old" "$(git -C "$repo" rev-parse HEAD)"
if grep -q "$old" <<<"$output"; then
  fail 'older SHA was reported'
fi

# Allowed GitHub accounts pass, including as committer and as a trailer, and a
# noreply address that embeds the handle passes too.
repo=$work/allowed
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
GIT_AUTHOR_NAME='web-flow' \
  GIT_AUTHOR_EMAIL="1083313+$handle@users.noreply.github.com" \
  GIT_COMMITTER_NAME='github-actions[bot]' \
  GIT_COMMITTER_EMAIL='41898282+github-actions[bot]@users.noreply.github.com' \
  git -C "$repo" commit -q --allow-empty \
  -m 'bots' \
  -m 'Co-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>'
commits_accepted 'bot and noreply accounts' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)"

# The operator's own identity is accepted in COMMIT METADATA: a merge commit
# GitHub creates is authored with it, so a PR landing must not be refused for
# that. Every other Gmail address above is still refused.
repo=$work/operator
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
commit_as "$repo" 'Operator' "$(gmail "$handle")" 'Merge pull request #1 from anonb3ll/topic'
commits_accepted 'operator identity in commit metadata' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)"

# Upper case is the same address.
repo=$work/operator-upper
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
commit_as "$repo" 'Operator' "$(gmail "$handle" | tr '[:lower:]' '[:upper:]')" 'upper-case operator'
commits_accepted 'upper-case operator identity' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)"

# The exemption is exact: a look-alike that shares the handle, a +tag variant,
# a longer tail and another domain are still refused.
for variant in "not-$handle" "$handle+work" "x$handle"; do
  repo=$work/lookalike-$variant
  new_repo "$repo"
  base=$(git -C "$repo" rev-parse HEAD)
  secret=$(gmail "$variant")
  commit_as "$repo" 'Operator' "$secret" 'look-alike author'
  commits_rejected "look-alike $variant" "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)" "$secret"
done
repo=$work/lookalike-tail
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
secret="$(gmail "$handle").attacker.example"
commit_as "$repo" 'Operator' "$secret" 'longer tail'
commits_rejected 'operator address with a longer tail' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)" \
  "$secret" 'forbidden handle'

# The trailer keeps refusing the operator address: a merge never adds one, so a
# trailer claiming it is a fabricated co-author rather than a landing artifact.
repo=$work/operator-trailer
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
secret=$(gmail "$handle")
git -C "$repo" commit -q --allow-empty -m 'merge' -m "Co-authored-by: Operator <$secret>"
commits_rejected 'operator address in a trailer' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)" \
  "$secret" 'Co-authored-by forbidden handle'

# The allowance is per field: the operator committer passes with someone else
# as author, and the address never exempts a name field.
repo=$work/operator-committer
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
GIT_AUTHOR_NAME='anonb3ll' \
  GIT_AUTHOR_EMAIL='anonb3ll@pm.me' \
  GIT_COMMITTER_NAME='Operator' \
  GIT_COMMITTER_EMAIL="$(gmail "$handle")" \
  git -C "$repo" commit -q --allow-empty -m 'committed by the operator'
commits_accepted 'operator committer' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)"

repo=$work/operator-name
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
commit_as "$repo" "$(full_name)" "$(gmail "$handle")" 'named operator'
commits_rejected 'full name beside the operator address' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)" \
  "$first" 'forbidden full name'

# The full name is refused in a name field, in either order and split, and the
# handle is refused when split; one half of the name alone is not a finding in
# commit metadata.
for name in "$(full_name)" 'Zzsamplelast, Zzsamplefirst' 'zzsample-first zzsample.last'; do
  repo=$work/name-$RANDOM
  new_repo "$repo"
  base=$(git -C "$repo" rev-parse HEAD)
  commit_as "$repo" "$name" '1+anonb3ll@users.noreply.github.com' 'named'
  # A noreply address exempts that value, never the name beside it.
  commits_rejected "name '$name'" "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)" "$first" \
    'forbidden full name'
done
repo=$work/split-handle
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
commit_as "$repo" 'zzsample.handle' anonb3ll@pm.me 'split handle'
commits_rejected 'split handle in a name' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)" "$handle" \
  'forbidden handle'
repo=$work/half-name
new_repo "$repo"
base=$(git -C "$repo" rev-parse HEAD)
commit_as "$repo" 'Zzsamplefirst' anonb3ll@pm.me 'one half'
commits_accepted 'one half of the name in commit metadata' "$repo" "$base" "$(git -C "$repo" rev-parse HEAD)"

# A base or head that is not a commit is a usage error.
run_gate commits 0000000000000000000000000000000000000000 HEAD "$repo"
[ "$code" -eq 2 ] || fail "a missing base exited $code, not 2"

# --- tracked files -----------------------------------------------------------

repo=$work/files
new_repo "$repo"
printf 'clean\nCo-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>\n' \
  >"$repo/README"
git -C "$repo" add README
git -C "$repo" commit -q -m 'clean files'
run_gate files "$repo"
[ "$code" -eq 0 ] || fail "a clean tree was rejected: $output"

plant() { # label expected-line expected-kind line...
  local label=$1 line=$2 kind=$3
  shift 3
  local dir=$work/plant-$RANDOM$RANDOM
  new_repo "$dir"
  printf 'clean\n' >"$dir/README"
  printf '%s\n' "$@" >"$dir/fixture.txt"
  git -C "$dir" add -A
  git -C "$dir" commit -q -m planted
  run_gate files "$dir"
  [ "$code" -eq 1 ] || fail "$label was not rejected (exit $code): $output"
  grep -qxF "identity-gate: fixture.txt:$line $kind" <<<"$output" \
    || fail "$label did not report fixture.txt:$line $kind: $output"
  no_echo "$label" zzsample
}

plant 'Gmail address' 1 'forbidden gmail address' "see $(gmail in-file)"
plant 'operator address' 2 'forbidden handle' 'line one' "see $(gmail "$handle")"
plant 'handle' 1 'forbidden handle' "$handle"
plant 'first name' 2 'forbidden first name' 'line one' 'Account owner: Zzsamplefirst.'
plant 'surname in upper case' 1 'forbidden surname' 'OWNER ZZSAMPLELAST'
plant 'hyphenated full name' 1 'forbidden full name' "$(full_name | tr ' ' '-')"
plant 'inside a longer word' 1 'forbidden first name' "x${first}y"
plant 'home path' 1 'forbidden first name' "home=/home/$first"
# Reassembled pieces: what the old gate's own sources did, now caught.
plant 'quoted pieces' 1 'forbidden first name' "first=\$(printf '%s%s' zzsample first)"
plant 'joined pieces' 1 'forbidden surname' "\"\".join((\"zzsample\", \"last\"))"
plant 'handle in an email local part' 1 'forbidden handle' "contact: $handle+work@example.com"
plant 'pieces across lines' 1 'forbidden first name' 'v="zzsam" +' '  "plefirst"'

# A blob only in the working tree is not part of HEAD, as with git grep HEAD.
repo=$work/untracked
new_repo "$repo"
printf 'clean\n' >"$repo/README"
git -C "$repo" add README
git -C "$repo" commit -q -m clean
printf '%s\n' "$first" >"$repo/scratch.txt"
run_gate files "$repo"
[ "$code" -eq 0 ] || fail "an untracked file was scanned: $output"

# --- digest sets -------------------------------------------------------------

# A malformed digest set is a usage error, not a silent pass.
bad=$work/bad.json
for body in '[]' 'not json' \
  "$(node -e 'const d=JSON.parse(require("fs").readFileSync(process.argv[1]));console.log(JSON.stringify(d.slice(1)))' "$digests")" \
  "$(sed 's/"length":12/"length":2/' "$digests")" \
  "$(sed 's/"role":"handle"/"role":"first"/' "$digests")" \
  "$(sed 's/"sha256":"[0-9a-f]\{4\}/"sha256":"XXXX/' "$digests")"; do
  printf '%s\n' "$body" >"$bad"
  set +e
  "$gate" --digests "$bad" files "$root" >/dev/null 2>&1
  code=$?
  set -e
  [ "$code" -eq 2 ] || fail "a malformed digest set exited $code, not 2: $body"
done
set +e
"$gate" --digests "$work/missing.json" files "$root" >/dev/null 2>&1
code=$?
set -e
[ "$code" -eq 2 ] || fail "a missing digest file exited $code, not 2"

# --- the real repository -----------------------------------------------------

# The real tree passes under the production set. This is the check that keeps
# every identifier, whole or split, out of the repository, this suite and the
# gate's own sources included.
set +e
output=$("$gate" files "$root" 2>&1)
code=$?
set -e
[ "$code" -eq 0 ] || fail "the repository itself fails the gate: $output"

# CI runs the gate on tracked files and new commits, and runs this suite.
# Unwiring a step, or commenting it out, fails here: comment lines are dropped.
ci=$root/.github/workflows/ci.yml
live=$(grep -v '^[[:space:]]*#' "$ci")
for step in 'scripts/identity-gate-test\.sh' 'scripts/identity-gate\.sh files' \
  'scripts/identity-gate\.sh commits "\$BASE_SHA" "\$HEAD_SHA"' \
  'scripts/identity-gate\.sh commits "\$BEFORE_SHA" "\$AFTER_SHA"'; do
  grep -Eq "(^|[[:space:]])$step" <<<"$live" || fail "ci.yml does not run $step"
done

printf 'identity-gate-test: ok\n'
