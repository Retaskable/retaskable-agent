# The System Design, kept by the agent — Spec

Status: v0.1, draft (2027-01-01), from an idea @andrewstanbury added. Builds on [app-map.md](app-map.md) (the builder and `map_put`), [agent/06.5-spec-drafts.md](agent/06.5-spec-drafts.md) (plans) and Retaskable.com's [system-design.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/system-design.md) (the design's shape and placement rules), whose screen this request removes.

Theme: Flow

Kind: new

## 1. What it is

People no longer see the System Design as a screen in the app. The agent manages it instead: it keeps the design as a file in the project's repo, writes plans and builds against it, and that file is the source of truth. Nobody draws, confirms or edits the design in the app.

This spec covers what the agent does. The screen is Retaskable.com's, so removing it is a change made there (section 7).

## 2. Decisions

- **[Decided]** The System Design view is taken out of the app: people no longer see it on screen.
- **[Decided]** The agent manages the System Design, and it is the source of truth.
- **[Proposal]** The file is `docs/system-design.json` in the project's repo, with `/` meaning the repo's folders on every system (built with `std::path`). Its shape is `SystemDesign` from Retaskable.com's system-design.md section 3 (`v`, `parts`, `systems`, `names`), without `by` and `at`: git says who changed it and when.
- **[Proposal]** The file on the default branch is the design. There is no confirm step: it changes only in a pull request, as the specs do.
- **[Proposal]** The first file is the design a person already confirmed (the `systemDesign` project setting, from `settings_get`), else one worked out from the code.
- **[Proposal]** The app keeps what a person could only reach from that screen and is still theirs to decide: the quality rules move to project settings. Size limits need nobody (the usual limits apply, and limits already set keep working). The drift list and "Needs attention" go: the agent reads drift instead (section 4).
- **[Proposal]** The agent has no release flag for this ([no-agent-flags.md](no-agent-flags.md)). The removal of the screen goes behind a release flag in the app, off until released.
- **[Proposal]** `map_put` and the snapshot are unchanged: the store still uses them to hold a plan that would push a part past its size limit. The design file itself is not sent to the store.

## 3. The file (slice 1)

New module `src/design/`:

- **Read**: `docs/system-design.json` at `origin/<default branch>`. Unknown keys are ignored. A file that is not valid, or has a `v` other than 1, logs a warning naming it and counts as no design; the agent never overwrites it.
- **Propose**: from a snapshot (`map::builder::build`), by the placement rules of Retaskable.com's system-design.md section 4 and its `proposeDesign` (`shared/systemDesign.ts`): the folder a part lives in, then its name, then `runsOn`, then the parts it is connected to, else `cloud`. `uses` are the arrows as they are now.
- **Import**: when the project's settings carry a `systemDesign` with `by` and at least one part, that is the starting design instead of a proposal.
- **Drift**: a pure function of design and snapshot giving the parts of the code no declared folder holds, and the uses between declared parts that `uses` does not list. A snapshot part belongs to the design part with its id, else the one whose folder holds its first folder (the longest match).
- Output is sorted, so the same design writes the same bytes.

## 4. Plans (slice 2)

- The drafter's prompt gets a "System Design" block beside the planning notes: the machines and what runs on each, the systems, the drift, and these rules. Put new code in the part whose folder and machine it belongs to. Do not make a part use another unless the design lists it. A new part, folder, machine, system or use is named in the plan under "Design change", and the same commit updates `docs/system-design.json`. The "System Design impact" line uses the design's names.
- With no file yet, the block is made from the starting design (section 3).
- A store planning note beginning `System Design (the source of truth,` is left out: the file replaces it. Other notes stay.
- After a drafting session returns `pr_opened` with a commit, plain code adds the starting design to the draft's branch, in its own commit, when the default branch has no file. It writes nothing when the session already added the file, and a plan with no commit (only fixes) adds none.
- A file that cannot be written or committed logs a warning; the plan's pull request opens without it and the next plan tries again.

## 5. Builds and the Map (slice 3)

- The implementer's prompt gets the same block and rules, read from the item's checkout. A change that needs a part or a use the design lacks updates the file in the same pull request.
- The builder ([app-map.md](app-map.md) section 2, rule 6) takes a part's `runsOn` from the design when the checkout has one: `phone` and `website` give `phone`, `cloud` gives `cloud`, `computer` gives `computer`, and `shared` and `notShipped` give none. Parts the design does not cover are placed as before.

## 6. Tests

- `src/design/`: a proposal places this repository's folders where expected; an imported setting is kept as confirmed; drift finds an uncovered part and an unlisted use; an invalid file is left alone; writing twice gives the same bytes.
- Drafts: the prompt carries the block and drops the store's design note; the first plan's branch gets the file and a later one does not.
- Map: `runsOn` follows the file.

## 7. The screen, in Retaskable.com

Not built in this repo, and this item does not remove the screen. Retaskable's own project for the app needs the same idea added to it, by a person. That change removes the System Design screen and its navigation entry behind a release flag, moves the quality rules to project settings, stops sending the store's `System Design (the source of truth, …)` note, and updates Retaskable.com's app-map.md and system-design.md. It should follow this item's release, so a confirmed design is copied into the repo before its editor goes.

## 8. Acceptance

- The first merged plan on a project with no `docs/system-design.json` adds one; a project with a confirmed design gets that design in it.
- A later plan's prompt names the parts and machines from the file, and a plan that needs a new part changes the file in the same commit.
- A build session is told the same rules.
- `retaskable map` on a repo with the file places its parts on the machines the file says.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass, and the change ships On with the next agent release.

System Design impact: `src` on the computer gains about 450 lines, most in the new `src/design/` folder; `prompts` gains about 10. No part is expected to pass its size limit.

Quality rules touched: none.
