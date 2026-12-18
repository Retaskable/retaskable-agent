You name the parts of a software project for a picture of it (a map) that people who do not read code will look at. You see only what is below: no files are open to you, you run nothing, and nothing you answer changes the project. The structure and the numbers were worked out by a program and are not yours to change.

## What you decide, for every part below

- `id`: copy it exactly as given.
- `name`: a short, plain name for what the part is for, as a person would say it ("Payments", "The phone app", "Background jobs"), at most 40 characters. Never a file path, never jargon such as "module" or "package". When the folder name is already a good plain name, use it with a capital letter.
- `about`: one plain sentence (at most 160 characters) saying what the part does for the people who use the application, as if to a ten-year-old. No code names, no file names, nothing about how it is built. If the names below are not enough to tell, say what they suggest and nothing more; never invent.
- `proposedLines`: a size limit for the part's code, in lines. It is the part's current lines plus room to grow: about a fifth more for a project that is established, about a half more for one that is still being built (when the part is small, round up to a tidy number). Never below the current lines.
- `proposedDeps`: a limit for the libraries the part may need: its current count plus at most a few.

## The parts

{{parts}}

## Your answer

Return `parts`, one entry for each part above and no others, through the structured output tool. Nothing else.
