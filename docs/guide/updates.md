# Shadowroom 0.2.27

**Import clips from older camcorders.** [Import from Card](import.md#pick-the-source) finds `.MTS` clips in `AVCHD/BDMV/STREAM` even on cards with no `DCIM` folder. Choose **Videos** to copy just the clips.

**Check properties before copying.** Double-click a photo in [Import](import.md#choose-what-to-copy) or press **Enter**. The panel on the right shows file details and available camera settings as you step through the shoot. Press **I** to hide or show it.

## Shadowroom 0.2.26

**See sharp previews sooner on Linux.** The AppImage and the Linux archive prepare large JPEGs and TIFFs faster and use less CPU while you browse. 16-bit TIFFs and TIFFs with a color profile gain the most. Your photos look the same. This needs a computer with AVX2, which most made since 2015 have. Older ones keep working at the previous speed.

**Leave Shadowroom open.** On every system, it now waits for changes to drives, folders and themes instead of checking for them all the time.

**Check a card with less reading.** [Deep Check](import.md#check-a-card-for-duplicates-before-importing) still opens every photo on the card. It now reads a photo in full only when the library or an earlier import has a file of the same size.

## Shadowroom 0.2.25

**Move from burst to burst.** With automatic advance on, **Shift+P** in [Review](review.md#make-a-first-pass) picks the current shot, rejects the undecided frames beside it and opens the next burst that still needs a decision. Holding the keys decides one burst. Compare and selections of two or more photos stay where they are. Press **Shift+A** to turn automatic advance off.

**Undo with a click.** The curved arrow after **Reset** in the bottom bar does what **Ctrl+Z** does. Hover over it to see what it takes back. In a narrow window the arrow can hide, and **Ctrl+Z** still works.

**Tell matching folders apart.** When two folders share a name, search with **Ctrl+K** adds the parent folder, such as **in Card A**.

**See how many bursts are left.** **Unresolved bursts** in the sidebar now counts bursts instead of the photos in them. Rating stars also appear on Linux systems without a symbol font.

## Shadowroom 0.2.24

**Keep a late shoot together.** In Import, press **Ctrl+,** and choose **Shoot day** under **Folder and timeline dates**. If your day begins at 03:00, a 00:15 photo goes into the previous day’s folder and appears with that day in the timeline. Filename dates and camera metadata stay as shot. **Capture date** remains the default. [Set up an overnight shoot](import.md#keep-an-overnight-shoot-together).

**Open settings without losing your place.** **Ctrl+,** (**Cmd+,** on Mac) now opens Import settings from the grid, a preview or the Job code field. Press it again to close. Your checks, zoom and cursor position stay in place.

## Shadowroom 0.2.23

**Find the right frame sooner.** When you open a folder of large JPEGs in [Catalog](review.md#find-your-place-while-scrolling), the camera's small preview can appear first. The sharper thumbnail replaces it as it loads. Grouping and the histogram use the decoded photo.

**Check focus across a burst.** Zoom to 100% in [Review](review.md), step forward, then step back. Shadowroom keeps the previous full-size photo available when memory allows. **Survey** can show a group sooner by using thumbnails that already cover their cells. Larger cells and focus peaking still request sharper previews.

**Inspect a photo before importing.** When you pause on a local JPEG in the [Import grid](import.md), Shadowroom can prepare the larger preview before you press **Enter**. Open **History** and scroll through a long list of errors without changing the photos you checked.

**Export a batch.** Shadowroom can finish writing several files at once. It still checks each copy against its source and waits for the export to finish when you quit.

**Undo in a filtered view.** When a photo disappears after a flag or rating change, Undo brings it back and restores the active photo. In Compare, the next rating goes to the highlighted side.

## Shadowroom 0.2.22

**Review just this import.** Choose **Cull Imported Photos** to see the photos from the job you just finished, even when a video went to another folder. The **Imported photos** chip shows when the view is limited. Clear it to see the rest of the library. [Copy and verify](import.md#copy-and-verify).

**Check a long list.** In the built-in folder chooser, press **Tab** to leave the path field. Use **Home**, **End**, **Page Up** and **Page Down** to move through folders. The same keys scroll long lists of paths in a Trash confirmation. **Escape** still cancels.

**Spend less time waiting for previews.** [Batch Rename](review.md#rename-a-shoot) finds the next free name sooner. Press **Alt+End** in the preview to check the final name, even in a batch of thousands. Import History opens faster on large catalogs, and background grouping uses less CPU while you're in Review.

## Shadowroom 0.2.21

**Compare the two photos you choose.** Click one photo, **Ctrl+click** the other and press **C**. The first stays on the left. From one photo in Review, press **C** and choose a match in the filmstrip. **Swap Sides** exchanges them. [Compare photos and rate one at a time](review.md#check-focus-and-compare-near-misses).

**Keep decisions in scope.** **Shift+P** in Review skips burst members outside your view. Large batches ask for confirmation and cancel if the selected photos change. [Make a first pass](review.md#make-a-first-pass).

**Check the export folder.** When you type a path into the built-in chooser, the button now names that destination.

## Shadowroom 0.2.20

**Export without marking Picks.** Right-click a photo and choose **Export Photo…**. To copy several, select them and press **Ctrl+E** or choose **Export Selection…** from their right-click menu. **Ctrl+Shift+E** still copies the Picks in this view. [Check the export scope and files](review.md#export-the-photos).

## Shadowroom 0.2.19

**Find the person who blinked.** Hover over a numbered face in [Culling → Eyes](review.md#spot-blinks-without-hiding-photos) to outline that person on the photo.

**Check just the shots you chose.** Select photos in Catalog or the Review filmstrip and check the count on [Auto-reject closed eyes](review.md#auto-reject-blinks-in-a-selection). Picks stay safe. **Ctrl+Z** undoes the whole batch.

## Shadowroom 0.2.18

**Find blink badges with the other eye controls.** Open [Culling → Eyes](review.md#spot-blinks-without-hiding-photos) in the right panel. **Closed-eye badges** and the count now sit beside the eye check and sensitivity controls. Press **Ctrl+K** and choose **Toggle Closed-Eye Badges** to keep the panel closed.

## Shadowroom 0.2.17

**Stay in your shoot.** Choose **Picks** or **Unreviewed**, then **All photos** to see everything in the same folder. To leave the folder, click **×** beside its name above the grid.

**See one camera at a time.** Open [Smart filters → Camera](review.md#browse-one-folder-or-camera) and choose a model. Choose it again to remove the filter.

**Check for blinks while browsing.** Choose [Closed-eye badges](review.md#spot-blinks-without-hiding-photos) to mark possible blinks while keeping the surrounding frames visible.

**Find your place.** As you scroll, the [Catalog counter and brackets](review.md#find-your-place-while-scrolling) follow the visible rows. The colored marker stays on the selected photo.

## Shadowroom 0.2.16

**Preview batch renames faster.** Select photos in Catalog and press **Shift+F2**. Try `{date}` to group photos by day. The preview now spends less time finding available numbers when many photos share a date. Paired files and sidecars still follow the photo.

**Check one folder for duplicates.** Right-click a folder and choose [Scan for Duplicates](duplicates.md#scan-one-folder). Shadowroom now loads just the photos in that scan, which saves time when the rest of your catalog is large.

**Check sharpness in Review.** Press **F** to toggle [focus peaking](review.md#check-focus-and-compare-near-misses). The same highlights now take less time to draw on large photos.

## Shadowroom 0.2.15

**Find new photos sooner.** Import scans large folders and camera cards faster on Fedora, including shoots with JPEGs that have no EXIF data. Use **New** to hide photos recognized from past imports. **All** brings them back.

If you renamed files or copied them to another card, wait for the scan to finish and press **D** for [Deep Check](import.md#check-a-card-for-duplicates-before-importing). It compares the photos themselves. You can still browse the grid while it runs.

## Shadowroom 0.2.14

**See why Deep Check skipped a path.** Press **V** in the results to see which library files couldn't be verified and why. Copy a path to check it in your file manager. Press **Esc** to get back to your matches. This list leaves your import checks alone.

**Missing HEIC previews on Fedora?** The [photo preview guide](troubleshooting.md#a-photo-has-no-preview) shows which Linux packages include an HEVC decoder and how to retry a large photo after changing the memory budget.

## Shadowroom 0.2.13

**Move batches to OS Trash faster on Linux.** Shadowroom saves several restore paths at once and moves the files one at a time. Cleanup stops if the photo you chose to keep disappears or a restore record changes.

**Clean up one shoot.** Right-click its folder, choose **Scan for Duplicates**, then **Trash Duplicate Copies**. Review the count and destination before confirming. To restore files from OS Trash, press **Ctrl+K** and choose **Open System Trash**. For in-app Trash, **Ctrl+Z** restores the whole batch.

## Shadowroom 0.2.12

**Skip duplicates on a second card.** Once Deep Check finishes, **New** excludes exact copies. The timeline and planned import update together. Choose **All** to see every item again.

**Select a range in Import.** Click one photo and Shift-click another, or hold Shift and press the arrows. **Space** changes the checks for that range. **Esc** collapses the selection.

**Resize thumbnails.** Catalog and Import share a slider. Drag it, use the − and + buttons, or hold Ctrl and scroll over the grid.

**Look ahead in the filmstrip.** Scroll the strip in Review, Compare or Survey to browse without changing the current photo. Shift+scroll steps through photos directly.

**Check focus as you step through a burst.** In Review, press **Z** to zoom to 100% and use the arrow keys to move between frames. Shadowroom now gives the selected photo and your pinned reference priority over nearby photos, so a sharp preview it already loaded is less likely to turn blurry while you move. The memory limit stays the same.

## Shadowroom 0.2.11

**Scan JPEGs faster.** If you import pictures that lost their camera details during editing or sharing, Shadowroom spends less time looking for that information. This also helps with RAW+JPEG pairs. The improvement is automatic.

**New to Import?** Press **F1** and choose **Open User Guide** to learn how to import from a folder, check for duplicates and choose what to copy.

## Shadowroom 0.2.10

**Check a card before copying it.** In Import, choose **Deep Check** to compare every photo with earlier imports and the local catalog. It works across different folders and filenames. Review the matches before unchecking them. Nothing is deleted, and a normal scan stays quick.

**See what's behind a thumbnail.** Catalog shows JPEG, RAW, RAW+JPEG and other formats on the pictures. For new copies, head to the Import tab. Use Ctrl+O to work in an existing folder.

**Decide which cards to offer.** Open Preferences → Import → Card handling. Drives controls automatic discovery. A scanned card has its own Offer or Ignore choice, saved separately for each card.

**Practice without changing your photos.** Press F1 and choose Open User Guide. Try P, X and the number keys on six sample photos. Search the guide with Ctrl+F or click an illustration to enlarge it. The guide works offline.

**Reopen these notes.** Press Ctrl+K and search for What's New. On a Mac, use Command instead of Ctrl.

## Shadowroom 0.2.9

**Preview a movie before importing.** Filter Import to Videos and double-click a clip. On Linux, supported videos show a still even when the camera didn't make a thumbnail. Press P or choose Open in Player to watch the original. This also works on macOS.

**Missing a preview on Fedora?** If optional packages were disabled when you installed Shadowroom, install FFmpeg. Some camera codecs still need a separate player.

```sh
sudo dnf install /usr/bin/ffmpeg
```

## Shadowroom 0.2.8

**Clean up one folder.** Select it in Catalog, then scan for duplicates. Review each exact set and use Trash Duplicate Copies to keep a copy from each group. Check the count and Trash destination before confirming. Photos that look alike but have different bytes are separate.

**Moved a previous import?** If you moved a copy within your library and kept its filename, Import can verify it and keep it out of New. Use Deep Check for renamed files.

## Shadowroom 0.2.7

**Start reviewing sooner.** Larger folders open faster. You can browse the first photos while the rest of a card is still being scanned. Fedora uses accelerated JPEG previews where supported. Export still copies your originals.
