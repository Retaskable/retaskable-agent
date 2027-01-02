# Retaskable — Spec

Status: v0.7 (backlog `server-picks-tier`; before it `drop-game-pictures`), trimmed for the agent: this is a copy of Retaskable.com's agent spec with what belongs to the store, the hub and the app cut out. 2026-11-13: section 6.4's grouping round and answers as built. 2026-11-08: section 6.10 as built, with proposals marked **[Proposal]**. See [TRIMMED.md](TRIMMED.md) for each cut and [README.md](README.md) for the other specs in this folder.

Theme: Orchestration

Kind: new

Items:
- **restart-cuts-sessions**: Cut every session a restart cuts, and every session on Quit, by killing its whole process tree; its runs end interrupted. Depends on: run-loop. Specs: [agent/07.4-stopping-and-restarting.md](agent/07.4-stopping-and-restarting.md) section 7.4, [pieces.md](pieces.md) section 4.
- **resume-fresh-start-rules**: Start a fresh session when a resume can't carry on within one run: transcript too large, out of turns, engine changed. Depends on: piece-build-runs. Specs: [agent/06.2-implementer.md](agent/06.2-implementer.md) section 6.2, [pieces.md](pieces.md) section 4.
- **item-waits-and-finishes**: Handle a session result of waits_on (the run fails, the items it needs as why) and nothing_left (the run's nothing_left outcome). Depends on: piece-build-runs. Specs: [agent/06.2-implementer.md](agent/06.2-implementer.md) section 6.2, [pieces.md](pieces.md) section 4.
- **claim-tags-and-give-back-note**: Send this computer's tags with run_take, and why with every failed run. Depends on: run-loop. Specs: [agent/07.5-what-a-claim-and-a-give-back-send.md](agent/07.5-what-a-claim-and-a-give-back-send.md) section 7.5, [pieces.md](pieces.md) section 4.
- **live-sessions-reporting**: Show the running sessions on the settings page's Now tab and count them in the cloud tick. Depends on: orchestrator-loop, settings-page, cloud-link. Specs: [agent-settings.md](agent-settings.md) section 4.5.

This spec is split: each section below is its own file in [agent/](agent/). Read this index, then only the sections you need.

## 1. What it is

- [agent/01-what-it-is.md](agent/01-what-it-is.md)

## 2. Principles

- [agent/02-principles.md](agent/02-principles.md)

## 3. Scope (v1)

- [agent/03-scope-v1.md](agent/03-scope-v1.md): 3.1 Working as a team

## 4. Architecture

- [agent/04-architecture.md](agent/04-architecture.md): 4.1 Lanes: parallel work without the disk cost · 4.2 Sandbox: agents in, game runs out

- [agent/roblox-projects.md](agent/roblox-projects.md): Roblox projects: scan, install before checks, the five checks, local Play

## 5. Item lifecycle

- [agent/05-item-lifecycle.md](agent/05-item-lifecycle.md)

## 6. Sessions

- [agent/06-sessions.md](agent/06-sessions.md)
- [agent/06.1-planner-retired.md](agent/06.1-planner-retired.md): 6.1 Planner (retired)
- [agent/06.2-implementer.md](agent/06.2-implementer.md): 6.2 Implementer
- [agent/06.3-review.md](agent/06.3-review.md): 6.3 Review
- [agent/06.4-playtests.md](agent/06.4-playtests.md): 6.4 Playtests
- [agent/06.5-spec-drafts.md](agent/06.5-spec-drafts.md): 6.5 Spec drafts
- [agent/06.6-ask-claude.md](agent/06.6-ask-claude.md): 6.6 Ask Claude
- [agent/06.7-chores-never-idle.md](agent/06.7-chores-never-idle.md): 6.7 Chores: never idle
- [agent/06.9-triage-claude-looks-at-needs-you-first.md](agent/06.9-triage-claude-looks-at-needs-you-first.md): 6.9 Triage: Claude looks at "needs you" first
- [agent/06.10-spec-layout.md](agent/06.10-spec-layout.md): 6.10 Spec layout
- [agent/06.11-plan-budget.md](agent/06.11-plan-budget.md): 6.11 The plan budget

## 7. Orchestrator loop

- [agent/07-orchestrator-loop.md](agent/07-orchestrator-loop.md)
- [agent/07.1-model-tiers.md](agent/07.1-model-tiers.md): 7.1 Model tiers
- [agent/07.2-local-model.md](agent/07.2-local-model.md): 7.2 Local model (removed)
- [agent/07.3-retaskables-own-failures.md](agent/07.3-retaskables-own-failures.md): 7.3 Retaskable's own failures
- [agent/07.4-stopping-and-restarting.md](agent/07.4-stopping-and-restarting.md): 7.4 Stopping and restarting
- [agent/07.5-what-a-claim-and-a-give-back-send.md](agent/07.5-what-a-claim-and-a-give-back-send.md): 7.5 What a claim and a give-back send

## 8. HTTP API

- [agent/08-http-api.md](agent/08-http-api.md)

## 9. What the app and site ask of the computer

- [agent/09-web-ui.md](agent/09-web-ui.md): [9.1 What the computer works out for a project's settings](agent/09.1-what-the-computer-works-out-for-a-projects-settings.md) · [9.2 What the computer reports](agent/09.2-what-the-computer-reports.md) · [9.3 What the computer does when a command asks](agent/09.3-what-the-computer-does-when-a-command-asks.md) · [Deploy requests](agent/deploy-requests.md)

## 10. Config — `.retaskable/config.json`

- [agent/10-config-retaskable-config-json.md](agent/10-config-retaskable-config-json.md)

## 11. Build milestones

- [agent/11-build-milestones.md](agent/11-build-milestones.md)

## 12. Open questions

- [agent/12-open-questions.md](agent/12-open-questions.md)
