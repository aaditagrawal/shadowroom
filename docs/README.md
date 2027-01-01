# Shadowroom documentation

For the current Blood edition see the [changelog](../CHANGELOG.md), [feedback map](FEEDBACK.md), [application guide](../README.md), [build steps](BUILD.md), [Fedora packages](FEDORA.md) and [module map](BLOOD.md). The illustrated guide, design specifications and historical measurements below cover the earlier release series.

## Using Shadowroom

**[Start with the illustrated user guide](guide/README.md)** to follow a shoot from six photos to two delivered picks.

| Task | Where to start |
| --- | --- |
| Set up your computer | [Install or update](guide/install.md) |
| Copy a card or selected folders | [Import, preview clips and name the shoot](guide/import.md) |
| Choose the best frames | [Review, compare and export](guide/review.md) |
| Clean up a repeated import | [Scan a folder, keep one copy and restore from Trash](guide/duplicates.md) |
| Resolve a problem | [Troubleshooting](guide/troubleshooting.md) |

## Reference

| Guide | Contents |
| --- | --- |
| [Import a shoot](INGEST.md) | Copy planning, naming, backup, verification, and eject |
| [Export](EXPORT.md) | Copy picks, XMP sidecars, collisions, and failures |
| [Keyboard and controllers](CONTROLS.md) | Shortcuts and Creator Micro mapping |
| [Themes and preferences](THEMES.md) | Fonts, Zed themes, live reload, and budgets |
| [Grouping](GROUPING.md) | Time, Visual, and Burst matching |
| [Closed eyes](CLOSED_EYES.md) | On-device closed-eye detection, badges and burst-aware auto-reject |
| [Trash and duplicates](DUPLICATES_TRASH.md) | OS/in-app Trash, confirmed permanent deletion, and exact-byte matching |
| [Media](MEDIA.md) | RAW/HEIF/JXL/TIFF support, color, alpha, and caches |
| [Recovery](RECOVERY.md) | Pending saves, retries, shutdown, and journals |
| [Remote access](NETWORK.md) | Headless agent, SSH, protocol, and offline previews |
| [MCP](MCP.md) | Connect an agent and control the desktop |
| [Library on disk](LIBRARY.md) | Folders as the source of truth, reconciliation, XMP sidecars, and "already imported" |

## Development, performance and packaging

| Guide | Contents |
| --- | --- |
| [Build from source](BUILD.md) | Linux/macOS prerequisites, packages, and codecs |
| [Blood application and kernels](BLOOD.md) | First-party packages, native integration, external libraries and verification |
| [Linux portability](PORTABILITY.md) | Bundled features, Rust backends, software frontend, and ABI checks |
| [darktable comparison](DARKTABLE.md) | Design reference for review, Trash, preferences and XMP |
| [Catalog](CATALOG.md) | Schema, metadata, pairing, and indexing |
| [Background service](SERVICE.md) | Actors, bounded queues, and shutdown |
| [Performance](PERFORMANCE.md) | Measured results, raw data, and reproduction |
| [Interaction timing](INTERACTION-PERFORMANCE.md) | What to measure for each step of a shoot, from the first thumbnail to a verified export |
| [Human design decisions](DESIGN-DECISIONS.md) | Import workflows to preserve, rationale and regression checks |
| [Human interface review](HUMAN_INTERFACE.md) | Measured design, usability and accessibility rounds, decisions, and open gaps |
| [CI performance](CI-PERFORMANCE.md) | Actions build/cache timings and reproduction |
| [Linux build pipeline](LINUX-BUILDS.md) | From commit to signed Fedora packages, with timings and cache behavior |
| [Fedora and DNF](FEDORA.md) | Native RPMs, offline source builds, and COPR setup |
| [Release process](RELEASING.md) | Checks, packaging, and publication |

Contributor setup and checks are in [CONTRIBUTING.md](../CONTRIBUTING.md).
