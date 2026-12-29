# Importing a shoot

## Choose a source

- **Import from Folder…** (Ctrl+I, Cmd+I on macOS) opens a folder picker from
  the Import tab or the command palette, even with a card mounted. In Catalog,
  the **+** beside Folders opens photos in place. Switch to Import to copy.
  Select one or more folders. On KDE Plasma, Shadowroom opens its own
  picker because the system dialog accepts only one directory. Ctrl+K →
  **Import with System Picker…** opens that dialog for a single folder.
  On other desktops, Ctrl/Cmd+K → **Import from Multiple Folders…** opens
  Shadowroom's picker even if the desktop dialog only accepts one folder.
  Tick the boxes or press Space to check the highlighted folder. Double-click
  or press Enter to browse. Checks survive navigation, so you can add folders
  from another location. **Clear** removes the checks. Press Ctrl/Cmd+Enter to
  scan the checked folders together. With no checks, the highlighted folder
  or current location is used. Cancel keeps the previous scan and its checks.
  To use a folder already in the catalog, right-click
  its sidebar row or breadcrumb and select **Import from This Folder…**.
- **Import from Card…** (Ctrl/Cmd+Shift+I) opens the first available card or
  asks for a folder if there is no card. Click a card under **Drives** to pick
  a specific one. Reopening a scanned card keeps the photos you checked.
- **Open Folder…** (Ctrl/Cmd+O or the **+** beside Folders) indexes a folder
  for review in place without copying. Its picker starts in the last opened
  folder, then tries a mounted card or Pictures.

A folder scan includes subfolders, even if you select a drive's root. If you
pick a folder and one of its children, each file appears once. Unselected
siblings stay out of the scan. The combined timeline, numbering, name collision
checks and copy verification cover the whole selection. Choose library, backup
and video destinations outside every selected folder. For a single card's
**Cull in place first** and **Eject** actions, scan that card on its own.

A card scan only searches `DCIM`, `PRIVATE`, `MP_ROOT` and `AVCHD`. A camcorder
card can contain just `AVCHD/BDMV/STREAM` with numbered `.MTS` clips. Automatic
discovery recognizes this layout even without a `DCIM` folder. Linux checks
the device for removable media or a USB connection.
An internal disk mounted under `/mnt`, `/media` or `/run/media` stays out of
**Drives**. Use **Import from Folder…** to access it.

Scanning reads the originals without changing them. Check the photos to copy,
choose a library destination outside the source folder, and click **Import**.
Shadowroom reads back and verifies the copies. You can also set backup
destinations and naming templates before importing.

## Review the scan

Press **M** to switch to Import. Switching tabs keeps the scan, checked photos,
sessions and destination settings. Inserting a card while reviewing photos
starts a background scan by default. Click **Show Import** to see it. The tab
shows the number of new photos until you view them, import them or remove the
card. Automatic import opens the tab on the job it starts.

The scanner lists files and reads bounded EXIF headers. For supported JPEGs,
including companions, Import can show the camera's small embedded thumbnail
while decoding a sharper preview. It loads visible items before nearby rows.
A RAW without a usable companion or embedded preview can use sensor fallback.
See [Media](MEDIA.md) for format limits. Videos have a filename, size, Video
badge and a camera thumbnail if a usable THM is present. On Linux the grid
and larger preview can also show a still from a supported local video using
`/usr/bin/ffmpeg`. The app reads a frame on demand. Double-click the clip or
press Enter, then use **Open in Player** or **P** to watch the original in
the system player. This also works when there's no still. **Retry** asks
Shadowroom to read the preview again. [Video troubleshooting](guide/troubleshooting.md#the-video-has-no-picture)

When you move focus to a single JPEG and pause for 200 ms, Import can prepare its Fit preview for Enter. This also applies to a JPEG companion. The grid and the current photo take priority. The extra request needs free preview memory, skips remote sources and known removable drives, and never requests original-resolution pixels. Changing checkboxes, selecting a range or typing a job name need no extra JPEG read.

Choose **All media**, **Photos** or **Videos** in the Import toolbar. Combine
that with **All** or **New** to see, for example, just the videos you have yet
to import. The counts next to **All** and **New** follow the media filter.
**Check All**, **Uncheck All**, **Mark selected as imported** and **Import**
act on visible groups only. Hidden groups keep their checks when you change
filters. Options such as **Videos → Skip** still apply to the copy plan.
A fresh scan starts with **All media**.

The timeline beside the thumbnails groups captures by day and session,
initially using a 60-minute gap. [Overnight shoots](#overnight-shoots)
can span midnight. Hover over a day or session to see the breakdown, such as “243 photos
and 1 video”. These counts include unchecked items that match the filters.
Click a row to check or uncheck its visible groups and scroll to the first
one. Empty sessions disappear while a filter is active.

Previously imported items start unchecked and dimmed. Hover to see the
import date and destination. Items copied and verified in this job show a
**Verified** check at full strength. A RAW file and its JPEG or HEIF companion
count as one photo and share a checkbox, sequence number and destination stem.
XMP, AAE, THM, WAV, MP3, LOG and LRV companions travel with their group.
A standalone LRV counts as a video.

Choose **Gap** above the timeline to split sessions after 15, 30, 60 or
120 minutes. With a 60-minute gap, photos at 20:00, 20:50 and 21:40 form
one session. Each is within an hour of its neighbor. Hiding the middle photo
with a filter keeps the other two together. A gap of exactly 60 minutes
still counts, but even a small step past it starts another session.
The chosen day boundary always starts a new session. A dash in a day or
session checkbox means only some of its visible items are checked.

Click a photo, then Shift-click another or hold Shift and use the arrows to
highlight a range. Only the checks determine what will be copied. Press
Space, use **Toggle selected**, or click a checkbox in the range to check it
all or clear a fully checked range. Esc or a plain arrow collapses the
highlight. Ctrl/Cmd-click toggles a single item. Shift-clicking a checkbox
immediately applies the first item's check state to the range.

Drag the bottom slider or hold Ctrl/Cmd and scroll over the grid to resize
the thumbnails. Catalog uses the same size. The grid and timeline have
draggable scrollbars for reaching distant rows directly.

Double-click a tile or press **Enter** on the current photo to preview it
before copying. Click a detail or press **Z** for 100%, drag to pan, and use
**+** or **−** to zoom. Press **Z** again to fit the photo. The arrow keys
move through the filtered items. **Space** toggles the current check and
**Esc** returns to the grid at that item. Previewing leaves the originals
untouched and adds nothing to the catalog.

**Properties** on the right follows the current item. Press **I** to hide or
show the panel. It starts closed when the preview needs the space. Check the
source folder, format, size and dimensions, plus the exposure, camera and
lens when available. **Modified** means the file timestamp was used because
the camera supplied no capture time. For a pair, **Size** refers to the
original and **Total size** includes the companion and any sidecars.

### Check different cards for the same photos

After the scan, choose **Deep Check** or press **D** in the Import grid.
This optional check reads every still group on the selected source, including
unchecked and hidden groups. It skips videos. Before a check, **New** uses
import history. Completing the check also excludes exact matches from
**New**, counting each group only once. The active timeline, totals and
copy plan follow the filter. **All** retains the checks. A canceled or
failed recheck keeps the last completed results for that scan. If library
files changed outside Shadowroom, choose **Check Again**. Rescanning the
source starts a fresh check history.

An **Exact** result requires a separate, readable local copy in the catalog
or from a verified earlier import. A BLAKE3 comparison covers the source
photo, its paired image and any source sidecars. Different filenames and
different cards are fine. A missing companion or conflicting sidecar needs
review. Connect library drives before starting. A disconnected drive can
prevent a match from being found.

Press **V** in the results to inspect **Skipped library paths**. Each
entry is one candidate location from the catalog or a past import. The
list identifies missing paths, read errors and changed files, including
a failed companion or sidecar when known. These are possible copies.
The count is independent of the number of source photos. A working copy
and an old path can both appear for the same photo. **Copy Path** copies
the affected path. **Esc** returns to the previous photo result.

**Enter** reveals a result in All media. **D** reopens the report. Press
**U** in the report to uncheck the confirmed matches across all filters.
**Ctrl+Z** immediately restores only the checks that action removed.
The check leaves files and import history alone. See the
[illustrated example](guide/import.md#check-a-card-for-duplicates-before-importing).

### Set up naming once

In Import, press **Ctrl+,** (**Cmd+,** on macOS) to open **Preferences → Import**.
It works from a preview or while typing a job code. Your checks and cursor
position stay in place. You can also click **Naming & destinations…** in the
right column or search for **Import Settings** with Ctrl/Cmd+K.

1. Choose a preset or edit **Subfolder template** and **Filename template**.
   Leave the subfolder blank to use the library root. The filename is a stem.
   Shadowroom keeps the original extension.
2. Use **Insert token…** to insert a value at the caret in the last template
   you edited. Hover a token for its meaning. The example uses the job code
   `Trip`. For example, `{job}-{original}` produces `Trip-IMG_0123.CR3`.
3. Choose a library, optional verified backups and
   [where videos go](#videos-in-their-own-folder). Set the default for including
   videos and how to handle a name already in use.
4. **Apply & Close** saves those choices for future launches. **Apply** or
   Ctrl/Cmd+S saves without closing. **Cancel** discards unapplied edits.
   Naming a preset is optional. Use **Name this preset…** only if you want
   several conventions to switch between.

Applying an edit updates the open plan without changing checks or the job code.
A copy already running or queued keeps the plan you approved.

### Set up this shoot

Press **J** to enter a job code. Double-click a word to replace it or
triple-click anywhere in the field to select the entire code. Starting or
queuing an import clears the field for the next shoot.
The approved job keeps its code, including when you retry failed items.
Import offers up to five recent codes.
You can change the library and add backup folders for this shoot in the right
column. Type a semicolon between backup paths or use **+ Add backup folder…**.
Each destination shows the space needed and how much will remain. Use the × on
a backup row to remove it. The example uses your selected files.

If you used the wrong code, first check where your copies are. After
**Move Photos to Trash…** removes the library files, they reappear under
**New** on the open source. A backup alone does not hide them. A Reject
or a catalog Trash flag leaves the files on disk. You can also keep the
old copies, choose **All**, check the items again and enter a different
code. When the template uses that code to change the destination, Import
creates a new set of copies. Existing files keep their names and contents.

If you already moved the shoot into a different job folder under the same
library root, leave its filenames unchanged and scan the card again. Import
looks up missing destinations by name, checks sizes and verifies the bytes of
each candidate against the original BLAKE3 hashes, including the paired JPEG.
It checks the catalog and nearby matches first. If needed it lists the
library once per scan, skipping hidden folders, symlinks, other mounted
filesystems and the selected source folders. Unrelated photos are never
hashed for this search. Subsequent scans reuse verified locations while the
file identities are unchanged. The original manifest and backups stay intact.

**Options** lets you limit the checked items to picks, everything except
rejects, or a minimum rating. You can include or skip videos and choose
whether an existing name gets a suffix or is skipped. **Mark selected as
imported…** records the checked items without copying them. Confirm only if
you want them to start unchecked next time. Escape keeps them as they are.

The footer holds one filled button, **Import 612 photos · 48 GB**, with its own icon. It is disabled, with the reason in its tooltip, while the scan runs, nothing is checked, the plan is being checked or a problem is shown above it. Planning runs automatically a moment after any change (Refresh Import Plan in the command palette re-checks it). Next to the button the footer says where the photos go ("→ Library/2026/2026-10-26_Iceland · +1 backup"), and one line states the guarantees: copies are read back and checked, nothing on the card is changed, existing files are never overwritten.

The Import view is fully keyboard operable: arrows move the current tile, Space checks or unchecks it, Tab moves into the fields (Job code first) and between them, J jumps to Job code, Enter leaves a field, and **Ctrl/Cmd+Return starts the import** from anywhere in the view. Escape in a field only leaves the field; Import is a tab, so Escape never leaves it. G, L (or E), C and S switch to the other tabs from the Import grid, as clicking a tab, a library row or a folder in the sidebar does. The command palette has Import, Import Settings, Start Import, Pause or Resume Import, Cancel Import and Refresh Import Plan. While Import is the current tab only its tab is underlined, and the source drive's sidebar row is marked as the current location.

For **shoot → import → cull**, select the new shoot, start Import, and wait for all destinations to verify. While it runs the footer and the status bar read "Copying 37 of 612 · 8.4 of 48 GB · 142 MB/s · about 4 min left" over a bar weighted by bytes, so one large video never stalls it; photos already in the library (identical files, skipped) follow in muted text and failures in the error colour. Speed is a moving average of one-second windows and time left counts only time spent copying, so a pause does not distort either; "estimating…" shows for the first seconds. Pause/Resume and Cancel remain available with the pane closed. Cancel asks once, inline, and waits for the answer: **Cancel Import** (or Enter) cancels, **Keep importing** (or Escape) continues; Cancel Import in the palette opens Import with the same question. Afterwards the footer keeps the outcome, such as "Cancelled · 120 of 612 imported and verified (120 photos) · 492 still selected" with **Import Remaining**, or "Imported 600 photos, 12 videos · verified · 14 already in library". Photos and videos are counted the same way in the outcome, the status bar, the queue notice, the desktop notification and History. When the job completes, an open Import view stays on that outcome. Choose **Reveal** to inspect the destination. If the job committed photos, **Cull Imported Photos** brings up just those verified photos, even if they span several folders. Earlier shoots under the same destination stay out of the selection. Clear the **Imported photos** chip to return to the library. Video-only jobs have no photos to cull. Always check the outcome for errors, since a job can fail during finalization. Open Import History for durable job results and inspect the manifest for exact destination paths and BLAKE3 digests.

For **shoot → cull → import**, choose **Cull in place first** (or open the card with **Open Folder…**). Shadowroom indexes the card in place and stores decisions in its own catalog. Rate/pick/reject normally, return to the Import tab, then choose All photos, Picks, Everything except rejects or Rated photos (with a minimum rating) from the Import dropdown. Planning snapshots saved source decisions; destination rows inherit those decisions when their group commits. The source files and source sidecars are never written. Use Import Picks from This Card to select the Picks filter quickly. Decisions made after a job starts belong to the next import snapshot.

## Two cards, a pulled card, and failures

**A second card while one copies.** Scanning is read-only, so another card can be inserted, scanned and reviewed while a job copies. Its button reads **Queue 214 photos · 18 GB**; the queued import starts by itself when the running one finishes, and the footer shows the running job's progress above it. Sidebar drive rows show each card's state at the right of the row, after its name: **Copying 40%**, **Paused 40%**, **Queued**, then **Safe to eject** (until it is ejected, leaves, or another job starts), or **1 failed** / **Cancelled** / **Skipped** / **Stopped** for a card whose job did not finish. Finishing a job never moves the view: an Import view open on that card stays on its outcome, with the catalog moving to the new photos behind it; anywhere else a notice offers **Show**. The card that is copying is never scanned or queued a second time. Ejecting another card than the one copying is allowed.

**The queue.** **Cancel Import** stops only the running card (its verified photos stay imported) and the next queued card starts by itself; the confirmation says which ("Verified photos stay imported; CARD_B starts next."). A queued card's **Queued · starts after CARD_A** carries its own ✕ to take it off the queue; on the running card's view the footer names the next card ("Next: CARD_B · 214 photos · 18 GB") with a ✕, and **Clear Queue** drops every queued card while the running one continues. Quitting (Ctrl/Cmd+Q) holds the queue, so no queued card starts while Shadowroom closes, and lets the running job finish ("Closing after this card · 1 queued card will not start · Esc keeps Shadowroom open" in the status bar). Escape while it waits keeps Shadowroom open with nothing lost: the queue is released, every card still queued, and the next one starts when the running job ends. Only the close itself drops the queued cards (nothing of theirs was written) and, as the very last step, cancels a job that is paused or waiting for its card (its verified photos stay imported). The palette has **Retry Failed Photos**, **Skip Missing Card**, **Remove CARD_B from Import Queue** and **Clear Import Queue** while they apply.

**A pulled card.** When the source disappears mid-copy (the card is pulled, the reader unplugged, or the mount point empties or changes volume), the job pauses by itself instead of failing every remaining photo: "EOS_DIGITAL was removed · 120 of 612 verified · reinsert the card to continue", in the footer and as a notice (the status bar shortens it to "Waiting for EOS_DIGITAL" while Import is open). Photos already verified are committed, and the photo that was copying when the card went is cleaned up and copied again. A read error is not judged at once: on real hardware a pulled card returns an I/O error a moment before its mount disappears, so the job checks the card again for about 1.5 s before counting the photo as failed (a run of failures on a card that stays present waits only once). Reinserting the same card resumes the job without a click, also when it comes back at another mount point (a stale `/run/media/you/EOS_DIGITAL` makes the new one `EOS_DIGITAL1`): the card is recognised by its filesystem UUID, the remaining photos are read from the new path, and that path counts as the copying card everywhere: an insertion there is not announced as a new card, a scan request or **Import from Card…** (Ctrl/Cmd+Shift+I) never scans it, its sidebar row shows **Copying N%** and then **Safe to eject**, and Retry failed finds the card at its new path (failures are still named under the path that was scanned). The job reports where it reads now (`progress.current_source`) and the card's identity (`progress.volume`). If a scan of the copying card is asked for anyway, the import worker answers that it is busy and the view goes back to what it showed instead of waiting on "Scanning". A card known only by its label, or with a different volume identity, is not accepted in its place (on macOS, where volumes have no UUID here, only the same mount path resumes). Pause/Resume is hidden while the card is out. When another card is queued, **Skip EOS_DIGITAL · Start CARD_B** gives up on the missing card (its verified photos stay imported) and starts the next one at once, from either card's view; its result then reads "EOS_DIGITAL · Skipped · 0 of 5 imported · insert it again to import the rest". A Cancel (or Skip) is applied once and tied to the job it was meant for, so it can never stop the card that starts next. A single unreadable or deleted file on a card that is still present is an ordinary failure, not a pause.

**Failures.** A job that could not finish says how far it got ("Import stopped · 590 of 612 imported and verified (590 photos) · 22 failed") and keeps every problem behind **Details**, one per line in a scrolling list, rather than one long line or a window-sized toast; a line that names a photo shows its tile when clicked. Failed tiles carry a **Failed** chip (text in the photo-overlay text colour, the warning glyph in the overlay's reject colour) and an error-coloured outline, with the reason on hover; tiles verified in the last job carry **Verified** with the overlay's pick-coloured check. With exactly the failed photos still checked, the footer's one button reads **Retry 22 photos · 1.4 GB**; otherwise **Retry Failed** checks exactly the photos that failed and starts once their plan is ready. Verified photos are not copied again. **Show Manifest** shows the job's manifest in the file manager. With the Import view closed, a notice says the import needs attention and opens it; with Import open, the footer band says it and the status bar does not repeat it.

**Each card keeps its result.** When card A fails, is cancelled or is skipped while the view shows card B, A's result stays in B's footer ("CARD_A · Import stopped · 4 of 5 imported and verified (3 photos, 1 video) · 1 failed") with **Details**, **Retry Failed** and a ✕, until dismissed. Retry failed there scans A again (it must still be mounted), checks exactly the photos that failed, by path, and starts or queues the import. Scanning A again also brings back its result and failed tiles. The footer shows at most two stacked bands above its buttons, in this order of importance: a problem with the plan, this card's result, the job copying another card, another card's unfinished result, the queue, then the line of guarantees.

**History.** **History** in the Import header (or Import History in the palette) lists past jobs newest first: date and time, the card or folder, photos and videos and size, the destination with any backups, and a status chip (**Verified**, **Failed · N**, **Cancelled**, **In progress**, which reads "37 of 612" while it runs). Clicking a row unfolds its library and backup paths, the source, any errors, and **Reveal** and **Show Manifest**; a failed row (recorded since failed files are kept per job) also offers **Retry Failed**, which rescans that card and imports only those photos, until a later job from the same card verifies.

While History is open, **Up**, **Down**, **Page Up**, **Page Down**, **Home** and **End** scroll the job list. Long lists of failed files scroll separately under the pointer. The app lays out only the visible errors and a margin around them. **Space** and **Ctrl+Enter** leave the grid behind History alone. **Escape** returns to the same checked files and plan.

**Notifications.** While Shadowroom is in the background it posts a desktop notification when an import or export finishes, when an import needs attention ("Import paused · EOS_DIGITAL was removed · 120 of 612 verified · reinsert it to continue", and "Import continues" when the card is back) and when an export fails. Examples: "Import finished · EOS_DIGITAL · Imported 600 photos, 12 videos · verified", "Export failed · 2 picks to Client · …". On Linux it uses `notify-send` with the `app.shadowroom.Shadowroom` desktop-entry hint, so GNOME groups the posts under Shadowroom. On macOS it goes through `osascript` (Notification Center), which attributes the post to Script Editor: its icon shows and clicking it opens Script Editor; a native attribution needs UNUserNotificationCenter in a signed app bundle, which this build does not use. Preferences → Import → **Notify when done** turns all of this off (`ingest_notify`).

## Videos in their own folder

Open **Preferences → Import → Videos go to**. The default is **Same as photos**.
Select **Separate folder**, then type a path or click **Choose…**.

- With `Videos/`, videos go under `Library/Videos/` and each backup includes
  the same subfolder.
- With a full path such as `~/Videos/Shadowroom` or `/mnt/media/clips`, videos
  go to that folder. Backups use the same layout as the photos. A path inside
  the library is treated as a subfolder.

**Apply & Close** remembers the setting. Shadowroom applies both templates
under the video folder, shows a video example and checks available space.
It verifies every copy, including backups. It rejects `..`, `~user/` and
destinations inside sources or backup folders. Set **Exported videos**
separately for [Export picks](EXPORT.md).

Videos are recognised by extension (MP4, MOV, M4V, MTS, M2TS, M2T, AVI, MXF, MKV, WebM, MPG/MPEG, MOD, TOD, WMV, 3GP/3G2, BRAW, CRM, R3D, INSV and standalone LRV) or, for files of 64 KiB or more whose extension says nothing, by the MIME type of their first few hundred bytes (QuickTime/MP4 `ftyp` brands other than HEIC/AVIF/CR3, AVI, Matroska, MXF, MPEG-PS and MPEG-TS/M2TS packets).

## Templates

Default folder: `{YYYY}/{YYYY}-{MM}-{DD}{_job}`. Default filename: `{original}`. The filename template generates a **stem**; the original media extension is appended automatically. Sidecars retain both `name.xmp` and `name.ARW.xmp` conventions.

| Tokens | Meaning |
| --- | --- |
| `{YYYY}`, `{YY}`, `{MM}`, `{MMM}`, `{DD}` | Year, short year, month number, English short month and day. Folder dates follow [Folder and timeline dates](#overnight-shoots). Filenames use the capture date. |
| `{hh}`, `{mm}`, `{ss}`, `{subsec}` | Camera wall-clock hour, minute, second, three-digit milliseconds |
| `{date}`, `{time}` | `YYYY-MM-DD` using the same date rules, and camera time as `HHMMSS` |
| `{import:YYYY-MM-DD}` | Import date in UTC; YYYY, YY, MM and DD can be combined with literal separators |
| `{original}` | Original filename without its extension |
| `{original_ext}`, `{ext}` | Original extension preserving case; lowercase extension |
| `{camera}`, `{make}`, `{serial}`, `{lens}`, `{iso}` | Available bounded EXIF metadata; missing values expand to empty text |
| `{job}`, `{_job}` | Job code; optional job code prefixed by `_` |
| `{seq_session:4}` | Successful new group number in this execution, padded to four digits |
| `{seq_day:3}` | [Number within the capture day](#daily-numbering), padded to three digits |
| `{seq_stored:5}` | Persistent catalog-wide successful group count, padded to five digits |
| `{letter}` | `a`…`z`, `aa`… for consecutive groups captured in the same second |

Sequence widths are optional. A specified width must be between 1 and 18. The daily number rolls over at 03:00 by default, so a 02:30 capture counts toward the previous day. Explicit EXIF offsets restore the camera's own wall clock for naming. Offsetless EXIF remains wall time; comparing EXIF with mtime infers UTC/local device clock behavior within two minutes. Unknown capture times use mtime with a visible warning. Inferred local clocks also guide mtime-only naming; inference never fabricates an EXIF offset.

Names use a conservative portable policy: illegal/control characters and whitespace become separators, repeated separators collapse, leading/trailing separators/dots are removed, reserved DOS names are escaped, and components are capped at 180 UTF-8 bytes before their media/sidecar suffix. Absolute templates, traversal and unknown tokens are rejected. A collision on any media file, sidecar or backup applies a common `-1`, `-2`, … suffix to the whole group, or skips the group under Skip policy. Identical existing files are verified and recorded without replacement or advancing sequence counters.

### Daily numbering

When either template uses `{seq_day}` or a padded form such as `{seq_day:4}`,
click **Daily numbering** beside the destination example or open
**Preferences → Import**.

- **Continue** is the default. It carries a day's count across cards,
  sessions and destinations. A RAW+JPEG pair consumes one number. A video
  consumes one too, even in a separate video folder. Earlier imports count
  even if they used original filenames or their files were later deleted.
- **Start at 1** begins each capture day at `0001` in each new import with
  `{seq_day:4}`. Use this to redo a shoot or give separate jobs independent
  numbers. It leaves the catalog history and `{seq_stored}` intact.

For example, after copying 20 photos and one video, the next import for
that day starts at `0022` with **Continue** or `0001` with **Start at 1**.
Choose **Apply & Close** and check the destination example. Existing files
remain protected by the chosen suffix or skip policy.

**Day begins** sets the rollover for the daily number in both date modes.
Set it to **00** for midnight.

### Overnight shoots

In **Preferences → Import**, choose **Folder and timeline dates**.

- **Capture date** is the default, including after an upgrade. Folder date tokens and timeline headings follow the camera’s calendar.
- **Shoot day** uses **Day begins** for both. An exposure strictly before that hour belongs to the previous date. At the cutoff it starts a new day. A session can cross midnight when consecutive captures stay within **Gap**. A new shoot day always starts a new session.

For example, with a 03:00 cutoff, the default folders and a `{date}_{time}` filename, a January 1 photo at 00:15 goes to `2026/2026-12-31/2027-01-01_001500.JPG` in **Shoot day** mode. Hover over a session to see its actual capture dates. A second card uses the same cutoff even if it contains only the after-midnight frames.

The choice applies to date tokens in subfolders, including the folders used for videos, backups and **Rename Photos → Also move into subfolders**. It leaves filename dates, time tokens, `{import:…}`, metadata and existing files alone. Applying it refreshes the open scan and keeps your checks. Jobs already approved keep their destinations.

## Rename photos already in the catalog

**Rename Photos…** (Shift+F2, the image context menu or the palette) renames the selected Catalog photos, or the photo in Review, with the same presets, tokens and templates as Import. The dialog previews every photo's name before → after as you type. Its filename template keeps each file's extension; **Also move into subfolders** also applies the subfolder template, relative to the library folder or the opened folder that holds the photo, exactly as Import applies it to the library. A RAW+JPEG pair and its sidecars (`name.xmp`, `name.ARW.xmp`, AAE, THM, …) always keep one name. A sidecar that shares its stem with an unselected photo stays with that photo. `{seq_*}` and `{letter}` count this rename in capture order; `{import:…}` is the rename's own date.

For a long preview, press **Page Down** or **Page Up** to read the proposed names and **Alt+End** or **Alt+Home** to jump to the last or first. The **Rename** button stays disabled until the preview matches your latest edit.

Existing files are never replaced: a taken name gets the whole group a deterministic `-1`, `-2`, … suffix, as on import. Before the first change every file is checked against the preview (same file, size and modification time, target still free), and any failure renames nothing and rolls back the whole batch, folders it created included. The catalog record follows each file, so ratings, picks, labels, Trash state and XMP sync stay with the photo. One Undo (Ctrl/Cmd+Z, while no decision was made after it) restores every name and removes the folders the rename created once empty. Plain F2 renames the current folder instead. Remote photos cannot be renamed.

## Backup and verification

Each source file is read once by a sequential reader. For files up to 1 MiB the reader writes the primary directly while backup writers run in parallel. Larger files feed independent primary and backup writers through bounded queues of 1 MiB chunks. Every destination uses an exclusive destination-local staging file; the worker hashes the source stream, preserves mtime, and rereads every primary and backup to compare BLAKE3 and byte size. Destination verification runs concurrently. Linux uses `renameat2(RENAME_NOREPLACE)`, macOS uses `renamex_np(RENAME_EXCL)`, and unsupported kernels use an exclusive hard-link fallback. Publication checks that each new final name refers to the verified staging file; an existing file is verified by content. All output files and destination directories are synced before the catalog commit. Existing files, directories and symlinks are never replaced.

The producer stops at the initial source-size bound plus one detection byte;
growth is an error before extra bytes are queued to any writer. Destination
verification is bounded by its expected size plus one byte and opens regular
files (rejecting terminal symlinks and special files on Unix). Bounded queues
therefore also have a finite per-file input, even if another process keeps
appending to the original.

The group commits only after every member at every destination verifies. A bounded commit worker flushes at 64 groups, 256 open outputs, a 500 ms collection deadline, or pause/completion. File syncs overlap, each destination directory syncs once per batch, and history records, destination photo decisions and persistent counters share one SQLite transaction. A copy/verify/publish failure removes newly created entries from that group; a sync/database failure rolls back all groups in the affected batch. Existing identical files remain. Cleanup checks file identities and reports failures instead of deleting a path replaced by someone else. Verified groups already handed to the commit worker survive cancellation if their commit succeeds. Failed batches discard later queued groups before sequence counters are reloaded, so later names use only committed counters. Retry verifies recorded destinations and skips them; changed or missing backups are repaired through the normal verified group path.

Capacity is checked before creating destinations. Required bytes are aggregated by filesystem, so primary and backup on the same disk count twice; an additional 1 MiB margin covers metadata. `FsStats` and `CopyHooks` are injectable for capacity/corruption tests.

A uniquely named `shadowroom-ingest-<job-id>.json` manifest records status, counts, errors, exact file paths, fingerprints, hashes, primary/backup outputs and pre-existing-file flags. Finalization first checkpoints a non-success **finalizing** history row with no finished timestamp. The proposed manifest is exclusively created, synced, reread and verified, with directory sync and file-identity checks. Only then can the final history write mark the job completed. While history is finalizing, the proposed manifest is provisional.

If manifest verification or the final history write fails, the job reports failure and retains committed groups. Bounded compensation attempts record failed history and replace only the job's own manifest with an exclusively created, verified failed outcome. A foreign replacement is never adopted, overwritten or deleted. Manifest creation, cleanup and history-write refusals are reported explicitly; no retry loop can guarantee persistence when storage keeps rejecting writes. The returned manifest pointer is cleared when no certified artifact can be retained. Check both terminal progress and history rather than treating a briefly visible manifest as completion.

Before accepting commands at startup, the ingest worker repairs abandoned **running/finalizing** history rows to failed, reconstructing committed counts from `ingest_log`. Committed media, decisions and sequence counters remain intact; unfinished groups are not inferred successful. Repair failures are surfaced. This repairs catalog history, not every leftover manifest or staging file, and requires writable storage.

Group atomicity is an application commit/rollback guarantee: filesystems do not atomically rename multiple independent filenames. Another process can briefly observe a group during publication. A power loss/process kill during publication may leave staging files or a partial unpublished group; there is no crash journal that automatically removes those artifacts. They are not certified successful. Retrying checks names and hashes without overwriting them. This limitation also applies across separate backup filesystems.

## Seen tracking and preferences

`ingest_log` stores one group record, source volume identity (Linux UUID/label when available; label fallback elsewhere), relative source path, original name, size, nanosecond mtime, capture time/provenance, full content BLAKE3, all outputs, job and import time. Matching never requires the old mount prefix. Lookup uses a known content hash first, then exact filename/size/capture time, then filename/size/mtime with a difference no greater than 24 hours and exactly a multiple of 15 minutes. A known mismatching hash does not fall back to a weaker match. Stat-only scans normally lack a hash, so metadata matches are best-effort; copy/collision verification always checks full content. Mark as imported records explicit selected groups without copying and without consuming sequence counters.

Under **Preferences → Import**, **Overnight shoots** controls the day boundary and which dates the folders and timeline use. **Card handling** controls what happens when you insert a card, automatic ejection and background notifications. Set **Drives** to **Automatic** to discover newly mounted cards.
When discovery and insertion handling are active, a scanned card has its own **Offer** or **Ignore** choice.
Ignoring a card suppresses automatic discovery. You can still import manually.
Shadowroom remembers the card by its filesystem ID when available, so the
setting survives a different mount point. Preferences shows the mounted name
or the last four characters of an unnamed card's ID. Without an ID, the volume
label identifies the card.

Settings keys are `ingest_on_insert`, `ingest_notify`, `ingest_library_root`, `ingest_folder_template`, `ingest_file_template`, `ingest_backup_roots`, `ingest_job_codes`, `ingest_day_start_hour`, `ingest_group_by_shoot_day`, `ingest_restart_day_sequence`, `ingest_collision`, `ingest_time_group_minutes`, `eject_after_ingest`, `ingest_include_videos`, `ingest_video_folder`, `export_video_folder`, `ingest_volumes`, and `ingest_presets` (preset name → `[folder_template,file_template]`). Existing settings gain serde defaults without losing unknown fields.

Eject is explicit unless `eject_after_ingest` was enabled. Linux uses `gio mount -e`; macOS uses `diskutil eject`. Only a discovered removable volume's mount root is eligible. A normal folder, including a test temp directory, returns unsupported without invoking either command. Busy/unavailable volume-manager failures are shown. No delete-from-card command exists.

## MCP tools and a folder test

All disk work is asynchronous. Scan, plan and history tools acknowledge queueing so GPUI never waits for filesystem or SQLite work; poll `ingest_status` for `scanning:false`, a non-null ready plan, progress and errors. `ingest_history` requests durable history; its result arrives in `ingest_status.history`. Scan item IDs are independent of catalog photo IDs. Status returns up to 100 scan items by default; `offset`/`limit` page them (limit ≤ 1000). Planning uses saved defaults plus the supplied options. Empty folder templates are supported.

Set `options.group_by_shoot_day` to `true` on `ingest_plan` to use `day_start_hour` for both the folder dates and the on-screen timeline. A plan override leaves saved preferences unchanged. Setting it to `false` restores calendar dates for both. In either mode, `day_start_hour` controls `{seq_day}` and the filename date follows the camera.

These are exact MCP `tools/call` payloads; use an existing **test-owned** source directory, and replace the example `/tmp/shadowroom-ingest-e2e` tree with one created under the checkout's `target/test-tmp` when /tmp capacity is limited. Do not start with default destinations during a test.

```json
{"name":"ingest_scan","arguments":{"path":"/tmp/shadowroom-ingest-e2e/card"}}
{"name":"ingest_status","arguments":{"offset":0,"limit":100}}
{"name":"ingest_plan","arguments":{"options":{"library_root":"/tmp/shadowroom-ingest-e2e/library","folder_template":"{YYYY}/{date}{_job}","file_template":"{date}_{time}_{seq_stored:5}","backup_roots":["/tmp/shadowroom-ingest-e2e/backup"],"job_code":"verification","selection":"all","include_videos":true,"video_folder":"","collision":"suffix","day_start_hour":3,"group_by_shoot_day":true}}}
{"name":"ingest_status","arguments":{}}
{"name":"ingest_start","arguments":{}}
{"name":"ingest_status","arguments":{}}
{"name":"ingest_history","arguments":{"limit":100}}
{"name":"ingest_status","arguments":{}}
{"name":"eject","arguments":{"path":"/tmp/shadowroom-ingest-e2e/card"}}
```

Poll after scan and plan before advancing; finalizing is not success. Poll after Start until `progress.phase` is `completed`, `failed`, or `cancelled`. Check `progress.destinations`, manifest hashes, and `history.records[].files[].destinations` to verify both outputs. Eject in this test must set `error` to an unsupported-folder message. While another source's job runs, `ingest_scan` scans read-only and `ingest_start` queues (`"queued":true`; `ingest_status.queue` lists waiting imports). `progress.source` names the job's source, `progress.source_missing` is true while a pulled card is awaited, `progress.failed_ids` lists failed scan group IDs and `progress.failed_sources` their source files, and `progress.completed_videos` counts the videos among `completed`. `ingest_status.outcome` is the shown card's last result, `ingest_status.elsewhere` the unfinished results kept for other cards, and `failed_tiles` the scan IDs marked Failed. `ingest_cancel` stops the running import only (the next queued import starts), `ingest_dequeue` removes one queued import and `ingest_clear_queue` all of them; `ingest_retry_failed` retries a card's failed photos (rescanning it when another card is shown, or from its latest failed History row). Extra controls:

```json
{"name":"ingest_pause","arguments":{}}
{"name":"ingest_resume","arguments":{}}
{"name":"ingest_cancel","arguments":{}}
{"name":"ingest_dequeue","arguments":{"path":"/media/me/CARD_B"}}
{"name":"ingest_clear_queue","arguments":{}}
{"name":"ingest_retry_failed","arguments":{"source":"/media/me/EOS_DIGITAL"}}
{"name":"ingest_mark_imported","arguments":{"ids":[0]}}
{"name":"ingest_plan","arguments":{"options":{"library_root":"/tmp/shadowroom-ingest-e2e/library","folder_template":"{date}","file_template":"{original}","selection":"picks","backup_roots":["/tmp/shadowroom-ingest-e2e/backup"]}}}
```

The legacy `import {path}` MCP tool remains index-in-place for compatibility and cull-first automation. Use it, then `library_list`/rating/flag tools, wait for saved decisions, and call `ingest_plan` with a cull selection. Ingest has no remote/PTP/MTP transport and no video playback. Preview disk-cache keys include source paths, so destination previews regenerate lazily when an existing key cannot be reused.
