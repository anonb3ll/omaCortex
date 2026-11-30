#!/bin/sh
# Installs the omaCortex recorder binary for the shell plugin and your shell.
#
#   ./install.sh               build with cargo if present, else download the
#                              matching release (checksum-verified); link
#                              `omacortex` into ~/.local/bin
#   ./install.sh --build       require a local cargo build
#   ./install.sh --download    require the prebuilt release binary
#   ./install.sh --systemd     also run the recorder as a systemd user service
#                              (only if you do not enable the shell plugin)
#   ./install.sh --meaning     download the optional meaning-recall model from
#                              Hugging Face (pinned revision, sha256-checked)
#                              and install it; run after installing omacortex
#   ./install.sh --uninstall
#
# Building needs Rust 1.89 or newer, a C compiler (cc, gcc, or clang), make
# and perl (the bundled SQLCipher and OpenSSL sources are compiled in).
# It never grants consent: recording starts only after `omacortex enable`.
set -eu

root=$(cd "$(dirname "$0")" && pwd -P)
repo="anonb3ll/omaCortex"
bin_dir="$HOME/.local/bin"
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
unit="$unit_dir/omacortex.service"
mode=auto
systemd=no

say() { printf '%s\n' "$*"; }
die() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

uninstall() {
  if [ -f "$unit" ]; then
    systemctl --user disable --now omacortex.service 2>/dev/null || true
    rm -f "$unit"
    systemctl --user daemon-reload 2>/dev/null || true
    say "removed $unit"
  fi
  if [ -L "$bin_dir/omacortex" ]; then
    rm -f "$bin_dir/omacortex"
    say "removed $bin_dir/omacortex"
  fi
  rm -rf "$root/libexec"
  say "Your history is untouched. Delete it with: rm -rf ~/.local/share/omacortex ~/.local/state/omacortex"
}

# The meaning-recall model: potion-base-8M at one fixed revision. omacortex
# itself never downloads anything; `omacortex meaning install` checks these
# same sums, which are compiled into it, before it copies the files.
meaning_repo="minishlab/potion-base-8M"
meaning_rev="bf8b056651a2c21b8d2565580b8569da283cab23"
meaning_sum_model=f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2
meaning_sum_vocab=e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50

install_meaning() {
  [ -x "$root/bin/omacortex" ] || die "bin/omacortex is missing"
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  for file in model.safetensors tokenizer.json; do
    case "$file" in
      model.safetensors) expected=$meaning_sum_model ;;
      *) expected=$meaning_sum_vocab ;;
    esac
    say "Downloading $file ($meaning_repo at ${meaning_rev%"${meaning_rev#????????}"})..."
    curl -fsSL --proto '=https' -o "$tmp/$file" \
      "https://huggingface.co/$meaning_repo/resolve/$meaning_rev/$file" ||
      die "download failed: $file"
    actual=$(sha256sum "$tmp/$file" | cut -d' ' -f1)
    [ "$expected" = "$actual" ] || die "checksum mismatch for $file"
  done
  "$root/bin/omacortex" meaning install "$tmp"
}

for arg in "$@"; do
  case "$arg" in
    --uninstall) uninstall; exit 0 ;;
    --build) mode=build ;;
    --download) mode=download ;;
    --systemd) systemd=yes ;;
    --meaning) install_meaning; exit 0 ;;
    -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
    *) die "unknown option: $arg" ;;
  esac
done

tool_advice() {
  cat <<EOF
Install Rust 1.89 or newer (https://rustup.rs), a C compiler, make and perl. Examples:
  sudo pacman -S rust base-devel perl
  sudo apt install rustc cargo build-essential perl
  sudo dnf install rust cargo gcc make perl
Or skip the build and use the release binary: ./install.sh --download
EOF
}

require_build_tools() {
  if ! command -v rustc >/dev/null 2>&1; then
    printf 'install.sh: rustc was not found. Building needs Rust 1.89 or newer.\n' >&2
    tool_advice >&2
    exit 1
  fi
  ver=$(rustc --version | sed -n 's/^rustc \([0-9][0-9]*\)\.\([0-9][0-9]*\).*/\1 \2/p' | head -n 1)
  if [ -z "$ver" ]; then
    printf 'install.sh: could not read the rustc version. Building needs Rust 1.89 or newer.\n' >&2
    tool_advice >&2
    exit 1
  fi
  major=${ver%% *}
  minor=${ver#* }
  too_old=0
  if [ "$major" -lt 1 ]; then
    too_old=1
  elif [ "$major" -eq 1 ] && [ "$minor" -lt 89 ]; then
    too_old=1
  fi
  if [ "$too_old" -eq 1 ]; then
    printf 'install.sh: rustc %s.%s is too old. Building needs Rust 1.89 or newer.\n' "$major" "$minor" >&2
    tool_advice >&2
    exit 1
  fi
  compiler=${CC:-}
  if [ -n "$compiler" ]; then
    if ! command -v "$compiler" >/dev/null 2>&1; then
      printf 'install.sh: CC=%s was not found.\n' "$compiler" >&2
      tool_advice >&2
      exit 1
    fi
  elif ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 && ! command -v clang >/dev/null 2>&1; then
    printf 'install.sh: no C compiler found (cc, gcc, or clang).\n' >&2
    printf 'install.sh: the build compiles the bundled SQLite sources.\n' >&2
    tool_advice >&2
    exit 1
  fi
  for tool in make perl; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      printf 'install.sh: %s was not found. The build compiles the bundled OpenSSL sources with it.\n' "$tool" >&2
      tool_advice >&2
      exit 1
    fi
  done
}

# Cargo writes thousands of files while it builds. The Omarchy shell watches
# every plugin folder and reloads the plugin on each write, so a build inside
# the plugin folder floods the shell with reloads and can stall the desktop.
# Build in the cache instead and copy only the finished binary into libexec/.
build_target_dir() {
  if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    printf '%s\n' "$CARGO_TARGET_DIR"
  else
    printf '%s\n' "${XDG_CACHE_HOME:-$HOME/.cache}/omacortex/target"
  fi
}

build() {
  require_build_tools
  target_dir=$(build_target_dir)
  case "$target_dir" in
    /*) ;;
    *) target_dir="$root/$target_dir" ;;
  esac
  case "$target_dir/" in
    "$root"/*) say "warning: CARGO_TARGET_DIR is inside $root; the shell reloads the plugin on every file the build writes" >&2 ;;
  esac
  mkdir -p "$target_dir"
  say "Building omacortex with cargo in $target_dir (a minute or two the first time)..."
  (cd "$root" && CARGO_TARGET_DIR="$target_dir" cargo build --release --locked)
  mkdir -p "$root/libexec"
  # Rename into place so a running recorder keeps its old file and the shell
  # sees one change, not a partly written binary.
  install -m755 "$target_dir/release/omacortex" "$root/libexec/.omacortex.new"
  mv -f "$root/libexec/.omacortex.new" "$root/libexec/omacortex"
  # The launcher prefers target/release over libexec/. A binary left there by
  # an older install.sh would shadow this build, so retire it.
  if [ -e "$root/target/release/omacortex" ]; then
    rm -f "$root/target/release/omacortex"
    say "Removed the old in-tree build binary; delete $root/target to reclaim its space"
  fi
  say "Installed $root/libexec/omacortex"
}

# Print a release version without its leading v, or fail. Only
# MAJOR.MINOR.PATCH with an optional -PRERELEASE (dot-separated
# [0-9A-Za-z-] identifiers) and an optional leading v is accepted, so a
# version can never carry a path, a URL or shell syntax into a download.
release_version() {
  v=$1
  [ "${#v}" -le 64 ] || return 1
  case "$v" in
    '' | *[!0-9A-Za-z.-]*) return 1 ;;
  esac
  # The case above already refused newlines, so grep sees one line.
  printf '%s\n' "$v" |
    LC_ALL=C grep -Eq '^v?[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$' ||
    return 1
  printf '%s\n' "${v#v}"
}

# Print the URL the release assets are fetched from, or fail.
# OMACORTEX_RELEASE_BASE exists for the install test fixture only: it must be
# https on a loopback host, with plain path segments and no . or .. segment.
release_base() {
  if [ -z "${OMACORTEX_RELEASE_BASE+set}" ]; then
    printf 'https://github.com/%s/releases/download/v%s\n' "$repo" "$version"
    return 0
  fi
  b=$OMACORTEX_RELEASE_BASE
  [ "${#b}" -le 256 ] || return 1
  case "$b" in
    *[!0-9A-Za-z./:_~-]*) return 1 ;;
    https://*) ;;
    *) return 1 ;;
  esac
  rest=${b#https://}
  case "$rest/" in
    */./* | */../*) return 1 ;;
  esac
  printf '%s\n' "$rest" |
    LC_ALL=C grep -Eq '^(127\.0\.0\.1|localhost)(:[0-9]{1,5})?(/[0-9A-Za-z._~-]+)*$' ||
    return 1
  printf '%s\n' "$b"
}

download() {
  if [ -n "${OMACORTEX_INSTALL_VERSION+set}" ]; then
    version=$(release_version "$OMACORTEX_INSTALL_VERSION") ||
      die "OMACORTEX_INSTALL_VERSION must be a release version such as 1.2.3 or v1.2.3"
  else
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
    version=$(release_version "$version") ||
      die "could not read a release version from Cargo.toml"
  fi
  case "$(uname -m)" in
    x86_64|amd64) arch=x86_64 ;;
    aarch64|arm64) arch=aarch64 ;;
    *) die "no prebuilt binary for $(uname -m); install Rust 1.89 or newer and run ./install.sh --build" ;;
  esac
  name="omacortex-$version-$arch-linux"
  base=$(release_base) ||
    die "OMACORTEX_RELEASE_BASE must be an https URL on 127.0.0.1 or localhost"
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  say "Downloading $name.tar.gz from the v$version release..."
  curl -fsSL --proto '=https' -o "$tmp/$name.tar.gz" "$base/$name.tar.gz" || die "download failed ($base)"
  curl -fsSL --proto '=https' -o "$tmp/checksums.txt" "$base/checksums.txt" || die "checksums download failed"
  # Exactly one line must name this archive, and its sum must be 64 hex
  # digits. A missing, duplicated or malformed entry stops the install.
  expected=$(awk -v n="$name.tar.gz" '$2 == n || $2 == "./" n { print $1 }' "$tmp/checksums.txt")
  case "$expected" in
    '' | *[!0-9a-f]*) die "no single sha256 checksum for $name.tar.gz" ;;
  esac
  [ "${#expected}" -eq 64 ] || die "no single sha256 checksum for $name.tar.gz"
  actual=$(sha256sum "$tmp/$name.tar.gz" | cut -d' ' -f1)
  [ "$expected" = "$actual" ] || die "checksum mismatch for $name.tar.gz"
  tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
  mkdir -p "$root/libexec"
  install -m755 "$tmp/$name/bin/omacortex" "$root/libexec/omacortex"
  say "Installed $root/libexec/omacortex (sha256 verified)"
}

case "$mode" in
  build)
    if ! command -v cargo >/dev/null 2>&1; then
      printf 'install.sh: cargo was not found.\n' >&2
      tool_advice >&2
      exit 1
    fi
    build
    ;;
  download) download ;;
  auto) if command -v cargo >/dev/null 2>&1; then build; else download; fi ;;
esac

mkdir -p "$bin_dir"
ln -sfn "$root/bin/omacortex" "$bin_dir/omacortex"
say "linked $bin_dir/omacortex"

if [ "$systemd" = yes ]; then
  mkdir -p "$unit_dir"
  sed "s|@OMACORTEX@|$root/bin/omacortex|" "$root/systemd/omacortex.service" > "$unit"
  systemctl --user daemon-reload
  systemctl --user enable --now omacortex.service
  say "installed and started $unit"
fi

# If the shell plugin is loaded, let it start the freshly installed recorder.
if command -v omarchy-shell >/dev/null 2>&1; then
  omarchy-shell shell reloadPlugins >/dev/null 2>&1 || true
fi

"$root/bin/omacortex" --version
cat <<EOF

Next:
  omacortex enable          start recording (nothing is recorded until you do)
  omacortex browser install remember the pages you read and watch (optional)
  omacortex doctor          check sensors and your local model
  omacortex now             what you are doing right now

Connect an agent over MCP (stdio):
  claude mcp add omacortex -- $bin_dir/omacortex mcp
  codex mcp add omacortex -- $bin_dir/omacortex mcp
EOF
