# Upstream sync, 2026-12-26

This review covers upstream FilmCraft `f34bf1353..4ef95a732` (14 non-merge commits) and craft-libs
`0c561ca9c9..75c12863cc` (456). Changes are ported by hand, as before, and nothing here has been compiled or tested:
the maintainer keeps builds off for now. The checks to run are listed, for this branch as a whole, in
[upstream-sync-2026-12-25.md](upstream-sync-2026-12-25.md#checks-still-to-run).

**The next upstream review starts at `4ef95a732`; the next craft-libs review starts at `75c12863cc`.**

## Taken

| Id | What | From |
|---|---|---|
| AV615 | Hatching far to the right of the timeline ends, and only what shows is drawn; the Freeform view's grid too | craft-libs `b07ee0aca3` (its rule, applied here) |
| AV616 | A background job's thread has a 16 MiB stack instead of 2 MiB | craft-libs `873134afdc` |
| AV617 | The Lumetri Scopes never show another sequence's or project's picture | #5390 (`2295b6e5d`, its software part) |

AV615 is a hang that AutoCut had. Upstream now bans loops that count with a float. Looking for such loops here found
the hatching of transitions and of the empty end of a nest: it stepped by 4 points from the clip's left edge, in or
out of view. Past 67 million points an `f32` cannot hold that step, so the loop never ended: at the closest zoom
(24,000 points a second) that is any transition more than about 47 minutes away from the part on screen. A Freeform card placed very far away
did the same to that view's grid. The lint itself (`clippy::while_float`) is not turned on: that needs a clippy run.

## Chosen, to be built after the checks (AV618)

**Scopes drawn on the GPU from the Program picture (#5390).** AutoCut counts its scopes on the GPU already (AV399), but
from a second, small render of the frame that it reads back and draws again. Upstream samples the picture Program shows,
so open scopes cost no second render while playing. It is worth having. It needs craft-libs' `craft-scopes` shader or
our own reading a texture, a view of the compositor's texture kept in `GpuState`, and the traces checked by eye against
today's. The maintainer chose it on 26 December: it starts once the checks of this branch have passed, as AV618.

## Not taken

- `614a4c11d`: spacing of two menus in upstream's own interface framework. The rest of #5390's commits are parts of it.
- craft-libs `aeee69a3ce`, `d92c95401e`, `3bedfba1fa`, `f7fa90d982` (which panic the crash window shows): AutoCut takes
  the kept panic only right after it caught one on the interface's thread.
- `14390ec5f3`, `51de2f5b16` (updater), `cms` (colour profiles), `svg`, `xml`, `metadata` templates, `raw`, `doc-binary`,
  font store: AutoCut has no counterpart.
- `c559888ee8`, `6ebec17e57`: tests that hold the port they use again. AutoCut's few such tests have not failed for it.
- `b07ee0aca3`'s other parts: AutoCut's crates deny panics already, and its speech resampler is its own.
- Everything else is in the interface framework, drawing, text, fonts and accounts of the other craft apps.

Ids: AV614 is this record, AV615–AV617 the ports. AV618 is kept for the scopes. AV619 on: [upstream-open-prs-2026-12-26.md](upstream-open-prs-2026-12-26.md).
