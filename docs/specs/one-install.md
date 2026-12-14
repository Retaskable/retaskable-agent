# One install: the agent and the app are the same thing — Spec

Status: v0.1, draft (2026-12-08). Backlog: `one-install`. Reverses the 2026-11-19 retirement of the desktop app in the way [tray/04-the-tray-agent.md](tray/04-the-tray-agent.md) section 4 first described (2026-10-20: the desktop app's window is the app), without Electron. Builds on [tray.md](tray.md), [installers.md](installers.md), [agent-settings.md](agent-settings.md) and [restart-and-self-update.md](restart-and-self-update.md).

Theme: Product direction

Kind: change

## 1. What it is

**[Decided]** (the human, 2026-12-08: "I want it to be one install ... the agent and the desktop app are the same thing, you install the agent and it runs in the status or top bar for mac and you can access the full app through that menu like it was Slack or another app that runs in the background on a pc or mac or linux machine", then "I don't want the app to open the website, I want the agent and the app to be aligned in the application, and if they're not logged in just show the login. Treat this like an app like Slack in terms of account and experience.")

One install gives a person the agent (always running, in the menu bar or tray) and the app (a window the menu opens). They are one product with **one account**: sign in once, and both are signed in; sign out, and both are.

## 2. Decisions

- **[Decided]** The window shows **the app that ships with the install**, from its own local origin. It never loads retaskable.com as a web page.
- **[Decided]** Nobody signed in sees the app's sign-in screen and nothing else. Signed in, the window and the agent are the same account.
- **[Decided]** It behaves like Slack: it starts at login into the menu bar or tray, closing the window leaves the agent running, and only **Quit** in the menu stops it.
- **[Proposal]** **One binary, two processes.** The window is `retaskable-window`, a second process of the same install that the agent starts, so a crash or a heavy page never takes down the agent that runs unattended work, and the window's memory is freed when it closes. Built from `wry` and `tao` (the system webview: WKWebView, WebView2, WebKitGTK), not Electron.
- **[Proposal]** The window is an opt-in build (`--features window`): the Docker image and the CI runner carry no webview. A desktop installer builds it in.

## 3. One account

**[Proposal]** The app already has a native mode (`app/src/cloud/client.ts`): it signs in through the **system browser**, redeems a session token, keeps it, and sends it as `Authorization: Bearer`. The window runs the app in that mode.

- **Sign-in** opens the person's browser, as Slack does, and returns to the window by a `retaskable://` link, so no sign-in page is ever shown inside the window.
- **The agent links with the same sign-in.** A computer with no link shows the app's sign-in; once the person is signed in, the app approves this computer's link (the device flow of `retaskable link`, approved by the session), and the agent starts. Nobody approves a code by hand.
  - **[Decided]** How, with no way for the page to call the agent: a release install that has a window starts the device flow itself whenever its cloud is not linked (without opening a browser), and leaves the waiting code in `pending-link.json` in its data folder (`{"code": ..., "machine": ...}`, removed when the link is made or lapses). The window reads that file, and tells the page the code, one way, as a `retaskable-link` event; the signed-in app then approves it with `POST /api/link/<code>` (`{ "approve": true }`), as the Computers screen does. A page that is not signed in ignores the event, and the window repeats it until the file goes.
  - The shared backlog store's own link is approved on the store's page, which signs in on its own host: it opens in the person's browser once, as today. Having the app approve it too needs the store to accept the site's session, which is the store's change to make.
  - **[Decided]** The **Chat Agent** does the same for its own link (its own tokens, `role: "chat"`): in an install with a window it starts its flow when its cloud link is missing and keeps the waiting code in `chat/pending-link.json`, which the window also reads, so signing out and in again relinks both agents with no command typed. A missing link to the shared backlog store opens the store's approval page in the browser, once per start, as the main agent's does.
- **Sign out** in the app removes this computer from the person's computers on the site (`DELETE /api/agents/<id>`, the one whose name is this computer's, which the window gives the page before its scripts run), then ends the session. The agent sees the unlink as it does when it is done on the website, and starts a new link, which the next sign-in approves. Unlinking the computer from the site signs nobody out of the window.
- The session token and the link credential live in the OS credential store the agent already uses (`keyring`), each under its own name. The app's session is never the link credential: it is a person's, the link is a computer's.

## 4. What the window may do

**[Decided]** The agent's port still serves only health and the settings page, never a command, and its link to the cloud is outbound only ([agent.md](agent.md) section 8). The window changes none of this.

- It shows only pages of its own origin (`nav_allowed`); any other link opens in the person's browser.
- It has **no way for the page to call the agent**: no message channel from the page, no local command endpoint. What the app does, it does through the site, as the phone app does.
- The window tells the page two things, one way: before its scripts run, `window.__retaskableDesktop` (the loopback address the system browser returns the sign-in code to, and the cloud when it is https), and, when the browser brings a code back, a `retaskable-sign-in` event with the code. Nothing else goes in.
- The loopback address is a listener the window opens on `127.0.0.1` at a port it picks, for as long as the window is open. It answers only `GET /auth?code=<letters, digits, - and _, at most 100>` (and a plain 404 to anything else), reads one short request line at a time, never logs the code, and hands it to the page. The code is useless to anything else on the computer without the PKCE verifier the app holds (cloud/04-authentication.md section 4.1, the desktop app).
- Its files are served from one folder and nothing outside it (`asset_for`); a path that is not a plain name answers nothing.

## 4a. The Mac install

**[Decided]** (the human, 2026-12-08: the Mac app is the agent, with its icon in the menu bar, and the way to reach the app's screens; and, asked, a Developer ID app outside TestFlight, TestFlight staying for the iPhone) A Mac app distributed through TestFlight or the Mac App Store must run in Apple's App Sandbox, which cannot run the person's own `git`, `gh` or `claude` on their folders (installers/06-macos-and-linux.md section 6.3), so the Mac install is **`Retaskable.app`, signed with a Developer ID and notarized, outside the stores**. The iPhone app stays on TestFlight.

- **[Proposal]** `Retaskable.app` holds `Contents/MacOS/retaskable` (the agent, the app's main executable), `Contents/MacOS/retaskable-window`, `Contents/MacOS/retaskable-chat-agent` (the agent starts it from beside its own executable), `Contents/Resources/` (`build.json`, `icons/`, the tray helper, and the app's web export in `app/`), and an `Info.plist` with `LSUIElement` so it has no Dock icon: the menu-bar icon is its presence.
- **[Proposal]** The agent reads `build.json` from `Contents/Resources/` when its executable is in `Contents/MacOS/`, as it finds the icons and the tray helper there; without it the app would run as a plain build, with no tray and the orchestrator off.
- **[Proposal]** The menu's **Open Retaskable** opens the window when the install has one, whether or not anyone is signed in (the window then shows the sign-in screen); with no window beside the executable it opens the website as before.
- **[Proposal]** The agent starts the window with `RETASKABLE_CLOUD_ORIGIN` set to the website of its own environment (`https://retaskable.com` for Production, `https://staging.retaskable.com` for Staging), so the window signs in where the person's account is; the app alone would default to Staging.
- **[Proposal]** A Mac release build adds itself to the login items on its first run (`~/Library/LaunchAgents/com.retaskable.agent.plist`, `RunAtLogin`), with the menu's **Start at login** tick undoing it; a later untick stays off.
- **[Proposal]** Until a Developer ID certificate exists the app is signed ad hoc: it runs on the Mac it was built on and is not for other people.

**[Decided]** (the human, 2026-12-10) Signing in is part of the menu and of opening the app. Signed out (this install's own cloud isn't linked) with its window beside it, the tray menu shows **Sign in…** above Open Retaskable, and it opens the window, which shows only the Welcome sign-in. Launched signed out, the window opens once on that sign-in without a click.

**[Decided]** (the human, 2026-12-11, after macOS warned that Intel apps are ending) The Mac app has no Intel-only part. The tray helper in `systray2`'s npm package is Intel-only, so `scripts/mac-tray-helper.sh` builds `systray-portable`'s source (pinned to one commit, its dependency pinned by go.sum) as a universal binary, and `mac-app.sh` puts that in the app. Later: draw the tray from our own Rust code and drop the helper.

## 4b. Linux and Windows, and signing

**[Proposal]** The same install on the other two systems, built on a machine of that system (`bundle` builds only its own target):

- **Linux** (**not yet run**: an attempt in an x86 Docker container on a Mac was killed for memory, 6 GB being too little to compile the agent under emulation, so it wants a real linux-x64 machine): `scripts/linux-app.sh --app <export>` puts `retaskable-window`, `retaskable-chat-agent` and `app/` into the bundle folder and packages the AppImage as before, so they sit beside the agent inside the image, where the agent looks for them. It needs `libwebkit2gtk-4.1-dev` and `libgtk-3-dev` to build, and the tray needs AppIndicator at run time (installers/06-macos-and-linux.md section 6.2). The AppImage adds its login entry and app-menu entry itself.
- **Windows**: `scripts/windows-app.ps1 -App <export>` zips the same folder. It is **not yet run on a Windows machine**, has no installer and no start-with-Windows entry (a Windows release build has no login item yet), and is unsigned.
- **macOS signing**: with a `Developer ID Application` identity in `CODESIGN_IDENTITY` the app is signed with the hardened runtime and a timestamp; with `NOTARY_PROFILE` too (saved by `xcrun notarytool store-credentials`) the app and the `.dmg` are notarized and stapled. The `.dmg` is written either way. A Developer ID certificate comes from the person's Apple developer account; none is on the build machine yet.

## 5. What has to change elsewhere

**[Proposal]** These are not in the agent and are the bulk of the work:

1. **The app** gains a desktop-shell mode of the native one: Bearer sign-in and a cloud origin that is not its own, and the `retaskable://` return in place of the phone's deep link.
2. **The Worker** answers the app's origin: CORS for the Bearer requests and sockets the window makes from `app://localhost` (`http://app.localhost` on Windows), as the phone app's never needed.
3. **The installer** bundles the app's web export beside the executable (`app/`, or a `.app`'s `Resources/app`) and a login item on each OS ([installers.md](installers.md)).
4. **This computer's settings** (today the loopback page the tray opens) become a screen of the app. The window and the agent are one user on one computer, so the screen reads and writes the agent's own config file; no port and no command is added. Until then, the tray's **Settings…** stays.

## 6. Build order

1. This spec, reviewed with the human.
2. The window: the app's origin and files, the navigation rule, outside links in the browser (`window_app`, `retaskable-window`).
3. The tray opens the window (and falls back to today's browser link when there is no window build).
4. The app's desktop-shell mode and the Worker's CORS, then sign-in through the system browser and the `retaskable://` return.
5. Linking this computer from the app's sign-in, and sign-out of both.
6. The installer bundles the app and the window, with a login item per OS.
7. The tray's icon in-process (replacing the `systray2` helper with `tray-icon`) and native notifications.
8. This computer's settings as a screen of the app.

## 7. Tests and acceptance

- The window shows its own origin and refuses every other address, including look-alike hosts, a port, `@`, a backslash and `javascript:`; a link elsewhere opens outside.
- A file is served from the app folder with its type; a screen of the app gets the index; `..`, an encoded dot, a drive and a backslash name nothing.
- With no app folder the window says the files are missing and shows nothing else.
- Signed out, the app shows only its sign-in; signed in, the agent is linked without a code being approved; signing out of either signs out both.

## 8. Risks

- The macOS menu bar's event loop must run on the main thread, which the agent's `main` owns today: step 7 needs a prototype before it is promised.
- The app is tested in Chromium; WKWebView and WebKitGTK differ, so the browser journeys need a WebKit run.
- Windows needs the WebView2 runtime (the installer bundles its bootstrapper); Linux needs WebKitGTK, and a tray needs AppIndicator (GNOME needs an extension), so Linux keeps its headless mode and `retaskable-window`.
- A self-updating agent restarts onto every merge to `main`: the window stays behind its feature until it can be tried on all three systems.

## The page the browser shows after sign-in (2026-12-13)

When the system browser brings the sign-in code back to the window's loopback address (`GET /auth?code=…`), the browser shows one page in the app's own look: the pop UI library's tokens and parts as plain CSS, Hype brand, light or dark by the browser's setting, a ring-and-tick brand mark, a green tile with a tick that draws itself (not under reduced motion), "You're signed in" and "Go back to the Retaskable window. You can close this tab." It is `src/window_app/signed_in.html`, one file with no script and nothing loaded from anywhere, and is sent with `Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'`.

## Opening a window that is already open (2026-12-13)

**Open Retaskable** (and **Settings…**) while that window is already open never starts a second one: it brings the open one to the front and focuses it, un-minimised, in front of whatever else is open. The agent writes a small file beside `pending-link.json` (`focus-window`, or `focus-settings` for the settings window) whose path it gave the window as `RETASKABLE_FOCUS_FILE`; the window looks four times a second, takes the file away and comes forward. A window that has just been started is already in front, and a request left from before it started is thrown away.

## Icons in the window (2026-12-13)

The window reads a percent-encoded part of a path as the name it stands for before checking it (`%40expo` is the `@expo` folder the icon fonts are in). An encoded dot, slash, backslash, colon or NUL, or a broken escape, still names nothing.

## Add an idea from the tray (2026-12-14)

The tray's **Add an idea…** opens the window on its Add an idea box. An open window is asked through the same focus file as Open Retaskable (`focus-window`), whose content is then `add-idea` instead of empty: the window comes forward and sends its page a `retaskable-add-idea` event. A window that is not open is started with `RETASKABLE_START=add-idea`, which goes into the page's `__retaskableDesktop` as `start:"add-idea"` (that one word and nothing else is passed on); the page shows its box once, at start. The app (Retaskable.com `AddIdeaModal`) listens for both.
