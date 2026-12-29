# Contributing

Start with the [build guide](docs/BUILD.md) and [documentation index](docs/README.md).
Keep changes focused and explain the behavior being changed, how it was checked,
and any platform limitations.

Before changing an established workflow, check the
[human design decisions](docs/DESIGN-DECISIONS.md). If a proposed change would
reverse one, ask for human input and record the new decision and its rationale.
Keep the matching regression test up to date.

## Local checks

For routine desktop edits, use `scripts/dev.sh check`, then
`scripts/dev.sh run -- /path/to/photos`. These use `dev-fast` for quick UI edits;
`scripts/dev.sh --profile dev-perf run -- /path/to/photos` also optimizes hot
codecs. `test-core` defaults to `dev-test`, which optimizes Shadowroom as well
while retaining development assertions and overflow checks. Keep incremental
compilation enabled locally; CI disables it for cache size.

The [development workflow](docs/BUILD.md#local-development) includes the command
matrix, optional MBX/Wild setup, ordinary Cargo equivalents, Linux native-library
environment, first-profile costs and benchmark reproduction. Runner/linker
options are per command; release keeps the production ThinLTO settings. Before
submitting, run the checks relevant to the change, including full regression and
native checks where appropriate:

```sh
cargo fmt --all -- --check
scripts/dev.sh test-core
scripts/dev.sh release
scripts/dev.sh test-desktop
for script in scripts/*.sh; do
  bash -n "$script" || exit
done
bun scripts/check-docs.ts
bun test scripts/tests
```

`test-core` includes the integration tests for import, remote protocol, round
trips, image analysis and persistence, with native color and codecs. CI also runs
the media tests with the other feature sets and without the Blood kernels.
To target a regression, append its filter to `test-core`, or use
`scripts/dev.sh test-core --lib module::test_name -- --exact`. Tests marked `ignored`
need explicit fixtures or measure workloads; read their requirements before
running them. The desktop tests need native development dependencies but do not
substitute for opening the app on a real desktop.

### Which tests to write and keep

Every test costs time on each push, so a test should be able to fail for a mistake
someone could make in our code. Please do not add tests that:

- check what the compiler already checks, or that a removed feature is still gone;
- repeat a constant, label or default from the code they test;
- test GPUI, serde, SQLite or another library instead of Shadowroom;
- repeat a case that a broader or randomized test covers;
- time something without failing. Keep a benchmark only if a document uses it.

Wait for the state a test needs, with a generous deadline. Do not assume that the
first event is the right one or that a busy machine is quick. Random comparisons
need enough rounds to reach every branch, not more; list the special cases by hand.

A comment that starts with `Good test:` marks a test that caught a real mistake and
says which one. Do not delete or weaken such a test unless another covers the same
mistake. Add the comment when one of yours catches something.

Linux native checks use private XDG directories and only control their own
application process. Run them on an X11/Xwayland desktop with `DISPLAY` set:

```sh
uv run --no-project python scripts/native-smoke.py --binary target/release/shadowroom
uv run --no-project python scripts/native-extended.py \
  --binary target/release/shadowroom --agent target/release/shadowroom-remote
uv run --no-project python scripts/native-path-picker.py --binary target/release/shadowroom
uv run --no-project python scripts/native-import-preferences.py --binary target/release/shadowroom
uv run --no-project python scripts/native-import-loupe.py --binary target/release/shadowroom
uv run --no-project python scripts/native-feedback.py \
  --binary target/release/shadowroom
uv run --no-project python scripts/native-reset.py \
  --binary target/release/shadowroom
```

### Offline user guide

Edit the chapters under [docs/guide](docs/guide/README.md). The desktop app
embeds the Markdown. The browser version uses the same chapters plus
`scripts/guide-template.html`, `scripts/guide-exercises.html` and the CSS and
JavaScript beside `index.html`. Regenerate and check the file before committing.

```sh
bun scripts/build-guide.ts
bun scripts/build-guide.ts --check
bun scripts/check-docs.ts
```

Open `docs/guide/index.html` directly. No server is required. The optional
offline test accepts a packaged HTML path as its argument. Set `CHROME_PATH`
to the path of an installed Chrome or Chromium executable, or use the
Chromium installed for Playwright.

```sh
uv run --no-project --with playwright==1.65.3 python scripts/test-guide.py
```

On an isolated X11 desktop, run `uv run --no-project python scripts/native-guide.py`
with `--binary` pointing to the executable and `--output` pointing to a new
directory. It exercises upgrade notes, guide search, the practice sheet,
Deep Check and Undo, and quitting from the dialogs.

### Desktop workflows

Other `native-*.py` scripts cover specific media, ingest, packaging, and recovery
paths; use `--help` for required fixtures. Run them with `uv run --no-project
python`. Build and release scripts use Bun, except the COPR publisher and the CI
planner that shares its safety rules. Neither is needed to run the application.

`native-interactions.py` checks Apply/Cancel/Escape, restart persistence, and
Shift+Up/Down selection with real XTEST events. It additionally needs xdotool,
ImageMagick, and Tesseract; an authenticated Xvfb with a software Vulkan driver
provides repeatable input delivery when a compositor restricts injection.

`native-import-loupe.py` uses the same tools to check the visible Properties
panel against a RAW file with a smaller JPEG companion. It also checks zoom,
filtered navigation, preserved checks and read-only sources.

`native-feedback.py` uses the same X11/XTEST, ImageMagick and Tesseract setup to
exercise the startup guide, selected Review subset, draggable Catalog/import
scrollbars, partial time-group selection, caret blinking and editing, JPEG-first
zoom, neighboring-frame read-ahead and focus peaking. It creates private fixtures
and records evidence under a fresh temporary directory
(or a new `--output` directory). Run it against the newly built desktop binary.

`native-reset.py` checks R, the Reset button, the command palette and automation;
atomic Undo/Redo; label preservation; no automatic advance; Catalog/Review/Compare
selection scope; text-input isolation; and durable restart. It uses the same
X11/XTEST and OCR prerequisites and creates its own disposable sources.

## Source layout

| Path | Responsibility |
| --- | --- |
| `src/desktop.rs`, `src/desktop/` | Native workspace and import UI |
| `src/media.rs`, `src/raw_render.rs`, format modules | Decoding, color, previews, and budgets |
| `src/catalog.rs`, `src/service.rs`, `src/workspace.rs` | Catalog, background work, and review state |
| `src/ingest/`, `src/ingest.rs` | Copy planning, verification, and import history |
| `src/remote/`, `src/network.rs`, `src/bin/` | Headless agent, protocol, and desktop connections |
| `tests/` | Integration and regression coverage |
| `scripts/`, `packaging/` | Native acceptance and release tooling |
| `assets/`, `vendor/` | Original assets, licensed resources, and the xattr patch |

Keep catalog, cache, and generated evidence outside source photo folders.
Preserve read-only originals, report failed saves, and keep slow I/O off the UI
thread. Add regression coverage when changing these contracts. Keep all required
license notices when changing dependencies or assets.

Generated build output, local evidence, catalogs, and release archives are ignored.
Documentation screenshots and published benchmark data belong under `docs/`.
See [release checks](docs/RELEASING.md) before preparing an artifact.
