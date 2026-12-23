# Blood kernels

Shadowroom's computing code is also written in [Blood](https://blood-lang.org/)
and linked into the app as a C library. It covers previews, JPEG, TIFF, HEIF
and JPEG XL pixels, color, closed eyes, the preview cache, overlays, metadata,
import planning, sorting, filtering, grouping and sidecars. The source is in
[`kernels/`](../kernels), and [`src/kernels/`](../src/kernels) calls it.

The Rust versions remain. A build without Blood uses them, and so does an older
CPU or a kernel that fails. Both must give the same result, down to the byte;
the tests compare them. Set `SHADOWROOM_BLOOD=0` to use Rust only.

## What stays in Rust

Blood 0.0.19 is an early pre-release. Three of its limits decide what moves:

- A failed run-time check returns zero and skips Blood's cleanup. Code that owns
  a file, lock, thread or database transaction must stay in Rust. This covers
  copying, verifying, moving, trashing and every SQLite write.
- Its hash functions are unaudited, so verification keeps the Rust BLAKE3 crate.
- Its interface toolkit lacks file dialogs and right click on Linux, and its
  SQLite package cannot write existing catalogs. GPUI and SQLite stay.

A port that measured slower than Rust was dropped.

## Build

```sh
uv run --no-project python scripts/fetch-release-inputs.py \
  --kind blood-linux-x86_64 --output .local/release-inputs
scripts/build-kernels.sh
LCMS2_STATIC=1 cargo build --locked --release --features desktop,blood
```

The script checks the pinned compiler's SHA-256 and builds without a network,
with a local Clang or in a Podman container. Repeat it after editing `kernels/`.

| Build | Kernels |
| --- | --- |
| Portable Linux archive and AppImage, x86-64 | Blood |
| Fedora RPM and COPR | Rust |
| macOS | Rust |
| Linux on Arm | Rust; Blood has a library target, not tried |

Kernels need AVX2 and the other x86-64-v3 instructions. The app checks first.

## Add a kernel

Export a function that takes slices and numbers and has no side effects. Return
1 when done, 2 or more for another valid outcome, and 0 or less for a failure.
Wrap it in `src/kernels/`, keep the Rust version, and test that both agree. In
tests a failing kernel panics. In the app it prints a line, uses Rust, and stays
off after three failures.

Measurements are in [Performance](PERFORMANCE.md#blood-kernels).
