# Trash, deletion, and exact duplicates

**Delete** defaults to the operating system's Trash. Change **Preferences →
Culling → Trash destination** to **In-app** for the original restorable catalog
behavior. Applying this preference does not move existing files or convert
previous in-app Trash decisions. Ratings, flags, labels and in-app Trash
decisions still use the [normal sidecar rules](LIBRARY.md#decisions-in-xmp-sidecars).
See [the illustrated walkthrough](guide/duplicates.md) to compare two imports.

| Action | Effect | Recovery |
| --- | --- | --- |
| Delete with OS Trash | Move confirmed local photo files out of their source folders to system Trash | Restore with the OS file manager |
| Delete with In-app | Hide photo groups in the catalog; originals, companions, and sidecars stay in place | Restore from Shadowroom's Trash or decision Undo |
| Shift+Delete | Permanently remove the confirmed local files, bypassing either Trash mode | No Shadowroom Undo or Trash recovery |

## Clean up one shoot

1. Right-click the shoot in **Folders** and choose **Scan for Duplicates**.
   The scan includes its subfolders. To compare two imports, scan their
   common parent. To check everything, clear the folder selection and scan
   from **Duplicates**.
2. Review the matches. Two identical photos make one set with one extra
   copy. To keep a particular photo, mark it as a Pick and leave the other
   copies unflagged. Switching folders takes the old results out of view.
3. Choose **Trash Duplicate Copies** (**Trash Copies** in a narrow window).
   Review the count, locations and Trash destination, then confirm once.
   This applies to the entire scan, regardless of selection. To remove
   only particular copies, select those photos and use **Delete** instead.

Shadowroom keeps a Pick ahead of an unflagged photo, and an unflagged
photo ahead of a Reject. Ties favor more stars, then a color label, then the
first path in sorted order. The cleanup preserves extra copies with separate
edits it cannot safely account for. It checks the keepers as well as the
copies before taking action. If the files changed since the scan, scan again.

The bulk action uses the configured Trash destination. With **In-app**, one
Undo restores the batch. With **OS Trash**, restore from the file manager.
The bulk action never permanently deletes files.

## Confirmation and file scope

Delete/Backspace, Shift+Delete, and the image context menu first open a
confirmation; they do not immediately change files. The confirmation captures the
selection and displays the photo count, physical-file count, source locations,
and destination/recovery route. **Cancel is selected by default. Enter cancels;
Tab then Enter confirms. Escape also cancels.**

Physical operations include the original, a paired JPEG/HEIF companion, and
recognized adjacent sidecars. Sidecar matching is case-insensitive and accepts
the media stem or full filename followed by `.xmp`, `.aae`, `.thm`, `.wav`,
`.mp3`, `.log`, or `.lrv`. For example, `IMG_1234.CR2`, `IMG_1234.JPG`,
`IMG_1234.xmp`, and `IMG_1234.CR2.xmp` are included in one plan. Shared paths are
counted once. Unrelated neighboring files and directories are excluded. In-app
Trash only counts the catalog's media members because it does not discover or
move sidecars.

A stem-based sidecar shared with same-stem media outside the explicit selection
is retained. For example, deleting only `IMG_1234.CR2` leaves `IMG_1234.xmp` when
an unselected `IMG_1234.JPG` still uses that stem; `IMG_1234.CR2.xmp` remains
specific to the selected RAW. The confirmation lists retained shared sidecars
separately from files that will move or be deleted.

The plan captures file and parent-folder identities, checks the entire plan
before changing files, then checks each member again before its operation. A
changed or missing file cancels the operation instead of silently deleting a
replacement. Symbolic-link photo/sidecar entries are refused. Source-folder
aliases are resolved before confirmation.

OS Trash availability depends on the platform and drive. **A failed Trash
move never falls back to permanent deletion.** Shadowroom moves one file at a
time, starting with sidecars and companions before originals. It stops at the
first failure. Earlier moves can already have succeeded. Check the counts and
error on screen, or see `workspace_state.deletion.report` for the completed,
failed and unattempted files. Use your file manager to restore files already
in OS Trash. Permanent deletion bypasses Trash and cannot be undone.

On Linux, Shadowroom writes FreeDesktop Trash records directly on the
appropriate volume. It resolves trusted home and data directory aliases,
requires private Trash directories and refuses symlinks inside Trash. The
filesystem must support atomic moves that leave existing files untouched.

For a large batch, Shadowroom can prepare up to 16 restore records at once.
Each record contains the original path and deletion time. Before moving a file,
Shadowroom waits for that record and its directory to sync, checks the file
and any duplicate keeper again, and verifies that the restore record still
matches. If the batch stops, it removes its unused reservations. A sudden
power loss can leave a restore record with no corresponding file in Trash.
Check the original folder as well as Trash before retrying.

With OS Trash selected, Shadowroom's own Trash view holds only photos trashed
in-app earlier; when it is empty it says that deleted photos went to the system
Trash and offers **Open System Trash** (also in the command palette), which shows
the system Trash in the file manager.

After restoring files from OS Trash, refresh or reopen their folder to index
them again. Restoring the files does not restore catalog decisions removed with
their original photo record. Export decisions explicitly before deletion if you
need a portable copy of that work; in-app Trash retains those decisions in place.

The catalog reconciles only files actually removed. A catalog reconciliation
failure remains visible and calls for a folder refresh; it does not undo completed
filesystem work. Physical deletion clears decision Undo history after files
change, preventing an old snapshot from appearing to restore absent files. The
app waits for an executing operation before quitting.

Physical deletion is local-only. Remote photos cannot be deleted through these
actions. Indexing, copy imports, exports, recovery, unsaved decisions, or an
active duplicate scan can require finishing first. MCP's `trash` tool remains
explicitly **app-only**, regardless of the UI destination preference; there is
no MCP command to confirm or execute physical deletion. Finish confirmations in
the app.

## Durable in-app Trash decisions

`Photo`, `PhotoDecision`, and workspace history `Decision` carry `trashed: bool`. Old serialized decisions default it to false. Opening an older catalog adds an independent SQLite `trashed` column with a false default; metadata blobs and IDs are retained. Metadata reindexing and standalone-JPEG to RAW+companion promotion do not overwrite the Trash column.

In-app Trash changes use the existing full-decision batch, revision acknowledgement, retry, undo/redo, and recovery journal path. Accepted changes can be pending until their SQLite transaction commits; an acceptance response does not claim durability. Restoring keeps the previous rating, pick/reject flag, and color label. The Trash filter includes only in-app trashed photographs; it is not a browser for the OS Trash. All, Picks, Unreviewed, and Rejected exclude in-app trashed photographs. Grouping input and new picks/XMP export plans exclude them. Already accepted exports use their captured input snapshot.

The complete `library_list` scope `all` is an inspection API and includes all catalog rows, including Trash. Its default visible scope follows the current filter. `photo_get` can inspect a trashed ID directly.

## Explicit exact scan

Scanning starts only after a user or agent requests it. It does not run automatically during drive discovery, import, or ordinary culling, and it never automatically trashes anything. Omitting the ID selection scans nontrashed catalog assets; explicit IDs constrain the snapshot. Only one scan can be active; another request must wait or cancel the first.

The worker:

1. Reads current filesystem metadata and partitions assets by source byte lengths. Unique lengths require no source-content reads.
2. Samples at most three 16 KiB regions per file, from its beginning, middle, and end. Samples only eliminate candidates; a sample match is not a duplicate result.
3. Streams candidate files through BLAKE3 with one reusable 1 MiB buffer. Matching full digests identify byte-exact media matches. A RAW+JPEG/HEIF asset must match both its primary and companion bytes; it is not compared as a standalone companion image.
4. Rechecks source fingerprints after reading and before returning groups. A final independent catalog query also verifies current ID, primary path, companion path, and Trash state. An ID promoted to a different logical asset during scanning is omitted rather than mislabeled by a stale snapshot.

Different RAW/JPEG/HEIF representations of one exposure are not exact duplicates merely because they are paired or visually alike. Ratings, flags, labels, XMP, and AAE sidecars are not media-byte identity inputs. Review the matches before choosing a Trash action. The desktop uses the configured destination and confirms it; the MCP `trash` tool always leaves originals and sidecars in place.

The desktop shows every verified set. Results are ordered by smallest ID,
with IDs sorted inside each group. Automation reports the complete counts in
`total_groups`, `total_photos` and `extra_copies`. Its `groups` list includes
up to 1,000 groups and 10,000 total IDs. When a whole group no longer fits,
the list omits it and `truncated` becomes true. The desktop and the bulk
action still include those groups.

Errors retain up to 64 messages with an `errors_omitted` counter. A completed
scan can have unreadable or changed assets. A new scan clears prior results
immediately, even if cancelled later. Shadowroom captures the primary and
companion paths, indexed mtime and size at admission. A changed result
becomes `stale` and clears the collection. Pairing a previously standalone
JPEG with a RAW therefore clears its old duplicate set.

## Cache, progress, and shutdown

Full and sample digests live in the app's local SQLite `exact_hashes` table, never next to originals. Cache keys use the source path and current fingerprint: byte length and nanosecond modification time, plus device/inode/change-time on Unix. File creation time supplements the fingerprint on other platforms. A warm scan still checks filesystem metadata but can read zero source-content bytes. `cache_hits` counts reused full-file hashes, so a paired asset can contribute two hits.

The scan opens a separate local SQLite connection. No catalog mutex or SQLite transaction spans source reads. Cache writes use brief batches of up to 32 records; lock contention can fail the rebuildable scan instead of holding a long transaction ahead of decisions. One cooperative background reader yields between files and sleeps briefly between streamed chunks; this is not an OS scheduling-priority guarantee.

Progress has `id`, `phase` (`running`, `completed`, `cancelled`, `failed`), `stage` (`sizing`, `sampling`, `verifying`), `total`, `candidates`, `processed`, `bytes_read`, `cache_hits`, `groups`, `errors`, `errors_omitted`, and `truncated`. The desktop additionally exposes `queued` before worker progress and `stale` after invalidating completed results. `total` is the selected nontrashed snapshot count; `candidates` counts assets with colliding size signatures; `processed` counts those candidates resolved or rejected by the later stages. Stream progress updates approximately every 100 ms and replaces a single pending snapshot rather than building an unbounded queue.

Cancellation is checked between source files, sample regions, and streaming chunks. A blocked operating-system filesystem operation must return before that check can run. Shutdown cancels and joins the worker on the catalog actor, then performs the final flush/acknowledgement, so the normal shutdown barrier does not leave cache writes running after it completes.

## Verification

Core tests cover schema migration, Trash/undo/restore, paired-file identity, cache invalidation, bounded errors, writer contention, and shutdown cancellation.

Run the real desktop acceptance harness separately from Cargo builds:

```sh
env -u WAYLAND_DISPLAY uv run --no-project python scripts/native-features.py
env -u WAYLAND_DISPLAY uv run --no-project python scripts/native-duplicate-cleanup.py
env -u WAYLAND_DISPLAY uv run --no-project python scripts/native-duplicate-cleanup.py --large
```

The harness owns private XDG directories, checks its own endpoint PID, launches/restarts only its own app, and records binary provenance plus JSON-RPC transcripts. It checks full Trash decision durability and undo/redo, live-filter/export exclusions, invalid requests, exact groups and sample-collision rejection, persisted warm scans, explicit subsets, duplicate collection navigation, streamed-scan cancellation/quit, and original SHA256/mtime preservation. Cancellation sources are valid BMPs with sparse zero trailers, not a camera-drive performance workload. Verification hashes add separate read traffic and are not counted as worker `bytes_read`.

Optional real HEIF coverage:

```sh
env -u WAYLAND_DISPLAY uv run --no-project python scripts/native-features.py \
  --heif-fixture /path/to/real.heic --heif-dimensions 1280x854
```

The fixture is copied into the private dataset. This checks standalone metadata, extension-neutral RAW+HEIF pairing, and byte-preserving companion export. The RAW partner is a synthetic pairing fixture, not a claim of RAW decoding quality. Successful preview decoding depends on an available HEIF codec; a missing codec must remain visible rather than being reported as a decoded preview.

