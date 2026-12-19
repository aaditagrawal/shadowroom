# Remove extra copies of a shoot

[User guide](README.md) · [Import](import.md) · [Restore from Trash](#restore-from-trash)

If you imported the same shoot twice, Shadowroom can keep one copy of each exact match and send the extras to Trash together. This workflow is available from **0.2.8**. For different shots of the same scene, use [Compare or Survey](review.md#check-focus-and-compare-near-misses).

**Still on the card?** Use [Deep Check in Import](import.md#check-a-card-for-duplicates-before-importing) to compare it with your library before you make another copy.

## Scan one folder

1. Open the folder with **Ctrl+O** if it isn't already listed in **Folders**. Use **Command+O** on macOS. Wait for the photos to appear.
2. Right-click the folder in the sidebar and choose **Scan for Duplicates**. You can also focus the folder and press **Shift+F10**. Shadowroom checks the folder and its subfolders. Folders beside it stay out of this scan.
3. Wait for the results. Switching to another folder hides the previous folder's results. To check the whole library, clear the folder selection and start a scan from **Duplicates**.

**Two different import folders?** Scan the parent that contains both. In this example, `Pictures/Alps` has six photos and `Pictures/Second import` repeats four. Scanning only `Alps` would miss the second copies. Scanning `Pictures` finds them.

![Duplicates showing eight matching photos grouped into four sets under Pictures](images/duplicates.png)

Here **8 photos** means all the matching photos, including the ones to keep. There are **4 sets**, so there are **4 extra copies**. The two unique photos are left alone. Matching names by themselves don't count. The scan checks the media contents, including paired companions.

## Choose which copies to keep

Mark a favorite in each set as a **Pick** and leave its other copies unflagged. A Pick wins over an unflagged photo, which wins over a Reject. Ties go to more stars, then a color label, then the first path in sorted order.

If you need all keepers in a particular folder, check the proposed locations before confirming. Folder names such as `Originals` and `Second import` have no special meaning to Shadowroom.

## Send the extras to Trash

Choose **Trash Duplicate Copies** or **Trash Copies** in a narrow window. This covers **every set in this scan**, even if you have only one photo selected. To remove specific files instead, select just those photos and press **Delete**.

![Confirmation showing four extra photos, their location in Second import and the system Trash destination](images/keep-one.png)

Read the photo count, file count, source folders and Trash destination. A paired JPEG or a sidecar can make the file count higher. Confirm once if everything looks right. **Cancel** is the default, so **Enter** alone cancels. **Esc** cancels too. For a long list, use **Home** and **End** to check the first and last paths. **Page Up** and **Page Down** move through the list without changing which photos go to Trash.

If files have moved or changed, run the scan again. Extra copies with distinct edits that Shadowroom can't safely preserve may be left for manual review. Inspect them before deciding what to do. Bulk cleanup never permanently deletes files.

## Restore from Trash

Check **Preferences → Culling → Trash destination** before cleaning up. Changing this setting affects future actions.

| Where the files went | How to get them back |
| --- | --- |
| **OS Trash** (default) | Use **Ctrl+K → Open System Trash**. Restore the photos, companions and sidecars together in the file manager, then reopen their folder. Shadowroom's Undo can't reverse a system move. |
| **In-app** | Files stayed on disk. Use **Ctrl+Z** immediately to undo the whole batch, or open **Trash**, select the photos and choose **Restore**. This mode doesn't free disk space. |

**If cleanup stops partway through**, keep the drive connected. Check the completed count, then look in both Trash and the source folders. Restore any files you want to keep with their companions and sidecars. Reopen the folder and scan again before removing any remaining copies.

**Shift+Delete** is a separate permanent deletion action. It bypasses both Trash destinations and has no Undo.

[What happens to sidecars and companion files](../DUPLICATES_TRASH.md#confirmation-and-file-scope) · [Fix a scan or missing folder](troubleshooting.md)
