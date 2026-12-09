---
name: security-deps-fix
description: Run `cargo audit`, collect every advisory it reports (vulnerabilities, and the unsound, unmaintained and yanked warnings) and fix them by moving the affected crates to a patched version — `cargo update -p` within the manifest's ranges first, a raised floor in `Cargo.toml` where a yanked or vulnerable release must never be picked again, and a decision for the user where only a major bump or a replacement crate would help. Verifies the result against the CI checks and leaves the changes uncommitted with a suggested commit message. Use when the user asks to fix cargo audit, fix security advisories, fix vulnerable or yanked dependencies, or make the CI audit job pass.
argument-hint: "[optional: advisory IDs (RUSTSEC-…) or crate names to limit the fixes to]"
allowed-tools: Bash(cargo audit:*), Bash(cargo install cargo-audit:*), Bash(cargo update:*), Bash(cargo tree:*), Bash(cargo search:*), Bash(cargo info:*), Bash(cargo build:*), Bash(cargo test:*), Bash(cargo fmt:*), Bash(cargo clippy:*), Bash(cargo lint:*), Bash(git status:*), Bash(git diff:*), Bash(git log:*), Bash(git show:*), Bash(grep:*), Read, Edit, Grep, Glob
---

# Fix security dependency issues

Make `cargo audit` report nothing, by moving dependencies off the releases the
RustSec advisory database flags — without changing what jrs does.

CI's `audit` job (`.github/workflows/rust.yml`) runs a plain `cargo audit`
against *today's* advisory database, and `build` and every release job need
it. So an advisory published since the last run fails an unchanged commit, and
a tag too — which is why this comes up without any code having changed.

## Hard rules

- **Bump, don't silence.** No `audit.toml` / `.cargo/audit.toml`, no
  `--ignore RUSTSEC-…`, no `[advisories] ignore`, no change to the `audit` job
  in `rust.yml`. If an advisory truly cannot be fixed by a version, stop and
  hand it to the user (§2, *Needs a decision*) — ignoring one is their call.
- **No new dependencies, no removed ones, no replaced ones.** The crate list
  is a spec-level decision (SPEC §13, `CLAUDE.md`). Swapping a flagged crate
  for another, or adding a `[patch]`, is a proposal for the user, not a fix.
- **No major (semver-incompatible) bumps of a direct dependency on your own.**
  A `0.x → 0.(x+1)` or `x → x+1` bump of something in `[dependencies]` can
  change APIs and behaviour; propose it and stop on it. Compatible updates in
  `Cargo.lock`, direct or transitive, are fine.
- **Behaviour and determinism stay the same.** Jars stay byte-identical
  (sorted entries, fixed timestamps) — a `zip` or compression update is the
  one most likely to break that, so read its changelog if it moves.
- **Don't touch the version of jrs itself** (`[package] version`): tagging is
  the release process.
- **Don't commit and never push.** Leave the changes in the working tree; the
  user can run `/commit`.

## 1. Collect

Run `git status` first; if there are uncommitted changes, mention it and work
on top of them — never discard or stash them. Note whether `Cargo.toml` or
`Cargo.lock` is already modified, so the final diff can be read against it.

Make sure `cargo audit` is installed (`cargo audit --version`); if not,
`cargo install cargo-audit --locked`, as CI does. Then:

```
cargo audit
cargo audit --json        # the same, machine-readable, when the list is long
```

`cargo audit` fetches the latest advisory database first — that is the one
network access this skill needs. If the fetch fails, say so and stop: an audit
against a stale database proves nothing.

List each finding: advisory ID, kind (vulnerability / unsound / unmaintained /
yanked), crate and version, the patched versions (`Solution: Upgrade to …`),
and the dependency tree it prints. If `$ARGUMENTS` names advisories or crates,
keep only those. If there are none, say so and stop.

For each flagged crate find how it gets in:

```
cargo tree -i <crate>@<version> -e normal,build,dev --target all
```

Note whether it is direct (`Cargo.toml`, including `[dev-dependencies]` and
`[target."cfg(unix)".dependencies]`) or transitive, and which direct
dependency pulls it in — the commit message names it ("rustix, which
`terminal_size` pulls in").

## 2. Decide, crate by crate

Pick the smallest move that leaves no flagged release in the lockfile:

**`cargo update -p <crate>`** when a patched release is semver-compatible
with what every dependent asks for. This is the usual case for a transitive
crate. Use `--precise <version>` to land on the first patched release only when
the newest one would drag in unrelated churn; otherwise take the newest
compatible. `cargo update -p <crate>` with several versions in the tree needs
`<crate>@<version>`. Read what else the command moved (`git diff Cargo.lock`)
— it may update siblings of the same family (`serde`, `serde_core`,
`serde_derive` move together), which is expected.

**Raise the floor in `Cargo.toml`** as well when the flagged crate is a
direct dependency and the bad release is *yanked* or *vulnerable*: move the
version requirement to the patched release (`"1.0.229"` → `"1.0.230"`), so a
fresh resolve or a downstream `cargo install` without `--locked` cannot pick
the bad one again. Keep the existing style: full three-part versions, features
untouched. Transitive crates get no entry in `Cargo.toml` just to pin them.

**Update the direct dependency that pulls it in** when the patched transitive
release is outside what that dependency allows: `cargo update -p <direct>` to
its newest compatible release, then check whether it now admits the fix. If
only a new *major* of the direct dependency does, that is a decision.

**Needs a decision** — stop on it and list it in the report, with the options:

- the only fix is a semver-incompatible bump of a direct dependency (say what
  the changelog says breaks, and roughly what code it touches);
- no patched release exists (`Solution: No fixed upgrade is available!`), or
  the crate is flagged *unmaintained* with a successor named — say what the
  advisory recommends and whether the affected code path is even reachable
  from jrs (e.g. a feature jrs does not enable, a platform it does not ship
  on), which is the evidence the user needs to choose between waiting,
  replacing the crate, or an `ignore` with a stated reason;
- the update pulls in a new crate, raises the MSRV, or needs a newer
  toolchain than CI's.

Before writing any version, check it exists and is not itself yanked:
`cargo info <crate>@<version>` (or `cargo search <crate>`).

## 3. Apply and re-audit

Apply one crate (or one family) at a time, then re-run `cargo audit`. A bump
can clear one advisory and surface another (a new transitive release that is
itself flagged), and `cargo update` may need a second pass once a dependent
moved. Repeat until `cargo audit` exits clean for everything in scope.

Read the full `git diff Cargo.toml Cargo.lock`: only the flagged crates, their
families and what had to move with them. A lockfile diff that rewrites dozens
of unrelated crates means an over-broad `cargo update`; undo that with
`git diff`'s help (re-applying only the targeted updates to the original
`Cargo.lock`), never with a blanket `git checkout` that would lose the user's
own changes.

## 4. Verify

Run the CI checks; each must pass:

```
cargo audit
cargo build
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo lint
cargo test
```

- A dependency update can add a clippy or deprecation warning in jrs's own
  code; fix it as `/fix-warnings` would (local fix, or a local `#[allow]` with
  a reason), and mention it.
- `cargo test` needs a JDK for much of the build suite; tests without one skip
  with a `SKIPPED` line rather than failing. Report whether the JDK-backed
  tests ran — they are what exercise `zip`, `ureq` and the jar writer.
- If a test fails, find whether the update caused it (`git stash` is off
  limits; compare against the changelog of what moved) and fix the cause or
  move that crate back and list it under *Needs a decision*. Never change a
  test to make it pass.
- CI's `reproducible` job compares packaged jars across two checkouts; it
  cannot run here. If `zip`, `flate2`/`miniz_oxide` or anything else on the
  jar-writing path moved, say so in the report so the user watches that job.

## 5. Report

End with a short summary:

- **Fixed**: per advisory — ID, kind, crate `old → new`, how it gets in
  (direct, or via which dependency), and whether `Cargo.toml`'s floor moved.
- **Needs a decision**: advisories left open, with the options and the
  evidence from §2.
- The verification results, including the `SKIPPED` count from `cargo test`.
- A suggested commit message in the repository's style — a short imperative
  subject naming the crates, a body saying what `cargo audit` flagged and why
  and where each one went, no AI attribution — for example (`6ad36ab`):

  ```
  Update rustix and serde off their audit warnings

  `cargo audit` flagged rustix 1.1.4, which `terminal_size` pulls in, as
  unsound (RUSTSEC-2026-0486: its xattr functions mark unwritten bytes
  as initialized for a zero-length buffer), and serde, serde_core and
  serde_derive 1.0.229 as yanked. rustix goes to 1.1.6 and serde to
  1.0.230, and the manifest's serde floor moves with it so the yanked
  release cannot be picked again.
  ```

Don't commit; mention `/commit` if there are changes.
