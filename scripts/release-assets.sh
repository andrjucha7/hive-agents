#!/usr/bin/env bash
# Makes and checks the files of a hived release. release.yml runs it; it needs no GitHub.
#   release-assets.sh check-tag <tag>              the tag is v<version of hived>
#   release-assets.sh check-glibc <binary> [max]   it runs on the oldest supported Linux
#   release-assets.sh pack <binary> <arch> <dir>   hived-<version>-<arch>-linux.tar.gz and .sha256
#   release-assets.sh check-web <archive>          the packed hived serves the web app by itself
#                                                  (no proof where /usr/local/share/hive-web exists)
#   release-assets.sh manifest <dir>               manifest.json, read by hived's release check
# Work files stay in a new folder under $TMPDIR; the CI machine is thrown away.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OLDEST_GLIBC=2.35 # Ubuntu 22.04

die() { echo "release-assets: $*" >&2; exit 1; }

hived_version() {
  local v
  v="$(cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml" |
    jq -r '.packages[] | select(.name == "hived") | .version')"
  # hived reads only plain x.y.z versions as a release.
  [[ "$v" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "the hived version '$v' is not <major>.<minor>.<patch>"
  echo "$v"
}

check_tag() {
  local version
  version="$(hived_version)"
  [ "$1" = "v$version" ] || die "the tag '$1' does not match the hived version $version (expected v$version)"
}

check_glibc() {
  local max="${2:-$OLDEST_GLIBC}" verneed tags extra need
  verneed="$(readelf -V "$1")" || die "cannot read $1"
  tags="$(grep -oP 'Name:\s+\KGLIBC_\S+' <<<"$verneed" | sort -uV)" || die "$1 names no glibc version"
  extra="$(grep -vE '^GLIBC_[0-9]+(\.[0-9]+)*$' <<<"$tags" || true)"
  [ -z "$extra" ] || die "$1 needs unsupported glibc tag: ${extra//$'\n'/, }"
  need="$(tail -n 1 <<<"$tags")"
  need="${need#GLIBC_}"
  [ "$(printf '%s\n' "$need" "$max" | sort -V | tail -n 1)" = "$max" ] ||
    die "$1 needs glibc $need, but the oldest supported Linux has $max"
  echo "needs glibc $need (at most $max)"
}

pack() {
  local binary="$1" arch="$2" out="$3" version name tmp
  case "$arch" in x86_64 | aarch64) ;; *) die "unknown arch '$arch'" ;; esac
  version="$(hived_version)"
  name="hived-$version-$arch-linux.tar.gz"
  tmp="$(mktemp -d)"
  mkdir -p "$out"
  install -m 755 "$binary" "$tmp/hived"
  tar --format=ustar --owner=0 --group=0 --numeric-owner -czf "$out/$name" -C "$tmp" hived
  (cd "$out" && sha256sum "$name" >"$name.sha256")
}

check_web() {
  local tmp port url page script ready=0 fail="this hived does not serve the web app by itself"
  local curl_opts=(--connect-timeout 2 --max-time 5 --globoff --noproxy '*')
  tmp="$(mktemp -d)"
  mkdir "$tmp/bin" "$tmp/home"
  tar -xzf "$1" -C "$tmp/bin"
  port="$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
  url="http://127.0.0.1:$port"
  # An empty environment: no HIVED_WEB_DIR, no login settings, and no release check.
  (cd "$tmp" && exec env -i PATH="$PATH" HOME="$tmp/home" HIVED_LISTEN="127.0.0.1:$port" \
    HIVED_RELEASE_URL="http://127.0.0.1:9/" "$tmp/bin/hived") &
  pid=$!
  trap 'kill "$pid" 2>/dev/null || true' EXIT
  for _ in $(seq 60); do
    kill -0 "$pid" 2>/dev/null || die "the packed hived did not start"
    if curl -s "${curl_opts[@]}" -o /dev/null "$url/"; then
      ready=1
      break
    fi
    sleep 0.5
  done
  [ "$ready" -eq 1 ] || die "the packed hived did not start"
  page="$(curl -fsS "${curl_opts[@]}" "$url/")" || die "$fail: no start page"
  script="$(grep -oP 'src="\K/assets/[A-Za-z0-9._/-]+\.js' <<<"$page" | awk 'NR==1 { print }')" || true
  [ -n "$script" ] || die "$fail: the start page has no script"
  curl -fsS "${curl_opts[@]}" -o /dev/null "$url$script" || die "$fail: $script is missing"
  echo "the packed hived serves the web app"
}

manifest() {
  local version api
  version="$(hived_version)"
  api="$(sed -nE 's/^pub const API_VERSION: u32 = ([0-9]+);$/\1/p' "$root/crates/hived/src/version.rs")"
  [[ "$api" =~ ^[0-9]+$ ]] || die "no API_VERSION in crates/hived/src/version.rs"
  mkdir -p "$1"
  jq -n --argjson api "$api" --arg version "$version" '{api_version: $api, version: $version}' >"$1/manifest.json"
}

cmd="${1:-}"
[ $# -eq 0 ] || shift
case "$cmd:$#" in
  check-tag:1) check_tag "$@" ;;
  check-glibc:1 | check-glibc:2) check_glibc "$@" ;;
  pack:3) pack "$@" ;;
  check-web:1) check_web "$@" ;;
  manifest:1) manifest "$@" ;;
  *) die "usage: see the top of scripts/release-assets.sh" ;;
esac
