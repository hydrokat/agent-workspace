#!/usr/bin/env bash
# tandem bootstrap: check dependencies, offer installs/updates, enforce minimum versions, launch tandem.
#
# Exit codes: 0 ok, 2 declined install, 3 declined/failed required update, 4 install/update/config failure,
#             5 unsupported platform, 6 prompt needed but stdin is not a terminal.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TANDEM_DIR="$ROOT_DIR/.agent-workspace/tandem"
[ -d "$TANDEM_DIR" ] || TANDEM_DIR="$ROOT_DIR/tandem"
MIN_FILE="$TANDEM_DIR/min-versions.env"
TOOLS="git tmux bun claude agy"
AI_TOOLS="claude agy"
OPTIONAL_AI_TOOLS="opencode"
CLAUDE_INSTALL_URL="https://claude.ai/install.sh"
BUN_INSTALL_URL="https://bun.com/install"
AGY_INSTALL_URL="https://antigravity.google/cli/install.sh"
RUSTUP_INSTALL_URL="https://sh.rustup.rs"

export HOMEBREW_NO_AUTO_UPDATE=1
export HOMEBREW_NO_ENV_HINTS=1
TANDEM_STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/tandem"
BUILD_SLUG="$(printf '%s' "$TANDEM_DIR" | tr -c 'A-Za-z0-9' '-')"
BUILD_SLUG="${BUILD_SLUG#-}"

add_cargo_bin_to_path() {
  case ":$PATH:" in *":$HOME/.cargo/bin:"*) return 0 ;; esac
  [ ! -d "$HOME/.cargo/bin" ] || PATH="$HOME/.cargo/bin:$PATH"
}
add_cargo_bin_to_path

add_bun_bin_to_path() {
  case ":$PATH:" in *":$HOME/.bun/bin:"*) return 0 ;; esac
  [ ! -d "$HOME/.bun/bin" ] || PATH="$HOME/.bun/bin:$PATH"
}
add_bun_bin_to_path

FETCH_RUNTIME=0
RUNTIME=""
RUNTIME_REASON=""
SOURCES_CHANGED=0
EXP_VER=""
SLUG=""
MODE=""
FRESH=0
FACTORY=0
FOUNDRY=0
TANDEM=0
WEB_MODE=0
WEB_BIND=""
WEB_PORT=""
ANSWERS=""
ANSWERS_SET=0
CHECK_ONLY=0
NO_UPDATE=0
ORIG_ARGS=()
PASSTHRU=()
MIN_DATA=""
PM=""
CAP_OUT=""
CMD=()

usage() {
  cat <<'USAGE'
Usage: ./run.sh [options] [-- tandem-args...]

Checks git, tmux, bun, claude, and agy (plus cargo with TANDEM_RUNTIME=source),
asks before installing or updating anything, then launches tandem from the current directory.
tandem is downloaded from the release for this version, checked against SHA256SUMS,
and downloaded again when the cached copy is outdated or broken. Bun is needed only
by Foundry agents: without it tandem still starts.
opencode is optional: it is checked only when already installed, and run.sh never installs it.

Options:
  --check          Report status only; change nothing, launch nothing.
  --web            Launch remote web interface (tandem-web) alongside tandem.
  --bind <ip>      IP address to bind tandem-web to (default: auto-detected VPN or 127.0.0.1).
  --port <port>    Port for tandem-web (default: 3940).
  --yes            Answer yes to every prompt.
  --no             Answer no to every prompt.
  --fresh          Clear coordination directory and start tandem fresh.
  --tandem         Start tandem mode (the default): your AI CLIs side by side.
  --factory        Start tandem in Factory Mode (deprecated: the Foundry replaces it, ./run.sh foundry).
  --foundry        Open tandem with the Foundry dashboard in the main window.
  --answers y,n,.. Answer prompts in order from a list (automation); missing answers mean no.
  --fetch-only     Download, verify and set up the release binary, then exit.
  --no-update      Skip the launch-time workspace self-update check.
  -h, --help       Show this help.

Environment:
  TANDEM_RUNTIME         auto (default), binary, or source (build with cargo).
                         Only source builds on this machine; auto and binary never do.
  TANDEM_AUTO_UPDATE=0   Disable launch-time auto-update permanently.
  TANDEM_UPDATE_SPEC     npm package spec to update from (default: hydrokat/agent-workspace).

Any other arguments are passed to tandem.
USAGE
}

die() {
  local code="$1"
  shift
  printf '%s\n' "$*" >&2
  exit "$code"
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --check) CHECK_ONLY=1 ;;
      --web) WEB_MODE=1 ;;
      --bind)
        [ "$#" -ge 2 ] || die 4 "--bind needs a value"
        WEB_BIND="$2"
        shift
        ;;
      --port)
        [ "$#" -ge 2 ] || die 4 "--port needs a value"
        WEB_PORT="$2"
        shift
        ;;
      --yes) MODE="yes" ;;
      --no) MODE="no" ;;
      --fresh) FRESH=1 ;;
      --tandem) TANDEM=1 ;;
      --factory) FACTORY=1 ;;
      --foundry) FOUNDRY=1 ;;
      --no-update) NO_UPDATE=1 ;;
      --fetch-runtime | --fetch-only) FETCH_RUNTIME=1 ;;
      --answers)
        [ "$#" -ge 2 ] || die 4 "--answers needs a value"
        ANSWERS="$2"
        ANSWERS_SET=1
        shift
        ;;
      -h | --help) usage; exit 0 ;;
      --) shift; PASSTHRU+=("$@"); break ;;
      *) PASSTHRU+=("$1") ;;
    esac
    shift
  done
}

load_min_versions() {
  [ -f "$MIN_FILE" ] || die 4 "Missing min-versions.env (run \`npx hydrokat/agent-workspace update\`)"
  local re='^[A-Z_]+=[0-9A-Za-z.-]+$' line n=0
  while IFS= read -r line || [ -n "$line" ]; do
    n=$((n + 1))
    case "$line" in '' | '#'*) continue ;; esac
    [[ $line =~ $re ]] || die 4 "tandem/min-versions.env:$n: invalid line (refusing to continue)"
    MIN_DATA="$MIN_DATA$line"$'\n'
  done <"$MIN_FILE"
}

min_for() {
  local key
  key="TANDEM_MIN_$(printf '%s' "$1" | tr '[:lower:]' '[:upper:]')"
  printf '%s' "$MIN_DATA" | grep -m1 "^$key=" | cut -d= -f2 || true
}

detect_platform() {
  case "$(uname -s)" in
    Darwin)
      PM="brew"
      command -v brew >/dev/null 2>&1 || die 5 "Homebrew is required on macOS. Install it from https://brew.sh, then re-run ./run.sh."
      ;;
    Linux)
      if command -v apt-get >/dev/null 2>&1; then
        PM="apt"
      elif command -v dnf >/dev/null 2>&1; then
        PM="dnf"
      else
        die 5 "Unsupported Linux package manager. Install git, tmux, claude, and agy manually, then re-run."
      fi
      ;;
    MINGW* | MSYS* | CYGWIN*)
      if command -v pacman >/dev/null 2>&1; then
        PM="pacman"
      else
        die 5 "Install MSYS2 and run from its shell, or use WSL."
      fi
      ;;
    *)
      die 5 "Unsupported platform: $(uname -s). Install git, tmux, claude, and agy manually, then re-run."
      ;;
  esac
}

is_ai_tool() {
  case " $AI_TOOLS " in *" $1 "*) return 0 ;; esac
  return 1
}

is_optional_tool() {
  case " $OPTIONAL_AI_TOOLS " in *" $1 "*) return 0 ;; esac
  return 1
}

include_optional_tools() {
  local tool
  for tool in $OPTIONAL_AI_TOOLS; do
    command -v "$tool" >/dev/null 2>&1 || continue
    TOOLS="$TOOLS $tool"
    AI_TOOLS="$AI_TOOLS $tool"
  done
}

drop_optional_tool() {
  TOOLS=" $TOOLS "
  TOOLS="${TOOLS// $1 / }"
  AI_TOOLS=" $AI_TOOLS "
  AI_TOOLS="${AI_TOOLS// $1 / }"
}

opencode_channel() {
  local bin target
  bin="$(command -v opencode 2>/dev/null)" || return 0
  target="$(readlink "$bin" 2>/dev/null || true)"
  case "$bin $target" in
    *"/node_modules/@opencode/cli"*) printf 'npm' ;;
    *"/Cellar/opencode-v2/"*) printf 'brew' ;;
  esac
}

# Runs a command with a time limit; output lands in CAP_OUT. Returns the command's status.
capture() {
  local secs="$1" tmp pid watcher rc=0
  shift
  tmp="$(mktemp)"
  "$@" >"$tmp" 2>&1 </dev/null &
  pid=$!
  (sleep "$secs"; kill "$pid" 2>/dev/null) >/dev/null 2>&1 &
  watcher=$!
  wait "$pid" 2>/dev/null || rc=$?
  kill "$watcher" 2>/dev/null || true
  wait "$watcher" 2>/dev/null || true
  CAP_OUT="$(cat "$tmp")"
  rm -f "$tmp"
  return "$rc"
}

extract_version() {
  printf '%s\n' "$1" | grep -oE '[0-9]+(\.[0-9]+)*[a-z]?' | head -n 1 || true
}

# True when $1 >= $2. Compares numerically per component; a letter suffix sorts after none (3.3a > 3.3).
version_ge() {
  local a="$1" b="$2" sa="" sb="" i x y max
  case "$a" in *[a-z]) sa="${a: -1}"; a="${a%?}" ;; esac
  case "$b" in *[a-z]) sb="${b: -1}"; b="${b%?}" ;; esac
  local pa pb
  IFS=. read -r -a pa <<<"$a"
  IFS=. read -r -a pb <<<"$b"
  max=${#pa[@]}
  [ "${#pb[@]}" -gt "$max" ] && max=${#pb[@]}
  for ((i = 0; i < max; i++)); do
    x=$((10#${pa[i]:-0}))
    y=$((10#${pb[i]:-0}))
    [ "$x" -gt "$y" ] && return 0
    [ "$x" -lt "$y" ] && return 1
  done
  [[ "$sa" > "$sb" || "$sa" == "$sb" ]]
}

set_var() {
  printf -v "$1" '%s' "$2"
}

get_var() {
  printf '%s' "${!1:-}"
}

detect_tool() {
  local tool="$1" flag="--version"
  [ "$tool" = "tmux" ] && flag="-V"
  add_cargo_bin_to_path
  add_bun_bin_to_path
  hash -r
  if ! command -v "$tool" >/dev/null 2>&1; then
    set_var "INST_$tool" 0
    set_var "VER_$tool" ""
    return
  fi
  set_var "INST_$tool" 1
  local banner=""
  capture 10 "$tool" "$flag" || true
  banner="$CAP_OUT"
  set_var "VER_$tool" "$(extract_version "$banner")"
}

below_min() {
  local tool="$1" ver min
  ver="$(get_var "VER_$tool")"
  min="$(min_for "$tool")"
  [ -n "$ver" ] && [ -n "$min" ] && ! version_ge "$ver" "$min"
}

# Sets LATEST_<tool> to current | available | unknown.
check_latest() {
  local tool="$1" rc=0 state="unknown"
  case "$tool" in
    claude | agy | opencode | bun) state="unknown" ;;
    cargo) state="unknown" ;;
    *)
      case "$PM" in
        brew)
          capture 15 brew outdated --quiet "$tool" || rc=$?
          if [ "$rc" -eq 0 ]; then
            if printf '%s\n' "$CAP_OUT" | grep -qx "$tool"; then state="available"; else state="current"; fi
          fi
          ;;
        apt)
          capture 15 apt-get -s install --only-upgrade "$tool" || rc=$?
          if [ "$rc" -eq 0 ]; then
            if printf '%s\n' "$CAP_OUT" | grep -q "^Inst $tool "; then state="available"; else state="current"; fi
          fi
          ;;
        dnf)
          capture 30 dnf check-update -q "$tool" || rc=$?
          case "$rc" in 100) state="available" ;; 0) state="current" ;; esac
          ;;
        pacman)
          capture 15 pacman -Qu "$tool" || rc=$?
          if [ "$rc" -eq 0 ] && [ -n "$CAP_OUT" ]; then
            if printf '%s\n' "$CAP_OUT" | grep -q "^$tool "; then state="available"; else state="current"; fi
          fi
          ;;
      esac
      ;;
  esac
  set_var "LATEST_$tool" "$state"
}

run_installer() {
  curl -fsSL "$1" | bash
}

run_rustup_installer() {
  curl --proto '=https' --tlsv1.2 -sSf "$RUSTUP_INSTALL_URL" | sh -s -- -y --profile minimal
}

run_bun_installer() {
  curl -fsSL "$BUN_INSTALL_URL" | bash -s "$1"
}

# Fills CMD with the install command for $1.
install_cmd() {
  case "$1" in
    claude) CMD=(run_installer "$CLAUDE_INSTALL_URL") ;;
    agy) CMD=(run_installer "$AGY_INSTALL_URL") ;;
    cargo) CMD=(run_rustup_installer) ;;
    bun) CMD=(run_bun_installer "bun-v$(min_for bun)") ;;
    *)
      case "$PM" in
        brew) CMD=(brew install "$1") ;;
        apt) CMD=(sudo apt-get install -y "$1") ;;
        dnf) CMD=(sudo dnf install -y "$1") ;;
        pacman) CMD=(pacman -S --noconfirm "$1") ;;
      esac
      ;;
  esac
}

update_cmd() {
  case "$1" in
    claude) CMD=(claude update) ;;
    agy) CMD=(agy update) ;;
    opencode)
      CMD=()
      case "$(opencode_channel)" in
        npm) CMD=(npm install -g @opencode/cli@latest) ;;
        brew) CMD=(brew upgrade anomalyco/tap/opencode-v2) ;;
      esac
      ;;
    cargo) CMD=(rustup update) ;;
    bun) install_cmd bun ;;
    *)
      case "$PM" in
        brew) CMD=(brew upgrade "$1") ;;
        apt) CMD=(sudo apt-get install -y --only-upgrade "$1") ;;
        dnf) CMD=(sudo dnf upgrade -y "$1") ;;
        pacman) CMD=(pacman -Syu --noconfirm "$1") ;;
      esac
      ;;
  esac
}

describe_cmd() {
  if [ "${CMD[0]}" = "run_installer" ]; then
    printf 'curl -fsSL %s | bash' "${CMD[1]}"
  elif [ "${CMD[0]}" = "run_rustup_installer" ]; then
    printf "curl --proto '=https' --tlsv1.2 -sSf %s | sh -s -- -y --profile minimal" "$RUSTUP_INSTALL_URL"
  elif [ "${CMD[0]}" = "run_bun_installer" ]; then
    printf 'curl -fsSL %s | bash -s %s' "$BUN_INSTALL_URL" "${CMD[1]}"
  else
    printf '%q ' "${CMD[@]}" | sed 's/ $//'
  fi
}

execute_cmd() {
  "${CMD[@]}"
}

ask() {
  local reply=""
  printf '%s [y/N] ' "$1"
  if [ "$MODE" = "yes" ]; then
    reply="y"
  elif [ "$MODE" = "no" ]; then
    reply="n"
  elif [ "$ANSWERS_SET" -eq 1 ]; then
    reply="${ANSWERS%%,*}"
    case "$ANSWERS" in *,*) ANSWERS="${ANSWERS#*,}" ;; *) ANSWERS="" ;; esac
  elif [ -t 0 ]; then
    read -r reply || reply=""
  else
    printf '\n'
    die 6 "Input is not a terminal, so I cannot ask. Re-run with --yes, --no, or --check."
  fi
  [ "$MODE" != "" ] || [ "$ANSWERS_SET" -eq 1 ] && printf '%s\n' "$reply"
  case "$(printf '%s' "$reply" | tr '[:upper:]' '[:lower:]')" in y | yes) return 0 ;; esac
  return 1
}

other_ai_installed() {
  local other
  for other in $AI_TOOLS; do
    [ "$other" != "$1" ] && [ "$(get_var "INST_$other")" -eq 1 ] && return 0
  done
  return 1
}

cargo_manifest_version() {
  sed -n '/^\[package\]/,/^\[/{s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p;}' "$1" | head -n 1
}

expected_version() {
  local cargo_toml="$TANDEM_DIR/Cargo.toml" ver=""
  if [ -f "$cargo_toml" ]; then
    ver="$(cargo_manifest_version "$cargo_toml")"
    if [ -n "$ver" ]; then
      printf '%s\n' "$ver"
      return 0
    fi
  fi
  local manifest="$ROOT_DIR/package.json"
  if [ -f "$manifest" ]; then
    read_manifest_version "$manifest"
    return 0
  fi
  return 1
}

platform_slug() {
  local os arch
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m | tr '[:upper:]' '[:lower:]')"
  case "$os" in
    darwin) os="darwin" ;;
    linux) os="linux" ;;
    mingw* | msys* | cygwin*) os="windows" ;;
    *) return 1 ;;
  esac
  case "$arch" in
    x86_64 | amd64) arch="x86_64" ;;
    arm64 | aarch64) arch="arm64" ;;
    *) return 1 ;;
  esac
  printf '%s-%s' "$os" "$arch"
}

binary_exe_name() {
  local slug="$1"
  case "$slug" in
    windows-*) printf 'tandem.exe' ;;
    *) printf 'tandem' ;;
  esac
}

binary_dir() {
  local ver="$1" slug="$2"
  printf '%s/bin/%s-%s' "$TANDEM_STATE_DIR" "$ver" "$slug"
}

binary_healthy() {
  local bin="$1" expected="$2"
  [ -x "$bin" ] || return 1
  capture 10 "$bin" --version || return 1
  [ "$CAP_OUT" = "tandem $expected" ]
}

verify_archive_checksum() {
  local file="$1" expected_hash="$2"
  local actual_hash=""
  if command -v shasum >/dev/null 2>&1; then
    actual_hash="$(shasum -a 256 "$file" 2>/dev/null | cut -d' ' -f1)"
  elif command -v sha256sum >/dev/null 2>&1; then
    actual_hash="$(sha256sum "$file" 2>/dev/null | cut -d' ' -f1)"
  else
    return 2
  fi
  [ -n "$actual_hash" ] && [ "$actual_hash" = "$expected_hash" ]
}

fetch_binary() {
  local ver="$1" slug="$2"
  local base="${TANDEM_RELEASE_BASE:-https://github.com/hydrokat/agent-workspace/releases/download}/v${ver}"
  local archive_ext="tar.gz"
  case "$slug" in
    windows-*) archive_ext="zip" ;;
  esac
  local asset_name="tandem-${ver}-${slug}.${archive_ext}"
  local staging
  staging="$(mktemp -d)"

  if ! capture 30 curl -fsSL "${base}/SHA256SUMS" -o "$staging/SHA256SUMS"; then
    rm -rf "$staging"
    RUNTIME_REASON="download failed: ${base}/SHA256SUMS"
    return 1
  fi

  local expected_hash
  expected_hash="$(grep -E "[[:space:]]+${asset_name}$" "$staging/SHA256SUMS" | head -n1 | sed 's/[[:space:]].*//')"
  if [ -z "$expected_hash" ]; then
    rm -rf "$staging"
    RUNTIME_REASON="asset missing from SHA256SUMS"
    return 1
  fi

  if ! capture 60 curl -fsSL "${base}/${asset_name}" -o "$staging/${asset_name}"; then
    rm -rf "$staging"
    RUNTIME_REASON="download failed: ${base}/${asset_name}"
    return 1
  fi

  local check_rc=0
  verify_archive_checksum "$staging/${asset_name}" "$expected_hash" || check_rc=$?
  if [ "$check_rc" -eq 2 ]; then
    rm -rf "$staging"
    RUNTIME_REASON="no sha256 utility found"
    return 1
  elif [ "$check_rc" -ne 0 ]; then
    rm -rf "$staging"
    RUNTIME_REASON="checksum mismatch"
    return 1
  fi

  if [ "$archive_ext" = "zip" ]; then
    if ! command -v unzip >/dev/null 2>&1; then
      rm -rf "$staging"
      RUNTIME_REASON="unzip utility missing"
      return 1
    fi
    if ! unzip -q "$staging/${asset_name}" -d "$staging"; then
      rm -rf "$staging"
      RUNTIME_REASON="archive extraction failed"
      return 1
    fi
  else
    if ! tar -xzf "$staging/${asset_name}" -C "$staging"; then
      rm -rf "$staging"
      RUNTIME_REASON="archive extraction failed"
      return 1
    fi
  fi

  rm -f "$staging/${asset_name}" "$staging/SHA256SUMS"
  : > "$staging/.managed"

  local target_dir
  target_dir="$(binary_dir "$ver" "$slug")"
  mkdir -p "$TANDEM_STATE_DIR/bin"
  rm -rf "$target_dir"
  mv "$staging" "$target_dir"
  return 0
}

# A downloaded binary must be the expected version and hold what it needs.
release_healthy() {
  binary_healthy "$1" "$2" && capture 10 "$1" self-check --offline
}

release_binary() {
  printf '%s/tandem/%s' "$(binary_dir "$1" "$SLUG")" "$(binary_exe_name "$SLUG")"
}

# Replaces the cached copy of version $1 with a fresh download, retried once.
download_binary() {
  local ver="$1" attempt
  for attempt in 1 2; do
    rm -rf "$(binary_dir "$ver" "$SLUG")"
    if fetch_binary "$ver" "$SLUG"; then
      release_healthy "$(release_binary "$ver")" "$ver" && return 0
      rm -rf "$(binary_dir "$ver" "$SLUG")"
      RUNTIME_REASON="smoke test failed"
    fi
    case "$RUNTIME_REASON" in "asset missing"*) break ;; esac
  done
  return 1
}

# Only for a release with no asset for this platform, and only after a typed yes.
offer_latest_release() {
  case "$RUNTIME_REASON" in "asset missing"*) ;; *) return 1 ;; esac
  printf 'To move this workspace to the latest version: npx hydrokat/agent-workspace update\n' >&2
  [ -t 0 ] && [ -z "$MODE" ] && [ "$ANSWERS_SET" -eq 0 ] && may_install || return 1

  local releases="${TANDEM_RELEASE_BASE:-https://github.com/hydrokat/agent-workspace/releases/download}"
  releases="${releases%/download}"
  capture 30 curl -fsSL -o /dev/null -w '%{url_effective}' "$releases/latest" || return 1
  local tag="${CAP_OUT##*/}"
  [[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || return 1
  local latest="${tag#v}"
  [ "$latest" != "$EXP_VER" ] || return 1
  ask "tandem $EXP_VER has no build for $SLUG. Use the latest release, $latest?" || return 1
  download_binary "$latest" || return 1
  EXP_VER="$latest"
}

prune_binaries() {
  local dir="$TANDEM_STATE_DIR/bin"
  [ -d "$dir" ] || return 0
  local current_target=""
  if [ -L "$dir/current" ]; then
    current_target="$(readlink "$dir/current" 2>/dev/null || true)"
    current_target="${current_target##*/}"
  fi

  local managed_dirs=()
  local d
  for d in "$dir"/*; do
    [ -d "$d" ] || continue
    [ -L "$d" ] && continue
    [ -f "$d/.managed" ] || continue
    managed_dirs+=("$(basename "$d")")
  done

  [ "${#managed_dirs[@]}" -le 2 ] && return 0

  local sorted=()
  while IFS= read -r line; do
    [ -n "$line" ] && sorted+=("$line")
  done < <(printf '%s\n' "${managed_dirs[@]}" | sort -V)

  local total="${#sorted[@]}"
  local to_remove=$((total - 2))
  local i=0
  for ((i = 0; i < to_remove; i++)); do
    local cand="${sorted[i]}"
    if [ "$cand" != "$current_target" ]; then
      rm -rf "$dir/$cand"
    fi
  done
}

source_build_dir() {
  printf '%s/build-%s' "$TANDEM_STATE_DIR" "$BUILD_SLUG"
}

hash_files() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$@"
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$@"
  else
    return 1
  fi
}

hash_stdin() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 | cut -d' ' -f1
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum | cut -d' ' -f1
  else
    return 1
  fi
}

list_source_tree() {
  local entry
  for entry in "$1"/*; do
    if [ -d "$entry" ] && [ ! -L "$entry" ]; then
      list_source_tree "$entry"
    elif [ -f "$entry" ]; then
      printf '%s\n' "$entry"
    fi
  done
}

source_fingerprint() {
  [ -d "$TANDEM_DIR/src" ] || return 0
  (
    cd "$TANDEM_DIR" 2>/dev/null || exit 0
    export LC_ALL=C
    files=()
    for f in Cargo.toml Cargo.lock rust-toolchain.toml build.rs; do
      [ -f "$f" ] && files+=("$f")
    done
    while IFS= read -r f; do
      files+=("$f")
    done < <(list_source_tree src)
    sums="$(hash_files "${files[@]}")" || exit 0
    printf '%s\n' "$sums" | hash_stdin
  ) 2>/dev/null
}

read_fingerprint() {
  local value=""
  [ -f "$1" ] && value="$(head -n 1 "$1" 2>/dev/null)"
  if [[ $value =~ ^[0-9a-f]{64}$ ]]; then
    printf '%s' "$value"
  fi
  return 0
}

write_fingerprint() {
  local file="$1" value="$2" tmp
  [ -n "$value" ] || return 0
  tmp="$(mktemp "$file.XXXXXX" 2>/dev/null)" || return 0
  if (umask 077; printf '%s\n' "$value" > "$tmp") && chmod 600 "$tmp" && mv "$tmp" "$file"; then
    return 0
  fi
  rm -f "$tmp"
  return 0
}

binary_sources_changed() {
  local file="$1/.source-fingerprint" fp stored
  fp="$(source_fingerprint)"
  [ -n "$fp" ] || return 1
  if [ ! -e "$file" ]; then
    [ "$CHECK_ONLY" -eq 1 ] || write_fingerprint "$file" "$fp"
    return 1
  fi
  stored="$(read_fingerprint "$file")"
  [ "$stored" != "$fp" ]
}

use_source_runtime() {
  RUNTIME="source"
  TOOLS="git tmux bun cargo claude agy"
}

use_binary_runtime() {
  mkdir -p "$TANDEM_STATE_DIR/bin"
  (cd "$TANDEM_STATE_DIR/bin" && ln -sfn "$EXP_VER-$SLUG" current)
  RUNTIME="binary"
  RUNTIME_REASON=""
}

select_runtime() {
  local target_runtime="${TANDEM_RUNTIME:-auto}"
  case "$target_runtime" in
    auto | binary | source) ;;
    *) die 4 "Invalid TANDEM_RUNTIME: $target_runtime (must be auto, binary, or source)" ;;
  esac

  if [ "$target_runtime" = "source" ]; then
    EXP_VER="$(expected_version || true)"
    use_source_runtime
    return 0
  fi

  local from_source="To build tandem on this machine instead: TANDEM_RUNTIME=source ./run.sh"
  if ! EXP_VER="$(expected_version)" || [ -z "$EXP_VER" ]; then
    die 4 "Binary runtime unavailable: unknown version. $from_source"
  fi
  if ! SLUG="$(platform_slug)" || [ -z "$SLUG" ]; then
    die 4 "Binary runtime unavailable: no release binary for this platform. $from_source"
  fi

  local bdir bin
  bdir="$(binary_dir "$EXP_VER" "$SLUG")"
  bin="$(release_binary "$EXP_VER")"

  if release_healthy "$bin" "$EXP_VER"; then
    if [ "$target_runtime" = "auto" ] && binary_sources_changed "$bdir"; then
      SOURCES_CHANGED=1
    fi
    use_binary_runtime
    return 0
  fi

  if [ "$CHECK_ONLY" -eq 1 ]; then
    RUNTIME="binary"
    RUNTIME_REASON="binary not cached"
    return 0
  fi

  if download_binary "$EXP_VER" || offer_latest_release; then
    write_fingerprint "$(binary_dir "$EXP_VER" "$SLUG")/.source-fingerprint" "$(source_fingerprint)"
    use_binary_runtime
    prune_binaries
    return 0
  fi

  die 4 "Binary runtime unavailable: $RUNTIME_REASON. $from_source"
}

display_ver() {
  local v
  v="$(get_var "VER_$1")"
  if [ -n "$v" ]; then printf '%s' "$v"; else printf 'unknown version'; fi
}

report() {
  local tool min
  printf 'tandem bootstrap · %s (%s)\n' "$(uname -s)" "$PM"
  for tool in $TOOLS; do
    min="$(min_for "$tool")"
    if [ "$(get_var "INST_$tool")" -eq 0 ]; then
      if is_ai_tool "$tool"; then
        if other_ai_installed "$tool"; then
          printf '  ✖ %-7s not installed (optional while another AI CLI is installed)\n' "$tool"
        else
          printf '  ✖ %-7s not installed (at least one AI CLI is required)\n' "$tool"
        fi
      elif [ "$tool" = "bun" ]; then
        printf '  ✖ %-7s not installed (needed by Foundry agents)\n' "$tool"
      else
        printf '  ✖ %-7s not installed (required)\n' "$tool"
      fi
    elif below_min "$tool"; then
      printf '  ⚠ %-7s %s below minimum %s — may crash\n' "$tool" "$(display_ver "$tool")" "$min"
    else
      case "$(get_var "LATEST_$tool")" in
        available) printf '  ↑ %-7s %s update available\n' "$tool" "$(display_ver "$tool")" ;;
        unknown)
          if is_ai_tool "$tool" && ! is_optional_tool "$tool"; then
            printf '  ✔ %-7s %s (self-updating)\n' "$tool" "$(display_ver "$tool")"
          else
            printf '  ✔ %-7s %s (latest unknown)\n' "$tool" "$(display_ver "$tool")"
          fi
          ;;
        *) printf '  ✔ %-7s %s\n' "$tool" "$(display_ver "$tool")" ;;
      esac
    fi
  done
  if [ "$RUNTIME" != "binary" ]; then
    printf '  runtime: source\n'
  elif [ "$RUNTIME_REASON" = "binary not cached" ]; then
    printf '  runtime: binary %s (not cached; downloaded on next launch)\n' "$EXP_VER"
  else
    printf '  runtime: binary %s (%s)\n' "$EXP_VER" "$SLUG"
  fi
  if [ "$SOURCES_CHANGED" -eq 1 ]; then
    printf '  note: local tandem sources changed; this release binary does not include them (TANDEM_RUNTIME=source builds them)\n'
  fi
}

check_status_code() {
  local tool have_ai=0 code=0
  for tool in $TOOLS; do
    [ "$tool" != "bun" ] || continue
    if [ "$(get_var "INST_$tool")" -eq 0 ]; then
      is_ai_tool "$tool" || code=2
    else
      is_ai_tool "$tool" && ! { is_optional_tool "$tool" && below_min "$tool"; } && have_ai=1
      below_min "$tool" && ! is_optional_tool "$tool" && [ "$code" -eq 0 ] && code=3
    fi
  done
  [ "$have_ai" -eq 1 ] || code=2
  return "$code"
}

may_install() {
  [ -z "${TANDEM_ROLE:-}" ]
}

# Bun is needed by Foundry agents only, so nothing here stops the launch.
ensure_bun() {
  local min
  min="$(min_for bun)"
  if [ "$(get_var INST_bun)" -eq 1 ] && ! below_min bun; then return 0; fi
  install_cmd bun
  if may_install && { [ -n "$MODE" ] || [ "$ANSWERS_SET" -eq 1 ] || [ -t 0 ]; } \
    && ask "Install bun with \`$(describe_cmd)\`?"; then
    execute_cmd || printf '  installing bun failed\n'
    detect_tool bun
    if [ "$(get_var INST_bun)" -eq 1 ] && ! below_min bun; then return 0; fi
  fi
  printf '  Foundry agents need Bun %s or later; to install it: %s\n' "$min" "$(describe_cmd)"
}

# Installs what the release binary needs to run Foundry agents.
setup_agent() {
  local bin="$1"
  may_install && command -v bun >/dev/null 2>&1 || return 0
  "$bin" agent-setup >/dev/null \
    || printf 'The Foundry agent is not set up (see above); tandem starts without it.\n' >&2
}

install_tool() {
  local tool="$1"
  may_install || return 1
  install_cmd "$tool"
  if ask "Install $tool with \`$(describe_cmd)\`?"; then
    execute_cmd || die 4 "Installing $tool failed. See the output above."
    detect_tool "$tool"
    [ "$(get_var "INST_$tool")" -eq 1 ] || die 4 "$tool was installed but is not on PATH. Open a new terminal (or add ~/.local/bin to PATH) and re-run."
    return 0
  fi
  return 1
}

update_optional_tool() {
  local tool="$1" min
  min="$(min_for "$tool")"
  printf '%s %s is below the minimum (%s).\n' "$tool" "$(display_ver "$tool")" "$min"
  update_cmd "$tool"
  if [ "${#CMD[@]}" -eq 0 ]; then
    printf '  update it yourself: curl -fsSL https://opencode.ai/v2/install | bash\n'
  elif may_install && ask "Update $tool with \`$(describe_cmd)\`?"; then
    execute_cmd || printf '  updating %s failed\n' "$tool"
    detect_tool "$tool"
  fi
  if below_min "$tool"; then
    drop_optional_tool "$tool"
    printf '  %s skipped (below the minimum %s)\n' "$tool" "$min"
  fi
}

update_tool() {
  local tool="$1"
  may_install || return 1
  update_cmd "$tool"
  if ask "Update $tool with \`$(describe_cmd)\`?"; then
    execute_cmd || die 4 "Updating $tool failed. See the output above."
    detect_tool "$tool"
    return 0
  fi
  return 1
}

act() {
  local tool min
  for tool in $TOOLS; do
    min="$(min_for "$tool")"
    if [ "$tool" = "bun" ]; then ensure_bun; continue; fi
    if [ "$(get_var "INST_$tool")" -eq 0 ]; then
      if install_tool "$tool"; then continue; fi
      if is_ai_tool "$tool"; then
        printf '  %s skipped (not installed)\n' "$tool"
        continue
      fi
      die 2 "Cannot continue without $tool. Exiting."
    fi
    if is_optional_tool "$tool"; then
      if below_min "$tool"; then update_optional_tool "$tool"; fi
      continue
    fi
    if below_min "$tool"; then
      printf '%s %s is below the minimum (%s) and may crash.\n' "$tool" "$(display_ver "$tool")" "$min"
      update_tool "$tool" || die 3 "Cannot continue with $tool $(display_ver "$tool"). Exiting."
      below_min "$tool" && die 3 "$tool is still below the minimum ($min) after updating. Exiting."
    elif [ "$(get_var "LATEST_$tool")" = "available" ]; then
      update_tool "$tool" || printf '  continuing with %s %s\n' "$tool" "$(display_ver "$tool")"
    fi
  done
  local have_ai=0
  for tool in $AI_TOOLS; do
    [ "$(get_var "INST_$tool")" -eq 1 ] && have_ai=1
  done
  [ "$have_ai" -eq 1 ] || die 2 "No AI CLI (claude, agy, or opencode) is installed. Exiting."
}

read_manifest_version() {
  grep -m1 '"version"' "$1" | sed 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/'
}

valid_spec() {
  [[ "$1" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9._-]+(#[A-Za-z0-9._/-]+)?$ ]]
}

write_notice() {
  local from_v="$1" to_v="$2"
  local notice="$ROOT_DIR/.agent-workspace/update-notice.env"
  printf 'TANDEM_UPDATE_FROM=%s\nTANDEM_UPDATE_TO=%s\nTANDEM_UPDATE_AT=%s\n' \
    "$from_v" "$to_v" "$(date +%s)" > "$notice.tmp"
  mv "$notice.tmp" "$notice"
}

print_whats_new() {
  local from_v="$1" to_v="$2"
  local changelog="$ROOT_DIR/.agent-workspace/tandem/CHANGELOG.md"
  [ -f "$changelog" ] || return 0

  local bullets="" count=0 collecting=0 line ver bullet
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
      '## ['*)
        ver="$(printf '%s\n' "$line" | grep -oE '[0-9]+(\.[0-9]+)*[a-z]?' | head -n1)"
        if [ -n "$ver" ] && ! version_ge "$from_v" "$ver" && version_ge "$to_v" "$ver"; then
          collecting=1
        else
          collecting=0
        fi ;;
      '- '*|'* '*)
        if [ "$collecting" -eq 1 ] && [ "$count" -lt 8 ]; then
          bullet="${line#- }"
          bullet="${bullet#\* }"
          case "$bullet" in
            '**'*'**'*) bullet="${bullet#\*\*}"; bullet="${bullet%%\*\**}" ;;
          esac
          bullet="${bullet%:}"
          bullet="${bullet//\`/}"
          bullets="${bullets}${bullet}"$'\n'
          count=$((count + 1))
        fi ;;
    esac
  done < "$changelog"

  printf '┌ agent-workspace updated %s → %s ──────────────────────────────────┐\n' "$from_v" "$to_v"
  printf '│ %-68s │\n' "What's new"
  while IFS= read -r line || [ -n "$line" ]; do
    [ -n "$line" ] || continue
    [ "${#line}" -le 64 ] || line="${line:0:63}…"
    printf '│  • %-64s │\n' "$line"
  done <<< "$bullets"
  printf '│ %-68s │\n' "Full notes: .agent-workspace/tandem/CHANGELOG.md"
  printf '│ %-68s │\n' "Turn off: ./run.sh --no-update or TANDEM_AUTO_UPDATE=0"
  printf '└──────────────────────────────────────────────────────────────────────┘\n'
}

maybe_update() {
  [ "${TANDEM_SKIP_UPDATE:-0}" = "1" ] && return
  [ "$NO_UPDATE" -eq 1 ] && return
  if [ "${TANDEM_AUTO_UPDATE:-1}" = "0" ]; then
    printf 'Auto-update off (TANDEM_AUTO_UPDATE=0)\n'
    return
  fi

  local manifest="$ROOT_DIR/.agent-workspace/manifest.json"
  [ -f "$manifest" ] || return 0

  command -v npx >/dev/null 2>&1 || { printf 'Skipping update check (npx not found).\n'; return 0; }

  local SPEC="${TANDEM_UPDATE_SPEC:-hydrokat/agent-workspace}"
  if ! valid_spec "$SPEC"; then
    printf '⚠ Invalid TANDEM_UPDATE_SPEC; skipping update.\n'
    return
  fi

  local local_ver rc=0 remote_ver
  local_ver="$(read_manifest_version "$manifest")"
  [ -n "$local_ver" ] || return 0

  printf 'Checking for agent-workspace updates… '
  capture 15 npx --yes "$SPEC" --version || rc=$?
  remote_ver="$(extract_version "$CAP_OUT")"

  if [ "$rc" -ne 0 ] || [ -z "$remote_ver" ]; then
    printf 'Could not check for updates (offline?); continuing with %s\n' "$local_ver"
    return
  fi

  if version_ge "$local_ver" "$remote_ver"; then
    printf 'agent-workspace %s is up to date\n' "$local_ver"
    return
  fi

  printf '%s installed, %s available\n' "$local_ver" "$remote_ver"

  if [ "$CHECK_ONLY" -eq 1 ]; then
    printf '↑ agent-workspace %s → %s available (applied on next launch)\n' "$local_ver" "$remote_ver"
    return
  fi

  printf 'Updating agent-workspace %s → %s …\n' "$local_ver" "$remote_ver"
  rc=0
  TANDEM_NO_FETCH=1 npx --yes "$SPEC" update --yes --no-link --no-update-clis --no-commit || rc=$?
  if [ "$rc" -ne 0 ]; then
    printf '⚠ Update failed (exit %s); continuing with %s. Run ./run.sh again or npx %s update\n' \
      "$rc" "$local_ver" "$SPEC"
    return
  fi

  write_notice "$local_ver" "$remote_ver"
  print_whats_new "$local_ver" "$remote_ver"

  export TANDEM_SKIP_UPDATE=1
  exec "$ROOT_DIR/run.sh" ${ORIG_ARGS[@]+"${ORIG_ARGS[@]}"}
}

remove_retired_runtime_state() {
  local venv
  for venv in "$TANDEM_STATE_DIR"/venv "$TANDEM_STATE_DIR"/venv-*; do
    [ -f "$venv/pyvenv.cfg" ] && rm -rf "$venv"
  done
  return 0
}

resolve_coord_dir() {
  if [ -n "${TANDEM_COORD_DIR:-}" ]; then
    printf '%s\n' "$TANDEM_COORD_DIR"
  else
    printf '%s/.agent-workspace/coordination\n' "$ROOT_DIR"
  fi
}

collect_coord_files() {
  local target="$1" entry
  for entry in "$target"/* "$target"/.*; do
    case "$entry" in
      "$target"/\* | "$target"/'.' | "$target"/'..' | "$target"/.gitignore) continue ;;
    esac
    if [ -d "$entry" ] && ! [ -L "$entry" ]; then
      collect_coord_files "$entry"
    elif [ -f "$entry" ] || [ -L "$entry" ]; then
      COORD_FILES+=("$entry")
    fi
  done
}

real_path() {
  (cd "$1" 2>/dev/null && pwd -P) || printf '%s' "$1"
}

RUNNING_SOCKET=""

is_tandem_running() {
  RUNNING_SOCKET=""
  if tmux has-session -t tandem 2>/dev/null; then
    return 0
  fi
  local sock_dir="${TMUX_TMPDIR:-${TMPDIR:-/tmp}}/tmux-$(id -u 2>/dev/null || true)"
  if [ -d "$sock_dir" ]; then
    local sock sname
    for sock in "$sock_dir"/tandem* "$sock_dir"/*; do
      if [ -S "$sock" ]; then
        sname="$(basename "$sock")"
        if tmux -L "$sname" has-session -t tandem 2>/dev/null; then
          local ws_env pane_path
          ws_env="$(tmux -L "$sname" show-environment -g -t tandem TANDEM_WORKSPACE 2>/dev/null | cut -d= -f2- || true)"
          [ -n "$ws_env" ] && [ "$(real_path "$ws_env")" = "$(real_path "$ROOT_DIR")" ] && { RUNNING_SOCKET="$sname"; return 0; }
          pane_path="$(tmux -L "$sname" display-message -p -t tandem '#{pane_current_path}' 2>/dev/null || true)"
          [ -n "$pane_path" ] && [ "$(real_path "$pane_path")" = "$(real_path "$ROOT_DIR")" ] && { RUNNING_SOCKET="$sname"; return 0; }
        fi
      fi
    done
  fi
  return 1
}

terminate_running_tandem() {
  local sock_args=() i
  [ -z "$RUNNING_SOCKET" ] || sock_args=(-L "$RUNNING_SOCKET")
  tmux ${sock_args[@]+"${sock_args[@]}"} kill-session -t tandem 2>/dev/null || true
  for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    is_tandem_running || return 0
    sleep 0.2
  done
  die 2 "Could not end the running tandem session. Quit it from its menu, then run ./run.sh --fresh again."
}

add_fresh_passthru() {
  local has_fresh=0 a
  for a in ${PASSTHRU[@]+"${PASSTHRU[@]}"}; do
    [ "$a" = "--fresh" ] && has_fresh=1
  done
  if [ "$has_fresh" -eq 0 ]; then
    PASSTHRU=("--fresh" ${PASSTHRU[@]+"${PASSTHRU[@]}"})
  fi
}

# --tandem is handled here and never passed on: released binaries do not know it.
select_tandem_mode() {
  local a kept=()
  for a in ${PASSTHRU[@]+"${PASSTHRU[@]}"}; do
    case "$a" in
      --tandem) TANDEM=1 ;;
      *) kept+=("$a") ;;
    esac
  done
  [ "$TANDEM" -eq 1 ] || return 0
  PASSTHRU=(${kept[@]+"${kept[@]}"})
  [ "$FOUNDRY" -eq 0 ] || die 4 "--tandem cannot be combined with --foundry"
  [ "$FACTORY" -eq 0 ] || die 4 "--tandem cannot be combined with --factory"
  for a in ${PASSTHRU[@]+"${PASSTHRU[@]}"}; do
    case "$a" in --foundry | --factory) die 4 "--tandem cannot be combined with $a" ;; esac
  done
  unset TANDEM_FOUNDRY TANDEM_FACTORY
}

add_factory_passthru() {
  [ "$FACTORY" -eq 1 ] || return 0
  local has_factory=0 a
  for a in ${PASSTHRU[@]+"${PASSTHRU[@]}"}; do
    [ "$a" = "--factory" ] && has_factory=1
  done
  if [ "$has_factory" -eq 0 ]; then
    PASSTHRU=("--factory" ${PASSTHRU[@]+"${PASSTHRU[@]}"})
  fi
}

add_foundry_passthru() {
  [ "$FOUNDRY" -eq 1 ] || return 0
  local has_foundry=0 a
  for a in ${PASSTHRU[@]+"${PASSTHRU[@]}"}; do
    [ "$a" = "--foundry" ] && has_foundry=1
  done
  if [ "$has_foundry" -eq 0 ]; then
    PASSTHRU=("--foundry" ${PASSTHRU[@]+"${PASSTHRU[@]}"})
  fi
}

fresh_reset() {
  [ "$FRESH" -eq 1 ] || return 0
  local coord_dir
  coord_dir="$(resolve_coord_dir)"

  [ -L "$coord_dir" ] && die 4 "Refusing to operate on symlinked coordination directory: $coord_dir"
  [ "$coord_dir" != "/" ] || die 4 "Unsafe coordination directory: $coord_dir"
  [ -z "${HOME:-}" ] || [ "$coord_dir" != "$HOME" ] || die 4 "Unsafe coordination directory: $coord_dir"
  [ "$coord_dir" != "$ROOT_DIR" ] || die 4 "Unsafe coordination directory: $coord_dir"

  if [ -n "${TANDEM_COORD_DIR:-}" ]; then
    [ "$coord_dir" = "$TANDEM_COORD_DIR" ] || die 4 "Coordination directory mismatch: $coord_dir"
  else
    case "$coord_dir" in
      "$ROOT_DIR"/*) ;;
      *) die 4 "Coordination directory is outside workspace: $coord_dir" ;;
    esac
  fi

  local rel_coord="$coord_dir"
  case "$coord_dir" in
    "$ROOT_DIR"/*) rel_coord="${coord_dir#"$ROOT_DIR"/}" ;;
  esac

  if [ "$CHECK_ONLY" -eq 0 ] && is_tandem_running; then
    ask "tandem is running for this workspace. --fresh ends that session (its agents stop) and starts from a clean state.
Continue?" || die 2 "Declined ending the running tandem session."
    terminate_running_tandem
    printf 'Ending the running tandem session…\n'
  fi

  if ! [ -e "$coord_dir" ]; then
    if [ "$CHECK_ONLY" -eq 1 ]; then
      printf 'Nothing to clear in %s. (No changes made.)\n' "$rel_coord"
      return 0
    fi
    mkdir -m 0700 -p "$coord_dir"
    local sub
    for sub in claims conversations queries sessions; do
      mkdir -m 0700 -p "$coord_dir/$sub"
    done
    printf 'Nothing to clear in %s.\n' "$rel_coord"
    add_fresh_passthru
    return 0
  fi

  [ -d "$coord_dir" ] || die 4 "Coordination path is not a directory: $coord_dir"

  COORD_FILES=()
  collect_coord_files "$coord_dir"
  local count="${#COORD_FILES[@]}"

  if [ "$CHECK_ONLY" -eq 1 ]; then
    if [ "$count" -eq 0 ]; then
      printf 'Nothing to clear in %s. (No changes made.)\n' "$rel_coord"
    else
      printf 'Would delete %s files in %s. (No changes made.)\n' "$count" "$rel_coord"
    fi
    return 0
  fi

  if [ "$count" -eq 0 ]; then
    printf 'Nothing to clear in %s.\n' "$rel_coord"
    add_fresh_passthru
    return 0
  fi

  ask "Fresh start: this deletes $count files in $rel_coord
(sessions, claims, queries, conversations). Agents' saved session is replaced.
Continue?" || die 2 "Declined clearing coordination directory."

  local f
  for f in "${COORD_FILES[@]}"; do
    rm -f "$f"
  done

  local s
  for s in claims conversations queries sessions; do
    mkdir -m 0700 -p "$coord_dir/$s"
    chmod 0700 "$coord_dir/$s" 2>/dev/null || true
  done
  chmod 0700 "$coord_dir" 2>/dev/null || true

  printf 'Cleared %s files. Starting tandem fresh…\n' "$count"
  add_fresh_passthru
}

source_exe_name() {
  case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*) printf 'tandem.exe' ;;
    *) printf 'tandem' ;;
  esac
}

run_source() {
  [ -f "$TANDEM_DIR/Cargo.toml" ] || die 4 "tandem sources not found at $TANDEM_DIR/Cargo.toml (run \`npx hydrokat/agent-workspace update\`)"
  local target_dir bin
  target_dir="$(source_build_dir)"
  printf 'Building tandem from source with cargo (first build takes a few minutes)…\n'
  cargo build --release --locked --manifest-path "$TANDEM_DIR/Cargo.toml" --target-dir "$target_dir" \
    || die 4 "cargo build failed. See the output above."
  bin="$target_dir/release/$(source_exe_name)"
  [ -x "$bin" ] || die 4 "cargo build produced no binary at $bin"
  capture 10 "$bin" --version || die 4 "The freshly built tandem failed its --version smoke test."
  case "$CAP_OUT" in
    "tandem ${EXP_VER:-}"*) ;;
    *) die 4 "Unexpected --version output from the built tandem: $CAP_OUT" ;;
  esac
  export TANDEM_SELF="$bin"
  exec "$bin" ${PASSTHRU[@]+"${PASSTHRU[@]}"}
}

# The database holds the notes, so package updates wait as files until the user syncs them.
remind_knowledge_sync() {
  local folder="$ROOT_DIR/knowledgebase" count what="updates are"
  grep -Eq '"authority"[[:space:]]*:[[:space:]]*"store"' "$ROOT_DIR/.factory/workspace.json" 2>/dev/null || return 0
  [ -d "$folder" ] && [ ! -L "$folder" ] || return 0
  count="$(find "$folder" -type f ! -name .DS_Store ! -name Thumbs.db ! -name desktop.ini 2>/dev/null | wc -l | tr -d ' ')"
  [ "$count" -gt 0 ] || return 0
  [ "$count" -ne 1 ] || what="update is"
  printf '%s knowledgebase %s waiting. Type /workspace-sync in an agent.\n' "$count" "$what"
}

start_web_if_requested() {
  [ "$WEB_MODE" -eq 1 ] || return 0

  local runner="local" SPEC="${TANDEM_UPDATE_SPEC:-hydrokat/agent-workspace}"
  if [ -f "$ROOT_DIR/bin/agent-workspace.js" ]; then
    if ! command -v node >/dev/null 2>&1; then
      printf 'Skipping tandem-web launch (Node.js not found).\n'
      return 0
    fi
  else
    runner="npx"
    if ! command -v npx >/dev/null 2>&1; then
      printf 'Skipping tandem-web launch: it is not installed in this workspace and npx was not found. Install Node.js, then run: npx %s web\n' "$SPEC"
      return 0
    fi
    if ! valid_spec "$SPEC"; then
      printf '⚠ Invalid TANDEM_UPDATE_SPEC; skipping tandem-web launch.\n'
      return 0
    fi
  fi

  local web_args=(web)
  [ -z "$WEB_BIND" ] || web_args+=(--bind "$WEB_BIND")
  [ -z "$WEB_PORT" ] || web_args+=(--port "$WEB_PORT")
  case "$MODE" in
    yes) web_args+=(--yes) ;;
    no) web_args+=(--no-install-deps) ;;
  esac
  if [ "$runner" = "local" ]; then
    node "$ROOT_DIR/bin/agent-workspace.js" "${web_args[@]}" || true
  else
    npx --yes "$SPEC" "${web_args[@]}" || true
  fi
}

main() {
  ORIG_ARGS=("$@")
  parse_args "$@"
  select_tandem_mode

  if [ "${PASSTHRU[0]:-}" = "mcp" ]; then
    local mcp_bin=""
    if [ -x "$TANDEM_STATE_DIR/bin/current/tandem/$(source_exe_name)" ]; then
      mcp_bin="$TANDEM_STATE_DIR/bin/current/tandem/$(source_exe_name)"
    elif [ -x "$(source_build_dir)/release/$(source_exe_name)" ]; then
      mcp_bin="$(source_build_dir)/release/$(source_exe_name)"
    elif command -v tandem >/dev/null 2>&1; then
      mcp_bin="$(command -v tandem)"
    fi
    [ -n "$mcp_bin" ] || die 4 "tandem binary not installed; run ./run.sh once first"
    export TANDEM_SELF="$mcp_bin"
    exec "$mcp_bin" ${PASSTHRU[@]+"${PASSTHRU[@]}"}
  fi

  if [ "$FETCH_RUNTIME" -eq 1 ]; then
    if ! EXP_VER="$(expected_version)" || [ -z "$EXP_VER" ]; then
      die 4 "Cannot determine expected version"
    fi
    if ! SLUG="$(platform_slug)" || [ -z "$SLUG" ]; then
      die 4 "Cannot determine platform slug"
    fi
    local exe_name bin
    exe_name="$(binary_exe_name "$SLUG")"
    bin="$(release_binary "$EXP_VER")"
    release_healthy "$bin" "$EXP_VER" || download_binary "$EXP_VER" \
      || die 4 "Failed to fetch binary: $RUNTIME_REASON"
    mkdir -p "$TANDEM_STATE_DIR/bin"
    (cd "$TANDEM_STATE_DIR/bin" && ln -sfn "$EXP_VER-$SLUG" current)
    prune_binaries
    setup_agent "$bin"
    printf 'TANDEM_SELF=%s/bin/current/tandem/%s\n' "$TANDEM_STATE_DIR" "$exe_name"
    exit 0
  fi

  maybe_update
  load_min_versions
  detect_platform
  select_runtime
  include_optional_tools
  local tool
  for tool in $TOOLS; do
    detect_tool "$tool"
    set_var "LATEST_$tool" "unknown"
    [ "$(get_var "INST_$tool")" -eq 1 ] && check_latest "$tool"
  done
  report
  remind_knowledge_sync
  if [ "$CHECK_ONLY" -eq 1 ]; then
    fresh_reset
    local code=0
    check_status_code || code=$?
    exit "$code"
  fi
  act
  remove_retired_runtime_state
  fresh_reset
  add_factory_passthru
  add_foundry_passthru
  start_web_if_requested
  if [ "$RUNTIME" = "binary" ]; then
    export TANDEM_SELF="$TANDEM_STATE_DIR/bin/current/tandem/$(binary_exe_name "$SLUG")"
    setup_agent "$TANDEM_SELF"
    exec "$TANDEM_SELF" ${PASSTHRU[@]+"${PASSTHRU[@]}"}
  fi
  run_source
}

main "$@"
