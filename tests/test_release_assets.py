"""Tests for scripts/release-assets.sh (release files) and the rules of release.yml."""

from __future__ import annotations

import gzip
import hashlib
import json
import os
import re
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "release-assets.sh"
WORKFLOW = ROOT / ".github" / "workflows" / "release.yml"
VERSION = re.search(r'(?m)^version = "(.+)"$', (ROOT / "Cargo.toml").read_text())[1]

# Stands in for hived: serves PAGES on HIVED_LISTEN, and refuses an unclean start.
FAKE_HIVED = """#!/usr/bin/env python3
import http.server, os, sys
PAGES = %r
if "HIVED_WEB_DIR" in os.environ or os.listdir(os.environ["HOME"]):
    sys.exit("not a clean start")
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = PAGES.get(self.path)
        self.send_response(404 if body is None else 200)
        self.end_headers()
        self.wfile.write((body or "").encode())
host, port = os.environ["HIVED_LISTEN"].rsplit(":", 1)
http.server.HTTPServer((host, int(port)), H).serve_forever()
"""
INDEX = '<script type="module" src="/assets/index-a1.js"></script><div id="root"></div>'


class ReleaseAssets(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.out = self.tmp / "out"

    def script(self, *args, extra_env=None):
        cmd = ["bash", str(SCRIPT), *map(str, args)]
        env = {**os.environ, "TMPDIR": str(self.tmp), **(extra_env or {})}
        return subprocess.run(cmd, capture_output=True, text=True, timeout=120, env=env)

    def ok(self, *args, extra_env=None):
        r = self.script(*args, extra_env=extra_env)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r

    def pack(self, content: str, extra_env=None) -> Path:
        binary = self.tmp / "some-build-name"
        binary.write_text(content)
        self.ok("pack", binary, "x86_64", self.out, extra_env=extra_env)
        return self.out / f"hived-{VERSION}-x86_64-linux.tar.gz"

    def test_pack_writes_one_binary_and_its_checksum(self):
        archive = self.pack("dummy")
        checksum = self.out / f"{archive.name}.sha256"
        self.assertEqual(sorted(p.name for p in self.out.iterdir()), [archive.name, checksum.name])
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        self.assertEqual(checksum.read_text(), f"{digest}  {archive.name}\n")
        with tarfile.open(archive) as tar:
            (entry,) = tar.getmembers()
            self.assertEqual((entry.name, entry.isreg(), entry.mode, entry.uid), ("hived", True, 0o755, 0))
            self.assertEqual(tar.extractfile(entry).read(), b"dummy")

    def test_pack_writes_one_raw_ustar_entry_even_with_posix_tar_options(self):
        archive = self.pack("dummy", extra_env={"TAR_OPTIONS": "--format=posix"})
        raw = gzip.decompress(archive.read_bytes())
        self.assertEqual(raw[:6], b"hived\0")
        self.assertEqual(raw[156:157], b"0")
        self.assertEqual(raw[257:263], b"ustar\0")
        self.assertEqual(raw[1024:1536], b"\0" * 512)

    def test_pack_refuses_an_unknown_arch_and_a_missing_binary(self):
        self.assertNotEqual(self.script("pack", SCRIPT, "riscv64", self.out).returncode, 0)
        self.assertNotEqual(self.script("pack", self.tmp / "none", "x86_64", self.out).returncode, 0)

    def test_manifest_has_the_api_version_and_the_version(self):
        self.ok("manifest", self.out)
        source = (ROOT / "crates/hived/src/version.rs").read_text()
        api = int(re.search(r"pub const API_VERSION: u32 = (\d+);", source)[1])
        self.assertEqual(json.loads((self.out / "manifest.json").read_text()), {"api_version": api, "version": VERSION})

    def test_only_the_tag_of_this_version_passes(self):
        self.ok("check-tag", f"v{VERSION}")
        r = self.script("check-tag", "v99.0.0")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(VERSION, r.stderr)
        for bad in ("", VERSION, f"v{VERSION}-rc.1", f"v{VERSION}\nv1", "v1.2", "v$(id).0.0"):
            self.assertNotEqual(self.script("check-tag", bad).returncode, 0, bad)

    def test_glibc_check_refuses_a_binary_that_needs_a_newer_one(self):
        self.ok("check-glibc", "/bin/ls", "99.0")
        r = self.script("check-glibc", "/bin/ls", "2.0")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("glibc", r.stderr)
        self.assertNotEqual(self.script("check-glibc", SCRIPT, "99.0").returncode, 0)

    def test_glibc_check_refuses_non_numeric_abi_tags(self):
        fake_bin = self.tmp / "fake-bin"
        fake_bin.mkdir()
        readelf = fake_bin / "readelf"
        readelf.write_text(
            "#!/bin/sh\n"
            "printf '  0x0010:   Name: GLIBC_2.34  Flags: none  Version: 2\\n'\n"
            "printf '  0x0020:   Name: GLIBC_ABI_DT_RELR  Flags: none  Version: 3\\n'\n"
        )
        readelf.chmod(0o755)
        r = self.script(
            "check-glibc",
            "/bin/ls",
            "2.35",
            extra_env={"PATH": f"{fake_bin}:{os.environ['PATH']}"},
        )
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("GLIBC_ABI_DT_RELR", r.stderr)

    def test_web_check_needs_the_page_and_its_script(self):
        pages = {"/": INDEX, "/assets/index-a1.js": "app"}
        self.ok("check-web", self.pack(FAKE_HIVED % pages))
        for broken in ({}, {"/": INDEX}, {"/": "hello"}):
            r = self.script("check-web", self.pack(FAKE_HIVED % broken))
            self.assertNotEqual(r.returncode, 0, broken)
            self.assertIn("does not serve the web app by itself", r.stderr)

    def test_web_check_fails_when_the_binary_does_not_start(self):
        r = self.script("check-web", self.pack("#!/bin/sh\nexit 3\n"))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("did not start", r.stderr)

    def test_web_check_handles_many_scripts_without_sigpipe(self):
        many = (INDEX + "\n") * 4000
        self.ok("check-web", self.pack(FAKE_HIVED % {"/": many, "/assets/index-a1.js": "app"}))


class ReleaseWorkflow(unittest.TestCase):
    def setUp(self):
        self.text = WORKFLOW.read_text()

    def test_actions_are_pinned_and_nothing_is_cached(self):
        uses = re.findall(r"uses: (.+)", self.text)
        self.assertTrue(uses)
        for line in uses:
            self.assertRegex(line, r"^actions/[\w-]+@[0-9a-f]{40} # v\d+\.\d+\.\d+$")
        self.assertNotIn("actions/cache", self.text)
        self.assertIn("package-manager-cache: false", self.text)

    def test_only_tags_and_manual_runs_start_it_and_only_publish_may_write(self):
        self.assertNotIn("pull_request", self.text)
        self.assertNotIn("branches:", self.text)
        self.assertNotIn("secrets.", self.text)
        build, publish = self.text.split("\n  publish:\n")
        self.assertNotIn("write", build)
        self.assertIn("if: github.event_name == 'push'", publish)
        self.assertEqual(publish.count("contents: write"), 1)

    def test_build_embeds_the_web_app_and_its_check_always_counts(self):
        build, _ = self.text.split("\n  publish:\n")
        self.assertIn("cargo build --release --locked -p hived --features embed-web", build)
        self.assertLess(build.index("npm run build"), build.index("cargo build"))
        self.assertNotIn("continue-on-error", self.text)
        self.assertIn("release-assets.sh check-web", build)

    def test_no_expression_inside_a_shell_line(self):
        for block in re.findall(r"\n( +)(?:- )?run: (.*(?:\n\1 +.*|\n(?=\n))*)", self.text):
            self.assertNotIn("${{", block[1])

    def test_concurrency_serializes_same_ref(self):
        self.assertRegex(
            self.text,
            r"(?m)^concurrency:\n  group: release-\$\{\{ github\.ref \}\}\n  cancel-in-progress: false$",
        )

    def test_publish_isolates_and_verifies_artifacts(self):
        self.assertNotIn("merge-multiple: true", self.text)
        self.assertNotIn("path: dist/\n", self.text)
        self.assertIn("path: dist/manifest.json", self.text)
        self.assertIn("dist/hived-*-${{ matrix.arch }}-linux.tar.gz.sha256", self.text)
        _, publish = self.text.split("\n  publish:\n")
        self.assertIn("dist/manifest/manifest.json", publish)
        self.assertIn("jq -e", publish)
        self.assertIn("sha256sum --check --strict", publish)

    def test_publish_refuses_public_release_and_checks_tag_sha(self):
        _, publish = self.text.split("\n  publish:\n")
        self.assertIn("git/ref/tags/$TAG", publish)
        self.assertIn("GITHUB_SHA", publish)
        self.assertIn("already public", publish)
        self.assertIn("gh release delete", publish)
        self.assertNotIn("2>/dev/null", publish)


if __name__ == "__main__":
    unittest.main()
