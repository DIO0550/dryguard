"""ローカルの bare リポジトリで main の版変更とタグの再実行を確認する。"""

import subprocess
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

SCRIPT = Path(__file__).with_name("version_tag.py").resolve()


class VersionTagTest(unittest.TestCase):
    def setUp(self) -> None:
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Release Test")
        self.git("config", "user.email", "test@example.invalid")
        self.git("init", "-q", "--bare", "remote.git")
        self.git("remote", "add", "origin", "./remote.git")
        self.before = self.commit("0.1.0")

    def git(self, *args: str) -> str:
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def commit(self, version: str, dependency: str = "1") -> str:
        (self.root / "Cargo.toml").write_text(
            f'[package]\nname = "dryguard"\nversion = "{version}"\n'
            f'[dependencies]\nexample = {{ version = "{dependency}" }}\n', encoding="utf-8"
        )
        self.git("add", "Cargo.toml")
        self.git("commit", "-qm", "change manifest")
        return self.git("rev-parse", "HEAD")

    def run_tag(self, after: str) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, SCRIPT, self.before, after], cwd=self.root,
                              capture_output=True, text=True)

    def test_dependency_change_does_not_tag_current_version(self) -> None:
        result = self.run_tag(self.commit("0.1.0", "2"))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "")
        self.assertEqual(self.git("ls-remote", "--tags", "origin"), "")

    def test_multi_commit_push_and_rerun_tag_the_event_commit(self) -> None:
        self.commit("0.2.0")
        after = self.commit("0.2.0", "2")
        self.commit("0.3.0")
        for _ in range(2):
            result = self.run_tag(after)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.strip(), "tag=v0.2.0")
            self.assertEqual(self.git("ls-remote", "--tags", "origin"), f"{after}\trefs/tags/v0.2.0")

    def test_annotated_tag_on_same_commit_keeps_its_annotation(self) -> None:
        after = self.commit("0.2.0")
        self.git("tag", "-a", "v0.2.0", "-m", "manual")
        self.git("push", "-q", "origin", "refs/tags/v0.2.0")
        original = self.git("ls-remote", "--tags", "origin")
        result = self.run_tag(after)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "tag=v0.2.0")
        self.assertEqual(self.git("ls-remote", "--tags", "origin"), original)

    def test_other_commit_is_never_retagged(self) -> None:
        self.git("push", "-q", "origin", "HEAD:refs/tags/v0.2.0")
        result = self.run_tag(self.commit("0.2.0"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("v0.2.0", result.stderr)
        self.assertEqual(self.git("ls-remote", "--tags", "origin"), f"{self.before}\trefs/tags/v0.2.0")

    def test_initial_push_does_not_publish_an_existing_version(self) -> None:
        self.before = "0" * 40
        result = self.run_tag(self.git("rev-parse", "HEAD"))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "")
        self.assertEqual(self.git("ls-remote", "--tags", "origin"), "")

    def test_unreadable_previous_commit_stops_tagging(self) -> None:
        self.before = "1" * 40
        result = self.run_tag(self.commit("0.2.0"))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.git("ls-remote", "--tags", "origin"), "")

    def test_failed_push_does_not_signal_a_release(self) -> None:
        self.git("remote", "set-url", "--push", "origin", "./missing.git")
        result = self.run_tag(self.commit("0.2.0"))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout.strip(), "")
        self.assertEqual(self.git("ls-remote", "--tags", "origin"), "")

    def test_leading_zeros_are_rejected(self) -> None:
        result = self.run_tag(self.commit("0.02.0"))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.git("ls-remote", "--tags", "origin"), "")

    def test_invalid_version_cannot_create_a_tag(self) -> None:
        result = self.run_tag(self.commit("0.2.0/other"))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.git("ls-remote", "--tags", "origin"), "")
