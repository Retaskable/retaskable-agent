# A state file that stops growing — Spec

Status: v0.4 (2027-01-01: sections 3 to 5 brought up to date with the Rust code, and section 3.2 added), backlog id local-state-trim. From an audit of Retaskable on 2026-10-11 (the agent's `.retaskable/projects/<id>/state.json` is 8 MB for Retaskable and grows forever). Section 2's **[Decided]** line is what the human asked for; the **[Proposal]** lines fill the gaps and are the human's call. Trimmed for the agent: the item and draft records that made the file grow (timelines, merged drafts' files) are the shared backlog store's now, so only what is the computer's own is left here. Changes where each project's state lives in [projects.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/projects.md) section 4 and the cleanup in [last-local-state.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/last-local-state.md) section 3.2.

Theme: Orchestration

Kind: change

## 1. What it is

The agent keeps each project's own state in `.retaskable/projects/<id>/state.json` (`Store`, `agent/src/store.ts`). For Retaskable the file was 8 MB, and nothing ever made it smaller:
- **Every save rewrote the whole file pretty-printed**: `writeJsonAtomic` used `JSON.stringify(data, null, 2)`, and `Store.save` ran on every change.
- **It held copies of what the store keeps**: merged drafts' `files` (some about 400 KB each) and items' and drafts' timelines (one item had 462 entries). Items and drafts live only in the store ([last-local-state.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/last-local-state.md) section 3.7), so the agent keeps no local copy of them to grow, and no cleanup of such copies is the agent's to do. The agent asks the store for an item's or draft's record and timeline, and writes timeline notes to the store.

## 2. Decisions

- **[Decided]** The human asked for this fix on 2026-10-11 after the audit: the file stays small, and nothing the UI shows changes.
- **[Proposal, built]** The file is written compact: no indentation. So is `machine.json`; the files people may read or edit (`config.json` and the rest) stay indented.
- **[Proposal, built]** A one-off trim runs on load, so an existing file shrinks the first time the new agent starts. With no item or draft records kept locally, that trim only drops whatever of them an older agent left behind.

## 3. Behavior

As built in the Rust agent, except where a line says **[Proposal]**.

- **Compact JSON**: `write_json_atomic(file, data, compact)` (`src/fs_util.rs`) writes a temp file beside the target (`<name>.tmp`) and renames it over, so a crash leaves the old file or the new one. `Store::save` (`src/store/project.rs`) and `MachineStore::save` (`src/store/machine.rs`) pass `compact`; `config.json` and the files people read stay indented.
- **The one-off trim on load** (`Store::load`):
  - it drops these top-level keys wherever it finds them: `items`, `drafts`, `unskipped`, `unanswered`, `playtestsSeen`, `releaseOwed`, `smoke`, `vet`. Each cached what the store holds, or is no longer read;
  - when it dropped any, it saves at once and logs "state.json trimmed from <a> MB to <b> MB (<file>)";
  - a file with nothing to drop is not rewritten, and no file is made where there was none.
- **Who writes it.** The project's orchestrator loop is the only writer. Other readers (the usage view, `saved_repo_id`) load it and never save, except that the load's own trim can save.
- **A save that fails** logs a warning and the work goes on with what is in memory; the next change saves again.
- **A key it doesn't know** round-trips untouched, so a newer or older agent's keys survive a save.
- **Spec words**: [projects.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/projects.md) section 4 says the file is compact.

## 3.1 What `state.json` holds, key by key

**What the person sees:** nothing new. Work carries on after a restart, and what the computer had finished while the store was away is sent when it is back.

No items, drafts, titles or specs are kept here. "Held" below means an item this computer holds a lease on, runs as a chore, or has parked. A store "refusal" is an answer that trying again can't change.

| Key | What it is | Bound (what removes an entry) |
| --- | --- | --- |
| `repoId` | The GitHub repo id with the `owner/name` it was found for, used only while the name matches | One value, replaced |
| `usage` | The latest 5-hour usage reading, sent up ([agent/07.1-model-tiers.md](agent/07.1-model-tiers.md)) | One value, replaced |
| `weekUsage` | The last reading that carried the weekly window | One value, replaced |
| `leases` | Lease token per held item | An entry goes when the lease ends |
| `runs` | Per held item, the `RunRecord`: state, lane, session id and engine, branch, slice, the needs-a-person reason, retry counters, and `flow` (the change's address, rounds counted, approval, follow-up message, questions asked) | Only held items: every `save_leases` drops the rest |
| `chores` | What a restart needs to take back each chore item (no lease) | Removed once the chore is finished |
| `parked` | Items waiting on the host or a person: what for, and the state parked in | Removed when claimed back, or when the store no longer has it waiting |
| `unparked` | Leases let go for a wait, not yet taken by the store | Until the store takes it or answers `stale_lease`; no age limit |
| `unreleased`, `unreleased_since` | Give-backs not yet taken (token and note), and when each was first listed | 24 hours (`STUCK_RELEASE_SECS`), with one `error` event; the store has ended the lease by then |
| `complete_outbox` | Completions not yet taken, each with its deferred try-out | Until taken or refused; no age limit |
| `revise_owed` | Revisions of merged plans not yet taken | Until taken or refused; no age limit |
| `expert_ship_owed` | Expert changes opened but not yet taken as pieces ([expert-ship-as-a-piece.md](expert-ship-as-a-piece.md)) | Until taken or refused; no age limit |
| `tryouts_built` | `{ key, sessionId, lane }` of each try-out sent, so a reported problem finds its builder | The newest 200 (`BUILT_KEPT`) |
| `run_ends_owed` | Ends of finished runs and merge turns the store hasn't taken, sent again before `runs_drop` | Until answered; one 24 hours old is not restored at a start |
| `pool_tasks` | Each running task's item and tier, so a restart still reports it ([pools.md](pools.md)). Job tasks are not kept | Removed when the task ends |
| `task_ends_owed` | `task_end`s not yet taken | Until answered or refused; 24 hours |
| `programHolds` | Items held in checking for programs this computer lacks (`src/program_hold.rs`) | Removed when found or the item leaves checking; the key is dropped when empty |
| `ownFailures` | Each item's own failures in a row, kept past its lease | Removed when a session for the item starts and answers here. **[Proposal]** see below |

**Proposals for the gaps.** None of these is in the code.

- **[Proposal] `ownFailures` can only grow** for an item that is handed back and never runs here again. Keep at most 200 entries, and drop one not changed for 30 days (the value then needs a time beside the count).
- **[Proposal] "No age limit" stays for `complete_outbox`, `revise_owed`, `expert_ship_owed` and `unparked`:** they are finished work or a person's change, and dropping one loses it. Instead, one still owed after 24 hours logs one `error` event naming the key and item.
- **[Proposal] A new key must name its bound** in the spec that adds it: how big it can get and what removes old entries (a count, an age, or "one value, replaced"). A list that only appends is not allowed. `machine.json`'s `codexTokens`, which keeps the last week, is the model.

**`machine.json`** is the computer's own, shared by its projects: tag overrides, network access, `settingsOpened`, `cursorLimitAt`, and a week of `codexTokens`, `cursorTokens` and per-project `spend`. An older agent's `autoConcurrency` is dropped on load. `tags` and `network` may be written by setup or the settings page meanwhile: a save keeps the file's newer value for them when this process hasn't changed them.

## 3.2 The other files in the project's folder

Results owed to the store mostly have a file each (`OwedFile`, `src/owed_file.rs`), saved before the first send, so no two writers share one. A missing or unreadable one counts as empty.

| File | Holds | Bound |
| --- | --- | --- |
| `held_drafts.json` | Lease per plan waiting for a person | Removed when the draft ends or its hold is let go |
| `draft_questions.json` | A plan's questions and the answers given | Entries over 7 days old are dropped when another plan asks |
| `plan_items.pending.json` | Items a plan adds, until the store has them | Unmerged ones 30 days; merged ones until added or refused |
| `plan_checking.json` | Items a plan asks a person to check first, with why | Removed when the Items headers are sent. **[Proposal]** also drop after 30 days, as `plan_items` does |
| `draft_report.pending.json` | Final draft reports not yet taken | 24 hours, or until taken or refused |
| `deploy_finish.pending.json` | Deploy request results not yet taken ([agent/deploy-requests.md](agent/deploy-requests.md)) | 24 hours |
| `intent_finish.<kinds>.json` | Site requests' finishes not yet taken | 24 hours |
| `budget/<plan>.<kind>.json` | Budget results not yet taken | 24 hours |
| `logs.pending.json` | Log rows not yet taken, sent in order | Removed as answered; the file goes when empty. **[Proposal]** keep at most the newest 1,000 rows, logging how many were dropped |

**[Proposal]** An unreadable owed file loses what it held without a word. Log one warning naming it, and set it aside as `<name>.broken` (one, replaced) before writing a new one.

**A `state.json` that is too big or broken:**
- **[Proposal]** After the trim, a file over 1 MB logs a warning with each key's size, largest first, so a runaway key is found by reading the log. It changes nothing else: no second trim, no cap.
- A file that isn't valid JSON fails the load with the file named. It is not replaced by an empty one, so a person can look at it, and that project's loop does not start ([README.md](README.md): fail closed).
- A file whose top level isn't an object loads as empty, and is written as an object at the next save.

## 4. Tests

- In the code (`src/store/project.rs`, `src/store/machine.rs`, `src/fs_util.rs`, `src/owed_file.rs`): the trim and the round trips, compact writing, and the owed files' save and reload.
- **[Proposal]**, each with its line above: the 200-entry and 30-day limits of `ownFailures`; the one-time 24-hour `error` event; the 1,000-row log queue; the `.broken` copy; the over-1 MB warning.

## 5. Acceptance

- Starting the agent on a file that has any dropped key logs the trim; on Retaskable's own project an 8 MB file drops to under 1.5 MB.
- A week later the file hasn't grown beyond the computer's own state.
- A restart while the store is unreachable keeps every owed entry in the tables that is inside its bound, and sends it when the store answers.
- `cargo test` passes.

System Design impact: none; this is a write-up, and no code changes.

Quality rules touched: none.
