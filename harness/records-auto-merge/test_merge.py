import unittest

from merge import candidate, checks_passed, implementation_record, ready, record_number

REPO = "owner/project"
SHA = "a" * 40


def run(path="rust.yml", **changes):
    return dict({
        "id": 1, "path": ".github/workflows/" + path, "event": "pull_request",
        "conclusion": "success", "head_repository": {"full_name": REPO},
        "pull_requests": [{"number": 20}], "head_sha": SHA,
    }, **changes)


def pull():
    return {
        "state": "open", "draft": False, "user": {"login": "owner"},
        "base": {"repo": {"full_name": REPO}, "ref": "main"},
        "head": {"repo": {"full_name": REPO}, "sha": SHA}, "changed_files": 1,
    }


def review():
    return {
        "headRefOid": SHA, "baseRefName": "main", "state": "OPEN", "isDraft": False,
        "reviewDecision": None,
        "latestReviews": {"pageInfo": {"hasNextPage": False}, "nodes": []},
        "reviewThreads": {"pageInfo": {"hasNextPage": False}, "nodes": [{"isResolved": True}]},
        "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "SUCCESS"}}}]},
    }


class Eligibility(unittest.TestCase):
    def test_only_one_same_repo_pull_request(self):
        self.assertEqual(candidate(REPO, run()), 20)
        for event in [run(event="push"), run(conclusion="failure"), run(pull_requests=[]),
                      run(head_repository={"full_name": "fork/project"}),
                      run(pull_requests=[{"number": 20}, {"number": 21}])]:
            self.assertIsNone(candidate(REPO, event))

    def test_only_owner_adds_one_new_record_to_main(self):
        file = {"filename": "harness/records/pr-19.md", "status": "added"}
        self.assertEqual(record_number(REPO, pull(), SHA, [file]), 19)
        for change in [dict(draft=True), dict(changed_files=2), dict(user={"login": "other"}),
                       dict(state="closed"), dict(base=dict(pull()["base"], ref="dev")),
                       dict(head=dict(pull()["head"], sha="new"))]:
            self.assertIsNone(record_number(REPO, dict(pull(), **change), SHA, [file]))
        for path in ["src/lib.rs", "harness/records/README.md", "harness/records/pr-1.md.sh",
                     "harness/records/pr-0.md", "harness/records/pr-19.md\n"]:
            self.assertIsNone(record_number(REPO, pull(), SHA, [dict(file, filename=path)]))
        for status in ("renamed", "modified", "removed"):
            self.assertIsNone(record_number(REPO, pull(), SHA, [dict(file, status=status)]))

    def test_reject_records_of_records_symlinks_and_incomplete_trees(self):
        path = "harness/records/pr-19.md"
        files = [{"filename": "src/lib.rs"}]
        tree = {"truncated": False, "tree": [{"path": path, "mode": "100644"}]}
        self.assertTrue(implementation_record(files, tree, path))
        self.assertFalse(implementation_record([{"filename": "harness/records/pr-18.md"}], tree, path))
        self.assertFalse(implementation_record(files, dict(tree, truncated=True), path))
        tree["tree"][0]["mode"] = "120000"
        self.assertFalse(implementation_record(files, tree, path))

    def test_both_workflows_must_pass_on_this_pr_at_this_head(self):
        body = run("pr-body.yml")
        self.assertTrue(checks_passed([body, run()], 20, SHA))
        for other in [run(event="push"), run(head_sha="old"), run(pull_requests=[]),
                      run(pull_requests=[{"number": 19}]), run("release.yml")]:
            self.assertFalse(checks_passed([body, other], 20, SHA))
        for status in [None, "failure", "cancelled", "skipped"]:
            self.assertFalse(checks_passed([body, run(), run("pr-body.yml", id=2, conclusion=status)], 20, SHA))

    def test_unresolved_review_and_pending_checks_block_merge(self):
        self.assertTrue(ready(review(), SHA))
        self.assertFalse(ready(review(), "stale"))
        for change in [dict(reviewDecision="CHANGES_REQUESTED"), dict(isDraft=True),
                       dict(state="CLOSED"), dict(baseRefName="other")]:
            self.assertFalse(ready(dict(review(), **change), SHA))
        for key in ("reviewThreads", "latestReviews"):
            data = review()
            data[key]["pageInfo"]["hasNextPage"] = True
            self.assertFalse(ready(data, SHA))
        data = review()
        data["reviewThreads"]["nodes"][0]["isResolved"] = False
        self.assertFalse(ready(data, SHA))
        data = review()
        data["latestReviews"]["nodes"].append({"state": "CHANGES_REQUESTED"})
        self.assertFalse(ready(data, SHA))
        data = review()
        data["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"] = "PENDING"
        self.assertFalse(ready(data, SHA))
