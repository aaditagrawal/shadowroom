# Shadowroom desktop in Blood

The desktop uses [BloodUI](https://github.com/Mail-0/BloodUI). It runs
[shadowroom-engine](../engine-blood) for catalog, media and file operations.
The window decodes local video with FFmpeg and connects to configured network
libraries through `shadowroom-remote`. Commands follow the capabilities
reported by the installed engine.

## Build and run

Use the project build from the repository root for the Linux input adapter,
extended controller keys, Menu key and secondary mouse button.

```sh
t3-build --status
t3-build --home-cache make prepare
t3-build --home-cache make test
t3-build --home-cache make build
```

For a desktop-only build, `desktop-blood/build.sh` takes `--check`, `--test`
or an absolute output path. It expects `BLOOD`, `BLOODUI_DIR` and `BLOOD_CC`
from the prepared toolchain. The project build also supplies its private
`PHOTO_LINUX_OVERLAY` and input translation step. `SHADOWROOM_BLOOD_STAGE`
selects the incremental build directory. `SHADOWROOM_BLOOD_DEV=1` selects
the development build. Keep
`libwebgpu_dawn.so` and `shadowroom-fonts/` next to the executable.
Edit the built-in colors in [palettes.blood](palettes.blood). After changing the SVGs in the repository, run
`uv run --no-project python desktop-blood/gen_assets.py` to refresh the icon table.

Run `shadowroom [FOLDER]` to open a folder or resume the last local library.
Run `shadowroom --import [FOLDER]` to start in Import. Omitting the source
opens a chooser. `SHADOWROOM_IMPORT=1` also selects Import. Use
`shadowroom --card [MOUNT]` for camera folders only. Without a folder
or previous library the desktop presents Getting Started.

| Setting | Purpose |
| --- | --- |
| `SHADOWROOM_ENGINE` | Engine executable, defaults to `shadowroom-engine` in `PATH` |
| `SHADOWROOM_REMOTE` | Network helper, defaults to `shadowroom-remote` in `PATH` |
| `SHADOWROOM_CONFIG_DIR` | Settings, saved themes and local automation configuration |
| `SHADOWROOM_CACHE_DIR` | Font setup, previews and the network cache |
| `SHADOWROOM_STATE_DIR` | Engine decisions and import records |
| `SHADOWROOM_TEXT_SCALE` | Text size factor from 1 to 1.5 |
| `SHADOWROOM_HIGH_CONTRAST` | Set to `1` or `0` to override the system preference |

## Reviewing a shoot

**Ctrl+K** opens the command palette. Right-click a photo or press
**Shift+F10** or the Menu key for actions on the current photo or selection. **F1** lists shortcuts. Use **Ctrl+O** to
open a folder. In the folder browser, Enter browses a path and Ctrl+Enter
accepts the selected folder or a typed absolute path.

| Keys | Action |
| --- | --- |
| G, L, C, S, M | Catalog, Review, Compare, Survey, Import |
| Arrows, Shift+arrows | Move, extend the selection |
| P, X, U | Pick, reject, clear flag |
| Shift+P | Keep the active frame and reject undecided alternatives in scope |
| Ctrl+, · Ctrl+S · Ctrl+Enter | Open Preferences, apply, apply and close |
| 0–5, 6–9 | Set stars, set a color label |
| Shift+A, Ctrl+Z, Ctrl+Shift+Z | Toggle auto-advance, undo, redo |
| B, Shift+B, Tab in Compare | Pin a photo, swap sides, change active side |
| Shift+C | Link or unlink zoom and pan in Compare |
| Z, Alt+0/1/2/4, Alt+arrows | Toggle zoom, fit or select magnification, pan |
| F, J, H, I | Focus peaking, clipping, histogram, inspector |
| Ctrl+F, Ctrl+R | Find by name, refresh the open folder |
| Ctrl+E, Ctrl+Shift+E | Export selected files, export picks |

Select multiple photos in Catalog and press Enter to review the subset.
Right-click a member for **Export Photo** or **Export Selection**. The
latter includes selected rejects. Use **Export All Catalog Picks** from
Ctrl+K to include picks outside the current view.

Click a detail to zoom, drag to pan or use the navigator. Ctrl+scroll holds
the image detail under the pointer while zooming. Review and Import
preview play local video muted. **V** or **Space** plays and pauses. Drag or
focus the timeline to seek, use Shift+Left/Right for five seconds, and comma
or period for a single preview step. The decoder samples at 24 fps, so a step
can differ from a source frame. It uses a separate texture from still previews.
For audio choose **Open in Player**. Playback needs `/usr/bin/ffmpeg` with
the corresponding decoder. Duration and seeking benefit from `ffprobe`.

### Catalog and file changes

- **Manage Catalog** opens recent folders, indexes cameras and capture times,
  adopts missing XMP decisions, and manages folders and Trash. **Filters and
  Sort Order** combines subfolder, camera, minimum rating and duplicate filters
  with the active view. Sorting includes capture time, camera and rating.
- **Check or Import a Catalog** checks a copy of a legacy database. Review
  the result before merging missing decisions. Engines with history support
  can also merge verified import records and sequence counters.
- **Shift+F2** renames a photo or previews a batch template such as
  `Rain_{seq:3}`. The actions menu moves media and exports decision XMP.
  The last supported move or rename can be undone after a second confirmation.
  The engine checks that the recorded paths still match.
- **Delete** opens a review of affected media, paired files and sidecars.
  The system Trash is the default. **Toggle Trash Destination** selects
  in-app Trash, where files stay in place and Restore or Ctrl+Z brings them
  back. **Shift+Delete** requests permanent deletion. Enter initially cancels.
  Failure to move a file to Trash never triggers permanent deletion.

### Groups, duplicates and closed eyes

Use **Grouping Settings** for time and similarity, time only, visual similarity
or off. Set the gap and hash distance there. Brackets move between groups.
Shift+P picks the active frame and rejects undecided alternatives in a Review
group, Compare pair or Survey. In a full burst, automatic advance skips
groups with a keeper or no undecided frames. Holding Shift+P resolves one
group. The Undo button or Ctrl+Z restores the batch and returns to the winner.

**Find Duplicates** compares content. Review proposed keepers and extra
copies before choosing any Trash action. **Eye Detection Settings** controls
sensitivity, badges, automatic checks on open and the rejection rule. Check
the whole folder or only the current view. Run the active eye check again to
stop it. Video and trashed files are skipped. Review the face outlines and
results before acting. The detector can be wrong.

Checks alone leave flags unchanged. **Auto-Reject Closed Eyes in Selection**
asks before changing undecided flags. By default a non-rejected alternative
in the same group and checked batch must have at least as many judged faces
and fewer closed eyes. A second rule accepts any undecided blink. Ctrl+Z
undoes the batch.

### Importing and verifying copies

1. Press **Ctrl+I** for a folder or **Ctrl+Shift+I** for a mounted card.
   **Source** offers additional folders, the job code and manual marks.
   **Space** toggles checks on highlighted tiles. **Enter** previews an
   original. Press **I** for its properties. A video can be copied even
   when the player cannot decode it.
2. Click a time group to change visible checks. A dash means only some
   are checked. A pause longer than 15, 30, 60 or 120 minutes starts a
   group. Change the gap to suit the shoot. **Ctrl+R** refreshes all roots
   and leaves arrivals unchecked. A change to a directly watched source
   offers Refresh without replacing the current list.
3. **Ctrl+,** opens naming, folder, numbering, backup and collision options.
   Insert a token at the caret and inspect the example. Choose **Shoot day**
   to apply the day boundary to folders and the timeline. Filename dates
   keep their camera date. Use **Ctrl+S** to apply or **Ctrl+Enter** to
   apply and close. Closing a draft offers to continue or discard edits.
4. **D** checks all source photos against a library. **V** shows skipped
   paths. **Ctrl+C** copies the selected path. After a complete check,
   **U** unchecks exact matches and **Ctrl+Z** restores those checks.
   **Mark Checked as Imported** records a manual skip without copying.
   **Clear Manual Import Marks** removes those decisions.
5. Back in Import, **Ctrl+Enter** selects the library. Review the dry run,
   previous matches and backup count before confirming. The engine can
   repair missing backups for a verified primary. **Cull Imported Photos**
   opens the job’s verified photos in the destination catalog.

### Network libraries

Use **Open Network Configuration** with the absolute path of a trusted local
JSON file. For example, a preconfigured SSH alias can expose one approved root.

```json
{
  "ssh_alias": "studio",
  "remote_command": "shadowroom-remote serve --stdio --no-discover --root /approved/photos"
}
```

Choose a root to index. The helper retrieves metadata and previews. Culling
decisions are saved locally. File changes and original export are unavailable
on a remote library. **Open Cached Configuration** reopens a previously
indexed library offline. Uncached previews require a connection. Reconnecting
or syncing over SSH requires an explicit action.

## Accessibility and closing

Tab moves between controls and F6 moves between areas. Shift reverses either
direction. Scroll each panel independently or use keyboard focus to reveal a
row. Drag panel dividers or use the panel commands and accessible sliders.
Text fields support cursor movement, selection, cut, copy and paste. The AT-SPI
bridge publishes named controls, editable text and slider values. Ctrl+, opens
Preferences, including text size and the theme picker. You can follow the
system, use a built-in palette or import Zed JSON or JSONC theme families.

Ctrl+Q and Cmd+Q take precedence in every view, dialog and text field. The
window drains accepted writes, exports and imports before closing. A failed
decision save offers a retry and requires explicit confirmation to quit without
saving. A later successful label write cannot clear an unrelated rating failure.
Saves run in order. Grouped decisions are sent in batches of up to 400 paths
per distinct result. Folder and playback generations discard stale replies.

## Automation

The running window serves the tools of `mcp-blood/` (start `shadowroom-mcp`
without `--folder`). `live_ipc.blood` listens on `127.0.0.1` only, on a port of
its own. The address and a new 256-bit key are in `automation.json` in the
configuration folder, mode 0600, and go away with the window. A request without
the key is refused before anything else is read from it. One window per user
serves; a second one says so on standard error and works without automation.

- `live_tools.blood` lists the tools and checks their arguments. `mcp-blood`
  has a copy, and its build stops when the two differ, so both ends agree.
- `live.blood` answers on the window's thread, through the same `State` functions
  and the same writer as keys and buttons. Replies come before a save is
  finished; `persistence.state` is `pending`, `durable` or `failed`.
- `live_work.blood` runs scans, copies and exports beside the window's own work.
- Exports wait for earlier saves and copy nothing when one of them failed.
- Quitting refuses new changes and waits for saves, exports and imports that
  were accepted, also for paused ones, which then go on. Scans are stopped.
- While a file change waits for confirmation, automation can only read.
- Photo IDs belong to a path and last as long as the window. A renamed photo
  gets a new one.
- `trash` sets the app's own Trash. No tool moves a file to the desktop's Trash,
  renames or deletes one.
- `live_files.blood` keeps `remote-hosts.json`, `hosts/ID.json`, `themes/` and
  `view.json` in the configuration folder, each mode 0600 and replaced as a
  whole. `view.json` brings back the view, the filter, the minimum stars and
  the last photo when the same local folder is opened at the next start.
- `live_remote.blood` passes network requests to the same worker as the network
  menu. Adding a host never connects. While a network library is open, only its
  local stars, flags and labels can change.
- `live_theme.blood` reads Zed theme families for automation and Preferences.

The tool registry in `live_tools.blood` lists the available operations and
their arguments. Use the matching MCP executable from the same checkout.

```bash
uv run --no-project python desktop-blood/live_check.py /abs/shadowroom /abs/shadowroom-mcp /abs/shadowroom-engine [/abs/shadowroom-remote]
```

With `shadowroom-remote` it also checks network libraries. A generated `ssh` in
a private `PATH` starts the helper on this computer, so no host is contacted.
This opens the window on the current display, so use a private one (`xvfb-run -a`).
It works with generated photos in a temporary folder.

## Testing the running desktop

The Linux integration harness creates a private profile, X11 display, AT-SPI
bus, photo roll, changing MP4 clip and XDG Trash. It uses Xvfb, dbus-run-session,
xdotool, FFmpeg, the system Python GI bindings for AT-SPI, Pillow and uv.
Pass absolute paths to matching desktop and engine builds.

```sh
t3-build --status
SHADOWROOM_TEST_CASE=all t3-build --home-cache --headless desktop-blood/tests/ui-workflows "$desktop" "$engine" "$remote"
```

Omit `$remote` to skip the network scenario. To run one scenario, use its
name instead of `all`, or omit `SHADOWROOM_TEST_CASE` for the default.

- The default scenario checks changing video frames, pause and seek, the
  handoff to a still image, panel sliders and scrolling, filtering, grouping,
  eye controls, in-app Trash, rename, multi-source imports with two backups
  and quitting during export. It compares file hashes.
- `resilience` injects a failed rating save while allowing a label save. It
  tests recovery, a legacy catalog merge, XMP export, batch rename undo, a
  theme restart, compact Preferences and quit from an entry during playback.
- `guided` covers startup, drafts, the skipped-path clipboard and multi-source refresh.
- `decisions` exports a photo and a selection, then holds Shift+P across real bursts.
- `properties` checks an AVCHD-only card, original metadata and video controls.
- `history` checks manual marks, a renamed duplicate and backup-only repair.
- `eyes` provides synthetic detector and grouping results over generated
  images. It checks the rendered face box, blink confirmation, saved flags,
  undo, changing a slow grouping check and quitting during a check.
- `folders` checks that decisions follow folder renames, moves and guarded undo.
- `files` uses disposable generated files to check a rename collision, cancel
  and confirm system Trash and permanent deletion, including owned sidecars.
- `drain` keeps export and import jobs pending during Ctrl+Q and compares all
  output hashes after the application exits.
- `input` checks right-click targeting, a multi-selection and the Menu key.
- `network` runs the real helper against a generated read-only folder through
  a local SSH stand-in. It verifies cached offline previews and local decisions.
  Set `SHADOWROOM_TEST_SHOTS` to a private directory to keep screenshots.

## Platform limits

The tested display is Fedora x86-64 with X11 and software rendering. The
BloodUI version used here lacks native file dialogs and input methods. Use
the in-app browser. Without the Linux input adapter, use Shift+F10 for actions.
Available image and video formats depend on local codecs. A prior HEIC sample
required an HEVC decoder unavailable on the test machine.

These checks do not establish Wayland or macOS behavior, real Cmd+Q handling
on macOS, speech output from a screen reader, or operation over an actual SSH
connection. The real detector ran on generated photos without human faces.
Synthetic answers exercise the face outlines and rejection rules.

On Xvnc a frame can wait up to a second for a screen that is not there. Use
`VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json
MESA_VK_WSI_PRESENT_MODE=immediate` for tests there.
