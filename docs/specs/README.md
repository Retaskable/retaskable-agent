# Agent specs

These are the agent's specs, and the source of truth for it. They began as a snapshot of [Retaskable.com's specs](https://github.com/Retaskable/Retaskable.com/tree/main/docs/specs) (its commit `4ad1e49371175ea576a8ce742c696cb5a77464d8`), trimmed for the agent. **Since 2026-11-19** the Rust agent is the only agent (the TypeScript agent and the Electron desktop app were retired), so agent behaviour is specified here first, then built. Retaskable.com's specs stay the source for the store, the website and the app, which the agent talks to; where they differ on how a store op or a hub message works, theirs win and this folder follows. Comparisons with "the TS agent" in these files are history: they explain why something is as it is, not a rule to match. [tray.md](tray.md) and [installers.md](installers.md) describe the retired desktop app and installers; what the agent ships now is its release binaries and Docker images (README.md, [docker.md](docker.md)).

Start with [agent.md](agent.md), an index of sections in [agent/](agent/). Read the index, then only the sections you need.

## What is here

Only the specs whose subject is the computer itself:

- [agent.md](agent.md) and [agent/](agent/): the agent, its sessions, lanes, the orchestrator loop, its port and its config.
- [engines.md](engines.md): Claude Code, Cursor, pi and Codex as the engines sessions run on.
- [agent-settings.md](agent-settings.md): the computer's own settings page.
- [agent-telemetry.md](agent-telemetry.md): the watchdog and the metadata the agent records.
- [programs-status.md](programs-status.md): the data folder rule and the status file each of the three programs writes (groundwork for the shared settings page).
- [tray.md](tray.md): the tray, linking the computer, the terminal menu.
- [installers.md](installers.md): the installers, start at login and self-update.
- [docker.md](docker.md): the agent in Docker.
- [setup-wizard.md](setup-wizard.md): the one install (agent and CI runner from one compose file) and the setup wizard on the settings page.
- [first-run-check.md](first-run-check.md) and [claude-signed-out.md](claude-signed-out.md): the checks the computer runs on itself.
- [local-state-diet.md](local-state-diet.md): the per-computer state file.
- [pieces.md](pieces.md): taking work as short runs on pieces, instead of claiming whole items.
- [daily-lighthouse.md](daily-lighthouse.md) and [compliance-scan.md](compliance-scan.md): the Lighthouse and scan runs (raw results only).
- [agent-ci.md](agent-ci.md): CI run on the agent computer, in Docker, on its own slot.
- [play-on-phone.md](play-on-phone.md): installing a project's Android app on a phone.
- [merge-queue-from-store.md](merge-queue-from-store.md): the store's queue decides whose turn it is to merge.
- [rollout-on-server.md](rollout-on-server.md): the computer reports, polls and runs what the store's rollout tells it.
- [backlog-socket.md](backlog-socket.md): the store socket (outbound): keeps leases open and wakes the expert queue, deploy requests and work; polling stays as the fallback.
- [expert-queue-on-server.md](expert-queue-on-server.md): an expert session's pending messages and its continuation note live in the store; the computer running the session takes them.
- [expert-ship-as-a-piece.md](expert-ship-as-a-piece.md): on a project that takes runs, a shipped expert session's change goes to the store as a piece (`expert_ship`) and runs carry it.
- [direct-drive.md](direct-drive.md): a ticket one session works on from start to finish: its turns are runs, and it checks, reviews and opens its own change; section 8, a child in the owner's care driving it, told her age.
- [agent/deploy-requests.md](agent/deploy-requests.md): the computer claims the website's TestFlight build, promote, hosting and go-live-prepare requests from the store by capability (first slice; see its section 5).
- [organisation-by-slug.md](organisation-by-slug.md): the agent names a project's organisation by slug in `hello`, `link_project` and the store's settings, not by one cloud's id.
- [ci-watch-through-store.md](ci-watch-through-store.md): the CI watcher sends facts to the store and runs what it answers; gentler on GitHub; Run now through the store.
- [ci-watch-gitlab-and-bell.md](ci-watch-gitlab-and-bell.md): the CI watcher on GitLab projects, and its desktop notification.
- [ci-watch-timing.md](ci-watch-timing.md): how often CI is read, the pause after GitHub's rate limit, and Run now arriving as a store task.
- [no-agent-flags.md](no-agent-flags.md): the agent reads no release flag, and a check keeps it so.
- [plans-say-why.md](plans-say-why.md): failed, dropped and already-under-way plans.
- [plan-impact-facts.md](plan-impact-facts.md): the plan says which built items, requirement and locked-in decision it touches.
- [one-install.md](one-install.md): the agent and the app are one install with one account, in the menu bar or tray.
- [agent-and-app-apart.md](agent-and-app-apart.md): on the Mac, the agent and the app are separate installs; the tray's Open launches the app.
- [one-install-again.md](one-install-again.md): the Mac is one install again (agent, window, app); `--agent-only` keeps the split build.
- [window-prefs.md](window-prefs.md): the desktop window's preferences file, `/this-computer/window/*` routes, applying them, and the Companion strip.
- [questions-and-triage.md](questions-and-triage.md): options for a question, triage tasks, the classifier, bugs typed as ideas.
- [app-map.md](app-map.md): the Map's builder (`retaskable map`), the model's words for parts, and sending the snapshot after each merge.
- [idea-sort.md](idea-sort.md): sorting what the plus box sent (idea, bug or unsure, visible, split).
- [testflight-restart-wait.md](testflight-restart-wait.md): a restart waits for a TestFlight build.
- [small-agent-jobs.md](small-agent-jobs.md): usage recheck, keep awake, native app facts, no half emoji.
- [agent/roblox-projects.md](agent/roblox-projects.md): Roblox projects: the scan, Rokit and Wally installs, the five checks and local Play with `rojo serve`.
- [pools.md](pools.md): polling the pool for tasks (an item's whole chain) and reporting them.
- [restart-and-self-update.md](restart-and-self-update.md): restart and self-update.

- Where the server now decides, the agent copies keep only what the agent sends and runs, and link the server-side spec in Retaskable.com: [pools-on-server.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/pools-on-server.md), [merge-queue-on-server.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/merge-queue-on-server.md), [chores-on-server.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/chores-on-server.md), [jobs-on-server.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/jobs-on-server.md) and [rollout-on-server.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/rollout-on-server.md).

## What was cut

The project is thinning the agent: everything that belongs to the shared backlog store, `shared/` or the cloud moves out of it. The copies leave out what the store or hub should decide or compute, the no-store behaviour, local copies of shared data, and anything the server answers without a computer. [TRIMMED.md](TRIMMED.md) lists each cut and where it belongs (store op, hub or app).

## What is not here

Specs about the cloud, the store, the app or the site stay in Retaskable.com. Where the agent depends on them, the copies link to them there: the [backlog store](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/backlog.md), the [commands list](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/cloud.md) (cloud.md section 6), [code storage](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/code-storage.md), [computer tags](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/computer-tags.md), [CI when ready](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/ci-when-ready.md) and [the desktop app](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/desktop-app.md). The links are to `main`, so they can run ahead of this snapshot.

## Rules that hold in every spec here

- The server never sees or touches the user's code. The computer sends only derived results.
- Approved specs are committed to the user's repo, and spec content never goes to the store.
- The port binds `127.0.0.1` and never takes a command.
- Claude runs with `--permission-mode auto`.
- The agent reads no release flag: a new feature ships On ([no-agent-flags.md](no-agent-flags.md)).
- Every project has a shared backlog. There is no local mode, and the agent fails closed when it can't reach it.

Synced with Retaskable.com PR #1848 at commit 844314cf172b71774ab5cff10229f6f10fdcdbbf (engine per lane).

Synced with Retaskable.com PR #1850 at commit c825f06e15c8ce4025715208a57666ecc84f0220 (lanes are the computer's, shared by all its projects).

Synced with Retaskable.com PR #1860 at commit 8a682e8c8ea5f8badc1289933563e43eba926540 (Cursor's token use on the Usage card).

Synced with Retaskable.com PR #2008 at commit ee32ff7bf3c4cc5962904ce0af07aefb23741ad6 (triage: a second look that can carry out a clear suggestion, bug-report dedup via `sameAs`, not retrying a slice blocked on another item's unbuilt infrastructure, and retrying a failed triage look before waiting for a human).

Synced with Retaskable.com at commit a47f5a426 (2026-11-11), for the specs the server now owns (pools and pacing, the merge queue, chores, scheduled jobs and triage, rollout): the agent sections, agent-settings and agent-telemetry were read against Retaskable.com's changes of 2026-11-09 and 2026-11-10 and brought up to date. Other specs stay as of the earlier syncs above.
