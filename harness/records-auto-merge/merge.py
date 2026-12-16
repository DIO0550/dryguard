"""既定ブランチから実行する。PR から受け取るのは GitHub のメタデータだけ。"""

import json
import os
import re
import subprocess
from pathlib import Path

WORKFLOWS = {"rust.yml", "pr-body.yml"}
RECORD = re.compile(r"harness/records/pr-([1-9][0-9]*)\.md")

REVIEW = """
query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      headRefOid baseRefName isDraft state reviewDecision
      latestReviews(first: 100) {
        nodes { state }
        pageInfo { hasNextPage }
      }
      reviewThreads(first: 100) {
        nodes { isResolved }
        pageInfo { hasNextPage }
      }
      commits(last: 1) {
        nodes { commit { statusCheckRollup { state } } }
      }
    }
  }
}
"""


def candidate(repo, run):
    pulls = run["pull_requests"]
    if (run["event"] != "pull_request" or run["conclusion"] != "success"
            or run["head_repository"]["full_name"] != repo or len(pulls) != 1):
        return None
    return pulls[0]["number"]


def record_number(repo, pr, sha, files):
    if (pr["state"] != "open" or pr["draft"] or pr["user"]["login"] != repo.split("/")[0]
            or pr["base"]["repo"]["full_name"] != repo or pr["base"]["ref"] != "main"
            or pr["head"]["repo"]["full_name"] != repo or pr["head"]["sha"] != sha
            or pr["changed_files"] != 1 or len(files) != 1 or files[0]["status"] != "added"):
        return None
    match = RECORD.fullmatch(files[0]["filename"])
    return int(match[1]) if match else None


def implementation_record(original_files, tree, filename):
    if not any(not f["filename"].startswith("harness/records/") for f in original_files):
        return False
    return not tree["truncated"] and any(
        item["path"] == filename and item["mode"] == "100644" for item in tree["tree"]
    )


def checks_passed(runs, number, sha):
    # GitHub は新しい実行を先に返す。過去の成功で再実行中の検査を代用しない。
    latest = {}
    for run in sorted(runs, key=lambda item: item["id"], reverse=True):
        if run["head_sha"] != sha or run["event"] != "pull_request":
            continue
        if not any(pr["number"] == number for pr in run["pull_requests"]):
            continue
        latest.setdefault(run["path"], run["conclusion"])
    return all(latest.get(f".github/workflows/{name}") == "success" for name in WORKFLOWS)


def ready(pr, sha):
    reviews = pr["latestReviews"]
    threads = pr["reviewThreads"]
    rollup = pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]
    return (pr["headRefOid"] == sha and pr["baseRefName"] == "main"
            and pr["state"] == "OPEN" and not pr["isDraft"]
            and pr["reviewDecision"] in (None, "APPROVED")
            and not reviews["pageInfo"]["hasNextPage"]
            and all(r["state"] != "CHANGES_REQUESTED" for r in reviews["nodes"])
            and not threads["pageInfo"]["hasNextPage"]
            and all(thread["isResolved"] for thread in threads["nodes"])
            and rollup is not None and rollup["state"] == "SUCCESS")


def api(endpoint, *args):
    return json.loads(subprocess.check_output(["gh", "api", endpoint, *args]))


def main():
    repo = os.environ["GITHUB_REPOSITORY"]
    run = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["workflow_run"]
    number = candidate(repo, run)
    if number is None:
        return
    sha = run["head_sha"]
    root = f"repos/{repo}"
    pull = f"{root}/pulls/{number}"
    pr = api(pull)
    if pr["changed_files"] != 1:
        return
    files = api(f"{pull}/files")
    source = record_number(repo, pr, sha, files)
    if source in (None, 1, 66):
        return

    original = api(f"{root}/pulls/{source}")
    if not original["merged"] or original["base"]["ref"] != "main":
        return
    original_files = api(f"{root}/pulls/{source}/files?per_page=100")
    tree = api(f"{root}/git/trees/{sha}?recursive=1")
    if not implementation_record(original_files, tree, files[0]["filename"]):
        return
    runs = api(f"{root}/actions/runs?event=pull_request&head_sha={sha}&per_page=100")
    if not checks_passed(runs["workflow_runs"], number, sha):
        return
    owner, name = repo.split("/")
    review = api("graphql", "-f", f"query={REVIEW}", "-f", f"owner={owner}",
                 "-f", f"repo={name}", "-F", f"number={number}")
    if not ready(review["data"]["repository"]["pullRequest"], sha):
        return

    # 検査後に push されていれば GitHub 側で拒否する。保護ルールは迂回しない。
    result = api(f"{pull}/merge", "--method", "PUT", "-f", f"sha={sha}", "-f", "merge_method=merge")
    if not result["merged"]:
        raise SystemExit(result["message"])
    print(f"Merged #{number} at {sha}")


if __name__ == "__main__":
    main()
