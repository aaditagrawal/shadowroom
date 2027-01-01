# Import a shoot

[User guide](README.md) · [Choose keepers](review.md) · [Troubleshooting](troubleshooting.md)

Import makes verified copies. If you already like where the files live, use **Ctrl+O** to open that folder in place and [start reviewing](review.md). On macOS use **Command** in place of **Ctrl**.

## Pick the source

- **One folder.** Press **Ctrl+I** and choose it. This works for an internal disk, a mounted drive or a download. To reuse a folder from Catalog, right-click it and choose **Import from This Folder…**.
- **Several folders.** Press **Ctrl+K**, find **Import from Multiple Folders…** and tick each folder. Double-click to browse. Your checks stay as you move between locations. Press **Ctrl+Enter** in the picker to scan them together. A subfolder included twice appears only once.
- **Camera card.** Press **Ctrl+Shift+I** or click a specific card under **Drives**. A card scan looks in `DCIM`, `PRIVATE`, `MP_ROOT` and `AVCHD`. This includes camcorder clips in `AVCHD/BDMV/STREAM` and `PRIVATE/AVCHD/BDMV/STREAM`. To include files elsewhere, choose the folder instead.

Folder scans include subfolders. Leave the source connected while you review and copy. If you switch to another tab, **M** brings you back to Import with your checks intact.

![Import with three highlighted photos, all six checked, job code Alps, a library and a backup](images/import.png)

## Decide what happens when you insert a card

Open **Preferences → Import → Card handling**. Set **Drives** to **Automatic** to detect newly mounted cards, or **Manual** if you prefer to choose each source yourself. **On card insertion** controls what to do when a card is detected.

With **Automatic** active and **On card insertion** set to a mode other than **Ignore**, scan a card and look for its name under **Card handling**. Choose **Offer** to let Shadowroom detect this card or **Ignore** to skip only this card next time. You can still choose an ignored card manually. To change your mind, scan it manually and choose **Offer**. Select **Apply & Close** to save your choices.

On Linux a card can have a filesystem ID (UUID). It lets Shadowroom remember the same card even if its mount point changes. An unnamed card may show just the last four characters of that ID. When the ID is unavailable, Shadowroom uses the volume label instead.

## Choose what to copy

1. Choose **All media**, **Photos** or **Videos**. Choose **New** to hide previous imports, or **All** to include them. A RAW and its paired JPEG share one check and count as one photo.
2. Hover over a day or session on the left to see its photo and video counts. Click the row to check or uncheck that session. A dash means some items are checked. Open **Gap** and choose a longer interval if one shoot has been split into several.
3. Use the **− / +** slider at the bottom to resize thumbnails. Drag the knob, press **Ctrl+plus** or **Ctrl+minus**, or hold **Ctrl** and scroll over the pictures. Catalog and Import share the size and remember it next time.
4. Click a photo or move with the arrow keys. **Enter** or a double-click opens the preview. The **Properties** panel on the right shows the file details and any camera settings recorded with the photo. Use **I** to hide or show it. It starts closed in a narrow window. Press **Z** to check focus, drag to pan and **Esc** to return.

**Import only copies checked items in the current filter.** Hidden items remember their checks. To copy photos and videos together, switch back to **All media** and check that **Options** allows videos. Check the count and size on the Import button.

## Check or skip a range

Suppose you want to skip the first three photos in the illustration. All six are checked, so starting the import now would copy six photos.

1. Click the first picture. Hold **Shift** and click the third picture, or press **Shift+Right** twice. Three frames are highlighted. The checkboxes stay as they were.
2. Press **Space**, click a checkbox in the highlight, or choose **Toggle 3 selected**. The first three checks clear. If a range contains both checked and unchecked items, the first press checks them all and the next clears them all.
3. Press **Esc** to leave just the current photo highlighted. Check that the footer says **3 of 6 checked** before you copy.

Use **Shift+Up** and **Shift+Down** to extend or shorten the range by a row. **Ctrl+click** toggles one check. **Shift+click on a checkbox** applies the first photo’s check to the range immediately. To select a range before changing any checks, click the pictures themselves.

## Check a card for duplicates before importing

Suppose someone copied a shoot onto a second SD card and renamed the files. The normal **New** filter uses import history and metadata to keep scanning quick. **Deep Check** reads the photos to find identical copies even when names, folders or cards have changed.

1. Connect your library drives. In **Import**, choose the card or folder and wait for the ordinary scan to finish. Choose **Deep Check** or press **D** in the grid.
2. Leave the source connected. The check reads **every photo** in the scan, including unchecked photos and photos hidden by a filter. It skips videos. **Back to Import** lets you browse while it runs. Choose **Checking…** to see progress or **Cancel Check** to stop.
3. Review the paths under **Exact**. Shadowroom found the same bytes in a separate, readable copy from a past import or the local catalog. For a pair, both photos must match. Any sidecars on the source must match too.
4. A **Review** row means a full copy couldn't be verified. Read the reason under the filename. Click the row or press **Enter** to find it in **All media**. Check the photo if you still need a copy. Press **D** to return to the report.
5. Choose **Uncheck 6 Matches** in this example or press **U** to leave all exact matches out of this import. The button shows how many checks it will remove, including hidden ones. **Undo** or **Ctrl+Z** restores those checks. Press **Esc** to return to the grid, then check the total on **Import**.

![Deep Check matching six renamed photographs on a second card to their local copies](images/deep-check.png)

**New updates as soon as the check finishes.** In this example six renamed copies disappear from **New**. If the quick scan already recognized some, each match still counts only once. The timeline, file size and import plan follow the current filter. **All** lets you see the matches again with their previous checks unless you chose to uncheck them. A **Review** result by itself never hides an item.

Deep Check does not delete, copy or mark files as imported. If a drive was disconnected or files changed, reconnect it and choose **Check Again**. Rescan the source if its contents changed. Keep the card until you have verified your copies and backups. To clean up files already in your library, use [Scan for Duplicates](duplicates.md#scan-one-folder).

### What are skipped library paths?

Earlier versions called these paths **unavailable in library**. Shadowroom looked for a copy at a location in your catalog or import history and couldn't verify it. A photo can be safe in a new folder even if its old path is missing.

Here we moved two library files before checking the same six photos. **4 exact** and **2 to review** describe photos on the card. **2 skipped library paths** describes places Shadowroom looked for copies. Keep those counts separate. One source photo can have several recorded copies.

![Deep Check shows four exact matches, two photos to review and a button to view two skipped library paths](images/deep-check-summary.png)

Choose **View 2 skipped library paths** or press **V** in the results. Each row shows the affected path, what went wrong and whether the location came from **Catalog**, **Import history** or both. Click **Copy Path** to check a location in your file manager. You can also use the arrow keys and **Ctrl+C**. Press **Esc** to return to the photo results.

![The skipped paths list identifies IMG_2105.JPG and IMG_2106.JPG and shows where Shadowroom looked for each one](images/skipped-paths.png)

If you see **Path not found**, check for a moved folder or disconnected disk. For **Permission denied**, check that your account can open the file. After reconnecting the drive or restoring access, choose **Check Again**. In this example, putting both files back and checking again brought the exact count back to six. Opening the list leaves your import checks alone.

## Preview a video

Choose **Videos**, then double-click a clip or press **Enter**. A camera thumbnail (`.THM`) can appear in the grid. Starting in 0.2.9, Linux can also show a still from the clip when a compatible FFmpeg is installed.

To watch the clip with sound, choose **Open in Player** or press **P** in the video preview. The system player opens the **original clip**. Close the player when you're done and return to Shadowroom. Opening a clip doesn't check it or start an import. **P** in photo Review means Pick.

If there's no picture, you can still open the clip in the player or copy it. See [missing video previews](troubleshooting.md#the-video-has-no-picture).

## Name the shoot

For a first import, use the example on the right to confirm exactly where a picture will go. Set **Library folder** outside every source folder. For a second verified copy, choose **+ Add backup folder…** on another disk.

To follow the Alps example, press **Ctrl+,** in Import or click **Naming & destinations…**. Both open **Preferences → Import**. You can use the shortcut even while previewing a photo or typing a job code. Use these values, then choose **Apply & Close**.

| Field | Example | Effect |
| --- | --- | --- |
| Library folder | `/home/alex/Pictures` | Use your own Pictures folder here. |
| Subfolder template | `{job}` | Create one folder per job code. |
| Filename template | `{original}` | Keep the camera filename and extension. |

Press **J**, type `Alps` and press **Enter**. The example should end in `Pictures/Alps/IMG_2101.JPG` for a file named `IMG_2101.JPG`. Triple-click to replace the whole job code. The field clears when you start or queue a job.

For numbered files, try `{job}-{seq_day:4}`. **Daily numbering → Continue** counts earlier imports that day, including videos. **Start at 1** begins each shoot day at `0001` for this import. **Day begins** changes when the counter resets. [See all naming options](../INGEST.md#daily-numbering).

## Keep an overnight shoot together

Press **Ctrl+,** in Import or search for **Folder and Timeline Dates** with **Ctrl+K**. Choose **Shoot day**, set **Day begins** to the hour you want and choose **Apply & Close**. Check the destination example and the day headings beside the thumbnails before you copy.

With **03:00** selected, a photo taken at **00:15 on January 1** goes into the **December 31** folder and appears under December 31 in the timeline. At **03:00** the new day starts. The filename can still say January 1. For example, `{date}_{time}` gives `2027-01-01_001500.JPG` inside `2026/2026-12-31/` with the default folders.

**Capture date** is the default. It keeps both the folder and the timeline on January 1. Both choices preserve the camera time, metadata and existing files. **Gap** splits sessions within each day. It never changes a destination.

## Copy and verify

Choose **Import** or press **Ctrl+Enter** from the Import view. Shadowroom reads the copies back and checks them against the source. A conflicting name gets a suffix or is skipped, depending on **Options**. Existing files are never overwritten.

![The same six photos with Verified marks, a completed import, Reveal and Cull Imported Photos](images/verified.png)

- **Reveal** opens the destination. Check the files and any backup before reusing a card.
- **Cull Imported Photos** opens the verified photos from this job for [review](review.md). Earlier shoots in the same folder stay out of the view. This also works when a job spans several dates or sends videos to a different folder. A video-only job has no photos to cull.
- **History** lists previous jobs. Use **↑** and **↓**, **Page Up** and **Page Down**, or **Home** and **End** to move through them. Expand a job and scroll over its errors to read them without moving the job list. **Show Manifest** reveals the report with the exact paths and verification results in your file manager. Press **Esc** to return to the same checked photos.
- If something failed, choose **Details**, fix the problem, then **Retry Failed**. Leave the original files in place. [Resume after a missing card or failed copy](troubleshooting.md#the-import-stopped).

Look for the **Imported photos** chip in Catalog. While it's there, **Ctrl+A** selects only the visible photos from this import. Choose the **×** on that chip to clear the limit, or open a folder to switch to it. After restarting, check the folder and the pick count before exporting.

## Correct an import

**Already moved the shoot into the right folder?** If it's under the same library folder and the media filenames are unchanged, scan the source again. When a recorded copy is missing, Shadowroom looks for a matching name and verifies the file contents, including a paired JPEG. Wait for the scan to finish before deciding whether to copy again.

**Want a second copy under a different job code?** Choose **All**, check the items again and enter the new code. Check that the template uses the code and **Example** shows a different path. The previous copies remain in place. If you end up with two sets, [compare them before removing extras](duplicates.md).

**Only need to record that you handled the files elsewhere?** Use **Mark selected as imported…**. This changes how those items appear on the next scan. It makes no copy or backup.

[Next → Review and export](review.md) · [Detailed import reference](../INGEST.md)
