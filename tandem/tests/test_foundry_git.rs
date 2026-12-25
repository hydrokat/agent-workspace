//! GitManager against a real repository with a local bare remote: coding and
//! review worktrees, WIP checkpoints, rebase, and cleanup that leaves nothing
//! behind (the handover's M3 Definition of Done).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tandem::foundry::git::refs::{coding_branch, hotfix_branch, is_foundry_branch};
use tandem::foundry::git::worktrees::SystemGit;
use tandem::foundry::git::{GitManager, Rebase};

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn factory(&self) -> PathBuf {
        self.repo().join(".factory")
    }

    fn manager(&self) -> GitManager<SystemGit> {
        GitManager::new(self.repo(), self.factory(), SystemGit)
    }
}

/// Plain git, for the test's own setup; the code under test never fetches.
fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(cwd: &Path, file: &str, text: &str, message: &str) -> String {
    fs::write(cwd.join(file), text).unwrap();
    git(cwd, &["add", file]);
    git(cwd, &["commit", "-qm", message]);
    git(cwd, &["rev-parse", "HEAD"])
}

fn fixture() -> Fixture {
    let root = std::env::temp_dir()
        .join(format!("foundry-git-{}", uuid::Uuid::new_v4().simple()))
        .canonicalize_or_create();
    let remote = root.join("remote.git");
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(
        &root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "trunk",
            remote.to_str().unwrap(),
        ],
    );
    git(&repo, &["init", "-q", "-b", "trunk"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join(".gitignore"), ".factory/\n").unwrap();
    commit(&repo, "app.txt", "one\ntwo\nthree\n", "init");
    git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&repo, &["push", "-q", "origin", "trunk"]);
    git(&repo, &["fetch", "-q", "origin"]);
    fs::create_dir_all(repo.join(".factory/worktrees")).unwrap();
    Fixture { root }
}

trait CanonicalizeOrCreate {
    fn canonicalize_or_create(self) -> PathBuf;
}

impl CanonicalizeOrCreate for PathBuf {
    fn canonicalize_or_create(self) -> PathBuf {
        fs::create_dir_all(&self).unwrap();
        self.canonicalize().unwrap()
    }
}

fn worktree_paths(repo: &Path) -> Vec<String> {
    git(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(str::to_string)
        .collect()
}

fn foundry_branches(repo: &Path) -> String {
    git(repo, &["branch", "--list", "foundry/*"])
}

#[test]
fn branch_names_follow_the_foundry_patterns_and_nothing_else() {
    assert_eq!(
        coding_branch("s-030", "t-001").unwrap(),
        "foundry/sprint-s-030/t-001"
    );
    assert_eq!(
        hotfix_branch("hf-1a2b", "t-001").unwrap(),
        "foundry/hotfix-hf-1a2b/t-001"
    );
    for good in [
        "foundry/sprint-s-030/t-001",
        "foundry/hotfix-hf-1a2b/t-001",
        "foundry/sprint-s-001-demo-p-001-t-001",
        "foundry/hotfix-hf-1a2b",
    ] {
        assert!(is_foundry_branch(good), "{good}");
    }
    for bad in [
        "main",
        "trunk",
        "foundry/other/t-001",
        "foundry/sprint-",
        "foundry/sprint-s-1/",
        "foundry/sprint-s-1/t-1/x",
        "foundry/sprint-s-1/-t",
        "foundry/sprint-S-1/t-1",
        "--upload-pack=x",
        "foundry/sprint-../t-1",
        "foundry/sprint-s-1/t 1",
    ] {
        assert!(!is_foundry_branch(bad), "{bad}");
    }
    for (sprint, task) in [
        ("--upload-pack=x", "t-1"),
        ("s-1", "../x"),
        ("hotfix-x", "t-1"),
        ("s-1", ""),
    ] {
        assert!(coding_branch(sprint, task).is_err(), "{sprint} {task}");
    }
}

#[test]
fn coding_worktrees_are_isolated_on_their_own_branches() {
    let fx = fixture();
    let manager = fx.manager();

    let one = manager.coding("s-030", "t-001", "trunk").unwrap();
    let two = manager.coding("s-030", "t-002", "trunk").unwrap();
    let hot = manager.hotfix_coding("hf-1a2b", "t-001", "trunk").unwrap();

    assert_eq!(
        one.path,
        fx.factory()
            .join("worktrees/coding/s-030-t-001")
            .canonicalize()
            .unwrap()
    );
    assert_eq!(one.branch, "foundry/sprint-s-030/t-001");
    assert_eq!(hot.path.file_name().unwrap(), "hotfix-hf-1a2b-t-001");
    assert_eq!(hot.branch, "foundry/hotfix-hf-1a2b/t-001");
    fs::write(one.path.join("app.txt"), "changed in one\n").unwrap();
    assert_eq!(
        fs::read_to_string(two.path.join("app.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );
    assert_eq!(
        fs::read_to_string(fx.repo().join("app.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );
    assert_eq!(
        git(&two.path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "foundry/sprint-s-030/t-002"
    );
    assert!(!manager.is_clean(&one.path).unwrap());
    assert!(manager.is_clean(&two.path).unwrap());

    assert!(
        manager.coding("s-030", "t-001", "trunk").is_err(),
        "the same worktree twice"
    );
    assert!(manager.coding("s-030", "t-003", "--upload-pack=x").is_err());
    assert!(manager.coding("s-030", "t-003", "main..x").is_err());
}

#[test]
fn a_review_worktree_is_detached_at_the_pr_head_and_follows_a_new_head() {
    let fx = fixture();
    let repo = fx.repo();
    git(&repo, &["switch", "-q", "-c", "feature"]);
    let head = commit(&repo, "app.txt", "one\nTWO\nthree\n", "change");
    git(&repo, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
    git(&repo, &["switch", "-q", "trunk"]);
    git(&repo, &["branch", "-q", "-D", "feature"]);
    git(&repo, &["fetch", "-q", "origin", "refs/pull/7/head"]);

    let manager = fx.manager();
    let review = manager.review(7, &head).unwrap();

    assert_eq!(review.file_name().unwrap(), "pr-7");
    assert!(
        review.starts_with(
            fx.factory()
                .join("worktrees/review")
                .canonicalize()
                .unwrap()
        )
    );
    assert_eq!(git(&review, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git(&review, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "HEAD",
        "detached"
    );
    assert_eq!(
        fs::read_to_string(review.join("app.txt")).unwrap(),
        "one\nTWO\nthree\n"
    );

    let trunk = git(&repo, &["rev-parse", "trunk"]);
    let again = manager.review(7, &trunk).unwrap();
    assert_eq!(again, review);
    assert_eq!(
        git(&review, &["rev-parse", "HEAD"]),
        trunk,
        "a new head replaces the old checkout"
    );

    assert!(manager.review(8, "not-a-sha").is_err());
    assert!(
        manager.review(8, &"f".repeat(40)).is_err(),
        "a head that is not here"
    );
    assert!(!fx.factory().join("worktrees/review/pr-8").exists());
}

#[test]
fn a_checkpoint_commits_every_edit_without_running_hooks() {
    let fx = fixture();
    let manager = fx.manager();
    let wt = manager.coding("s-030", "t-001", "trunk").unwrap();
    let marker = fx.root.join("hook-ran");
    let hook = format!("#!/bin/sh\ntouch {}\n", marker.display());
    let hooks = fx.repo().join(".git/hooks");
    for name in [
        "pre-commit",
        "post-commit",
        "commit-msg",
        "post-checkout",
        "post-rewrite",
    ] {
        fs::write(hooks.join(name), &hook).unwrap();
        fs::set_permissions(hooks.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let elsewhere = fx.root.join("planted-hooks");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("post-commit"), &hook).unwrap();
    fs::set_permissions(
        elsewhere.join("post-commit"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    git(
        &fx.repo(),
        &["config", "core.hooksPath", elsewhere.to_str().unwrap()],
    );
    let monitor = fx.root.join("fsmonitor.sh");
    fs::write(&monitor, &hook).unwrap();
    fs::set_permissions(&monitor, fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &fx.repo(),
        &["config", "core.fsmonitor", monitor.to_str().unwrap()],
    );

    fs::write(wt.path.join("app.txt"), "edited\n").unwrap();
    fs::write(wt.path.join("new.txt"), "untracked\n").unwrap();
    let sha = manager
        .checkpoint(&wt.path, "wip: preempt checkpoint")
        .unwrap();

    assert!(!marker.exists(), "a planted hook or fsmonitor ran");
    let sha = sha.expect("there was something to commit");
    assert_eq!(git(&wt.path, &["rev-parse", "HEAD"]), sha);
    assert_eq!(
        git(&wt.path, &["log", "-1", "--format=%s"]),
        "wip: preempt checkpoint"
    );
    assert_eq!(git(&wt.path, &["show", "HEAD:new.txt"]), "untracked");
    assert!(manager.is_clean(&wt.path).unwrap());
    assert_eq!(
        manager
            .checkpoint(&wt.path, "wip: preempt checkpoint")
            .unwrap(),
        None,
        "nothing left to commit"
    );
    assert!(manager.checkpoint(&wt.path, "two\nlines").is_err());
    assert!(!marker.exists());
}

#[test]
fn a_clean_rebase_moves_the_branch_and_a_conflict_is_aborted_and_reported() {
    let fx = fixture();
    let manager = fx.manager();
    let clean = manager.coding("s-030", "t-001", "trunk").unwrap();
    let clash = manager.coding("s-030", "t-002", "trunk").unwrap();
    commit(&clean.path, "other.txt", "mine\n", "task one");
    let before = commit(&clash.path, "app.txt", "one\nMINE\nthree\n", "task two");
    let repo = fx.repo();
    let upstream = commit(&repo, "app.txt", "one\nTHEIRS\nthree\n", "upstream");

    let moved = manager.rebase_onto(&clean.path, "trunk").unwrap();
    let Rebase::Clean { head } = moved else {
        panic!("{moved:?}")
    };
    assert_eq!(git(&clean.path, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&clean.path, &["rev-parse", "HEAD~1"]), upstream);

    let stopped = manager.rebase_onto(&clash.path, "trunk").unwrap();
    assert_eq!(
        stopped,
        Rebase::Conflicts {
            files: vec!["app.txt".into()]
        }
    );
    assert_eq!(
        git(&clash.path, &["rev-parse", "HEAD"]),
        before,
        "the branch is as it was"
    );
    let git_dir = PathBuf::from(git(&clash.path, &["rev-parse", "--absolute-git-dir"]));
    assert!(
        !git_dir.join("rebase-merge").exists() && !git_dir.join("rebase-apply").exists(),
        "no half-done rebase"
    );
    assert!(manager.is_clean(&clash.path).unwrap());
    assert!(manager.rebase_onto(&clash.path, "-i").is_err());
}

#[test]
fn cleanup_leaves_no_worktree_or_branch_behind() {
    let fx = fixture();
    let manager = fx.manager();
    let repo = fx.repo();
    let one = manager.coding("s-030", "t-001", "trunk").unwrap();
    let hot = manager.hotfix_coding("hf-1a2b", "t-001", "trunk").unwrap();
    fs::write(one.path.join("app.txt"), "dirty\n").unwrap();
    let trunk = git(&repo, &["rev-parse", "trunk"]);
    let review = manager.review(9, &trunk).unwrap();

    for path in [&one.path, &hot.path, &review] {
        manager.remove(path).unwrap();
    }
    fs::create_dir_all(fx.factory().join("worktrees/coding/stale")).unwrap();
    manager.prune().unwrap();
    manager.delete_branch(&one.branch).unwrap();
    manager.delete_branch(&hot.branch).unwrap();

    assert_eq!(worktree_paths(&repo), [repo.to_str().unwrap()]);
    assert_eq!(foundry_branches(&repo), "");
    assert!(!one.path.exists() && !hot.path.exists() && !review.exists());
}

#[test]
fn only_foundry_branches_and_worktrees_can_be_removed() {
    let fx = fixture();
    let manager = fx.manager();
    let repo = fx.repo();
    git(&repo, &["branch", "keep-me"]);
    for branch in ["trunk", "keep-me", "--upload-pack=x", "foundry/other"] {
        assert!(manager.delete_branch(branch).is_err(), "{branch}");
    }
    assert!(git(&repo, &["branch", "--list", "keep-me"]).contains("keep-me"));

    let outside = fx.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    for path in [
        repo.clone(),
        outside.clone(),
        fx.factory().join("worktrees"),
        fx.factory().join("worktrees/coding/../../.."),
    ] {
        assert!(manager.remove(&path).is_err(), "{}", path.display());
        assert!(
            manager.checkpoint(&path, "wip").is_err(),
            "{}",
            path.display()
        );
    }
    assert!(repo.exists() && outside.exists());

    let link = fx.factory().join("worktrees/coding/linked");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(manager.remove(&link).is_err(), "a link that leads outside");
    assert!(outside.exists());
}

#[test]
fn a_linked_worktrees_folder_is_refused() {
    let fx = fixture();
    let elsewhere = fx.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::remove_dir_all(fx.factory().join("worktrees")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, fx.factory().join("worktrees")).unwrap();

    assert!(fx.manager().coding("s-030", "t-001", "trunk").is_err());
    assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
}

#[test]
fn a_worktree_whose_git_pointer_was_changed_is_refused() {
    let fx = fixture();
    let manager = fx.manager();
    let wt = manager.coding("1", "t-1", "trunk").unwrap();
    let pointer = wt.path.join(".git");
    let real = fs::read_to_string(&pointer).unwrap();
    let elsewhere = fx.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    git(&elsewhere, &["init", "-q"]);

    fs::write(
        &pointer,
        format!("gitdir: {}\n", elsewhere.join(".git").display()),
    )
    .unwrap();
    assert!(manager.checkpoint(&wt.path, "work").is_err());

    fs::remove_file(&pointer).unwrap();
    assert!(manager.checkpoint(&wt.path, "work").is_err());

    git(&wt.path, &["init", "-q"]);
    assert!(manager.checkpoint(&wt.path, "work").is_err());

    let (dirs, refused) = manager.worktree_dirs().unwrap();
    assert!(dirs.is_empty());
    assert_eq!(refused, std::slice::from_ref(&wt.path));

    fs::remove_dir_all(&pointer).unwrap();
    fs::write(&pointer, real).unwrap();
    assert!(manager.checkpoint(&wt.path, "work").is_ok());
}
