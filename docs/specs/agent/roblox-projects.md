# Roblox projects: scan, install, checks, local Play

Status: v0.1 (2027-01-01). Builds on [09.1](09.1-what-the-computer-works-out-for-a-projects-settings.md), [06.3](06.3-review.md), [09.3](09.3-what-the-computer-does-when-a-command-asks.md), [first-run-check.md](../first-run-check.md), and Retaskable.com's [project-types.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/project-types.md) section 6 and [computer-tags.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/computer-tags.md) section 2.

Theme: Roblox

Kind: new

## 1. What it is

The agent works on a Roblox project command-line only: the scan knows one, its tools are installed before checks, its five checks run, and Play serves it to Roblox Studio with `rojo serve`.

## 2. The copy from Retaskable.com

project-types.md section 6 is the source of truth; this is its copy (2027-01-01). Section 3 says how the agent builds it.

> A Roblox project is a `game`, built command-line only: Rokit pins the tools, Wally installs the packages, Rojo 7.x, StyLua, Selene, luau-lsp and Lune run the checks. Studio is for a person, not for checks or Play.
>
> - **Detection.** A repo is a Roblox project when it has a root `default.project.json` **and** a `rokit.toml` or a `wally.toml`. Either manifest alone is not a Roblox project, and a `default.project.json` with neither manifest is not one either. The scan suggests type `game` for it, and its checks and Play command come from this section, not from a `package.json` or `Cargo.toml` in the same repo.
> - **Install before checks.** Before any check, run `rokit install` when `rokit.toml` exists, then `wally install` when `wally.toml` exists, in that order and each only when its manifest exists. A failed install runs no checks. `~/.rokit/bin` is on `PATH` for the checks and for Play, so the pinned tools are found.
> - **The five checks, in order.** `stylua --check src`; `selene src`; `rojo sourcemap default.project.json -o sourcemap.json` then `luau-lsp analyze --sourcemap sourcemap.json --definitions <Roblox globalTypes.d.luau> src`; `lune run test`; `rojo build -o build.rbxl`. A check that fails stops the rest, as with any project's checks. The `<Roblox globalTypes.d.luau>` is the definitions file shipped with the Roblox tooling, passed by path.
> - **Play.** The Play command is `rojo serve` (port 34872, Rojo's default; roblox-play.md's 3345 is wrong). When Play starts, say the command, the port and "connect from Studio", then remind at 2 minutes and fail at 10 minutes with "Play timed out: no Studio connection" if no Studio connection has been seen. If `rojo serve` exits by itself, report its last 20 lines and don't restart it. If `rojo` is missing, say so and name `rokit install`; never install silently. A busy port or a second Play is refused, naming the port. Stop kills only the server this Play started.
> - **Computer needs.** A Roblox project needs neither `gpu` nor `display` — all its checks are headless — unlike other `game` projects. So a Linux computer can take it.
> - **Out of scope for now.** Publishing, Open Cloud Luau Execution smoke tests, and Phone Play for Roblox.

## 3. Decisions

- **[Decided]** The detection rule, type `game`, Play command `rojo serve` on port 34872, the install order, the five checks in order, no `gpu` or `display`, a `rokit` setup-check line, and the Play behaviour above (the request, 2027-01-01).
- **[Decided]** `detect()` and its 10 unit tests are ported from `src/scan.rs` in `jamez667/roblox`. That repo is not changed.
- **[Decided]** The definitions file is fetched and cached by the agent (the request). This is how the agent gets the file section 2 calls "shipped with the Roblox tooling".
- **[Decided]** Out of scope: publishing, Open Cloud, Roblox Phone Play.
- **[Proposal]** Everything else in section 4 marked so.
- No release flag: the agent ships it on ([no-agent-flags.md](../no-agent-flags.md)). Only a Roblox project behaves differently. The way back is an agent release that reverts it.

## 4. Behavior

New Roblox code goes under `src/roblox/`; the files named below only call it.

### 4.1 Scan (`src/scan.rs`)

- Port `detect()` as it is: pure, over the file names at the repo's root, matched with their exact case. The caller lists the root with `read_dir`; it never asks `Path::exists`, which ignores case on Windows and macOS.
- `detect_project_type` asks it first and answers `Game`.
- `detect_checks` asks it next, ahead of the Cargo and npm rules, and answers play command `rojo serve` and these checks:

| name | command | blocking | timeout |
|---|---|---|---|
| `stylua` | `stylua --check src` | no | 120 s |
| `selene` | `selene src` | no | 300 s |
| `types` | `rojo sourcemap default.project.json -o sourcemap.json && luau-lsp analyze --sourcemap sourcemap.json --definitions .roblox/globalTypes.d.luau src` | yes | 900 s |
| `test` | `lune run test` | yes | 600 s |
| `build` | `rojo build -o build.rbxl` | yes | 600 s |

- **[Proposal]** The names, the blocking column (lint and format don't block, as in 09.1) and the timeouts.
- The port keeps the 10 tests' rules. The ported `SUGGESTED_CHECKS` become the commands above, and the test of their order follows.

### 4.2 Computer needs

- The agent works out no needs for any project, and adding a project writes no `needs` (`src/add_project/`), so a Roblox project gets no `gpu` or `display` need and a Linux computer takes its work. Nothing is added for this. Needs someone saved in the project's settings are left as they are.

### 4.3 PATH (`src/env_path.rs`)

- In a Roblox checkout, `~/.rokit/bin` (the home from `HOME`, or `USERPROFILE` on Windows) goes first on `PATH` for the install, the checks, the smoke command, the rollout's commands and Play. Rokit then picks the version `rokit.toml` pins.

### 4.4 Install before checks (`src/proc.rs`)

- The commands, beside `needs_npm_install` / `npm_install_command`: in a Roblox checkout, `rokit install` when `rokit.toml` exists, then `wally install` when `wally.toml` exists, every time, each with a 10-minute timeout. An npm install that the existing rule asks for runs after them.
- Used by `checks.rs` `run_all` (so the baseline too), `smoke.rs` and `rollout/deps.rs`. A failed install is the only run: no check runs.
- A missing `rokit` or `wally` holds the item as a missing program (`unrunnable`), as with `npm`.
- The agent never skips Rokit's trust question (no `--no-trust-check`, no `rokit trust`). An install that fails because a tool isn't trusted holds the item the same way, with: "Run `rokit install` once in a terminal on this computer and say yes to the tools."

### 4.5 Checks (`src/checks.rs`)

- After the install, before `run_all` runs a Roblox checkout's checks, the definitions file is copied to `<checkout>/.roblox/globalTypes.d.luau` (`src/roblox/definitions.rs`).
- **[Proposal]** It is fetched over HTTPS from `https://raw.githubusercontent.com/JohnnyMorganz/luau-lsp/<tag>/scripts/globalTypes.d.luau`, `<tag>` a release fixed in the code (`1.71.0` to start), and cached in the data folder as `roblox/globalTypes-<tag>.d.luau`. A cached file is not fetched again. A failed fetch writes nothing and holds the item: "Couldn't fetch the Roblox type definitions."
- **[Proposal]** `.roblox/`, `sourcemap.json`, `build.rbxl`, `Packages/`, `ServerPackages/` and `DevPackages/` are added to the checkout's `info/exclude`, so a session never commits them. `run_all` adds them.
- The checks run in their listed order. In a Roblox checkout, a blocking check that fails stops the rest; a non-blocking one doesn't. This holds when main fails that check too: the failure doesn't count against the change, and the later checks don't run.
- A run held for this computer (a missing program, an untrusted tool, definitions that couldn't be fetched) isn't sent back to the implementer, isn't cached as the baseline and doesn't report main red. With no program to look for on `PATH`, the checks run again after a minute.

### 4.6 Setup check (`src/setup_check/`)

- A `rokit` line from `rokit --version` (looked for in `~/.rokit/bin` too): "✓ Rokit 1.x".
- Shown when Rokit is found, or when it isn't and a project on this computer is Roblox: "✗ Rokit isn't installed: install it from github.com/rojo-rbx/rokit". It doesn't count toward `setup_checks_pass`, and stays out of `hello.checks` (the hub's checks don't take it). The agent doesn't install Rokit.

### 4.7 Local Play (`src/play.rs`)

- **[Proposal]** These rules apply when the checkout is Roblox and the play command starts with `rojo serve`: Play main, a lane's Play and Play this build. Any other command runs as today.
- **[Proposal]** The port is the command's `--port`, else `servePort` in `default.project.json`, else 34872. The agent passes `--port` so the port it says is the port served.
- Before starting: a second Roblox Play on the port is refused, "Play is already running on port 34872."; a port something else holds is refused, "Port 34872 is already in use."; no `rojo` on `PATH` is refused, "rojo isn't installed here. Run `rokit install` in the project." Play installs nothing.
- Output (stdout and stderr) is captured. **[Proposal]** "Say" and "report" mean the agent's log and the project's event log.
- At start it says: "Running `rojo serve --port 34872` on port 34872. Connect from Studio."
- **[Proposal]** A Studio connection is an established TCP connection to the port, seen on two looks 5 seconds apart (Rojo reports none itself): `/proc/net/tcp` and `tcp6` on Linux, `netstat -ano` on Windows, `lsof` on macOS. No new dependency.
- With none seen, it says a reminder at 2 minutes ("Open this project in Studio and connect to port 34872.") and at 10 minutes stops the server and reports "Play timed out: no Studio connection". Once one is seen, the server runs until Stop, and a later disconnect changes nothing.
- A server that exits by itself: report its last 20 lines; no restart.
- Stop kills only this Play's process tree. Restart is Stop then Play.

## 5. Slices

1. Scan (4.1), and 09.1.
2. PATH, install and setup check (4.3, 4.4, 4.6).
3. Checks (4.5).
4. Local Play (4.7).

Each slice has its tests, with a fake `rojo` / `rokit` / `wally` script on `PATH` (a `.cmd` on Windows), as the `ci_watch` and `agent_ci` tests do. Timers and the connection probe are injected, so no test waits or needs Studio.

## 6. Acceptance

- The 10 ported tests pass. A repo with `default.project.json` and `rokit.toml` or `wally.toml` is suggested as `game` with `rojo serve` and the five checks in order, even with a `package.json` or `Cargo.toml` beside them; a manifest alone, the project file alone or a differently-cased name is not.
- A Roblox project gets no `gpu` or `display` need.
- With fakes on `PATH`: `rokit install` runs before `wally install`, each only with its manifest; both run before the checks, the smoke command and the rollout's commands; a failed install runs no check; a missing or untrusted tool holds the item.
- The definitions file is fetched once and reused; a failed fetch holds the item; the excluded paths never show in `git status`.
- A failed blocking check stops the later ones.
- The setup check shows the `rokit` line as in 4.6.
- Play with fakes: says the command, port and "Connect from Studio"; reminds at 2 minutes; fails at 10 with "Play timed out: no Studio connection"; keeps serving once connected; reports the last 20 lines of a server that exits; refuses a missing `rojo`, a busy port and a second Play, naming the port; Stop leaves other processes on the computer running.
- End to end on the local site with a separate test agent (CLAUDE.md): a Roblox repo is linked as a game with its checks, and Play from the site starts and stops a fake `rojo`.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass, and `cargo test`'s no-flag check with them. The change is in the agent's next release.

System Design impact: `src` gains about 550 lines, mostly in the new `src/roblox/`; `docs` gains this spec. No size limit is recorded for either, so none is passed.

Quality rules touched: Least privilege (the agent runs `rokit install` and `wally install`, which put tools under the person's home; Rokit's trust question is never skipped).
