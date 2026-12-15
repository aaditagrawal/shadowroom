# Shadowroom

Shadowroom is a native photo culling app for Linux and macOS. Review a shoot,
compare frames, flag picks, and carry your decisions into the next editor.

[Install](#install) · **[User guide](docs/guide/README.md)** · [Latest release](https://github.com/aaditagrawal/shadowroom/releases/latest) · [Troubleshooting](docs/guide/troubleshooting.md)

## Install

### Fedora (x86_64)

Enable the [aaditagrawal/apps COPR](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/) once, then install and launch Shadowroom.

```sh
sudo dnf copr enable aaditagrawal/apps
sudo dnf install shadowroom
shadowroom
```

If DNF doesn't recognize `copr`, run `sudo dnf install dnf5-plugins` and retry.
To update an existing installation, run `sudo dnf --refresh upgrade shadowroom`.
If you used the old `aaditagrawal/shadowroom` repository, enable
`aaditagrawal/apps` first. See [Fedora packages](docs/FEDORA.md) for supported
versions and system codecs.

### Other Linux distributions (x86_64)

Download the [AppImage](https://github.com/aaditagrawal/shadowroom/releases/download/v0.2.10/Shadowroom-0.2.10-x86_64.AppImage).
Run these commands in the download folder.

```sh
chmod +x Shadowroom-0.2.10-x86_64.AppImage
./Shadowroom-0.2.10-x86_64.AppImage
```

If AppImage mounting is unavailable, download the [Linux archive](https://github.com/aaditagrawal/shadowroom/releases/download/v0.2.10/shadowroom-0.2.10-linux-x86_64.tar.gz)
and install it under `~/.local` with Python 3 available.

```sh
tar -xzf shadowroom-0.2.10-linux-x86_64.tar.gz
cd shadowroom-0.2.10-linux-x86_64
./install.sh
~/.local/bin/shadowroom
```

Both packages require glibc 2.28 or newer, a desktop session and a Vulkan driver.
They include the [RAW and HEIF codecs](docs/MEDIA.md).

### macOS (Apple silicon)

Download the [macOS archive](https://github.com/aaditagrawal/shadowroom/releases/download/v0.2.10/Shadowroom-0.2.10-macos-arm64.zip),
unzip it, and drag **Shadowroom.app** into **Applications**. Open Shadowroom
from Applications. The app requires macOS 12 or later and is signed ad hoc
without Apple notarization.

The [release page](https://github.com/aaditagrawal/shadowroom/releases/latest)
includes SHA-256 checksums and source archives. To compile Shadowroom yourself,
follow the [build guide](docs/BUILD.md).

## Get started

**[Walk through your first shoot with screenshots →](docs/guide/README.md#your-first-shoot)**

| What do you want to do? | Guide |
| --- | --- |
| Install or update on Fedora, other Linux distributions or macOS | [Installation](docs/guide/install.md) |
| Copy selected folders, set a job code or verify a backup | [Import a shoot](docs/guide/import.md) |
| Find an earlier copy of a photo before importing it | [Deep Check](docs/guide/import.md#check-a-card-for-duplicates-before-importing) |
| See video thumbnails or open a clip in your player | [Preview a video](docs/guide/import.md#preview-a-video) |
| Check focus, compare frames and deliver the keepers | [Review and export](docs/guide/review.md) |
| Scan one folder and keep one copy per set | [Duplicates and Trash](docs/guide/duplicates.md) |

Press **F1 → Open User Guide** to try the sample shoot, search for a command or enlarge a screenshot. To use the [interactive guide](docs/guide/index.html) outside the app, open `docs/guide/index.html` from a local copy of this repository. It works offline. [What's new in this release](docs/guide/updates.md)

- **Import from Folder…** (Ctrl+I) scans the folders you choose and their
  subfolders. On KDE Plasma, tick each folder or press Space. If another
  desktop limits you to one folder, press Ctrl+K and choose **Import from
  Multiple Folders…**. Filter by **Photos** or **Videos**. Double-click a
  photo to inspect it, click to zoom, then press **Esc** to return. Choose a
  destination outside the source folders and click **Import**.
- **Preferences → Import** remembers your filename and subfolder templates,
  library, backups and video folder. From an open shoot, click **Naming &
  destinations…** to go there. Press **J** in Import to set this shoot's job
  code. It clears when you start the job. If your template uses `{seq_day:4}`,
  [choose how each day is numbered](docs/INGEST.md#daily-numbering).
- **Import from Card…** (Ctrl+Shift+I) scans camera folders on a mounted card.
  Select a specific card under **Drives**.
- **Open Folder…** (Ctrl+O) lets you review photos in place without copying.
  Passing a folder on the command line does the same.

On macOS, use Cmd in place of Ctrl. Press **P** to pick a photo, then use
**Export** to copy your picks. **Ctrl+K** opens the command palette.

![Shadowroom reviewing a lakeside photograph, with histogram, five-star rating, pick flag, and filmstrip](docs/images/review.png)

## A workspace for the first pass

- **Review at your pace.** Grid, loupe, pinned comparison, and Survey views;
  keyboard decisions, optional automatic advance, stars, and color labels.
  On-device closed-eye detection can flag, and optionally reject, blinks.
- **Keep a shoot together.** Pair RAW+JPEG/HEIF companions and group nearby frames
  by time or visual similarity. Burst grouping refines as previews arrive.
- **Import with a plan.** Browse a card or folder by day and session, show only new photos,
  preview names and folders, send videos to their own folder, copy to a library
  and backup destinations, verify copies, and resume interrupted work.
- **Clean up duplicates.** Right-click a folder and choose **Scan for Duplicates**.
  Review all the exact matches, then use **Trash Duplicate Copies** to keep one
  per set with a single confirmation. [See how keepers are chosen](docs/DUPLICATES_TRASH.md).
  Optional in-app Trash leaves files in place.
- **Take your decisions onward.** Decisions are saved to XMP sidecars beside your
  photos, and your folders stay the source of truth. Copy picks with their
  companions or export XMP sidecars to a separate destination. Existing
  destination files are preserved.
- **Make it yours.** Resizable sidebars, three bundled fonts, light/dark themes,
  and Zed theme imports. Explore preferences, then Apply or Cancel your changes.
  Control the desktop through MCP or review remote sources with the SSH agent.

<table>
  <tr>
    <td><img src="docs/images/compare.png" alt="Pinned comparison of two mountain photographs" width="680"></td>
    <td><img src="docs/images/catalog.png" alt="Photo catalog with picks, ratings, and labels" width="680"></td>
  </tr>
  <tr>
    <td><strong>Compare</strong> — keep a reference beside the next candidate.</td>
    <td><strong>Catalog</strong> — see the shoot and its decisions together.</td>
  </tr>
</table>

<details>
<summary>See the light theme</summary>

![The same native review workspace in Shadowroom Light](docs/images/light.png)

</details>

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| `←` / `→` | Previous / next photograph |
| `P` / `X` / `U` | Pick / reject / clear flag |
| `0`–`5` | Star rating; zero clears |
| `R` | Reset stars and pick/reject without advancing; keep color label |
| `6` / `7` / `8` / `9` | Red / yellow / green / blue label |
| `G` / `L` / `C` / `S` | Catalog / Review / Compare / Survey |
| Enter or `L` in Catalog | Review the folder; two or more selected photos limit Review to that selection |
| `B` | Pin comparison reference |
| Space or `Z` in Review | Fit / 100% |
| `P` in an Import video preview | Open the clip in your default player |
| `D` in the Import grid | Compare all source photos with local copies and previous imports |
| Cmd/Ctrl+Shift+E | Export picks in the current view |
| `+` / `−` | Increase / decrease zoom |
| `F` / `J` | Toggle focus peaking / clipping overlay |
| Alt+`1` / `2` / `4`, Alt+`0` | 100% / 200% / 400% zoom, Fit |
| `F1` | Getting Started guide |
| Shift+`↓` / Shift+`↑` | Extend / shrink selection by a grid row |
| `[` / `]` | Previous / next group |
| Cmd/Ctrl+Z | Undo decision |
| Delete / Backspace | Confirm moving selected photos to the configured Trash |
| Shift+Delete | Confirm permanent deletion, bypassing Trash |

See [keyboard and Creator Micro controls](docs/CONTROLS.md) for the complete
controller mapping and calibration guide. Physical controller validation remains
a hardware test.

## Performance

These application measurements describe the 0.1.0 release. Build and cache tuning
for 0.1.1 is documented separately in [CI performance](docs/CI-PERFORMANCE.md).

Measured on an **Intel Core i5-10300H, Fedora Linux 45, native X11/Xwayland**, using
the optimized release build. Three independent runs each indexed **10,000
synthetic photo paths** into a fresh catalog.

<!-- measured-results:start -->
| Measurement | Result |
| --- | ---: |
| Index 10,000 synthetic paths, median | 0.278 s |
| Photo selection, median / p95 | 0.58 / 6.41 ms |
| Star-rating acceptance, median / p95 | 0.22 / 1.97 ms |
| Peak process RSS across all three runs | 204 MiB |
<!-- measured-results:end -->

The fixture uses 16 hardlinked 128×80 BMPs with warm OS page caches. Command
timings include MCP transport; a rating response accepts the edit before its
durable save. These measurements cover catalog/command behavior, not RAW decode,
camera-card throughput, or frame presentation. [Methodology, raw samples, and reproduction commands](docs/PERFORMANCE.md) are included.

## Formats and limits

| Media | Display path |
| --- | --- |
| JPEG, PNG, WebP, BMP | Native preview pipeline |
| TIFF / BigTIFF | First page; supported integer/float samples and ICC conversion |
| JPEG XL | Integer SDR, including 8/16-bit input and straight alpha; first animation frame |
| HEIC / HEIF / HIF | ImageIO on macOS; libheif with a compatible decoder on Linux |
| Camera RAW | Paired JPEG/HEIF or embedded JPEG for Fit and zoom; LibRaw fallback when no preview exists |

Zoom inspection prefers the camera JPEG over RAW sensor development.
Nearby frames are read ahead for comparison, including while zoomed.
Automatic preview memory uses a quarter of physical RAM, bounded to 512 MiB–4 GiB;
manual limits remain available in Preferences. The budget covers admitted media
work, not total process RSS. RAW fallback support depends on LibRaw.

In Import, videos can show camera thumbnails and, on Linux with FFmpeg,
stills from supported clips. Use **Open in Player** to watch the original.

Display output is **8-bit sRGB**. HDR/wide-gamut output, soft proofing, lens
corrections, in-app video playback, and AVIF are outside this release. See
[media and color behavior](docs/MEDIA.md) for exact format restrictions.

## Your catalog, your files

Catalog, settings, and caches use the operating system's local application-data
directories. A disconnected drive does not remove its catalog entries; cached
previews can remain available offline. The footer distinguishes pending, failed,
and saved changes. Normal quit waits for saves and accepted exports; failed writes
remain visible for retry, and quitting with them offers Retry, Cancel or Quit
Anyway (restored from the recovery journal at next launch). See [recovery and durability](docs/RECOVERY.md).

Shadowroom saves ratings, flags and labels in the catalog and writes XMP
sidecars beside local photos. It leaves original images, other applications’
sidecars and removable media untouched. See [Library on disk](docs/LIBRARY.md)
for sidecar ownership and backup details.

**Delete** defaults to the operating system's Trash. The confirmation freezes the
selected photo groups and shows photo/file counts, source folders, and the
destination. RAWs, paired companions, and recognized sidecars are included;
restore them through the OS file manager. **Preferences → Culling → Trash
destination → In-app** keeps files in place and supports Restore and decision
Undo instead. **Shift+Delete** requests permanent deletion with its own explicit
confirmation. Cancel is selected by default; Enter cancels, and Tab then Enter
confirms. Unavailable Trash never silently falls back to permanent deletion.
Physical deletion is local-only; partial failures remain visible. See
[Trash and duplicates](docs/DUPLICATES_TRASH.md).

The startup **Getting Started** guide explains the workflow, shortcuts, color
labels, time groups and caching. Reopen it with **F1** or **?**; Preferences → Help
controls whether it appears at startup. In Catalog, double-click a photo to review
the full folder at that image. **Enter/L** also opens the full folder for zero or
one selected photo, at the outlined photo; select multiple
photos first to review only that set. **Show Full Folder** leaves a subset, and
**G** returns to Catalog. Right-click a photo (or press Shift+F10) for Open in Review,
Survey, Compare, decisions, Show in Files and deletion actions. Preferences **Apply**
commits and stays open; **Apply & Close** also closes the pane. Cancel
discards only changes made since the last Apply; Escape asks before discarding.

## Documentation and development

Shadowroom is built in Rust with [GPUI](https://www.gpui.rs/). Follow the
[build guide](docs/BUILD.md) for native prerequisites, source builds and
the local development workflow.

[Import](docs/INGEST.md) · [Export](docs/EXPORT.md) · [Themes](docs/THEMES.md) ·
[Remote access](docs/NETWORK.md) · [MCP](docs/MCP.md) · [All guides](docs/README.md)

```sh
cargo test --locked --no-default-features
cargo test --locked --bin shadowroom
cargo fmt --all -- --check
```

[CI](.github/workflows/ci.yml) checks core/integration behavior and builds native
Linux/macOS packages. [Contributing](CONTRIBUTING.md) covers local checks;
[releasing](docs/RELEASING.md) covers packaging and platform validation. Windows
packages are not provided. macOS distribution signing/notarization is separate
from the default ad-hoc package signature.

## License and credits

Shadowroom is licensed under [Apache-2.0](LICENSE). Bundled fonts, Codicons, and
dependencies retain their own licenses; see [third-party notices](THIRD_PARTY_NOTICES.md).
Screenshots show the native application with demo photographs from Unsplash.
[Image credits and provenance](docs/images/README.md).
