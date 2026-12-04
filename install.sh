#!/usr/bin/env bash
# Install or update ccp: the binary (~/.cargo/bin/ccp) and the Claude Code
# skill (~/.claude/skills/ccp). Re-run any time to update.
#
#   ./install.sh            build and install (or update) both
#   ./install.sh --pull     git pull --ff-only first, then install
#   ./install.sh --check    show installed vs source version, change nothing
#   ./install.sh --no-hooks  install without Claude Code hooks
#   ./install.sh --uninstall
#
# Hooks (in ~/.claude/settings.json, backup kept): SessionStart starts the
# live view (http://localhost:6001) and tells Claude to use ccp; PreToolUse
# keeps .env files out of Read/Grep and turns big whole-file Reads back to
# ccp once; PostToolUse puts Read/Edit/Write into the live view.
set -euo pipefail

SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SKILL_DIR="${CLAUDE_SKILLS_DIR:-$HOME/.claude/skills}/ccp"
BIN_DIR="${CARGO_HOME:-$HOME/.cargo}/bin"

say() { printf '\033[1;34mccp:\033[0m %s\n' "$*"; }
die() { printf '\033[1;31mccp:\033[0m %s\n' "$*" >&2; exit 1; }

source_version() { sed -n 's/^version = "\(.*\)"/\1/p' "$SRC/Cargo.toml" | head -1; }
installed_version() {
  if [ -x "$BIN_DIR/ccp" ]; then "$BIN_DIR/ccp" --version 2>/dev/null | awk '{print $2}'; fi
}
skill_version() { [ -f "$SKILL_DIR/VERSION" ] && cat "$SKILL_DIR/VERSION" || true; }

case "${1:-}" in
  --check)
    echo "source:    $(source_version) ($SRC)"
    echo "binary:    $(installed_version) $BIN_DIR/ccp"
    echo "skill:     $(skill_version) $SKILL_DIR"
    exit 0
    ;;
  --uninstall)
    [ -x "$BIN_DIR/ccp" ] && "$BIN_DIR/ccp" hook uninstall || true
    rm -f "$BIN_DIR/ccp"
    rm -rf "$SKILL_DIR"
    say "removed $BIN_DIR/ccp and $SKILL_DIR (the live feed ~/.cache/ccp is left in place)"
    exit 0
    ;;
  --pull)
    if git -C "$SRC" remote | grep -q .; then
      say "pulling latest source"
      git -C "$SRC" pull --ff-only
    else
      say "no git remote configured; installing the local source"
    fi
    ;;
  ""|--no-hooks) ;;
  *) die "unknown option $1 (use --pull, --check, --no-hooks or --uninstall)" ;;
esac

command -v cargo >/dev/null || die "cargo not found; install Rust from https://rustup.rs"

old="$(installed_version)"
new="$(source_version)"

say "building ccp $new (release)"
cargo install --path "$SRC" --force --locked --quiet

# Sanity check before touching the skill: the new binary must run.
"$BIN_DIR/ccp" --version >/dev/null || die "installed binary does not run"

mkdir -p "$SKILL_DIR"
cp "$SRC/skill/SKILL.md" "$SKILL_DIR/SKILL.md"
echo "$new" > "$SKILL_DIR/VERSION"

if [ -z "$old" ]; then
  say "installed ccp $new -> $BIN_DIR/ccp"
elif [ "$old" = "$new" ]; then
  say "reinstalled ccp $new (rebuilt from current source)"
else
  say "updated ccp $old -> $new"
fi
say "skill -> $SKILL_DIR/SKILL.md (new Claude Code sessions pick it up)"

if [ "${1:-}" = "--no-hooks" ]; then
  say "hooks skipped (--no-hooks)"
else
  say "$("$BIN_DIR/ccp" hook install)"
fi
# A running live view keeps serving the old page: restart it on the new binary.
if pkill -f "ccp ui --port" 2>/dev/null; then sleep 0.3; fi
say "$("$BIN_DIR/ccp" ui --ensure 2>&1 || true)"

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) say "note: $BIN_DIR is not on PATH; add it to use ccp from any shell" ;;
esac
