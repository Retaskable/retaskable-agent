# The Map, agent side — Spec

Status: v0.1, 2026-12-17. The store, the screen and the snapshot's shape are Retaskable.com's [app-map.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/app-map.md) (sections 3 and 4 are the contract); this file is what the agent does. Counting follows the plan budget's rule (idea-plan-done.md section 9.3 rule 6 there).

## 1. What the agent does

- **Builds** one snapshot of a repository checkout with plain code (`src/map/`): parts, sizes, arrows, unused files, health. The model never decides structure or numbers.
- **Sends** it to the store as `map_put { project, snapshot }` after each merge to the default branch of a project, and once at start-up when this computer has no snapshot sent for the commit.
- **Reads words** with one model call for parts that have none yet (`prompts/map-label.md`): `name`, `about`, and proposed `lines` and `deps`. Cached per part id in the project's state folder (`map-labels.json`) and kept until the part's paths change. With no model reachable the folder name and "No description yet" are used, and nothing is cached, so the next build asks again.
- **Runs by hand**: `retaskable map [--json] [--svg <file>] [--repo <dir>]`. Default is a readable table; `--json` prints the snapshot; `--svg` writes a static picture (boxes sized by lines, arrows weighted by count). The command never calls the model.

## 2. The builder

1. **Files**: `git ls-files -z --cached --others --exclude-standard` (so `.gitignore` is honoured); outside a git repo a plain walk that skips `.git`, `node_modules` and `target`. A file that is binary (a NUL in its first 8 KB), over 2 MB or not readable is skipped, never an error. Bad UTF-8 is read lossily.
2. **Counting**: only code files count (a fixed list of source extensions). Not counted: documentation, lockfiles, generated files (`dist`, `build`, `target`, `*.min.*`, a `@generated` or `DO NOT EDIT` header) and vendored directories (`node_modules`, `vendor`, `third_party`). Test files (test folders, `*.test.*`, `*.spec.*`, `*_test.*`, `test_*.py`, `tests.rs`) and, in Rust, the `#[cfg(test)] mod … {` block to the end of a file are `testLines`, kept apart. Lines are all lines, blank ones too, as `git diff --numstat` counts them.
3. **Parts**: the folder of each manifest (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, workspace members included) under the root, else each top-level folder; files at the root form the root part. A part holding over 40% of the code that has subfolders is split into them (its own direct files stay), repeatedly, to four levels. A part under 1% of the code, with no manifest of its own, is merged into its nearest parent part, else into the root part (its folder is added to `paths`). `id` is the slug of the first path (`.` is `root`), made unique by a numeric suffix. `kind` is guessed from the folder (`main`/`index` entry: `app`; `api`, `server`, `worker`: `service`; `data`, `db`, `migrations`: `data`; else `library`).
4. **Arrows**: TypeScript/JavaScript `import`, `export … from`, `require`, `import()` of relative paths (and `@/`, `~/` for the package's `src/`, and workspace package names); Rust `mod x;` and `crate::` paths (also the package's own library name and sibling crates); Python `import`, `from … import`, relative imports. One arrow per ordered pair of parts, `count` the number of importing files per target file, `label` `imports`. Other languages give no arrows.
5. **Dependencies**: `Cargo.toml` dependency tables, `package.json` `dependencies` and `devDependencies`, `pyproject.toml` `dependencies`, `requirements.txt` lines, `go.mod` `require`s. A manifest's count goes to its own part; the root manifest's goes to the largest part without a manifest (preferring `src`).
6. **Unused**: a code file in a language the reader knows that no file imports, not an entry point (`main`, `index`, `lib`, `mod`, `__init__`, `build.rs`, bin, route, page, script, config, test), and whose last commit (`git log -1 --format=%ct -- <file>`) is over 60 days old. At most 50 listed per part. Never deleted.
7. **Health**: from the part's `budget` against what is measured (`lines`, `files`, `deps` from the code; the rest from `measured`): `over` when a measured number is over its limit, `near` at 85%, `ok`, or `unbudgeted` with no limit. The builder is given limits only when it is asked; the store keeps the people's limits (`map_limits`).
8. **Safety**: output is sorted so the same checkout gives the same snapshot. The build has a hard 60 second budget (the unused check stops early and lists what it found; any other phase over time fails the build). Nothing it reads is executed.

## 3. The hook and the op

- The orchestrator's pass, after the minute's fetch, looks at `origin/<default branch>`. When its commit is not the one last sent (kept in `map-sent.json` in the project's state folder, so a restart does not resend), a background task checks that commit out in a temporary detached worktree, builds, adds the words, sends, records the commit, and removes the worktree.
- `map_put { project, snapshot }`: `snapshot` is exactly the shape in the store spec section 3, plus an optional `proposed: { lines, deps }` on a part when the model proposed limits. If the store refuses the snapshot, it is sent once more without `proposed`.
- A failed build or send logs a warning and changes nothing else: the plan, the merge and the previous snapshot stand. A commit that failed is tried again after 10 minutes.
- Left for the final report: `partIds` is not added to the plan's final report here.
