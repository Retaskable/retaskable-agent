# Settings in the app (2026-12-15)

The owner asked for this computer's settings to be done in the app's own screens, with the app's UI elements, and not in a separate window with its own look. The agent's settings page (`assets/settings.html`, about a thousand lines of its own markup and styles) moves into the app a part at a time. The app's Settings has **This computer**, under This device, in the desktop app only.

## 1. The way from the app to the agent

The app is shown from `app://localhost` and the agent listens on `127.0.0.1:<port>`, whose Origin and session checks (agent-settings.md section 4) stay as they are. The window process is the one more local client of that port:

- The app asks `app://localhost/this-computer/api/...`. The window's scheme handler carries the request to the agent and the answer back (`src/window_bridge.rs`). The page never holds the agent's address, a cookie or a token.
- Only `/api/` paths go through, never `/api/settings/session`, never a path with `..`, `//`, a backslash, a fragment, a control character or a space. Anything else is the app's own files, or a 404.
- The window signs in with the one-time link the tray leaves in `agent-link` (beside `pending-link.json`, readable by this user only, never in the environment or the arguments). The tray leaves a fresh one at every **Open Retaskable** and **Settings…**. A session the agent refuses is signed in again once from the file; if the link in it was already used, the page says to open Retaskable again from the tray.
- The agent's own checks apply as they did to its page: the session, the CSRF token, and "this computer only" for Link and Forget.

## 2. The tray

**Settings…** opens the app's window on `/settings/device` (the app's This computer page), or turns the open window to it: the page's path goes in the focus file the window already watches, and the window accepts exactly that one path (`window_app::open_path`). There is no longer a second window for it.

## 3. What is in the app, and what is not yet

In the app: where this computer is linked (Link, Forget and the approval code, for retaskable.com and the shared backlog), Start at login and Keep awake, and the projects with Pause and Resume.

Not yet (each moves in as an app page, with the page's tests): engines and models, work limits, Releasing, secrets, the setup guide, adding a project, network access and the password. Until then **More settings** (`/this-computer/more-settings`, answered by the window itself) asks the agent for a one-time link (`POST /api/settings/page-link`: session, CSRF, this computer only) and opens the old page in a window of its own with `retaskable-window --settings`.

## 4. Decisions

- **[Decided]** (the owner, 2026-12-15) The agent's settings are the app's screens, built from the app's own UI library; the functionality stays, and the layout is free to change.
- **[Proposal]** The order the remaining parts move in, and that the old page goes away when the last one has.
