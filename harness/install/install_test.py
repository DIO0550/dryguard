"""公開や通信を行わず、実際の配布形式でインストールを検証する。"""

import hashlib
import io
import os
from pathlib import Path
import platform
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

WINDOWS = os.name == "nt"
TARGET = {
    ("Linux", "x86_64"): "x86_64-unknown-linux-gnu",
    ("Linux", "aarch64"): "aarch64-unknown-linux-gnu",
    ("Darwin", "x86_64"): "x86_64-apple-darwin",
    ("Darwin", "arm64"): "aarch64-apple-darwin",
    ("Windows", "AMD64"): "x86_64-pc-windows-msvc",
}[platform.system(), platform.machine()]


class InstallerTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="dryguard install ")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.source = self.root / ("dryguard.exe" if WINDOWS else "dryguard")
        self.dest = self.root / "my bin" / self.source.name
        self.source.write_bytes(b"latest")
        self.latest = package(self.source, ROOT / "LICENSE", TARGET, self.root / "latest/download")
        self.checksum = Path(f"{self.latest}.sha256")
        self.source.write_bytes(b"pinned")
        package(self.source, ROOT / "LICENSE", TARGET, self.root / "download/v1.2.3")

    def install(self, version=None, *, env=None):
        if WINDOWS:
            command = ["pwsh", "-NoProfile", "-File", ROOT / "install.ps1",
                       "-BinDir", self.dest.parent, "-ReleaseDir", self.root]
            if version is not None:
                command.extend(["-Version", version])
        else:
            command = ["sh", ROOT / "install.sh", "--bin-dir", self.dest.parent,
                       "--release-dir", self.root]
            if version is not None:
                command.extend(["--version", version])
        return subprocess.run(command, capture_output=True, text=True, env=env)

    @unittest.skipUnless(platform.system() == "Linux", "Linux の libc 判定を検証する")
    def test_non_glibc_linux_is_rejected_before_creating_the_destination(self):
        # 配布対象の Linux と同じ CPU で、libc の判定結果だけを切り替える。
        probe = self.root / "getconf"
        env = dict(os.environ, PATH=f"{self.root}{os.pathsep}{os.environ['PATH']}")
        for response in ("echo musl", "exit 1"):
            with self.subTest(response=response):
                probe.write_text(f"#!/bin/sh\n{response}\n")
                probe.chmod(0o755)
                result = self.install(env=env)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("glibc", result.stderr)
                self.assertFalse(self.dest.parent.exists())

    def test_latest_install_and_pinned_update(self):
        for version, expected in [(None, b"latest"), ("v1.2.3", b"pinned")]:
            result = self.install(version)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.dest.read_bytes(), expected)
            self.assertTrue(os.access(self.dest, os.X_OK))
            self.assertEqual(list(self.dest.parent.iterdir()), [self.dest])

    def assert_preserved(self, version=None):
        self.dest.parent.mkdir(exist_ok=True)
        self.dest.write_bytes(b"previous")
        result = self.install(version)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.dest.read_bytes(), b"previous")
        self.assertEqual(list(self.dest.parent.iterdir()), [self.dest])

    def test_missing_or_invalid_tag_never_selects_latest(self):
        for version in ("v9.9.9", "../latest/download", "V1.2.3", "v1.2.3\n"):
            self.assert_preserved(version)

    def test_archive_corruption_preserves_previous_version(self):
        self.latest.write_bytes((self.root / "download/v1.2.3" / self.latest.name).read_bytes())
        self.assert_preserved()

    def test_checksum_must_be_one_line_naming_the_expected_file(self):
        valid = self.checksum.read_bytes()
        for data in (b"", valid * 2, valid.replace(b"dryguard", b"other")):
            self.checksum.write_bytes(data)
            self.assert_preserved()
        self.checksum.unlink()
        self.assert_preserved()

    def test_duplicate_executables_are_rejected_even_with_matching_checksum(self):
        if WINDOWS:
            with zipfile.ZipFile(self.latest, "w") as archive, warnings.catch_warnings():
                warnings.simplefilter("ignore", UserWarning)
                for _ in range(2):
                    archive.writestr(self.source.name, b"x")
        else:
            with tarfile.open(self.latest, "w:gz") as archive:
                for _ in range(2):
                    info = tarfile.TarInfo(self.source.name)
                    info.size = 1
                    archive.addfile(info, io.BytesIO(b"x"))
        digest = hashlib.sha256(self.latest.read_bytes()).hexdigest()
        self.checksum.write_bytes(f"{digest}  {self.latest.name}\n".encode())
        self.assert_preserved()

    def test_empty_executable_is_not_installed(self):
        self.source.write_bytes(b"")
        package(self.source, ROOT / "LICENSE", TARGET, self.latest.parent)
        self.assert_preserved()

    @unittest.skipIf(WINDOWS, "Creating symlinks on Windows requires extra privileges")
    def test_existing_symlink_is_preserved(self):
        self.dest.parent.mkdir()
        self.dest.symlink_to(self.source)
        self.assertNotEqual(self.install().returncode, 0)
        self.assertTrue(self.dest.is_symlink())
        self.assertEqual(self.source.read_bytes(), b"pinned")

    @unittest.skipIf(WINDOWS, "Checks physical path resolution in the shell installer")
    def test_parent_component_after_symlink_uses_physical_directory(self):
        actual = self.root / "actual"
        (actual / "sub").mkdir(parents=True)
        link = self.root / "link"
        link.symlink_to(actual / "sub", target_is_directory=True)
        self.dest = link / ".." / "bin" / self.source.name
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        binary = actual / "bin" / self.source.name
        self.assertEqual(binary.read_bytes(), b"latest")
        self.assertEqual(list(binary.parent.iterdir()), [binary])
        self.assertFalse((self.root / "bin").exists())

    def test_directory_is_not_treated_as_destination_for_a_move(self):
        self.dest.mkdir(parents=True)
        self.assertNotEqual(self.install().returncode, 0)
        self.assertEqual(list(self.dest.iterdir()), [])
