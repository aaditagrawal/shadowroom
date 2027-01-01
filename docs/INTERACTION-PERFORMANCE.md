# Timing a shoot in Shadowroom

> **Historical results for the Rust edition.** Measurements, paths and reproduction steps here refer to that version. See the [current build instructions](BUILD.md), [Blood components](BLOOD.md) and [Fedora distribution](FEDORA.md) for the current release.

For each action, record the input that starts it, the first visible response,
and the condition that makes the result useful. A border can move while the
previous photograph is still on screen. A filename can update while the
Rename button is disabled. A displayed star can still be waiting for disk.
Count wrong photos, late reversions, dropped edits and unfinished writes as
failures. Exclude them from timing claims and report them separately.

## What the clocks measure

Use a single monotonic clock in the driver and the desktop. Record a sample
when the driver sends the key, click, wheel step or last drag motion. For a
launch, start immediately before starting the process. For a hold or a burst
record both duration from first input and lag from the last input.

| Interval | End of measurement | How to check it |
| --- | --- | --- |
| Feedback | The intended control, outline or photo first changes | Sample a region that excludes the pointer, caret, notices and unrelated animations |
| Ready | The requested detail or action is usable | Match the photo crop, visible rows, text, enabled button or appropriate texture resolution against the settled state |
| Saved | The worker has acknowledged the requested change | Wait for persistence, verified outputs and the final manifest as applicable. Reopen and read back |
| UI work | Dispatch completes, or a draw ends | Use the key interceptor and thread CPU clock in the frame trace (formerly `src/desktop/frame_trace.rs`) |
| Background work | The particular worker finishes | Record queue delay, source reads, bytes, cache hits, CPU and elapsed time independently |

The visible time includes input delivery, UI work, any missing data on the
critical path, a display opportunity and readback. Tasks can overlap. For
example, opening an existing library can read the database while GPU setup
runs. The first frame that needs both must wait for the slower of the two.
Adding the workers' elapsed times would count that overlap twice.

At 60 Hz, one refresh period is about 16.7 ms. Saving 10 ms of processor time
can save a frame on one press and leave the next press unchanged. Vary the
delay between presses. GPUI can also draw before routing a key without
presenting that draw. Check the actual window alongside the trace. Readback
includes sampling delay and excludes physical scan-out.

## Predicting the bottleneck

Change one input at a time. Use the following predictions to decide which
measurements could rule out a proposed explanation.

| Question | Prediction to check | How to test it |
| --- | --- | --- |
| What delays a cold start? | The first thumbnail waits for both the window and usable catalog rows. A full scan can keep running after the photo appears. | Compare a new library, a restart with disk previews, and a restart with no input. Record the first rows and first correct pixels separately. |
| How much work does a scroll leave behind? | If new tiles enter faster than the decoder and display can finish them, unfinished visible tiles accumulate. | Vary the interval between wheel steps. At the last step count the visible tiles still missing, the work already running, and the time until every tile matches. |
| Why does reversing direction feel different? | A resident display image needs only layout and drawing. Decoded pixels still need conversion and upload. A cache miss adds reads, decoding and any resize. | Hold image dimensions constant. Compare the next, previous and distant photo. Check reads and cache activity, then repeat under a lower memory limit. |
| Did preparation just move into a pause? | A later Enter can be quicker while the complete sequence costs the same or more. | Vary the time between focus and Enter. Also leave without opening. Measure from focus, from Enter and through the last background task. Count bytes and CPU for each sequence. |
| Does one edit depend on the size of the library? | A repeated refresh should follow the number of changed rows. Sorting, filter membership changes or an external write can require more work. | Fix the number of edits and increase the library tenfold, then reverse those controls. Verify the resulting order, filters and saved values after reopening. |
| What limits export throughput? | Many small files can spend most of their time waiting for syncs. Large files can instead spend most of it transferring and verifying bytes. | Keep total bytes constant while varying file count. Time the running marker, verified manifest and visible result separately. Check the outputs and repeat with occupied names. |

## Interaction map

The rows group related commands from the desktop (formerly `src/desktop.rs`) with
direct actions such as dragging, text entry and scrolling. They define what
to measure. The [results](PERFORMANCE.md) identify the cases actually timed.

| View and input | Useful result | What changes the wait |
| --- | --- | --- |
| Start, reopen, recover, switch back to the app | Correct scope, cursor and first recognizable photo, then full visible rows or Fit | New or existing profile, catalog size, saved filter, pending decisions, cache state, drive reconciliation |
| Open Folder, launch with a path, refresh or cancel | First committed photos in the chosen folder, then final count or confirmed stop | Flat or nested directories, slow headers, RAW pairs, database sync, moves, missing mounts, sidecars |
| Folder picker, portal, path entry, Up, Back, Home, End, Page Up or Page Down | Correct list, highlighted row and valid target | Directory entries versus displayed rows, links, permissions, local or removable storage, external portal |
| Import from card or folder, switch sources or media, filter new files | First thumbnail, half the visible grid, then the complete visible grid | Source speed, embedded preview, EXIF only, no EXIF, RAW or video, viewport size |
| Scroll or jump in Import, resize tiles, navigate by day | Intended final range has the right pixels | Jump distance, wheel rate, reverse direction, work still queued from the old range |
| Check one, extend a range, check all, toggle a session or skip | Checkmarks and counts, then updated destination names and totals | Selection size, grouping, collision rules, day and sequence counters, reserved names |
| Change job, destination, naming, backup or import preferences | Typed value, example, then a valid plan | Keystroke rate, folder count, path validation, collisions, video and sidecar routing |
| Open Import Loupe, step, zoom, pan or return | Correct image, then resolved fine detail and retained position | Time since focus, direction, memory budget, source reads, orientation, decoder and display conversion |
| Preview a video or open it in the system player | Correct still or confirmed player handoff | Camera thumbnail, codec, helper startup and media access |
| Check for duplicates on import, skip or restore | Progress, verified matches and updated plan | Candidate groups, bytes hashed, cache hits, skipped paths, cancellation |
| Copy, verify, pause, resume, cancel, queue, eject or start culling | Progress, verified files, correct library scope and release of the source | Bytes, backup count, filesystem sync, card removal, final reconciliation and receipts |
| Open History, expand a job, scroll failures, close and return | Correct job and visible rows, then preserved selection | Total receipts, failures in the selected job, viewport, independent scroll positions |
| Catalog sidebar, folder, tree expansion, camera, label, stars, flags, Trash and filter chips | Correct visible IDs, counts, ledger and cursor | Catalog size, scope depth, active constraints, unchanged rows and selection intersections |
| Select, extend, toggle, select all, resize or scroll Catalog | Correct outline, selection count and newly exposed thumbnails | Range length, visible rows, tile size, modifiers, cold or resident images |
| Review selection, clear subset, switch views, use filmstrip or arrow keys | Current photograph and adjacent filmstrip cells | Selection order, distance, repeated or held input, direction changes and read-ahead |
| Rate, flag, label, reset, auto-advance, undo, redo or confirm a batch | Correct next subject, affected counts, then saved decisions | One or many targets, whether the filter hides them, prior edits, writer contention and XMP |
| Group, adjust thresholds, pin, advance or resolve a burst | Correct badge, group membership and next unresolved shot | Available hashes, affected streams, active grouping method and outstanding analysis |
| Review at Fit, zoom at pointer, pan, navigator, clipping, peaking and histogram | Right crop at requested resolution with the current overlays | Pixel count, color profile, scale, previous textures, analysis cost and memory pressure |
| Compare neighbors or a pair, swap, pin, step or sync zoom | Both panes and the reference identity agree | Resident pair, simultaneous decodes, shared memory, synchronized viewport |
| Survey, step, select or leave | Correct set in the right order, then all visible panes resolved | Photo count, layout, cache pressure, return visit and background work |
| Analyze eyes, inspect flags or auto-reject | Visible result, reviewed targets and saved decisions | Detection settings, eligible photos, cached analysis, changed filters and cancellation |
| Commands, photo search, keyboard shortcuts, context menus, type, paste, clear, select or escape | Right matches, active row, execution or return to previous focus | Catalog size, query extension, edit rate, selection, scope change and motion preference |
| Preferences, appearance, apply, revert, theme import, controls or reset | Correct tab, example or preview, then persisted values | Draft changes, preset count, platform overrides, file reads and layout changes |
| Guide, What's New, Help, field focus, dialog transitions, dismiss or retry | Visible content, usable focus and restored context | First visit, search length, content size, animation and reduced motion |
| Resize a dock or window, toggle sidebar, inspector, focus or fullscreen | Correct final layout, visible region and current subject | Reflow, pixel scale, drag rate, display backend and resident textures |
| Rename files or folders, edit the template, cancel or confirm | Correct collision-free preview, then verified paths and retained decisions | Batch size, repeated stems, existing suffixes, companion files, external changes |
| Scan, cancel, show or navigate duplicates, Trash, restore or delete | Accurate confirmation, final verified targets and reconciled view | Scope, candidate bytes, filesystem checks, sidecars, trash backend and failures |
| Export selection, Picks or XMP, reveal destination | Acknowledgement, verified copies, durable manifest, then completion visible | Files, bytes, names in use, sync latency, descriptor limits, queue and destination |
| Remote host setup, connect, browse, sync, preview or disconnect | Confirmed connection or error, updated rows, then local pixels | Network round trips, remote availability, changed revisions and preview cache |
| Quit from any view, field or dialog, close window, retry failed saves | Confirmed flush and exit, or a specific recoverable failure | Pending edits, active copies or exports, paused jobs, failed storage, recovery journal |

## How to compare builds

1. Use matched optimized builds, media, settings, display backend, window
   size and memory limit. Check original hashes and modification times before
   and after. Use disposable destinations, profiles and a dedicated display.
2. Alternate the old and new builds, then reverse the order. Separate a
   fresh profile, a new process with disk cache, and a repeated action in
   the same window. A generated fixture usually has a warm OS file cache.
3. Repeat with a small shoot, a large flat directory and multiple folders.
   Include an empty result, off-screen jumps, rapid reversals and a slow
   writer. Compare the same visual endpoint and the same number of files.
4. Report the sample count and median for each build. With enough samples
   include the 95th percentile. Use raw observations for short runs.
   Divide old time by new time for each endpoint separately. A 10× reduction
   in one handler does not establish a 10× improvement for a whole action.

Use the [Catalog](../scripts/native-catalog-benchmark.py),
[folder picker](../scripts/native-folder-benchmark.py),
[Review](../scripts/native-review-benchmark.py),
[Import grid](../scripts/native-import-benchmark.py),
[Import selection, Loupe and History](../scripts/native-import-events.py),
[Rename](../scripts/native-rename-benchmark.py),
[Group Bursts](../scripts/native-group-benchmark.py) and
[Export](../scripts/native-export-benchmark.py) probes for window
measurements. The [input driver](../scripts/native-responsiveness.py)
and [window latency probe](../scripts/native-window-latency.py) help
separate drawing from display cadence. The [catalog benchmark](../scripts/native-benchmark.py)
measures local automation round trips. Keep those results separate.

For Catalog, pass `--camera-grid --count 96 --folders 1` to test the first
page, End to unseen rows, Home and both jumps again. Add `--embedded`
to distinguish the camera image from the regular decode by color. Compare
the first tile, six tiles, all twelve complete tiles and final detail.
Use `--passive-relaunch` to check that the first image appears without
moving the pointer or giving the window focus.

For Import, use `--scenario history` to open 100 saved jobs and expand one
with 2,500 failures. The probe waits for the job list, then for four bands
of error text. It times each click separately and checks that every error
and retry path survives. Use `--scenario loupe` to compare the first
preview with finished Fit detail and `--scenario checks --photos 12000`
for approval and naming edits on a large card.

For Export, compare `--count 1` with `--count 256`. Every photo has a
sidecar. The running manifest, final manifest and settled footer text use
separate clocks. Add `--quit-during-export` for a separate shutdown check
and `--blake3-tool` with a b3sum-compatible executable to independently
verify every digest. Output contents, group membership, source hashes and
modification times are checked outside the timed interval.
