# Human design decisions

> The decisions below predate the Blood edition. Current verification uses the [catalog engine](../engine-blood/README.md), [desktop](../desktop-blood/README.md) and [workflow tests](../desktop-blood/tests/test_workflows.py).

These decisions come from people using Shadowroom to cull and import real
shoots. Before reversing one, describe the conflict to a maintainer and get
human input. Record the date, reason and replacement behavior here. Keep
the regression check with the change. Do not include private messages,
screenshots of personal libraries or identifying information.

For the earlier review of the whole application, including keyboard access,
layout, contrast, and quit behavior, see [Human interface review](HUMAN_INTERFACE.md).

## Overnight imports · 20 December 2026

- **Let the photographer choose how to file an overnight shoot.** Keep
  **Capture date** as the default. With **Shoot day** selected, use **Day
  begins** for both folder dates and Import day headings. A January 1
  exposure at 00:15 belongs with December 31 at a 03:00 cutoff. A second
  card must give the same result even with no photos from before midnight.
  Keep the camera date in filenames and preserve all times and metadata.
  Daily numbering uses the cutoff in either mode. The
  [import tests](../engine-blood/tests/test_engine.py) check both dates and the verified copies.
- **Keep Import settings reachable during a shoot.** Ctrl+, or Cmd+, opens
  the Import section from the grid, a field or a preview. Check that the
  [keyboard test](../scripts/native-import-preferences.py) preserves partial
  checks, the text cursor and an unsaved draft.

## Exporting individual photos · 19 December 2026

- **Copy a photo without changing its flag.** The right-click menu offers
  **Export Photo…** even inside a batch. **Export Selection…** and Ctrl+E
  copy the current selection, including selected Rejects. Keep the title
  bar and Ctrl+Shift+E scoped to Picks in this view. The
  [Review test](../scripts/native-review-context.py) checks both scopes,
  a pinned Compare reference and the exported files.

## Finding faces and rejecting a batch · 19 December 2026

- **Connect a face result to the person in the photo.** Hovering a numbered
  row outlines that detection in the focused photo. Keep the face visible
  inside the outline and clear the outline when the pointer leaves the row.
- **Honor the selected batch.** Show its size on the auto-reject action and
  keep its photo IDs while checks finish. Limit burst comparisons to those
  photos, protect picks and allow one Undo. The
  [Catalog test](../scripts/native-catalog-filters.py) checks the outlines,
  selection changes during a scan and the Review command with the panel hidden.

## Eye controls · 17 December 2026

- **Keep closed-eye badges in Culling → Eyes.** Smart filters narrow the
  visible set. Blink badges leave the surrounding photos in place so a
  photographer can compare expressions. Keep the count beside the control
  and the command available with the inspector closed. The
  [Catalog test](../scripts/native-catalog-filters.py) checks sidebar
  navigation, badges, camera filtering and undo.

## Browsing, selection and duplicate checks · 16 December 2026

- **Keep the active photo stable while browsing.** A scroll over the
  filmstrip moves its window. A click chooses the frame. Arrows or
  Shift+scroll step directly, skipping a pinned Compare reference.
  This reduces the risk of rating a different frame after a stray scroll.
  [Lightroom Classic](https://helpx.adobe.com/lightroom-classic/desktop/viewing-photos/view-photos.html)
  documents separate controls for scrolling and selecting the next photo.
  [darktable](https://docs.darktable.org/usermanual/5.8/en/overview/user-interface/filmstrip/)
  lets you scroll the strip and double-click to open a frame. Check Review,
  Compare and Survey with the [filmstrip test](../scripts/native-filmstrip.py).
- **Share the thumbnail scale across grids.** Use the same slider, keys
  and modified wheel in Catalog and Import. Individual photo zoom remains
  independent. Verify the full range, persistence, text input and ordinary
  scrolling with the [thumbnail size test](../scripts/native-thumbnail-size.py).
- **Make the Import selection visible before changing checks.** Selecting
  a range can be as simple as looking at several photos. The explicit
  checkbox or Space action applies the same rule as a timeline row.
  [Exercise the real keyboard and pointer](../scripts/native-import-range.py)
  across filtered items and mixed checks.
- **New must reflect the strongest available match.** Keep the quick scan
  cheap. A completed Deep Check removes confirmed copies from New and the
  plan for that filter. All retains the user's checks. Test overlapping
  quick and exact results, renamed pairs, and changed companions with the
  [second-card test](../scripts/native-import-new.py).

## Import and first use · 15 December 2026

| What to preserve | Why it matters | How to check |
| --- | --- | --- |
| The repository front page has an Install section, including the Fedora repository, install, launch and upgrade commands. | A new user should be able to install directly from the project page. | Follow [Install](../README.md#install) in a clean environment. |
| **Import from Folder…** stays visible even with a card attached or an earlier scan open. **Open Folder…** reviews files in place. | People reorganize shoots already on disk. They must be able to choose whether files are copied. | Open the picker, cancel, then choose a replacement source. Verify that cancellation preserves checks and scanning leaves the source unchanged. |
| A single review can span several explicitly chosen folders. Keep checked folders when navigating. Never scan the common parent to combine them. | Day folders from one shoot can sit beside unrelated shoots. | Choose A and C with B in between. Include a child of A and the same filename in both roots. Expect no B, no repeated files and no overwrites. |
| Internal Linux disks stay out of **Drives**. The folder picker still reaches them. | A mount location alone does not make an internal disk a camera card. Eject controls should make sense for the device. | Test a fixed device under a media mount and a removable card. Check that the folder remains selectable. |
| The media filter and **New** work together. A session with 243 photos and one video says **243 photos and 1 video**. A RAW+JPEG pair counts once. Sidecars and video proxies follow their primary. | People often copy one media type first. A total labelled as photos conceals the video. | Switch filters, uncheck a session, then return to **All media**. Hidden checks must survive. Verify the copied files as well as the count. |
| Keep the job code close at hand on the shoot. Save reusable naming, presets and video destinations through **Preferences → Import**. | A job code changes with the shoot. A naming convention can span years. A second save-defaults action was easy to miss. | Apply, restart, and scan again. The template and video destination must survive. A new session starts without a job code. Cancel must leave the old defaults intact. |

## Import preview, correction and numbering · 15 December 2026

- A photographer should be able to check focus before committing to a copy.
  Double-click or Enter opens one source photo. Clicking a detail zooms
  there. Escape restores the grid, filters and checks. See the
  [native preview test](../scripts/native-import-loupe.py).
- A job code belongs to the approved import. Double-click selects a word
  and triple-click selects the whole field. Starting a job keeps that code on its copies and clears it
  for the next shoot. A queued job cannot pick up subsequent edits.
- After a wrong destination is removed from disk, **New** should reflect
  the missing primary without requiring another source scan. A surviving
  backup alone does not exclude the photo. Keep explicit marks and
  verified copies on inaccessible drives. See the
  [native reimport test](../scripts/native-import-new.py).
- People who label several cards from one day and people correcting a
  deleted shoot need different numbering. Keep the existing **Continue**
  default. Offer **Start at 1** for each capture day of each new import.
  Show the choice beside the example so an unexpected number can be
  explained and changed before copying. Check both with the
  [native preferences test](../scripts/native-import-preferences.py).

## Review of the 0.2.4 workflow

The following implementation decisions support the requests above. They can
evolve while preserving those workflows.

- The sidebar keeps **Naming & destinations…**, a real destination example,
  job code, and per-shoot library and backup choices. The command palette's
  **Import Settings…** opens the same editor. Long-lived settings use the
  normal **Apply**, **Apply & Close** and **Cancel** controls. Creating a
  named preset is optional.
- A preference edit updates the preview for the current selection. A running
  or queued copy owns the plan the user approved. Closing the app still goes
  through the normal write, export and import completion checks.
- At narrow widths the old fixed tab row cut off the last Preferences
  sections. Tabs now wrap and row labels stack above wide controls. Check a
  wide window and a narrow one, with keyboard focus on the filename field.
- Multi-folder scans deliberately omit single-card actions such as ejection.
  If a source disappears, protect the remaining originals. Never redirect
  unrelated folders to a newly attached volume.

### Linux verification

The signed 0.2.4 Fedora 45 package passed both folder-selection paths on
a private X11 display. The built-in picker copied two checked folders and
left the intervening folder alone. On a private D-Bus session, a simulated
XDG portal received a multiple-directory request and returned two folder
URIs containing spaces. Cancelling a second request preserved the review
and left the library empty.

The real GTK chooser exposed an extra case. [GTK's file chooser
backend](https://github.com/flatpak/xdg-desktop-portal-gtk/blob/1.15.3/src/filechooser.c#L210-L228)
returns code 1 for **Cancel** and code 2 for closing the dialog, including
Escape. Both [end the interaction](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Request.html#org-freedesktop-portal-request-response)
without a selection. On 0.2.4, Escape opened a second, built-in picker.
The fix leaves the review in place for either response. A missing session
bus still opens the built-in picker.

On Fedora 45, the GTK and GNOME portal backends both passed the following
check with real chooser windows on private X11 displays. Select folders A
and C from three siblings. Reopen the chooser, press Escape and open it
again. Check that the native chooser remains available, the library is empty
until import starts and the verified files match only A and C. The GTK
**Cancel** button also passed. The signed 0.2.5 package passed those checks,
the built-in picker and the missing-bus fallback.

### Multi-folder imports on KDE · 15 December 2026

The KDE Plasma 6.8.4 [desktop portal](https://github.com/KDE/xdg-desktop-portal-kde/blob/v6.8.4/src/filechooser.cpp#L382-L412)
opens a single-directory dialog even for a multiple-folder request. On
Fedora 45 with that portal, Ctrl-clicking A and C left only C highlighted
and returned only C to Shadowroom. This breaks the one-review workflow.

Starting with 0.2.6, **Ctrl+I** opens the checkbox picker on KDE. **Ctrl+K →
Import with System Picker…** still reaches the native dialog. Other desktops
keep the system picker as their default and offer **Import from Multiple
Folders…** in the palette. This also covers custom portal configurations.
Opening a folder in place and choosing destinations still use the usual
platform picker.

Test the default before connecting automation, which can itself select
the built-in picker. On private X11 displays, the signed Fedora 45
0.2.6 package combined A and C through the KDE checkbox flow and through
the GTK and GNOME system pickers. Cancelling the system picker preserved
the review. The verified import contained two photos and one video,
excluded B and left all originals unchanged. On KDE, explicitly selecting
B in the system picker opened a new review without starting another copy.
The multi-folder palette command also passed with a non-KDE desktop
identifier and KDE's portal backend.

### Import legibility

The [contrast audit](../tools/hi-audit/README.md#contrast-and-colour-vision-audit)
checks the import form in all four built-in themes. The filename example
and validation message meet the text threshold. Both the focused and
unfocused input borders meet the control threshold. For a failed copy, the
red icon and the word **Failed** use different colours. Check both against
the photo overlay. The included-tile outline remains faint in the two
standard themes, so preserve the visible checkbox.

### Regression checks

The native scripts below use a private X11 display, disposable profiles and
generated media. They exercise input and inspect the resulting files and
settings. Run the [local checks](../CONTRIBUTING.md#local-checks) first.

- [Path picker](../scripts/native-path-picker.py) covers folder choices,
  cancellation, multi-folder copying and quitting while editing a path.
- [Import preferences](../scripts/native-import-preferences.py) covers mixed
  media, filters, draft isolation, restart, verified copies, **Apply & Close**
  at 390 pixels wide and Ctrl+Q from a focused field.
- [import tests](../engine-blood/tests/test_engine.py) cover nested roots,
  overlapping destinations, source protection, naming and sidecars.
- [desktop import and recovery tests](../desktop-blood/tests/test_workflows.py) cover disconnection, retry
  and preserving already verified copies.
