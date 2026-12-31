# One install again — Spec

Status: v0.1, 2026-12-31. Backlog: `one-install-again`. Supersedes [agent-and-app-apart.md](agent-and-app-apart.md); back to [one-install.md](one-install.md).

Theme: Product direction

Kind: change

## 1. What it is

**[Decided]** (the human, 2026-12-31: "I want to go back to where the app and the agents are combined in a single install.")

The Mac install is one thing again: `Retaskable.app` holds the agent, the window running the app's own files, the Chat Agent and the tray helper. The phone keeps the TestFlight app and the website; they talk to retaskable.com only, as before.

## 2. Decisions

- **[Decided]** `scripts/mac-app.sh --app <app/dist>` builds the one install and is what a release uses. Without `--app` the script stops and says so.
- **[Decided]** `--agent-only` still builds the agent alone (no window, no web export), the build agent-and-app-apart.md described. Nothing else of that spec is removed: the tray's no-window path (Open Retaskable launches the installed app, else the website), the dropdown of what the computer is working on, and the link from the tray stay, and apply to that build.
- **[Decided]** With the window in the bundle the tray shows its window items, as it did before the split.

## 3. Rules

1. The one install starts, links and runs work, and shows the app in its own window, with no other app installed.
2. `agent-and-app-apart.md` is kept as the record of the split; its status line says it is superseded on the Mac.
