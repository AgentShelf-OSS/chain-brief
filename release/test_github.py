"""End-to-end checks against throwaway repositories that stand in for GitLab and GitHub."""
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("github.py")
HOST = "git.corp.test"
# Keep variables from a surrounding CI job or Git hook out of the fixtures.
CLEAN = {k: v for k, v in os.environ.items() if not k.startswith(("CI", "GIT"))}
ENV = {
    **CLEAN,
    "CI_SERVER_HOST": HOST,
    "CI_PROJECT_NAMESPACE": "acme",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_SYSTEM": os.devnull,
    "GIT_AUTHOR_NAME": "Private Person",
    "GIT_AUTHOR_EMAIL": "person@corp.invalid",
    "GIT_COMMITTER_NAME": "Private Person",
    "GIT_COMMITTER_EMAIL": "person@corp.invalid",
}


class Release(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.lab = self.root / "lab"
        self.hub = self.root / "hub.git"
        self.git("init", "-q", "-b", "main", str(self.lab), cwd=self.root)
        self.git("init", "-q", "--bare", "-b", "main", str(self.hub), cwd=self.root)
        self.write("LICENSE", "Apache License\n")
        self.write("README.md", "# Tool by AgentShelf.ai\n")

    def git(self, *args, cwd=None):
        done = subprocess.run(["git", *args], cwd=cwd or self.lab, env=ENV, text=True, errors="replace", capture_output=True)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout.strip()

    def write(self, name, text):
        path = self.lab / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(text if isinstance(text, bytes) else text.encode())

    def commit(self, message="change"):
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)

    def release(self, version, tag=None):
        self.write("Cargo.toml", f'[package]\nname = "tool"\nversion = "{version}"\nlicense = "Apache-2.0"\n')
        self.commit(f"Release {version}")
        self.git("tag", "-a", tag or f"v{version}", "-m", f"see https://{HOST}/acme/tool")

    def run_tool(self, *args, env=ENV):
        return subprocess.run(
            [sys.executable, str(SCRIPT), *args], cwd=self.lab, env=env, text=True, capture_output=True
        )

    def publish(self, tag):
        return self.run_tool("publish", tag, "--remote", str(self.hub), "--main", "main")

    def passes(self, done):
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        return done.stdout

    def fails(self, done, *words):
        self.assertEqual(done.returncode, 1, done.stdout + done.stderr)
        for word in words:
            self.assertIn(word, done.stderr)
        self.assertNotIn("Traceback", done.stderr)

    def hub_refs(self):
        return self.git("for-each-ref", "--format=%(refname) %(objectname)", cwd=self.hub)


class Check(Release):
    def test_clean_tree_passes(self):
        self.release("1.0.0")
        self.passes(self.run_tool("check"))

    def test_private_details_are_reported_by_place_and_never_echoed(self):
        samples = {
            "private host": f"https://{HOST}/other/thing",
            "private host, other service": "https://wiki.CORP.test/page",
            "private project": "see acme/secret-app for details",
            "home folder": "/ho" + "me/someone/project",
            "mac home folder": "/Us" + "ers/someone/project",
            "email": "person" + "@elsewhere.org",
            "colleague": "person" + "@agentshelf.ai",
            "private project, URL form": "projects/acme%2Fsecret-app",
            "private address": "10." + "1.2.3",
            "local app link": "kep" + "ler://session/1",
            "gitlab token": "glp" + "at-" + "x" * 20,
            "github token": "gh" + "p_" + "x" * 36,
            "private key": "-----BEGIN " + "OPENSSH PRIVATE KEY-----",
            "commit id in prose": "measured at `9bb633a2c0`",
        }
        for label, text in samples.items():
            with self.subTest(label):
                self.write("docs/notes.md", f"fine\n{text}\n")
                self.release("1.0.0", tag=f"t{abs(hash(label))}")
                done = self.run_tool("check")
                self.fails(done, "docs/notes.md:2")
                self.assertNotIn(text, done.stdout + done.stderr)

    def test_public_names_and_fixtures_are_allowed(self):
        self.write(
            "docs/notes.md",
            "AgentShelf-OSS/chain-brief, https://github.com/AgentShelf-OSS/chain-brief\n"
            "test@example.invalid, git@github.com:AgentShelf-OSS/chain-brief.git\n"
            "16777216 effaced 1.96.0\n"
            "global-settings-for-every-language global/acme-like acmes/tool\n",
        )
        self.write("src/lib.rs", 'const ID: &str = "9bb633a2c0";\n')
        self.release("1.0.0")
        self.passes(self.run_tool("check"))

    def test_private_name_in_a_file_name(self):
        self.write("docs/wiki.corp.test.md", "fine\n")
        self.release("1.0.0")
        self.fails(self.run_tool("check"), "file name")

    def test_files_it_cannot_read_are_refused(self):
        self.write("art/logo.png", b"\x89PNG\xff\x00")
        self.write("docs/wide.txt", "plain words".encode("utf-16-le"))
        self.release("1.0.0")
        self.fails(self.run_tool("check"), "art/logo.png", "docs/wide.txt")

    def test_links_and_submodules_are_refused(self):
        os.symlink("README.md", self.lab / "alias")
        self.release("1.0.0")
        self.fails(self.run_tool("check"), "alias")

    def test_licence_is_required(self):
        (self.lab / "LICENSE").unlink()
        self.release("1.0.0")
        self.fails(self.run_tool("check"), "LICENSE")

    def test_unknown_private_host_stops_the_check(self):
        self.release("1.0.0")
        env = {k: v for k, v in ENV.items() if not k.startswith("CI_")}
        self.fails(self.run_tool("check", env=env), "private GitLab")
        self.git("remote", "add", "origin", "https://github.com/AgentShelf-OSS/tool.git")
        self.fails(self.run_tool("check", env=env), "private GitLab")
        self.git("remote", "set-url", "origin", f"git@{HOST}:acme/tool.git")
        self.passes(self.run_tool("check", env=env))
        self.write("docs/notes.md", "acme/other\n")
        self.commit()
        self.fails(self.run_tool("check", env=env), "docs/notes.md:1")


class Publish(Release):
    def test_files_match_and_private_history_stays_behind(self):
        self.write("docs/old.md", f"https://{HOST}/acme/tool\n")
        self.commit("private link")
        (self.lab / "docs/old.md").unlink()
        self.release("1.0.0")
        self.passes(self.publish("v1.0.0"))
        self.assertEqual(
            self.git("rev-parse", "v1.0.0^{tree}"), self.git("rev-parse", "main^{tree}", cwd=self.hub)
        )
        self.assertEqual(self.git("rev-parse", "v1.0.0", cwd=self.hub), self.git("rev-parse", "main", cwd=self.hub))
        self.assertEqual(self.git("rev-list", "--count", "--all", cwd=self.hub), "1")
        everything = self.git("cat-file", "--batch-all-objects", "--batch", cwd=self.hub)
        for private in (HOST, "Private Person", "person@corp.invalid"):
            self.assertNotIn(private, everything)

    def test_second_release_builds_on_the_first(self):
        self.release("1.0.0")
        self.passes(self.publish("v1.0.0"))
        first = self.git("rev-parse", "main", cwd=self.hub)
        self.write("src/lib.rs", "fn main() {}\n")
        self.release("1.10.0")
        self.passes(self.publish("v1.10.0"))
        self.assertEqual(self.git("rev-parse", "main^", cwd=self.hub), first)
        self.assertEqual(self.git("rev-parse", "v1.0.0", cwd=self.hub), first)

    def test_running_again_changes_nothing(self):
        self.release("1.0.0")
        self.passes(self.publish("v1.0.0"))
        before = self.hub_refs()
        self.assertIn("already", self.passes(self.publish("v1.0.0")))
        self.assertEqual(self.hub_refs(), before)

    def test_a_leak_stops_the_push(self):
        self.write("docs/notes.md", f"https://{HOST}/acme/tool\n")
        self.release("1.0.0")
        self.fails(self.publish("v1.0.0"), "docs/notes.md:1")
        self.assertEqual(self.hub_refs(), "")

    def test_tag_rules(self):
        self.release("1.0.0", tag="v2.0.0")
        self.fails(self.publish("v2.0.0"), "Cargo.toml")
        self.fails(self.publish("v9.9.9"), "v9.9.9")
        self.fails(self.publish("main"), "main")
        self.git("switch", "-q", "-c", "side")
        self.release("3.0.0")
        self.fails(self.publish("v3.0.0"), "not on main")
        self.assertEqual(self.hub_refs(), "")

    def test_older_release_is_refused(self):
        self.release("1.9.0")
        self.release("1.10.0")
        self.passes(self.publish("v1.10.0"))
        before = self.hub_refs()
        self.fails(self.publish("v1.9.0"), "v1.10.0")
        self.assertEqual(self.hub_refs(), before)

    def outside_change(self, *then):
        clone = self.root / "clone"
        self.git("clone", "-q", str(self.hub), str(clone), cwd=self.root)
        (clone / "README.md").write_text("edited on GitHub\n")
        self.git("add", "-A", cwd=clone)
        self.git("commit", "-q", "-m", "outside", cwd=clone)
        for command in then:
            self.git(*command, cwd=clone)

    def stops_on_outside_change(self, *then):
        self.release("1.0.0")
        self.passes(self.publish("v1.0.0"))
        self.outside_change(*then)
        self.release("1.1.0")
        before = self.hub_refs()
        self.fails(self.publish("v1.1.0"), "GitHub")
        self.fails(self.run_tool("parity", "--remote", str(self.hub)), "GitHub")
        self.assertEqual(self.hub_refs(), before)

    def test_commit_made_on_github_stops_the_push(self):
        self.stops_on_outside_change(("push", "-q", "origin", "HEAD:main"))

    def test_documented_recovery(self):
        self.stops_on_outside_change(("push", "-q", "origin", "HEAD:main"))
        self.git("push", "-q", "--force", str(self.hub), "refs/github/tags/v1.0.0^{commit}:refs/heads/main")
        self.passes(self.publish("v1.1.0"))

    def test_merge_made_on_github_stops_the_push(self):
        self.stops_on_outside_change(
            ("switch", "-q", "-c", "topic", "HEAD^"),
            ("commit", "-q", "--allow-empty", "-m", "topic"),
            ("switch", "-q", "main"),
            ("merge", "-q", "--no-ff", "-m", "merge", "topic"),
            ("push", "-q", "origin", "main"),
        )

    def test_rewound_github_main_stops_the_push(self):
        self.release("1.0.0")
        self.passes(self.publish("v1.0.0"))
        self.release("1.1.0")
        self.passes(self.publish("v1.1.0"))
        self.git("update-ref", "refs/heads/main", "v1.0.0", cwd=self.hub)
        self.release("1.2.0")
        self.fails(self.publish("v1.2.0"), "v1.1.0", "outside main")

    def test_push_race_leaves_github_alone(self):
        """Main moves after the last look at GitHub: the push is refused and no tag is left behind."""
        self.release("1.0.0")
        self.passes(self.publish("v1.0.0"))
        self.outside_change()
        hook = self.lab / ".git/hooks/pre-push"
        hook.parent.mkdir(exist_ok=True)
        hook.write_text(f'#!/bin/sh\ncat >/dev/null\ngit -C "{self.root}/clone" push -q origin HEAD:main\n')
        hook.chmod(0o755)
        self.release("1.1.0")
        self.fails(self.publish("v1.1.0"), "push failed")
        self.assertNotIn("v1.1.0", self.hub_refs())

    def test_personal_git_settings_do_not_change_the_result(self):
        config = self.root / "gitconfig"
        config.write_text("[push]\n\tfollowTags = true\n[fetch]\n\tprune = true\n[commit]\n\tgpgSign = true\n")
        self.release("1.0.0")
        env = {**ENV, "GIT_CONFIG_GLOBAL": str(config)}
        self.passes(self.run_tool("publish", "v1.0.0", "--remote", str(self.hub), "--main", "main", env=env))
        self.assertEqual(len(self.hub_refs().splitlines()), 2)

    def test_moved_github_tag_stops_the_push(self):
        self.stops_on_outside_change(("push", "-q", "--force", "origin", "HEAD:refs/tags/v1.0.0"))

    def test_tag_unknown_to_gitlab_stops_the_push(self):
        self.stops_on_outside_change(("push", "-q", "origin", "HEAD:main", "HEAD:refs/tags/v1.0.1"))

    def test_repository_started_with_a_readme_is_refused(self):
        self.outside_change(("push", "-q", "origin", "HEAD:main"))
        self.release("1.0.0")
        self.fails(self.publish("v1.0.0"), "GitHub")

    def test_moved_gitlab_tag_is_noticed(self):
        self.release("1.0.0")
        self.passes(self.publish("v1.0.0"))
        self.passes(self.run_tool("parity", "--remote", str(self.hub)))
        self.write("README.md", "changed after release\n")
        self.commit()
        self.git("tag", "-f", "-a", "v1.0.0", "-m", "moved")
        self.fails(self.run_tool("parity", "--remote", str(self.hub)), "v1.0.0")

    def test_parity_before_the_first_publish(self):
        self.release("1.0.0")
        self.assertIn("nothing", self.passes(self.run_tool("parity", "--remote", str(self.hub))).lower())

    def test_unreachable_github_fails_cleanly(self):
        self.release("1.0.0")
        self.fails(self.run_tool("parity", "--remote", str(self.root / "missing.git")))


if __name__ == "__main__":
    unittest.main()
