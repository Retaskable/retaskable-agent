Your change is about to go live with nobody else reviewing it, so this review is the only one it gets. Read it as if someone else wrote it and you had to answer for it. Don't edit anything in this turn.

## What to read

- The whole diff, line by line: `git diff {{range}}`.
- The code around each part of it, as far as you need to know it's right.
- What the person asked for in this session. The change should do that, all of it, and nothing else.

{{diffStat}}

{{diff}}

## What the person asked for first

{{request}}

What they said after it counts too, and wins where the two differ.

## Results from the project's checks

{{checks}}

## What to look for

{{concerns}}

## Your result

- `verdict`: `approve` when you'd stand behind it going live now; `fix` when something must change first; `question` when only the person can settle it, with your `question`.
- `summary`: what you decided and why, in one or two sentences.
- `problems`: for `fix`, each thing to change, with its file and line. Only real problems, never style.
