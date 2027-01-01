# Shadowroom

Shadowroom helps you select and deliver photographs from an existing folder or camera card. Review photos at full size, compare frames, flag keepers and export copies with sidecars. The desktop includes import, catalog and review views, video playback, filters, themes, network review and keyboard control.

[What changed](CHANGELOG.md) · [Feedback and follow-ups](docs/FEEDBACK.md) · [Blood module map](docs/BLOOD.md)

## Get started

1. Press **Ctrl+O** for a folder or **Ctrl+Shift+I** for a card. In Import use **Enter** for preview, **I** for original file properties and **D** to check a library. Review the copy plan before confirming it.
2. Select frames in Catalog and press **Enter** to review those photos. **C** compares two, **F** checks focus, and **P**, **X** and **U** pick, reject or clear a flag. Press **Shift+P** for a burst winner and **Ctrl+Z** to undo.
3. Use **Ctrl+E** for the selection or **Ctrl+Shift+E** for picks in view. Choose a separate destination and check your copies before removing anything from a card.

Use **F1** for shortcuts and **Ctrl+K** to find a command. Open **Ctrl+,** for Preferences. **Ctrl+S** applies the draft and **Ctrl+Enter** applies and closes it. See the [desktop controls](desktop-blood/README.md) for details.

The private decisions database defaults to `~/.local/share/shadowroom-blood/decisions.sqlite3`. Set `SHADOWROOM_STATE_DIR` to use a separate folder. The first start after an upgrade from 0.2 [brings over your library and preferences](engine-blood/README.md#bring-over-a-rust-catalog) and leaves the old files as they were. To add another old catalog, inspect it with `--cli catalog FILE` and import a copy with `--cli import-catalog FILE`. Decisions already made here win on conflict. Add `--with-history` to bring over its import history too. File moves, trash and permanent removal are separate operations.

```sh
scripts/blood-native/run --cli list /absolute/path/to/photos
scripts/blood-native/run --mcp --folder /absolute/path/to/photos
scripts/blood-native/run --export-controls /absolute/new/path/shortcuts.json
```

Without `--folder` the MCP server talks to a running desktop for the same user. Folder mode works through the engine. Enable exports only with an explicit destination. The remote helper serves named roots over an approved transport. The Creator Micro export writes a new file. The VIA patch command creates a separate copy of the supplied layout.

For media support use LibRaw, libheif, libjxl, FFmpeg with ffprobe, and a compatible driver. The available video and HEIC codecs depend on the system installation. The source build uses a verified SQLite amalgamation and the Fedora package links the system SQLite library. The optional read-only catalog inspector can be tested with `scripts/build-agent.sh test`.

## Build and run on Linux

Run these commands from this source tree on x86-64 Linux. The first run needs network access to fetch the pinned toolchain and packages. Build and verify use separate targets so that validation exercises the same binaries you just compiled.

```sh
make prepare
make test
make build
make verify
make workflows
scripts/blood-native/run /absolute/path/to/photos
scripts/blood-native/run --cli help
scripts/blood-native/run --mcp-config
```

`make install` registers a user-local desktop entry and commands in `~/.local/bin`. Keep the source tree in place while those launchers are registered. `make uninstall` removes launchers managed by this copy. Neither command changes file associations, catalogs or system packages. Invoking `shadowroom` or `shadowroom-blood` opens the desktop. `shadowroom-cli` and `shadowroom-engine` run the engine. `shadowroom-mcp` and `shadowroom-remote` start the corresponding protocol tools. `--mcp-config` prints a configuration for this installation without editing a client.

The desktop, image engine, MCP server and remote helper are four Blood programs. The native build uses [Mail-0 BloodUI](https://github.com/Mail-0/BloodUI/tree/150b63f09a00503fe28c4d69764e4e62eab9f5c6) with Blood 0.0.23. It draws through Dawn and uses the Linux ATK and AT-SPI accessibility bridge. Blood implements the launcher and the native adapters for rendering, input, accessibility, codecs and SQLite. They call external libraries through their native interfaces. The build requires no Rust toolchain, GPUI or Cargo workspace.

`make workflows` drives the desktop through AT-SPI on a private X server. It uses generated inputs for review, keyboard shortcuts, history, import and export on quit, eye detection, error recovery, file operations and network libraries. Run one scenario with `scripts/dev.sh workflows` followed by `default`, `guided`, `decisions`, `input`, `history`, `properties`, `drain`, `eyes`, `resilience`, `files`, `folders` or `network`.

Ctrl+Q takes priority in every view, including dialogs and text fields. Pending writes and exports finish before the application closes. Tab and Shift+Tab move through controls. `make smoke` tests keyboard focus, pointer positions, screen-reader operations, Unicode editing and save-on-quit on an isolated X11 display. `make live` connects the MCP server to a disposable running window. Both tests use generated photos. Check your own screen reader, camera and files on copies before adopting the build for production.

## Dependencies

Use Bash, GNU Make, Git, rsync, patch, curl, tar, xz, unzip, util-linux, binutils, Clang, a C++ toolchain and uv. Desktop builds need development headers for XCB and RandR, Wayland, XKB, HarfBuzz, FreeType, Fontconfig, GLib, ATK and the AT-SPI bridge. A Vulkan driver is needed at runtime. The build can reuse a Chillifries toolchain from `~/.local/share/chillifries-toolchain`. Fedora can supply signed development RPMs for missing accessibility headers without installing them globally.

Verification also uses the desktop file utilities, system Python with PyGObject, Atspi and Pillow, Xvfb and xvfb-run, D-Bus, the AT-SPI registry, xdotool, xmodmap and ImageMagick. Set `BLOOD_SMOKE_OUTPUT` to a private absolute directory to retain test captures and control lists.

## Disk use and reproducible builds

Shadowroom and Photonic can share the verified compiler, renderer and package downloads. The toolchain lives in `$BLOOD_NATIVE_HOME` or `$XDG_CACHE_HOME/blood-photo`, normally `~/.cache/blood-photo`. Temporary stages get private compiler object stores that are discarded on exit. Linux input support for F13–F24, Menu, key releases and right click uses a hash-checked Clang overlay and a temporary copy of BloodUI. The checkout and dependency cache retain their original source bytes.

The five release programs in `target/blood-native/bin` are the Blood launcher, desktop, engine, MCP server and remote helper. Keep the adjacent shared library, assets and notices with the executables. Create a clean source archive with a new output path. These commands also let you inspect linked libraries or measure a clean compilation without changing the current release.

```sh
make archive OUTPUT=/absolute/unused/path/shadowroom-blood-source.tar.xz
uv run --no-project python scripts/audit-blood.py --binaries target/blood-native/bin
uv run --no-project python scripts/benchmark-builds.py --command build --samples 1
```

## Install

### Fedora

```sh
sudo dnf copr enable aaditagrawal/apps
sudo dnf install shadowroom
```

`sudo dnf upgrade --refresh` moves an installed 0.2 or `shadowroom-blood` to this version. Quit Shadowroom first. See [Fedora packages](https://github.com/aaditagrawal/shadowroom/blob/main/docs/FEDORA.md) for what changes and how to go back.

The signed x86-64 packages share `blood-photo-runtime`. They use a separate Blood adapter over the upstream Blood window host for the same application views, and do not redistribute the Mail-0 checkout. Use the native build above for that implementation.

## Reference

- [Desktop controls and accessibility](desktop-blood/README.md)
- [Engine, catalogs, import and media limits](engine-blood/README.md)
- [MCP](mcp-blood/README.md) and [remote review](remote-blood/README.md)
- [Build guide](docs/BUILD.md)

## License and credits

Shadowroom is licensed under [Apache-2.0](LICENSE). Bundled fonts, Codicons and dependencies retain [their own licenses](THIRD_PARTY_NOTICES.md).

<!-- repository-only -->
## More in the full repository

- [Fedora packages](docs/FEDORA.md) and [contributing](CONTRIBUTING.md)
- [Illustrated guide to earlier releases](docs/guide/README.md) and [design notes](docs/README.md). Older screenshots, benchmark results and installation steps describe those releases. The illustrated guide uses [demo photos from Unsplash](docs/images/README.md).
