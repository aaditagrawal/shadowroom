# Third-party notices

Shadowroom's original code is licensed under Apache License 2.0; see `LICENSE`.
The following independently licensed assets and dependencies retain their
original terms. Their inclusion does not imply endorsement by their authors.

## Photonic and the Blood native adapters

The Blood launcher in `scripts/blood-native/launcher`, the Linux accessibility layer in `desktop-blood/assist.blood`, the
`ax_*.blood` modules and `desktop-blood/scripts/ax-abi.sh` are adapted
from Photonic for Shadowroom's control tree and event loop. The Dawn
adapter in `scripts/blood-native/renderer` and the Linux input overlays
in `scripts/blood-native` also draw on Photonic's Apache-2.0 implementation.
Shadowroom extends it with Blood callbacks for X11 and Wayland key releases,
pointer dispatch and mixed accessibility states. These changes use the
[Apache License 2.0](LICENSE). Dawn and WebGPU retain their own licenses
in the renderer directory.

## Fonts

The bundled font files are unmodified upstream releases distributed under the
[SIL Open Font License 1.1](https://openfontlicense.org/).

| Font | Copyright notice | Upstream |
| --- | --- | --- |
| DM Sans | Copyright 2014 The DM Sans Project Authors | https://github.com/googlefonts/dm-fonts |
| DM Mono | Copyright 2020 The DM Mono Project Authors | https://github.com/googlefonts/dm-mono |
| Geist Mono | Copyright 2024 The Geist Project Authors | https://github.com/vercel/geist-font |

Full copyright and license texts are retained in `assets/fonts/<family>/OFL.txt`
in the source tree and `licenses/fonts/<family>/OFL.txt` beside this notice in
distribution packages. Font files are bundled alongside those original licenses.
`assets/fonts/README.md` records download sources and `SHA256SUMS` records the
bundled originals. These fonts are not relicensed under Shadowroom's license.
The one-glyph `assets/fonts/symbols/ShadowroomSymbols-Regular.ttf` (the rating
star) is not third-party: it is original Shadowroom artwork under `LICENSE`.

## Codicons

Shadowroom uses SVG artwork from [Visual Studio Code Codicons](https://github.com/microsoft/vscode-codicons),
by Microsoft and contributors, under the
[Creative Commons Attribution 4.0 International Public License](https://creativecommons.org/licenses/by/4.0/).
The top-level Codicons SVG files retain upstream geometry. Shadowroom's
`assets/icons/shadowroom/trash-restore.svg` adapts Codicons `trash.svg`: it retains
the lid, handle and bin outline and replaces the two slats with an up arrow.
That adapted artwork remains under CC BY 4.0. The app also selects, scales and
colors icons when rendering. Other artwork identified as original in
`assets/icons/README.md` is under Shadowroom's Apache-2.0 license. No Microsoft
trademarks or endorsement are granted. The full Codicons license is
`assets/icons/LICENSE` in source and
`licenses/Codicons-CC-BY-4.0.txt` beside this notice in packages. The upstream
[legal notice](https://github.com/microsoft/vscode-codicons#legal-notices)
distinguishes its CC BY 4.0 artwork/content from its MIT-licensed program code;
Shadowroom bundles the SVG artwork. Packages retain the icon provenance table
and adapted SVG under `licenses/icons/`.

## Closed-eye detection models

Closed-eye detection embeds two unmodified upstream model files from
`assets/models/`; neither is relicensed under Shadowroom's license:

- **YuNet** face detector (`face_detection_yunet_2023mar.onnx`), Copyright (c)
  2020 Shiqi Yu, from [OpenCV Zoo](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet),
  under the MIT License (`assets/models/LICENSE-YuNet-MIT.txt`).
- **MediaPipe Face Mesh V2** landmarks (`face_landmarks_detector.tflite`,
  extracted unchanged from MediaPipe's `face_landmarker.task`), Copyright The
  MediaPipe Authors, under the Apache License 2.0
  (`assets/models/LICENSE-MediaPipe-Apache-2.0.txt`).

`assets/models/README.md` records sources and checksums. Packages copy it and
both license texts to `licenses/models/`. No Google or OpenCV endorsement is
implied.

## Blood kernels

Packages built with the `blood` feature link code compiled from `kernels/` by
the [Blood](https://blood-lang.org/) compiler, including parts of Blood's
standard library and runtime, Copyright (c) 2026 Anomaly, under the MIT License.
Blood's license and its own third-party notices are in `kernels/licenses/`.
Packages copy them to `licenses/blood/`.

## Historical xattr compatibility patch

Earlier Rust releases vendored xattr 0.2.3, Copyright (c) 2015 Steven Allen, licensed
under MIT or Apache License 2.0. Those releases changed the missing-attribute errno
alias on Linux and Android from ENOATTR to ENODATA, preserving the other platform
implementations. That source and its original license files belonged to the earlier
packages. The Blood build does not include xattr.

## JPEG decoder

`kernels/jpeg/` is adapted from the JPEG decoder in the `image` package of
[Blood](https://github.com/anomalyco/blood), under the MIT License below. Its
transforms, chroma filters and colour conversion reproduce the arithmetic of
[libjpeg-turbo](https://libjpeg-turbo.org/), whose decoder is based in part on
the work of the Independent JPEG Group. No libjpeg-turbo code is included.

```text
MIT License

Copyright (c) 2026 Anomaly

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Blood build dependencies

The source build uses the upstream SQLite amalgamation in a private stage.
SQLite is [in the public domain](https://www.sqlite.org/copyright.html).
The BloodUI window host and Blood runtime are fetched at build time.
Dawn, WebGPU, fonts, icons and the embedded detector models retain their
upstream notices. The script `scripts/audit-blood.py --binaries` lists
the linked system libraries for a particular build.

## Historical compiled dependencies

The following inventory describes earlier Rust packages.


Experimental portability builds additionally use moxcms for Rust ICC conversion,
heifer (including its HEVC/container crates) for Rust HEIC decoding, and x11rb
with font8x8 for the CPU/X11 prototype. These components retain their upstream
licenses and are included in the generated dependency inventory for the selected
manifest/features. Standalone tools carry their own Cargo lockfiles; the notice
collector accepts `--manifest-path` and `--target` for those builds.

Rust dependencies, including GPUI, and their bundled native components retain
their respective upstream licenses. Packaging creates `licenses/dependencies/`
with available upstream LICENSE, LICENCE, COPYING, COPYRIGHT and NOTICE files,
including nested native-component notices, from the locally resolved Cargo
sources. `licenses/dependencies.json` records package versions, SPDX expressions,
upstream repositories and the collected file paths. It includes the resolved
build/development dependency superset as well as runtime dependencies, without
claiming every listed package is linked into the executable.

For crate archives that omit workspace-level licenses, supplemental texts are
retained in `assets/licenses/dependencies/` and copied with the package. Each
`SOURCES.json` records URLs, SHA-256 hashes and provenance, distinguishing exact
published commits from later upstream license texts or standard SPDX texts.
These preserve available upstream attribution without downloading anything
during packaging. SeaHash's archive omits its standalone copyright/license file
and its upstream rejects unauthenticated retrieval; its entry explicitly retains
the published MIT declaration and authors alongside the standard MIT text.
Some older Objective-C helper archives likewise omit standalone texts; their
entries preserve the published authors/license declarations and clearly identify
the accompanying standard MIT or Apache-2.0 text.

The inventory explicitly records packages without a separate notice file;
declared license expressions alone are not substituted for upstream copyright
notices. `Cargo.lock`, copied into packages, identifies the dependency versions.
System shared libraries remain supplied by the operating system; the package's
`shared-libraries.txt` records their dynamic loader references.
