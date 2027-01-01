# A daily Lighthouse chore — Spec

Status: v0.6 (2027-01-01: sections 2 to 4 written up again against the Rust agent, where the run is a `lighthouse` job the store sends ([pools.md](pools.md) section 3f); section 6 adds proposals for its gaps). Previously v0.5 (2026-10-25: the day's findings a run produces are still the agent's `summarize`, but the 14-day trend, the first page's `a11y` and `security` views and the finished `lighthouse` summary are the store's own computation from the computer's raw result, not the agent's; item `summaries-move-to-store`, [last-local-state.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/last-local-state.md) section 3.4). Previously v0.4, backlog id daily-lighthouse. On for this repo since 2026-10-06 (`lighthouse: { enabled: true, pages: ["/"] }` in the project's settings, on `https://staging.retaskable.com`). Trimmed for the agent: when the chore is due, the trend and views, the switch and the screens are the store's, the hub's or the app's. Section 2's **[Decided]** lines are what the human asked for; the **[Proposal]** lines fill the gaps and are the human's call. Adds a scheduled chore to the agent's chores ([agent.md](agent.md) section 6.7).

Theme: Orchestration

Kind: new

## 1. What it is

A Lighthouse run on staging on 2026-10-04 found a slow first load on phones and a few clean-ups ([expo-web-speed.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/expo-web-speed.md), [lighthouse-tidy.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/lighthouse-tidy.md)). Nobody would have noticed without running it by hand. This step has the agent run Lighthouse on the project's staging site once a day, and turn anything new it finds into a spec draft in the Inbox, the same way the `specs` chore does.

**What it costs.** Lighthouse itself is free: it is a command run on the agent's own machine, about a minute of CPU for each page and form factor, with no model involved. A model runs only when there is something new to write up: one spec-draft session on the chore tier (Sonnet, section 7.1 of agent.md), typically well under a dollar. A day with nothing new costs nothing.

## 2. Decisions

- **[Decided]** Lighthouse runs as a daily chore, if that's possible and not too costly (it is; see section 1).
- **[Decided]** What it finds becomes specs to fix it.
- **[Proposal]** **What is measured**: each page in the project's `lighthouse.pages` (paths, default `["/"]`), on the staging deploy's `url` ([environments.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/environments.md), `deploy.staging.url`), with Lighthouse's mobile and desktop presets. No staging url: the run is refused, and says why. For this repo: `["/"]` (the app is served from the root).
- **[Proposal]** **When, and who starts it**: the server ([jobs-on-server](https://github.com/Retaskable/Retaskable.com/tree/main/docs/specs/jobs-on-server)). It picks the day, the hour (`lighthouse.hour`, default 06:00, in the project's time zone), honours a pause, allows one run a day per repo, and sends the computer a task whose `job` is `lighthouse`. The agent has no schedule, takes no lock and asks nothing; with no task, nothing runs (fail closed).
- **[Proposal]** **What counts as a finding**: a failing audit (score under 0.9, not informative, not manual, not "not applicable", not an error), an informative audit naming a `High` severity problem, or a category score under `lighthouse.minScore` (default 90). Findings about other origins' scripts are dropped: we can't fix them. So are `is-crawlable` and the SEO score, which staging fails on purpose (section 5).
- **[Proposal]** **New only, one draft a day**: each finding has a key (`<page> <preset> <audit id>`, or `<page> <preset> score <category>`). The store keeps the keys with the draft each went into. A finding isn't written up again while its draft is open or merged, or was rejected less than 30 days ago. All of a day's new findings go into one draft, which counts toward the `specs` chore's limit of 2 open drafts. All of this is the store's; the agent sends every finding of the run, known or not.
- **[Proposal]** **Nothing new**: no session, nothing in the Inbox.
- **[Proposal]** **Lighthouse and Chrome**: run with `npx --yes lighthouse@12` (a pinned major) and the machine's Chrome or Chromium (`CHROME_PATH` from the agent's environment if set, else Lighthouse's own lookup). With none found, the run is refused with "Lighthouse needs Chrome on this computer", and the agent stops reporting that it has Chrome for that project until it restarts.
- **[Proposal]** `lighthouse: { enabled, pages, hour, minScore }` is a project setting kept in the store, off by default ([project-settings-on-server.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/project-settings-on-server.md)); the switch and the pages are on the Chores screen of the Expo app. The agent reads the setting; it keeps no copy of its own, and it doesn't use `hour`.

## 3. Behavior (as built)

Code: `src/jobs/lighthouse.rs` (the job), `src/lighthouse/run.rs` (one run, report files, pruning), `src/jobs/lighthouse_summary.rs` (a report into scores and findings), `src/jobs/lighthouse_reports.rs` (the upload), `src/orchestrator/driver/job_tasks.rs` (the queue). It is plain code: no session, no model, no lane.

### 3.1 When a task is taken and started

- The agent reports `can: ["chrome", …]` in `health` until a run finds no Chrome.
- The task arrives in the `health` answer, once a minute or at once on `work_available`. It isn't received while the computer is paused or stopping, the disk is nearly full, no lane may start new work (none free, an engine limit, the model's cap), no session slot is free, or the store says to wait. The store sends it again.
- Jobs run **one at a time per project**. A received task waits its turn, and doesn't start while the project is paused or the agent is stopping. Once started it needs no lane and no slot, so builds go on beside it (a performance score may read lower then).
- A job waiting or running is listed in `health.running`. The queue isn't kept across a restart: the task's lease runs out and the store sends it again.

### 3.2 The run

1. Check the settings, in this order; the first that fails refuses the task:

| Case | Refusal |
|---|---|
| `lighthouse.enabled` is false | "Lighthouse isn't on for this project." |
| No `deploy.staging.url` | "Lighthouse needs a staging url (deploy.staging.url) to run on." |
| The url doesn't parse | "Lighthouse can't run on the staging url <url>: it isn't a url." |
| The task names a `url` with another scheme, host or port | "Lighthouse won't run: the task's url isn't this project's staging url." |

2. The pages are the settings' `lighthouse.pages`, trimmed, blanks dropped, a leading `/` added; none left means `/`. The url run is always the settings' staging url (trailing slash cut) plus the page, never the task's.
3. Each page in order, mobile then desktop: `npx --yes lighthouse@12 <url> --output=json --output-path=<file> --chrome-flags=--headless=new --quiet` (`--preset=desktop` for desktop), with a **3-minute** limit each. The file is `<project's data folder>/lighthouse/<day>/<page>-<preset>.json`, `<day>` from the task; `/` is `root`, and each run of characters outside letters, digits, `.`, `_` and `-` becomes one `_`. An earlier file of that name is removed first.
4. After the last page: delete day folders more than **14 days** older than the task's day, then upload every report on disk (`POST /v1/repos/<id>/lighthouse/<day>/<file>`), deleting each file once the store's sha-256 matches ours.

### 3.3 When it goes wrong

- **One run fails** (timeout, error exit, no report, a report that isn't JSON): the others still run. The result carries the note "1 of 2 runs failed: <first error>", one line of at most 300 characters.
- **Every run fails**: the task ends failed, "Lighthouse failed on every page: <first error>". The store decides about a retry.
- **No Chrome**: the task is refused at the first run that says so. Nothing from that task is sent, including pages that had already run.
- **A report the store refuses** (a 4xx other than 408 and 429) stays on disk and isn't offered again until the agent restarts; the 14-day cleanup removes it.
- **The store can't be reached for an upload**: the pass stops and the files wait for the **next Lighthouse run** on this computer. The result itself is kept like any `task_end` until the store takes it.
- **A report that is JSON but has no categories** counts as a run with no scores and no findings.

### 3.4 What goes up

The task ends with `{ day, firstPage, pages, findings, note? }`:

- `pages`: for each run that worked, `page`, `preset`, the four category scores out of 100, LCP, FCP and TBT in milliseconds, CLS to 3 places, the accessibility audits that applied (and how many are left to a person), and whether each of the 7 security audits passed.
- `findings`: at most **40**, in run order (a page's category scores, then its audits), a key once. A key over 400 characters is dropped. A title is cut to 200 characters, a display value to 100, and there are at most 3 offending URLs or selectors of 200 each.

### 3.5 What the store and the app do with it

The store compares the keys, makes the 14-day trend and the first page's `a11y` and `security` views ([last-local-state.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/last-local-state.md) section 3.4), and asks for the draft. The draft comes back to a computer as ordinary drafting work: a request starting `[Lighthouse]` runs the drafter on the chore tier (`src/drafts/session.rs`), and it goes to the Inbox for approval (agent.md section 6.5). The Chores screen (switch, pages, last run) is the Expo app's. A change there is a project setting saved through the hub and the store ([cloud.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/cloud.md) section 6.1); the agent never takes one on its own port. Pages are paths of letters, digits and `._~-/` only, at most 20, checked where they are saved.

Other scheduled jobs ([compliance-scan.md](compliance-scan.md)) come the same way and share the one-at-a-time queue. A `job` carries only `kind`, `day` and `args`, so the agent runs a run asked for by hand exactly like a scheduled one.

## 4. Acceptance

- With the setting on and a staging url, a `lighthouse` task ends with a score set for each page and preset, and no report is left in `lighthouse/<day>/` once the store has taken them.
- Each refusal in section 3.2 reaches the store in those words, and no `npx` runs.
- With one run failing, the result has the other and the "runs failed" note. With all failing, the task ends failed.
- With no Chrome on the machine, the task is refused and the next `health` has no `chrome` in `can`.
- A paused project starts no queued Lighthouse run.
- The tests in `src/jobs/lighthouse/tests.rs`, `src/jobs/lighthouse_summary/tests.rs`, `src/jobs/lighthouse_reports/tests.rs` and `src/lighthouse/run.rs` pass under `cargo test`.

## 5. Staging's own no-index

Built (item `seo-blocked-staging`).

The 2026-10-06 run on `/` scored **SEO 63** on mobile and on desktop. Both come from "Page is blocked from indexing": staging's `robots.txt` is `Disallow: /`, on purpose ([lighthouse-tidy.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/lighthouse-tidy.md) section 2). Staging should never be indexed, so this can't be fixed from this project without reversing that decision. Writing it up each time it's new only repeats a known, intended state.

Decisions:

- **[Proposal]** A finding the environment blocks on purpose isn't written up. On the staging host, `is-crawlable` and the SEO score are dropped from the findings, the way other-origin findings are dropped. The saved reports keep them.
- **[Proposal]** Before that rule goes in, check the saved report for any other failing SEO audit. If the report shows another failing SEO audit, that one stays a finding, and its write-up names it. Checked: in the 2026-10-06 reports (mobile and desktop) every other SEO audit scores 1; `is-crawlable` alone has weight 4.04 of the category's 11.04, which is the 63.
- **[Proposal]** The chore runs no SEO check on production (`lighthouse.pages` runs on staging only). Adding a production run is a separate decision; this spec doesn't add it.

Behavior: `summarize` in `src/jobs/lighthouse_summary.rs` takes `staging`; with it, a failing `is-crawlable` and an `seo` score under `minScore` aren't findings, as other-origin findings aren't. Any other failing SEO audit still is. The scores keep the SEO score, the saved report is untouched, and the keys are unchanged. The job (`src/jobs/lighthouse.rs`) passes `staging: true`, since it runs only on the staging url. Tests: a staging run with `is-crawlable` failing gives no finding and keeps the SEO score; with another failing SEO audit it gives that one; the same report without `staging` is unchanged.

Acceptance:

- On the next daily run on staging, no `is-crawlable` or `score seo` finding is written up, and the Inbox has no draft for them.
- A run with another failing SEO audit still writes that audit up.
- The saved report in `lighthouse/<day>/` still lists the SEO score and `is-crawlable`.
- `cargo test` passes.

## 6. Gaps in the run as built

Each is **[Proposal]**: not built, not on the backlog, and the human's call. All are the agent's own code, and none changes what a setting means.

- **[Proposal]** **A time limit for the whole run.** With 20 pages, 2 presets and 3 minutes each, one task can take 120 minutes, and every other job of the project waits behind it, the base branch's check included. No new page starts after **30 minutes**; what ran is sent, with the note "Lighthouse ran out of time after <n> of <m> runs". The agent also takes only the first **20** pages it is given. Check: a fake runner and clock show no run starting after 30 minutes.
- **[Proposal]** **Upload again without waiting a day.** Reports left by an unreachable store are tried again on each `health` pass, no more often than the existing 30 seconds, not only at the next Lighthouse run. Check: a store that fails once gets the file on a later pass with no new task.
- **[Proposal]** **A broken page isn't a clean page.** A report with a `runtimeError`, or with no category scored, counts as a failed run, so a staging site that doesn't load never looks like "nothing new". Check: such a report appears in the "runs failed" note.
- **[Proposal]** **No report overwrites another.** Two pages that make the same file name (`/a/b` and `/a_b`) get `a_b-<preset>.json` and `a_b-2-<preset>.json`, in the order configured. The store must accept the second name. Check: both files exist after a run.
- **[Proposal]** **Say what the 40 left out.** Today the later pages' findings are the ones dropped, silently. Take every page's category scores first, then the audits in run order, and add "<n> more findings not listed" to the note. Check: with 50 findings over two pages, both pages' scores are in the 40.

A person would notice these only as a different note or a changed set of findings. Like everything in the agent, each ships On with no flag ([no-agent-flags.md](no-agent-flags.md)).
