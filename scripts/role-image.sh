#!/usr/bin/env bash
# Builds the Incus image in which a queen, worker or guard works. See docs/role-image.md.
#   role-image.sh                 build, check, then move the alias hive-role to the new image
#   role-image.sh --check         check the image behind hive-role
#   role-image.sh --use <alias>   move hive-role to another image, hive-role-<date>-<time>
# ROLE_IMAGE_NETWORK names the Incus network for the build; it is needed when the default
# profile has none.
set -euo pipefail

# Every version is here. The apt packages and the dependencies of npm packages are those of DAY.
DAY=2026-12-25
NODE_VERSION=22.24.0
NODE_SHA256=d97f6cf3dcda8aac8401ffc168b0e6b6debb387a10816752e40e4bc88de33fa2
RUST_VERSION=1.100.1
RUST_SHA256=cf0d1dc00dbccc0bc63ec0bdb3da8bafe3e969cb3fbfa36dc5e6205467a50fea
GH_VERSION=2.106.1
GH_SHA256=a59bff59fb9652db1047e4574d0cdfb8be907fbc46921edea60555b3a43abcf8
AGY_BUILD=1.6.4-4620199824064512
AGY_SHA512=ec5844c3130cd78b9ccdb10ec9bf6f6ec960933b4cc3efe7c23c6a80b4635591d2a4b3cc9d8e25c5afe0b60adddca3452cbea67112bade42f09240ad5e1d3272
CLAUDE_VERSION=2.1.358 # npm checks these three against the checksums of its registry
CODEX_VERSION=0.179.0
QUOTA_AXI_VERSION=0.1.72

ALIAS=hive-role
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
box=""       # the container of this run, removed at the end
new_image="" # the new image, removed when its check fails

die() { echo "role-image: $*" >&2; exit 1; }
need_jq() { command -v jq >/dev/null 2>&1 || die "jq is not installed"; }
# hived's default Incus project, whatever project the shell is in.
inc() { incus --project default "$@"; }
alias_api() { incus query "${@:2}" "/1.0/images/aliases/$1?project=default"; }

remove_box() {
  [ -n "$box" ] || return 0
  inc delete --force "$box" >/dev/null 2>&1 || true
  if inc list --format csv --columns n | grep -xF -- "$box" >/dev/null; then
    echo "role-image: could not remove the container $box" >&2
  fi
  box=""
}

cleanup() {
  remove_box
  [ -z "$new_image" ] || inc image delete "$new_image" ||
    echo "role-image: could not remove the image $new_image" >&2
}

# new_box <init|launch> <image> [option...]: a container with a random name and half of the cores.
new_box() {
  local cores=$(($(nproc) / 2))
  box="hive-role-build-$(od -An -N6 -tx1 /dev/urandom | tr -d ' \n')"
  inc "$1" "$2" "$box" --config "limits.cpu=$((cores > 0 ? cores : 1))" "${@:3}" </dev/null
}

# Runs inside the build container, as root.
provision() {
  local tmp
  export DEBIAN_FRONTEND=noninteractive
  fetch() { # <url> <sha256sum|sha512sum> <checksum> <file>
    curl -fsSL --proto '=https' --retry 3 -o "$tmp/$4" "$1"
    echo "$3  $tmp/$4" | "$2" --check --strict --quiet
  }

  for _ in $(seq 60); do
    ! getent hosts snapshot.ubuntu.com >/dev/null || break
    sleep 1
  done
  # In memory: gone when the container stops. Not earlier: the boot mounts /run anew.
  tmp="$(mktemp -d -p /run)"
  apt-get update -q
  apt-get install -qy --no-install-recommends ca-certificates
  # From here on apt sees only the archive of DAY; newer packages go back to it.
  printf 'Package: *\nPin: release o=Ubuntu\nPin-Priority: 1001\n' >"$tmp/preferences"
  printf 'APT::Snapshot "%s";\nDir::Etc::Preferences "%s";\n' "${DAY//-/}T000000Z" "$tmp/preferences" >"$tmp/apt.conf"
  export APT_CONFIG="$tmp/apt.conf"
  apt-get update -q
  apt-get dist-upgrade -qy --allow-downgrades
  apt-get install -qy --no-install-recommends --allow-downgrades \
    git curl jq xz-utils python3 build-essential pkg-config procps

  fetch "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-linux-x64.tar.xz" \
    sha256sum "$NODE_SHA256" node.tar.xz
  tar -xJf "$tmp/node.tar.xz" -C /usr/local --strip-components=1 --no-same-owner

  fetch "https://static.rust-lang.org/dist/rust-$RUST_VERSION-x86_64-unknown-linux-gnu.tar.xz" \
    sha256sum "$RUST_SHA256" rust.tar.xz
  mkdir "$tmp/rust"
  tar -xJf "$tmp/rust.tar.xz" -C "$tmp/rust" --strip-components=1 --no-same-owner
  bash "$tmp/rust/install.sh" --prefix=/usr/local --without=rust-docs,rust-docs-json-preview

  fetch "https://github.com/cli/cli/releases/download/v$GH_VERSION/gh_${GH_VERSION}_linux_amd64.deb" \
    sha256sum "$GH_SHA256" gh.deb
  dpkg -i "$tmp/gh.deb"

  fetch "https://storage.googleapis.com/antigravity-public/antigravity-cli/$AGY_BUILD/linux-x64/cli_linux_x64.tar.gz" \
    sha512sum "$AGY_SHA512" agy.tar.gz
  tar -xzf "$tmp/agy.tar.gz" -C "$tmp" antigravity
  install -m 755 "$tmp/antigravity" /usr/local/bin/agy

  TMPDIR="$tmp" npm install --global --no-audit --no-fund --cache "$tmp/npm" --before="${DAY}T00:00:00Z" \
    "@anthropic-ai/claude-code@$CLAUDE_VERSION" "@openai/codex@$CODEX_VERSION" "quota-axi@$QUOTA_AXI_VERSION"

  mkdir /opt/hive
  ln -s /opt/hive/bin/hive /usr/local/bin/hive
  apt-get distclean
  truncate -s 0 /etc/machine-id # each container makes its own
}

# check <image>: each program answers in a fresh container.
check() {
  local tool
  new_box launch "$1"
  for tool in git gh node npm python3 gcc pkg-config cargo rustc cargo-clippy rustfmt claude codex agy quota-axi; do
    printf '%-13s' "$tool"
    inc exec "$box" -- "$tool" --version </dev/null | sed -n 1p || die "$tool does not run in the image $1"
  done
  inc exec "$box" -- hive help </dev/null >/dev/null || die "hive does not run in the image $1"
  echo "hive         answers"
  remove_box
}

# use <dated alias>: hive-role moves in one step, so it never points to nothing.
use() {
  local target
  need_jq
  target="$(alias_api "$1" | jq -er .target)" || die "there is no image $1"
  if inc image alias list --format csv | grep "^$ALIAS," >/dev/null; then
    alias_api "$ALIAS" -X PUT -d "{\"target\": \"$target\"}"
  else
    inc image alias create "$ALIAS" "$target"
  fi
  echo "$ALIAS is now $1"
}

build() {
  local network=() dated
  [ "$(uname -m)" = x86_64 ] || die "the pinned downloads are for x86_64 only"
  need_jq
  [ -z "${ROLE_IMAGE_NETWORK:-}" ] || network=(--network "$ROLE_IMAGE_NETWORK")
  dated="$ALIAS-$(date -u +%Y%m%d-%H%M%S)"
  new_box init images:ubuntu/24.04 "${network[@]}"
  inc start "$box" </dev/null
  {
    declare -p DAY NODE_VERSION NODE_SHA256 RUST_VERSION RUST_SHA256 GH_VERSION GH_SHA256 \
      AGY_BUILD AGY_SHA512 CLAUDE_VERSION CODEX_VERSION QUOTA_AXI_VERSION
    declare -f provision
    echo 'set -euo pipefail; provision </dev/null'
  } | inc exec "$box" -- bash
  # The committed files that bin/hive reads, and nothing else of this machine.
  git -C "$root" archive HEAD bin prompts pi skills templates | inc exec "$box" -- tar -x -C /opt/hive
  inc stop "$box" </dev/null
  inc publish "$box" --alias "$dated" "description=$dated" </dev/null
  new_image="$dated"
  remove_box
  check "$dated"
  new_image="" # checked: it stays, also when the switch fails
  use "$dated"
}

trap cleanup EXIT
trap 'exit 130' INT TERM HUP
case "$#:${1:-}" in
  0:) build ;;
  1:--check) check "$ALIAS" ;;
  2:--use)
    [[ "$2" =~ ^$ALIAS-[0-9]{8}-[0-9]{6}$ ]] || die "'$2' is not a dated alias of $ALIAS"
    use "$2"
    ;;
  *) die "usage: role-image.sh [--check | --use $ALIAS-<date>-<time>]" ;;
esac
