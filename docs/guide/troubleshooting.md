# Troubleshooting

[User guide](README.md) · [Installation](install.md) · [Import](import.md) · [Review and export](review.md) · [Duplicates](duplicates.md)

[Installation](#fedora-cant-find-the-package-or-update) · [Missing photos](#a-folder-or-drive-is-missing) · [Photo previews](#a-photo-has-no-preview) · [Video](#the-video-has-no-picture) · [Copy failed](#the-import-stopped) · [Export](#the-export-count-is-wrong) · [Recovery](#some-ratings-didnt-save)

## Fedora can't find the package or update

1. Check `rpm -E %fedora` and `uname -m`. The COPR builds cover Fedora 43, 44 and 45 on x86_64.
2. Follow the [Fedora install steps](install.md#fedora) to enable `aaditagrawal/apps`. The earlier `aaditagrawal/shadowroom` repository won't give you new releases.
3. Look for your Fedora version on the [COPR builds page](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/builds/). Wait for its build to succeed, then run `sudo dnf --refresh upgrade shadowroom`. Run `rpm -q shadowroom` to check the result.
4. Quit any running copy with **Ctrl+Q** and start `/usr/bin/shadowroom`. If that fixes it, update the shortcut that was opening an older copy.

## The app won't open

On Linux, start the app from Terminal so you can see the error. If the AppImage can't mount, use the [Linux archive](install.md#linux-archive). Check that you have a working Vulkan driver and are running in your graphical session. On a Mac, check the [Apple silicon and signing notes](install.md#macos).

## A folder or drive is missing

- Internal disks on Linux stay out of **Drives**. Use **Ctrl+O** to review a folder in place or **Ctrl+I** to copy from it. On macOS use **Command** for **Ctrl**.
- For an external disk, open it in the file manager first. After it mounts, switch back to Shadowroom and give it a moment to rescan. If you moved a folder outside the library, open the new location with **Ctrl+O**.
- If a card scan misses a folder, choose **Import from Folder…**. Card scans look in the camera folders only. If tiles are missing, switch to **All media** and **All**.

## A photo has no preview

Open the photo in **Review** and read the message. Check that the original and any paired JPEG open from the file manager. After reconnecting a drive, select the photo and choose **Ctrl+K → Retry Preview**. On macOS use **Command+K**.

- **HEIC or HEIF on Fedora.** If you see **No decoding plugin installed** or **11/6003**, the system decoder can't read that format. Quit Shadowroom and try the [AppImage](install.md#appimage) or [Linux archive](install.md#linux-archive). Both include an HEVC decoder. Open the same folder with **Ctrl+O**. You can leave the RPM installed.
- **Not enough memory at 100%.** Open **Ctrl+K → Preview Memory Budget…**, choose a larger budget if your computer has room, then choose **Retry Preview**. You can keep reviewing at **Fit** if the smaller preview is available.
- **RAW looks different from another editor.** Shadowroom uses a paired photo or the camera's embedded JPEG when available, even at 100%. A RAW without a usable preview needs a compatible sensor decoder. [Supported media](../MEDIA.md)

## The video has no picture

In **Import → Videos**, double-click a clip. Choose **Open in Player** or press **P**. If the player won't open, try the original file in your file manager and set a default video player there.

On Linux, Shadowroom can show a still for supported local clips. If your Fedora setup skipped optional packages, install the system decoder and reopen the app.

```sh
sudo dnf install /usr/bin/ffmpeg
```

Choose **Retry** in the preview if the source is available again. The clip's codec, a damaged file, a network mount or an unusually large frame can prevent a still from loading. macOS uses a camera thumbnail when present. You can still copy a video without a preview.

## Import is disabled or includes the wrong files

Hover over the Import button for the reason. Wait for scanning to finish, check at least one item, and confirm there's enough space at **every** destination. Keep library, video and backup folders outside all the selected sources.

Check **All media** and **All**. A previously imported item starts unchecked. **Options** may also exclude videos, Rejects or pictures below a rating. Check the example path before starting. [Correct a job code or a moved shoot](import.md#correct-an-import)

## The import stopped

1. Leave the source intact. If a card came out, put the same card back and wait for the job to resume.
2. Open **Details**. Check the source, free space and write access at each copy destination, including backups. Reconnect a missing disk.
3. Choose **Retry Failed** to retry the failed items or **Import Remaining** after a cancellation. Already verified copies stay in place.
4. Under **History**, open the job and choose **Show Manifest**. Check the listed files and backups before reusing the card.

## I found duplicates but can't remove them

Finish the scan and check that you are still viewing the scanned folder. Wait for any import or pending saves. If files changed, scan again. The bulk command handles exact copies, including matching companion media. Separate edits can protect a copy from automatic cleanup. If the drive doesn't support system Trash, choose **In-app** to hide photos without moving files. [Cleanup and recovery steps](duplicates.md)

## The export count is wrong

The top button counts **Picks in this view**. A star rating by itself doesn't count. Press **P** on the frames you want, then check the active folder, filters and any selection under review. Use **Ctrl+K → Export All Catalog Picks…** only if you want every Pick in the catalog.

To copy individual photos without changing their flags, right-click one and choose **Export Photo…**. **Ctrl+E** copies the current photo or selection, including selected Rejects. Check the selection count before confirming.

One photo can produce several files. For example, a photo and its XMP sidecar count as one photo and two files. Check `shadowroom-selection-manifest.json` for a selection or `shadowroom-picks-manifest.json` for Picks. If that name was already in use, look for the newest numbered manifest.

For a failed export, choose a folder outside the library and source folders. Check the manifest before retrying. [Export steps](review.md#export-the-photos)

## Some ratings didn't save

If you see a save failure, keep the app open, check free space and write access, then use **Ctrl+K → Retry Unsaved Decisions**. Wait for the save before quitting. If a disk was disconnected, reconnect it. Shadowroom can recover pending changes on the next launch. Keep its catalog and recovery files in place.

If ratings are present in Shadowroom but missing from another editor, use **Export XMP Sidecars…**. Shadowroom avoids overwriting other editors' sidecars and writing to removable media. [How sidecars work](../LIBRARY.md#decisions-in-xmp-sidecars) · [Save recovery](../RECOVERY.md)

## Report a problem

Include your Shadowroom version, operating system, how you installed it, the steps that led to the problem and the exact error. For a missing preview, include the camera model and file type. Remove private file paths, photo thumbnails and client names before posting to the [issue tracker](https://github.com/aaditagrawal/shadowroom/issues).
