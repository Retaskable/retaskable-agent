# The agent and the app apart — Spec

Status: v0.1, 2026-12-30. Backlog: `agent-and-app-apart`. Narrows [one-install.md](one-install.md) on macOS.

Theme: Product direction

Kind: change

## 1. What it is

**[Decided]** (the human, 2026-12-30: "split the app into 2 things, the desktop agent and the app testflight for desktop/phone. I'd like the agent + statusbar icon to run independent of the testflight/desktop/web react native app.")

The Mac install is two things that do not need each other:

- **The agent** (`Retaskable.app`): the agent, the Chat Agent and the tray helper in the menu bar. It runs, links and works without the app installed.
- **The app**: the Retaskable app from TestFlight, on the phone and on the Mac, and the web app at retaskable.com. It talks to retaskable.com only; it never needs to reach this computer's agent.

## 2. Decisions

- **[Decided]** `scripts/mac-app.sh` builds the agent alone by default: no `retaskable-window` and no web export in the bundle. `--app <dir>` still builds the one-install bundle with its window, for anyone who wants it.
- **[Decided]** A bundle with no window is the tray's existing "no window" path ([tray/menu.rs]): it shows **Open Retaskable**, and the install links itself the way a headless one does (the tray's link item, or `retaskable link`), not through the window.
- **[Decided]** The tray's **Open Retaskable** (signed in, linked) opens the installed app by its bundle id, `com.andrewstanbury.retaskable`. If that app is not installed, or this system cannot open it, it opens the website instead (`{cloud}/`, or `{cloud}/start` with no project). Not linked, it still starts the link.
- **[Decided]** The app uses retaskable.com only. The agent's local port (127.0.0.1:4700) keeps `GET /api/health` and the settings page, and is not a way for the app to reach the agent.

## 3. Rules

1. The agent starts, links and runs work with no app installed.
2. The app works with no agent on the computer (it shows its Computers screen as it does for a phone).
3. The fallback address goes through the same http(s)-only check as every other address the tray opens.

## 4. Not built here

Windows and Linux installers (they keep the window build until asked), and notarising the agent-only bundle.
