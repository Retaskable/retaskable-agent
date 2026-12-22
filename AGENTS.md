# retaskable-agent

The Retaskable agent, in Rust: it runs on a contributor's own computer, next to their repo, Claude Code/Cursor/Codex
and their build tools, orchestrating backlog work, a CI runner and a Chat Agent — the only agent since 2026-11-19,
when the TypeScript agent (Retaskable.com's `agent/`) and the Electron desktop app were retired. [retaskable.com](https://github.com/Retaskable/Retaskable.com)
is the separate web/control-plane repo: its specs stay the source for the store, the website and the app, while
this repo's [docs/specs](docs/specs/agent.md) are the source of truth for everything the agent does. See the Specs
section below for how specs are kept in sync and split.

## Commands

- `cargo run` — run the agent
- `cargo fmt --check` / `cargo fmt` — format (see Gotchas for formatting a single file)
- `cargo clippy --all-targets -- -D warnings` — lint, warnings deny
- `cargo test` — tests
- Before committing: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test` must all pass.

## Conventions

- Windows-first, but must also run on Linux and macOS: use `std::path`, never a hardcoded `/` or `\`.
- Orchestration only via `claude -p`, `cursor-agent -p`, `pi`, `codex exec`, `opencode run` or `smart-coder agent`,
  plus `git` and the code host's CLI (`gh`/`glab`). Never OpenCode's `--auto` or smart-coder's `--yolo`. No DB, no
  queue — but "no DB" means nothing heavy the end user has to install or run (no Postgres/Redis/SQLite server, no
  separate service); a local cache file or a library embedded in the binary (e.g. tree-sitter grammars) is fine.
- Claude always runs with `--permission-mode auto`, never `--dangerously-skip-permissions`. Codex sessions always run
  in Codex's own sandbox (`read-only`/`workspace-write`), never `--dangerously-bypass-approvals-and-sandbox` or
  `--danger-full-access`.
- State transitions are plain code.
- The HTTP port serves only `GET /api/health` and the settings page, never a command; it binds `127.0.0.1` only, and
  the cloud link is outbound only.
- Every project has a shared backlog. There is no local mode and no fallback when the store can't be reached (fail
  closed).
- No release flags in agent code. Ship a new behaviour On and never write its Off path: flags belong to the app and
  the Worker. A test in `cargo test` (`src/no_flags.rs`) fails on a flag read. See
  [docs/specs/no-agent-flags.md](docs/specs/no-agent-flags.md).
- Before you say a change that touches the site works, or merge it, test it end to end locally: Retaskable.com's
  site with `npm run dev` (http://localhost:8787), a separate test agent linked only to it (its own
  `RETASKABLE_DATA_DIR` and settings port, never the computer's real agent), and the real pages driven headlessly
  with Playwright, with screenshots and the test agent's log. Unit tests, the Sample's data and agent-only runs
  don't count. Say plainly what was and wasn't tested end to end.
- Keep a process-spawning boundary thin and untested (e.g. `run_devices_l`, `setup_check::run_timeout`); put real
  test coverage on the pure functions on either side of it.

## Gotchas

- A `#[serde(default = "fn")]` field is filled in at parse time, unconditionally — this silently defeats any later
  "if the config didn't set this, use X" runtime logic (e.g. an environment-aware default), because the field never
  looks empty by the time that logic runs. Use `Option<T>` instead so "absent from file" stays distinguishable from
  "set to the serde default", and resolve the real fallback later with runtime context.
- Path-boundary checks ("is this still under that root"): `std::path::absolute` does not resolve `..` on POSIX (it
  only prepends the cwd for a relative path) — fold `.`/`..` components lexically by hand rather than trusting
  `absolute()` + `strip_prefix()`. macOS resolves `/var` to `/private/var` (and `/tmp` similarly) under
  `canonicalize` — canonicalize every path on both sides of a boundary comparison, not just the target. `Path::is_absolute()`
  only recognizes the host's own notion of absolute (a POSIX `/etc/passwd` string is NOT absolute on Windows) — for
  a config value that isn't tied to the host OS, also check for a leading `/` explicitly.
- A lane's local branch can already be rebased onto fresh `origin/main` before a session even starts, leaving the
  remote PR branch diverged on older history — a push then fails as a non-fast-forward, which is not the same as
  uncommitted work. Fix with `git merge origin/<branch> --no-edit` and resolve conflicts (never force-push). Watch
  for git's rename detection fabricating a duplicate file when `origin/main` has since split a file the remote branch
  still has as one monolith.
- `rustfmt.toml` has no `edition` key, and bare `rustfmt <file>` doesn't read `Cargo.toml`'s `edition = "2024"` — pass
  `rustfmt --edition 2024 <file>` when formatting a single file (plain `cargo fmt` over the whole crate is fine).
- A `SIGSEGV`/`signal: 11` from `rustc`/`clippy-driver`/LLVM building this crate's own lib/test target, with no real
  diagnostic, is usually a host-memory/LLVM flake on the shared CI runner, not a code bug — reproduce the exact check
  step locally in the pinned `rust:1-bookworm` image with a fresh, unshared target dir before suspecting your diff.

## Workflow

PRs are checked by the shared agent-ci runner (the same mechanism as Retaskable.com: `.agent-ci/image` +
`.agent-ci/checks.sh`, running `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`).
Open PRs from a branch not starting `retaskable/`, and label only `automerge` — a green PR is squash-merged
automatically. On a conflict, merge `origin/main` into your branch and push normally; never rebase or force-push.
(`.woodpecker/ci.yaml` still runs the same checks too, during the transition off Woodpecker.)

## Specs
- `docs/specs/` describes how the system is meant to work, and why. It is not a ticket list: a reader who has never seen the code should be able to predict the code from the spec.
- One file per subsystem, named by slug (`agent.md`, `engines.md`, ...) — keep this repo's established flat naming rather than `NN-slug.md`. Shape: `# Title — Spec`, then `Status:`, `Theme:`, `Kind:` lines, then body. Name the paths/modules it governs.
- Keep this repo's own `Status:` convention — a version plus the date of the last substantive change inline (e.g. `Status: v0.5, trimmed for the agent: ...`) — instead of switching to separate `Status`/`Updated` lines; it already carries both pieces of information.
- Change the spec in the same commit as the code it governs, and update `Status` (version and date). A new subsystem needs a spec. When code and spec disagree, fix one of them; don't leave them apart.
- A spec over 40,000 characters splits into `docs/specs/<name>/NN-<slug>.md`, one file per `##` section, with `<name>.md` kept as an index linking each section (this repo already does this, e.g. `agent.md`/`agent/`, `engines.md`/`engines/`). Move the text; don't rewrite it.

## File size
- Source files over 500 lines: consider splitting. Keep every file touched by a slice at or under 1000 lines, not just newly-added ones — split feature-specific logic into its own module rather than growing a shared one (e.g. `src/lanes.rs`). Lockfiles, generated and vendored code are exempt.

## Duplication
- Before writing a new function or type, search this repo (and sibling crates/packages) for one that already does the job; reuse or extend it.
- Before committing 40+ added lines, take a distinctive 3-word phrase from each new function/type, search the workspace for it, and merge any duplicate you find instead of shipping both.

## Keeping this file current
- When you're corrected about how this repo works, or hit a non-obvious gotcha, add a terse bullet here (or to the nearest nested AGENTS.md) in the same change.
