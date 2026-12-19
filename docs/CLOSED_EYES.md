# Closed eyes

Shadowroom can find photos where someone's eyes are closed and, on request,
reject them. Detection runs entirely on this computer: no network, no account,
no upload. Nothing is ever deleted, and every automatic reject is one Undo step.

## Using it

- In the right panel, open **Culling → Eyes** and turn on **Closed-eye badges**.
  Press **I** if the panel is hidden. Shadowroom checks local photos in the current
  view and marks a photo if at least one face appears to have closed eyes.
  The symbol appears on Catalog, Survey and filmstrip thumbnails, with a
  text label on the large photo in Review and Compare.
- The count beside the checkbox follows the current folder and filters.
  Hover over it for the number checked. Hiding the badges keeps the results.
  The checkbox works with one or several photos selected.
- Select one photo to see the confidence for each face, such as
  `Face 1 · Closed · 87%`. Hover over a numbered row to outline that face
  on the photo. Move off the row to clear it. In Compare the outline follows
  the focused photo. Use **L**, **M** or **H** to change sensitivity.
  **Check eyes** checks the view. Use **Cancel** to stop a running check.
- Press **Ctrl+K** (**Cmd+K** on a Mac) for **Toggle Closed-Eye Badges**,
  **Check Eyes in View** and the auto-reject action for your current scope.
- **Preferences → Culling**:
  - *Closed eyes*: sensitivity. Low counts only clearly shut eyes; High also
    counts heavy squints and half blinks.
  - *Auto-reject*: **Better frame** (default) rejects a closed-eye frame only
    when its burst holds another frame that is not rejected, shows at least as
    many judged faces, and has fewer closed eyes. **Always** rejects every
    undecided closed-eye frame in the selection or view.
  - *Eye detection*: **On request** (default) or **Automatic**, which checks new
    photos in the background without being asked.

## Reject blinks in just one batch

1. Select photos in Catalog or the Review filmstrip. **Shift+click** selects
   a range. **Ctrl+click** (**Cmd+click** on a Mac) toggles individual photos.
   **Enter** on a Catalog batch opens it in Review. Selecting a smaller range
   in the filmstrip narrows the action to that range.
2. Check the count on **Culling → Eyes → Auto-reject closed eyes** before
   clicking. With a batch selected you can also use **Ctrl+K → Auto-Reject
   Closed Eyes in Selection**. With no selected count the action covers the
   whole filtered view.
3. Keep browsing or use **Cancel** to stop a running check. Shadowroom keeps
   the original batch and sensitivity while it checks for missing results.
   **Ctrl+Z** undoes the resulting flags in one step.

Only undecided local photos with a judged blink can be rejected. Picks,
existing rejects and trashed photos stay as they are. **Better frame** looks
for an alternative inside the same batch. With [Grouping](GROUPING.md) off
there are no bursts to compare. Choose **Preferences → Culling → Auto-reject
→ Always** to include isolated blinks, then run the action again.

## How it works

`src/eyes.rs` runs two bundled, unmodified networks through a small built-in
CPU interpreter (`src/eyes/net.rs`, `src/eyes/formats.rs`); no ONNX Runtime or
other native library is involved:

1. The photo's display preview is decoded exactly as the loupe does it (paired
   JPEG or the RAW's embedded JPEG first, up to 2560 px on the long edge).
2. [YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet)
   (MIT, 230 KB) finds faces and their eye positions at 640 px and again at
   320 px for close-ups.
3. Each face is cropped square at 1.5× its box, rotated so the eyes are level,
   and passed to MediaPipe's Face Mesh V2 (Apache-2.0, 2.4 MB), which places
   478 landmarks including both eyelids.
4. Eye openness is the eye aspect ratio: the mean of three upper-to-lower
   eyelid distances divided by the eye's corner-to-corner width. It does not
   depend on face size or head roll. A ratio of 0.25 or more maps to 0%
   closed, 0.10 or less to 100%. Low, Medium and High count a face as closed
   at 90%, 75% and 50% confidence.
5. Faces are **not judged** when they are too small (eyes under 20 px apart in
   the preview), turned more than about halfway to profile, or not confirmed
   by the face mesh. Photos without judged faces are never "closed".

The models are embedded in the binary and checked against BLAKE3 digests when
first used; see `assets/models/README.md` for sources, licenses and SHA-256.

## Background work and cache

Checks run on up to four low-priority worker threads (half the cores). When
you scroll, the workers check visible photos in the scan first, then continue
through the remaining files. Results are cached in `eyes.sqlite3` in Shadowroom's cache
directory, keyed by the BLAKE3 hash of the analyzed file, so a copied, renamed
or re-imported file reuses its result. A second table remembers the hash for a
path with its size, modification time and inode, so unchanged files are not
even read again. The cache holds no decisions and is safe to delete; the next
check simply recomputes it. Changing the analysis bumps
`eyes::ANALYSIS_VERSION`, which ignores older entries.

## Limits

This is a heuristic aid, not a judgment of the photo. Eye aspect ratio
measures how open an eye is, not why: strong smiles, squinting into the sun,
downward gazes and naturally narrow eyes can read as closed, and sunglasses,
glasses glare and very soft focus can go either way. On a set of 124 public
photos, clearly shut eyes scored 86–100%, but some smiling, narrow-eyed faces
did too. That is why Better frame is the default: it compares frames of the
same burst, so a person whose eyes always measure narrow counts the same in
every frame and never causes a reject on their own. Use Always only after
reviewing the marked photos. Faces that are very small in the frame are
ignored rather than guessed. Remote photos are not checked.

## Tests and evaluation

`cargo test --lib eyes::` covers the planner and verdicts with mocked detector
output, interpreter parity with ONNX Runtime and LiteRT on a fixed input, model
verification, the content cache across a file copy, and the background job.
`eyes::tests::evaluate_folder` (ignored) prints per-face measurements for a
folder of photos:

```sh
SHADOWROOM_EYES_EVAL=/path/to/jpegs cargo test --release --lib \
  eyes::tests::evaluate_folder -- --ignored --nocapture
```
