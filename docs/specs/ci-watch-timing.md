# Watch timing, GitHub's rate limit and Run now — Spec

Status: v0.1, draft (2027-01-01). Builds on [ci-watch-through-store.md](ci-watch-through-store.md), [pieces.md](pieces.md) and [compliance-scan.md](compliance-scan.md).

Theme: Orchestration

Kind: new

## 1. What it is

Three rules around the CI watcher: how often a watch reads CI, what the computer does when GitHub says its rate limit is used up, and how a Run now press reaches it.

## 2. Decisions

- **[Decided]** (2027-01-01) "The 45-second watch reads honouring resumeAfter, the 5-minute GitHub rate-limit gate, and Run now arriving only as a store task with no local handler."
- **[Decided]** (2026-11-11) After a GitHub "rate limit exceeded" answer, the computer makes no `gh` call for 5 minutes, then tries one. A failed call is not remembered as no access: only a `404` is, and that is the store's.
- **[Decided]** (2026-11-11) Run now goes through the store: the store takes the button's request (`job_run`) and hands the computer the chore as a task; the computer has no `chore_run` handler.
- **[Proposal]** "45 seconds" is the default of the store's `watchSeconds` (15 to 600), as built since 2026-11-19 ([pieces.md](pieces.md)); a store push still reads at once, at most every 5 seconds.

## 3. Behavior, in build order

### 3.1 The watch run's reads (built; as built)

- `src/orchestrator/watch_run/` reads a change's checks every `watchSeconds` (45 by default), or at once on a `work_available` push, never within 5 seconds of the last read.
- A `gh` error waits one minute (`GH_RETRY`, what `resumeAfter` was in the TS agent). No push shortens that wait. The store's `ghErrorsMax` errors in a row end the watch `failed`.
- Anything left: tests that a second read doesn't start before the 45 seconds, and that a push during an error's minute starts no read (`watch_run/tests.rs`).

### 3.2 The rate-limit gate (to build)

1. **The gate** (`src/gh_limit.rs`): one per running program, with a clock a test can set. A `gh` answer that `is_limited` closes it for 5 minutes. While closed, a `gh` call fails at once with an error naming the seconds left, and starts no process. Then exactly one call is let through; others still fail until it returns. Limited again closes it for another 5 minutes; any other answer opens it.
2. **Every `gh` call** checks the gate where it calls `host_call::guard`, including `ask_reset`; every place that reads a failed `gh`'s output tells the gate (`gh_limit::saw`). The gate's error is never recorded as `host_call_undefined`. `glab` and `git` are not gated, nor are commands a coding session runs itself.
3. **[Proposal] What waits.** A watch run sleeps until the gate opens, still stopping when told and still ending at its time limit; that wait doesn't count toward `ghErrorsMax`. The merge run waits the same way and counts no merge retry. The CI watcher's pass ends, sends no `ci_result` and logs it once. A Fix press ends `failed` with the gate's words. Anything else fails as for any `gh` error, with those words.
4. **Tests** (fake `gh`, set clock): limited; waiting with no process started; one let through; limited again; opened by a success and by another error; two callers at the reopening; a watch not failed by five gated reads; a pass sends nothing; no `gh` call site skips the gate (a source check like `src/no_flags.rs`).

### 3.3 Run now (built; as built, with its tests to confirm)

- The app's button reaches the store's `job_run { kind }`. The store applies its own refusals (paused, one running, one in the last 10 minutes, nothing configured) and gives the computer the chore as a task at its next `health`.
- `src/orchestrator/driver/job_tasks.rs` runs it as a scheduled job, one at a time. A `job` carries only `kind`, `day` and `args` ([daily-lighthouse.md](daily-lighthouse.md)). A refusal only the computer can know ends the task `refused` with words; storing and clearing it is the store's.
- There is no `chore_run` handler and no 10-minute gap kept on the computer: a pushed `chore_run` is answered as the site's own command (`src/commands.rs`). A computer that sends no `can` for it is never handed the task.
- Anything left: tests that a Run now task runs, that a refused one ends with its words, and that a pushed `chore_run` runs nothing.

## 4. Acceptance

- With the default numbers and no push, one watch reads no more often than every 45 seconds, and waits a minute after a `gh` error.
- After a "rate limit exceeded" no `gh` process starts for 5 minutes; then one does.
- A rate-limited answer is never remembered as no access, and never ends a watch by itself.
- Run now starts only from a store task.
- The gate ships switched on, with no release flag ([no-agent-flags.md](no-agent-flags.md)); the way back is releasing the previous behaviour again.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass, and the program is then released as usual.

Quality rules touched: none.

System Design impact: `src` grows by about 150 lines (the gate and its call sites); no part passes its size limit.
