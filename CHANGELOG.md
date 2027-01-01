# Shadowroom changelog

## 0.3.1 · Plain shadowroom on Fedora

`sudo dnf install shadowroom` now installs this edition. It replaces 0.2 and `shadowroom-blood`.

- **Your library comes along.** The first start after an upgrade from 0.2 brings over ratings, flags, labels, photos in Shadowroom's Trash and import history. Cards you already copied are still recognized. The old catalog is only read, and it stays where it was.
- **So do your preferences.** Library and backup folders, naming templates and presets, grouping, theme, text size and panels keep their settings. `{date}` in an old template becomes `{YYYY}-{MM}-{DD}`, so folder names stay the same.
- **Close the old window first.** If 0.2 is still open, Shadowroom says so and brings the library over the next time you start it.
- **Set up network review again.** Hosts are not brought over, and `shadowroom-remote` now needs `--root` for each folder it may serve.

## 0.3.0 · Blood desktop preview for Linux x86-64

Start with **Ctrl+O** for an existing shoot or **Ctrl+Shift+I** for a card. Press **F1** to see the shortcuts again. An empty window now explains how to get from a camera card to a set of keepers. Opening a folder takes you straight to your photos.

### Import a shoot

- **Inspect before you copy.** Press **Enter** on a tile and **I** for Properties. Move through the shoot with the arrows. The panel follows the original file and shows its location, size, camera settings and available capture details. Paired shots show the companion and combined size.
- **Find camcorder footage.** Import from Card recognizes a top-level `AVCHD/BDMV/STREAM` folder even without `DCIM`. Each clip is copied and verified separately. A missing playback codec still lets you import the file.
- **Keep an overnight event together.** Choose when the day begins and use **Shoot day** for folders and the timeline. A frame taken at 1 a.m. can join the previous evening’s folder while keeping its actual capture date in the filename. Capture date remains the default.
- **Choose the right batch.** A pause longer than the chosen gap starts a new time group. A dash marks a partly checked group. **Shift+Down** extends a range to the next row. Drag the scrollbar to move through a long shoot. Changing a filter preserves hidden checks.
- **Refresh without starting over.** Shadowroom detects new mounts and offers a refresh when files change directly inside an open source folder. **Ctrl+R** rescans all open import sources together. The current photo and existing checks follow their full paths. New arrivals start unchecked. A failed rescan leaves the earlier list available.

### Check what you already have

- **Check the whole card.** Press **D** in Import and choose a library. Deep Check includes hidden and unchecked photos, looks for renamed copies, and checks paired files and sidecars. It leaves copy history and check marks alone. Video verification happens during import.
- **Follow up on gaps.** Press **V** in the report to list skipped library paths. Use **Ctrl+C** to copy the highlighted path. **U** unchecks confirmed matches after a complete check. **Ctrl+Z** restores those marks.
- **Review duplicates before moving them.** Inspect the proposed keeper, switch it if needed and review the extras. Differing companions and sidecars are protected. Shadowroom rechecks the files before a confirmed move to Trash.

### Compare and choose keepers

- **Stay within a selection.** Select a group in Catalog and press **Enter** to review it. **C** compares two selected photos. **Tab** changes the active side and **Shift+C** links or separates zoom and pan.
- **Inspect focus.** Zoom prefers a matching camera JPEG or HEIF, then an embedded preview, with sensor development as a fallback. **Ctrl+scroll** zooms around the pointer. **F** toggles focus peaking. Review keeps the zoom as you step between frames.
- **Step back without losing your place.** Review prepares nearby frames in both directions, starting with the direction you’re moving. In Compare, both visible photos take priority over neighboring frames. A RAW and its camera JPEG can share a thumbnail.
- **Move through a burst.** Press **Shift+P** on the keeper to reject undecided alternatives in scope. Ratings and existing picks on other frames are protected. With **Shift+A** enabled, Review advances past settled bursts. Holding the shortcut decides one burst. Click **Undo** or press **Ctrl+Z** to restore the batch and return to the winner.
- **Find unfinished work.** The sidebar counts unresolved bursts. Search results distinguish identically named folders by parent, and rating stars use a bundled icon.

### Save and deliver

- **Apply settings deliberately.** Open Preferences with **Ctrl+,**. Keep working with **Ctrl+S** or use **Ctrl+Enter** to apply and close. Closing a changed draft offers to keep editing or discard it. The text caret and selection stay visible during keyboard and accessibility edits.
- **Edit a theme while you work.** Changes to imported theme files appear without restarting. An incomplete save leaves the last usable colors in place.
- **Export exactly what you chose.** Right-click a selected photo for **Export Photo** or **Export Selection**. **Ctrl+E** includes selected rejects. **Ctrl+Shift+E** exports picks in the current view. **Export All Catalog Picks** is available from **Ctrl+K**. Export leaves your decisions intact.
- **Handle large batches.** Import plans, copies, decision XMP exports and manual import marks can pass long lists without hitting the system’s command-line limit. Incomplete lists are rejected before work begins.
- **Trust the automation status.** `cache_stats` counts only the previews the current view still needs, so a client waiting for previews no longer waits on a photo that has left the screen.
- **Quit from anywhere.** **Ctrl+Q** has priority in dialogs, text fields and video playback. Pending writes, exports and imports finish before exit. Unapplied settings stay unapplied.

### What runs in Blood

The desktop, engine, MCP server, network helper, launcher, optional catalog inspector and first-party native adapters are written in Blood. The Linux build uses the pinned [Mail-0 BloodUI](https://github.com/Mail-0/BloodUI/tree/150b63f09a00503fe28c4d69764e4e62eab9f5c6) window host. It no longer builds a Rust application or requires Cargo.

The [module map](docs/BLOOD.md) describes the native libraries, ABI declarations and SDK hooks. HEIC and video playback depend on the codecs installed on the machine. No speed change was measured for this release.

[Feedback and follow-ups](docs/FEEDBACK.md) · [Desktop controls](desktop-blood/README.md) · [Build and verification](docs/BUILD.md)
