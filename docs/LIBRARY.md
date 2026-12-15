# The library is your folders

Shadowroom shows what is on disk. The library folder (Preferences → Import,
default `~/Pictures/Shadowroom`) and any folder opened in place are the source
of truth. The SQLite catalog in the application-data folder
(`~/.local/share/shadowroom/catalog.sqlite3` on Linux) is a cache and index of
those folders: thumbnails, metadata, grouping hashes and import history. It
can be deleted; the next launch rebuilds it from disk, including culling
decisions, which live in XMP sidecars next to the photos.

## What Shadowroom shows

- **Folders and counts** come from the photos that exist under the library
  folder and folders opened in place, searched recursively. A folder that you
  create, fill, rename or delete in a file manager appears, changes or
  disappears in the sidebar; All photos, Unreviewed and burst counts follow.
- **No ghost photos.** A record whose file is gone is removed. The only
  exception is a folder that cannot be checked right now (next section): its
  photos are hidden, not shown as "Original unavailable".

## When Shadowroom looks

The library is reconciled in the background, without status messages:

1. **On launch**, every library root is rescanned.
2. **When the window regains focus**, at most once every three seconds, in case
   files changed in another application meanwhile.
3. **When the watcher reports a change** (inotify on Linux, FSEvents on macOS,
   via the `notify` crate). Changes settle for 0.8 s first, so copying or
   deleting a large folder triggers one rescan. Changes to `.xmp` files and
   hidden files are ignored by the watcher (Shadowroom writes those itself);
   focus reconciliation picks up sidecars edited elsewhere. A tree too large for
   the system's watch limit is still reconciled on launch and focus.
4. **When a drive is connected or removed**, and when the library folder
   preference changes.

A rescan is incremental: unchanged files (same size, modification time and
pairing) are not reread. Background reconciliation waits while an import is
running (imports index their own output) and steps aside for Delete and folder
Rename, rescanning afterwards. User-requested indexing always comes first.

## Deleted, unavailable, renamed

A library root (the library folder, or a folder opened in place; folders
nested inside another root are covered by it) is in one of three states:

| State | Meaning | Effect |
| --- | --- | --- |
| Present | Exists and is not empty | Scanned. Records of files that are gone are removed; new files are added. |
| Gone | Missing, and its parent is an ordinary readable folder | Records under it are removed. |
| Unavailable | Missing under a mount folder (`/media`, `/run/media/<user>`, `/mnt`, `/Volumes`), unreadable, or completely empty | Photos are hidden but their records and decisions are kept. They reappear when the drive returns. |

Within a scanned root, a record is removed only when the filesystem answers
"not found" for its file *and* the scan successfully listed a folder above it.
Permission and I/O errors, hidden and system folders the scanner skips, and
cancelled scans never remove records. A completely empty folder that used to
hold photos is treated as an unmounted mount point, not as a deletion.

**Renames and moves.** When a folder is renamed outside Shadowroom, each photo
keeps its catalog record (ID, decisions and undo history) at the new path; see
`folders::renamed_record`. When a single file is renamed or moved within a
root, its decisions move to the file at the new path when exactly one new file
has the same size and modification time, and that file has no decisions of its
own. Sidecars that travel with their photos carry decisions across every other
move.

Shadowroom never deletes, moves or rewrites a photo while reconciling. Only
catalog rows change, and the catalog's own sidecar bookkeeping.

## Decisions in XMP sidecars

Ratings, pick/reject, color labels and in-app Trash are written to an XMP
sidecar next to each photo whenever they change:

- **Name:** `IMG_0001.ARW` → `IMG_0001.xmp` in the same folder (the Lightroom,
  Capture One and Photo Mechanic convention). A RAW+JPEG pair shares one
  sidecar. If two independent photos in a folder share a name stem
  (`IMG_1.TIF` and `IMG_1.ARW`), neither gets a sidecar; their decisions stay in
  the catalog.
- **Fields:** `xmp:Rating` (-1 for rejects, as in Adobe applications),
  `xmp:Label`, `xmp:CreatorTool="Shadowroom"`, and in the
  `https://shadowroom.app/ns/1.0/` namespace `shadowroom:Flag`,
  `shadowroom:PriorRating` (the stars a reject keeps) and `shadowroom:Trashed`.
  This is the same vocabulary as [XMP export](EXPORT.md).
- **Ownership:** Shadowroom rewrites only sidecars it created (`CreatorTool`
  plus its namespace). A sidecar written by Lightroom, darktable, a camera or
  any other application is never modified; its `xmp:Rating` and `xmp:Label`
  are still read. Writes go to a hidden temporary file in the same folder, then
  replace the sidecar atomically.
- **Where:** sidecars are written for local photos, but not on removable drives
  (camera cards and other drives reported as removable). Those are read only.
  Remote photos keep decisions in the local catalog as before.
- **Unchanged photos** never get a sidecar. Shadowroom never deletes a sidecar;
  clearing every decision rewrites its own sidecar with empty values.

**Sync rule.** The `xmp_state` table remembers, per photo, the sidecar version
(size and nanosecond mtime) and decision last in sync:

- Sidecar changed outside Shadowroom since then: the sidecar wins and its
  fields are applied (fields it does not contain keep the catalog value).
- Decision changed in Shadowroom: the sidecar is written.
- Sidecar deleted outside Shadowroom: the catalog keeps the decision; a new
  sidecar is written on the next change.
- A photo never synced before, such as after this upgrade or after the catalog
  was deleted: with no decisions in the catalog, an existing sidecar's
  decisions are adopted. With decisions in the catalog (made before sidecars
  existed), the catalog wins once and a sidecar is written, unless another
  application's sidecar is already there.

A sidecar is written, and its state recorded, inside the decision's catalog
transaction, so a save remains one commit. A failed sidecar write (read-only
folder, full disk) never fails the decision; the catalog keeps it and the
sidecar is written on the next change.

An existing `IMG_0001.XMP` (upper case, as some cameras write it) is treated as
that photo's sidecar; Shadowroom never creates a second, lower-case one beside
it. Because Export and Import already copy same-name sidecars with their photos,
a pick exported or imported from a folder culled in Shadowroom carries its
decision sidecar along.

### Migration

No explicit step is needed. Opening an existing catalog adds an `offline`
column to `photos` and an `xmp_state` table; older builds ignore both. The
first reconciliation after upgrading writes a sidecar for every existing photo
with a rating, flag, label or Trash state, unless another application already
owns its sidecar or it is on removable media. The catalog keeps every decision
as well, so nothing depends on the migration completing. No photo or foreign
sidecar is modified or deleted.

## "Already imported"

The Import view marks a card's photos as already imported using the import
history (BLAKE3 hash, then filename, size and capture time, then
filename/size/mtime across time zones; see [Import](INGEST.md)). The history
only vouches for files that still exist:

- **New** checks for the primary photo or video at its recorded library
  location. If you move a shoot to the system Trash or delete it from disk,
  its files are checked again in the open Import view. You can correct the job
  code and import them again without rescanning the card. A backup, sidecar or
  companion JPEG alone does not hide a missing primary. A primary that still
  exists from another import continues to count.
- A library drive that is offline or inaccessible still counts. Shadowroom
  keeps the import history and checks the location again when you return to
  Import. Restoring a file to that location takes it back out of **New**.
- **In-app Trash** leaves the files on disk. Use **Undo** or **Restore** in
  Trash to put them back in the catalog.
- An explicit **Mark as imported** copies nothing and always counts.
- If you move a shoot into another folder under the same library root, keep
  the filenames and paired files together. When you rescan the card,
  Shadowroom looks for the missing files and verifies their contents against
  the original import. A confirmed move counts as already imported. Renaming
  individual files or moving them outside that root can make them appear new.
  For copies already imported twice, [scan the parent folder for duplicates](DUPLICATES_TRASH.md).

The history itself (`ingest_log`, `ingest_jobs`) is kept for diagnosis and is
never consulted for what the library shows.
