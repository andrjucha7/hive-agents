# The role image

`hive-role` is the Incus image in which a queen, a worker or a guard can work. `scripts/role-image.sh` builds it from the Ubuntu 24.04 image of the Incus image server.

It holds git, gh, node with npm, python3, a C compiler, Rust with clippy and rustfmt, claude, codex, agy, quota-axi and hive. It holds no secret, no sign-in and no file of the host except hive. hive comes from the last commit of the checkout that runs the script; changes that are not committed do not go in.

## Build it

You need an x86_64 server with Incus, `jq` and an Incus network with internet access.

```
ROLE_IMAGE_NETWORK=<network> scripts/role-image.sh
```

`incus network list` shows the networks. Leave the variable out if the default profile has a network.

The script builds in its own temporary container, with half of the cores. Then it starts a fresh container from the new image and runs each program there. Only when all of them answer does `hive-role` move to the new image. When a step fails, `hive-role` stays where it is and the script removes its container.

`scripts/role-image.sh --check` runs only the check, on the current `hive-role`.

## Switch to it

1. Set `HIVED_IMAGE=hive-role` for the `hived` service.
2. Restart `hived`. New role sessions start from `hive-role`.

To switch back, remove the variable and restart `hived`. The default does not change.

## Go back to an older image

Each build also gets an alias with its date, and the script never removes an older image.

```
incus image alias list hive-role
scripts/role-image.sh --use hive-role-<date>-<time>
```

Remove an image that you no longer need with `incus image delete hive-role-<date>-<time>`.

## Update a version

All versions and checksums are at the top of the script. Change both together, commit and build.

| Program | Version and checksum |
|---|---|
| Ubuntu packages, dependencies of the npm packages | `DAY`: apt uses the signed Ubuntu archive of that day, npm takes nothing newer |
| node | `https://nodejs.org/dist/v<version>/SHASUMS256.txt` |
| Rust | `https://static.rust-lang.org/dist/rust-<version>-x86_64-unknown-linux-gnu.tar.xz.sha256` |
| gh | `https://github.com/cli/cli/releases/download/v<version>/gh_<version>_checksums.txt` |
| agy | `url` and `sha512` in the manifest that the maker's `https://antigravity.google/cli/install.sh` reads (`manifests/linux_amd64.json`) |
| claude, codex, quota-axi | `npm view <package> version`; npm checks the download. `DAY` must be later than the release. |
