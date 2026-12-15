# Human design decisions

These decisions come from people using Shadowroom to cull and import real
shoots. Before reversing one, describe the conflict to a maintainer and get
human input. Record the date, reason and replacement behavior here. Keep
the regression check with the change. Do not include private messages,
screenshots of personal libraries or identifying information.

For the earlier review of the whole application, including keyboard access,
layout, contrast, and quit behavior, see [Human interface review](HUMAN_INTERFACE.md).

## Import and first use · 15 December 2026

| What to preserve | Why it matters | How to check |
| --- | --- | --- |
| The repository front page has an Install section, including the Fedora repository, install, launch and upgrade commands. | A new user should be able to install directly from the project page. | Follow [Install](../README.md#install) in a clean environment. |
| **Import from Folder…** stays visible even with a card attached or an earlier scan open. **Open Folder…** reviews files in place. | People reorganize shoots already on disk. They must be able to choose whether files are copied. | Open the picker, cancel, then choose a replacement source. Verify that cancellation preserves checks and scanning leaves the source unchanged. |
| A single review can span several explicitly chosen folders. Keep checked folders when navigating. Never scan the common parent to combine them. | Day folders from one shoot can sit beside unrelated shoots. | Choose A and C with B in between. Include a child of A and the same filename in both roots. Expect no B, no repeated files and no overwrites. |
| Internal Linux disks stay out of **Drives**. The folder picker still reaches them. | A mount location alone does not make an internal disk a camera card. Eject controls should make sense for the device. | Test a fixed device under a media mount and a removable card. Check that the folder remains selectable. |
| The media filter and **New** work together. A session with 243 photos and one video says **243 photos and 1 video**. A RAW+JPEG pair counts once. Sidecars and video proxies follow their primary. | People often copy one media type first. A total labelled as photos conceals the video. | Switch filters, uncheck a session, then return to **All media**. Hidden checks must survive. Verify the copied files as well as the count. |
| Keep the job code close at hand on the shoot. Save reusable naming, presets and video destinations through **Preferences → Import**. | A job code changes with the shoot. A naming convention can span years. A second save-defaults action was easy to miss. | Apply, restart, and scan again. The template and video destination must survive. A new session starts without a job code. Cancel must leave the old defaults intact. |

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

### Regression checks

The native scripts below use a private X11 display, disposable profiles and
generated media. They exercise input and inspect the resulting files and
settings. Run the [local checks](../CONTRIBUTING.md#local-checks) first.

- [Path picker](../scripts/native-path-picker.py) covers folder choices,
  cancellation, multi-folder copying and quitting while editing a path.
- [Import preferences](../scripts/native-import-preferences.py) covers mixed
  media, filters, draft isolation, restart, verified copies and Ctrl+Q.
- [Import integration tests](../tests/ingest.rs) cover nested roots,
  overlapping destinations, source protection, naming and sidecars.
- [Import worker tests](../src/ingest/tests.rs) cover disconnection, retry
  and preserving already verified copies.
