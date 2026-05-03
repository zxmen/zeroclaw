#!/bin/sh
# build-learning.sh — Build ZeroClaw from local source with the learning hook enabled.
#
# Usage:
#   ./build-learning.sh              # build + install + patch config
#   ./build-learning.sh --dry-run    # preview only, nothing written
#   ./build-learning.sh --skip-config  # build only, don't touch config.toml
#
# Supports: Linux (x86_64 / aarch64), macOS, Android Termux.
# Must be run from the root of the zeroclaw repo.

set -eu

# ── Output helpers ────────────────────────────────────────────────

if [ -t 1 ]; then
  BOLD='\033[1m' GREEN='\033[32m' YELLOW='\033[33m' RED='\033[31m' RESET='\033[0m'
else
  BOLD='' GREEN='' YELLOW='' RED='' RESET=''
fi

info()  { printf "  ${GREEN}+${RESET} %s\n" "$*"; }
warn()  { printf "  ${YELLOW}!${RESET} %s\n" "$*" >&2; }
die()   { printf "  ${RED}x${RESET} %s\n" "$*" >&2; exit 1; }
bold()  { printf "${BOLD}%s${RESET}" "$*"; }
step()  { printf "\n$(bold "==>") %s\n\n" "$*"; }

# ── Parse arguments ───────────────────────────────────────────────

DRY_RUN=false
SKIP_CONFIG=false

for arg in "$@"; do
  case "$arg" in
    --dry-run)      DRY_RUN=true ;;
    --skip-config)  SKIP_CONFIG=true ;;
    -h|--help)
      printf "Usage: %s [--dry-run] [--skip-config]\n" "$0"
      exit 0 ;;
    *) die "Unknown option: $arg. Run: $0 --help" ;;
  esac
done

# ── Verify we are inside the zeroclaw repo ────────────────────────

[ -f "Cargo.toml" ] || die "Must be run from the zeroclaw repo root (Cargo.toml not found)"
grep -q "zeroclaw" "Cargo.toml" 2>/dev/null || die "Cargo.toml does not look like a zeroclaw repo"

# ── Detect environment ────────────────────────────────────────────

IS_TERMUX=false
if [ -n "${TERMUX_VERSION:-}" ] || [ -d "/data/data/com.termux" ]; then
  IS_TERMUX=true
fi

OS=$(uname -s)
ARCH=$(uname -m)

CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
PATH="$CARGO_HOME/bin:$PATH"
export CARGO_HOME PATH

# ── Verify required tools ──────────────────────────────────────────

step "Checking environment"

info "OS:   $OS ($ARCH)"
[ "$IS_TERMUX" = true ] && info "Env:  Android Termux"

# Rust / Cargo
if ! command -v cargo >/dev/null 2>&1; then
  if [ "$IS_TERMUX" = true ]; then
    die "Rust not found. Install it with: pkg install rust"
  else
    die "Rust not found. Install it with: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
  fi
fi

RUST_VERSION=$(rustc --version | awk '{print $2}')
info "Rust: $RUST_VERSION"

# Parse MSRV from Cargo.toml
MSRV=$(awk '/^\[workspace\.package\]/{p=1;next} /^\[/{p=0} p && /^rust-version *=/{split($0,a,"\"");print a[2]}' Cargo.toml)
if [ -n "$MSRV" ]; then
  info "MSRV: $MSRV (required)"
fi

# Parse version
VERSION=$(awk '/^\[workspace\.package\]/{p=1;next} /^\[/{p=0} p && /^version *=/{split($0,a,"\"");print a[2]}' Cargo.toml)
[ -n "$VERSION" ] && info "Version: $VERSION"

# ── 32-bit ARM guard ──────────────────────────────────────────────

case "$ARCH" in
  armv7l|armv6l|armhf)
    die "32-bit ARM is not supported (observability-prometheus requires 64-bit atomics).
Use: ./build-learning.sh with --minimal on a 64-bit device." ;;
esac

# ── Verify learning hook is present ──────────────────────────────

step "Verifying learning hook source files"

LEARNING_SRC="crates/zeroclaw-runtime/src/hooks/builtin/learning.rs"
AGENT_SRC="crates/zeroclaw-runtime/src/agent/agent.rs"
SCHEMA_SRC="crates/zeroclaw-config/src/schema.rs"

[ -f "$LEARNING_SRC" ] || die "Learning hook not found at $LEARNING_SRC — run this script from the repo with the patch applied"
grep -q "LearningHook" "$AGENT_SRC"   || die "LearningHook not registered in agent.rs — patch may be missing"
grep -q "learning.*bool" "$SCHEMA_SRC" || die "learning field not found in schema.rs — patch may be missing"

info "learning.rs    found"
info "agent.rs       patched"
info "schema.rs      patched"

# ── Run tests before building ────────────────────────────────────

step "Running learning hook tests"

if [ "$DRY_RUN" = true ]; then
  info "[dry-run] Would run: cargo test -p zeroclaw-runtime hooks::builtin::learning"
else
  cargo test -p zeroclaw-runtime hooks::builtin::learning 2>&1 \
    || die "Tests failed — fix errors before building"
  info "All tests passed"
fi

# ── Build ────────────────────────────────────────────────────────

step "Building ZeroClaw (this may take a few minutes on first run)"

if [ "$DRY_RUN" = true ]; then
  info "[dry-run] Would run: cargo install --path . --locked --force"
else
  # Termux: avoid tauri/desktop app compilation errors by building only the CLI
  if [ "$IS_TERMUX" = true ]; then
    cargo install --path . --locked --force \
      --exclude zeroclaw-desktop 2>&1 \
      || cargo install --path src --locked --force 2>&1 \
      || die "Build failed. Check errors above."
  else
    cargo install --path . --locked --force
  fi

  BIN="$CARGO_HOME/bin/zeroclaw"
  if [ ! -f "$BIN" ]; then
    # Fallback: try target/release
    BIN="target/release/zeroclaw"
    [ -f "$BIN" ] || die "Build completed but binary not found. Check cargo output above."
  fi

  SIZE=$(du -h "$BIN" 2>/dev/null | awk '{print $1}' || echo "?")
  INSTALLED_VERSION=$("$BIN" --version 2>/dev/null | awk '{print $NF}' || echo "$VERSION")
  info "Installed: $BIN (v$INSTALLED_VERSION, $SIZE)"
fi

# ── Patch config.toml ────────────────────────────────────────────

if [ "$SKIP_CONFIG" = false ]; then
  step "Configuring learning hook in ~/.zeroclaw/config.toml"

  CONFIG_DIR="$HOME/.zeroclaw"
  CONFIG_FILE="$CONFIG_DIR/config.toml"

  if [ "$DRY_RUN" = true ]; then
    info "[dry-run] Would ensure $CONFIG_FILE contains:"
    printf "    [hooks]\n    enabled = true\n    [hooks.builtin]\n    learning = true\n"
  else
    mkdir -p "$CONFIG_DIR"

    # If config does not exist yet, create a minimal one
    if [ ! -f "$CONFIG_FILE" ]; then
      cat > "$CONFIG_FILE" << 'TOML'
[hooks]
enabled = true

[hooks.builtin]
learning = true
TOML
      info "Created $CONFIG_FILE with learning hook enabled"
    else
      # Config exists — patch it safely

      # Ensure [hooks] section with enabled = true
      if ! grep -q "^\[hooks\]" "$CONFIG_FILE"; then
        printf '\n[hooks]\nenabled = true\n' >> "$CONFIG_FILE"
        info "Added [hooks] section"
      elif ! grep -q "^enabled *= *true" "$CONFIG_FILE"; then
        # Replace existing enabled = false, or add after [hooks]
        sed -i.bak '/^\[hooks\]/a enabled = true' "$CONFIG_FILE" 2>/dev/null \
          || sed -i '' '/^\[hooks\]/a\
enabled = true' "$CONFIG_FILE"
        info "Set hooks.enabled = true"
      fi

      # Ensure [hooks.builtin] section with learning = true
      if ! grep -q "^\[hooks\.builtin\]" "$CONFIG_FILE"; then
        printf '\n[hooks.builtin]\nlearning = true\n' >> "$CONFIG_FILE"
        info "Added [hooks.builtin] section with learning = true"
      elif ! grep -q "^learning *= *true" "$CONFIG_FILE"; then
        sed -i.bak '/^\[hooks\.builtin\]/a learning = true' "$CONFIG_FILE" 2>/dev/null \
          || sed -i '' '/^\[hooks\.builtin\]/a\
learning = true' "$CONFIG_FILE"
        info "Set hooks.builtin.learning = true"
      else
        info "learning = true already set"
      fi

      # Remove sed backup file if created
      rm -f "${CONFIG_FILE}.bak"
    fi

    info "Config: $CONFIG_FILE"
  fi
fi

# ── Termux: wake lock reminder ───────────────────────────────────

if [ "$IS_TERMUX" = true ] && [ "$DRY_RUN" = false ]; then
  step "Termux tips"
  info "Keep the agent running in background:"
  printf "    termux-wake-lock\n"
  printf "    zeroclaw gateway --verbose &\n"
  echo
  info "To connect from PC (SSH tunnel):"
  printf "    sshd\n"
  printf "    # Then on PC: ssh -L 18789:127.0.0.1:18789 <user>@<phone-ip> -p 8022\n"
fi

# ── Done ──────────────────────────────────────────────────────────

step "Done"
info "Learning hook is active. Start ZeroClaw with:"
printf "    zeroclaw gateway --verbose\n"
echo
info "Verify learning entries after use:"
printf "    sqlite3 ~/.zeroclaw/workspace/memory/brain.db\n"
printf "      \"SELECT key, content FROM memories\n"
printf "       WHERE category='learning' LIMIT 5;\"\n"
echo
