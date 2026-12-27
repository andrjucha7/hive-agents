#!/usr/bin/env bash
# One status line for Claude Code, Antigravity (agy) and Codex:
#   hive (main) | 234813 in / 368 out | ctx 59.0% used / 41.0% left | 5h:1% 7d:14%
#   statusline.sh             print the line for the JSON on stdin, as Claude Code and agy call it
#   statusline.sh install     set it up for this user, in each of the three CLIs that is installed
#   statusline.sh uninstall   take back what install added
# Needs jq. Works with the bash 3.2 of macOS.

# A CLI shows what this prints and may drop a line that fails: no error text, always exit 0.
render() {
  {
    local out dir name rest branch=""
    # Three lines: the folder, its name, the other parts. A part with odd or no data is left out.
    out=$(jq -r '
      def clean: gsub("[[:cntrl:]]"; "");
      def tenths: (. * 10 | round) as $t | "\($t / 10 | floor).\($t % 10)";
      def limit($claude; $agy):
        (try (.rate_limits[$claude].used_percentage | numbers) catch empty),
        # agy also reports its Claude/GPT limits; only the Gemini ones count.
        (try (.quota[$agy].remaining_fraction | numbers | (1 - .) * 100) catch empty);
      objects
      | first((try (.workspace.current_dir | strings | select(length > 0)) catch empty),
              (.cwd | strings | select(length > 0)), "") as $dir
      | [ (try (.context_window | objects
            | select((.total_input_tokens | numbers) + (.total_output_tokens | numbers) > 0)
            | "\(.total_input_tokens) in / \(.total_output_tokens) out") catch empty),
          (try (.context_window | objects | select(.context_window_size != 0)
            | (.used_percentage | numbers) as $u | (.remaining_percentage | numbers) as $r
            | "ctx \($u | tenths)% used / \($r | tenths)% left") catch empty),
          ([ (first(limit("five_hour"; "gemini-5h")) | "5h:\(round)%"),
             (first(limit("seven_day"; "gemini-weekly")) | "7d:\(round)%") ] | select(length > 0) | join(" "))
        ] as $parts
      | ($dir | clean),
        (if $dir == "" then "" else ($dir | sub("/+$"; "") | if . == "" then "/" else split("/") | last end) end | clean),
        ($parts | join(" | "))
    ')
    { IFS= read -r dir; IFS= read -r name; IFS= read -r rest; } <<<"$out"
    [ -n "$dir" ] && branch=$(git -C "$dir" --no-optional-locks symbolic-ref --short -q HEAD)
    if [ -n "$branch" ]; then
      branch=$(printf '%s' "$branch" | jq -Rr 'gsub("[[:cntrl:]]"; "")')
      [ -n "$branch" ] && name="$name ($branch)"
    fi
    [ -n "$name" ] && [ -n "$rest" ] && name="$name | "
  } 2>/dev/null
  [ -n "$name$rest" ] && printf '\033[2m%s\033[0m' "$name$rest"
  exit 0
}

COPY="$HOME/.hive/statusline.sh"
# In single quotes for the shell that runs it: the path may hold a space or quote (bash 3.2 safe).
_q="'"; _sq="'\\''"
COMMAND="bash '${COPY//$_q/$_sq}'"
MARK="# added by hive statusline.sh"
CODEX_LINE="status_line = [\"current-dir\", \"git-branch\", \"total-input-tokens\", \"total-output-tokens\", \"context-used\", \"context-remaining\", \"five-hour-limit\", \"weekly-limit\"] $MARK"
failed=0
last_backup=""

say() { echo "$cli: $*"; }
fail() { say "$*"; failed=1; }

# The CLIs call a copy, so that the line does not depend on this folder.
ensure_copy() {
  cmp -s "$0" "$COPY" && return 0
  local tmp=""
  if mkdir -p "$(dirname "$COPY")" && tmp=$(umask 077 && mktemp "$COPY.new-XXXXXX") && cp -p "$0" "$tmp" && mv "$tmp" "$COPY"; then
    echo "Script: copied to $COPY"
    return 0
  fi
  [ -n "$tmp" ] && rm -f "$tmp"
  echo "statusline: could not write $COPY" >&2
  return 1
}

# Puts stdin in the place of $file. Keeps its mode, a link to it, and a copy of the old file.
replace() {
  local real="$file" tmp backup
  last_backup=""
  backup="$file.hive-backup-$(date +%Y%m%d-%H%M%S)"
  if [ -e "$file" ]; then
    real=$(readlink -f "$file") || return 1
    [ -e "$backup" ] && backup="$backup-$$"
    (umask 077 && cp -p "$real" "$backup") || return 1
    last_backup="$backup"
    say "the old file is kept as $backup"
  else
    mkdir -p "$(dirname "$file")" || return 1
  fi
  tmp=$(umask 077 && mktemp "$real.hive-new-XXXXXX") || return 1
  if { [ ! -e "$real" ] || cp -p "$real" "$tmp"; } && cat >"$tmp" && mv "$tmp" "$real"; then return 0; fi
  rm -f "$tmp"
  return 1
}

# Without a kept copy, install made the file: it goes when nothing else is in it.
drop_if_ours() {
  local dir base p
  dir=$(dirname "$file") base=$(basename "$file")
  for p in "$dir"/* "$dir"/.*; do
    case "$p" in "$dir/$base.hive-backup-"*) [ -e "$p" ] && return 0 ;; esac
  done
  rm -f "$file"
}

json_cli() { # action
  local new has
  if [ -e "$file" ] && ! jq -se 'length == 1 and (.[0] | type == "object")' "$file" >/dev/null 2>&1; then
    fail "$file is not valid JSON; left alone"
    return
  fi
  has=$( ([ -e "$file" ] && cat "$file" || echo '{}') | jq -r --arg c "$COMMAND" \
    'if .statusLine == null then "none" elif (.statusLine | type == "object" and .command == $c) then "ours" else "own" end')
  case "$1-$has" in
    install-ours) ensure_copy || { failed=1; return; }; say "already set up in $file" ;;
    install-own) say "you have an own status line in $file; it stays" ;;
    install-none)
      ensure_copy || { failed=1; return; }
      say "adds statusLine to $file"
      if ! new=$( ([ -e "$file" ] && cat "$file" || echo '{}') | jq --arg c "$COMMAND" '.statusLine = {type: "command", command: $c}') ||
        ! replace <<<"$new"; then
        fail "could not write $file"
      fi
      ;;
    uninstall-ours)
      say "removes statusLine from $file"
      new=$(jq 'del(.statusLine)' "$file") || { fail "could not read $file"; return; }
      if [ "$new" = "{}" ] && drop_if_ours && [ ! -e "$file" ]; then return; fi
      replace <<<"$new" || fail "could not write $file"
      ;;
    *) say "nothing to take back in $file" ;;
  esac
}

codex_valid() { ! command -v codex >/dev/null || codex features list >/dev/null 2>&1 </dev/null; }

# How config.toml sets the line: ours, own, inline (tui is not a [tui] section), section or none.
codex_state() {
  [ -e "$file" ] || { echo none; return; }
  LINE="$CODEX_LINE" awk '
    { t = $0; gsub(/[ \t\r"\047]/, "", t) }
    t ~ /^\[/ { head = 1; tui = (t ~ /^\[tui\](#|$)/); if (tui) section = 1; next }
    $0 == ENVIRON["LINE"] { ours = 1; next }
    (tui && t ~ /^status_line=/) || (!head && (t ~ /^tui\.status_line=/ || t ~ /^tui=.*status_line=/)) { own = 1 }
    !head && t ~ /^tui[.=]/ { inline = 1 }
    END { print ours ? "ours" : own ? "own" : inline ? "inline" : section ? "section" : "none" }
  ' "$file"
}

codex_cli() { # action
  local new had_file real
  if ! codex_valid; then
    fail "$file is not valid for codex; left alone"
    return
  fi
  case "$1-$(codex_state)" in
    install-ours) say "already set up in $file" ;;
    install-own) say "you have an own status line in $file; it stays" ;;
    install-inline) fail "$file has tui outside a [tui] section; add this by hand: ${CODEX_LINE% "$MARK"}" ;;
    install-section | install-none)
      say "adds status_line to $file"
      had_file=0; [ -e "$file" ] && had_file=1
      if ! new=$(LINE="$CODEX_LINE" MARK="$MARK" awk '
        { print; t = $0; gsub(/[ \t\r"\047]/, "", t) }
        !done && t ~ /^\[tui\](#|$)/ { print ENVIRON["LINE"]; done = 1 }
        END { if (!done) print "[tui] " ENVIRON["MARK"] "\n" ENVIRON["LINE"] }
      ' < <([ -e "$file" ] && cat "$file")) || ! replace <<<"$new"; then
        fail "could not write $file"; return
      fi
      if ! codex_valid; then
        if [ "$had_file" = 1 ]; then
          real=$(readlink -f "$file") && cp -p "$last_backup" "$real" && rm -f "$last_backup"
        else
          rm -f "$file"
        fi
        fail "codex did not accept the change; $file is as before"
      fi
      ;;
    uninstall-ours)
      say "removes status_line from $file"
      # A [tui] of install goes too, unless the user has put something in it.
      new=$(LINE="$CODEX_LINE" MARK="$MARK" awk '
        $0 == ENVIRON["LINE"] { next }
        $0 == "[tui] " ENVIRON["MARK"] { held = $0; next }
        held != "" && $0 !~ /^[ \t]*$/ { if ($0 !~ /^[ \t]*\[/) print held; held = "" }
        { print }
      ' "$file") || { fail "could not read $file"; return; }
      if [ -z "$new" ] && drop_if_ours && [ ! -e "$file" ]; then return; fi
      replace <<<"$new" || fail "could not write $file"
      ;;
    *) say "nothing to take back in $file" ;;
  esac
}

each() { # action
  cli="Claude Code" file="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json"
  wanted "$1" claude && json_cli "$1"
  cli="Antigravity" file="$HOME/.gemini/antigravity-cli/settings.json"
  wanted "$1" agy && json_cli "$1"
  cli="Codex" file="${CODEX_HOME:-$HOME/.codex}/config.toml"
  wanted "$1" codex && codex_cli "$1"
}
wanted() { # action, program: a CLI that is gone can still have the line
  [ "$1" = uninstall ] || command -v "$2" >/dev/null || { say "not installed"; return 1; }
  if [ -L "$file" ] && [ ! -e "$file" ]; then fail "$file is a broken link; left alone"; return 1; fi
}

case "${1:-}" in
  "") render ;;
  install | uninstall) command -v jq >/dev/null || { echo "statusline: jq is not installed" >&2; exit 1; } ;;
  *) echo "usage: statusline.sh [install | uninstall]" >&2; exit 2 ;;
esac
if [ "$1" = install ]; then
  each install
else
  each uninstall
  [ $failed = 0 ] && rm -f "$COPY"
fi
exit $failed
