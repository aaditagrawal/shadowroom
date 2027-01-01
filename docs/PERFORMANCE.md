# Performance

> **Historical results for the Rust edition.** Measurements, paths and reproduction steps here refer to that version. See the [current build instructions](BUILD.md), [Blood components](BLOOD.md) and [Fedora distribution](FEDORA.md) for the current release.

The [interaction map](INTERACTION-PERFORMANCE.md) defines what counts as a
response in each view. The window tests start with a real key or pointer
event and stop when the expected pixels appear. The worker tests measure
only the named part of an action. Each ratio compares the same endpoint
before and after the change.

## Shadowroom 0.2.25 to 0.2.26

### Blood kernels

These compare 0.2.25 with 0.2.26 built with the [Blood kernels](BLOOD.md).
"Rust, same CPU level" is 0.2.25 compiled for x86-64-v3, the level Blood needs.
It shows how much comes from newer instructions alone. Pixels are identical in
all columns.

| One photo, ms | 0.2.25 | Rust, same CPU level | Blood |
| --- | ---: | ---: | ---: |
| 20 MP JPEG, thumbnail | 53.3 | 48.6 | 23.4 |
| 20 MP JPEG, fit | 137.9 | 118.2 | 98.9 |
| 20 MP JPEG, full | 203.4 | 169.4 | 137.0 |
| 2.7 MP JPEG with a color profile, fit | 83.9 | 72.4 | 51.5 |
| Focus peaking, 24 MP | 57.8 | 43.8 | 25.7 |
| Clipping stripes, 24 MP | 79.0 | 77.4 | 40.3 |
| TIFF 8-bit, 24 MP | 526 | 314 | 33 |
| TIFF 16-bit, 24 MP | 549 | 348 | 60 |
| TIFF 16-bit with a color profile | 6,581 | 5,795 | 344 |
| TIFF 16-bit, LZW | 1,139 | 900 | 339 |
| HEIC | 80.2 | 81.7 | 78.5 |

HEIC barely changes because libheif does most of that work. Peak memory for
the TIFFs without compression fell from 115–366 to 92 MiB. The JPEG rows used
TurboJPEG 3.1 in 0.2.25. Without it the thumbnail took 72.5 ms, and its pixels
differed slightly.

The app itself opened a folder of 96 JPEGs at 20 MP and jumped to its end and
back twice, four times per build:

| Real app | 0.2.25 | Blood |
| --- | ---: | ---: |
| App CPU, TurboJPEG installed | 4.14 s | 2.94 s |
| App CPU, no TurboJPEG | 5.52 s | 2.79 s |
| All 12 photos after a jump, TurboJPEG installed | 561 ms | 404 ms |
| All 12 photos after a jump, no TurboJPEG | 744 ms | 458 ms |
| Peak memory, TurboJPEG installed | 449 MB | 436 MB |
| Idle CPU per minute | 197 ms | 119 ms |
| Idle wakeups per second | 123 | 77 |

App CPU excludes the software renderer's threads. The time to the **first**
photo did not measurably change. The idle gain is not from Blood: background
threads now wait for events instead of polling. Most remaining wakeups are
GPUI's 60 Hz timer on X11.

All runs used one laptop with an Intel Core i5-10300H and alternated builds.
Another project was compiling at the time, so the jump timings overlap between
runs. The photos are synthetic except the one with a color profile. Run
`pixel_benchmark` (formerly `examples/pixel_benchmark.rs`) and
`codec_benchmark` (formerly `examples/codec_benchmark.rs`) to repeat the first table.

[All timings](benchmarks/blood.json)

## Shadowroom 0.2.23 to 0.2.24

### Clicking an Import filter

Each build opened the same 47,500 small JPEGs and 2,500 video fixtures
with camera thumbnails. The times start at the click command and end when
the **first session count** changes to 5, 95 or 100. They include input
delivery, updating the grid and drawing the count. The copy plan and any
remaining thumbnails can finish later.

| Filter | 0.2.23 | 0.2.24 |
| --- | ---: | ---: |
| All media → Videos | 58.35 ms | 54.27 ms |
| Videos → Photos | 74.60 ms | 63.34 ms |
| Photos → All media | 74.90 ms | 56.46 ms |

Each time is the median of 20 warm clicks per action and build. Four
launches per build used separate profiles and a warm filesystem cache.
Each launch discarded one calibration cycle and measured five cycles.
Pairs alternated which version ran first. Both were local release builds
on the same Fedora 45 laptop with an Intel Core i5-10300H. Results include
xdotool startup and pixel polling on a private X11 software renderer.
The samples overlap, particularly for Videos. For All media the median
improved, while the 90th percentile went from 80.71 to 82.13 ms.
Different graphics drivers or window systems can give different timings.

### Time spent calculating the timeline

These medians cover only the handlers that update the filtered grid and
timeline or change the session gap. They exclude the initial scan, disk
access, painting and the later copy plan. Each cell represents 40 warm
observations from four processes per build on the same machine.

| Items | Action | 0.2.23 | 0.2.24 | Speedup |
| ---: | --- | ---: | ---: | ---: |
| 5,000 | All media → Videos | 0.197 ms | 0.070 ms | 2.81× |
| 5,000 | Videos → Photos | 0.859 ms | 0.491 ms | 1.75× |
| 5,000 | Photos → All media | 0.717 ms | 0.455 ms | 1.58× |
| 5,000 | Gap from 60 to 120 minutes | 1.046 ms | 0.388 ms | 2.69× |
| 5,000 | Gap from 120 to 60 minutes | 1.092 ms | 0.424 ms | 2.58× |
| 50,000 | All media → Videos | 6.00 ms | 2.10 ms | 2.85× |
| 50,000 | Videos → Photos | 21.49 ms | 12.00 ms | 1.79× |
| 50,000 | Photos → All media | 18.20 ms | 11.13 ms | 1.64× |
| 50,000 | Gap from 60 to 120 minutes | 19.35 ms | 7.96 ms | 2.43× |
| 50,000 | Gap from 120 to 60 minutes | 19.87 ms | 7.90 ms | 2.52× |

### How the timeline groups an overnight shoot

The destination for each capture depends on its camera date, the date
preference and the cutoff. A second card can arrive later without changing
that decision. **Gap** affects only which items you can check as a session.

For the session calculation, think of a pair of neighbors on the same day
as having a similarity of `gap / (gap + distance)`, where distance is the
absolute difference between their camera times. Give pairs on different
days a score of zero. A score of at least one half reduces to two checks,
`same_day` and `distance <= gap`. The code compares timestamps directly
and keeps millisecond precision.

On an ordered clock, the closest earlier capture is the previous one.
If it is too far away, all earlier ones are too far away. The app can
therefore link a long chain of shots with a single pass over the sorted
scan. When camera offsets differ or a clock goes backward, the scan keeps
its original order and applies the same test to consecutive camera times.
Building the sessions takes O(n) time after sorting, O(1) working state
and O(n) storage for the result and cached camera times.

Filtering walks the visible items and the stored sessions in scan order
together. It keeps the original boundaries even when the only shot linking
two parts of a session is hidden. It also avoids cloning the full timeline
and parsing the same camera offsets again.

### Repeat the Import timeline tests

Run [the native event test](../scripts/native-import-events.py) on a
dedicated X11 display at 1920 × 1200 with xdotool and ImageMagick. Use
release binaries from the two tags and a new output directory. For these
runs Xvfb used Mesa's software Vulkan driver with three rendering threads.
The test resizes its own window to 1280 × 880. It checks the visible item
count, the filter, the first session, the photo and video totals in the
plan and all 50,000 checks separately from the pixel timing. It copies
nothing and verifies the fixture hashes and modification times.

```sh
uv run --no-project python scripts/native-import-events.py \
  --scenario filters --binary /path/to/0.2.24/shadowroom \
  --compare-with /path/to/0.2.23/shadowroom --repeat 4 --output /path/to/new-results
```

For the calculation alone, copy just the ignored
`benchmark_import_timeline_filters` test from
the Import UI (formerly `src/desktop/ingest_ui.rs`) into the same test module in
0.2.23. Leave the implementation of each version unchanged. Run the
following command from each tree. For the recorded comparison, the
compiled test executables ran on one logical CPU, with the older version
first in pairs one and four and the newer one first in pairs two and three.

```sh
scripts/dev.sh --profile release test-desktop benchmark_import_timeline_filters -- --ignored --nocapture
```

The fixture uses camera times at UTC+05:30, reverse scan IDs and one
video per 20 items. It advances 18 seconds per item, with an extra
90 minutes between batches of 100. Each cycle changes the three filters,
then sets the gap to 120 minutes and back to 60. Both builds use the
default calendar date grouping. The test omits two warm-up cycles per
size and prints ten cycles in microseconds per process.

[Click timings](benchmarks/import-filter-clicks-0.2.24.json) ·
[Calculation timings](benchmarks/import-timeline-0.2.24.json)

## Shadowroom 0.2.22 to 0.2.23

The largest change on opening a folder of camera JPEGs was the time to
recognize **all 12 photos on the first page**. That fell from 394 to 55 ms.
The page finished sharpening in 308 ms. The two times differ because an
embedded preview can fill a cell before the regular thumbnail is ready.

| Catalog action | 0.2.22 | 0.2.23 | Observations per build |
| --- | ---: | ---: | ---: |
| Open a folder with 12,000 JPEGs, first image | 86 ms | 53 ms | 4 |
| Reopen that catalog, launch to first image | 187 ms | 138 ms | 4 |
| First photo, 20 MP JPEGs with embedded previews | 153 ms | 47 ms | 4 |
| All 12 recognizable | 394 ms | 55 ms | 4 |
| All 12 at final detail | 394 ms | 308 ms | 4 |
| End to 12 unseen photos, all recognizable | 364 ms | 56 ms | 4 |
| Same jump, all at final detail | 364 ms | 322 ms | 4 |
| Relaunch with cached thumbnails, all 12 visible | 198 ms | 194 ms | 4 |
| First photo, 20 MP JPEGs without embedded previews | 127 ms | 86 ms | 2 |
| Same page, all 12 at final detail | 413 ms | 263 ms | 2 |
| Home to the previous page without embedded previews | 29 ms | 36 ms | 2 |
| Group Bursts after a pause, 256 photos | 388 ms | 33 ms | 12 |
| Turn grouping back on quickly | 238 ms | 34 ms | 12 |
| Turn grouping off | 31 ms | 31 ms | 24 |

The grouping test starts after the app has calculated the similarity
scores. It times the click through the appearance of the correct group
badge or its removal. An explicit request can now interrupt the wait
that batches automatic updates.

| Review action, 20 MP JPEGs | 0.2.22 | 0.2.23 | Observations per build |
| --- | ---: | ---: | ---: |
| Enter Review, settled image | 88 ms | 105 ms | 2 |
| Jump to an unseen photo | 284 ms | 249 ms | 2 |
| Zoom to 100% for the first time | 846 ms | 346 ms | 2 |
| Step forward at 100% | 116 ms | 105 ms | 2 |
| Step back to the previous photo at 100% | 532 ms | 14 ms | 2 |
| Compare two selected photos | 261 ms | 309 ms | 2 |
| Survey eight photos for the first time | 957 ms | 172 ms | 2 |
| Nine quick backward taps, first press to settled image | 383 ms | 423 ms | 2 |

Stepping back reused a resident image. The two observations dropped from
525 and 539 ms to 13 and 15 ms. This depends on the size of the image and
the available display cache. The selected-pair result varied more, with
226 and 391 ms in the new build. Treat the short runs as observations
of these specific sequences.

We also replayed grouping with the saved scores from all four Review
sessions. One of the 40 photos differed by one bit in its 64-bit visual
fingerprint. Different preview sizes can give [slightly different
scores](MEDIA.md). Membership matched at the default threshold of 8.
Of the 65 thresholds from 0 through 64, only 23 produced different
Visual and Burst groups. Time grouping matched throughout.

| Import action | 0.2.22 | 0.2.23 | Observations per build |
| --- | ---: | ---: | ---: |
| Open History with 100 jobs | 72 ms | 42 ms | 4 |
| Expand a job with 2,500 errors, first rows visible | 436 ms | 38 ms | 4 |
| Open a 20 MP JPEG without navigating, finished Fit | 225 ms | 186 ms | 3 |
| Enter after a pause, first visible image | 15 ms | 27 ms | 3 |
| Same input, finished Fit | 212 ms | 27 ms | 3 |
| Zoom to 100%, full detail | 494 ms | 256 ms | 3 |
| Return to Fit | 16 ms | 33 ms | 3 |
| Next photo, finished Fit | 72 ms | 14 ms | 3 |

Expanding History now draws only the rows near the viewport. Process CPU
through the first visible errors fell from 412 to 7 ms. Opening a local
JPEG after a pause moves work earlier. In the seven-arrow test, CPU before
Enter went from 48 to 203 ms. CPU through completion of the whole sequence
went from 602 to 503 ms. A quicker finished image can still mean a slower
first frame, as the two Enter rows show.

| Export action, one XMP sidecar per photo | 0.2.22 | 0.2.23 | Observations per build |
| --- | ---: | ---: | ---: |
| One photo, verified manifest on disk | 42.4 ms | 42.9 ms | 4 |
| One photo, result on screen | 68 ms | 71 ms | 4 |
| 256 photos, verified manifest on disk | 4,509 ms | 263 ms | 4 |
| 256 photos, result on screen | 4,690 ms | 293 ms | 4 |

Batching storage synchronization made the 512-file export **17.1× faster**
through the final manifest and **16.0× faster** through the on-screen
result. A single photo saw little change. Across both versions, a separate
verifier matched all 4,624 output files to the BLAKE3 hashes in their
manifests, including the run that quit during export.

### How to read these times

These are local optimized Linux builds on Fedora 45, with an Intel Core
i5-10300H, integrated Intel graphics and local XFS storage. The apps ran
on a private Xwayland display at 1920 × 1200, scale 1 and 59.88 Hz.
We varied which version ran first. The machine was
shared, the operating system file cache was warm, and each test started
with fresh application data unless it explicitly reopened a catalog.
Window readback includes the time to sample the image and excludes physical
display scan-out. A small difference can come from which side of a display
refresh an input lands on.

- **Catalog** opens 96 synthetic 5,184 × 3,888 JPEGs. An embedded 160 × 120
  preview has a different blue channel. This lets the probe tell when each
  of the 12 fully visible tiles first shows the right scene and when it
  switches to the regular decode. A separate run omits the embedded image.
  The 12,000-file test uses smaller JPEGs in 120 folders and times first
  color in the first row. Reopening starts a new process with the same
  catalog and disk cache.
- **Review, Compare and Survey** use 40 files made from eight textured
  20 MP JPEGs and a 512 MiB preview budget. The driver samples the image
  area, checks the final selection and zoom and compares repeated crops.
  An initial change in the image area can precede the requested detail.
  Held keys and drags have a second measurement from the last input. For
  the selected pair and the eight-photo Survey, the driver sets up the
  selection through the local API before pressing the view shortcut. Those
  clocks exclude the time it takes to choose the photos.
- **Import** measures a local JPEG after seven arrow presses and an 800 ms
  pause. The Enter clock excludes the pause. The process CPU samples
  include it so preparation remains visible. The History probe clicks the
  first of 100 jobs and waits for four bands of failure text. It verifies
  all 2,500 errors and paths for retry. On 12,000 JPEGs, the wait after a
  job code change fell from 110 to 39 ms. Unchecking one photo went from
  87 to 50 ms. The initial scan and plan took 283 ms, up from 271 ms.
  These are medians of three trials through plan readiness, including
  local polling.
- **Export** starts with Ctrl+Enter in the destination chooser. Each build
  ran two exports per launch across two launches for each selection size.
  Every synthetic 64 × 40 BMP has an existing XMP sidecar. The final manifest is the file
  completion endpoint. The footer can take longer, including time for a
  previous message to clear. The driver checks output bytes, hashes, group
  membership and original file timestamps. Local results for many small
  files cannot predict the throughput of a card, network share or large RAW
  export.

See the [paired samples and binary hashes](benchmarks/interactions-0.2.23.json)
and the [interaction map and reproduction steps](INTERACTION-PERFORMANCE.md#how-to-compare-builds).
The map also covers actions for which these runs establish behavior only.
There are no macOS, physical card, network or hardware-controller timing
claims for this comparison.

## Shadowroom 0.2.21 to 0.2.22

On Fedora 45, editing a batch of 1,000 filenames when 1,024 proposed names
were already taken went from **4.76 seconds to 93 ms**. The test used the
signed RPMs on the same private Intel Xwayland display and waited until
Rename was enabled. Both builds produced the same names. Opening Rename
for a single photo was slower in this run.

| Action | 0.2.21 | 0.2.22 | Observations per version |
| --- | ---: | ---: | ---: |
| Open Rename for 1,000 photos | 4,670 ms | 173 ms | 8 |
| Edit the prefix with names taken | 4,763 ms | 93 ms | 8 |
| Edit the prefix with names free | 150 ms | 74 ms | 8 |
| Open Rename for one photo | 135 ms | 153 ms | 8 |

The [rename test](../scripts/native-rename-benchmark.py) used
`--selection 1000 --total 5120 --occupied 1024 --samples 4` and fresh profiles in
old, new, new, old order. The figures are medians. Two separate local
build tests measured other parts of a shoot. With 12,000 JPEGs in 120
folders, Open Folder to the first thumbnail went from 310 to 101 ms.
Reopening that catalog with a warm cache took 208 ms, up from 160 ms.
There were only two launches per build. On a separate software-rendered
display, showing the first 20 History rows with 99,990 receipts went
from 528 to 137 ms over three trials per build.

## Local release builds, 17 December 2026

Editing the filename template for 2,048 photos from the same day took
**76 ms instead of 763 ms** with the new planner. The test alternated
`{date}` and `{date}x` in the Shift+F2 dialog. Each template gave all the
photos the same initial name. A template with a sequence number already
produced distinct names and saw little change.

| Desktop action | Original | Updated | Samples per build |
| --- | ---: | ---: | ---: |
| Edit the template and see the new filenames | 763 ms | 76 ms | 20 |
| Open Rename for 2,048 photos | 1,027 ms | 131 ms | 10 |
| Open Rename for one photo | 258 ms | 126 ms | 10 |

The [window test](../scripts/native-rename-benchmark.py) timed each key
press until the Rename button was fully enabled. For edits, it also checked
the first two destination names against the pixels from a warm-up edit.
The sampled pixels matched across builds. The opening times include the
default animation. All times include X11 readback with a 2 ms pause
between samples and exclude physical display scan-out.

The planner (formerly `src/rename.rs`) used to build 2,098,176 candidate names
per edit in this example. Tracking the reserved suffix ranges cuts that
to 4,095. Each file in a RAW, JPEG and sidecar set can rule out a number.
Only names claimed by this plan can be skipped. An existing file can
still keep its own name.

### Time spent outside the UI

| Operation | Original | Updated |
| --- | ---: | ---: |
| Prepare one photo for Rename | 208 ms | 5.2 ms |
| Prepare 2,048 photos for Rename | 236 ms | 45.6 ms |
| Plan 2,048 names with `{date}` | 659 ms | 8.3 ms |
| Plan 2,048 names with `{date}_{seq_day:4}` | 8.4 ms | 7.7 ms |
| Scan 128 selected files and verify 64 duplicate pairs | 221 ms | 17.3 ms |
| Paint focus peaking on 24 megapixels | 244 ms | 55.3 ms |

The catalog (formerly `src/catalog.rs`) now looks up selected IDs by primary
key. The old path loaded and decoded all 100,000 records even for a single
selection. The desktop wakes when preparation or a duplicate scan finishes.
Focus peaking (formerly `src/peaking.rs`) reuses three luminance rows in strips up
to 8,192 pixels wide. The output hash matched across all runs.

The [raw samples](benchmarks/selection-runtime.json) compare
`e171507` with the changes here, built locally with Rust 1.99.1 on
Fedora 45 and an i5-10300H. Each table reports medians. The four desktop
runs alternated which build went first, each with a fresh 100,000-path
catalog on a private Xwayland display using Intel UHD Graphics. The
core test (formerly `tests/runtime.rs`) used six pairs of runs with the same
catalog size, 2,048 generated 16 × 16 BMP files, and a separate synthetic
6,000 × 4,000 image for the overlay. Setup, image decoding and GPU upload
are outside the overlay timing. Real duplicate scans also depend on file
size and storage speed.

After the version bump and guide update, a separate run on the locally
packaged 0.2.16 build took a median of **72 ms** across 20 template edits.
The sampled filenames matched the signed Fedora 45 build of 0.2.15 on
the same display. The 24 MP overlay also matched the original pixel hash.
The tables above use only the paired runs before the version bump.

The [10,000-path control](../scripts/native-benchmark.py) on Xvfb took
155 ms to start in both builds. Time to finish indexing was 665 ms versus
663 ms. Both grid selection medians were about 0.5 ms. Installing each
unpacked Linux archive to a fresh private directory took about 120 ms.

To repeat, use the same test files in both source trees. Run the desktop
test only on a dedicated X11 display at 1920 × 1200. It sends keystrokes
and needs a new output directory on a filesystem supporting hard links.

```sh
mkdir -p .local/runtime-tmp
TMPDIR="$PWD/.local/runtime-tmp" LCMS2_STATIC=1 scripts/check-linux-local.sh \
  test --locked --release --test runtime -- --ignored --nocapture --test-threads=1
uv run --no-project python scripts/native-rename-benchmark.py \
  --binary target/release/shadowroom --private-display "$DISPLAY" --output .local/rename-run
```

## Fedora 45, signed packages, 15–16 December 2026

The [raw runs](benchmarks/fedora-runtime.json) include the SHA-256 of each
signed Fedora 45 RPM and its extracted binary, trial order and per-command
samples. All tests here ran on an Intel Core i5-10300H with eight logical CPUs.
Each run used a private profile. Sources were warm in the OS page cache.
No other Shadowroom instances or builds ran alongside the measurements.
Other desktop apps remained open. The [build report](LINUX-BUILDS.md) covers
compilation and distribution separately.

### Opening a large folder

| Signed version | Catalog ready | Select a photo | Accept a rating | Select with writer blocked |
| --- | ---: | ---: | ---: | ---: |
| 0.2.6 | 36.937 s | 649 µs | 201 µs | 598 µs |
| 0.2.7 | 0.663 s | 569 µs | 194 µs | 573 µs |
| 0.2.8 | 0.714 s | 565 µs | 205 µs | 580 µs |
| 0.2.9 | 0.663 s | 581 µs | 196 µs | 672 µs |
| 0.2.10 | 0.663 s | 557 µs | 195 µs | 584 µs |
| 0.2.11 | 0.662 s | 562 µs | 193 µs | 565 µs |
| 0.2.12 | 0.563 s | 562 µs | 205 µs | 592 µs |
| 0.2.13 | 0.662 s | 583 µs | 205 µs | 572 µs |
| 0.2.14 | 0.663 s | 575 µs | 200 µs | 603 µs |
| 0.2.15 | 0.663 s | 580 µs | 200 µs | 576 µs |

The [catalog test](../scripts/native-benchmark.py) opens 10,000 paths in
40 directories, hardlinked to 16 different 128 × 80 BMPs. All paths share
one file size and timestamp. This exposed a regression in folder-rename
detection. With different filenames, a lookup by size and timestamp alone
could examine all 49,995,000 earlier pairs during insertion. The new lookup
also checks the filename, which a folder rename preserves.

Catalog time is the median of three complete imports, from the request to
the first status poll reporting all paths and indexing finished. The test
used Xvfb, software Vulkan, 512 MiB of preview memory, a 128 MiB disk cache,
grouping off and automatic drive discovery off. Each grid command reports
the median of 60 MCP round trips, including transport. A response to a rating
accepts the decision. The test waits separately for durable storage. These
microsecond timings exclude subsequent rendering. Startup to the first
successful connection stayed near 156 ms across all ten versions.
The catalog check polls every 50 ms. Differences of a single poll are
hard to distinguish from scheduling noise.

### Importing from a folder or card

The [Import benchmark](../scripts/native-import-benchmark.py) observes the
center pixels of 30 visible tiles. Each comparison alternates two signed
versions three times on the same 3,337 synthetic pairs. It uses two
5184 × 3888 JPEGs and sparse ORF placeholders with hard links. The fixture
exercises source scanning, planning and JPEG previews. It leaves physical
card throughput, RAW decoding and copying unmeasured.

| Fixture and display | First screen, 0.2.6 | First screen, 0.2.10 | Settled, 0.2.6 | Settled, 0.2.10 |
| --- | ---: | ---: | ---: | ---: |
| Embedded 160 × 120 JPEG thumbnail, Intel GPU | 3,354 ms | 69 ms | 3,355 ms | 553 ms |
| EXIF without a thumbnail, Intel GPU | 3,349 ms | 520 ms | 3,350 ms | 724 ms |
| JPEG without EXIF, Intel GPU | 6,556 ms | 635 ms | 6,557 ms | 3,297 ms |
| Embedded thumbnail, software Vulkan | 4,752 ms | 283 ms | 4,752 ms | 782 ms |

**First screen** is the median time from starting a scan until all 30
centers show the expected color. An embedded preview counts. **Settled**
also waits for a ready copy plan, the media queue to drain and, when
reported by the app, the visible tiles to finish refinement. The GPU runs
used a private Xwayland display under headless Sway, Intel UHD Graphics
and Mesa 26.2.8. The software runs used Xvfb with three LLVM threads.
Both displays ran at 1920 × 1200.

For the embedded fixture on the GPU, the first screen appeared while
scanning continued. The full scan took 313 ms in 0.2.10 versus 244 ms in
0.2.6. The plan was ready after 348 ms versus 604 ms. Jumping to the last
25 tiles with End took 57 ms versus 2,100 ms. Jumping back with Home hit
the cache, taking 45 ms versus 47 ms. Small changes approach the test's
8 ms sampling interval.

### Scanning JPEGs without EXIF in 0.2.11

We repeated the three GPU comparisons with the signed 0.2.10 and 0.2.11
packages. This table uses a new set of paired runs. Both builds scanned
the same 3,337 pairs in each test. The scan time stops when the app reports
all pairs and finishes scanning. The first screen and the final copy plan
can appear at different times.

| JPEG metadata | First screen, 0.2.10 → 0.2.11 | Scan, 0.2.10 → 0.2.11 | Settled, 0.2.10 → 0.2.11 |
| --- | ---: | ---: | ---: |
| EXIF and embedded thumbnail | 86 → 71 ms | 314 → 297 ms | 621 → 637 ms |
| EXIF only | 518 → 537 ms | 245 → 262 ms | 728 → 755 ms |
| No EXIF | 641 → 571 ms | 3,249 → 1,394 ms | 3,263 → 1,420 ms |

With no EXIF, the median time to finish scanning fell by **57%**. All
three runs of 0.2.11 finished that scan sooner than any run of 0.2.10.
With EXIF, the changes were smaller and went in both directions.

The JPEG reader (formerly `src/indexer.rs`) now skips escaped bytes in its input
buffer. Previously the container reader copied data into temporary buffers
as it looked for markers. Both versions search up to 2 MiB because EXIF can
follow the first scan inside a JPEG. A slow card can still spend substantial
time reading those bytes.

### Scanning a shoot in 0.2.15

On Fedora, the scan and copy plan finished sooner for all three JPEG
inputs. Each 0.2.15 scan finished before the fastest 0.2.14 scan of the
same fixture. The median time to fill the first 30 tiles increased in two
of the three cases.

| JPEG metadata | First screen | Scan complete | Plan ready | Settled |
| --- | ---: | ---: | ---: | ---: |
| EXIF and embedded thumbnail | 84 → 60 ms | 313 → 113 ms | 346 → 127 ms | 585 → 578 ms |
| EXIF only | 487 → 516 ms | 296 → 107 ms | 331 → 112 ms | 698 → 720 ms |
| No EXIF | 584 → 589 ms | 1,408 → 952 ms | 1,441 → 988 ms | 1,442 → 992 ms |

The arrows compare **0.2.14 → 0.2.15**. Each number is the median of
three runs from the same starting point. The stages overlap. We alternated
the two signed packages on the same 3,337 pairs and Intel GPU. With only
EXIF and no embedded thumbnail, the plan was ready after 112 ms but
decoding the first screen still took about half a second. With no EXIF,
the 5 ms difference in first-screen time is smaller than the sampling
interval.

Two changes reduced scan time. The import history lookup (formerly `src/ingest/store.rs`)
now lets Fedora's SQLite reuse one indexed query as the source filename,
size and timestamp change. The JPEG reader (formerly `src/indexer.rs`) can read
an early EXIF record in the initial 8 KiB. For later records it checks
compressed data in larger blocks, up to the same 2 MiB limit. On the test
JPEG with EXIF at that limit, the reader needed at most 66 reads. On a
physical card the time spent transferring those bytes can dominate.

### Moving 1,131 duplicate copies to Trash

The median wait after confirming **OS Trash** fell from **26.08 s to
5.32 s** on XFS. Linux now saves up to 16 restore records at a
time (formerly `src/deletion/linux_trash.rs`). Shadowroom still rechecks each
file and moves files one at a time. In-app Trash keeps originals in place
and saves the decision to the catalog and sidecars. Its median went up by
80.5 ms in the same runs.

| Action | 0.2.12 | 0.2.13 |
| --- | ---: | ---: |
| Scan 2,262 photos for duplicates | 247 ms | 254 ms |
| Confirm in-app Trash | 350.5 ms | 431 ms |
| Confirm OS Trash for the photos and their XMP files | 26.08 s | 5.32 s |

Each run used a fresh profile and an isolated Trash directory. We made
1,131 different 16 × 16 BMPs and an identical copy of each. After the
first scan we moved the extras to in-app Trash, undid the change, scanned
again and chose OS Trash. That moved 1,131 photos and 1,131 sidecars.
We checked the remaining files and the exact restore path of every move.
All four OS Trash runs on 0.2.13 finished sooner than any run on 0.2.12.

The confirmation timer includes the keystrokes, closing the dialog and
draining pending writes. It excludes scanning and opening the dialog.
We reversed the order of the two versions on alternate trials. The app
ran under nested Weston 15.0.2 at 1280 × 900 with software Vulkan.
Larger photos, a different filesystem and slower storage can all change
the result.

### What reaches the window

A separate check sampled a small region of the Xwayland window after each
key press. It used twelve distinct synthetic JPEGs with previews warmed up,
a 1440 × 900 window, reduced motion and a 60 Hz display. Each tap had to
change the expected selection or zoom state. The probe checked pixels every
1.6 ms plus readback time and compared them with the previous contents.

Each cell gives the median and 95th percentile for the first changed
pixels. We ran one sequence per version.

| Action | Taps | 0.2.6 | 0.2.10 | 0.2.15 |
| --- | ---: | ---: | ---: | ---: |
| Catalog arrow | 24 | 25.4 / 37.3 ms | 24.3 / 35.9 ms | 24.5 / 34.9 ms |
| Review arrow | 36 | 25.9 / 38.1 ms | 23.9 / 43.0 ms | 25.3 / 44.1 ms |
| Toggle fit and 100% | 24 | 23.6 / 40.8 ms | 25.8 / 38.8 ms | 36.0 / 48.2 ms |

These samples include X server readback and exclude physical screen
scan-out. Warm navigation remains in the tens of milliseconds. The small
samples and refresh timing leave uncertainty about differences of a few
milliseconds. In separate [frame traces](../scripts/native-responsiveness.py)
on 36 paths, Catalog, Review and Compare drew zero new frames during each
10-second idle period in both 0.2.10 and 0.2.15.

The [raw results](benchmarks/fedora-runtime.json) also indicate which
first draws GPUI used to dispatch input. Rechecking the traces corrected
the label on the sixth Review tap in 0.2.6. The preceding draw had already
started when Shadowroom received the key. All observed pixel times stayed
the same.

### Repeating the keyboard test

The 36 ms zoom result prompted two more comparisons on the same hardware.
We used the [window probe](../scripts/native-window-latency.py) on a
private 59.87 Hz Xwayland display. The first comparison used fixed pauses.
The second varied the pauses while preserving the mean. We switched which
release ran first and started each run with a fresh profile.

| Key and timing | Taps per version | 0.2.14 median / p95 | 0.2.15 median / p95 |
| --- | ---: | ---: | ---: |
| Catalog arrow, fixed | 72 | 32.1 / 40.9 ms | 30.4 / 43.0 ms |
| Review arrow, fixed | 108 | 26.9 / 43.9 ms | 30.1 / 43.6 ms |
| Zoom, fixed | 72 | 24.6 / 41.8 ms | 35.5 / 50.0 ms |
| Catalog arrow, varied | 96 | 30.0 / 42.7 ms | 27.9 / 41.5 ms |
| Review arrow, varied | 144 | 26.7 / 43.2 ms | 31.0 / 47.5 ms |
| Zoom, varied | 96 | 29.9 / 45.4 ms | 29.8 / 43.9 ms |

Each row pools taps across three fixed or four varied runs per release.
The gap in zoom medians fell below 0.1 ms with varied pauses. Review took
longer on 0.2.15 in all seven pairs. With varied pauses, its median time
from key press to paint rose from 13.72 to 16.63 ms. The median CPU time
spent drawing that frame was 3.74 ms on both versions. These measurements
include scheduling delays and cannot isolate the cause of the difference.

To locate the extra wait, we split the varied Review taps into phases.
These are arithmetic means, so the phases sum to the total before rounding.

| Review phase | 0.2.14 | 0.2.15 |
| --- | ---: | ---: |
| Send key to the app's keystroke interceptor | 2.08 ms | 3.64 ms |
| Handle the key | 0.056 ms | 0.054 ms |
| Wait for the next draw to start | 7.66 ms | 8.23 ms |
| Render, lay out and paint | 4.20 ms | 4.26 ms |
| Paint completion to first changed sample | 15.26 ms | 16.03 ms |
| Total | 29.25 ms | 32.22 ms |

The largest difference appeared before the key handler. This interval
includes X11 delivery and any draw GPUI performs to update key bindings.
The last interval includes presentation, polling and pixel readback.

### Repeat the Fedora tests

Use a private X11 display at 1920 × 1200 with a functioning Vulkan driver,
ImageMagick and xdotool. Set `CURRENT` and `PREVIOUS` to the absolute paths
of the extracted binaries. Ensure TurboJPEG is available to the newer app.
Give each run an unused output directory.

```sh
uv run --no-project python scripts/native-benchmark.py \
  --binary "$CURRENT" --count 10000 --samples 20 --timeout 155 \
  --output /tmp/shadowroom-catalog-1
uv run --no-project python scripts/native-import-benchmark.py \
  --binary "$CURRENT" --compare-with "$PREVIOUS" \
  --repeat 3 --variant embedded --output /tmp/shadowroom-import-1
```

Repeat the first command three times for each version. The second command
runs all six trials. Use `--variant header` or `--variant untagged` for the
other JPEG inputs.

The [duplicate cleanup test](../scripts/native-duplicate-cleanup.py) creates
its own photos and private Trash. It prints the OS Trash time and verifies
the keepers and restore paths. Use `--quit-during-move` instead of `--large`
with a new output directory to exercise **Ctrl+Q** during the batch and
reopen the catalog.

```sh
uv run --no-project python scripts/native-duplicate-cleanup.py \
  --binary "$CURRENT" --large --output /tmp/shadowroom-trash-1
```

For a key-to-pixel measurement, set `PHOTOS` to a directory containing
twelve distinct high-resolution landscape JPEGs. We used 4000 × 3000
images. The [pixel probe](../scripts/native-window-latency.py) requires a
Wayland session, Xwayland, xrandr, XTEST, XDamage and Python 3.11 or newer.
It starts a private X server, works on copies and writes a frame trace and
`result.json` with the last unchanged and first changed sample for each key.
The [frame trace](#instrumentation-and-method) measures paint and observed
presentations separately.

```sh
uv run --no-project python scripts/native-window-latency.py \
  --binary "$CURRENT" --photos "$PHOTOS" --output /tmp/shadowroom-window-1
```

The default pauses aim for 410 ms between zoom taps and 290 ms between
arrows. Add `--vary-gaps` with a new output directory to shift each pause
by a repeatable offset between −39 and +34 ms. This changes where taps
fall relative to display refresh while keeping the same mean pause.

## Historical baseline for 0.1.0

Measured on 2026-10-26 with Shadowroom 0.1.0's optimized release build, Rust
1.99.1, an Intel(R) Core(TM) i5-10300H CPU @ 2.50GHz, 8 logical CPUs,
and Fedora Linux 45 (Workstation Edition). The desktop ran through native GPUI on X11/Xwayland.
No builds or other Shadowroom instances ran alongside the benchmark. Ordinary
desktop applications remained running; the host was not CPU-isolated.

## Native catalog and command workload

Each of three independent runs started with a new private catalog, a 512 MiB
preview budget, a 128 MiB disk cache, grouping off, and drive discovery and
auto-advance disabled. The fixture contains 10,000 paths in 40 folders, hardlinked
to 16 distinct 128 × 80, 24-bit BMP files. Freshly created source data was warm in
the operating system's page cache.

Indexing completed in a median **0.278 s**. This fixture
exercises catalog/path processing with tiny images. It does not measure a real
camera card, 10,000 distinct full-size photographs, RAW decoding, network access,
or uncached storage throughput.

| Command | Median | p95 |
| --- | ---: | ---: |
| Photo selection | 0.58 ms | 6.41 ms |
| Star-rating acceptance | 0.22 ms | 1.97 ms |
| Selection with SQLite writer blocked | 0.52 ms | 0.73 ms |
| Warm loupe selection | 0.89 ms | 1.00 ms |

Each grid/decision command has 90 samples pooled across three runs; warm loupe
selection has 36. Median uses all samples and p95 uses nearest rank. Individual
runs and every latency sample are retained in [release.json](benchmarks/release.json).

Timings run from the harness's MCP request to its response, including Python,
JSON-RPC, bridge transport, and desktop dispatch. They are not frame presentation
or end-to-end preview latency. A star-rating response acknowledges acceptance;
its FULL-synchronized SQLite save happens asynchronously. The suite separately
waits for durable decisions. The blocked-writer case deliberately holds a SQLite
writer transaction while selections and decisions continue.

## Startup and memory

| Run | Endpoint + MCP readiness | Index 10k paths | Peak process RSS | Warm reverse source reads |
| --- | ---: | ---: | ---: | ---: |
| 1 | 0.322 s | 0.278 s | 197.0 MiB | 0 |
| 2 | 0.296 s | 0.283 s | 201.1 MiB | 0 |
| 3 | 0.288 s | 0.277 s | 203.6 MiB | 0 |

Startup measures process launch through private endpoint readiness and the MCP
handshake, including polling/transport. It does not identify the first presented
frame. The median is **0.296 s** on this warmed host.

The raw data includes process resident memory sampled every 100 ms,
starting after readiness. Peak RSS in the table comes from Linux's kernel
high-water counter. It includes allocations outside the media pipeline. The
512 MiB preview budget is not a cap on total RSS, native codecs, or GPU memory.
GPU memory was not measured; frame times and input latency were measured later,
in [Human interface responsiveness](#human-interface-responsiveness-2026-11-16).

All runs exited normally, preserved source hashes and mtimes, and completed the
12-photo reverse loupe pass without additional source reads or decodes. Benchmark
wall duration includes intentional settle waits and writer contention; it is not
CPU execution time.

## Reproduce

Build once, then run measurements with the compiler and other instances idle.
A working X11/Xwayland `DISPLAY` is required. Each output directory must be new.

```sh
LCMS2_STATIC=1 cargo build --locked --release --bins
uv run --no-project python scripts/native-benchmark.py \
  --binary target/release/shadowroom --count 10000 --samples 30 \
  --output /tmp/shadowroom-bench-1
# Repeat with fresh output directories: /tmp/shadowroom-bench-2 and -3.
uv run --no-project python scripts/summarize-benchmarks.py \
  /tmp/shadowroom-bench-1/report.json /tmp/shadowroom-bench-2/report.json \
  /tmp/shadowroom-bench-3/report.json
```

The raw native reports also retain transcripts, process samples, private catalog,
fixture details, cache counters, load averages, and normal-exit/source-integrity
checks. The portable published JSON excludes private session paths while retaining
all latency samples and RSS traces. It identifies executable SHA-256
`df443580aa94f5dc3c89d137fb23987eedb2d20927eb52eb797da68e5c031802`.

## State-machine review, 2026-11-09

The separate [round-4 results](benchmarks/state-machines-round4.json) compare
`7e03044` with `491561e` using optimized builds with default features. The host
was an Intel Core i5-10300H, Rust 1.99.1, and Linux; exact toolchain/platform,
binary hashes and all outputs are retained in the JSON. No compiler or other
Shadowroom test process ran during measurement. Ordinary desktop processes
remained running and the host was not CPU-isolated.

The catalog fixture starts with 50,000 synthetic photos containing realistic
metadata. Each warm result is the minimum of five refreshes; the table reports
the median of three independent process runs. Cold refresh and initial writes
have one sample per process. Catalogs used the persistent filesystem containing
the checkout, with a warm page cache. The five indexing samples add 500 photos
each, so subsequent decision/hash cases include those additions. Refresh costs
include actor-side reading, sorting/group input and publication, excluding UI
layout, presentation and source decoding.

| Catalog operation | Before | After |
| --- | ---: | ---: |
| Unchanged refresh | 99.94 ms | 38.61 ms |
| Refresh after 500 indexed photos | 104.83 ms | 63.53 ms |
| Refresh after 100 decisions | 114.36 ms | 44.46 ms |
| Refresh after 32 hashes | 110.12 ms | 59.22 ms |
| First refresh | 110.41 ms | 175.07 ms |
| Initial 50k metadata writes | 679.69 ms | 1069.34 ms |

The parsed snapshot baseline avoids repeated JSON parsing and sends only
changed rows to the UI. Equal rows, such as already-applied decisions, skip UI
rebuilds. This has costs: the first refresh creates the baseline, metadata
revision triggers add write work, and the baseline remains in memory. Median
peak RSS for the entire catalog benchmark process increased from 263.1 MiB to
278.4 MiB. These peaks include fixture vectors and grouping workers; they do
not establish steady-state application memory use. First-load and write costs
remain candidates for a later optimization pass.

The import fixture contains 128 distinct generated 200,000-byte files and one
backup, all on the same persistent filesystem. Three fresh runs per revision
measure copy, BLAKE3 verification, syncs, catalog commits and manifest
finalization; source creation and planning are outside the execution timer.
Median execution fell from **2013.37 ms to 210.75 ms**. This small-file workload
exposes commit/sync overhead; it does not measure RAW decoding, a camera card,
or backups on separate physical devices. Every output still verifies and syncs
before its batch's catalog transaction commits.

The Import grid microbenchmark emulates the former per-cell clones/formatting
beside the shared-cell model: 36 visible cells over a 5k plan, 2,000 frames per
path, with three process runs. Median data preparation per frame fell from
**9.76 µs to 1.31 µs**. This excludes GPUI layout, texture upload and presentation
and does not establish a frame-rate improvement.

Reproduce the final paths after one release build, keeping builds and other
Shadowroom instances idle during measurement:

```sh
LCMS2_STATIC=1 scripts/check-linux-local.sh test --locked --release \
  --lib --bins --test ingest --no-run
TMPDIR=/absolute/persistent/benchmark-directory LCMS2_STATIC=1 \
  scripts/check-linux-local.sh test --locked --release --lib \
  bench_snapshot_refresh -- --ignored --nocapture
SHADOWROOM_INGEST_BENCH_DIR=/absolute/persistent/benchmark-directory \
  SHADOWROOM_INGEST_BENCH=128x200000 LCMS2_STATIC=1 \
  scripts/check-linux-local.sh test --locked --release --test ingest \
  ingest_throughput_benchmark -- --ignored --nocapture
LCMS2_STATIC=1 scripts/check-linux-local.sh test --locked --release --bins \
  grid_cell_frame_cost -- --ignored --nocapture
```

## Human interface responsiveness, 2026-11-16

These measurements answer how quickly the desktop shows the result of a key or
pointer action, what each frame costs, and whether the window stays quiet when
nothing changes. [Raw data](benchmarks/hi-responsiveness.json) keeps every
run's environment, binary hash, scenario tables, idle samples and per-input
latencies.

**Reading these historical results.** The November analysis paired each input
with the next recorded draw and presentation. Sometimes GPUI draws while
dispatching a key release, then presents that scene on the next refresh without
calling `Workspace::render` again. The trace records the draw but misses that
presentation. A later background repaint can then inflate the reported latency.
This affects the historical input-to-present and sharp-preview numbers.

The current driver reports the first **paint** time, including draws made for
dispatch. It counts these separately and leaves the corresponding presentation
and XDamage times unknown. Paint measures completion of the app's scene, before
GPU submission and display scan-out. To recalculate a saved run, use
`uv run --no-project python scripts/native-responsiveness.py --reanalyse --output DIR`
in a copy of the run directory containing `driver.json`, `trace.jsonl` and
`report.json`. This updates the copy of `report.json`.

### How GPUI 0.2.2 turns input into a frame

- **One view, whole-tree frames.** `Workspace` is the only GPUI view. Any
  `cx.notify()` marks the window dirty, and the next frame calls
  `Workspace::render`, rebuilds every element, runs Taffy layout, prepaints
  (hitboxes, dispatch tree) and paints the whole tree into a new scene. Between
  frames GPUI keeps shaped text lines from the previous frame, rasterized glyph,
  SVG and image tiles in its GPU atlas, and per-element state (scroll offsets,
  hover, running animations). It does not keep layout or tessellated paths:
  `paint_path` runs Lyon tessellation every frame.
- **Scheduling.** On X11 a calloop timer fires at the RandR refresh interval
  (here 59.87 Hz) and draws only a dirty window, so a frame waits up to one
  interval for the next tick; Wayland draws on compositor frame callbacks and
  macOS on `CVDisplayLink`. For one second after any input GPUI re-presents the
  last scene every tick to keep the display from down-clocking. A keystroke that
  arrives while the window is dirty is preceded by a full draw (without present)
  so key bindings match the latest tree.
- **Present.** `Window::present` encodes and submits the scene through Blade
  (Vulkan, with GPUI's low-latency `DisplaySync::Recent` preference) and waits
  for the previous frame's GPU work. The trace's "present" is that submission
  returning, not photons; the X server sees the frame (XDamage) a median
  ~7.6 ms later on this host.

### Instrumentation and method

`SHADOWROOM_FRAME_TRACE=/path/trace.jsonl` (off by default; one `Option`
check per hook when unset) records, in `CLOCK_MONOTONIC`: keystrokes from a GPUI
keystroke interceptor (before any handler), pointer presses and drags at the
root, the end of dispatch, `Workspace::render` start and end, an empty probe
element painted last (splitting layout + prepaint from paint), and the instant
the frame's draw and present returned (an effect GPUI flushes right after
`present`). Each frame also records main-thread CPU time
(`CLOCK_THREAD_CPUTIME_ID`, which excludes time the thread was preempted), CPU
per region (title bar, sidebar, filters, center, rating bar, filmstrip,
inspector, status bar), whether it was presented or drawn for key dispatch, and
which preview of the current photo it showed.

[`scripts/native-responsiveness.py`](../scripts/native-responsiveness.py) runs
the release binary on a private rootful Xwayland server with private
HOME/XDG directories, 48 photos (eight copies of the six 2000 × 1333 demo JPEGs,
copied; sources are verified unchanged), a 1440 × 900 window, automatic advance
on and grouping off. It injects input with XTEST from the same process,
stamping each event before sending it, and listens for XDamage on the app
window from a second X connection. Interactions, 300 ms apart unless noted:
next/previous photo in Review (40 each), held arrow keys (X autorepeat, 2 s),
ratings 1–5 and Pick/Reject with automatic advance (20 each), ratings without
automatic advance, Z (fit/100 %), pointer pans at 100 % (40 motion events per
drag, 16 ms apart), Compare next/previous (24 each), G/L/C view switches, Catalog
arrows and a held arrow, Ctrl+K/Escape, typing and deleting “export” in the
palette, and Ctrl+,/Escape. Idle periods measure 8 s after a 1.5 s pause
(outlasting GPUI's one-second post-input presentation).

Input → present runs from the XTEST send to the next presented frame; for held
keys it starts at the app's receipt of each autorepeat. Percentiles pool every
input of every run of a configuration (nearest rank). Frame CPU is the
main-thread CPU time from `render` start to the end of paint of the first
frame after the input.

**Host.** Intel Core i5-10300H (8 logical CPUs, `performance` governor), Intel
UHD Graphics (CometLake-H GT2) through Mesa's Vulkan driver, Fedora Linux 45,
kernel 7.2.11, GNOME on Wayland; built-in 2560 × 1440 panel at 59.96 Hz; the
private Xwayland server reports 59.87 Hz. Other builds and screenshot
runs shared the machine during the first rounds (1-minute load average 9–16);
later rounds ran with loads of 0.3–3. Configurations were interleaved round by
round, so each saw similar conditions, but wall-clock latency still moves with
load. Main-thread CPU time and the preview counts are the load-robust numbers.

### Results

The table pools three quiet-host runs per configuration (1-minute load
0.4–3): **before** is `ux/hi-refinements` with only the instrumentation,
**after** adds fixes 1, 2 and 4 below with Reduce motion on, and **after,
motion on** is the same build with the fades. Fix 3 came last and was measured
separately (below); it changes only Catalog/filmstrip thumbnail fallbacks.
Latency cells are p50 / p95 / max; frame CPU is the next frame's main-thread
CPU (render, layout, prepaint and paint) p50 / p95 / max. "Sharp first frame"
counts inputs whose first presented frame already showed the current photo's
fit preview rather than its thumbnail. `Workspace::render` itself (building
the element tree) took 0.29 / 0.76 / 4.9 ms before and 0.29 / 0.73 / 3.7 ms
after across all inputs, so nearly all frame CPU is GPUI layout, prepaint and
paint.

| Interaction | Inputs | Input → present ms, before | after | after, motion on | Frame CPU ms, before | after | Sharp first frame, before → after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Review: next photo | 120 | 16.4 / 24.4 / 33 | 14.7 / 22.8 / 30 | 15.2 / 23.7 / 28 | 5.0 / 8.2 / 9 | 3.7 / 7.4 / 9 | 0/120 → 120/120 |
| Review: previous photo | 120 | 15.8 / 26.1 / 33 | 14.8 / 26.7 / 32 | 14.7 / 31.8 / 66 | 3.8 / 6.2 / 7 | 2.6 / 5.2 / 7 | 33/120 → 120/120 |
| Review: held arrow (autorepeat) | 210 | 13.6 / 22.1 / 25 | 13.2 / 20.3 / 23 | 12.6 / 20.6 / 22 | 3.5 / 6.5 / 10 | 2.6 / 5.2 / 8 | 78/210 → 159/210 |
| Rating 1–5, auto-advance | 60 | 16.6 / 31.1 / 32 | 15.8 / 25.3 / 32 | 15.4 / 28.8 / 31 | 4.6 / 6.2 / 7 | 3.6 / 5.5 / 7 | 26/60 → 60/60 |
| Pick/Reject, auto-advance | 60 | 15.2 / 23.2 / 32 | 16.2 / 28.2 / 49 | 16.0 / 29.1 / 31 | 4.7 / 6.5 / 7 | 3.9 / 6.9 / 13 | 19/60 → 60/60 |
| Rating without auto-advance | 60 | 14.8 / 26.1 / 32 | 14.7 / 26.4 / 29 | 13.7 / 18.9 / 24 | 3.0 / 4.0 / 4 | 2.3 / 3.4 / 4 | 60/60 → 60/60 |
| Z: fit ↔ 100 % | 33 | 15.7 / 24.0 / 25 | 14.5 / 22.4 / 29 | 14.1 / 20.4 / 21 | 3.1 / 4.4 / 5 | 2.3 / 3.5 / 4 | 33/33 → 33/33 |
| Pan drag at 100 % (per motion event) | 480 | 15.8 / 30.9 / 36 | 15.6 / 31.5 / 35 | 15.2 / 31.1 / 34 | 2.7 / 3.7 / 5 | 2.0 / 2.9 / 4 | – |
| Compare: next | 72 | 16.1 / 27.9 / 34 | 15.0 / 26.8 / 31 | 14.8 / 27.5 / 31 | 4.5 / 6.9 / 9 | 3.5 / 5.3 / 8 | 40/72 → 72/72 |
| Compare: previous | 72 | 15.5 / 26.4 / 32 | 14.7 / 25.1 / 30 | 15.2 / 28.3 / 31 | 3.7 / 5.4 / 8 | 2.9 / 4.3 / 5 | 65/72 → 72/72 |
| G / L / C view switch | 75 | 14.9 / 23.9 / 29 | 14.5 / 27.2 / 32 | 14.9 / 27.9 / 33 | 3.8 / 5.5 / 6 | 2.7 / 4.8 / 6 | – |
| Catalog arrows | 96 | 16.0 / 23.9 / 27 | 15.7 / 26.7 / 32 | 16.6 / 26.8 / 32 | 4.3 / 8.2 / 10 | 3.8 / 10.1 / 14 | – |
| Catalog held arrow | 105 | 18.3 / 24.5 / 25 | 13.7 / 22.0 / 25 | 15.7 / 24.1 / 27 | 5.1 / 7.1 / 8 | 4.4 / 6.0 / 7 | – |
| Ctrl+K / Escape | 60 | 15.7 / 26.4 / 32 | 14.7 / 22.8 / 31 | 15.8 / 26.4 / 29 | 4.8 / 6.0 / 6 | 4.1 / 5.4 / 6 | – |
| Typing in the palette | 174 | 16.4 / 29.0 / 34 | 16.3 / 30.2 / 34 | 14.9 / 30.2 / 32 | 4.5 / 5.9 / 7 | 3.8 / 5.5 / 6 | – |
| Ctrl+, / Escape | 66 | 16.2 / 26.1 / 32 | 16.1 / 27.6 / 34 | 17.2 / 29.1 / 35 | 5.2 / 6.9 / 8 | 5.0 / 7.5 / 9 | – |

| Idle state (8 s) | CPU %, before → after | Main-thread wakeups/s | Frames/s, before → after |
| --- | ---: | ---: | ---: |
| Review | 0.33 → 0.37 | 63.9 → 63.9 | 0.0 → 0.0 |
| Compare | 0.37 → 0.33 | 63.8 → 63.9 | 0.0 → 0.0 |
| Catalog | 0.33 → 0.33 | 63.9 → 63.9 | 0.0 → 0.0 |
| Palette open, caret blinking | 1.42 → 1.33 | 67.0 → 66.4 | 2.0 → 2.0 |
| Palette open, 10 s after the last key | 1.46 → 0.33 | 66.9 → 63.8 | 2.0 → 0.0 |
| Preferences open | 0.29 → 0.41 | 63.9 → 63.7 | 0.0 → 0.0 |

The sharp preview now arrives with the first frame: input → sharp preview fell
from 33.7 / 50.1 ms (p50 / p95) to 14.7 / 22.8 ms for the next photo, from
21.4 / 47.2 to 15.8 / 25.3 ms for a rating with auto-advance, and from
18.2 / 42.9 to 15.0 / 26.8 ms for Compare. Held arrow keys still outrun
decoding: autorepeat at 25 Hz asks for a new 2000 × 1333 decode every 40 ms,
so 159 of 210 repeats (78 before) showed the sharp preview at once.

Frames longer than one display interval (16.7 ms of wall time) were rare on
the quiet host: 12 of 3,559 presented frames before and 37 of 3,618 after,
21 of the 37 during Catalog arrows, in the thumbnail bursts that fix 3
removes. In the earlier rounds, when other builds kept the 1-minute load at 9–16, input →
present p95 rose to 30–60 ms in every configuration; those runs are kept out of
the table but showed the same CPU and preview-count changes.

### Fixes, before and after

Per-region CPU and stack samples (`eu-stack` on the release binary) located the
costs; each fix was measured against the build without it.

1. **Histogram paths reused.** The inspector histogram tessellated seven band
   fills and three or four outlines of 256 bins with Lyon on every frame, for
   any repaint anywhere in the window. The tessellated paths are now cached
   until the plot's geometry or data changes. Mean inspector CPU per frame fell
   from 1.12 ms to 0.44 ms across interactions, about two thirds of the
   next-frame CPU drop in the table.
2. **Neighbouring textures prepared before navigation.** Read-ahead decoded the
   next and previous photos, but turning a decoded preview into a GPUI texture
   took a background conversion and an atlas upload in `paint`, both started
   only when the photo was first drawn. Every advance therefore showed the
   thumbnail first and the sharp preview one or more frames later, with the
   upload landing in that later frame: this was the remaining "second repaint".
   Review and Compare now convert the neighbours' fit previews and paint them
   invisibly (1 px, zero opacity) so the atlas holds them when the key arrives.
   Zoomed views skip this; full-resolution textures are too large to keep
   speculatively.
3. **Thumbnail fallbacks scaled down.** When a grid or filmstrip cell's
   thumbnail had left the preview cache, the cell converted and uploaded the
   whole fit preview (10.6 MB here) instead. Display textures reserve preview
   memory, so after long Review passes at the default 512 MB budget the first
   Catalog scroll could draw ~600 ms of 10–25 ms frames. The fallback is now
   scaled to the 384 px thumbnail edge in the background conversion.
   In three runs with this change, no Catalog frame spent more than 1.9 ms
   painting the grid, against up to 24 ms (16–19 frames above 4 ms per run) in
   4 of 6 quiet runs without it; a 2048 MB budget also avoided the burst.
   Those three runs met heavier host load (1-minute load 0.7–41), so their
   latencies are kept in the raw data rather than the table.
4. **Caret blink timeout.** Each caret blink repaints the whole window (one
   view), so an open palette or text field drew two frames a second forever.
   Like GTK's default, the caret now stops blinking and stays visible 10 s after
   the last key in the field.

### Motion

Menus, dialogs and the palette fade in over 120 ms from 30 % opacity; notices,
the error toast and the trailing decision note over 150 ms; the decision chip
settles in from 60 % when it first appears on the photo on screen (see
[Themes and preferences](THEMES.md#motion)). Every entrance is readable on the
frame that answers the key, a notice replacing a visible one does not fade
again, and navigation, photo changes, zoom and pan never animate. GPUI 0.2.2
has no layout-independent transform for elements, so there is no scale.

Each animation frame is a full workspace frame. Opening the palette or
Preferences drew a median 9 frames in the following 250 ms with motion on
instead of 1; decisions drew the same number of frames either way, because
repeated notices and chip changes do not animate. Input → present was unchanged
within the spread between runs: all inputs pooled, p50 15.1 → 15.3 ms and p95
27.2 → 28.3 ms; Ctrl+K / Escape p50 14.7 → 15.8 ms. A keystroke that arrives
during a fade waits at most for the frame in progress (4–7 ms of CPU) and the
next tick, as it would for any repaint.
**Reduce motion** (Preferences → Appearance, or the system setting) removes the
wrappers and their frames entirely.

### Not changed

- **Scheduling dominates latency.** On a quiet host the next frame's CPU is
  2–5 ms, but input → present is ~15 ms: a median ~6 ms wait for GPUI's X11
  refresh tick (uniform over one interval, not phase-locked to input) and, for
  about a third of keystrokes, up to one more interval before GPUI handles the X
  event at all (p95 ~12 ms; the rest arrive in under 1 ms). The X server then
  sees the frame a median ~7.6 ms after `present` returns. These are GPUI and
  X11 behaviour, not application work.
- **Background repaints after decodes.** Each Review step is followed by about
  three poll-driven frames (~3 ms CPU each) as read-ahead decodes finish. The
  neighbour prefetch relies on them, so they stay.
- **Whole-tree frames.** The Catalog grid is the largest remaining region
  (2–4 ms per frame). Moving the sidebar, inspector and grid into separately
  cached GPUI views (`AnyView::cached`) would let input that changes only the
  centre skip their layout and paint; in GPUI 0.2.2 notifying a child view also
  invalidates its ancestors, so that needs state ownership restructured rather
  than wrappers.
- **Idle.** No idle state draws frames once the caret rests. The main thread
  wakes ~64 times a second: GPUI's 60 Hz X11 refresh timer runs whenever the
  window is visible, plus the app's 4 Hz idle poll; idle CPU is ~0.3 %.
- **Pre-dispatch draws.** A few keystrokes per run arrived while the window was
  dirty and paid GPUI's extra draw before dispatch.

### Reproduce

Build a release binary, keep compilers and other Shadowroom instances idle, and
use a new output directory per run. A Wayland session with Xwayland is required
for the private X server.

```sh
LCMS2_STATIC=1 cargo build --locked --release --bin shadowroom
uv run --no-project python scripts/native-responsiveness.py \
  --binary target/release/shadowroom --photos /path/to/photos \
  --output /tmp/shadowroom-hi-1 --label after
# Repeat with new output directories; --reduce-motion 1 or 0 sets
# SHADOWROOM_REDUCE_MOTION. Then pool runs by label:
uv run --no-project python scripts/summarize-responsiveness.py \
  --output /tmp/hi-responsiveness.json /tmp/shadowroom-hi-*/report.json
```

## CPU histogram workload

The separate example isolates histogram computation on synthetic, memory-resident
RGB8 pixels, excluding decoding, storage, and GUI work:

```sh
cargo run --locked --release --no-default-features --example histogram_benchmark
```

It alternates the current sampled-pixel implementation with a retained averaged
thumbnail baseline, warms both paths, then measures 21 iterations per method.
[Raw results](benchmarks/histogram.json) include clipping estimates as well as
latencies. These algorithm measurements do not establish end-to-end viewing speed.
