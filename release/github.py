#!/usr/bin/env python3
"""Publish release tags from the private GitLab project to the public GitHub repository.

    release/github.py check [REF]                    list what must not become public
    release/github.py parity --remote URL            compare every published release with GitLab
    release/github.py publish vX.Y.Z --remote URL    check, push one commit and its tag, compare

Files are never rewritten on the way out. GitHub gets the exact Git tree of the GitLab
tag in a new commit, so equal tree IDs prove equal files and private history stays behind.
See docs/git-flow.md.
"""
import argparse
import os
import re
import subprocess
import sys
import tomllib

PUBLISHER = "AgentShelf-OSS"
PUBLISHER_EMAIL = "AgentShelf-OSS@users.noreply.github.com"
RELEASE_TAG = re.compile(r"v(\d+)\.(\d+)\.(\d+)")
HUB = "refs/github"

# Each rule names the problem. Reports give the place and the rule, never the matched text.
RULES = [
    ("a home folder path", r"/(?:home|Users)/[A-Za-z]"),
    ("a link only a local app can open", r"\b(?:kepler:/|sandbox:)/"),
    (
        "a private network address",
        r"(?<![\d.])(?:10\.\d{1,3}|192\.168|172\.(?:1[6-9]|2\d|3[01]))\.\d{1,3}\.\d{1,3}(?![\d.])",
    ),
    (
        "an email address",
        r"(?<![\w.%+-])(?!git@github\.com\b)[\w.%+-]+@"
        r"(?!(?:[\w-]+\.)*(?:example\.\w+|\w+\.invalid|users\.noreply\.github\.com)\b)"
        r"[\w-]+(?:\.[\w-]+)*\.[a-z]{2,}",
    ),
    (
        "an access token",
        r"\bgl(?:pat|dt|rt|rtr|cbt|ptt|ft|imt|agent|soat|ffct)-[\w-]{20}|\bgh[pousr]_\w{20}|\bgithub_pat_\w{20}|\bsk-[\w-]{20}|\bAKIA[0-9A-Z]{16}",
    ),
    ("a private key", r"-----BEGIN [A-Z ]*PRIVATE KEY"),
]
# Prose only: code and test data may hold hexadecimal values for other reasons.
COMMIT_ID = re.compile(r"\b(?=[0-9a-f]*\d)(?=[0-9a-f]*[a-f])[0-9a-f]{7,40}\b")


class Stop(Exception):
    """A reason not to publish, worded for the person reading the job log."""


def git_bytes(*args, **env):
    done = subprocess.run(["git", *args], capture_output=True, env={**os.environ, **env})
    if done.returncode:
        raise Stop(f"git {args[0]} failed: {done.stderr.decode(errors='replace').strip()}")
    return done.stdout


def git(*args, **env):
    return git_bytes(*args, **env).decode().strip()


def private_names():
    """Server and group to keep out, read at run time so this public file does not name them."""
    host, group = os.environ.get("CI_SERVER_HOST"), os.environ.get("CI_PROJECT_NAMESPACE")
    if not (host and group):
        try:
            url = git("remote", "get-url", "origin")
        except Stop:
            url = ""
        found = re.fullmatch(r"(?:\w+://)?(?:[^@/]+@)?([^/:@]+)(?::\d+)?[:/]/?(.+)/[^/]+", url)
        host, group = found.groups() if found else (None, None)
    if not (host and group) or host.lower() == "github.com":
        raise Stop("Run this from a clone of the private GitLab project, so it knows which names to look for.")
    return host, group


def rules():
    host, group = private_names()
    domain = host.split(".", 1)[1] if host.count(".") > 1 else host
    named = [
        ("the private server", rf"(?<![\w-]){re.escape(domain)}(?![\w-])"),
        ("a project in the private group", rf"(?<![\w.-]){re.escape(group)}(?:/|%2F)[\w.-]"),
    ]
    return [(name, re.compile(pattern, re.IGNORECASE)) for name, pattern in named + RULES]


def check(ref):
    """Stop unless every file at ref can be public."""
    tree, active, problems = git("rev-parse", "--verify", "--end-of-options", f"{ref}^{{tree}}"), rules(), []
    names = []
    for entry in git_bytes("ls-tree", "-r", "-z", "--full-tree", tree).decode(errors="surrogateescape").split("\0")[:-1]:
        details, name = entry.split("\t", 1)
        mode, _, blob = details.split()
        names.append(name)
        problems += [f"{name}: the file name holds {what}" for what, pattern in active if pattern.search(name)]
        if mode not in ("100644", "100755"):
            problems.append(f"{name}: symbolic links and submodules are not published")
            continue
        try:
            text = git_bytes("cat-file", "blob", blob).decode()
        except UnicodeDecodeError:
            text = "\0"
        if "\0" in text:
            problems.append(f"{name}: not UTF-8 text, so it cannot be checked")
            continue
        here = active + [("a commit ID from a private repository", COMMIT_ID)] if name.endswith(".md") else active
        for number, line in enumerate(text.split("\n"), 1):
            problems += [f"{name}:{number}: holds {what}" for what, pattern in here if pattern.search(line)]
    if "LICENSE" not in names:
        problems.append("LICENSE: missing, and a public release needs one")
    if problems:
        raise Stop("These files cannot be public:\n  " + "\n  ".join(problems).encode(errors="replace").decode())
    print(f"{len(names)} files at {ref} can be public.")
    return tree


def version(tag):
    found = RELEASE_TAG.fullmatch(tag)
    if not found:
        raise Stop(f"{tag} is not a release tag such as v1.2.3.")
    return tuple(map(int, found.groups()))


def github_state(remote):
    """Fetch GitHub and stop unless all of it came from this script. Returns (tip commit, tip tag)."""
    git("fetch", "--quiet", "--no-tags", "--prune", "--no-write-fetch-head", remote,
        f"+refs/heads/*:{HUB}/heads/*", f"+refs/tags/*:{HUB}/tags/*")
    refs = git("for-each-ref", "--format=%(refname)", HUB).splitlines()
    tags = {}
    for ref in refs:
        if ref.startswith(f"{HUB}/tags/"):
            tags.setdefault(git("rev-parse", f"{ref}^{{commit}}"), []).append(ref.removeprefix(f"{HUB}/tags/"))
    main = f"{HUB}/heads/main"
    commits = git("rev-list", "--reverse", "--topo-order", main).splitlines() if main in refs else []
    latest = None
    for commit in commits:
        match tags.pop(commit, []):
            case [tag]:
                latest = tag
            case found:
                raise Stop(f"GitHub main has commit {commit[:12]} with {len(found)} release tags, expected one. "
                           "Someone changed GitHub directly. Bring the change into GitLab, then restore GitHub main.")
        try:
            expected = git("rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{tree}}")
        except Stop:
            raise Stop(f"GitHub has {tag}, which GitLab does not.") from None
        if git("rev-parse", f"{commit}^{{tree}}") != expected:
            raise Stop(f"The files in {tag} differ between GitHub and GitLab.")
    if tags:
        raise Stop(f"GitHub has tags outside main: {', '.join(sorted(sum(tags.values(), [])))}.")
    return (commits[-1] if commits else None), latest


def parity(remote):
    tip, latest = github_state(remote)
    print(f"Every GitHub release up to {latest} has the same files as GitLab." if tip else "Nothing is published on GitHub yet.")


def publish(tag, remote, main):
    number = version(tag)
    try:
        commit = git("rev-parse", "--verify", f"refs/tags/{tag}^{{commit}}")
    except Stop:
        raise Stop(f"There is no tag {tag} here. Fetch tags from GitLab first.") from None
    package = tomllib.loads(git("show", f"{commit}:Cargo.toml"))["package"]
    if f"v{package['version']}" != tag:
        raise Stop(f"{tag} does not match version {package['version']} in Cargo.toml.")
    if commit not in git("rev-list", main, "--").splitlines():
        raise Stop(f"{tag} is not on main. Merge the release first.")
    tree = check(commit)

    tip, latest = github_state(remote)
    if latest == tag:
        print(f"{tag} is already on GitHub with the same files.")
        return
    if latest and version(latest) > number:
        raise Stop(f"GitHub already has {latest}, which is newer than {tag}.")

    # Fixed name and date: the same tag always gives the same commit.
    who = {f"GIT_{role}_{part}": value for role in ("AUTHOR", "COMMITTER") for part, value in (
        ("NAME", PUBLISHER), ("EMAIL", PUBLISHER_EMAIL), ("DATE", git("log", "-1", "--format=%ct +0000", commit)))}
    parent = ["-p", tip] if tip else []
    public = git("commit-tree", tree, *parent, "-m", f"Chain Brief {tag[1:]}", **who)
    # No force: GitHub refuses the push if main moved since the fetch above.
    git("push", "--quiet", "--atomic", "--no-follow-tags", remote,
        f"{public}:refs/heads/main", f"{public}:refs/tags/{tag}")
    if github_state(remote) != (public, tag):
        raise Stop(f"GitHub changed while {tag} was being published. Run parity to see its state.")
    print(f"Published {tag}. GitLab and GitHub have the same files (tree {tree}).")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("check").add_argument("ref", nargs="?", default="HEAD")
    commands.add_parser("parity").add_argument("--remote", required=True)
    push = commands.add_parser("publish")
    push.add_argument("tag")
    push.add_argument("--remote", required=True)
    push.add_argument("--main", default="origin/main", help="GitLab branch that holds releases")
    args = parser.parse_args()
    try:
        match args.command:
            case "check":
                check(args.ref)
            case "parity":
                parity(args.remote)
            case "publish":
                publish(args.tag, args.remote, args.main)
    except Stop as reason:
        sys.exit(str(reason))


if __name__ == "__main__":
    main()
