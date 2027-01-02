# Questions with no options, triage tasks and bugs typed as ideas — Spec

Status: v0.2, draft (2027-01-01; v0.1 2026-11-11). Backlog: `questions-and-triage`. Copies the TypeScript agent's `optionsFill.ts` (#3316, #3388), `triageTask.ts`, `classify.ts`, `ideaBugSort.ts` and #3305 (https://github.com/Retaskable/Retaskable.com/tree/main/docs/specs: simple-flow.md sections 3.2 and 3.5, jobs-on-server section 6.7, chat-classifier.md, the Bugs spec section 5, chat-reference-buttons.md section 7). Builds on [agent/06.9-triage-claude-looks-at-needs-you-first.md](agent/06.9-triage-claude-looks-at-needs-you-first.md) and [agent/09.3.1-ideas.md](agent/09.3.1-ideas.md), [idea-sort.md](idea-sort.md) and [one-tap-or-none.md](one-tap-or-none.md).

Theme: Orchestration

Kind: new

## 1. What it is

Four read-only jobs the computer does on a model, each deciding nothing the store decides: giving options to a question that has none, running a triage look when the store sends a `triage` task, sorting a message with the classifier, and moving a bug someone typed as an idea to Bugs. It also names the item on the per-item chat messages.

## 2. Decisions

- **[Decided]** **Options fill (not built in this Rust agent: its `options_fill.rs` had no caller and was removed; the TypeScript agent's rule, kept here until the store owns it).** Each tick, an item or a draft in `needs_clarification` with a question that has fewer than 2 options gets one read-only session, run as the triager is (middle tier, `budget.reviewerUsd`, the engine's own sandbox, prompt `options-fill.md`). It returns one entry per question, 2 to 4 options each, the recommended first. Questions that already had options keep them.
- **[Decided]** One options session at a time per project; none while Claude is signed out. A failed session (no result, or one that doesn't fit) is counted in `optionsTries`; the next try waits 10 minutes; a usage limit counts nothing and waits for the limit to lift. After 2 failures the fixed choices **Go with what Claude would pick** and **Skip this** are saved.
- **[Decided]** The record is marked while its session runs (`running: "options"` on an item, `optionsRunning` on a draft), so only that card reads Being evaluated and the others Waiting to be evaluated. The mark never outlives a restart.
- **[Decided]** **Triage task.** The store sends an item parked for help (what it knows of it); the computer runs the first look (middle tier) or the check of a clear suggestion (top tier), read-only, and answers the structured result. The whether, the second look, the limits, the retries and what the item becomes are the store's. A Retaskable bug the session names is still sent from here, scrubbed, since the computer holds the consent and the known bugs. A failed session answers `ok: false` with a note, `noRetry` for a budget stop, and the limit's end time for a usage limit.
- **[Decided]** **Classify.** One structured call on Haiku sorts a message into `bug`, `idea`, `question` or `other` with a confidence; a bug or idea at 0.8 or above counts as confident. Not called when Claude is signed out or the day's ask budget is spent; any failure or a 20-second timeout is "unavailable", never an error.
- **[Decided]** **Bug typed as an idea.** *Superseded (2026-11-19) by [idea-sort.md](idea-sort.md): the idea is sorted by rule, then by a read-only session, and written with `idea_sort`; `idea_classify` is no longer called for ideas.* When this computer first claims the plan queued for a person's idea (not a hand-off, move, answer or send-back; the idea has no bug mark and no pictures), the idea's text is classified once. A confident bug marks the idea a bug and the plan's request is rewritten as a fix. Anything else, or any error, leaves it an idea; it never blocks the draft. The draft step calls it right after the claim (not for a resumed draft, and not while Claude is signed out), with the draft host's `classify`, which runs the one Haiku session in a scratch directory and passes what the project's sessions have cost today on this computer as the day's spend.
- **[Decided]** **Chat messages name the item.** A Retaskable chat message about one item (`building:`, `needs:`, `merged:`, `built:`) carries that item's id as `itemId`; the draft-level ones carry none.
- **[Decided]** The Rust names: `src/triage/task.rs` (`run` answers `{ triage }` or `{ check }`, or a failure with `noRetry` and the limit), `src/ask/classify.rs`, `src/ideas/bug_sort.rs` (`sort`, with the pure `should_sort` and `first_claim`; `idea_mark_bug` is `Ideas::mark_bug`). Each takes the session as a closure over `run_session`, so the caller picks the engine, tier and place.

### 2.1 As built, where it differs from the lines above

Read from the code on 2027-01-01. The lines above are unchanged; where they and this list differ, this list says what the code does.

- **Options fill.** Still not built. What the agent does instead is section 3.1.
- **Triage task.** It is in `src/jobs/triage.rs` (`triage_job`), with its session set up in `src/orchestrator/job_host.rs` and `src/jobs/run.rs`, not `src/triage/task.rs`. `src/triage/` holds the bug report.
- **Classify.** The chat sorts with `src/chat/classify.rs` (`route_ask`, prompt `prompts/chat/classify.md`), a different rule from the **Classify** line above (section 3.3). `src/ask/classify.rs` and `prompts/classify.md` have no caller.
- **Bug typed as an idea.** Replaced by [idea-sort.md](idea-sort.md): `ideas::bug_sort::sort_raw`. `sort`, `should_sort`, `first_claim` and `mark_bug` are gone.
- **`itemId` on chat messages.** The agent posts no `building:`, `needs:`, `merged:` or `built:` message, so it has nothing to add the id to.

### 2.2 What is left for `questions-and-triage`

- **[Proposal]** No new behaviour. Do not build options fill, a second classifier or per-item chat messages in the agent. The item's one slice checks section 4 against the code and adds a test for any line there that has none.
- **[Proposal]** Leave `src/ask/classify.rs` where it is. Removing it is a separate tidy-up, since [idea-sort.md](idea-sort.md) still names it.
- **[Proposal]** No release flag: nothing a person sees changes, and the agent reads none ([no-agent-flags.md](no-agent-flags.md)). It ships with the next agent release, after the project's checks pass.

## 3. Behavior

### 3.1 Questions and their options

The rule is plain code (`src/obvious.rs`), for the drafter and for a piece's run.

- A session that asks a question with fewer than 2 options (blank ones don't count) is sent back **once**: "Every question needs 2–4 options with the recommended first; if the brief or spec already answers it, follow that and don't ask."
- After that, options are trimmed and cut to **4**. A question with none gets the one option **Follow the brief**; a question with one keeps it.
- A piece's questions are answered with their first options without asking, when every question has 2 or more and none is marked `person`, at most **3** times for a piece. Which pieces are always left to a person is [agent/06.2-implementer.md](agent/06.2-implementer.md) "One tap, or none".
- **What the person sees:** a question with buttons, the recommended first; never a blank box. An answer given for them shows on the timeline as "Claude went with <answer>: <why>".

### 3.2 The triage task

The agent runs one read-only session and answers. The store decides everything else ([agent/06.9](agent/06.9-triage-claude-looks-at-needs-you-first.md)).

| | First look | Check (`look: "check"`) |
|---|---|---|
| Model | Sonnet | Opus |
| Prompt | `prompts/job-triage.md` | `prompts/job-triage-check.md` |
| Answers | `{ triage }` | `{ check }` |
| Budget | `budget.reviewerUsd` | `budget.reviewerUsd` |
| May report a Retaskable bug | yes | no |

- **Engine:** the project's triager engine.
- **Queue:** a project runs one job at a time, in the order the tasks arrived. A triage job also needs a free session slot; while it waits at the front, the jobs behind it wait too. A paused or stopping project starts none, and a running one finishes. The queue is held in memory only.
- **Missing facts** in the task's `args` take defaults: slice 0, at most 2 automatic decisions, failed in "unknown", "(no reason recorded)", and "(none)" for the specs, branch, pull request, history, checks and known bugs.

How it can end:

| Case | `task_end` |
|---|---|
| No checkout on this computer | `ok: false`, `refused`: "This computer has no checkout of the project to look in." |
| No session could be set up | `ok: false` with a note |
| The prompt or the run fails | `ok: false`, note "it couldn't look into it (…)" |
| The session stops on its budget | `ok: false`, `noRetry: true` |
| Usage limit | `ok: false`, `limitHit { engine, until }`: the five-hour reset, never sooner than 10 minutes from now |
| An answer | `ok: true` with `triage` or `check` |

- **The bug report** is scrubbed and sent on its own, so the task's end does not wait for the hub. It is sent only with the hub's consent ([agent/06.9](agent/06.9-triage-claude-looks-at-needs-you-first.md)).
- **What the person sees:** the item reads as Claude's (`claudeOnIt`) from the moment the task is queued until the store has taken the job's end. Then it moves on by itself, or shows as needing them, with the suggested button first.

### 3.3 The chat's classifier

- One Haiku turn with no tools, in a scratch directory, for a plain message. A reply is always a question. Pictures are not seen: the session is told how many came.
- Kinds: `bug`, `idea`, `question`, `code`, `other`.
- A `bug`, `idea` or `code` is acted on only at or above the store's `chatConfidencePct`; below it, and for `question` and `other`, the message is answered as a question. Without the store's numbers nothing is sorted or filed.
- **20 seconds** at most. It never guesses: signed out, over the limit, too slow, unreadable or no Claude here files and answers nothing.
- **What the person sees:** the filed bug or idea, the answer, or one plain line saying nothing was filed and what to do (`unavailable_text`).
- The session itself has no dollar cap.

### 3.4 What the plus box sent

All of it is [idea-sort.md](idea-sort.md): at most 3 ideas read a pass, none twice within 10 minutes, and the person sees "Sorting later" or "Needs a quick look" when it can't be read.

## 4. Acceptance

- No question reaches a person with no option; one with fewer than 2 was sent back to its session once first.
- A question marked `person` is never answered for them, and a piece is answered for at most 3 times.
- A triage task never changes an item itself; it only answers.
- Each row of section 3.2's table ends the task as written.
- A paused project starts no triage job.
- A chat message the classifier can't read files nothing and says why.
- A bug typed as an idea is sorted as [idea-sort.md](idea-sort.md) section 4 says.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass.

System Design impact: none from this write-up; the item adds tests only, in `src`, and no part passes its size limit.

Quality rules touched: none.
