#!/usr/bin/env python3
"""Checks the tree's TODOs against the issues and PRs they name.

A TODO is `TODO(#N): <what is wrong>` (docs/conventions.md), N an issue or
pull request of REPO. The whole form, through the `: `, must be on one line.
`TODO` inside backticks is a mention, not a TODO. The check's own files
(`todo-check*`) are not scanned. Errors:
- a TODO not in that form, or naming a number that is neither;
- with PR set, a TODO naming PR itself, or an issue PR closes (GitHub's
  closing references, or a closing keyword in one of its commit messages).
A TODO naming a closed issue, or a merged or closed PR, is a warning: an
issue closed by hand would otherwise turn every later run red, on PRs that
never touched it.

Needs GH_TOKEN and REPO (owner/repo); PR (a number) is optional. Run from
the repository root.
"""

import json
import os
import re
import subprocess
import sys

SELF = ".github/scripts/todo-check*"
CODE_SPAN = re.compile(r"`[^`]*`")
TODO = re.compile(r"\bTODO\b")


FORM = re.compile(r"TODO\(#(\d+)\): \S")


def closing_keywords(repo):
    """GitHub's closing keywords, each followed by one issue reference."""
    return re.compile(
        r"\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?):?\s+"
        r"(?:https://github\.com/" + re.escape(repo) + r"/issues/"
        r"|" + re.escape(repo) + r"#|#)(\d+)\b",
        re.IGNORECASE,
    )


def todos_in_line(text):
    """The issue number of each TODO on a line, None for a malformed one."""
    spans = [m.span() for m in CODE_SPAN.finditer(text)]
    found = []
    for m in TODO.finditer(text):
        if any(start < m.start() < end for start, end in spans):
            continue
        ok = FORM.match(text, m.start())
        found.append(int(ok.group(1)) if ok else None)
    return found


def gh(*args):
    """`gh api` as (JSON, None), or (None, HTTP status) on an HTTP error."""
    out = subprocess.run(["gh", "api", *args], capture_output=True, text=True)
    if out.returncode == 0:
        return json.loads(out.stdout), None
    try:
        status = int(json.loads(out.stdout)["status"])
    except (ValueError, KeyError, TypeError):
        sys.exit(f"gh api {' '.join(args)}: {out.stderr.strip()}")
    return None, status


def tree_todos():
    """Yields (path, line, issue number or None) for every TODO."""
    out = subprocess.run(
        ["git", "grep", "-nIw", "TODO", "--", ":(exclude,glob)" + SELF],
        capture_output=True, text=True,
    )
    if out.returncode > 1:
        sys.exit(f"git grep: {out.stderr.strip()}")
    for row in out.stdout.splitlines():
        path, line, text = row.split(":", 2)
        for n in todos_in_line(text):
            yield path, int(line), n


def closed_by_pr(repo, pr):
    owner, name = repo.split("/")
    query = """query($owner: String!, $name: String!, $pr: Int!) {
      repository(owner: $owner, name: $name) { pullRequest(number: $pr) {
        closingIssuesReferences(first: 100) {
          nodes { number repository { nameWithOwner } } } } } }"""
    data, status = gh("graphql", "-f", f"query={query}", "-f", f"owner={owner}",
                      "-f", f"name={name}", "-F", f"pr={pr}")
    if data is None:
        sys.exit(f"reading PR {pr}'s closing references: HTTP {status}")
    refs = data["data"]["repository"]["pullRequest"]["closingIssuesReferences"]
    closes = {i["number"] for i in refs["nodes"]
              if i["repository"]["nameWithOwner"] == repo}
    keywords = closing_keywords(repo)
    page = 1
    while True:
        commits, status = gh(f"repos/{repo}/pulls/{pr}/commits?per_page=100&page={page}")
        if commits is None:
            sys.exit(f"reading PR {pr}'s commits: HTTP {status}")
        for c in commits:
            closes |= {int(n) for n in keywords.findall(c["commit"]["message"])}
        if len(commits) < 100:
            return closes
        page += 1


def main():
    repo = os.environ["REPO"]
    pr = os.environ.get("PR", "")
    # The numbers this PR finishes: itself, and the issues it closes.
    finishes = closed_by_pr(repo, pr) | {int(pr)} if pr else set()
    issues = {}
    errors = 0

    def report(level, path, line, message):
        nonlocal errors
        errors += level == "error"
        print(f"::{level} file={path},line={line}::{message}")

    for path, line, n in tree_todos():
        if n is None:
            report("error", path, line,
                   "a TODO is `TODO(#N): <what is wrong>`, naming the issue "
                   "that tracks it or the PR that fixes it")
            continue
        if n not in issues:
            issue, status = gh(f"repos/{repo}/issues/{n}")
            if issue is None and status not in (404, 410):
                sys.exit(f"reading #{n}: HTTP {status}")
            issues[n] = issue
        issue = issues[n]
        if issue is None:
            report("error", path, line,
                   f"#{n} is neither an issue nor a PR of {repo}")
        elif n in finishes:
            report("error", path, line,
                   f"this PR {'is' if n == int(pr) else 'closes'} #{n}, "
                   "but its TODO is still here")
        elif issue["state"] == "closed":
            report("warning", path, line,
                   f"#{n} is closed; finish this TODO or name the issue that "
                   "tracks what is left")
    print(f"{errors} error(s)")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
