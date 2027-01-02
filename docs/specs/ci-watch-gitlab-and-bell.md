# The CI watcher on GitLab, and its notification — Spec

Status: v0.1, draft (2027-01-01). Builds on [ci-watch-through-store.md](ci-watch-through-store.md), [docker.md](docker.md) and [tray.md](tray.md).

Theme: Orchestration

Kind: new

## 1. What it is

A GitLab project's merge requests go through the same CI watcher pass as a GitHub project's pull requests: the same facts sent to the store, the same instructions run, the same rules about who may be pushed to. And what the store says should ring a bell is shown as a desktop notification with its own title and body, not only logged.

## 2. Decisions

- **[Decided]** (2027-01-01) "The GitLab host, so a GitLab project's checks, open pull requests and reruns go through the same pass as GitHub." GitLab is watched. This replaces "GitLab: not watched, as in TS" (2026-11-16, [ci-watch-through-store.md](ci-watch-through-store.md) section 5).
- **[Decided]** (2027-01-01) "A notification bell with its own title and body instead of logging the store's lines."
- **[Decided]** Fail closed; only the store's named computer watches; never push to a fork or to a merge request that may not be pushed to; never rebase or force-push; no verdict or attempt memory on the computer.
- **[Proposal]** Who may be pushed to is the same rule as GitHub, with GitLab usernames: a `retaskable/` or `claude/` branch, an author on `ciWatchAllow`, or the account `glab` is signed in as. Before, only branch names could match on GitLab.
- **[Proposal]** The host is `ci_pass::GlabCiHost` in `src/ci_pass/gitlab.rs`; `host_for` picks it for `codeHost.kind` `gitlab`. A plain remote or local project keeps `NoCommitChecks`.

**What has to exist first.** The pass starts only when the computer knows the project's backlog id, which today is GitHub's repository id (`src/repo_id.rs`). A GitLab project has none, so the pass does not start on one until the store can name a GitLab project's backlog. That is Retaskable.com's to specify and is not part of this item. This item builds and tests the host against a fake `glab` and the fake store, and invents no id.

Not in this item: a piece's `watch` run, publishing and merging stay GitHub-only.

## 3. Behavior, in build order

Two slices: the GitLab host, then the notification.

1. **The calls** (`src/ci_pass/gitlab.rs`). All through `glab api` in the project's checkout, each checked by `host_call::guard` first, each on a blocking thread. `:id` is `ProjectConfig::host_ref()`, URL-encoded. Every line here is a **[Proposal]**:

| `CiHost` call | GitLab |
|---|---|
| `open_pulls` | `projects/:id/merge_requests?state=opened&target_branch=<base>&per_page=100` (at most 100). `iid` is the number, `source_branch` the branch, `sha` the head, `author.username` the author, `has_conflicts` conflicting. A fork is `source_project_id` unlike `target_project_id`; a row missing either counts as a fork. |
| `checks` | `projects/:id/repository/commits/:sha/statuses`, every page. Jobs with `allow_failure` don't count. Any `failed` or `canceled` is fail; else any `created`, `waiting_for_resource`, `preparing`, `pending`, `running` or `scheduled` is pending; else pass (`success`, `skipped`, `manual`). No status at all is pending with `nothing_reported`, so `ciGraceMinutes` applies as on GitHub. |
| A failed job's log | `projects/:id/jobs/:job/trace`, cut and limited as GitHub's logs are (at most 10, 4000 each). |
| `rerun`, `force` | `POST projects/:id/pipelines/:pipeline/retry` for each pipeline of that head with a failed or cancelled job. `ok` when one went. |
| `rerun`, `stuck` | The head's leases freed as now, then `POST .../cancel` on its running pipeline when hung, then `retry`. |
| `login` | `glab api user`'s `username`, kept only once read and not empty. |
| `base_ci_red` | The same `checks` read on the base's head; only `failed` counts. |
| `latest_ci_comment` | None. |

2. **The git steps** (`base_head`, `merge_main`, `fix_tree`) are the ones GitHub's host uses, moved to where both can call them. Pushes stay plain. The judge and fix prompts name no `gh` command on a GitLab project.
3. **The pass and the Fix button** are unchanged: same store op, same four steps per head, same refusals in the same words, same pacing. GitLab projects use no `ci-ready` label, and their merge requests are not put in `health`'s `openChanges` **[Proposal]**. A `glab` that is missing or signed out fails that pass with the reason logged, and sends nothing to the store.
4. **Tests** (`src/ci_pass/tests/gitlab.rs`, rewritten; a fake `glab` that records calls): each status mapping and "nothing reported"; open merge requests parsed, fork and missing fields included; `force` and `stuck` reruns; a red judged and fixed through the same pass; a fork only reported; `mayPush` for each rule; a signed-out `glab` sends no `ci_result`; no `gh` process on a GitLab project; a GitHub project unchanged.
5. **The notification** (`ClaudeCiWatch::bell`, `src/orchestrator/ci_watch_host.rs`, `src/notify.rs`). Each of the store's `bells` is shown once with `notify::notify_titled(title, body, &[])`, the store's words unchanged. **[Proposal]** The line is still logged. It is shown only while the tray is up; with no tray (a terminal, Docker) it is only logged. Title and body have control characters removed and are cut to 100 and 300 characters; on Linux `--` goes before them, so neither is read as an option. A missing notification tool is logged at debug and stops nothing.
6. **Tests:** a bell reaches the notifier with its own title and body (a fake notifier); two bells show twice; no tray shows none and logs each; the Linux arguments with a title starting `-`; long text cut on a character boundary.

## 4. Acceptance

- Against a fake `glab` and the fake store, a GitLab project's red merge request is judged, rerun or fixed as a GitHub one is, with no `gh` process started.
- A fork's merge request is never pushed to; no push is forced; the store unreachable means nothing is run.
- A GitLab project with no backlog id starts no pass and logs no error each pass.
- A store bell appears as a notification with the store's title and body while the tray is up.
- Both ship switched on, with no release flag ([no-agent-flags.md](no-agent-flags.md)); the way back is releasing the previous behaviour again.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass, and the program is then released as usual.

Quality rules touched: Your computer, least privilege (the watcher may now push to GitLab branches, under GitHub's rules and only there).

System Design impact: `src` grows by about 400 lines (GitLab host about 360, notification about 40), in its own file; no part passes its size limit.
