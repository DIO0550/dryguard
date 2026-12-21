"""ジョブが参照できる実行ファイルと、失敗時の PATH を確認する。"""

import hashlib
import io
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
import warnings
import zipfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "harness/release"))
from package import package


class SetupTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="setup dryguard ")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.path = self.root / "github_path"
        self.path.write_bytes(b"existing\n")
        self.assets = self.root / "download/v1.2.3"

    def archive(self, target, binary="dryguard"):
        source = self.root / binary
        source.write_bytes(b"selected version")
        return package(source, ROOT / "LICENSE", target, self.assets)

    def run_setup(self, system="Linux", arch="X64", version="v1.2.3"):
        env = dict(os.environ, RUNNER_OS=system, RUNNER_ARCH=arch,
                   RUNNER_TEMP=str(self.root), GITHUB_PATH=str(self.path),
                   DRYGUARD_VERSION=version, DRYGUARD_RELEASE_DIR=str(self.root))
        return subprocess.run([sys.executable, "-I", ROOT / "harness/setup/install.py"],
                              env=env, capture_output=True, text=True)

    def test_selects_the_requested_version_for_each_runner(self):
        for system, arch, target in [
            ("Linux", "X64", "x86_64-unknown-linux-gnu"),
            ("Linux", "ARM64", "aarch64-unknown-linux-gnu"),
            ("macOS", "X64", "x86_64-apple-darwin"),
            ("macOS", "ARM64", "aarch64-apple-darwin"),
            ("Windows", "X64", "x86_64-pc-windows-msvc"),
        ]:
            with self.subTest(target=target):
                binary = "dryguard.exe" if system == "Windows" else "dryguard"
                archive = self.archive(target, binary)
                result = self.run_setup(system, arch)
                self.assertEqual(result.returncode, 0, result.stderr)
                installed = Path(self.path.read_text().splitlines()[-1]) / binary
                self.assertEqual(installed.read_bytes(), b"selected version")
                if os.name != "nt":
                    self.assertTrue(os.access(installed, os.X_OK))
                archive.unlink()

    def assert_rejected(self, reason, **kwargs):
        result = self.run_setup(**kwargs)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(reason, result.stderr)
        self.assertEqual(self.path.read_bytes(), b"existing\n")

    def test_version_is_required_and_cannot_change_the_path(self):
        for value in ("", "latest", "v1.2", "../v1.2.3", "v1.2.3\n"):
            with self.subTest(version=value):
                self.assert_rejected("version", version=value)

    def test_unsupported_runner_does_not_fall_back(self):
        self.assert_rejected("Unsupported", system="Windows", arch="ARM64")

    def test_missing_version_does_not_fall_back(self):
        self.archive("x86_64-unknown-linux-gnu")
        self.assert_rejected("v9.9.9", version="v9.9.9")

    def test_corruption_and_invalid_checksum_leave_path_unchanged(self):
        archive = self.archive("x86_64-unknown-linux-gnu")
        checksum = Path(f"{archive}.sha256")
        valid = checksum.read_bytes()
        for content in (b"", valid * 2, valid.replace(b"dryguard", b"other")):
            checksum.write_bytes(content)
            self.assert_rejected("SHA-256")
        checksum.write_bytes(valid)
        archive.write_bytes(b"changed")
        self.assert_rejected("SHA-256")

    def test_unexpected_or_empty_executable_is_rejected(self):
        self.archive("x86_64-unknown-linux-gnu", "other")
        self.assert_rejected("executable")
        source = self.root / "dryguard"
        source.touch()
        package(source, ROOT / "LICENSE", "x86_64-unknown-linux-gnu", self.assets)
        self.assert_rejected("executable")

    def test_links_and_duplicate_names_are_rejected_with_valid_checksums(self):
        tar = self.archive("x86_64-unknown-linux-gnu")
        zipped = self.archive("x86_64-pc-windows-msvc", "dryguard.exe")
        for link in (True, False):
            with tarfile.open(tar, "w:gz") as archive:
                entry = tarfile.TarInfo("dryguard")
                if link:
                    entry.type = tarfile.SYMTYPE
                    entry.linkname = "outside"
                    archive.addfile(entry)
                else:
                    entry.size = 1
                    for _ in range(2):
                        archive.addfile(entry, io.BytesIO(b"x"))
            with zipfile.ZipFile(zipped, "w") as archive, warnings.catch_warnings():
                warnings.simplefilter("ignore", UserWarning)
                if link:
                    entry = zipfile.ZipInfo("dryguard.exe")
                    entry.external_attr = 0o120777 << 16
                    archive.writestr(entry, "outside")
                else:
                    for _ in range(2):
                        archive.writestr("dryguard.exe", b"x")
            for path, system in [(tar, "Linux"), (zipped, "Windows")]:
                with self.subTest(link=link, system=system):
                    digest = hashlib.sha256(path.read_bytes()).hexdigest()
                    Path(f"{path}.sha256").write_bytes(f"{digest}  {path.name}\n".encode())
                    self.assert_rejected("executable", system=system)
