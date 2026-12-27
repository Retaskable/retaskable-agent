# Direct Drive on the computer

Status: v0.1 (2026-12-23). The computer's side of Retaskable.com's [direct-drive.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/direct-drive.md), which decides what Direct Drive is; this spec says how the agent runs it. Change tickets only: tickets that run commands on the computer (section 4 there) aren't covered.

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

What a ticket was asked and what its running turn is about are kept in the project's data folder (`drives/<id>.json`). After a restart the agent has its open tickets again by asking the store which are its own, on the branch as pushed or left in the repo, and a turn that was cut off goes on. One the person stopped stays stopped. One that asked something still asks it, with the answers to pick from, after a restart and after its lane is freed. A turn the usage limit cut goes on once the limit lifts.

## 6. The end

- When the store says the ticket is finished (it merged, or was skipped), the session lets go of its lane. Nothing on the host is touched.
- Handed over (`drive_hand_over`), it pushes its branch first.
- Dropped, the ticket is skipped, and the branch is deleted on the host, which closes its change. Not while the change is being opened.

## 7. Commands

`drive_start { request, engine?, model? }`, `drive_say { itemId, text, now?, pictureIds? }`, `drive_stop { itemId }` and `drive_drop { itemId }`, checked as the `expert_*` ones are: only the ticket's own person, on their own computer. The `expert_*` commands keep working as they were until the website stops sending them.
