#!/usr/bin/env bash
# Puts `hive` (bin/hive) and `hived` (built when Cargo is available) on PATH, and links
# hive's workflow skills into ~/.agents/skills (and ~/.claude/skills).
# Personal skills already there are left untouched.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$HOME/.local/bin"

# hive is bin/hive. The Rust copy (crates/hive-cli) lacks commands that hived needs: never link it.
chmod +x "$here/bin/hive"
ln -sfn "$here/bin/hive" "$HOME/.local/bin/hive"

hived_link="$HOME/.local/bin/hived"
if [ -z "${HIVE_INSTALL_PYTHON:-}" ] && [ -f "$here/Cargo.toml" ]; then
  kept=""
  case "$(readlink "$hived_link" || true)" in
    "${HIVE_HOME:-$HOME/.hive}/versions/"*/hived) if [ -x "$hived_link" ]; then kept=1; fi ;;  # the app installed it: never go back
  esac
  if [ -n "$kept" ]; then
    echo "note: hived stays the version that the app installed"
  else
    if [ ! -x "$here/target/release/hived" ] || [ "${HIVE_REBUILD:-0}" = "1" ]; then
      if command -v cargo >/dev/null 2>&1; then
        cargo build --release --manifest-path "$here/Cargo.toml" -p hived --quiet
      fi
    fi
    if [ -x "$here/target/release/hived" ]; then
      ln -sfn "$here/target/release/hived" "$hived_link"
    fi
  fi
fi

# Single home for shared workflow skills (H-1, S14).
agents_skills="$HOME/.agents/skills"
claude_skills="$HOME/.claude/skills"
mkdir -p "$agents_skills" "$HOME/.claude"
if [ ! -e "$claude_skills" ] && [ ! -L "$claude_skills" ]; then
  ln -s "$agents_skills" "$claude_skills"
fi

count=0
if [ -d "$here/skills" ]; then
  for d in "$here/skills"/*/; do
    [ -d "$d" ] || continue
    name="$(basename "$d")"
    ln -sfn "${d%/}" "$agents_skills/$name"
    # If ~/.claude/skills is a separate real directory, link each bundled skill there too.
    if [ -d "$claude_skills" ] && [ ! -L "$claude_skills" ]; then
      ln -sfn "${d%/}" "$claude_skills/$name"
    fi
    count=$((count + 1))
  done
elif [ -d "$here/skill" ]; then
  ln -sfn "$here/skill" "$agents_skills/hive"
  if [ -d "$claude_skills" ] && [ ! -L "$claude_skills" ]; then
    ln -sfn "$here/skill" "$claude_skills/hive"
  fi
  count=1
fi

for t in gh claude git; do command -v "$t" >/dev/null || echo "note: $t is not on PATH"; done
command -v quota-axi >/dev/null || echo "note: quota-axi missing; the usage guard is skipped"
echo "hive -> $HOME/.local/bin/hive ($(readlink "$HOME/.local/bin/hive"))"
if [ -L "$HOME/.local/bin/hived" ]; then
  echo "hived -> $HOME/.local/bin/hived ($(readlink "$HOME/.local/bin/hived"))"
fi
echo "skills -> $agents_skills ($count linked)"
case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) echo "note: add $HOME/.local/bin to PATH";; esac
