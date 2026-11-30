"""配布アーカイブと、利用者が照合する SHA-256 を作る。"""

import argparse
import hashlib
import tarfile
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile


def package(binary: Path, license_file: Path, target: str, output: Path) -> Path:
    output.mkdir(parents=True, exist_ok=True)
    base = f"dryguard-{target}"
    if binary.suffix == ".exe":
        archive = output / f"{base}.zip"
        with ZipFile(archive, "w", compression=ZIP_DEFLATED) as compressed:
            compressed.write(binary, arcname=binary.name)
            compressed.write(license_file, arcname="LICENSE")
    else:
        archive = output / f"{base}.tar.gz"
        with tarfile.open(archive, "w:gz") as compressed:
            compressed.add(binary, arcname=binary.name)
            compressed.add(license_file, arcname="LICENSE")

    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    archive.with_name(f"{archive.name}.sha256").write_text(
        f"{digest}  {archive.name}\n", encoding="ascii", newline="\n"
    )
    return archive


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("license_file", type=Path)
    parser.add_argument("target")
    parser.add_argument("output", type=Path)
    options = parser.parse_args()
    print(package(options.binary, options.license_file, options.target, options.output))
