# Shadowroom engine in Blood

The desktop and MCP clients invoke `shadowroom-engine` with plain arguments.
Run `shadowroom-engine help` for the CLI and `shadowroom-engine features` for
one capability per line. Standard output carries tab-separated results.
Diagnostics and copy summaries go to standard error. Paths in results are
absolute. A tab, newline or invalid UTF-8 in a folder path would corrupt these
rows, so choose a different folder name before running a command. Check the
exit status before accepting a result. Some commands report successfully
completed items even when another item failed.

## Build and test

From the Shadowroom source root, choose an absolute output path and run

```sh
BLOOD=/path/to/blood engine-blood/build.sh /absolute/path/shadowroom-engine
BLOOD=/path/to/blood engine-blood/build.sh test
uv run --script engine-blood/tests/test_engine.py /absolute/path/shadowroom-engine
```

The build uses Blood 0.0.23, Clang in `PATH` or `BLOOD_CC`, and the SQLite
amalgamation verified and unpacked in a private build stage. Set
`SHADOWROOM_SQLITE_DIR` to use a
different SQLite source directory. `SHADOWROOM_ENGINE_STAGE` overrides the
default build directory under `~/.cache/t3-tmp`. The distribution's system
SQLite patch uses the same engine code and CLI.

The Python suite generates its photos, sensor-only DNG, video clips, sidecars,
SQLite catalogs and temporary libraries. It also compares eight fixed JPEGs
pixel by pixel against Pillow, covering chroma sampling, restart markers,
progressive scans and grayscale. A separate comparison with public
Nikon and Fujifilm samples runs only when `SHADOWROOM_RAW_SAMPLES` points to
a sample directory. Individual test names may follow the binary path.

## Review and catalog

- `list [--card] [--labels] [--grouped] [--trash] FOLDER` prints rating, flag, optional
  label and absolute path. Grouped lists show a RAW and one matching JPEG or
  HEIF together, preferring JPEG. A low-resolution LRV video proxy is hidden
  when its primary clip is present. The default list keeps individual paths.
- `set`, `label`, `mark` and `apply` update both members of a camera pair.
  `apply` reads full, newline-terminated `list --labels` rows. A dash leaves
  the corresponding field unchanged. Each batch commits as one undo step.
  Ratings range from 0 to 5. Flags are -1 for reject, 0 for none and 1 for
  pick. Labels are none, red, yellow, green, blue and purple.
- `index FOLDER` updates metadata and adopts XMP decisions for files without
  local decisions. It recognizes both `name.xmp` and `name.ext.xmp`. The
  index checks device, inode, size, modification and change times, plus RAW
  companion identity. A unique same-inode rename within a scanned root can
  carry decisions, undo history and import records to the new path. Ambiguous
  or already-decided destinations stay separate. Empty or incomplete scans
  preserve missing records.
- `browse FOLDER` reads the index in capture order. Filters include `--camera`,
  `--filter all|picks|rejects|unrated|trash`, `--stars`, `--label` and `--text`.
  `cameras FOLDER` prints camera and path for each available indexed match.
- `groups FOLDER time|visual|burst|pairs` and `duplicates FOLDER` print a group
  number and path. A camera pair counts once for burst detection. Videos group
  separately from photos. Visual grouping reuses a bounded cache of difference
  hashes across changes to the gap or similarity threshold. Duplicate detection
  compares full BLAKE3 hashes of same-sized candidates.
- `eyes FOLDER` or `eyes FILE...` reports closed faces, judged faces, confidence
  in percent and path. `--boxes` prints left, top, width and height in units of
  1/10000 of the upright picture, followed by the closed flag, confidence and
  path. Detector measurements survive sensitivity changes. Videos are skipped.
  `--reject always|better` explicitly rejects undecided photos. The better
  policy also requires a better frame in the burst. `undo` reverses the batch.

The private SQLite store is `decisions.sqlite3` in `SHADOWROOM_STATE_DIR`,
defaulting to `$XDG_DATA_HOME/shadowroom-blood` or
`~/.local/share/shadowroom-blood`. Keep it separate from source folders.
The engine upgrades its older stores on opening. Decision commands leave
originals and their sidecars untouched. Use `xmp DESTINATION FILE...` to
write decisions into a separate folder.

## Bring over a Rust catalog

The first command that needs the store brings over the catalog of the Rust
application from `$XDG_DATA_HOME/shadowroom/catalog.sqlite3` or
`~/.local/share/shadowroom/catalog.sqlite3`, with its import history. This
happens once. `carry-over` does the same on request and prints `none`, `done`
or `kept`, then the folders of the old library. While the
Rust application is open, commands work without the old decisions and a later
one tries again. A catalog that cannot be read is reported and left alone until
it changes. The result is noted in `rust-catalog` beside the store. Nothing is
brought over into a folder chosen with `SHADOWROOM_STATE_DIR`.

The desktop also translates `settings.json` on its first start: library and
backup folders, naming templates and presets, grouping, theme, text size and
panels. Network hosts, and decisions on photos that live on another computer,
are not brought over.

`catalog FILE` checks an isolated, verified copy and counts its tables.
`import-catalog FILE` adopts local ratings, flags, labels, in-app Trash and
valid camera pairs. Existing Blood decisions win. Both commands copy a
committed WAL alongside the database when present. SQLite opens only the
disposable copy. If the source changes during copying or has a pending
rollback journal, close the old application and retry.

`import-catalog --with-history FILE` also adopts primary import receipts and
raises stored and daily counters where needed. Repeating the operation keeps
the larger counters. All changes share one transaction. Migration never opens
a path listed in an old receipt. A later import checks the actual file and its
BLAKE3 hash before reusing that receipt.

## Copy a shoot

`drives --cards` lists detected card roots. Pass `--card` to `list`, `timeline`,
`check-copies` or `import` to scope the primary source to camera directories
named DCIM, PRIVATE, AVCHD or MP_ROOT, ignoring case. This includes AVCHD
cards without a DCIM directory.

`check-copies SOURCE LIBRARY [--card] [--source FOLDER]` checks all source
photos, including companions and sidecars. It first narrows full-file reads
by size. Exact matches must be independent files and match the whole group.
The report can list skipped library paths. It does not copy media or update
history. Use `check-copies SOURCE --quick` for a check of unchanged import
receipts. The copy plan remains authoritative for the destination and backups.

For long lists use `--only-stdin COUNT` in place of `--only FILE...` on
`import` and its dry run. Use `--files-stdin COUNT` in place of `FILE...`
on `export`, `xmp`, `mark-imported` or `unmark-imported`. Write exactly
COUNT distinct, canonical absolute UTF-8 paths, each terminated by LF,
including the last path. The engine validates the list before writing.
The input limits are one million paths and 64 MiB. Check `features` before
using these options with an older installation.

```sh
shadowroom-engine import --dry-run /card/DCIM /photos \
  --source /card/PRIVATE --backup /backup/photos --video-folder Clips \
  --folder '{YYYY}/{YYYY}-{MM}-{DD}{_job}' \
  --name '{date}_{time}_{seq_day:4}_{original}' --job Trip
```

A plan prints `NEW` or `SEEN`, source and primary destination. It creates no
destinations or history. Remove `--dry-run` to copy. Actual output names only
new, verified primary files. `history [LIMIT]` lists completion time in Unix
milliseconds, bytes, hash, source and primary destination, newest first.
Older records may have zero time and an empty source.

Use `--deep-check` on both the plan and the copy to search the chosen primary
roots for earlier copies without a receipt, including renamed files in
subfolders. The engine checks size, extension, the full hash and neighboring
sidecars. An all-`SEEN` plan can still repair missing backups. Its diagnostic
summary reports how many backup files need copying.

`mark-imported FILE...` skips unchanged groups on later plans and imports.
`unmark-imported FILE...` clears that choice. Each command prints the selected
paths after the whole batch commits. Marks use content hashes for the group,
including its sidecars. A changed member invalidates the skip. Manual marks
create no copies, import receipts or sequence increments. A manually marked
`SEEN` row shows the prospective destination, which may be absent. The
diagnostic summary counts manually marked files separately.

- Repeat `--source` and `--backup` for additional folders. Supply `--only FILE...`
  last to select groups. Selection includes companions and camera sidecars.
  `--skip-videos` excludes clips. An absolute `--video-folder` can be a
  separate root. A relative one sits under the library and backup roots.
- A name template produces a stem. The engine keeps each original extension,
  including double extensions on sidecars. The default name is `{original}`.
  A conflict adds a common numeric suffix to the group. `--collision skip`
  skips the group instead. An existing verified primary can be reused when
  repairing a missing backup. A hard link to the primary or source cannot
  count as an independent backup.
- `{seq_session}` or `{seq}`, `{seq_day}` and `{seq_stored}` count new groups
  for this run, capture day and store. Optional widths range from 1 to 18.
  `{letter}` distinguishes frames in one second. `--day-start` takes an hour
  from 0 to 23, default 3. `--shoot-day` applies that boundary to folder dates.
  `--restart-day` starts daily numbering at one for the run.
- Other fields include `{YYYY}`, `{YY}`, `{MM}`, `{MMM}`, `{DD}`, `{hh}`,
  `{mm}`, `{ss}`, `{subsec}`, `{time}`, `{import:YYYY-MM-DD}`, `{job}`,
  `{_job}`, `{original_ext}`, `{ext}`, `{make}`, `{camera}`, `{serial}`, `{lens}`
  and `{iso}`. For compatibility, `{date}` means `YYYYMMDD`. Use
  `{YYYY}-{MM}-{DD}` for a dashed date. Missing capture times use file mtime.

`export [--pairs] DESTINATION FILE...` copies originals with sidecars and
writes a JSON manifest. `--pairs` includes the camera companion in the same
verification and rollback group. Imports and exports sync each hidden staging
file, read back its BLAKE3 hash and publish it without overwriting an existing
entry. An import publishes backups and companion files before the primary
photo or clip. If the inputs changed while the importer waited for another
writer, it asks for a fresh scan. A failed group removes only newly created
files whose identities and timestamps still match.

An interrupted job may leave verified files or hidden `.shadowroom-*.part`
files. A retry checks any leftover staging file against the source before
reuse. Imports verify existing destinations again. Exports report occupied
filenames as conflicts. Choose a fresh folder to export a complete new set.

## Move and remove files

`related FILE...` previews the selected media, paired files, owned sidecars
and shared sidecars. Shared sidecars stay beside unselected siblings.

- `rename FILE NEW_NAME` takes a stem or a name with the same media extension.
  `move DESTINATION_FOLDER FILE...`, `rename-folder FOLDER NEW_BASENAME` and
  `move-folder FOLDER NEW_PARENT` refuse occupied names. Moves stay on one
  filesystem. Results contain the old and new paths.
- `rename-batch --dry-run --name TEMPLATE FILE...` previews a batch. Add
  `--root FOLDER --folder TEMPLATE` to create subfolders within the root.
  The engine rechecks sources, destinations and catalog changes when executing.
  A failed move attempts to reverse the batch. `undo-move --expect ABS_NEW_PATH`
  additionally requires that path to belong to the last unchanged move.
  Process termination and failures across independent filesystems cannot be
  rolled back atomically.
- `trash --app FILE...` hides media in Shadowroom. `trash-list FOLDER` shows
  those files and `restore FILE...` unhides them. Both changes support undo.
- `trash FILE...` moves exactly the named files to the operating system Trash.
  `trash --pairs FILE...` includes associated files. Restore these through the
  file manager. A Trash failure stops that operation without deleting files.
  `delete --permanent FILE...` explicitly removes selected groups and has no
  undo. An I/O error during physical cleanup can leave a partially processed
  batch. Inspect the files before retrying.

## Media and runtime

`info FILE` reports available dimensions, camera data and the paired path.
For video it can report rotated dimensions, duration in milliseconds, codec,
frame rate and creation time. `play FILE` starts `/usr/bin/xdg-open` or the
absolute executable in `SHADOWROOM_PLAYER` with one local filename argument.

Blood's image package and the project kernels handle common still formats.
The Blood codec bindings load libheif, libjxl and libraw_r on demand. RAW
previews try the camera companion, embedded JPEG and LibRaw sensor development.
A paired RAW and its usable companion share one thumbnail while retaining
two output rows. A size, inode, change-time or modification-time change to
the companion invalidates that preview. An embedded or companion dimension is identified in `dimensions_source` when
used as a fallback. LibRaw uses camera white balance, sRGB and no automatic
brightness. RAW editing, table-based and CMYK profiles remain outside this
engine. Remote review uses the separate Shadowroom remote client.

Video stills use `/usr/bin/ffmpeg` with camera THM fallback. Video metadata
uses `/usr/bin/ffprobe`. Both receive one open descriptor, a container and codec
allowlist, and memory and time limits. Unsupported clips may lack metadata or
a still. The eye models are embedded from `assets/models` and their licenses
must accompany a distribution. The tested platform is Linux x86-64.
