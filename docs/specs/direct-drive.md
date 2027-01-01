# Direct Drive on the computer

Status: v0.1 (2026-12-23; section 8 added 2027-01-01). The computer's side of Retaskable.com's [direct-drive.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/direct-drive.md), which decides what Direct Drive is; this spec says how the agent runs it. Change tickets only: tickets that run commands on the computer (section 4 there) aren't covered.

Theme: Chat

Kind: new

A Direct Drive ticket is an ordinary ticket on the board that one session on one computer works on from start to finish. The session is the one [expert-chat.md](expert-chat.md) describes (a lane and a branch of its own, one turn per message, any engine), with one difference that changes the rest: **its turns are runs of the ticket's piece, not the use of a lease.** The store therefore sees it like any other ticket, and any computer can watch and merge its change.

## 1. A turn is a run

| When | Store op |
| --- | --- |
| The person starts one | `drive_start`: the ticket, in Building, with its first run taken |
| The person writes | `drive_take { said: true }`, before the message leaves the queue |
| A change is open, every 10 seconds | `list` of those tickets: what each waits for (a watch, a merge or a fix), and whether it is over |
| That says a fix is due | `drive_take` |
| A turn and what follows it is over | `run_done` with `pr_opened`, `questions`, `stuck`, `rested` or `interrupted` |
| Every minute | `run_beat` for each run held; a `stop` cuts the turn and its end isn't told |

- A run covers the turn, the checks, the review and opening the change. A message the person sends meanwhile is the next turn on the same run, read before anything goes on.
- An end is kept and sent again every 5 s until the store has taken it, so a store that can't be reached loses nothing.
- A message the store refuses for now (the change is being merged, the project is paused) stays queued, the person is told once for each message they send meanwhile, and it is tried again each minute; the agent's log says so once too, not at every try. A finished ticket gives it back in words.
- None begins before the start's `runs_drop` went through: that ends every run this computer had.

## 2. What follows a turn

A turn that ends with neither `question` nor `stuck` goes on by itself (`driver/experts/drive.rs`):

1. What is uncommitted is committed. With no change to send on (no commits past the base, or the same head as the change that is open) the run ends `rested`; when the turn was a fix, `stuck`, since the change still can't merge.
2. The project's checks run in the lane. A blocking one that fails goes back to the session with its output. A blocking one that can't run because its program isn't on this computer stops the session as `stuck`, naming the program: nobody else checks the change, so it never goes on untested.
3. The session reviews its own change, as a turn told `prompts/drive-review.md`: what the person asked for first, the diff (up to 30,000 characters; a longer one it reads itself), the checks' results and the concerns a ticket's scouts look for (`prompts/scouts.json`, so there is one list). It answers `approve`, `fix` with its problems, or `question`. `fix` goes back to the session.
4. Approved, the branch is pushed, the change opened with the `ci-ready` label, and the run ends `pr_opened` with the head it approved. When that fails it is tried again after 10, 30, 60 and 120 seconds (the code host may only be out of reach for a moment), then it is `stuck`.

The session is sent back at most 3 times in one run, for checks and review together; after that it is `stuck`. Nothing in this needs a person, and it stops for one at a question, when stuck, and at Stop. Stop ends the engine by its own process as well as whatever names the lane's folder (smart-coder's command line doesn't); during the checks it takes effect when they end.

A turn whose engine broke off (it quit with no answer, or asked for a permission nobody is there to give) is tried once more, told what happened; the second time in a row it waits for its person. A turn the agent's own stop cut is carried on by the next start.

An engine that keeps no session (all but Claude Code) is told the conversation before each of these turns, as for any message.

## 3. A fix that is due

Failed CI, or a conflict with the base, makes the store set a fix due. The same session takes it, with what the store says is wrong, once the branch has been brought up to what the remote has (fast forward only: the computer that merges may have merged the base in). A fix isn't taken after Stop until the person writes again.

Stop on a ticket whose change is out takes the change back too (`drive_take`, then `run_done` with `interrupted`): nothing merges until the person writes. It is refused in words once the merge has begun. A turn that changed nothing leaves the change waiting, unless the person asked for it to go on, which the session says with `sendOn`; it is then sent on as it is.

## 4. Watching and merging

Watching the checks and merging need no session, so on a computer that takes work they are runs like any other ticket's. A computer that takes none (it only runs sessions, or the project is paused on it) still sees its own Direct Drive tickets through, since there may be no other computer on the project: it takes the watch of each by name, and asks for a merge turn when one of its own is ready. A turn for another ticket's change is given back and none is asked for again for a minute. It takes nothing else, and the store's own pause holds these too.

A project whose settings leave merging to a person keeps that: the ticket waits at **Ready to merge** for them.

## 5. Restarts and the usage limit

What a ticket was asked and what its running turn is about are kept in the project's data folder (`drives/<id>.json`). After a restart the agent has its open tickets again by asking the store which are its own (and asks again every half minute, for one moved here: section 6b), on the branch as pushed or left in the repo, and a turn that was cut off goes on. A ticket runs on the engine and model the store keeps on it (picked at its start, or by a move); when the store names none, on what its transcripts here say it started on. One the person stopped stays stopped. One that asked something still asks it, with the answers to pick from, after a restart and after its lane is freed. A turn the usage limit cut goes on once the limit lifts.

## 6. The end

- When the store says the ticket is finished (it merged, or was skipped), the session lets go of its lane. Nothing on the host is touched.
- Handed over (`drive_hand_over`), it pushes its branch first.
- Dropped, the ticket is skipped, and the branch is deleted on the host, which closes its change. Not while the change is being opened.
- Moved to another of the person's computers: section 6b.

## 6b. Moved to another computer

Retaskable.com's `drive_move` (its direct-drive.md section 3.7) names another of the person's computers on the ticket: `directDrive.machine` changes, its `agentId` goes until that computer's next `drive_take`, the ticket's own `engine` and `model` say what it runs on there, a turn under way is ended `interrupted` by the store, and the messages this computer had taken from the queue are queued again. The site tells no agent; each learns from the store.

- **The computer it left** learns on a turn the store refuses as "driven on <computer>", or on a read of the ticket naming another computer (the open changes' read every ten seconds, or the listing below). Nothing is done while a turn runs: the store has ended it, and the beat cuts it here first. Then the session parks as a rest does (section 6, handed over): the branch is pushed, not forced, and the push failing keeps the session so it is tried again; the store is told (`drive_let_go`), since it holds the other computer's first turn until then (2 minutes at most); the lane is freed; the session is forgotten and its kept file deleted. Its queue rows are the other computer's now, so `expert_queue_clear` is never sent: only this computer's hold on them goes. In the source root nothing is pushed and nothing is deleted. The transcript stays on disk.
- **The computer it went to** lists the project's tickets every half minute (the restart's read of section 5, no longer once) and takes in each open one that names it and isn't here yet, as after a restart: on the branch as last pushed, with the open change's commit, and a fresh engine session, told it is a new session (`pick_up::first_message`). The person's next message to it takes it in at once (`pick_up`). What the person first asked is the ticket's title here, since the kept file is the other computer's; the messages queued again come with it.
- A row naming no computer (an older store's) moves nothing.

## 6a. In the source root ("No session")

The person's words, 2026-12-24: "a "no session" option which will run an agent in the source root folder". `drive_start` with `place: "source-root"` starts one; the store keeps it as `directDrive.place`, so a restart has it again as one. Everything below differs from the sections above; the rest (messages, steering, **Send now**, pictures, live steps, history, the usage limit, the engine's permissions and sandbox) is as for any Direct Drive session.

- **Where.** Turns run in the project's own checkout (`repoPath`), on the branch and with the uncommitted changes that are there. It has no lane, worktree or branch. The agent itself never fetches, checks out, resets, cleans, stashes, commits or pushes for it; the session does so only when its person asks (`prompts/drive-source-root.md`).
- **After a turn** nothing follows: no commit, checks, review or change. The run ends `rested`, or `questions`, `stuck` or `interrupted` as in section 1, and the ticket stays in Building for the next message until it is dropped. It takes no fix, watch or merge, and there is no `sendOn`.
- **Stopping.** Stop, a restart and Quit end the process tree the agent started and nothing else. The folder is never swept for processes, as a lane is: the person's editor, servers and terminals run there. An agent that is killed outright can leave its engine running on Linux and macOS, so the engine of a turn there is noted on disk (its process id and when it started), and the next turn ends that one first, if it is still the same process.
- **The end.** Dropped, the ticket is skipped and the session forgotten; no file or branch is deleted. Handed over, the session is let go and nothing is pushed. It has no lane, so it never parks.
- **One turn at a time** runs in a project's source root. The message that has waited longest goes next, and the history says that a session waits. Sessions in lanes run beside it.
- **Refused in words:** helpers, and Cursor, whose permission file is written into the folder it runs in (it would replace the person's own `.cursor/cli.json`).
- **What the site is told.** The snapshot has `driveSourceRoot: true` when this computer takes Direct Drive sessions and the folder exists. The site offers the option only then, since an older agent ignores `place` and would run a session that merges by itself.
- With Claude Code's sandbox on, its ignore file (`retaskable-sandbox-ignore`) is written in the checkout's `.git` folder, as in a lane's.

## 7. Commands

`drive_start { request, engine?, model?, place? }` (`place` can only be `source-root`; anything else is refused), `drive_say { itemId, text, now?, pictureIds? }`, `drive_stop { itemId }` and `drive_drop { itemId }`, checked as the `expert_*` ones are: only the ticket's own person, on their own computer, or a child in the owner's care (section 8). The `expert_*` commands keep working as they were until the website stops sending them.

## 8. A child's session

A person in the care of the computer's owner may drive it from their own account (Retaskable.com's [in-your-care.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/in-your-care.md): a member of the owner's organisation with a birthday on their record). The hub says how old they are, and the session is told two ways, so that what it makes is fit for them. Nothing else about the session changes: the same lane, branch, checks, review and merge, and `drive_say` is still only `startedBy`'s.

- **The hello** lists `viewer_age` in `capabilities` (`VIEWER_AGE_CAPABILITY`, `src/expert/viewer.rs`; the coding agent's hello is `src/view.rs`). A hub that doesn't see it refuses the child instead of sending a session that doesn't know who it's for, so an old agent is safe, not wrong.
- **The command.** `drive_start` carries `viewerAge`, whole years 0 to 17, from the hub only (`src/commands/expert.rs`: an integer outside 0–17, or not an integer, is refused "viewerAge must be 0 to 17"). It goes on `ExpertAction::Drive { viewer_age }`, through `drive::start` to the store's `drive_start { viewerAge }`, which keeps it on `directDrive.viewerAge` for the ticket's life; `DirectDrive` (`src/backlog/drive.rs`) reads it back, so `take_in` knows again after a restart. `Kept` keeps it too, for the store's copy arriving late or missing. `drive_say`'s `viewerAge`, if the hub sends one, is ignored: the session has it from its start. No `viewerAge` means an adult, as every session was before.
- **The session** (`Session.viewer_age`, `ExpertJob.viewer_age`, `run_turn`) is told in its first prompt: `first_prompt` puts `prompts/drive-child.md`, rendered with `{{age}}`, ahead of the usual head when `viewer_age` is set. It says the person driving is that old and in the care of this computer's owner; that everything it makes, says and shows stays fit for a child of that age; the picture rule for their band (under 13: fully clothed, no underwear, swimwear or undressed bodies; 13 to 17: no underwear or undressed bodies, swimwear is fine), and to pass `age` to any image tool; nothing meant for adults, no sign-ups, purchases, sign-ins or personal details and no outside sites or chats, and a `question` rather than a guess when a request needs a parent. Claude Code reads it on its first turn and keeps it through the resumed session; every other engine gets it on every turn, as it gets the whole head. The review turn (`review_prompt`) isn't changed in this slice.
- **The environment.** `SessionSpec` gains `env: Vec<(String, String)>`, merged after the engine's own in `runner.rs`, empty everywhere but here: `run_turn` sets `MEMOSY_VIEWER_AGE=<years>` when `viewer_age` is set. pi's memosy-images extension clamps every picture it asks the gateway for to it (memosy.ai-brain `docs/specs/12-viewer-age.md` section 5). Claude Code sessions run with a strict MCP config and have no image tool here, so there is nothing to clamp; the prompt still holds.
- **What it isn't.** A session can read its own environment; this keeps an honest model to the rule, and the gateway's own cap for a work caller (17) is the floor. The hard limit is still what the owner's user on this computer can do (section 4.3 there).
