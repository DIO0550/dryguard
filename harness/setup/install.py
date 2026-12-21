"""Install one release into this GitHub Actions job. Uses only the standard library."""

import hashlib
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tarfile
import tempfile
from urllib.request import urlopen
import zipfile

RELEASES = "https://github.com/DIO0550/dryguard/releases"
TARGETS = {
    ("Linux", "X64"): "x86_64-unknown-linux-gnu",
    ("Linux", "ARM64"): "aarch64-unknown-linux-gnu",
    ("macOS", "X64"): "x86_64-apple-darwin",
    ("macOS", "ARM64"): "aarch64-apple-darwin",
    ("Windows", "X64"): "x86_64-pc-windows-msvc",
}


def download(url, path):
    with urlopen(url, timeout=60) as response, path.open("xb") as output:
        if url.startswith("https://") and not response.url.startswith("https://"):
            raise ValueError("Insecure release redirect")
        shutil.copyfileobj(response, output)


def verify(archive, checksum):
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if checksum.read_bytes() != f"{digest}  {archive.name}\n".encode("ascii"):
        raise ValueError(f"SHA-256 verification failed for {archive.name}")


def extract_executable(archive, binary):
    # Read only the named member. Never extract archive paths into the runner.
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as package:
            files = [entry for entry in package.infolist() if entry.filename == binary.name]
            if len(files) != 1 or stat.S_IFMT(files[0].external_attr >> 16) not in (0, stat.S_IFREG):
                raise ValueError("Expected one regular executable")
            with package.open(files[0]) as source, binary.open("xb") as output:
                shutil.copyfileobj(source, output)
    else:
        with tarfile.open(archive, "r:gz") as package:
            files = [entry for entry in package if entry.name == binary.name]
            if len(files) != 1 or not files[0].isfile():
                raise ValueError("Expected one regular executable")
            with package.extractfile(files[0]) as source, binary.open("xb") as output:
                shutil.copyfileobj(source, output)
    if not binary.stat().st_size:
        raise ValueError("Empty dryguard executable")
    binary.chmod(0o755)


def install():
    version = os.environ["DRYGUARD_VERSION"]
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Set version to an exact release tag (vX.Y.Z)")
    runner = os.environ["RUNNER_OS"], os.environ["RUNNER_ARCH"]
    if runner not in TARGETS:
        raise ValueError(f"Unsupported runner: {runner}")
    windows = runner[0] == "Windows"
    suffix = "zip" if windows else "tar.gz"
    mirror = os.environ.get("DRYGUARD_RELEASE_DIR")
    releases = Path(mirror).resolve().as_uri() if mirror else RELEASES
    base = f"{releases}/download/{version}"
    temp = os.environ["RUNNER_TEMP"]
    with tempfile.TemporaryDirectory(dir=temp) as staging:
        archive = Path(staging) / f"dryguard-{TARGETS[runner]}.{suffix}"
        checksum = Path(f"{archive}.sha256")
        download(f"{base}/{archive.name}", archive)
        download(f"{base}/{checksum.name}", checksum)
        verify(archive, checksum)
        binary = Path(staging) / ("dryguard.exe" if windows else "dryguard")
        extract_executable(archive, binary)
        destination = Path(tempfile.mkdtemp(prefix="dryguard-", dir=temp))
        binary.replace(destination / binary.name)
    with open(os.environ["GITHUB_PATH"], "a", encoding="utf-8") as path:
        print(destination, file=path)
    print(f"Installed dryguard {version} for {TARGETS[runner]}")


if __name__ == "__main__":
    try:
        install()
    except (OSError, ValueError, tarfile.TarError, zipfile.BadZipFile) as error:
        sys.exit(f"Cannot install dryguard: {error}")
