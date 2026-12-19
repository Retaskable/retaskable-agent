# The desktop window's preferences and the Companion — Spec

Status: v0.1, 2026-12-17. Item `desktop-window`, build step 2 (the desktop window side). The contract is Retaskable.com's [desktop-window.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/desktop-window.md) sections 2 to 4, which win where they differ; this file says how the agent's window process keeps it. Builds on [one-install.md](one-install.md) (the window, its `app://` protocol and the bridge to This computer's settings) and [tray.md](tray.md).

Theme: Settings

Kind: new

## 1. What it is

`retaskable-window` keeps the person's display choices (window mode, size, interface size, keep on top, remembered place, saving power in the background, launch at login, what closing does) and a second small window, the **Companion**, in one file in the agent's state folder, `window-prefs.json`. The app reads and changes them through `/this-computer/window/*`; the tray can show or hide the Companion. Nothing is a flag: it ships On.

## 2. The file

- `window-prefs.json` sits in the folder of `agent-link` (the state folder the tray also uses). It holds the `WindowPrefs` of the contract plus the remembered `place` (physical pixels: outer `x`, `y` and inner `w`, `h`).
- It is written atomically (a temporary file, then a rename). A file that cannot be read as prefs (not JSON, wrong types, an unknown mode) is renamed to `window-prefs.json.bad` and the defaults are used; a value that is a number off the presets is clamped to the nearest preset.
- First run: no file, the defaults (Windowed 1200 x 800, 100%, remember place, save power, keep running in the tray, Companion off).
- `GET` answers the prefs and `can`. Exactly, for the defaults:

```json
{"mode":"windowed","size":"1200x800","zoom":1.0,"onTop":false,"rememberPlace":true,"launchAtLogin":false,"backgroundSaver":true,"closeKeepsRunning":true,"companion":{"on":false,"height":200,"text":1.0,"edge":"bottom","width":"full","startWithApp":false,"hideWhenIdle":false,"only":false},"can":{"onTop":true,"launchAtLogin":true,"borderless":true,"fullscreen":true,"companion":true}}
```

`place` appears once the window has been placed. `launchAtLogin` reports what the computer says (the login item exists), not only what was last asked.

## 3. The routes

Answered by the window process before anything is sent to the agent, only for the window's own origin (`app://localhost`, `http://app.localhost` on Windows): a request whose `Origin` is present and is not that origin gets 404.

| Request | Does | Answers |
| --- | --- | --- |
| `GET /this-computer/window/prefs` | nothing | 200, prefs and `can` |
| `PUT /this-computer/window/prefs` | merges the partial body, applies, saves | 200, prefs and `can` |
| `POST /this-computer/window/companion` `{"show":bool}` | shows or hides the Companion, saves `companion.on` | 200, prefs and `can` |
| `POST /this-computer/window/focus` | brings the main window forward | 200 `{"ok":true}` |

All answer `application/json`. Rules for a body: it must be a JSON object (400 otherwise, nothing changes); unknown keys are dropped; `place` is the window's own and is dropped; `mode`, `size`, `edge`, `width` must be one of the contract's words and a boolean must be a boolean, else 400 and nothing changes (the whole body is checked before anything is applied); `zoom`, `companion.height` and `companion.text` are numbers clamped to the nearest preset. A setting this computer cannot do (`can.x` false) is left off. A wrong method is 405, any other path under the prefix is 404.

## 4. Applying

- **Mode**: Windowed (decorated, at the chosen size and place), Borderless (no decorations, the current monitor's size and position), Full screen (`Fullscreen::Borderless`). Leaving Borderless or Full screen returns to the size and place before (rule 3 of the contract).
- **Size**: a preset is the inner size in logical pixels. A person who drags the window to another size sets `size` to `custom`, saved with the place, after the resizing stops for half a second.
- **Interface size**: the web view's zoom.
- **Keep on top**: on for the main window in Windowed and Borderless, never in Full screen.
- **Remember where the window was**: on, the place is saved (debounced) while Windowed, and used at the next start if any screen still shows part of it (at least 100 x 50 pixels); otherwise the window opens centred (rule 2).
- **Save power in the background**: when the main window loses focus the page gets `data-background="1"` on its root element and its animations and transitions are paused; gaining focus clears both.
- **Launch at login**: macOS a LaunchAgent in `~/Library/LaunchAgents` (the same login item as the tray's Start at login), Windows the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value `Retaskable`, Linux the XDG autostart `.desktop` file. It starts the agent, which opens the window. A debug build without `build.json` cannot (`can.launchAtLogin` false).
- **Closing**: with `closeKeepsRunning` the window process ends and the agent stays in the tray. Without it the window also asks the agent to quit, by leaving `quit-app` in the state folder, which the tray takes at its next look (two seconds).

## 5. The Companion

- A second borderless window, always on top, no taskbar or task-switcher entry where the platform allows, created unfocused and never given focus by the window (it never brings itself forward, and "Open Retaskable" brings only the main window forward).
- Geometry: on the main window's monitor; height is `companion.height` logical pixels; `edge` is the bottom or top of the monitor; `width` full is the monitor's width, `card` is 60% of it between 480 and 1000 logical pixels and centred. Tao gives no work area, so the strip is placed against the monitor's edge (a Dock or taskbar can be behind it).
- It loads the app's `/companion` page through the same protocol, zoomed by `companion.text`. The page marks its root with the attribute `data-companion`; when the window has not seen that attribute after six seconds, or the app files are missing, it shows "Companion is not available in this version of the app." so it is never blank.
- Opens at start when `companion.startWithApp`; shown and hidden by the route, by the tray item **Show Companion** / **Hide Companion**, or by the prefs. Hidden while the main window is Full screen and shown again when it leaves. Resized and moved at once when `height`, `edge`, `width`, `text` change, or when the main window changes screen. Ends with the window process, and the tray's Quit asks the window to end.
- `hideWhenIdle` is the page's to honour (it knows when there is nothing to show); the window only holds the setting.

### Companion only

`companion.only` makes the Companion the only window shown: the main window hides and the strip is on (setting `only` turns `on` on, turning `on` off clears `only`). The app's buttons at the top right switch between the two views: in the main window **Companion** sends `{"companion":{"only":true}}`; in the strip **Full screen** sends `{"companion":{"only":false},"mode":"fullscreen"}`. Asking for the app (the tray's Open Retaskable, a sign-in code) clears `only` and brings the main window back. It is never saved as on: the main window always opens with the app.

## 6. The tray

The tray gets **Show Companion** / **Hide Companion** (next to Open Retaskable, only when there is a window). The tray and the window talk by files in the state folder, like the focus request: `window-command` (lines `companion-show`, `companion-hide`, `quit`) written by the tray, taken by the window four times a second; `quit-app` written by the window, taken by the tray. The label follows `companion.on` in `window-prefs.json` while the window runs. With no window open, choosing it opens the window with the Companion shown.

## 7. Not done here

- The Window, Companion and Sound cards, the `/companion` page and the sound player are the app's (build step 3).
- A work area (Dock, taskbar) for the Companion, and more than one monitor beyond "the main window's".
