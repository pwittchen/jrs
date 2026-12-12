//! The paths a git revision changed, for `--since`
//! (`specs/WORKSPACES.md` §6.5).
//!
//! jrs drives `git` the way it drives the JDK's tools: a process per question,
//! its output read back. What it asks is which files differ between where the
//! current branch left the revision's and the working tree, so that a
//! workspace can tell which members to act on.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;

use crate::error::{JrsError, Result};
use crate::toolchain::{CapturedOutput, run_captured};
use crate::ui::Ui;

/// Every file under `root` that differs between the merge base of `rev` and
/// `HEAD` and the working tree, relative to `root` and `/`-separated, sorted:
/// what the branch committed since it left `rev`, what is changed in tracked
/// files but not committed, and what is untracked and not ignored.
///
/// A rename is its two paths, the one it left and the one it went to, and a
/// deletion is the path it deleted. Files outside `root` are not reported: a
/// workspace in a subdirectory of a repository has no members up there.
///
/// # Errors
///
/// [`JrsError::Usage`] when `git` cannot be run, `root` is not in a git work
/// tree, `rev` names no commit, or `rev` and `HEAD` have no common ancestor,
/// as in a shallow clone that is too shallow to reach one.
pub fn changed_paths(ui: &Ui, root: &Path, rev: &str) -> Result<Vec<String>> {
    let inside = git(ui, root, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.ok() || inside.stdout.trim() != "true" {
        return Err(JrsError::usage(format!(
            "`--since` compares against a git revision, and {} is not in a git work tree{}",
            root.display(),
            says(&inside)
        )));
    }

    let commit = git(
        ui,
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )?;
    if !commit.ok() {
        return Err(JrsError::usage(format!(
            "`--since {rev}`: git knows no commit called `{rev}` in {}\n\n\
             name a branch, a tag or a commit, such as `origin/main`; in a CI checkout, fetch \
             it first, as with `git fetch origin main`",
            root.display()
        )));
    }

    let base = git(ui, root, &["merge-base", commit.stdout.trim(), "HEAD"])?;
    if !base.ok() {
        return Err(no_common_ancestor(ui, root, rev, &base));
    }

    let tracked = git(
        ui,
        root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--relative",
            "-z",
            base.stdout.trim(),
            "--",
        ],
    )?;
    let untracked = git(
        ui,
        root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    let mut paths = BTreeSet::new();
    for listing in [tracked, untracked] {
        if !listing.ok() {
            return Err(JrsError::usage(format!(
                "git could not list the files changed since `{rev}`{}",
                says(&listing)
            )));
        }
        paths.extend(
            listing
                .stdout
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_string),
        );
    }
    Ok(paths.into_iter().collect())
}

/// Why `rev` and `HEAD` have no merge base.
fn no_common_ancestor(ui: &Ui, root: &Path, rev: &str, merge_base: &CapturedOutput) -> JrsError {
    let shallow = git(ui, root, &["rev-parse", "--is-shallow-repository"])
        .is_ok_and(|out| out.ok() && out.stdout.trim() == "true");
    if shallow {
        return JrsError::usage(format!(
            "`--since {rev}`: this is a shallow clone, and it holds no common ancestor of \
             `{rev}` and HEAD, so what changed since `{rev}` cannot be told\n\n\
             fetch more history, with `git fetch --deepen=<commits>` until the two meet or \
             `git fetch --unshallow`; in GitHub Actions, check out with `fetch-depth: 0`"
        ));
    }
    if merge_base.status == 1 {
        return JrsError::usage(format!(
            "`--since {rev}`: `{rev}` and HEAD share no history, so there is no point to \
             compare from"
        ));
    }
    JrsError::usage(format!(
        "git could not compare `{rev}` with HEAD{}",
        says(merge_base)
    ))
}

/// A blank line and what git said, or nothing when it said nothing.
fn says(out: &CapturedOutput) -> String {
    let said = out.stderr.trim();
    if said.is_empty() {
        String::new()
    } else {
        format!("\n\ngit says: {said}")
    }
}

/// Run `git` in `root`, without taking the repository's optional locks: a
/// build must not make another git process's `index.lock` fail.
fn git(ui: &Ui, root: &Path, args: &[&str]) -> Result<CapturedOutput> {
    let mut command: Vec<&OsStr> = vec![
        OsStr::new("--no-optional-locks"),
        OsStr::new("-C"),
        root.as_os_str(),
    ];
    command.extend(args.iter().map(OsStr::new));
    run_captured(ui, Path::new("git"), &command)
        .map_err(|e| JrsError::usage(format!("`--since` needs git: {e}")))
}
