# The Agent in Docker — Spec

Status: v0.1. Builds on [agent.md](agent.md) sections 4 and 6, [cloud.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/cloud.md) section 4.2 (linking a machine), [tray.md](tray.md) section 4.7 (the terminal menu) and [ci-link.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/ci-link.md).

Theme: Orchestration

Kind: new

## 1. What it is

The same agent, run in a Linux container on a Windows machine with Docker Desktop (WSL2), instead of on Windows itself. Nothing in the agent changes for it beyond section 4 and the machine's name (section 3.4).

Why: on Windows every new process is slow (Defender scans each one, and without admin it can't be told not to). Measured on the operator's machine: `node -e 0` 272 ms on Windows against 15 ms in a container, `git --version` 76 ms against 0.6 ms. The agent and its checks start thousands of processes, so `npm test` takes about 2 minutes on Windows and about 20 seconds in the container (section 6).

The files are in `docker/agent/`: `Dockerfile`, `compose.yaml`, `start.sh` and a `README.md` for the operator.

## 2. The image

- **Base:** `node:22-bookworm-slim`, Node's major version from `.node-version`.
- **Tools:** git, `gh` (GitHub's apt repository), `glab` (GitLab's release `.deb`, version pinned by the `GLAB_VERSION` build argument), the Claude Code CLI (`npm i -g @anthropic-ai/claude-code`), python3, `tini` as PID 1, and Playwright's Chromium with its OS libraries at the version in `package-lock.json` (`PLAYWRIGHT_VERSION`, 1.63.0), installed in `/ms-playwright` for every user. Cursor's agent isn't installed: a project that picks Cursor needs it added.
- **User:** `node` (uid 1000), not root. Claude Code's own updater is off (`DISABLE_AUTOUPDATER`): its install is root's, and a new one comes with a rebuild.
- **git** trusts every folder (`safe.directory '*'`, system-wide): the container holds only its own volumes, and bookworm's git has no `/work/*` pattern.
- **Nothing secret** is in the image: no token, no login, no checkout.
- **No GPU.** The operator's Docker can pass one through, but nothing here uses it and the compose file doesn't ask for it.

In this Rust agent, `docker/agent/` (`Dockerfile`, `compose.yaml`, `start.sh`, `README.md`) is the port, built from the repo root with `docker compose -f docker/agent/compose.yaml up -d --build`. The image is still `node:22-bookworm-slim` with the same tool list (git, `gh`, `glab` pinned by `GLAB_VERSION`, `python3`, `tini`, `procps` (`ps`: a project's checks may look at processes, as Retaskable.com's lane test does; added 2026-11-18), Playwright's Chromium pinned by `PLAYWRIGHT_VERSION`, the Claude Code CLI pinned by `CLAUDE_CODE_VERSION` with `DISABLE_AUTOUPDATER` set, Cursor's agent left out) and the same `node` uid-1000 user, `safe.directory '*'` and no-secret rule — Node stays the base image because the Claude Code CLI and the projects the agent builds and tests still need it, even though the agent itself no longer does. It also carries a Rust toolchain (`RUST_TOOLCHAIN`, default `stable`, minimal profile with `clippy` and `rustfmt`, plus `build-essential` and `pkg-config`; `none` leaves it out), so a computer in this image can run a Rust project's checks — this agent's own `cargo test`, `cargo clippy` and `cargo fmt` among them (**[Decided 2026-11-18]**: without it the Docker agent reported main red with `cargo: not found`). The difference is the agent's own executable: a multi-stage build cross-compiles `retaskable` (`cargo build --release --bin retaskable`, with `assets/settings.html` copied in for its `include_str!`) and bakes the binary straight into the image, instead of cloning a checkout and running it from source. Before switching to `node`, the image also creates and hands over the volumes' mount points (`/work`, `/home/node/.claude`, `/home/node/.config/gh`), since Docker would otherwise create a fresh named volume's mount point as root.

**[Built 2026-11-19]** Releases publish the images: `.github/workflows/images.yml` builds `docker/agent/Dockerfile` and `docker/ci/Dockerfile` for linux/amd64 and linux/arm64 on a `v*` tag (or by hand) and pushes `ghcr.io/retaskable/retaskable-agent` and `ghcr.io/retaskable/retaskable-ci` tagged `<version>` and `latest`, with OCI labels (`org.opencontainers.image.source` links the package to the repo). Both compose files now name that image (`:${RETASKABLE_VERSION:-latest}`) and keep `build:`, so `up -d` pulls and `up -d --build` builds from source. Nothing secret is built in: the Dockerfiles copy source only, and secrets are saved at run time into the data volume (section 3.3).

## 3. How it runs

### 3.1 Volumes

Named Docker volumes, never a Windows folder mounted in (a bind mount is slow and scanned):

| Volume | Mounted at | Holds |
|---|---|---|
| `work` | `/work` | Retaskable's checkout (`/work/Retaskable.com`), which the agent updates itself in; its `.retaskable/` data, with `credentials.json` (section 4); every project's checkout, cloned beside it, and their lanes' worktrees (`/work/.retaskable-worktrees/<project>`, agent.md section 4.1) |
| `claude` | `/home/node/.claude` | Claude Code's settings and sign-in (`CLAUDE_CONFIG_DIR` points there, so `.claude.json` is kept too) |
| `gh` | `/home/node/.config/gh` | `gh`'s settings |

Rebuilding the image or recreating the container keeps all three.

**One data volume for the agent and the CI runner** (**[Decided 2026-11-16]**, the owner: "Shared data folder"). `docker/agent/compose.yaml` and `docker/ci/compose.yaml` both declare `volumes: { data: { name: retaskable-data } }` and mount it at `/data`, so the code agent (`RETASKABLE_DATA_DIR=/data`) and the CI runner (its part, `/data/ci`) share the one data folder, and the agent's settings page manages both programs' settings and secrets under a tab each (agent-settings.md section 4.6). The folder holds `/data/secrets.key` (the one data key), `/data/ci/credentials.json` (the runner's link's token file) and the rest of each program's files. Two compose projects name one volume, and whichever is started first creates it (checked with two throwaway projects on a scratch volume: no warning, and both saw each other's files). `docker compose down -v` in either project deletes it for both, so never use `-v` here.

In this Rust agent, the volumes are four: a `data` volume at `/data` is the data folder (`RETASKABLE_DATA_DIR=/data`: `config.json` with the saved secrets, `secrets.key`, `start-paused.json`, link credentials, events), and `work` holds only each linked project's checkout and lane worktrees — there's no Retaskable.com checkout to keep beside them, since the agent itself is the image's baked-in binary, not something cloned into `/work`. The image makes `/data` and gives it to `node`, so a fresh volume is writable.

### 3.2 First run

`start.sh` is the container's command. Each start it: runs `gh auth setup-git` when `GH_TOKEN` is set (git over https then signs in with it); sets git's `user.name` and `user.email` from `GIT_USER_NAME` and `GIT_USER_EMAIL`; clones `https://github.com/Retaskable/Retaskable.com` (`RETASKABLE_REPO_URL` overrides it) into `/work/Retaskable.com` when there's no checkout yet; runs `npm ci` when `node_modules/` or `app/node_modules/` is missing; then runs `node agent/scripts/supervise.mjs` with its own arguments, which starts the agent again when it restarts itself (exit code 75, agent.md section 7). After that the agent's self-update keeps the checkout and its packages current, as on any machine.

In this Rust agent, `start.sh` only sets git's `user.name` and `user.email` and then `exec`s `retaskable`; it runs no `gh auth setup-git` and reads no token, since the agent does that itself for a saved `GH_TOKEN` (`Secrets::apply`, agent-settings.md section 3.3) — there's no checkout to clone or `npm ci` to run first, and no supervise loop: this port has no release-bundle self-update yet (`installers/03-the-bundle-agent-bundle.md` section 3.12 isn't built), so getting a newer agent means rebuilding this image, not something a running container fetches for itself.

### 3.3 Credentials by environment

Set in the shell that runs `docker compose`, or a `.env` file beside `compose.yaml` that is never committed:

- `GH_TOKEN` (required): `gh`'s login and git's over https.
- `CLAUDE_CODE_OAUTH_TOKEN`: a long-lived Claude Code token from `claude setup-token` (a Claude subscription's). `claude auth status` counts it as signed in, so the first-run check (first-run-check.md) does too. Or leave it unset and sign in once inside the container (`docker exec -it retaskable-agent claude`, then `/login`), or copy a `.credentials.json` into the `claude` volume; either is kept in the volume.
- `RETASKABLE_WOODPECKER_TOKEN` (optional): Woodpecker's logs for failed checks, as on Windows.
- `GITLAB_TOKEN` (optional): `glab`, for GitLab projects.
- `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN` (optional): the computer that runs retaskable.com's rollouts, for the `traffic` and `health` commands ([rollout-on-server.md](rollout-on-server.md) section 3, slice 3). Other projects leave them empty.

The agent's sessions inherit its environment, so these reach `claude -p`, `gh` and the checks, as the same logins do on Windows through the OS store and the user's environment.

In this Rust agent, no secret is passed in the environment: the compose file passes none. Each is saved once with `retaskable secret set <NAME>` (agent-settings.md section 3.3: asked for with no echo or piped on stdin, never an argument; sealed under the key in `/data/secrets.key`, which the first save makes), for example `docker compose -f docker/agent/compose.yaml run --rm agent retaskable secret set CLAUDE_CODE_OAUTH_TOKEN` before the first start. At start the agent decrypts the saved ones into its own environment, where `claude -p`, `gh`, `glab` and the checks inherit them, and runs `gh auth setup-git` for a saved `GH_TOKEN`. A saved secret wins over the same variable if the container's environment also sets one, which fills it only until one is saved, and the page's Reset (or `retaskable secret reset <NAME>`) goes back to that variable's value (**[Decided 2026-11-16, the owner: "i said i wanted the config/web secrets to override the env not the other way around"]**, agent-settings.md section 3.3). The compose file runs `RETASKABLE_ORCHESTRATOR=runs` (production), and Claude Code keeps running with `--permission-mode auto`. `RETASKABLE_WOODPECKER_TOKEN` is not one of the saved secrets here and is still passed through from the environment when set.

### 3.4 The machine's name

A container's host name is a random id. `RETASKABLE_MACHINE` names the machine instead, wherever the agent says its name (the `/link` page, the connector's hello, merge locks, tryouts), e.g. `jcnash-docker`; the compose file also sets the container's host name to it. Unset, the agent uses the host name, as before (`machineName`, `agent/src/link.ts`).

In this Rust agent, this was already built for every machine (`machine_name`, `src/link/mod.rs`), not added for this container; the compose file passes `RETASKABLE_MACHINE` through and sets the container's host name to it the same way.

### 3.5 The terminal menu

There's no desktop in the container, so with a terminal the agent draws the tray's menu in it (tray.md section 4.7). The compose file keeps one open (`stdin_open`, `tty`), and `docker attach retaskable-agent` reaches it. **Ctrl-P Ctrl-Q** leaves it running; Ctrl+C there stops the agent, and the container with it (`restart: unless-stopped` starts it again; `docker compose stop` stops it for good). The menu's **Quit** is the same.

In this Rust agent, there's no tray menu yet in any environment, so the compose file doesn't open a `stdin_open`/`tty` terminal for one and `docker attach` has nothing to show. `docker compose logs -f` is how you watch the container today, and `docker compose stop` (or `down`, which also removes the container but keeps the volumes) is how you stop it — the agent already shuts down gracefully on that signal (`serve()`'s `with_graceful_shutdown`, `src/main.rs`).

## 4. Credentials without an OS credential store

The agent keeps its secrets (the refresh token of each link, [cloud.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/cloud.md) section 4.2; the CI tokens and the agent's sealing key, [ci-link.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/ci-link.md); issue trackers' keys, issue-import.md) in the OS credential store through `@napi-rs/keyring`. A container has none: no Secret Service, and Docker's default seccomp profile refuses the kernel keyring, so every read and write throws (`Couldn't access platform storage: PermissionDenied`).

- **The rule** (`agent/src/credentials.ts`): on Linux, the agent reads a probe entry once; if that throws, there's no OS credential store and every secret goes in `.retaskable/credentials.json` instead, by service and account as in the store. Windows and macOS always use the OS store, and so does Linux wherever the probe works (a desktop's Secret Service, or the kernel keyring on a headless box), exactly as before.
- **The file** is written whole to a temp file created with mode 0600 and renamed over, so it's never half written nor readable by another user; a write tightens a looser mode. A file that isn't JSON is an error, never read as empty (a write would wipe the other tokens).
- **At start** the agent says so: "No OS credential store here: link tokens and keys are kept in …/credentials.json, readable by this user only."
- **The trade:** anyone who can read the `work` volume (or run `docker exec` as the user that owns Docker) has the tokens, as with any server's token on its disk. That's the same reach as the checkout, the session transcripts and the `GH_TOKEN` in the container's environment. Forgetting a link from the menu, or unlinking the computer on retaskable.com, revokes it as anywhere else.

In this Rust agent, this rule was already built for every machine (`OsStore`, `FileStore`, `os_store_works`, `credential_file_note`, `src/link/credentials.rs`), not added for this container; it probes the same way on Linux and was confirmed to fall back and log the same banner when run in this container, which has neither a Secret Service nor kernel-keyring access.

In this Rust agent the tokens saved on the settings page are not in `credentials.json` but ciphertext in the config ([agent-settings.md](agent-settings.md) section 3.3). A container has no OS store to hold the key for them, so set `RETASKABLE_SECRETS_KEY_FILE` (the image sets it to `/data/secrets.key` in the `data` volume: a file holding a 32-byte key as base64, mode 0600; the first save makes it if it isn't there) or `RETASKABLE_SECRETS_KEY`; with neither, the page says secrets can't be saved. **The key then sits in the same volume as the config**, so protection there is file permissions, the same reach as the trade above.

## 5. Switching a machine over

1. Build and start it: `docker compose -f docker/agent/compose.yaml up -d --build`, with the section 3.3 variables set.
2. Stop the Windows agent (its tray's **Quit**), so two agents don't claim work for the same projects.
3. `docker attach retaskable-agent`, then **Link to ▸ Production ▸ Link**: the menu says the code and the `/link?code=…` address; open it on Windows, check the machine's name (`RETASKABLE_MACHINE`) and approve. Or `docker exec -it -w /work/Retaskable.com retaskable-agent npm run link`. Once that's approved the agent starts the shared backlog's link by itself: its `/link?code=…` address is in the log and in **Requests** (`npm run link -- backlog` does the same); approve it the same way. The same **Link to** for any other environment.
4. On retaskable.com, Settings → **Link project…** for each project: it's cloned into `/work` beside Retaskable's checkout. Settings → CI → **Link** seals the Woodpecker token to the new computer, unless `RETASKABLE_WOODPECKER_TOKEN` is set.
5. Resume the projects. The Windows computer can be unlinked on retaskable.com once the container has taken over.

In this Rust agent the container is `retaskable-agent-docker`, secrets are saved before step 1's start (section 3.3), it starts paused until step 5 (section 8), and step 3's tray menu doesn't exist yet (section 3.5), so link the computer with `docker exec -it retaskable-agent-docker retaskable link [production|staging|local]` instead: it runs the same device flow in the terminal, printing the code and the `/link?code=…` address to approve the same way. `retaskable link backlog` does the shared backlog's link the same way, though it also starts by itself once the computer already holds a cloud link (`auto_link_backlog`, `src/main.rs`). Step 4's **Link project…** and CI **Link** aren't wired to this port's CLI yet, on this or any other machine — that's a later item, not this one — so until then a project is added by hand, cloned under `/work` and pointed to from `/work/.retaskable/config.json` (`docker/agent/README.md`), the same on every machine running this port.

## 6. Measured

On the operator's machine (2026-10-16), the full `npm test` (lint, 3,318 agent, cloud, backlog, shared and scripts tests, then 898 app tests) in a container with the checkout in a volume: **19 s**; on Windows, the same commit: **126 s**. `npm ci` 18 s against 21 s; `npm run typecheck` 12 s in the container. The image is 1.74 GB: 1 GB of it is Chromium and its libraries, 270 MB Claude Code.

**Ownership of the shared volume** (**[Decided 2026-11-16]**). The agent runs as `node` (uid 1000) and the runner used to run as root; files either makes at 0600 (`secrets.key`, the credentials) would be unreadable to the other. The runner now runs as uid 1000 too (`user: "1000:1000"`, an `ci` user made in `docker/ci/Dockerfile`, `/data` and its git config working for that uid: git's credential helper is `--system`, and `gh` and git need no per-user config), and its container gets the Docker socket's group with `group_add: ["${DOCKER_GID}"]`. `DOCKER_GID` is required (the compose file refuses to start without it) and comes from the socket on the host: `export DOCKER_GID=$(stat -c %g /var/run/docker.sock)`. Verified by building the image and running `docker version` as uid 1000 with the socket and that group, then `git` and `gh` as that user. Either image makes `/data` owned by uid 1000, so a fresh volume is writable whichever container creates it first.

**The trade-off.** The agent's container, where Claude sessions run, can now read the runner's files in `/data/ci`, including the runner's store link's token (`credentials.json`) and the runner's sealed secrets (and the key that opens them is the agent's own). Before, a session in the agent could not reach any of that. The Docker socket does not move: only the runner's container has it, and the agent still never gets it, so a session still can't start containers or reach the host through Docker. What the owner accepted is the shared reach inside one computer's data folder, as on a native install where one user owns all three programs' files.

**Moving to the shared volume.** The old `retaskable-ci_data` volume (the link token, mirrors, logs, the key) is copied into `retaskable-data` once, ownership fixed (`docker/ci/README.md`, "Moving to the shared volume", the commands in order). The agent's old `retaskable-agent-docker_data` volume held only a saved `GH_TOKEN` and its own key and no link: don't copy it. The runner's key becomes the shared key, so a `GH_TOKEN` the agent had sealed under its old key could not be opened; save it again (`docker exec -it retaskable-agent-docker retaskable secret set GH_TOKEN`) or on the page's Code agent tab.

## 7. Reaching the pages from the host

**[Decided 2026-11-16]** The code agent's settings page (4700) and the CI runner's (4702) are reachable from the host's browser, Windows included, and from nowhere else.

- **The publish.** Each compose file publishes its port on the host's `127.0.0.1` only (`"127.0.0.1:4700:4700"`, `"127.0.0.1:4702:4702"`), never on another address. Docker then delivers the host's connection to the container from the container network's default gateway, not from a loopback address, and only a page listening on `0.0.0.0` inside the container is reached at all.
- **The opt-in.** `RETASKABLE_TRUST_DOCKER_HOST=1`, set by both compose files, makes the page (the neutral `src/page_host/`, so the code agent's settings server and the CI runner's `serve` alike) listen on `0.0.0.0` inside the container, read the default route's gateway from `/proc/net/route` once at start (logged), and count a request from that address as this computer: for the one-time sign-in link, the password-optional sign-in and saving secrets (agent-settings.md section 4.3 and 4.4). Another peer is treated exactly as with network access off: refused with the same 404. Host and Origin stay `localhost:<port>` or `127.0.0.1:<port>`. Linux only, and without the variable nothing changes (`127.0.0.1`, loopback only). With no gateway readable nothing is trusted.
- **Why the publish is the boundary.** The container's own network gives the page `0.0.0.0` and nothing else to tell the host from another container, so what makes the gateway mean "the host" is that the port is published on `127.0.0.1` only and no other program is given the gateway's address. The project rule (CLAUDE.md) reads "binds `127.0.0.1`; inside a container started with the Docker opt-in it binds `0.0.0.0` and is published on the host's `127.0.0.1` only".
- **Signing in.** Open `http://localhost:4700/settings` (agent) or `http://localhost:4702/settings` (CI). The one-time link is in each container's log (`docker compose logs`): with the opt-in, the code agent prints one at every start ("Settings page, open it once with: …"), as the CI runner does; `docker restart` prints a new one. The agent's port is `RETASKABLE_PORT` (default 4700), the same inside the container and on the host, since the page checks that Host names its own port: set it (e.g. 4710) when another agent on the computer already has 4700. The session cookie's name carries the port (`retaskable_settings_session_<port>`): a browser keeps cookies by host, not port, so the two pages would otherwise sign each other out. A password set on either page (the code agent's in its "This page" card, the CI runner's with `retaskable-ci set-password`) also signs in from the host, so a spent link isn't the only way in.

## 8. Starting paused

A new computer must not take work before its owner says so. The agent compose file sets `RETASKABLE_START_PAUSED=1` (agent-settings.md section 3.4): each project this computer has not paused this way before starts with this computer's own pause on, recorded in `/data/start-paused.json`, until someone resumes it from the site or the page; a restart after that doesn't pause it again, and a project linked later starts paused too. Starting before the first start with no project yet is fine: nothing is recorded until there is one.

## 9. Other ways to run it

- **A native install** already shares one data folder (the three programs' parts of `paths::data_dir`: the root, `chat/`, `ci/`), so the tabs work as they are, with nothing to set up.
- **Kubernetes** is the same model, the shared data folder. The simplest is the agent and the CI runner as two containers in one pod sharing one volume; if the pods may land on different nodes, use a PersistentVolumeClaim with `ReadWriteMany`. Use one uid for both containers, or a shared `fsGroup` in the pod's `securityContext`, so each can read what the other makes at 0600 (as section 3.1 does with uid 1000). The CI runner needs a Docker socket (agent-ci.md section 3.6), which a cluster may not offer; without one it can't run checks. There are no manifests in this repo.
- **A CI runner on another computer** has its own page there and shows here as "not installed on this computer": programs have no channel between computers (programs.md), and the page edits only files in its own data folder. A read-only status taken from the store could come later.

## 10. Disk hygiene (2026-11-19)

**[Decided 2026-11-19]** On 2026-11-19 the owner's Docker Desktop disk filled completely. Docker's data was corrupted and lost, and the agent's data volume (links, saved secrets, events) went with it. Nothing in the product cleaned up after itself, and nothing noticed the disk filling. From now on the agent and the CI runner each clean up what they make and stop taking work before the disk is full.

**Docker Desktop's disk.** On Windows and macOS all containers, images and volumes live in one virtual disk (the WSL2 `docker_data.vhdx`, or Docker Desktop's `Docker.raw`). It grows as Docker uses space but **does not shrink on its own** when Docker frees it, and when it reaches its limit (or the host drive is full) Docker stops and its data can be damaged. `docker system df` shows what Docker holds (images, containers, volumes and build cache, with a RECLAIMABLE column; add `-v` for each volume's size). The data volume `retaskable-data` is the one thing here that cannot be rebuilt, so its disk is what the guard protects. Back it up, or keep the Docker Desktop disk image on a drive with room. Docker Desktop's Settings, Resources, "Virtual disk limit" sets the size it may grow to.

**The CI runner prunes its own artifacts** (`src/agent_ci/disk.rs`, `exec.rs`). Everything is scoped to what the runner made; it never touches a container, volume or named image it did not create:

- *After each job:* `docker rm -f -v` of the job's three step containers (fetch, warm, check), with their anonymous volumes. Each is already `docker run --rm`, so this removes only one a killed or timed-out `docker run` left. The runner makes no per-job image or network, and the job's checkout is inside the container (`git clone /m /w`, gone with it): the host keeps one cached bare mirror per repo and nothing else per job.
- *At start, then hourly:* stopped step containers more than an hour old, found by the label every step container now carries, `org.retaskable.ci-runner=<computer>` (beside the compose group label; the name prefix `agent-ci-<computer>-<repo>--` still finds leftovers at start); dangling images (untagged, used by no container) more than a day old, never a named image; Docker's build cache over a cap (`AGENT_CI_BUILD_CACHE_GB`, default 10; `docker builder prune --keep-storage`, which trims only over the cap, oldest first); the runner's `agent-ci-npm` and `agent-ci-cargo` cache volumes over a cap each (`AGENT_CI_CACHE_GB`, default 5; oldest files first, only paths inside the volume, and only while no check is running; never the mirror or the dependencies volume); the check logs by age (7 days, as before) and by total size (`AGENT_CI_LOG_MB`, default 500, oldest first); and the bare mirrors of repos no longer in its settings (one per configured repo is kept). A cap of 0 turns that cleanup off.

**The agent cleans its lanes and its transcripts** (`src/disk_keeper.rs`, `src/lanes/build_output.rs`, `src/orchestrator/driver/disk_pass.rs`). A lane stays a worktree between items so its build stays warm (agent/04-architecture.md section 4.1: kept, not made per item), so it is not removed when an item is merged, skipped or dropped. What grows in it is `target/` and `node_modules/`: a lane nobody holds that has been idle for 24 hours (`RETASKABLE_LANE_IDLE_HOURS`) has those two folders deleted (at the lane's root and one folder down; never a link, never a folder with a tracked file, never a held lane), and the checkout stays for the next item. A lane freed for good, when `lanes` is lowered, is removed whole by `git worktree remove --force` as before, ignored folders included. Session transcripts under `projects/<id>/runs/` are pruned hourly by age (30 days) and size (5 GB, oldest first). The same cleanup removes the leftover worktree of a finished spec draft (`src/draft_sweep.rs`: a `draft-<id>` folder under the worktrees folder) and its local `retaskable/spec-<id>-*` branch, which a restart, an older agent or a draft finished while the computer was off left behind. A draft counts as finished when the store lists it as `merged` or `discarded`, or does not list it at all, and this agent is not running it; a draft waiting on a person's answers (`queued`, `drafting`, `needs_person`) keeps its worktree, and when the store can't be read nothing is removed. Lanes and the planner folder are never touched. Nothing else under the data folder is touched: not the state, the events, the links or the secrets.

**The disk guard.** Every 5 minutes (every minute while it holds) each program reads the free space of the disk its files are on: the agent's data folder and each project's worktrees folder, the runner's data folder (the `retaskable-data` volume, so in Docker it is the Docker disk's free space).

| | |
|---|---|
| Hold below | 10 GB free (`RETASKABLE_DISK_MIN_FREE_GB`; 0 turns the guard off) |
| Resume at | 10 GB plus a 5 GB margin, 15 GB free (`RETASKABLE_DISK_RESUME_MARGIN_GB`), on every folder watched |

While it holds, the agent takes no new work: its `health` report carries `refused: "Disk nearly full: N GB free on <path>; cleaning up, taking no new work"` (the store's existing field, as for "signed out"; the board shows it and the store sends no tasks), and sessions already running finish. The runner starts no new check (its slots shrink to none; a running check finishes), and the same text is `lastError` in its `status.json`, which the settings page and the panel show. The runner has no `health` op of its own, so the store's board does not carry it. `ownFailure` is not used for this: it is held until a session starts well, and the disk guard lets go by itself. The moment the guard holds each runs an immediate cleanup in the same terms as above, tighter (lanes idle for any time, transcripts of 7 days and 1 GB, a quarter of each cache cap), and again every 5 minutes while it holds. The guard never deletes outside what the program made: the agent's lanes and transcripts, the runner's own containers, volumes and folders.

Tests: `src/disk/tests.rs` (thresholds, the margin, the lowest folder deciding, what a plan deletes by age and size), `src/disk_keeper/tests.rs`, `src/lanes/build_output.rs`, `src/agent_ci/disk/tests.rs` (the filters that keep it to the runner's own) and `src/agent_ci/disk_guard_tests.rs`.

## 11. One install and a wizard (2026-11-20)

**[Decided 2026-11-20]** The owner, after setting up again by hand: "this is way too hard, can you make the default install the agent and ci and then it needs a wizard that walks me through each step of what it needs." [setup-wizard.md](setup-wizard.md) is the spec: `docker/compose.yaml` starts the agent and the CI runner from the published images with no variable required; the runner's entrypoint finds the Docker socket (`docker.sock.raw` with its group on Docker Desktop, else `docker.sock` with its own) itself; git's identity comes from the linked GitHub account and not `GIT_USER_NAME`/`GIT_USER_EMAIL` (no longer read by `start.sh` or the agent compose file); the runner takes the agent's `GH_TOKEN` and its projects as its repos from the shared `retaskable-data` volume; and the settings page opens on a Setup wizard, signing in by itself from the host while any step is missing (the one-time log link stays, for after setup). Sections 3.2, 3.3 and 5 above describe the earlier by-hand setup, which the wizard replaces; `docker/agent/compose.yaml` and `docker/ci/compose.yaml` keep working for the agent alone and a server-only runner.

