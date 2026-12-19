# Fedora RPM and DNF distribution

Shadowroom's Fedora packaging follows the existing
[typsmthng-desktop COPR workflow](https://github.com/aaditagrawal/typsmthng-desktop/blob/main/docs/fedora-copr.md):
prepare a self-contained source RPM from one committed source revision, then
compile that source RPM without networking in Fedora. The RPM contains both
`shadowroom` and `shadowroom-remote`, desktop integration, controls, fonts, and
dependency/asset license notices. It uses Fedora's native shared libraries.
DNF installs `turbojpeg` 3.1 or later for accelerated JPEG thumbnails,
fit-to-window previews and full-resolution inspection of JPEGs over 2,560
pixels on the longer side. Export is unchanged.

Starting with v0.1.7, COPR release builds target Fedora 44 and 45 on x86_64, plus Fedora 43 while COPR accepts new builds for it. These are native
Fedora RPMs, separate from the portable glibc 2.28 AppImage and tarball.

## Fedora repository

The [aaditagrawal/apps COPR project](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/)
builds the RPM without network access. GitHub publishes the release first.
Check the project's **Builds** page for your Fedora version before updating.

Enable the repository once and install Shadowroom.

```sh
sudo dnf copr enable aaditagrawal/apps
sudo dnf install shadowroom
```

For later releases, refresh the package list and upgrade.

```sh
sudo dnf --refresh upgrade shadowroom
```

If you previously enabled `aaditagrawal/shadowroom`, enable `aaditagrawal/apps` once to receive subsequent releases.

COPR signs these packages for a third-party repository. The
[Linux build report](LINUX-BUILDS.md#release-measurements) tracks the time
from GitHub checks through publication.

### Missing illustrations in the guide

Press **F1** and choose **Open User Guide** to practice with six sample photos.
A system configured with `tsflags=nodocs` skips the screenshots and
the local HTML copy. To install them for this package, clear that setting for
one transaction.

```sh
sudo dnf --setopt=tsflags= reinstall shadowroom
```

Restart Shadowroom. The illustrated guide is also available offline at
`/usr/share/doc/shadowroom/docs/guide/index.html`. A later upgrade with
`nodocs` enabled can remove the illustrations again.

## Build the source RPM

The preparation host needs Git, Cargo, a current stable Rust toolchain, uv,
`rpm-build`, GNU tar and gzip. Install pigz to compress the two archives
in parallel across CPU cores. On Fedora, run the following commands.

```sh
sudo dnf install git rust cargo uv rpm-build tar gzip pigz
bash scripts/rpm-build-srpm.sh --source-ref HEAD --output "$PWD/build/rpm-sources"
```

The selected revision must already contain the RPM scripts and template. The
script archives that committed revision; local edits and untracked files are
excluded. It refuses an existing output directory. Preparation may download
locked Cargo dependencies. The result contains the source RPM, source/vendor
archives, generated spec, and `SOURCE-PROVENANCE.json` with the source SHA,
lockfile digest, minimum Rust version, and dependency license inventory.

The checked-in `vendor/xattr` patch remains in the application source. Registry
crates use a separate `rpm-vendor` directory and relative Cargo source mapping.
Locked registry inputs use stable archive timestamps so unchanged build-script
inputs can reuse dependency caches across application commits. Source0 application
and path-dependency files retain their source commit timestamps; provenance still
records the selected revision.
For a step-by-step trace of the SRPM, offline builds, signing and publication,
see [Linux builds](LINUX-BUILDS.md).
The license inventory covers the resolved Linux build/development superset;
it does not claim every listed package is linked into the binaries.

## Rebuild and validate offline

Use a clean Fedora build environment rather than installing build dependencies
into your workstation:

```sh
mock -r fedora-44-x86_64 --rebuild build/rpm-sources/*.src.rpm
```

For CI in an already provisioned Fedora container, disable networking explicitly:

```sh
unshare --net rpmbuild --rebuild build/rpm-sources/*.src.rpm \
  --define "_topdir $PWD/build/rpm"
```

The spec declares the native build dependencies, uses `cargo --frozen` with a
fresh Cargo home, validates the desktop entry and both CLI entry points, and
checks executable build IDs. The Fedora build links the system copies of
Little CMS and SQLite. The spec checks for a dynamic SQLite dependency and
requires at least SQLite 3.50.2 to match the bindings in the locked
`libsqlite3-sys` crate. Check that minimum when updating the crate.
Portable Linux packages still include SQLite.

CI installs the main RPM in a clean, pinned Fedora
base with weak dependencies disabled and checks both CLI entry points. Include
the main `shadowroom-*.x86_64.rpm` and corresponding `.src.rpm` in the GitHub
release. This recipe disables debuginfo and debugsource packages.

For a downloaded, verified GitHub release RPM:

```sh
sudo dnf install ./shadowroom-0.2.23-1.fc44.x86_64.rpm
```

A directly downloaded RPM is installed locally; it does not configure a package
repository or provide automatic release updates. Match the package to its Fedora
target and verify the release checksum. GitHub release RPMs are not claimed to
have a Fedora/COPR signature.

## Release automation and credentials

The [Fedora COPR workflow](../.github/workflows/copr.yml) runs after Native checks
publish a verified version tag. It also accepts an owner's published-release
event or a manual **already-published tag** from the default branch. It reuses the
release's self-contained SRPM rather than rebuilding source preparation against
mutable dependency state. The publisher enables missing release chroots, preserves existing targets, and verifies the result for every submitted chroot. Older releases retain their Fedora 44 target.

The repository uses:

| GitHub repository setting | Value |
| --- | --- |
| Variable `COPR_PROJECT` | `aaditagrawal/apps` |
| Secret `COPR_CONFIG` | Complete COPR API INI configuration, supplied securely |

Provision the project, its Fedora 44 target and the GitHub settings before publication. The publisher adds active numbered Fedora x86_64 targets as COPR makes them available. [COPR's setup documentation](https://docs.copr.fedorainfracloud.org/user_documentation.html#quick-start)
describes obtaining API configuration. Secrets belong in GitHub repository
secrets, never source files, logs, release assets, or chat. The publisher validates
the Fedora HTTPS endpoint/owner, writes a temporary mode-600 configuration, and
removes it immediately after submission. Pull requests never execute this job or
receive its credentials; implementation is checked out from the default branch.

Before submitting, [copr-publish.py](../scripts/copr-publish.py) verifies:

- A published numeric release tag resolves to a commit on the default branch,
  and Native checks ran against that exact tag/SHA. Both core jobs, Linux,
  macOS, Fedora, source packaging, and GitHub publication must have succeeded.
- The release SRPM matches both `SHA256SUMS` and GitHub's asset SHA-256 digest.
  Its package identity, embedded source commit, Cargo.lock, and vendor provenance
  match the released source. Archive contents are inspected without executing or
  extracting them into the project.
- The COPR project has build targets and disabled build networking.
  Public build history contains no competing build for the same version/release
  and no unidentified active upload.

The publisher uploads the verified local SRPM bytes with no automatic POST retry,
records the build ID, and waits for that build. Existing running or successful
builds for the same EVR are reused; reused successful source archives must match
the release. A failed/cancelled build or conflicting EVR requires operator review
instead of silently creating a duplicate. A timeout does not cancel the build:
rerun **Fedora COPR** for that published tag to resume. Submission-response errors
can still mean server acceptance; inspect the project before retrying.

The sanitized publication receipt is retained as an Actions artifact; credentials
and downloaded source payloads are excluded. The isolated publishing toolchain
pins `copr-cli==2.6`, `copr==2.7`, `rpmfile==2.2.1`, and `zstandard==0.25.0`, using
uv. This follows the existing typsmthng release route while adding checksum,
source-provenance, and duplicate-submission checks.

## Runtime codecs

The RPM recommends `/usr/bin/ffmpeg` for video thumbnails and larger stills
in Import. If optional packages are disabled, install it with
`sudo dnf install /usr/bin/ffmpeg`. Codec availability varies by Fedora
installation. **Open in Player** uses the default desktop video player
independently of FFmpeg. [Preview a video](guide/import.md#preview-a-video)

The RPM uses the system LibRaw and libheif when available, with weak package
recommendations. Vulkan drivers and a desktop-portal backend come from the
operating system. The RPM does not bundle libde265 or the AppImage's codec
payload. HEVC support depends on the system's decoder availability; installing
libheif alone does not promise an HEVC decoder. See [format support](MEDIA.md).

COPR's [software and license requirements](https://docs.copr.fedorainfracloud.org/user_documentation.html#what-i-can-build-in-copr)
apply separately from Fedora's optional packaging guidelines. Keep this native
system-codec build separate from the portable codec distribution when preparing
a public COPR submission.
