# Review, compare and export photos

[User guide](README.md) · [Import a shoot](import.md) · [Duplicates and Trash](duplicates.md)

Start in **Catalog**. On a Mac, use **Command** wherever you see **Ctrl**.

## Browse one folder or camera

1. Choose a shoot under **Folders**. Click **Unreviewed** for a first pass or **Picks** to see your keepers.
2. Open **Smart filters → Camera**. Choose the model you want. The numbers beside the models count photos in the folder, including its subfolders when you select a parent. **Unknown camera** groups photos with no recorded model.
3. Choose the same model again or click **×** beside its name above the grid to remove just the camera filter. Your other filters stay in place.
4. Choose **All photos** to see the whole shoot again. The folder stays selected. Click **×** beside the folder name to leave it. **Ctrl+K → Clear All Filters** returns to the entire library in one step.

To do this with the keyboard, press **F6** until the sidebar has focus. Use **Up** and **Down** to move, **Enter** to open a row and **Esc** to return to the photos.

## Find your place while scrolling

In Catalog, **441–488 / 905** means photos 441 through 488 are on screen out of 905 in this view. The brackets on the thin bar below follow the visible rows. The colored marker stays on the selected photo. Click the marker to bring that photo back into view, or click elsewhere on the bar to jump there.

When you select several photos, the bar shows how many you selected. The brackets still track the grid. In Review the counter follows the photo you are viewing.

## Spot blinks without hiding photos

1. Open **Culling** in the right panel. If the panel is hidden, press **I**.
2. Under **Eyes**, turn on **Closed-eye badges**. Shadowroom checks the local photos in this view and marks possible blinks. Keep scrolling to compare marked shots with their neighbors.
3. The number beside the checkbox counts marked photos in the current view. Hover over it to see how many photos have been checked. Turn the badges off to hide the symbols. Your results, selection and ratings stay intact.

With the panel closed, press **Ctrl+K**, type **Toggle Closed-Eye Badges** and press **Enter**.

Open a group photo in **Review**. Under **Culling → Eyes**, hover over **Face 1**, **Face 2** or another result to outline that person on the photo. Move the pointer off the row to clear the outline. If you are zoomed in, return to Fit to see everyone.

**L** marks only the clearest blinks. **H** also catches squints. Turn on **Preferences → Culling → Eye detection → Automatic** to check new photos in the background.

## Auto-reject blinks in a selection

1. In **Catalog** or the **Review** filmstrip, click the first photo and **Shift+click** the last. Use **Ctrl+click** to add or remove individual photos. You can also press **Enter** on a Catalog selection to review just those frames.
2. In **Culling → Eyes**, check the number beside **Auto-reject closed eyes**. For example, **11 selected** limits the action to those 11 photos. With the panel hidden, press **Ctrl+K** and choose **Auto-Reject Closed Eyes in Selection**.
3. Shadowroom checks any missing results. You can keep browsing while it works. A pick stays a pick, even if someone blinked. Press **Ctrl+Z** once to undo the batch. No files are deleted.

**Nothing rejected?** The default **Better frame** rule needs a better shot from the same burst in your selection. It does nothing with grouping off. To flag every undecided blink, choose **Preferences → Culling → Auto-reject → Always** and run the action again.

If the button has no selected count, it applies to the current view. Check your folder and filters before using it. [How detection works](../CLOSED_EYES.md)

## Rename a shoot

1. Select the photos in **Catalog** and press **Shift+F2**. In **Review**, this opens the current photo. Plain **F2** renames the folder.
2. Choose a preset or type a filename template. For example, enter `{job}-{seq_session:4}` and the job code `Finals` for names like `Finals-0001.JPG`. Shadowroom keeps the original extension and keeps a RAW, its JPEG and their sidecars together.
3. Check the old and new names in **Preview**. Use **Page Down** and **Page Up** to read the list. **Alt+End** jumps to the last name and **Alt+Home** returns to the first. If a name is taken, check the extra number on the end.
4. Press **Enter** once the preview is ready to rename the files on disk, or **Escape** to leave them untouched. To reverse the batch, press **Ctrl+Z** before making another decision.

## Choose the frames to review

The label at the bottom left of a Catalog thumbnail tells you which files it represents. **JPEG** and **RAW** are single files. **RAW+JPEG** or **RAW+HEIF** means a pair that shares one rating and flag. Check **Info** for the exact camera format. The count at the bottom right is the frame's position within a burst or duplicate set.

To fit more photos on screen, drag the slider at the bottom toward **−**. For larger pictures, drag toward **+**. **Ctrl+scroll** over the grid or **Ctrl+plus** and **Ctrl+minus** do the same thing. This size carries over to Import. Zoom inside an individual photo stays separate.

- **A whole shoot.** Double-click a photo to start there. Move between frames with the left and right arrow keys.
- **Just a handful.** Ctrl-click individual pictures or Shift-click the ends of a range. Press **Enter** or **L** to review only the selection. Use **Show Full Folder** when you want to see the rest again.
- **One filename.** Press **Ctrl+F** and type part of its name. This searches across the library.

![Review showing a picked, five-star photograph at Fit with a filmstrip and histogram](images/review.png)

## Browse the filmstrip

In Review, Compare or Survey, scroll over the thumbnails at the bottom to look ahead or back. The large photo stays put, so a rating still goes to the frame you were viewing. In Survey your selected group stays together.

Click a thumbnail to switch to it. To step through frames directly, press **Left** or **Right**, or hold **Shift** while scrolling over the strip. Compare keeps the reference pinned and skips it when you step through the candidates.

## Make a first pass

Press **P** to keep a shot, **X** to reject it, or **U** to clear either flag. Reject leaves the file where it is. A mistake is easy to reverse with **Ctrl+Z** or the Undo arrow after **Reset** in the bottom bar. If every decision moves you to the next frame, **Shift+A** turns automatic advance off.

**Picking on the first pass?** Turn on automatic advance with **Shift+A**. Press **P** for a keeper or **Right** to move on without deciding. In Catalog, **Unreviewed** shows photos with no flag and no stars. Color labels alone still appear here. Check the folder and count before using **Ctrl+A** and **X** to reject everything shown. Returning to Catalog from a selection can bring the rest of the folder back into view.

**One winner from a burst.** Press **Shift+P** in Review to pick the current shot and reject undecided alternatives from the same burst in this view. In Compare, only the other side of the same burst is eligible. In Survey the action applies to displayed frames. With automatic advance on, Review and Survey then move to the next burst without a pick. Compare stays on the pair. One **Ctrl+Z** reverses the batch and returns to that burst.

Return to Catalog with **G** and choose **Picks**. Now rate your favorites with **1** through **5**. Giving a photo five stars doesn't automatically mark it as a Pick. Use **P** as well if you want to export it with the other picks.

Shadowroom saves decisions in its catalog. For writable local photos it can also create or update its own `.xmp` sidecar beside the picture. A sidecar is a separate file containing metadata. Shadowroom leaves the pixels, other editors' sidecars and removable media alone when you rate a photo. Keep the sidecars with the photos when you move or back up a shoot. [How decisions are saved](../LIBRARY.md)

## Check focus and compare near misses

**Already know the pair?** Click the first photo, **Ctrl+click** the second and press **C** or choose **Compare**. This works in Catalog, the Review filmstrip and Survey. The first photo opens on the left, even if you right-click it to choose Compare. Use **Show Full Folder** to try other shots.

**Looking for a match?** In Review, press **C** on the photo you want to keep on the left. The next shot opens on the right, or the previous shot if you're at the end. Click a thumbnail or use **Left** and **Right** to change the right photo. To pin a favorite before browsing for a second photo, press **B**, find the second photo and press **C**.

1. Put the pointer over a detail such as an eye. Press **Z** or click to see it at 100%. Drag to pan. **Shift+C** lets you move the two views independently or together.
2. Look for the underlined filename. That's the photo you'll rate or flag. Click the other photo or press **Tab** to switch sides.
3. Choose **Swap Sides** or press **Shift+B** to exchange the photos. When comparing a longer sequence, **B** moves the right photo to the left and brings in the next shot.
4. Press **L** to review the active photo or **G** to return to Catalog. To see several frames together, select them in Catalog and press **S** for Survey.

RAW inspection may show the paired JPEG or the camera's embedded preview. If color or fine detail is critical, check the RAW in your editor before discarding a close runner-up.

## Export the photos

You can copy originals at any point in a shoot. Exporting leaves your flags, ratings and labels alone.

| What you need | How to export it |
| --- | --- |
| One photo, even within a selection | Right-click that photo and choose **Export Photo…**. In Compare, right-click the side you want. |
| Several photos, with any mix of flags | Ctrl-click individual photos or Shift-click a range. Right-click one of them and choose **Export Selection…** or press **Ctrl+E**. This includes any Rejects you selected. |
| Picks in this view | Click **Export 2 picks…** in the Alps example, or press **Ctrl+Shift+E**. Check the active folder and filters if the count looks low. |
| Every Pick across folders | Open **Ctrl+K → Export All Catalog Picks…**. |

**Ctrl+E** uses the current photo when you have no batch selected. If you opened a selection in Review with **Enter**, it copies the visible photos in that selection. A new filmstrip selection takes precedence. On macOS, use **Cmd** in place of **Ctrl**.

1. Check the count in the folder chooser. Choose a destination outside the source folders and library roots, such as an empty `Delivery` folder alongside `Pictures`.
2. Confirm the destination. Shadowroom copies and verifies the originals, their companions and recognized sidecars. One RAW and its JPEG make two files. Existing files keep their names and the new copies get a numbered suffix if needed.
3. Choose **Reveal** when the export finishes. In the destination, open `shadowroom-selection-manifest.json` for a photo or selection, or `shadowroom-picks-manifest.json` for Picks, to check each copy.

![Shadowroom's folder chooser with Delivery selected for two picks](images/export-picker.png)

**Need just the decisions for another editor?** Open **Ctrl+K → Export XMP Sidecars…** and check the scope in the dialog. Choose a separate folder for the new metadata files. No image copies are needed for this option.

## Everyday keys

| Task | Keys |
| --- | --- |
| Import, Catalog, Review, Compare, Survey | **M**, **G**, **L**, **C**, **S** |
| Pick, Reject, clear the flag | **P**, **X**, **U** |
| Set stars, clear stars | **1–5**, **0** |
| Reset stars and flag, keep the color label | **R** |
| Red, yellow, green, blue labels | **6**, **7**, **8**, **9**. Repeat to remove that label. |
| Inspect at 100%, return to Fit | **Z**, **Esc** in Review |
| Toggle focus peaking, histogram, inspector | **F**, **H**, **I** |
| Export the current photo or selection, export Picks in this view | **Ctrl+E**, **Ctrl+Shift+E** |
| Commands, Preferences, help | **Ctrl+K**, **Ctrl+,**, **F1** |
| Undo, quit | **Ctrl+Z**, **Ctrl+Q** |

Some keys depend on the view. **Space** changes a check in Import, opens a selection in Catalog and toggles zoom in Review. **P** opens the player when you're previewing a video in Import.

[Full shortcut list](../CONTROLS.md) · [Export details](../EXPORT.md) · [Troubleshooting](troubleshooting.md)
