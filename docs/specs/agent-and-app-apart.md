# The agent and the app apart — Spec

Status: v0.1, 2026-12-30. Backlog: `agent-and-app-apart`. Narrows [one-install.md](one-install.md) on macOS. **Superseded 2026-12-31** by [one-install-again.md](one-install-again.md): the one install is the default again; this describes `--agent-only`.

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

## 2.1 The menu-bar dropdown

**[Decided]** (the human, 2026-12-30: "widen the tray's dropdown first", after the app on the Mac (an iPad app there) can't make a menu-bar icon of its own; a Catalyst build was tried and is blocked by Skia, so the agent's tray is the app's menu-bar icon.)

- **[Decided]** The dropdown lists what this computer is working on, under a heading: **Working on (N)**, or **Needs you (K) · N working** when K of them are the person's move (`needs_human`, `needs_clarification`). Up to five rows, each `Title: Building` (or `Title: needs you`), the ones that need the person first. More than five are counted in the heading, not listed.
- **[Decided]** A row opens the app, as **Open Retaskable** does (the installed app, else the website). With no linked cloud the rows are shown but do nothing.
- **[Decided]** While anything needs the person, the icon shows its Waiting state (Offline still wins) and the tooltip says "K need(s) you". Chores and the person's own expert conversations are not listed.
- **Not covered:** items that wait on the person but that this computer doesn't hold (the app's Needs you list is the whole picture).

## 3. Rules

1. The agent starts, links and runs work with no app installed.
2. The app works with no agent on the computer (it shows its Computers screen as it does for a phone).
3. The fallback address goes through the same http(s)-only check as every other address the tray opens.

## 4. Not built here

Windows and Linux installers (they keep the window build until asked), and notarising the agent-only bundle.
