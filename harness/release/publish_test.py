"""同じタグへの再実行で、既存の添付と検証ファイルを保持する。"""

import hashlib
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from package import package
from publish import release_command


def uploaded(path: Path) -> dict:
    return {
        "name": path.name,
        "state": "uploaded",
        "digest": "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest(),
    }


class PublishTest(unittest.TestCase):
    def setUp(self) -> None:
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        binary = root / "dryguard"
        binary.write_bytes(b"binary")
        license_file = root / "LICENSE"
        license_file.write_bytes(b"license")
        self.dist = root / "dist"
        self.archive = package(binary, license_file, "x86_64-apple-darwin", self.dist)
        self.checksum = self.archive.with_name(self.archive.name + ".sha256")

    def existing(self, *assets: dict) -> list[str]:
        return release_command("v1", self.dist, [[{"tag_name": "v1", "assets": list(assets)}]])

    def test_invalid_page_does_not_allow_creation(self) -> None:
        for pages in [[], [{}], [None], [[{"tag_name": None}]]]:
            with self.subTest(pages=pages), self.assertRaisesRegex(ValueError, "Invalid"):
                release_command("v1", self.dist, pages)

    def test_empty_release_list_allows_creation(self) -> None:
        command = release_command("v1", self.dist, [[]])
        self.assertEqual(command[:4], ["gh", "release", "create", "v1"])

    def test_other_tag_does_not_prevent_creation_with_notes(self) -> None:
        command = release_command("v1", self.dist, [[{"tag_name": "v10"}]])
        self.assertEqual(command, [
            "gh", "release", "create", "v1", str(self.archive), str(self.checksum),
            "--verify-tag", "--generate-notes",
        ])

    def test_empty_draft_on_next_page_gets_files_without_publishing(self) -> None:
        pages = [[{"tag_name": "v2"}], [{"tag_name": "v1", "draft": True, "assets": []}]]
        self.assertEqual(release_command("v1", self.dist, pages), [
            "gh", "release", "upload", "v1", str(self.archive), str(self.checksum),
        ])

    def test_only_missing_pair_is_uploaded(self) -> None:
        archive = self.dist / "dryguard-windows.zip"
        archive.write_bytes(b"zip")
        checksum = archive.with_suffix(".zip.sha256")
        checksum.write_bytes(b"checksum")
        command = self.existing(uploaded(self.archive), uploaded(self.checksum))
        self.assertEqual(command, ["gh", "release", "upload", "v1", str(archive), str(checksum)])

    def test_complete_release_needs_no_write_even_after_rebuild(self) -> None:
        assets = [uploaded(self.archive), uploaded(self.checksum), {"name": "manual.pdf"}]
        self.archive.write_bytes(b"rebuilt")
        self.assertEqual(self.existing(*assets), [])

    def test_checksum_uses_published_archive_even_after_rebuild(self) -> None:
        asset = uploaded(self.archive)
        expected = self.checksum.read_bytes()
        self.archive.write_bytes(b"rebuilt")
        self.checksum.write_bytes(b"checksum from rebuild")
        self.assertEqual(self.existing(asset), ["gh", "release", "upload", "v1", str(self.checksum)])
        self.assertEqual(self.checksum.read_bytes(), expected)

    def test_matching_checksum_allows_archive_upload(self) -> None:
        self.assertEqual(self.existing(uploaded(self.checksum)),
                         ["gh", "release", "upload", "v1", str(self.archive)])

    def test_conflicting_checksum_blocks_archive_upload(self) -> None:
        asset = uploaded(self.checksum)
        self.checksum.write_bytes(b"checksum from rebuild")
        with self.assertRaisesRegex(ValueError, "mismatch"):
            self.existing(asset)

    def test_missing_or_invalid_digest_blocks_partial_upload(self) -> None:
        for digest in [None, "sha256:123", "md5:" + "a" * 64]:
            with self.subTest(digest=digest), self.assertRaisesRegex(ValueError, "digest"):
                self.existing({**uploaded(self.archive), "digest": digest})

    def test_incomplete_upload_is_not_skipped(self) -> None:
        with self.assertRaisesRegex(ValueError, "starter"):
            self.existing({**uploaded(self.archive), "state": "starter"}, uploaded(self.checksum))

    def test_ambiguous_tag_cannot_select_a_release(self) -> None:
        with self.assertRaisesRegex(ValueError, "Multiple"):
            release_command("v1", self.dist, [[{"tag_name": "v1"}, {"tag_name": "v1"}]])
