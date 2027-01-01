# Keyboard and Creator Micro controls

Shadowroom receives normal keyboard shortcuts from the focused application window. No driver, device claim, raw HID protocol, firmware flash, or vendor background bridge is required by the app. Configuring the controller itself requires its manufacturer's configuration tool.

## Keyboard defaults

| Shortcut | Action |
| --- | --- |
| Left / Right | Previous / next photograph; at either end the status bar says "First photo" / "Last photo" |
| Shift+Down / Shift+Up | Extend / shrink selection by a grid row, keeping the original anchor |
| Home / End | First / last photograph; Shift extends a Catalog selection. Home re-centres a zoomed photo |
| Page Up / Page Down | One screen of Catalog rows (Shift extends the selection); nine frames in Review |
| `[` / `]` | Previous / next group |
| `P` / `X` / `U` | Pick / reject / clear flag |
| `0`–`5` | Set star rating; zero clears it |
| `R` | Reset stars and pick/reject together without advancing; keep color label |
| `6`–`9` | Red / yellow / green / blue label; the key of the label a photo already has clears it, without advancing |
| `M` / `G` / `L` (or `E`) / `C` / `S` | Import / grid / loupe / compare / survey tabs; the view keys also leave the Import grid |
| Enter or Space in Catalog | Enter Review; a selection of two or more photos limits navigation (and Survey) to that set |
| Double-click a Catalog photo | Review the full current collection at that photo |
| `Z` or Space | Toggle fit / 100% zoom, centred on the point under the pointer when it rests on the photo |
| Click the photo | At Fit, 100% centred where you clicked; when zoomed, back to Fit |
| `=` / `-` | Zoom in / out on a photo, or resize thumbnails in the Catalog and Import grids |
| Ctrl/Cmd+plus, Ctrl/Cmd+minus or Ctrl/Cmd+scroll over a grid | Change the shared thumbnail size |
| Scroll / Shift+scroll over the filmstrip | Browse thumbnails / change the active frame in Review, Compare and Survey |
| Alt/Option + `0` / `1` / `2` / `4` | Fit / 100% / 200% / 400% in Review and Compare (Alt+digit never rates) |
| Ctrl/Cmd + scroll | Zoom in / out around the pointer; plain scroll pans while zoomed |
| Alt/Option + arrows | Pan a zoomed photo by a third of the view |
| `C` | Compare the two selected photos in click order. From a single photo in Review, keep it on the left and choose a match on the right |
| `B` | Pin the current photo for the next comparison. In Compare, move the right photo to the left and bring in the next frame |
| Shift+B / Shift+C | Swap Sides / link or unlink panning in Compare |
| Tab / Shift+Tab | Focus mode: hide the side panels, title bar, view toolbar and status bar, keeping the bottom bar and filmstrip; notices dock in the bottom bar (in a short form, taking room from the bar's optional items and, if they must, the stars; hover for the full text), which otherwise shows a compact culling line (capture time, then exposure). Press again for lights out in Review, Compare and Survey: the bottom bar and filmstrip fold into an 8 px cull ledger on the canvas colour along the window's bottom edge, and each decision shows a typed stamp (**PICK**, **REJECT**, **★★★★**) with its undo key at the bottom centre for a second (longer, without fading, under Reduce motion). Undo and Redo stamp what they took back or put back (**UNDO · PICK**), J and F stamp the aid (**CLIPPING ON**, **PREPARING CLIPPING…**), and a batch decision keeps its Undo notice above the ledger. A third press leaves Focus mode. In Compare, Tab changes the active pane and Shift+Tab is Focus mode |
| F11 | Full screen on or off |
| Shift+P | Pick the active frame and reject undecided alternatives. Review limits this to burst members in the current view, Compare to the other shot in the same burst, and Survey to frames it displays. A selection narrows the set further. With automatic advance on, Review and a Survey of the burst then move to the next unresolved burst. Holding the keys decides one burst |
| `F` | Toggle focus peaking in Review and Compare (red by default; color and sensitivity in **Preferences → Culling**) |
| `J` | Toggle the clipping overlay: blown highlights in magenta stripes (thin where only one or two channels clip), crushed shadows blue |
| `F1` | Getting Started, including **Open User Guide** |
| Ctrl+K or Cmd+K | Command palette; typing two or more characters also lists matching photos (filename) and folders, eight of each |
| Ctrl+F or Cmd+F | Find a photo by filename across the whole library |
| F6 / Shift+F6 | Move keyboard focus between the library, the photos and the inspector (ringed while the keyboard leads); in the library Up/Down/Home/End move a cursor and Return opens the row, in the inspector Left/Right switch Culling and Info; Escape or a click returns to the photos |
| Shift+F10 or the Menu key | Open the image menu for the current photo |
| `H` / `I` | Toggle histogram / inspector |
| Shift+A | Toggle automatic advance |
| Ctrl+O or Cmd+O | Open Folder…: cull a folder where it is; nothing is copied |
| Ctrl+I or Cmd+I | Import from Folder… opens the source picker, even with a mounted card or another scan open |
| Ctrl+Shift+I or Cmd+Shift+I | Import from Card… scans a mounted card, or asks for a folder when no card is available |
| I in an Import preview | Show or hide the current file’s Properties panel |
| P in a video preview in Import | Open the original clip in the default video player |
| Ctrl+E or Cmd+E | Export the current photo or selection, regardless of flags |
| Ctrl+Shift+E or Cmd+Shift+E | Export picks in the current view |
| Ctrl+, or Cmd+, | Open Settings. In Import this opens the Import section, including while editing a field or previewing a photo. Press again to close. Unsaved edits prompt before discard. |
| Ctrl+Q or Cmd+Q | Quit from any view, field, menu or dialog, Focus mode and lights out included; waits for pending saves, exports and imports, and says so (in Focus mode, in the bottom bar or above the lights-out ledger). Escape while it waits keeps Shadowroom open and lets the work continue. With unsaved decisions it asks first; a second press quits anyway from the recovery journal |
| Escape | Keep Shadowroom open while a quit waits for writes, exports or an import; dismiss the error notice when one is showing (nothing else that press); in an Import field, leave the field; otherwise close the topmost menu or dialog (Import is a tab and stays), then cancel a held batch decision, collapse a Catalog multi-selection, return zoom to Fit, step back from lights out to Focus mode and leave Focus mode, one step per press |
| Delete / Backspace | Open the confirmation for the configured Trash destination |
| Shift+Delete | Open the permanent-deletion confirmation |
| Shift+F2 | Rename Photos…: rename the selected photos (or the photo in Review) with the import naming templates; see [Import](INGEST.md#rename-photos-already-in-the-catalog) |
| Page Up / Page Down in Rename | Scroll through the proposed names. Alt+Home and Alt+End jump to the first and last. |

Automatic advance has no bare-letter shortcut, so a stray key can't change how decisions move: use Shift+A or the toggle in the bottom bar (underlined while on), which also shows your position (`2 / 7`). The status bar confirms each change. After Shift+P automatic advance goes to the next burst in the view with no pick and at least two frames showing, one of them undecided, and stays put when none follows. Compare, a selection of two or more photos, and a Survey of selected or neighbouring photos also stay put. The curved arrow after **Reset** is Undo: it does what Ctrl+Z does, its tooltip names what it takes back (the last decision, or a photo or folder rename), and it is dimmed when there is nothing to undo. The Trash collection's bar has it too. When the bar is narrow it drops, in order, the **Reset** label, the reviewed count, the zoom −/+ buttons, Pin and Survey, the Pick/Reject words, the key hints, and finally the Undo button; the keyboard shortcuts continue to work. In Catalog the bottom bar has a slider with 17 thumbnail sizes. Import uses the same slider and remembers the setting. On narrow windows, the position and stars can yield space to keep the slider and Trash accessible.

The **cull ledger** is the thin track under the bar (along the filmstrip's top edge, in its own band in Catalog, or along the bottom edge in lights out). It covers every photo in the current view, not just the frames the filmstrip shows, like an account book: a hairline rail for unreviewed photos, a short grey bar on it for photos rated or labelled without a flag, green picks standing above the line and red rejects hanging below it (so the two differ by shape, not only colour), with a short blue mark at the current photo. When every frame fits in the filmstrip, each ledger cell sits over its frame; otherwise a hairline bracket on the ledger marks the frames the filmstrip shows. In larger views photos share cells and each cell shows its most common state, and a cell that still holds an unreviewed photo keeps a 1 px notch, so a skipped frame never disappears from the rail. Click or drag along the ledger to jump to that photo. The Trash has no ledger.

Thumbnails show a rating as **★5**, a pick or reject glyph and a colour-label chip (the label's initial on its colour) on one plate at the photo's top-left, and a strip in the label colour along the bottom edge. The inspector's label swatches carry their keys (**6**–**9**; purple has none), and **1-5** after the stars in the bottom bar names the rating keys.

The inspector's **Culling** tab leads with what separates burst frames: the filename, then shutter, aperture, ISO and focal length on one line, then the capture time (with hundredths when the camera records them), camera and lens, then pixel size, file size and type. Flag and stars live in the bottom bar and on the photo, so the inspector does not repeat them. **Info** adds the folder, the full capture time with its UTC offset, equipment and preview details.

A decision on 50 or more selected photos is confirmed in the status bar with its count and **Undo**. A decision on 1,000 or more photos first asks above the grid: Enter applies it and Escape cancels. With several photos selected the bar and inspector show what the photos share: a flag is highlighted only when every photo has it (a partial mark when some do), and stars read "mixed" when ratings differ.

Flags and ratings never delete source media. Repeating the same rating, Pick or Reject keeps that decision. **R**, the **Reset** button and **Reset Rating and Flag** in the command palette clear stars and pick/reject together, preserving color labels. Reset never auto-advances, works on the selected Catalog photos or the active Review/Compare photo, and can be undone as one decision. A photo may leave the visible list if it no longer matches the current filter. Automatic advance, when enabled, moves after an explicit rating or flag decision; rotary rating changes should be checked with automatic advance off during calibration.

The loupe shows the current photo's flag, stars and label at its top-left, with the word **Rejected** on a reject. When a decision moves on to another frame (automatic advance, or the photo leaving the filtered view), the previous frame's decision appears briefly inside the photo's bottom-left corner, and the status bar names it with an **Undo** button for a few seconds. The status bar reports other completed actions the same way (undo/redo, pinning, focus peaking, resolved bursts, duplicate scans, Trash, imports with **Reveal**, exports with **Reveal**, ejects), then returns to the photo count.

Zoom ranges from 12.5% to 800%; the zoom button shows the actual magnification
at Fit (for example **Fit 45%**), the **−** and **+** buttons change it, and **Z**
restores 100% or Fit; Alt/Option+1, +2 and +4 jump straight to 100%, 200% and
400%, and Alt/Option+0 returns to Fit. While zoomed, a navigator at the photo's bottom-right shows
where the view sits in the frame; click or drag it to move. Adjacent frames retain
zoom and pan.

In Catalog, the Review filmstrip or Survey, click one photo, Ctrl/Cmd-click
another and choose **Compare**. The first opens on the left and the second
on the right. **Show Full Folder** brings back the other thumbnails. Arrows
skip the left photo. Clicking its pinned thumbnail focuses the left pane.
The underlined filename identifies the photo that receives ratings and flags.
Press **Tab** to change sides or **L** to review the active photo. Leaving
Compare clears the pin for the next comparison.

Small windows give the photo
room: below 1280 px wide, Review, Compare and Survey hide the sidebar (and below
1100 px, Compare and Survey also hide the inspector, as Review does below 960 px)
without changing your panel settings; Ctrl/Cmd+B brings the sidebar back and `I`
the inspector. Below 600 px tall the filmstrip gives way to the cull ledger's own
band, which still jumps to any frame. Survey (`S`) shows a frozen Catalog
selection of two or more photos (**Selection · 4 photos**), otherwise the current
burst, otherwise up to nine neighbouring frames (**Neighbours**), in the column count that
gives the largest frames; its header's
**⇧P Keep this · reject undecided** button acts on exactly those frames. Focus peaking
highlights abrupt luminance edges in the displayed preview, including both Compare
panes, in red by default; **Preferences → Culling** offers cyan, yellow and white
and a Low / Medium / High sensitivity. At Fit the caption under the photo says
peaking reads the fit preview (**Z** for 100%). The neighbouring frames' peaked
copies are prepared ahead, so peaking does not pop in after each step. It is a
visual aid, not an automatic sharpness verdict, and never changes the source or
histogram. The clipping overlay (`J`, or the clipping button by the inspector's
histogram) marks the displayed preview with one rule: crushed shadows (every
channel at 2 or below) solid blue, and highlights in magenta stripes, wide where
every channel is blown and thin where only one or two channels reach 254, sized
for the screen (4 and 2 display pixels at Fit as at 100%). A
saturated colour with one channel at 0 (grass, a fuchsia dress) is not a shadow.
The histogram footer names the same ends in words with the overlay's colours
(**Shadows 0.8% · Highlights 1.0%**, each with an outlined swatch of its ink),
measured on the preview the overlay paints,
so the figures do not change while sharper previews load (**Measuring…** until
then). They turn to the warning colour above 0.5% of the frame, or above 2% when
only one or two channels clip. Pressing `J` or `F` says **Preparing clipping…**
until the overlay is on the photo, and an overlay already shown stays visible
while a new copy is painted.

Catalog and Import support Shift+Arrow and Shift-click selection. Import
keeps highlights separate from checks. Space or a checkbox in a highlighted
range checks the whole range or clears a fully checked range. Esc leaves
only the current item highlighted. Ctrl/Cmd-click changes one check.
Shift-clicking a checkbox applies the anchor's check state immediately.
Tab enters the fields, J jumps to Job code and Ctrl/Cmd+Return starts the import.
With zero or one selected photo, **Enter/L** opens Review across the current
folder and filters, starting at the selected (outlined) photo, never at the
photo under the pointer. With two or more selected photos, **Enter/L** freezes that
selection for Review navigation. Compare also constrains a multiple selection.
Decisions in Review/Compare affect the current frame. Double-click and the
**Open in Review** menu action always open the full current collection.
**Show Full Folder** leaves a subset. Returning to Catalog restores its selection.

Right-click a Catalog photo, Review image, or filmstrip thumbnail (or press
Shift+F10 or the Menu key for the current photo) for the image menu. Its groups,
separated by rules, are **Open in Review** (outside Review), **Survey** (**Survey Burst** when the
photo is in a burst) and **Compare**; **Pick** and **Reject** (checked when the
photo, or every selected photo, has that flag), **Rating** and **Label** chips
(the current value outlined) and **Reset Rating and Flag**; **Show in Files**
(**Reveal in Finder** on macOS); and **Move to Trash…** and, in the error colour,
**Delete Permanently…**. Each row shows its key on the right. Right-clicking a
selected Catalog photo keeps that batch; right-clicking a different photo makes
it the action target. The menu names the photo or selected count. Up/Down (which
wrap), Home/End and Enter activate a row, the row keys (P, X, R, 0–5, 6–9, S, C,
Delete, Shift+Delete) act directly, and Escape, Shift+F10 or the Menu key closes it.
A photo whose decision failed to save shows the error glyph (a circled ×) on its thumbnail plate
until the decision saves.

The command palette lists photos whose filename contains the query (so
**4512** finds `IMG_4512.CR3`) and folders whose name or path contains it,
after commands whose name contains the query and before looser command
matches. When local folders share a name, their rows and their photos' rows add
the parents that tell them apart, such as **in Card A/DCIM**. Enter on a photo selects it, scrolling the Catalog to it or showing it
in Review; a photo outside the current filter shows the whole library first, and
the status bar says so. Enter on a folder scopes the view to it, as its sidebar
row does. **Ctrl/Cmd+F** opens the palette for photos only (up to 50 rows);
Trash is not searched.

Delete uses **Preferences → Culling → Trash destination**: **OS Trash** by
default, or optional **In-app** Trash. Shift+Delete always requests permanent
deletion. Each action opens a confirmation naming the photo (or the count),
with thumbnails, file counts, source locations and destination, and a warning
when the selection includes picks or photos rated 3 stars and up. Permanent
deletion is marked with an error-coloured warning, a "can't be undone" callout
and a filled red confirm button. **Cancel is selected initially: Enter cancels,
Tab then Enter confirms, and Escape cancels.** Restore OS-trashed files with your file
manager; app Restore/Undo applies only to in-app Trash. Physical deletion cannot
be undone in Shadowroom and clears decision Undo history after files change.
See [Trash and duplicates](DUPLICATES_TRASH.md) for grouping and partial failures.

In a long Trash confirmation, **Up/Down**, **Page Up/Page Down** and
**Home/End** scroll the paths without changing what will be removed.
In the built-in folder chooser, press **Tab** from the address field to
use the same keys to move through the list. **Enter** opens a folder.

Text fields show a blinking caret, support arrows, Home/End, Shift selection,
Backspace/Delete, and Ctrl/Cmd+A/C/X/V. Tab changes import or network-host fields.

In **Preferences**, Tab/Shift+Tab move focus, arrows choose within a group, Space
activates, Return is **Apply & Close** (or activates a focused button),
Ctrl+Tab/Ctrl+PageDown switch sections, Cmd/Ctrl+S applies and Escape closes
(asking first when there are unsaved changes). See [Themes and preferences](THEMES.md).

`src/controls.rs` defines the shared keyboard/controller commands and bindings. The desktop also handles Review entry, context menus, and deletion gestures. Dedicated F13–F24 shortcuts provide a keyboard-layout-independent controller layer:

| Key | Command | Original Micro matrix position |
| --- | --- | --- |
| F13 | Pick | 0,1 |
| F14 | Reject | 0,2 |
| F15 | Clear flag | 1,0 |
| F16 | Rating down | 1,1 |
| F17 | Rating up | 1,2 |
| F18 | Grid | 1,3 |
| F19 | Loupe | 2,0 |
| F20 | Compare | 2,1 |
| F21 | Fit / 100% | 2,2 |
| F22 | Histogram | 2,3 |
| F23 | Previous group | 3,1 |
| F24 | Next group | 3,2 |

## Identify the Micro generation first

The original Creator Micro uses VIA. Work Louder's [original setup guide](https://worklouder.cc/setup) describes assigning both keys and dials in VIA. The official [VIA keyboard definition](https://github.com/the-via/keyboards/blob/master/v3/work_louder/micro.json) identifies it as USB **574C:E6E3**, a **4 × 4** matrix with two encoders. The matrix positions above come from that definition, rather than inferred visual numbering.

Creator Micro 2 uses Work Louder **Input**, as documented in its [Micro 2 setup guide](https://worklouder.cc/micro-setup). It has a different layout and one dial; configure the app shortcut layer manually in Input. The original Micro VIA file is incompatible with Micro 2. Shadowroom's assignment sheet is portable because both tools can assign keyboard shortcuts. Shadowroom does not claim an Input-native import format or device lighting support.

## Original Creator Micro: VIA setup

1. Connect by a data-capable USB cable, open [VIA](https://usevia.app/) in a supported browser and authorize your Micro. Check the displayed product identity.
2. Use VIA's **Save+Load → Save** before changing anything. Keep this original backup.
3. Choose a layer for Shadowroom. In **Configure**, map the twelve main keys to F13–F24 in the table. If needed, use **Special → Any** and enter `KC_F13` through `KC_F24`.
4. Assign the left dial counterclockwise to `KC_LEFT`, clockwise to `KC_RGHT`, and its press to `KC_F21`. Assign the right dial counterclockwise to `KC_F16`, clockwise to `KC_F17`, and its press to `KC_F22`.
5. Keep the device's existing layer switching controls, then save a second VIA backup of the configured layout.

VIA can store encoder keymaps only when the firmware supports them. Its [QMK configuration guide](https://caniusevia.com/docs/configuring_qmk/) distinguishes a configurable encoder map from ordinary encoder hardware. If your VIA screen lacks editable dial directions, use the manufacturer's supported configuration or map the events the firmware already emits. Shadowroom does not enable encoder remapping by writing a keyboard definition.

### Safe export API

`assets/controls/creator-micro.shortcuts.json` is an app assignment sheet, **not** a VIA keyboard definition or VIA Save+Load file. `export_shortcut_profile(path)` writes the same sheet.

For a genuine importable VIA file, the Rust API patches your device's own exported Save+Load backup:

```rust
shadowroom::controls::export_via_layout(
    std::path::Path::new("creator-micro-original.layout.json"),
    std::path::Path::new("shadowroom.layout.json"),
    0, // zero-based existing layer to replace
)?;
```

Load the resulting file using **Save+Load → Load**, not the Design tab. It validates the original Micro ID and matrix; replaces twelve main keys, two dial presses and existing configurable dial turns only on the requested layer; and preserves all other layers, macros, extra metadata and layer controls at matrix positions 3,0 and 3,3. It refuses files for another device or malformed matrices. No encoder support is invented when the backup has none. The encoder array follows VIA's actual [Save+Load source](https://github.com/the-via/app/blob/main/src/components/panes/configure-panes/save-load.tsx): `[encoder][layer][counterclockwise, clockwise]`.

## Micro 2: Input setup

Create a Shadowroom layer in Input and assign the desired buttons to F13–F24. Configure the one dial to emit Left/Right for photograph navigation. Put F16/F17 on two buttons for rating, and use the dial press for F21 if Input exposes that control. Map an additional layer or joystick direction to `[` / `]` for group navigation if useful. Configure keyboard shortcuts, rather than text insertion macros. Use the portable letter shortcuts if your OS or Input build cannot emit extended function keys.

## Calibration and limits

Before a session, open a small disposable test catalog and disable automatic advance. Confirm that one clockwise detent moves exactly one photograph forward and one counterclockwise detent moves backward. If reversed, swap the two assignments in VIA/Input. Confirm both dial presses independently. Check F13 pick, F14 reject and F15 clear, then F16/F17 rating bounds at zero and five. Enable automatic advance only after the mappings behave as intended.

If a detent generates multiple events, first check the vendor tool's macro/repeat settings and firmware's encoder resolution; the app intentionally handles each keyboard event once. OS key repeat may repeat a held button. F13–F24 can be reserved by desktop shortcuts or accessibility tools; release those shortcuts or use the portable defaults. The app must have keyboard focus, and an active text input may consume keys. Device disconnection simply stops events; reconnecting requires no app-side device discovery.

Automated tests verify unique app bindings, every profile assignment's command, VIA matrix indices, encoder array orientation, preservation of other layers and macros, and rejection of wrong devices. Physical USB/Bluetooth, individual encoder detents, Input/VIA UI interactions, OS global shortcuts, and device LEDs require the user's hardware for validation; they have not been claimed as hardware-tested.
