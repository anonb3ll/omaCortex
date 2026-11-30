#!/usr/bin/env bash
# install.sh --build must never let cargo write inside the plugin folder: the
# Omarchy shell reloads a plugin on every file written there. A fake cargo
# records where it was asked to build; the test checks that place, the
# installed binary, and that an old in-tree binary no longer shadows it.
set -euo pipefail

src=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fail() {
  printf 'install-build-test: %s\n' "$1" >&2
  exit 1
}

fake=$work/fakebin
mkdir -p "$fake"
cat >"$fake/cargo" <<'EOF'
#!/bin/sh
set -eu
[ "$1" = build ] || exit 0
printf '%s\n' "${CARGO_TARGET_DIR:-unset}" >"$FAKE_LOG"
printf '%s\n' "$PWD" >>"$FAKE_LOG"
mkdir -p "$CARGO_TARGET_DIR/release"
printf '#!/bin/sh\necho "omacortex 0.0.0-fake"\n' >"$CARGO_TARGET_DIR/release/omacortex"
chmod +x "$CARGO_TARGET_DIR/release/omacortex"
EOF
printf '#!/bin/sh\necho "rustc 1.90.0 (fake)"\n' >"$fake/rustc"
printf '#!/bin/sh\nexit 0\n' >"$fake/cc"
# The real omarchy-shell would reload the plugins of whoever runs the test.
printf '#!/bin/sh\nexit 0\n' >"$fake/omarchy-shell"
chmod +x "$fake"/*

run_install() {
  local home=$1
  shift
  env -i PATH="$fake:/usr/bin:/bin" HOME="$home" FAKE_LOG="$work/cargo.log" "$@" \
    "$plugin/install.sh" --build >"$work/out.log" 2>&1 ||
    { cat "$work/out.log" >&2; fail "install.sh --build failed"; }
}

new_plugin() {
  plugin=$work/home/.config/omarchy/plugins/example.omacortex
  rm -rf "$work/home"
  mkdir -p "$plugin"
  cp -R "$src/install.sh" "$src/bin" "$src/Cargo.toml" "$plugin/"
}

# Default: builds in the XDG cache, installs into libexec/.
new_plugin
run_install "$work/home"
want="$work/home/.cache/omacortex/target"
[ "$(sed -n 1p "$work/cargo.log")" = "$want" ] ||
  fail "cargo built in $(sed -n 1p "$work/cargo.log"), want $want"
[ ! -e "$plugin/target" ] || fail "install.sh created $plugin/target"
[ -x "$plugin/libexec/omacortex" ] || fail "libexec/omacortex was not installed"
[ ! -e "$plugin/libexec/.omacortex.new" ] || fail "temporary binary left behind"
"$plugin/bin/omacortex" --version | grep -qx 'omacortex 0.0.0-fake' ||
  fail "launcher did not run the installed binary"

# XDG_CACHE_HOME moves the default.
new_plugin
run_install "$work/home" XDG_CACHE_HOME="$work/xdg"
[ "$(sed -n 1p "$work/cargo.log")" = "$work/xdg/omacortex/target" ] ||
  fail "XDG_CACHE_HOME was not honoured"

# An explicit CARGO_TARGET_DIR wins.
new_plugin
run_install "$work/home" CARGO_TARGET_DIR="$work/explicit"
[ "$(sed -n 1p "$work/cargo.log")" = "$work/explicit" ] ||
  fail "CARGO_TARGET_DIR was not honoured"

# A binary an older install.sh left in target/release would shadow libexec/.
new_plugin
mkdir -p "$plugin/target/release"
printf '#!/bin/sh\necho stale\n' >"$plugin/target/release/omacortex"
chmod +x "$plugin/target/release/omacortex"
run_install "$work/home"
[ ! -e "$plugin/target/release/omacortex" ] || fail "stale in-tree binary was kept"
"$plugin/bin/omacortex" --version | grep -qx 'omacortex 0.0.0-fake' ||
  fail "launcher still runs the stale in-tree binary"

printf 'install-build-test: ok\n'
