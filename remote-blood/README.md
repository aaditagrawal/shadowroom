# Shadowroom remote helper in Blood

`shadowroom-remote` serves approved photo folders over standard I/O and includes a desktop client for [protocol version 1](https://github.com/aaditagrawal/shadowroom/blob/b2282184cc64a6de1f8519b626034650606f0fae/docs/NETWORK.md#protocol-version-1). The desktop can browse saved metadata, view JPEG previews and save decisions while disconnected. No operation writes to a photo folder.

## Build and test

Run from the Shadowroom checkout with Blood 0.0.23 and a private build directory.

```sh
export BLOOD=/absolute/path/to/blood BLOOD_CC=/absolute/path/to/clang
export SHADOWROOM_REMOTE_STAGE=/absolute/path/to/private-stage
bash remote-blood/build.sh /absolute/path/to/shadowroom-remote
uv run --offline --script remote-blood/check.py /absolute/path/to/shadowroom-remote /absolute/work/folder
```

Use `SHADOWROOM_REMOTE_VERB=check`, `test` or `lint` to select the corresponding compiler command. The build stages picture kernels and the catalog XMP parser from `../kernels`. The helper targets Linux x86-64 and links libc and libm. RAW, JPEG XL and HEIF can use installed runtime codecs. The tests require the script's Pillow dependencies in the uv cache for an offline run. They generate all pictures and use local children over pipes with stand-ins for SSH.

## Serve an approved library

```sh
shadowroom-remote serve --stdio --no-discover --root /approved/photos --state-dir /private/state
```

Each directory needs its own `--root`. **The helper never discovers drives.** A command containing only `serve --stdio` fails. Put state outside every root, on trusted local storage. By default the agent uses `$XDG_DATA_HOME/shadowroom-remote` or `~/.local/share/shadowroom-remote`. It holds a device ID, a lock, revision manifests, temporary scan checkpoints and a JPEG cache. Each state directory supports one active agent.

The agent resolves configured roots once, holds their descriptors and rejects replaced roots. All later component opens and folder listings use confined descriptors without following symlinks. Requests cannot traverse parents or use absolute paths. Hidden names, links and special entries are skipped during indexing. The server opens no socket and starts no processes.

## Connect from the desktop

Use a trusted, explicitly configured SSH alias with an already verified host key. The client takes one local JSON object of at most 64 KiB. This example uses a placeholder alias.

```json
{
  "ssh_alias": "studio.invalid",
  "remote_command": "shadowroom-remote serve --stdio --no-discover --root '/approved/Photo Library' --state-dir /private/state"
}
```

An optional `device_id` requires that exact device. The executable can also be an absolute path ending in `/shadowroom-remote`. Only the rooted serve command, its state directory and numeric cache/decode options are accepted. Remote photo names never enter the SSH command. SSH runs in batch mode with strict host key checks, agent forwarding disabled, forwarding cleared and no local command. Host configuration and the executable search path are trusted local inputs. A changed device ID for a previously saved alias and command stops the operation. Verify any replacement explicitly before using a separate cache.

Run each operation as an argument vector on a worker. Serialize operations per cache. Its parent must exist and the cache is created private (0700) if missing. The examples show shell syntax for the same arguments.

```sh
cfg=/private/host.json
cache=/private/shadowroom-cache
shadowroom-remote client roots --config "$cfg" --cache "$cache"
# Use the opaque id returned in roots, then a key.relative_path from index.
root=REPORTED_ROOT_ID
shadowroom-remote client index --config "$cfg" --cache "$cache" --thumbs 40 --limit 40 -- "$root"
shadowroom-remote client sync --config "$cfg" --cache "$cache" -- "$root"
shadowroom-remote client list --config "$cfg" --cache "$cache" --offset 40 --limit 40 -- "$root"
shadowroom-remote client preview --config "$cfg" --cache "$cache" --kind Fit -- "$root" "trip/a.jpg"
shadowroom-remote client preview --config "$cfg" --cache "$cache" --offline --kind Fit -- "$root" "trip/a.jpg"
shadowroom-remote client decide --config "$cfg" --cache "$cache" --rating 4 --flag pick -- "$root" "trip/a.jpg"
shadowroom-remote client decide --config "$cfg" --cache "$cache" --reset -- "$root" "trip/a.jpg"
```

Pass flags before `--` so photo names beginning with dashes stay literal. Read JSON lines on stdout, diagnostics on stderr and check for exit status 0 before displaying a completed result.

| Operation | Result |
| --- | --- |
| `roots [--offline]` | One object with `device_id`, `renderer`, `availability` and `roots`. Each root has `id`, `volume_id`, `identity_kind`, `path` and `label`. |
| `index ROOT [--analyze] [--progress]` | Scan, optionally generate missing thumbnail hashes on the agent, then sync. |
| `sync ROOT` | Apply changes since the last successful sync without scanning. `--full` on index or sync requests a new complete snapshot after a reset or changed history. |
| `list ROOT` | Read the saved catalog without starting SSH. |
| `preview ROOT PATH [PATH...]` | Return a local `path`, `kind`, `cache_hit` and `preview` object with JPEG dimensions and provenance. `--kind` accepts `Thumbnail`, `Fit` (default) and `Full`. `--offline` forbids a connection on a miss. |
| `decide ROOT PATH` | Update a local decision without SSH. Returns the effective `decision`, `source_decision` and `decision_origin`. |

`index`, `sync` and `list` sort by relative path, apply `--offset` and `--limit` (0–250000), and emit one `type=photo` object per selected photo. Each carries the full `key`, `metadata`, `device_id`, `revision`, `source_decision` and `decision_origin`. A local `path` and `kind` appear only for a validated cached preview. A final `type=synced` object gives `count` for the full library, `returned` for this window, `revision` and `errors`. A positive error count indicates missing or unreadable items. `--thumbs N` on index or sync warms the first N items of that window (default 0, maximum 4096). Explicit per-photo refusals do not discard other previews.

`availability` is `live` or `cached_offline`. A warm preview is served before opening SSH. A higher cached tier can satisfy a request for a smaller one. Treat every metadata path as a remote identity. Open only the separate top-level JPEG path, which can be evicted at the next invocation. A miss never triggers an original-file download. There is no remote export, XMP writer or fallback to a local original.

For a viewport or offline selection, `preview` accepts up to 256 distinct paths under one root. It checks every path against the catalog before connecting and fetches only missing tiers in one session. Multiple paths return one line per image in input order with an additional `relative_path`. A batch that cannot fit the JPEG budget fails before printing any paths. Successfully cached previews remain available.

With `index --progress`, drain stderr concurrently with stdout. In addition to ordinary diagnostics, stderr then carries JSON objects with `type=progress`, `operation` (index or analyze), `phase`, `scanned`, `indexed`, `unchanged`, `errors`, `elapsed_ms` and optional `reused`. A `terminal` value of true ends that phase. Wait for the normal `synced` summary on stdout and successful exit before treating the catalog as current.

## Decisions, cache and recovery

- The agent reads UTF-8 XMP packets up to 4 MiB. A filename-specific packet such as `a.jpg.xmp` takes precedence over `a.xmp`. Both `.xmp` and `.XMP` are supported. An ambiguous shared stem is skipped. Missing or damaged fields preserve prior decisions. XMP changes alone can advance a revision.
- `decide` accepts any combination of `--rating 0..5`, `--flag none|pick|reject`, `--label none|red|yellow|green|blue|purple` and `--trashed true|false`. The first edit starts with the current source decision and persists the resulting decision locally. `--reset` by itself restores the latest source values. Local decisions follow device, root, volume and relative path across content changes, deletions and reappearance.
- A cancelled scan publishes no partial revision. The next scan walks the tree again and can reuse bounded camera metadata for up to 32768 matching photos. It checks both members of a pair and reads current XMP. `progress.reused` counts those rows within `indexed`. Missing or damaged checkpoints cause a fresh read.
- The client checks each streamed record and publishes the complete catalog and cursor atomically after the terminal revision. An interrupted stream leaves the prior snapshot intact. The per-root catalog is limited to 250000 photos and 256 MiB. Each request including its streamed response has a five-minute deadline by default. Set `--timeout-seconds 1..3600` for a different deadline.
- `--cache-budget-mb` defaults to 2048 MiB on the client and 4096 MiB on the agent. The client evicts JPEG and metadata pairs together, separately from catalogs and decisions. Zero clears managed JPEG entries. Requesting a local preview path requires a positive budget. Names include the device, renderer, full source and companion fingerprints and tier. Cached bytes, dimensions and RAW provenance are checked on read.

## Protocol and limits

The server supports `hello`, `list_roots`, `index`, `analyze`, `photos`, `preview`, `read_range`, `stat`, `cancel`, `ping`, `flow_control` and `credit`. Protocol range reads are capped at 1 MiB. The desktop client only uses metadata and preview requests. Malformed framing ends the session. Agent manifests from the original helper retain their device ID, photo IDs, revisions and history. SQLite catalogs and earlier preview directories are left alone.

JPEG, PNG, WebP, BMP and TIFF are decoded upright. Matrix profiles are converted to sRGB. Table profiles are ignored. RAW prefers paired JPEG/HEIF, then an embedded preview, then sensor rendering with `libraw_r`. Full refers to the selected representation at native resolution. JPEG XL and HEIF use `libjxl` and `libheif`. HEIC requires an HEVC plugin. AVIF and video are unsupported.

When an older agent promises sensor-only RAW Full previews via `preview_provenance_v2`, the client enforces that claim and keeps those files separate from JPEG-first Full previews. Full replies without a rendering note are marked as having unverified provenance, including after an offline reopen.

Scanning and decoding share one thread. The server handles cancellation, credit, pings and previews between files. Decoding a single picture cannot be interrupted. Source fingerprints use size and millisecond mtime. `--decode-budget-mb` (64–65536, default 2048) is an estimate. The decoder checks JPEG XL dimensions before allocating the full pixel buffer. A reduced JPEG preview can fit a smaller budget. A refused Full request can be retried after increasing the budget. Files over 512 MiB cannot be previewed.

For manual diagnostics, `probe --ssh HOST --remote-cmd CMD --index ROOT --fetch-thumbs N [--out DIR] [--cache-dir DIR]` accepts a trusted operator command. With a cache it reports repeat-thumbnail hits and wire bytes. The desktop client uses the more restrictive host file above. Tests exercise the protocol via generated local peers only.

The build shares `engine-blood/codec_still.blood` and the picture kernels with the local engine. Remote representation selection and memory checks live in `picture/`.
