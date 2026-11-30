"""公開するアーカイブの中身と検証ファイルを読む。"""

import hashlib
import os
import tarfile
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from package import package


def license_in(root: Path) -> Path:
    path = root / "LICENSE"
    path.write_bytes(b"License text")
    return path


class PackageTest(unittest.TestCase):
    def test_unix_tar_has_the_binary_and_keeps_it_executable(self) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "dryguard"
            binary.write_bytes(b"Unix binary")
            binary.chmod(0o755)

            archive = package(binary, license_in(root), "aarch64-apple-darwin", root / "dist")

            self.assertEqual(archive.name, "dryguard-aarch64-apple-darwin.tar.gz")
            with tarfile.open(archive) as compressed:
                self.assertEqual(compressed.getnames(), ["dryguard", "LICENSE"])
                self.assertEqual(compressed.extractfile("dryguard").read(), b"Unix binary")
                self.assertEqual(compressed.extractfile("LICENSE").read(), b"License text")
                # Windows には Unix の実行ビットが無い。
                if os.name != "nt":
                    self.assertTrue(compressed.getmember("dryguard").mode & 0o100)

    def test_windows_zip_has_the_exe_at_its_root(self) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "dryguard.exe"
            binary.write_bytes(b"Windows binary")

            archive = package(binary, license_in(root), "x86_64-pc-windows-msvc", root / "dist")

            self.assertEqual(archive.name, "dryguard-x86_64-pc-windows-msvc.zip")
            with ZipFile(archive) as compressed:
                self.assertEqual(compressed.namelist(), ["dryguard.exe", "LICENSE"])
                self.assertEqual(compressed.read("dryguard.exe"), b"Windows binary")
                self.assertEqual(compressed.read("LICENSE"), b"License text")

    def test_checksum_names_and_matches_the_archive(self) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "dryguard"
            binary.write_bytes(b"Linux binary")

            archive = package(binary, license_in(root), "x86_64-unknown-linux-gnu", root / "dist")

            expected = hashlib.sha256(archive.read_bytes()).hexdigest()
            self.assertEqual(
                archive.with_name(archive.name + ".sha256").read_bytes(),
                f"{expected}  {archive.name}\n".encode("ascii"),
            )
