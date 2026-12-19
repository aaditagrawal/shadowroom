# Shadowroom

Shadowroom is a native photo culling app for **Linux and macOS**. Review photos
in their existing folders or make verified copies from a camera card. Compare
frames at 100%, flag your keepers and export the originals with their sidecars.

**[Install](#install)** · [Get started](#get-started) · [User guide](docs/guide/README.md) · [Latest release](https://github.com/aaditagrawal/shadowroom/releases/latest) · [Troubleshooting](docs/guide/troubleshooting.md)

![Review showing a five-star Pick of a lakeside cabin, the histogram and a six-photo filmstrip with two Picks](docs/images/review.png)

## Install

### Fedora (x86_64)

On Fedora 43, 44 or 45, enable the [aaditagrawal/apps COPR](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/)
once, then install and launch Shadowroom.

```sh
sudo dnf copr enable aaditagrawal/apps
sudo dnf install shadowroom
shadowroom
```

**Updating?** Finish any imports or exports and quit with **Ctrl+Q**.
Then upgrade and check the installed version.

```sh
sudo dnf --refresh upgrade shadowroom
rpm -q shadowroom
```

If DNF doesn't recognize `copr`, run `sudo dnf install dnf5-plugins` and retry.
If you used the old `aaditagrawal/shadowroom` repository, enable
`aaditagrawal/apps` before updating. [Check the Fedora build status](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/builds/)
if a release appears on GitHub before DNF offers it.

### Other Linux distributions (x86_64)

You'll need glibc 2.28 or newer, a graphical desktop and a Vulkan driver.
Download the [AppImage](https://github.com/aaditagrawal/shadowroom/releases/download/v0.2.23/Shadowroom-0.2.23-x86_64.AppImage)
and run these commands in the download folder.

```sh
chmod +x Shadowroom-0.2.23-x86_64.AppImage
./Shadowroom-0.2.23-x86_64.AppImage
```

<details>
<summary>Can't mount an AppImage? Install the Linux archive for your account.</summary>

Download the [Linux archive](https://github.com/aaditagrawal/shadowroom/releases/download/v0.2.23/shadowroom-0.2.23-linux-x86_64.tar.gz).
With Python 3 installed, run these commands from the download folder.

```sh
tar -xzf shadowroom-0.2.23-linux-x86_64.tar.gz
cd shadowroom-0.2.23-linux-x86_64
./install.sh
~/.local/bin/shadowroom
```

</details>

The AppImage and archive include [RAW and HEIF codecs](docs/MEDIA.md).
The [Fedora package](docs/FEDORA.md) uses system libraries.

### macOS (Apple silicon)

On macOS 12 or later, download the [macOS archive](https://github.com/aaditagrawal/shadowroom/releases/download/v0.2.23/Shadowroom-0.2.23-macos-arm64.zip),
unzip it and drag **Shadowroom.app** into **Applications**. Open it from there.
The app is signed ad hoc and has no Apple notarization.

[Installation and updates](docs/guide/install.md) · [Checksums and source archives](https://github.com/aaditagrawal/shadowroom/releases/latest) · [Build from source](docs/BUILD.md)

## Get started

**Try the six sample photos.** Press **F1** and choose **Open User Guide** to
practice picking the cabin and the boat. Follow the
[illustrated walkthrough](docs/guide/README.md#your-first-shoot) or open
[the interactive guide](docs/guide/index.html) from a local copy of this
repository. The app guide and local HTML both work offline.

On a Mac, use **Command** for **Ctrl**, **Option** for **Alt** and **Settings**
for **Preferences**.

### Open a shoot

| Where are your photos? | Start here |
| --- | --- |
| Already in the right folder | **Open Folder…** (`Ctrl+O`) lets you review in place. You can also pass a folder to `shadowroom` on the command line. |
| In folders you want to copy | **Import from Folder…** (`Ctrl+I`) includes subfolders. On KDE Plasma, tick each folder. Elsewhere use **Ctrl+K → Import from Multiple Folders…** to combine folders. |
| On a mounted card | **Import from Card…** (`Ctrl+Shift+I`) scans camera folders. Choose a specific card under **Drives**. |

For an [import](docs/guide/import.md), check the items you want and choose a
**Library folder** outside the source folders. Read the destination under
**Example** and choose **Import**. After verification, **Cull Imported Photos**
opens just the verified photos from this job.

### Choose and export your keepers

1. In **Catalog**, double-click a photo to start **Review** there. Use **←**
   and **→** to step through the shoot. Press **Z** over a detail to check
   focus at 100%, then **Z** again to fit the picture.
2. Press **P** for a Pick or **X** for a Reject. Reject leaves the file in
   place. **U** clears either flag. Use **1** through **5** for stars.
   A five-star rating alone won't put a photo in Picks.
3. Press **G** to return to Catalog. Choose **Picks** and check the count.
   Press **Ctrl+Shift+E** to copy those Picks to a folder outside your photo
   library. Shadowroom verifies the originals, companions and sidecars it
   copies. **Reveal** opens the result.

**Need a different selection?** Right-click a photo and choose **Export Photo…**
to copy it alone. **Ctrl+E** copies the current photo or selection, including any
selected Rejects. Existing destination files keep their names.
[Check what gets exported](docs/guide/review.md#export-the-photos).

## A workspace for the first pass

| Catalog | Compare |
| --- | --- |
| ![Catalog grid with two Picks, one Reject and three unreviewed photos](docs/images/catalog.png) | ![Compare with a mountain valley pinned on the left and the active ridge photo on the right](docs/images/compare.png) |
| Select two or more photos. Press **Enter** to review just those frames or **S** to see them together in Survey. **Show Full Folder** brings the rest back. | Click one photo, **Ctrl+click** another and press **C**. The first stays on the left. **Tab** switches sides. The underlined filename tells you which photo you're rating. |

- **Find the best frame.** [Filter by folder or camera](docs/guide/review.md#browse-one-folder-or-camera),
  [group bursts](docs/GROUPING.md) by time and similarity, or turn on
  [Closed-eye badges](docs/guide/review.md#spot-blinks-without-hiding-photos).
  [Scroll the filmstrip](docs/guide/review.md#browse-the-filmstrip) to look
  ahead while keeping the current photo active.
- **Plan a copy.** In Import, [check a range](docs/guide/import.md#check-or-skip-a-range),
  [preview a video](docs/guide/import.md#preview-a-video) or add a backup on
  another disk. Open **Naming & destinations…** to set templates and a separate
  video folder. Press **J** in Import to set this shoot's job code.
  [Choose how each day is numbered](docs/INGEST.md#daily-numbering).
- **Avoid duplicate copies.** Before importing, use
  [Deep Check](docs/guide/import.md#check-a-card-for-duplicates-before-importing)
  to find identical photos even after a rename. Already copied them twice?
  Right-click a folder and choose [Scan for Duplicates](docs/guide/duplicates.md).
  **Trash Duplicate Copies** covers every set in the scan. Review the
  [proposed keepers](docs/DUPLICATES_TRASH.md) before confirming.

[Review and export guide](docs/guide/review.md) · [What's new](docs/guide/updates.md)

<details>
<summary>See the light theme</summary>

![The same native review workspace in Shadowroom Light](docs/images/light.png)

Press **Ctrl+,** to choose a light or dark theme, change fonts or import a Zed
theme. **Apply** saves changes and keeps Preferences open. **Apply & Close**
saves and closes. **Cancel** discards changes since the last Apply.

</details>

## Keyboard shortcuts

Press **Ctrl+K** and type part of a command, folder or filename. **F1** opens
Getting Started. Right-click a photo or press **Shift+F10** for its menu.

| Key | In Catalog and Review |
| --- | --- |
| `G` / `L` / `C` / `S` / `M` | Catalog / Review / Compare / Survey / Import |
| `←` / `→` | Previous / next photo |
| `P` / `X` / `U` | Pick / Reject / clear flag |
| `1`–`5` / `0` | Set stars / clear stars |
| `6` / `7` / `8` / `9` | Red / yellow / green / blue label |
| `R` | Clear stars and flag without auto-advance. Keep the color label. |
| `Shift+A` | Toggle automatic advance |
| `Ctrl+Z` | Undo a decision |
| `Ctrl+E` / `Ctrl+Shift+E` | Export selection / export Picks in this view |
| `Ctrl+Q` | Quit from any view, including text fields and dialogs |

<details>
<summary>More shortcuts for browsing, zoom, Import and Trash</summary>

| Key | Action |
| --- | --- |
| `Enter` or `L` in Catalog | Review the current view, limited to the selection if you chose two or more photos |
| `Shift+↓` / `Shift+↑` | Extend or shrink the selection by a grid row |
| `[` / `]` | Previous / next group |
| Scroll / Shift+scroll over the filmstrip | Browse thumbnails / change the active photo |
| `B` in Review | Pin a photo for comparison |
| `Space` or `Z` in Review | Toggle Fit / 100% |
| `+` / `−` in Review | Zoom in / out |
| `Alt+1` / `Alt+2` / `Alt+4` / `Alt+0` | 100% / 200% / 400% / Fit |
| `F` / `J` in Review | Toggle focus peaking / clipping overlay |
| Ctrl+scroll in Catalog or Import | Resize thumbnails in both grids |
| Shift+click or Shift+arrows in Import | Highlight a range, then press **Space** to change its checks |
| `D` in the Import grid | Run Deep Check and exclude exact copies from New |
| `P` in an Import video preview | Open the clip in your default player |
| `Delete` / `Backspace` | Open the Trash confirmation |
| `Shift+Delete` | Open the permanent deletion confirmation |

</details>

See [all keyboard shortcuts and Creator Micro controls](docs/CONTROLS.md)
for controller mapping and calibration. Test the mapping on your own device.

## Performance

These medians measure time from a click or keypress to the visible result.
Both optimized Linux builds ran on the same Fedora 45 laptop with integrated
Intel graphics, local storage, a warm filesystem cache and fresh app profiles.

| Action on screen | 0.2.22 | 0.2.23 | Samples per build |
| --- | ---: | ---: | ---: |
| Open a folder of 96 large JPEGs, all 12 previews visible | 394 ms | 55 ms | 4 |
| Same page, all 12 thumbnails sharp | 394 ms | 308 ms | 4 |
| Step back one photo at 100% zoom | 532 ms | 14 ms | 2 |
| Open two selected photos in Compare | 261 ms | 309 ms | 2 |
| Expand 2,500 import errors, first rows visible | 436 ms | 38 ms | 4 |
| Export one small photo and its sidecar, result visible | 68 ms | 71 ms | 4 |
| Export 256 small photos and 256 sidecars, result visible | 4,690 ms | 293 ms | 4 |

The first two rows measure the same folder of 20 MP JPEGs from the moment
it opened. Embedded previews made the photos recognizable before they were
sharp. Stepping back reused a photo held in memory. Compare took longer in
this small sample, timed from pressing **C** with the pair already selected.
The export tests used 64 × 40 images. Large RAW files and camera cards can
give very different results.

[Test conditions and more results](docs/PERFORMANCE.md) · [Raw samples](docs/benchmarks/interactions-0.2.23.json) · [How to repeat the tests](docs/INTERACTION-PERFORMANCE.md#how-to-compare-builds)

<details>
<summary>Earlier measurements with the signed Fedora 45 RPM (0.2.15)</summary>

These medians come from three runs on a Core i5-10300H with integrated
graphics, new catalogs and warm local files.

<!-- measured-results:start -->
| Task | Time |
| --- | ---: |
| Index 10,000 small, synthetic photo paths | 0.663 s |
| Fill the first 30 Import tiles using embedded thumbnails | 60 ms |
| Scan all 3,337 pairs with embedded thumbnails | 113 ms |
| Finish those previews and prepare the copy plan | 578 ms |
| Scan all 3,337 pairs when the JPEGs lack EXIF | 952 ms |
| Select a photo by command | 580 µs |
| Accept a star rating by command | 200 µs |
<!-- measured-results:end -->

Import used 3,337 synthetic RAW+JPEG pairs. The timings overlap and start
with the scan. The command measurements stop at the response. Displaying a
change and saving it to disk take additional time.
[Fedora measurements](docs/benchmarks/fedora-runtime.json)

</details>

## Formats and limits

| Format | What you see |
| --- | --- |
| Camera RAW | Paired JPEG or HEIF, then an embedded JPEG, even at 100%. Sensor rendering requires a compatible LibRaw when no preview exists. |
| JPEG, PNG, WebP, BMP | Native previews |
| TIFF / BigTIFF | First page, with ICC conversion for supported integer and floating-point samples |
| JPEG XL | Integer SDR including 8- and 16-bit input and straight alpha. Animations show the first frame. |
| HEIC / HEIF / HIF | ImageIO on macOS, libheif with a compatible decoder on Linux |
| Video in Import | Camera thumbnails or, on Linux with FFmpeg, stills from supported clips. **Open in Player** plays the original externally. |

Display output is **8-bit sRGB**. Shadowroom doesn't support AVIF, HDR or
wide-gamut output, soft proofing, lens corrections or in-app video playback.
Check critical RAW detail and color in your editor.

Shadowroom prepares nearby frames while you review. By default it budgets a
quarter of physical RAM for previews, between 512 MiB and 4 GiB. You can
adjust this in Preferences. Total app memory can be higher.
[Format, color and memory limits](docs/MEDIA.md)

## Your catalog, your files

**Ratings and flags.** The [local catalog](docs/LIBRARY.md) keeps your
decisions even when a drive is disconnected. For writable local photos,
Shadowroom can also save ratings, flags and labels in a separate `.xmp` file
beside the image. A RAW and its paired JPEG share one rating and flag.
Rating a photo leaves the original, other editors' sidecars and removable
media untouched. You can [export XMP separately](docs/EXPORT.md#generate-decision-xmp).

**Saving and quitting.** The footer shows **Saving…**, **Saved** or the
number of unsaved decisions. Normal quit waits for saves, imports and exports.
If you quit with unsaved decisions, choose **Retry** or **Cancel**.
**Quit Anyway** writes a [recovery journal](docs/RECOVERY.md) for the next launch.

**Trash and deletion.** Check the photo count, file count and destination
before confirming. The dialog includes paired files and identifies shared
sidecars that will stay in place. **Enter** cancels by default. Physical
deletion is local only. A failed Trash move never triggers permanent deletion.

| Action | How to restore |
| --- | --- |
| **Delete** with the default OS Trash | Restore all files together in the system file manager. |
| **Delete** with **Preferences → Culling → Trash destination → In-app** | Files stay in place. Use **Ctrl+Z** immediately or **Restore** in Trash. |
| **Shift+Delete** | Permanent deletion bypasses both Trash destinations. There is no Undo. |

[Restore a photo or handle a partial cleanup](docs/guide/duplicates.md#restore-from-trash)

## Documentation and development

Browse the [documentation index](docs/README.md) for [import](docs/INGEST.md),
[export](docs/EXPORT.md), [themes](docs/THEMES.md), [remote review over SSH](docs/NETWORK.md)
and [desktop automation with MCP](docs/MCP.md).

Shadowroom uses Rust and [GPUI](https://www.gpui.rs/). Install the
[native prerequisites](docs/BUILD.md), then run the local checks.

```sh
scripts/dev.sh check
scripts/dev.sh test-core
scripts/dev.sh test-desktop
cargo fmt --all -- --check
```

See [Contributing](CONTRIBUTING.md) for regression tests and native checks.
[CI](.github/workflows/ci.yml) tests and builds Linux and macOS packages.
There are no Windows packages. [Release process](docs/RELEASING.md) ·
[Linux release build times](docs/LINUX-BUILDS.md)

## License and credits

Shadowroom is licensed under [Apache-2.0](LICENSE). Bundled fonts, Codicons
and dependencies retain [their own licenses](THIRD_PARTY_NOTICES.md).
The screenshots show the native app with [demo photos from Unsplash](docs/images/README.md).
