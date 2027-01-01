# From feedback to the Blood desktop

[Changelog](../CHANGELOG.md) · [Desktop shortcuts](../desktop-blood/README.md) · [Engine behavior](../engine-blood/README.md)

## Rithwik’s review

These are the fourteen points from the original review, grouped by task. Some were questions or confirmations of existing behavior. The public [0.1.1 notes](https://github.com/aaditagrawal/shadowroom/blob/v0.1.1/docs/releases/v0.1.1.md) and [0.1.5 notes](https://github.com/aaditagrawal/shadowroom/blob/v0.1.5/docs/releases/v0.1.5.md) record the earlier response. The last column gives a way to check the Blood edition.

| # | Feedback | What to try |
| --- | --- | --- |
| 1 | Explore preferences without committing changes | Open **Ctrl+,**, edit a setting and close. Keep editing or discard the draft. **Ctrl+S** applies it and **Ctrl+Enter** applies and closes. |
| 2 | Explain the meaning of Gap | Open the Import timeline. A pause longer than the chosen gap starts a group. A chain of short gaps can make a long session. This was a question about the rule. |
| 3 | Extend a selection into the next row | Start on a photo in Catalog or Import. Press **Shift+Down**, then **Shift+Up** to shorten the range from the same anchor. |
| 4 | Jump through a long grid | Grab the scrollbar in either grid and drag it to the last row. |
| 5 | Show partially checked groups | Uncheck one member. The group displays a mixed checkbox and exposes that state to accessibility clients. |
| 6 | Make the insertion point visible | Edit a job code or a template. The caret follows Unicode edits. Reduced-motion settings keep it steady. |
| 7 | Explain how to begin | Launch without an open library for Getting Started. **F1** brings back the help. |
| 8 | Let both Compare panes reach inspection size | Choose two stills and zoom. Both visible panes have priority over speculative work. The local preview cache has bounded slots and a Full request targets an 8,000-pixel long edge. |
| 9 | Explain caching and prepare neighboring frames | Open **F1** and step forward, then back. Review schedules nearby stills on both sides and gives the current direction priority. |
| 10 | Preserve zoom across adjacent frames | Rithwik confirmed this already worked. Zoom in Review and step to the next still to check that the magnification stays put. |
| 11 | Inspect the camera JPEG before developing RAW | Open a RAW with a same-stem JPEG. Review prefers that companion, including when zoomed. A damaged companion can fall back to an embedded preview or the sensor. |
| 12 | Choose intermediate zoom levels | Use **+**, **−** or **Ctrl+scroll** from 12.5% to 800%. **Alt+0/1/2/4** select Fit, 100%, 200% and 400%. |
| 13 | Review only the selected set | Select several photos and press **Enter**. Step through the subset, then return to Catalog with **G**. |
| 14 | Check focus while choosing a keeper | Press **F** in Review or Compare to toggle focus peaking. |

Color labels are personal markers. Use **6–9** for red, yellow, green and blue. The label menu also offers purple and clearing the label. A reset clears the rating and flag together while retaining the label.

The later Import feedback also covered presets, naming tokens, destination choices and a reliable quit shortcut. The Blood desktop puts actions for this batch under **Source** and reusable settings under **Preferences**. **Ctrl+Q** works even while a field, menu or confirmation has focus. It lets queued writes and copies finish.

## Later reports and release checks

Rithwik also reported camcorder cards without a DCIM folder and requested file details in Import. The [0.2.27 release notes](https://github.com/aaditagrawal/shadowroom/blob/b2282184cc64a6de1f8519b626034650606f0fae/docs/releases/v0.2.27.md) describe both. The **properties** workflow covers a generated AVCHD-only card, the source folder, companion size, the **I** panel and video controls alongside it. Physical camcorder hardware was outside this check.

Earlier releases also informed the checks below. The list describes behavior to preserve across the rewrite. It does not attribute every release change to Rithwik.

| Area | Blood behavior | Where to check |
| --- | --- | --- |
| Copy history and recovery | New recognizes verified matches. Deep Check can find renamed copies. Manual marks stay separate from receipts. Backups can be repaired independently. | **history**, **guided**, engine import tests |
| Eyes and burst review | A blink can be reviewed against better alternatives in the same selection. Shift+P respects earlier decisions, skips settled bursts on advance and supports one-step undo. | **eyes**, **decisions**, burst unit tests |
| Compare and delivery | Two selected frames open as a pair. Export the clicked photo, an explicit selection, picks in view or all catalog picks. | **default**, **decisions** |
| Large batches | Preview renames, review verified imports and page through plans. Import and export pass exact lists to the engine. | **files**, **folders**, engine file-list tests |
| Late sessions | Folder dates and the timeline can follow a shoot day while filenames keep camera dates. | Timeline and naming tests |
| Copy safety | Duplicate review protects distinct sidecars and companions. Quit waits for in-flight writes. | **files**, **drain**, **resilience** |

## Additional ideas implemented in this pass

These are follow-ups inferred from the workflow.

- **Make a rescan reversible in practice.** A new scan replaces the list only after all sources return. Keep the open photo and previous checks by full path. Leave newly arrived files unchecked.
- **Give each warning a next step.** In Deep Check, **V** opens skipped paths and **Ctrl+C** copies one for investigation. Unchecking exact matches is explicit and undoable.
- **Protect a decision while the destination is open.** The export dialog captures the chosen paths. A malformed, incomplete or repeated path list fails validation before work starts.
- **Avoid doing camera work twice.** A usable camera companion and its RAW share the same thumbnail. Replacing the companion invalidates the cached image even if its size and modification time match.
- **Make keyboard and accessibility input agree.** The host handles rapid text edits, exposes mixed checkboxes and releases field focus after accepting a folder. The next Enter returns to the photos.

Run `make test`, `make build`, `make verify` and `make workflows` from the source root. For a single desktop scenario use `scripts/dev.sh workflows guided` or substitute another name from the table. The [build guide](BUILD.md) covers prerequisites.
