# The plan says what it touches — Spec

Status: v0.1, draft (2026-12-08). Backlog: `plan-time-impact`. The agent's side of [plan-time-impact.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/plan-time-impact.md) section 3.1 (Retaskable.com): the store works out how much rework a plan would cause, and for that it needs the plan to say what already built it changes.

Theme: Orchestration

Kind: change

## 1. What it is

The drafter's result and `draft_report`'s `plan` facts gain three optional facts. The agent holds no rule for them and works out no impact: the store does, from these and the board.

## 2. Decisions

- **`touches`**: the ids of existing backlog items the plan changes or reverses, taken from the items the drafter was shown. `[]` when the plan only adds new things. The agent keeps well-formed ids (trimmed, not empty, at most 200 characters, no repeats, at most 500); the store ignores an id it does not have.
- **`requirement`**: `{ id, area }`, only when the plan tightens or reverses a requirement the project has switched on.
- **`reversesLockedIn`**: true only when the plan undoes a decision the specs or the items call hard to change.
- All three are left out of the report when empty or false, so an older store reads the same report as before. A drafter that is unsure leaves a fact out and never guesses an id.

## 3. Tests

- The ids a drafter lists are kept once each, trimmed, and the malformed ones are dropped (`plan_touches`).
- A report carries the facts under `touches`, `requirement` and `reversesLockedIn`, and none of them when empty.
