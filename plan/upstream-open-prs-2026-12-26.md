# Fixes from upstream's open pull requests, 2026-12-26

Upstream FilmCraft had 1,278 open pull requests on 26 December. About 45 that looked most relevant to AutoCut were read,
and the maintainer chose the 18 below: each repairs a fault that AutoCut's own code had too. Two of them come from two
pull requests each. They are written by hand into this fork's code, with tests. Upstream has not reviewed or merged them,
so a later sync can bring a different version of the same fix: look here first.

## Taken

| Id | What | From |
|---|---|---|
| AV619 | Cleaning the media cache deletes only FilmCraft's own cache files; a cache folder of one's own gets a subfolder | #7065, #2772 |
| AV621 | Make Offline deletes no picture of an image sequence | #7179 |
| AV622 | A project too large to be opened again is not saved over the old file | #6783 |
| AV623 | Every first save over an older project keeps the original | #6951 |
| AV624 | A removed clip takes its transcript, script and layers along; a duplicate keeps them | #7003, #6977 |
| AV625 | A project with a very long picture opens again | #7130 |
| AV626 | Broken numbers in an imported timeline no longer spoil the project | #7120 |
| AV627 | A damaged frame can't crash a reduced-size picture | #6763 |
| AV628 | An export with offline media no longer waits for itself | #7166, its lock part |
| AV629 | A reversed nested sequence shows its own frames | #7074 |
| AV630 | Pictures that start a few milliseconds from the sound show on their own frames | #6941 |
| AV631 | An H.264 export of one frame plays that frame | #7062 |
| AV632 | An export at another frame rate doesn't start with the shot before its In | #7032 |
| AV633 | B-frames of an MP4 without display times play in order | #7069 |
| AV634 | Merging one caption with itself changes nothing | #6761 |
| AV636 | An open file keeps at most 16 MB of decoded sound, not 256 | #6722 |
| AV637 | Clips fully hidden under another clip are no longer decoded | #7149 |
| AV638 | Effects that move by themselves run on over a cut | #7018 |

Three of them change what an existing project shows or exports, a little:

- **AV630:** in a file whose sound starts slightly earlier than its picture, pictures can move by up to one frame.
- **AV632:** an export at another frame rate starts with the first frame inside the range.
- **AV638:** Strobe, Wave Warp, Wiggle, Camera Shake, Light Leaks, Lightning and VR Digital Glitch count from the start of
  the source, not of the clip. On a trimmed clip they show another moment of the same movement than before.

AV637 also covers decoding ahead for exports (`prefetch::warm_frame`), which upstream's version doesn't have. A 360° clip
seen through its virtual camera doesn't count as hiding what is under it.

## Read, not needed here

#5844, #6943, #7103 (AV615 already), #6894 and #6768 (`long_job` already fails a waited job that failed), and the part of
#7166 that copies a file per job.

## Could be offered later

- **Saving and files:** #7025, #7132, #7174, #7118, #7112, #7089, #7011, #7013
- **Exports:** #7082, #7081, #7156 (needs #7164), #6072, #7158
- **Sound:** #7031, #7005, #7007, #6932, #6629, #6631, #7157
- **Speed:** #7086, #7147, #6949, #6950
- **Other:** #7126 (new fonts without a restart), #7198 (audio plug-ins, large)
- **Hardening against hostile files:** #6916, #6917, #6924 to #6926, #7043 to #7050

## The same kind of fault in our own code

**AV640:** when the GPU fails at measuring depth, the depth effects fall back to the CPU, and that held a lock while its
work was shared out over the threads that render frames. One of them could take up another frame that needs depth and
wait for itself, as in AV628. The lock is now let go first. It has no test: the network has to be downloaded for one.

## Checks on GitHub

The maintainer's computer is needed for other work, so the full check runs on GitHub (AV620, AV639): the workflow
`autocut-gate.yml` starts on every push of `freeze-fix` or `gate/**` to the fork. What it found is AV635 and later.
GitHub's machines have no usable GPU or hardware video, so Metal, VideoToolbox and the app itself still have to be checked
on a Mac before `main` moves: see "Checks still to run" in
[upstream-sync-2026-12-25.md](upstream-sync-2026-12-25.md#checks-still-to-run).

Ids: AV619–AV648, with AV620, AV635, AV639 and AV641–AV648 for the check itself and what it found. AV618 is the
scopes. Free: AV567, AV649 on.

The first run that reached the tests (commit c3ec17b51): everything compiled on Linux and macOS, 9,244 tests passed and
14 failed. What they showed:

| Task | What it was |
| --- | --- |
| AV641 | Rust 1.101 builds tests into another folder, so tests used the user's own data and lock folders |
| AV642 | A scale or opacity that is not a finite number (AV626) came in as 0, not as the setting's default |
| AV643 | Four upstream tests that did not fit AutoCut, and a lint |
| AV644 | The transcript's last buttons (AV598) were out of reach in a narrow panel |
| AV645 | Two interface tests: a held key that was not held, and too little time on a slow machine |
| AV646 | A photo that fills the frame did not hide the clips under it (AV637) on the CPU renderer |
| AV647 | Depth effects ran on a GPU that the CPU acts out, slower than on the CPU itself |
| AV648 | The screen capture test expected the macOS answer everywhere |

With those fixed, every job passed (commit 8edf56492): 9,258 tests passed, none failed, 94 are ignored.
