#!/usr/bin/env python3
"""Update Now in a git checkout keeps the user's own commits and changes."""
import os
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Vte", "2.91")

import tabit  # noqa: E402


def git(cwd, *args):
    return subprocess.run(["git", *args], cwd=cwd, check=True, text=True,
                          capture_output=True).stdout.strip()


class TestUpdatePull(unittest.TestCase):

    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        env = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
               "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t",
               "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"}
        old = {k: os.environ.get(k) for k in env}
        os.environ.update(env)
        self.addCleanup(lambda: [os.environ.pop(k) if v is None else
                                 os.environ.__setitem__(k, v) for k, v in old.items()])
        self.up = os.path.join(d.name, "up")        # GitHub
        self.me = os.path.join(d.name, "me")        # the user's checkout
        os.makedirs(self.up)
        git(self.up, "init", "-q", "-b", "main")
        self.write(self.up, "a.txt", "one\n")
        self.write(self.up, "b.txt", "b\n")
        self.commit(self.up, "first")
        git(d.name, "clone", "-q", self.up, self.me)
        self.log = []

    def write(self, repo, name, text):
        with open(os.path.join(repo, name), "w") as f:
            f.write(text)

    def read(self, name):
        with open(os.path.join(self.me, name)) as f:
            return f.read()

    def commit(self, repo, msg):
        git(repo, "add", "-A")
        git(repo, "commit", "-q", "-m", msg)
        return git(repo, "rev-parse", "HEAD")

    def pull(self):
        tabit._update_pull(self.me, self.log.append)

    def new_upstream(self):
        self.write(self.up, "c.txt", "new\n")
        return self.commit(self.up, "release")

    def test_fast_forward(self):
        new = self.new_upstream()
        self.pull()
        self.assertEqual(git(self.me, "rev-parse", "HEAD"), new)

    def test_own_commit_goes_on_top(self):
        # the colleague's case: a fix committed on main, never pushed
        self.write(self.me, "b.txt", "my fix\n")
        self.commit(self.me, "my fix")
        new = self.new_upstream()
        self.pull()
        self.assertEqual(git(self.me, "rev-parse", "HEAD~1"), new)
        self.assertEqual(git(self.me, "log", "-1", "--format=%s"), "my fix")
        self.assertEqual(self.read("b.txt"), "my fix\n")
        self.assertEqual(self.read("c.txt"), "new\n")

    def test_uncommitted_change_is_kept(self):
        self.write(self.me, "b.txt", "editing\n")
        self.write(self.up, "b.txt", "b\n")       # unchanged upstream
        self.write(self.up, "a.txt", "two\n")
        new = self.commit(self.up, "release")
        self.pull()
        self.assertEqual(git(self.me, "rev-parse", "HEAD"), new)
        self.assertEqual(self.read("b.txt"), "editing\n")

    def test_pushed_commit_is_merged_not_rewritten(self):
        self.write(self.me, "b.txt", "feature\n")
        mine = self.commit(self.me, "feature")
        git(self.me, "push", "-q", "origin", "HEAD:refs/heads/feature")
        git(self.me, "fetch", "-q", "origin")
        self.new_upstream()
        self.pull()
        self.assertEqual(subprocess.run(
            ["git", "merge-base", "--is-ancestor", mine, "HEAD"],
            cwd=self.me).returncode, 0)
        self.assertEqual(self.read("c.txt"), "new\n")

    def test_another_remote_means_merge(self):
        # the commit may sit on a fork this clone never fetched: no rewrite
        fork = os.path.join(os.path.dirname(self.up), "fork")
        git(os.path.dirname(self.up), "init", "-q", "--bare", fork)
        git(self.me, "remote", "add", "fork", fork)
        self.write(self.me, "b.txt", "mine\n")
        mine = self.commit(self.me, "mine")
        self.new_upstream()
        self.pull()
        self.assertEqual(subprocess.run(
            ["git", "merge-base", "--is-ancestor", mine, "HEAD"],
            cwd=self.me).returncode, 0)
        self.assertEqual(self.read("c.txt"), "new\n")

    def test_clash_leaves_the_folder_as_it_was(self):
        self.write(self.me, "a.txt", "mine\n")
        mine = self.commit(self.me, "mine")
        self.write(self.up, "a.txt", "theirs\n")
        self.commit(self.up, "theirs")
        with self.assertRaises(RuntimeError) as cm:
            self.pull()
        self.assertIn("git pull --rebase origin main", str(cm.exception))
        self.assertEqual(git(self.me, "rev-parse", "HEAD"), mine)
        self.assertEqual(git(self.me, "status", "--porcelain"), "")
        self.assertFalse(os.path.exists(os.path.join(self.me, ".git", "rebase-merge")))

    def test_clashing_uncommitted_change_is_put_back(self):
        # git exits 0 here and leaves conflict markers: Update must not
        # go on and install that
        self.write(self.me, "a.txt", "editing\n")
        before = git(self.me, "rev-parse", "HEAD")
        self.write(self.up, "a.txt", "theirs\n")
        self.commit(self.up, "release")
        with self.assertRaises(RuntimeError):
            self.pull()
        self.assertEqual(git(self.me, "rev-parse", "HEAD"), before)
        self.assertEqual(self.read("a.txt"), "editing\n")
        self.assertEqual(git(self.me, "stash", "list"), "")

    def test_clash_with_commit_and_uncommitted_change(self):
        self.write(self.me, "b.txt", "my fix\n")
        mine = self.commit(self.me, "my fix")
        self.write(self.me, "a.txt", "editing\n")
        self.write(self.up, "a.txt", "theirs\n")
        self.commit(self.up, "release")
        with self.assertRaises(RuntimeError):
            self.pull()
        self.assertEqual(git(self.me, "rev-parse", "HEAD"), mine)
        self.assertEqual(self.read("a.txt"), "editing\n")
        self.assertEqual(git(self.me, "stash", "list"), "")

    def test_other_branch_is_left_alone(self):
        git(self.me, "checkout", "-q", "-b", "work")
        here = git(self.me, "rev-parse", "HEAD")
        self.new_upstream()
        with self.assertRaises(tabit._LeaveCheckout) as cm:
            self.pull()
        self.assertIn("on branch work", str(cm.exception))
        self.assertEqual(git(self.me, "rev-parse", "HEAD"), here)

    def test_detached_head_is_left_alone(self):
        git(self.me, "checkout", "-q", "--detach")
        self.new_upstream()
        with self.assertRaises(tabit._LeaveCheckout) as cm:
            self.pull()
        self.assertIn("on no branch", str(cm.exception))

    def test_rebase_in_progress_is_left_alone(self):
        # a rebase stopped on a conflict, half resolved: never abort it
        self.write(self.me, "a.txt", "mine\n")
        self.commit(self.me, "mine")
        self.write(self.up, "a.txt", "theirs\n")
        self.commit(self.up, "theirs")
        git(self.me, "fetch", "-q", "origin")
        subprocess.run(["git", "rebase", "origin/main"], cwd=self.me, capture_output=True)
        self.write(self.me, "a.txt", "resolved by hand\n")
        with self.assertRaises(tabit._LeaveCheckout) as cm:
            self.pull()
        self.assertIn("middle of a git operation", str(cm.exception))
        self.assertTrue(os.path.isdir(os.path.join(self.me, ".git", "rebase-merge")))
        self.assertEqual(self.read("a.txt"), "resolved by hand\n")

    def test_merge_path_says_merge_by_hand(self):
        fork = os.path.join(os.path.dirname(self.up), "fork")
        git(os.path.dirname(self.up), "init", "-q", "--bare", fork)
        git(self.me, "remote", "add", "fork", fork)
        self.write(self.me, "a.txt", "mine\n")
        self.commit(self.me, "mine")
        self.write(self.up, "a.txt", "theirs\n")
        self.commit(self.up, "theirs")
        with self.assertRaises(RuntimeError) as cm:
            self.pull()
        self.assertIn("git pull --no-rebase origin main", str(cm.exception))

    def source(self, repo):
        fetched = []

        def fetch(ver, log):
            fetched.append(ver)
            return "/tmp/release"
        got = tabit._update_source_dir(repo, "v9.9.9", self.log.append,
                                       lambda *_a: None, fetch)
        return got, fetched

    def test_source_is_the_checkout_on_main(self):
        self.new_upstream()
        self.assertEqual(self.source(self.me), (self.me, []))

    def test_source_is_the_release_for_a_work_branch(self):
        # the developer's own branch: left as it is, the release installs
        git(self.me, "checkout", "-q", "-b", "work")
        here = git(self.me, "rev-parse", "HEAD")
        self.new_upstream()
        self.assertEqual(self.source(self.me), ("/tmp/release", ["v9.9.9"]))
        self.assertEqual(git(self.me, "rev-parse", "HEAD"), here)
        self.assertEqual(git(self.me, "rev-parse", "--abbrev-ref", "HEAD"), "work")

    def test_source_is_the_release_with_no_checkout(self):
        self.assertEqual(self.source(None), ("/tmp/release", ["v9.9.9"]))

    def test_a_clash_is_not_answered_with_the_release(self):
        # the user's own changes are involved: stop and say so
        self.write(self.me, "a.txt", "mine\n")
        self.commit(self.me, "mine")
        self.write(self.up, "a.txt", "theirs\n")
        self.commit(self.up, "theirs")
        with self.assertRaises(RuntimeError):
            self.source(self.me)

    def test_no_network(self):
        git(self.me, "remote", "set-url", "origin", "/nonexistent/repo")
        with self.assertRaises(RuntimeError) as cm:
            self.pull()
        self.assertIn("fetch", str(cm.exception))

    def test_source_skips_checkout_when_allow_pull_false(self):
        self.new_upstream()
        here = git(self.me, "rev-parse", "HEAD")
        fetched = []

        def fetch(ver, log):
            fetched.append(ver)
            return "/tmp/release-switch"

        got = tabit._update_source_dir(
            self.me, "v2.4.4-dev.1", self.log.append, lambda *_a: None,
            fetch, allow_pull=False)
        self.assertEqual(got, "/tmp/release-switch")
        self.assertEqual(fetched, ["v2.4.4-dev.1"])
        self.assertEqual(git(self.me, "rev-parse", "HEAD"), here)


class TestReleaseChannels(unittest.TestCase):

    def test_version_ordering_handles_prereleases_and_git_describe(self):
        p = tabit._parse_release_version
        order = [
            "v2.4.2.5",
            "v2.4.3",
            "v2.4.3-4-gabcdef0",
            "v2.4.4-dev.1",
            "v2.4.4-dev.2",
            "v2.4.4-dev.10",
            "v2.4.4",
            "v3.0.0-alpha.1",
            "v3.0.0-dev.1",
            "v3.0.0",
        ]
        # git describe suffix strips to core v2.4.3
        self.assertEqual(p("v2.4.3-4-gabcdef0"), p("v2.4.3"))
        strict = [v for v in order if v != "v2.4.3-4-gabcdef0"]
        for earlier, later in zip(strict, strict[1:]):
            self.assertLess(p(earlier), p(later), f"{earlier} should be < {later}")

    def test_select_channel_releases_filters_and_sorts(self):
        releases = [
            {"tag_name": "v2.4.5", "draft": True, "prerelease": False},
            {"tag_name": "v2.4.4", "draft": False, "prerelease": False},
            {"tag_name": "v3.0.0-dev.1", "draft": False, "prerelease": True},
            {"tag_name": "v2.4.3", "draft": False, "prerelease": False},
        ]
        stable = [r["tag_name"] for r in tabit._select_channel_releases(releases, "stable")]
        develop = [r["tag_name"] for r in tabit._select_channel_releases(releases, "develop")]
        self.assertEqual(stable, ["v2.4.4", "v2.4.3"])
        self.assertEqual(develop, ["v3.0.0-dev.1", "v2.4.4", "v2.4.3"])
        self.assertEqual(tabit._normalize_update_channel("Develop"), "develop")
        self.assertEqual(tabit._normalize_update_channel("weird"), "stable")

    def test_select_channel_releases_python_channel(self):
        releases = [
            {"tag_name": "v2.5.0.2", "draft": False, "prerelease": False},
            {"tag_name": "v3.0.3-dev.1", "draft": False, "prerelease": True},
            {"tag_name": "v3.0.3", "draft": False, "prerelease": False},
            {"tag_name": "v3.0.4", "draft": True, "prerelease": False},
            {"tag_name": "v2.5.0.1", "draft": False, "prerelease": False},
        ]
        pick = lambda ch: [r["tag_name"] for r in tabit._select_channel_releases(releases, ch)]
        # a v2 user on Stable moves up to Rust v3
        self.assertEqual(pick("stable"), ["v3.0.3", "v2.5.0.2", "v2.5.0.1"])
        self.assertEqual(pick("develop"), ["v3.0.3", "v3.0.3-dev.1", "v2.5.0.2", "v2.5.0.1"])
        self.assertEqual(pick("python"), ["v2.5.0.2", "v2.5.0.1"])
        self.assertEqual(tabit._normalize_update_channel(" Python "), "python")
        self.assertIn("python", tabit.UPDATE_CHANNELS)

    def test_pick_release_asset_matches_linux_arch_and_trusted_host(self):
        rel = {
            "tag_name": "v3.0.0-dev.1",
            "assets": [
                {"name": "tabit-macos-arm64.tar.gz",
                 "browser_download_url": "https://github.com/ChrisLi826/tabit/releases/download/v3.0.0-dev.1/tabit-macos-arm64.tar.gz"},
                {"name": "tabit-linux-x86_64.tar.gz",
                 "browser_download_url": "https://github.com/ChrisLi826/tabit/releases/download/v3.0.0-dev.1/tabit-linux-x86_64.tar.gz"},
                {"name": "tabit-linux-arm64.tar.gz",
                 "browser_download_url": "https://github.com/ChrisLi826/tabit/releases/download/v3.0.0-dev.1/tabit-linux-arm64.tar.gz"},
            ],
        }
        self.assertIn("tabit-linux-x86_64.tar.gz", tabit._pick_release_asset(rel, "x86_64"))
        self.assertIn("tabit-linux-arm64.tar.gz", tabit._pick_release_asset(rel, "aarch64"))
        untrusted = {
            "assets": [
                {"name": "tabit-linux-x86_64.tar.gz",
                 "browser_download_url": "https://evil.example/tabit-linux-x86_64.tar.gz"},
            ],
        }
        self.assertEqual(tabit._pick_release_asset(untrusted, "x86_64"), "")

    def test_fetch_release_source_accepts_prebuilt_binary_archive(self):
        import io
        import tarfile
        from unittest import mock

        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as tf:
            for name, content in (("pkg/install.sh", b"#!/bin/sh\n"), ("pkg/tabit", b"\x7fELF")):
                info = tarfile.TarInfo(name)
                info.size = len(content)
                tf.addfile(info, io.BytesIO(content))
        buf.seek(0)

        class FakeResp:
            def __enter__(self):
                return buf
            def __exit__(self, *_a):
                return False

        with tempfile.TemporaryDirectory() as cache_dir, \
                mock.patch.object(tabit.GLib, "get_user_cache_dir", return_value=cache_dir), \
                mock.patch.object(tabit.urllib.request, "urlopen", return_value=FakeResp()):
            asset_url = "https://github.com/ChrisLi826/tabit/releases/download/v3.0.0-dev.1/tabit-linux-x86_64.tar.gz"
            got = tabit.Tabit._fetch_release_source("v3.0.0-dev.1", asset_url=asset_url)
        self.assertTrue(got.endswith("/pkg"))


if __name__ == "__main__":
    unittest.main()


class TestRepoDir(unittest.TestCase):
    """Update Now finds the checkout tabit was installed from, wherever it is."""

    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.d = d.name
        self.home = os.path.join(d.name, "home")
        os.makedirs(self.home)
        self.installed = os.path.join(self.home, ".local", "bin", "tabit")
        os.makedirs(os.path.dirname(self.installed))
        open(self.installed, "w").close()
        self.record = os.path.join(self.home, ".local", "share", "tabit", "source-dir")
        os.makedirs(os.path.dirname(self.record))
        for name, value in (("SOURCE_DIR_FILE", self.record),):
            old = getattr(tabit, name)
            setattr(tabit, name, value)
            self.addCleanup(setattr, tabit, name, old)
        old_home = os.environ.get("HOME")
        os.environ["HOME"] = self.home
        self.addCleanup(os.environ.__setitem__, "HOME", old_home)

    def checkout(self, *parts):
        path = os.path.join(self.d, *parts)
        os.makedirs(os.path.join(path, ".git"))
        return path

    def find(self):
        return tabit._get_tabit_repo_dir(self.installed)

    def test_the_recorded_folder_anywhere(self):
        src = self.checkout("src", "my-tabit")
        with open(self.record, "w") as f:
            f.write(src + "\n")
        self.assertEqual(self.find(), src)

    def test_a_release_download_is_no_checkout(self):
        self.checkout("home", "tabit")          # a dev folder that is not it
        with open(self.record, "w") as f:
            f.write(os.path.join(self.d, "cache", "tabit-2.0.3") + "\n")
        self.assertIsNone(self.find())

    def test_an_old_install_guesses_home_tabit(self):
        guess = self.checkout("home", "tabit")
        self.assertEqual(self.find(), guess)

    def test_an_old_install_with_nothing_there(self):
        self.assertIsNone(self.find())

    def test_run_straight_from_a_checkout(self):
        src = self.checkout("work", "tabit")
        self.assertEqual(tabit._get_tabit_repo_dir(os.path.join(src, "tabit.py")), src)

    def test_install_sh_records_its_folder(self):
        with open(os.path.join(ROOT, "install.sh")) as f:
            self.assertIn('pwd -P > "$HOME/.local/share/tabit/source-dir"', f.read())
