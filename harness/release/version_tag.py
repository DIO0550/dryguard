"""main への push 前後で CLI の版が変わったら、そのコミットにタグを付ける。"""

import re
import subprocess
import sys
import tomllib


def version_at(commit: str) -> str:
    manifest = subprocess.check_output(["git", "show", f"{commit}:Cargo.toml"])
    return tomllib.loads(manifest.decode("utf-8"))["package"]["version"]


def tag_version(before: str, after: str) -> str | None:
    if before == "0" * 40:
        return None
    version = version_at(after)
    if version == version_at(before):
        return None
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", version):
        raise ValueError(f"Expected a stable X.Y.Z version, got {version!r}")

    tag = f"v{version}"
    ref = f"refs/tags/{tag}"
    # 注釈付きタグではタグオブジェクトではなく参照先のコミットを照合する。
    peeled = ref + "^{}"
    output = subprocess.check_output(["git", "ls-remote", "--tags", "origin", ref, peeled], text=True)
    refs = {name: sha for sha, name in (line.split() for line in output.splitlines())}
    if ref not in refs:
        subprocess.run(["git", "push", "origin", f"{after}:{ref}"], check=True)
    elif refs.get(peeled, refs[ref]) != after:
        raise ValueError(f"{tag} already points to a different commit")
    return tag


if __name__ == "__main__":
    tag = tag_version(sys.argv[1], sys.argv[2])
    if tag:
        print(f"tag={tag}")
