# Sorting what the plus box sent — Spec

Status: v0.2, draft (2026-12-17; v0.1 2026-11-19). Copies the TypeScript agent's `sortIdea.ts` and `ideaBugSort.ts` (Retaskable.com #3964, `docs/specs/add-and-design-review.md` sections 4 and 5, deleted with that agent in #4161) and replaces the classifier call of [questions-and-triage.md](questions-and-triage.md) "Bug typed as an idea".

Theme: Orchestration

Kind: new

## 0. Update 2026-12-17: the read runs on the idea and answers one or many ideas

Supersedes the parts of sections 1 and 2 below that tie the read to a claimed plan, and the answer's shape. The product rules are Retaskable.com `docs/specs/idea-plan-done.md` section 8 (rules 1 and 2).

- **[Decided]** **When.** On the agent's normal drafting pass (before it claims anything), this computer lists the project's ideas (at most every 15 seconds) and reads each **raw** one: `raw: true`, waiting, with no sort or only `later`. No plan has to be claimed first. At most three per pass; one idea is not tried again for ten minutes. An idea marked `unsure` is left for a person.
- **[Decided]** **The answer.** The cheap check (`pre_sort`) still settles an obvious single idea or bug, and its result is built as a one-idea answer (the label as `title`, the person's words as `experience`). Otherwise one read-only session answers `{ ideas: [{ title (at most 80 characters), experience (at most 400, the person's ask in plain words), kind: "idea" | "bug" }] (1 to 6), reason (at most 120), unsure? }`. It splits only when the message really holds separate asks; one ask stays one idea. `unsure: true` (with no `ideas`) is the unsure read. `visible` and `split` are gone from the answer (the store decides design review from the plan, and `idea_split` is the split). An answer that fails its check is no answer.
- **[Decided]** **Sent as `idea_split`** (agents only, answered by the store): `{ "id": string, "ideas": [ { "title", "experience", "kind" } ], "reason"?: string }`. It replaces `idea_sort` for the normal path. The store rewrites the raw row in place with the first idea, adds the rest beside it and queues each one's plan.
- **[Decided]** **`idea_sort` stays only** for an unsure read (`kind: unsure`, `by: agent`, or `rule` for an idea with a picture; the raw row stays and the person sees "Needs a quick look") and for `later`. A read that cannot run (signed out, no Claude here, budget spent, the session or its check fails, the store unreachable) marks the raw row `later` ("Sorting later") once, and the same pass retries it every ten minutes; only a real answer is written after that.
- **[Decided]** **Wording.** Titles and experiences are ELI5: the person's experience and the outcome they want, never how it is built.
- **[Decided]** **Gone from the claim.** Claiming a plan no longer sorts anything and no longer rewrites the claimed request as a fix; the store queues plans for understood ideas itself. Rust: `ideas::bug_sort::sort_raw` (replaces `sort` and `sort_later`; `Tries` per project), `sort_idea::{rule_read, read_answer, read_text, Read, Understood}`, `Ideas::split` (`idea_split`).

Tests: a raw idea is picked up from the list with no plan claimed; one ask is one idea and many are many; the op's JSON shape is exactly the contract above; an unsure read and a picture keep the row (`idea_sort` unsure); a failed read marks `later` once and a failed retry writes nothing; a refused write is left; at most three per pass and no retry within ten minutes.

## 1. What it is

One box takes anything, and this computer sorts it afterwards. When it first claims the plan queued for a person's idea, the idea's words are sorted once into `idea`, `bug` or `unsure`, with a plain reason, a clean label, whether people will see the change (`visible`) and, for a message that holds several things, a proposed `split`. The sort is written to the store's own copy of the idea with `idea_sort`. The store decides everything that follows (a bug moves to Bugs and its queued plan is rewritten as a fix; a plan waits for a design review only when the sort says `visible` and the plan's tier is not routine); the agent sends facts and never a threshold.

## 2. Decisions

- **[Decided]** `idea_sort { id, kind, by, reason?, title?, visible?, split? }` (agents only) replaces `idea_classify` for a person's idea. `kind` is `idea`, `bug`, `unsure` or `later`; `by` is `rule` or `agent`. The store answers the idea. It refuses (`conflict`) an idea a person already sorted, planned or answered; that is logged and the draft carries on. `idea_classify` stays only for the chat's own classifier (`ask/classify.rs`), never for ideas.
- **[Decided]** **The cheap check first** (`ideas::sort_idea::rule_sort`, plain code, `preSort`). It settles only the obvious, in one thing: broken words (crash, doesn't work, not working, broken, won't open, can't save, nothing happens, error, bug, wrong...) with no wish word is `bug`, "it says something is broken"; wish words (add, what if, I wish, could we, can we, let me, allow, support, new...) with no broken word is `idea`, "it asks for something new". Both, neither, a list, "also", "another thing", "plus" or several sentences go to the agent. A rule sort has a label (the first line, cut at a word to 80 characters) and **no `visible`**.
- **[Decided]** **Then one read-only session** (scout tier, scratch directory, no shell), with `prompts/sort-idea.md` and the closed structure `{ kind: idea | bug | unsure, reason, title, visible, split? }`. The answer is checked again in plain code (`read_answer`): a `reason` and `title` of one line (120 and 80 characters), `split` of 2 to 4 one-line pieces of at most 400 characters, no other keys. An answer that fails its check is no answer.
- **[Decided]** **No answer** (signed out, no Claude here, the day's budget spent, the session or its check fails) writes `later`: an idea marked "Sorting later", never a guess at a bug. A person's words are never changed: `title` is only a label.
- **[Decided]** An idea with a picture is read by its words alone, which may say "see the picture": it is `unsure`, by rule, reason "it has a picture to look at", and a person says.
- **[Decided]** **When.** Right after a first claim (not a hand-off, move, answer or send-back; not a resumed draft; not while Claude is signed out) of a waiting person's idea that has no bug mark and no sort yet (or only `later`). When the store answers `bug`, the claimed copy's request is rewritten as a fix and its kinds are `fix`, as the store has done to its own copy. Never blocks or fails the draft.
- **[Decided]** **Sorting later, retried.** When a drafting pass finds nothing to claim, this computer reads the store's ideas, at most once every ten minutes for a project, and sorts each waiting idea with `later`, no bug mark and no picture, at most three at a time and a given idea no oftener than every ten minutes. Only a real answer (`kind` not `later`) is written. This is a read the agent does with what it already holds; no new schedule, no queue.
- **[Decided]** The Rust names: `src/ideas/sort_idea.rs` (the answer, the rule, the schema, the label), `src/ideas/bug_sort.rs` (`sort`, `sort_later`), `Ideas::sort` (`idea_sort`), the draft host's `sort_idea` session, `prompts/sort-idea.md`.

- **[Decided]** **Lengths are UTF-16 units (2026-12-17).** The store counts a text as JavaScript does (`length`), so every title (80), experience (400) and reason (120) this computer builds or checks is cut and checked in UTF-16 units (`text::truncate_utf16`, `encode_utf16().count()`), never in characters: an emoji is two units. A rule read's label and experience are cut that way, so an emoji-heavy idea is never refused as `bad_request` and sent again every ten minutes.

## 3. Tests

The rule settles broken and wish words and refuses both, none, a list and several sentences; the answer's check refuses a multi-line reason, a split of one, an unknown key and a missing field; a bug the store moves rewrites the claimed request; an idea, an unsure one, a picture-bearing one (sent as `unsure` by rule) and a `later` one are sent as such with no rewrite; a failed session writes `later`; a person's sort (`conflict`) leaves the draft alone; the retry sorts at most three `later` ideas, skips one tried in the last ten minutes and writes nothing for a `later` answer.

## 4. Acceptance

- A bug typed in the plus box moves to Bugs once; a clear wish stays an idea with no session at all; an unsure one waits for a person; an offline computer leaves "Sorting later" and sorts it when it can.

**2026-12-17 (later):** the read runs on every pass of a project that is not paused (`understand_pass`), a draft running or not and a slot free or not, so a typed idea is replaced soon and never waits behind a long draft. Still at most 3 reads a pass and none twice within 10 minutes.
