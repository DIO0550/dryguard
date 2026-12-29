"""同じタグの Release があれば未添付の配布物だけを追加する。"""

import hashlib
import json
import os
import re
import subprocess
from pathlib import Path


def missing_files(archive: Path, assets: dict) -> list[Path]:
    checksum = archive.with_name(archive.name + ".sha256")
    pair = [archive, checksum]
    missing = [path for path in pair if path.name not in assets]
    for path in pair:
        if path.name in assets:
            state = assets[path.name]["state"]
            if state != "uploaded":
                raise ValueError(f"Incomplete release asset: {path.name} ({state})")
    if len(missing) != 1:
        return missing

    # 再ビルドで圧縮時刻などが変わる。既存の片方を基準に組を揃える。
    existing = checksum if archive in missing else archive
    digest = assets[existing.name].get("digest")
    if not digest or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise ValueError(f"Cannot verify SHA-256 digest for {existing.name}")
    if existing == archive:
        checksum.write_bytes(f"{digest[7:]}  {archive.name}\n".encode("ascii"))
    elif digest != "sha256:" + hashlib.sha256(checksum.read_bytes()).hexdigest():
        raise ValueError(f"Checksum mismatch: {checksum.name} does not match this build")
    return missing


def release_assets(tag: str, pages: list) -> dict | None:
    if not pages or not all(isinstance(page, list) for page in pages):
        raise ValueError("Invalid release list")
    releases = []
    for page in pages:
        for release in page:
            if not isinstance(release["tag_name"], str):
                raise ValueError("Invalid tag name")
            if release["tag_name"] == tag:
                releases.append(release)
    if not releases:
        return None
    if len(releases) > 1:
        raise ValueError(f"Multiple releases for {tag}")

    assets = releases[0]["assets"]
    if not isinstance(assets, list):
        raise ValueError("Invalid release assets")
    return {asset["name"]: asset for asset in assets}


def publish(tag: str, dist: Path, read_pages, write) -> None:
    assets = release_assets(tag, read_pages())
    files = sorted(dist.iterdir())
    if assets is None:
        write(["gh", "release", "create", tag, *map(str, files), "--verify-tag", "--generate-notes"])
        return

    archives = [path for path in files if path.name.endswith((".tar.gz", ".zip"))]
    pending = [path for archive in archives for path in missing_files(archive, assets)]
    if not pending:
        print("All release assets are already uploaded.")
        return

    # 同名アーカイブの追加が競合したとき、検証ファイルだけが残るのを防ぐ。
    upload = ["gh", "release", "upload", tag]
    missing_archives = [path for path in archives if path in pending]
    if missing_archives:
        write([*upload, *map(str, missing_archives)])
        assets = release_assets(tag, read_pages())
        if assets is None or any(path.name not in assets for path in archives):
            raise ValueError(f"Expected archives not found after upload to {tag}")
        pending = [path for archive in archives for path in missing_files(archive, assets)]
    if pending:
        write([*upload, *map(str, pending)])


def read_pages() -> list:
    # 一覧なら下書きも含まれる。API エラーは未作成と区別して停止する。
    return json.loads(subprocess.check_output([
        "gh", "api", "--paginate", "--slurp", "repos/{owner}/{repo}/releases?per_page=100",
    ]))


if __name__ == "__main__":
    publish(os.environ["RELEASE_TAG"], Path("release"), read_pages, subprocess.check_call)
