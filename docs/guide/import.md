# Import a shoot

[User guide](README.md) · [Choose keepers](review.md) · [Troubleshooting](troubleshooting.md)

Import makes verified copies. If you already like where the files live, use **Ctrl+O** to open that folder in place and [start reviewing](review.md). On macOS use **Command** in place of **Ctrl**.

## Pick the source

- **One folder** — Press **Ctrl+I** and choose it. This works for an internal disk, a mounted drive or a download. To reuse a folder from Catalog, right-click it and choose **Import from This Folder…**.
- **Several folders** — Press **Ctrl+K**, find **Import from Multiple Folders…** and tick each folder. Double-click to browse. Your checks stay as you move between locations. Press **Ctrl+Enter** in the picker to scan them together. A subfolder included twice appears only once.
- **Camera card** — Press **Ctrl+Shift+I** or click a specific card under **Drives**. A card scan looks in `DCIM`, `PRIVATE` and `MP_ROOT`. To include files elsewhere, choose the folder instead.

Folder scans include subfolders. Leave the source connected while you review and copy. If you switch to another tab, **M** brings you back to Import with your checks intact.

![Import showing six checked photographs in two sessions, job code Alps, the copy destination and a backup](images/import.png)

## Choose what to copy

1. Choose **All media**, **Photos** or **Videos**. Choose **New** to hide previous imports, or **All** to include them. A RAW and its paired JPEG share one check and count as one photo.
2. Hover over a day or session on the left to see its photo and video counts. Click the row to check or uncheck that session. A dash means some items are checked. Open **Gap** and choose a longer interval if one shoot has been split into several.
3. Use the arrows to look around. **Space** or a tile's checkbox changes whether it will be copied. The outline alone just shows your position. **Enter** or a double-click opens a preview. Press **Z** to check focus, drag to pan and **Esc** to return.

**Import only copies checked items in the current filter.** Hidden items remember their checks. To copy photos and videos together, switch back to **All media** and check that **Options** allows videos. Check the count and size on the Import button.

## Preview a video

Choose **Videos**, then double-click a clip or press **Enter**. A camera thumbnail (`.THM`) can appear in the grid. Starting in 0.2.9, Linux can also show a still from the clip when a compatible FFmpeg is installed.

To watch the clip with sound, choose **Open in Player** or press **P** in the video preview. The system player opens the **original clip**. Close the player when you're done and return to Shadowroom. Opening a clip doesn't check it or start an import. **P** in photo Review means Pick.

If there's no picture, you can still open the clip in the player or copy it. See [missing video previews](troubleshooting.md#the-video-has-no-picture).

## Name the shoot

For a first import, use the example on the right to confirm exactly where a picture will go. Set **Library folder** outside every source folder. For a second verified copy, choose **+ Add backup folder…** on another disk.

To follow the Alps example, open **Naming & destinations…** in Import or go to **Preferences → Import**. Use these values, then choose **Apply & Close**.

| Field | Example | Effect |
| --- | --- | --- |
| Library folder | `/home/alex/Pictures` | Use your own Pictures folder here. |
| Subfolder template | `{job}` | Create one folder per job code. |
| Filename template | `{original}` | Keep the camera filename and extension. |

Press **J**, type `Alps` and press **Enter**. The example should end in `Pictures/Alps/IMG_2101.JPG` for a file named `IMG_2101.JPG`. Triple-click to replace the whole job code. The field clears when you start or queue a job.

For numbered files, try `{job}-{seq_day:4}`. **Daily numbering → Continue** counts earlier imports that day, including videos. **Start at 1** begins each capture day at `0001` for this import. **Day begins** changes when the counter resets. Dates in names still use the calendar date. [See all naming options](../INGEST.md#daily-numbering).

## Copy and verify

Choose **Import** or press **Ctrl+Enter** from the Import view. Shadowroom reads the copies back and checks them against the source. A conflicting name gets a suffix or is skipped, depending on **Options**. Existing files are never overwritten.

![The same six photos with Verified marks, a completed import, Reveal and Cull Imported Photos](images/verified.png)

- **Reveal** opens the destination. Check the files and any backup before reusing a card.
- **Cull Imported Photos** opens the imported photos for [review](review.md).
- **History** lists previous jobs. Expand one and choose **Show Manifest** to find the exact paths and verification results.
- If something failed, choose **Details**, fix the problem, then **Retry Failed**. Leave the original files in place. [Resume after a missing card or failed copy](troubleshooting.md#the-import-stopped).

## Correct an import

**Already moved the shoot into the right folder?** If it's under the same library folder and the media filenames are unchanged, scan the source again. When a recorded copy is missing, Shadowroom looks for a matching name and verifies the file contents, including a paired JPEG. Wait for the scan to finish before deciding whether to copy again.

**Want a second copy under a different job code?** Choose **All**, check the items again and enter the new code. Check that the template uses the code and **Example** shows a different path. The previous copies remain in place. If you end up with two sets, [compare them before removing extras](duplicates.md).

**Only need to record that you handled the files elsewhere?** Use **Mark selected as imported…**. This changes how those items appear on the next scan. It makes no copy or backup.

[Next → Review and export](review.md) · [Detailed import reference](../INGEST.md)
