# Blood application and native integration

The Linux x86-64 source build uses Blood 0.0.23. It produces five executables beside the Dawn library, fonts and license files. The optional catalog inspector builds separately.

| Package | What it owns |
| --- | --- |
| [Launcher](../scripts/blood-native/launcher/main.blood) | Installed aliases, arguments, local helper paths and MCP configuration |
| [Desktop](../desktop-blood/README.md) | BloodUI views, input, accessibility, preferences, workers and automation |
| [Renderer adapter](../scripts/blood-native/renderer/adapter) | Dawn compatibility, GPU callbacks, X11 and Wayland event handling |
| [Engine](../engine-blood/README.md) | Local media, catalog decisions, import receipts, file verification and recovery |
| [MCP](../mcp-blood/README.md) | Standard input and output for the live window or a selected folder |
| [Remote](../remote-blood/README.md) | Remote review, approved roots and local preview caching |
| [Kernels](../kernels) | Image processing, file planning and catalog algorithms |
| [Inspector](../agent) | Optional read-only SQLite catalog report |

## Where the native boundary sits

The desktop uses [Mail-0 BloodUI at the pinned revision](https://github.com/Mail-0/BloodUI/tree/150b63f09a00503fe28c4d69764e4e62eab9f5c6). The build verifies the compiler and dependency graph and prepares private copies for host integration. The checked-out dependency and shared package store keep their original bytes.

- **Window and input.** The [Blood callbacks](../scripts/blood-native/renderer/adapter/src/input_host.blood) handle extended keys, key release, repeat and secondary clicks. The [Linux overlay](../scripts/blood-native/linux-input.patch) wires the upstream C host to those callbacks. The [WebGPU declarations](../scripts/blood-native/renderer/wgpu.h) map SDK calls to the [Blood adapter](../scripts/blood-native/renderer/adapter/src/adapter.blood). [ABI checks](../scripts/blood-native/renderer/abi.h) compare layouts against Dawn during compilation.
- **Accessibility and change notifications.** The [accessibility bridge](../desktop-blood/assist.blood) uses Blood callbacks into ATK, AT-SPI and GSettings. A build helper reads the installed ATK layouts. [GIO subscriptions](../desktop-blood/folder_events.blood) listen for mount, open source folder and imported theme changes. Direct folder watches are nonrecursive. Ctrl+R remains available for nested or unreported changes.
- **Media and data.** Blood handles codec selection, preview fallbacks, camera metadata, video subprocesses and [SQLite calls](../engine-blood/sqlite/sqlite.blood). The build verifies and stages upstream SQLite C sources for the engine and inspector. System codecs, FFmpeg, Dawn, the upstream UI runtime and Linux libraries retain their own implementations.
- **Tooling.** Shell and Python handle builds, asset generation, packaging and integration tests. The checkout’s `scripts/blood-native/run` forwards to the Blood launcher. Installed aliases target the executable directly.

## Check the boundary

Follow the [build guide](BUILD.md). After `make build`, run the following command.

```sh
uv run --no-project python scripts/audit-blood.py --binaries target/blood-native/bin
```

The audit inventories Blood source files including manifests and tests, checks the permitted build and test files, reports the external SQLite input and native interface files, and inspects the linked ELF executables. It rejects unexpected application scripts, native source files, Cargo inputs and known obsolete runtime dependencies. It does not establish that every third-party library is written in Blood.

In the full repository the standalone kernel development helper has its own pinned compiler. The desktop and engine build directly from kernel sources. Use `scripts/build-agent.sh test` for the optional inspector.

## Add a kernel

Keep image routines deterministic and explicit about ranges, pixel formats and bounds. Put processing work off the event thread. Cover empty inputs, malformed data and realistic image sizes. Add a test for the engine command that consumes the result. Use generated input or redistributable fixtures and check that originals retain their initial bytes.
