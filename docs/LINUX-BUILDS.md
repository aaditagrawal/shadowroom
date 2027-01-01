# Where Linux release time goes

> **Historical results for the Rust edition.** Measurements, paths and reproduction steps here refer to that version. See the [current build instructions](BUILD.md), [Blood components](BLOOD.md) and [Fedora distribution](FEDORA.md) for the current release.

Shadowroom 0.2.15 spent **18m34s** in CI, including **11m06s** in COPR.
GitHub reused both Linux build environments and their compiled dependencies.
COPR built the source RPM from scratch on Fedora 43, 44 and 45. Fedora 44
finished last. Its worker spent three seconds getting a VM and 475 seconds
compiling with four CPUs. The three workers ran in parallel.

Across [fourteen releases](#release-measurements), total CI time ranged from
17m04s to 37m39s. GitHub cache hits, how long COPR takes to allocate machines
and how many CPUs each worker receives all affect the result. The
[recent release breakdown](#recent-release-breakdown) separates these costs.
[Runtime measurements](PERFORMANCE.md) cover the installed application.

The trace below follows the original 0.2.2 pipeline on 15 December 2026.
All times are UTC.

The [main run](https://github.com/aaditagrawal/shadowroom/actions/runs/49461505722)
took **17m03s**. The [tag run](https://github.com/aaditagrawal/shadowroom/actions/runs/49465246502)
took **15m10s**, including [COPR build 11492865](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11492865/).
Together that is **32m13s** of pipeline time. A further 11m07s elapsed between
the main run finishing and the tag run starting. That interval was outside CI.

## From commit to source RPM

1. Preflight checks the application and compatibility lockfiles, release inputs,
   workflow helpers, shell syntax and docs. Core tests, Fedora, portable Linux,
   macOS and the public source archive then run concurrently.
2. The Fedora job builds a pinned Fedora 44 environment. On the Ubuntu host
   it archives the selected Git commit, vendors locked Cargo sources, records
   notices, the lock digest and source revision, expands the spec and runs
   `rpmbuild -bs`. The resulting 142.3 MiB SRPM holds the spec, application
   archive and vendor archive. The separate public source tarball has a
   different purpose and does not replace the SRPM.
3. The job rebuilds that SRPM without container networking, checks both CLI
   entry points, desktop metadata and ELF build IDs, then installs the binary
   RPM into a fresh pinned Fedora base with weak dependencies off. This tests
   dependency resolution without the compiler environment masking omissions.
4. The portable Linux job uses AlmaLinux 8 for the glibc 2.28 baseline.
   It builds and tests the desktop, bundles verified codecs and their sources,
   checks the ABI, packages the tarball and AppImage and launches the actual
   AppImage under Xvfb. Its compiled dependencies are separate from Fedora's.

| Parallel job in the main run | Elapsed | Largest steps |
| --- | ---: | --- |
| Fedora 44 | 16m37s | 460s builder, 39s SRPM, 440s binary build and install |
| Portable Linux | 11m56s | 156s builder, 492s Rust, desktop tests and codecs |
| macOS package | 9m44s | 417s native build, 80s desktop tests |
| Ubuntu core | 5m26s | 109s core, 87s native, 86s experimental, 20s X11 |
| macOS core | 5m36s | 153s core, 120s native |
| Public source | 10s | Archive and checksum |

The main run started at 04:14:59 and finished at 04:32:02. Fedora set the
finish time. Its 460s builder step included a **349s DNF layer**. Inside
the 440s RPM step, Cargo took **388s**. On portable Linux the three main
parts of the 492s step were 335s for Cargo, 49s for desktop tests and roughly
108s for codecs and checks. Step durations overlap across rows.

## From tag to installable repository

The tag run started at 04:43:09. It checked the exact commit, successful
main-branch push, required jobs and four unexpired artifact digests. It
promoted those artifacts, recorded provenance and published
[0.2.2](https://github.com/aaditagrawal/shadowroom/releases/tag/v0.2.2)
at 04:43:50. The publisher rechecked release and source identities, archive
digests, lockfile and existing builds for this version. It uploaded the
verified local SRPM once with binary build networking disabled.

| Time | What happened |
| --- | --- |
| 04:44:13 | COPR recorded the [submission](https://copr.fedorainfracloud.org/api_3/build/11492865). |
| 04:44:31–04:44:39 | The [source worker](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/srpm-builds/11492865/) obtained the uploaded SRPM and read its spec, version and eligible architectures. |
| 04:44:39–04:45:13 | Source handoff, dist-git import and scheduling. Public logs bound this interval but do not isolate the time for each operation. |
| 04:45:13 | The three x86_64 workers started in parallel using the same COPR dist-git revision. |
| 04:56:22 / 04:56:50 / 04:57:59 | Fedora 43, 45 and 44 finished respectively. The last chroot set the wall time. |
| 04:58:19 | GitHub finished after checking chroot outcomes and saving the receipt. |

Each worker requested a VM, checked the builder, fetched the imported spec
and the two source archives, and ran [Mock](https://github.com/fedora-copr/copr/blob/a6d3f45e1ab16f17cd30a7e17c752d6053dca9d4/rpmbuild/copr_rpmbuild/builders/mock.py#L177).
Mock bootstrapped the distribution, installed a minimal buildroot,
rebuilt the distribution-specific SRPM, reset the chroot, installed the
spec's BuildRequires and ran the RPM stages. Fetching inputs and installing
build dependencies precede offline compilation. The spec unpacked the
sources, built both executables with frozen Cargo resolution, staged files,
ran checks and generated the RPM. COPR collected the logs and packages,
[signed the RPMs](https://github.com/fedora-copr/copr/blob/a6d3f45e1ab16f17cd30a7e17c752d6053dca9d4/backend/copr_backend/background_worker_build.py#L706)
and [published the updated repository through Pulp](https://github.com/fedora-copr/copr/blob/a6d3f45e1ab16f17cd30a7e17c752d6053dca9d4/backend/copr_backend/pulp.py#L513).
Clients can then refresh DNF metadata and verify the signed package.

| Worker logs | CPUs | Whole worker | Cargo within worker | Everything else |
| --- | ---: | ---: | ---: | ---: |
| [Fedora 43](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-43-x86_64/11492865-shadowroom/) | 4 | 669s | 552s | 117s |
| [Fedora 44](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-44-x86_64/11492865-shadowroom/) | 4 | 766s | 633s | 133s |
| [Fedora 45](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-45-x86_64/11492865-shadowroom/) | 4 | 697s | 566s | 131s |

For Fedora 44, allocation and initial setup took about 8s, initial Mock
setup through `rpmbuild -bs` took 31s, the binary Mock run reported 697s
including Cargo, and result transfer through publication took about 21s.
The remaining seconds include transitions and cleanup. In this build the
downloadable `build.log.gz` and `state.log.gz` stop at the target SRPM.
Use `builder-live.log.gz` for the binary build, `hw_info.log.gz` for CPU count,
and `backend.log.gz` for VM allocation, signing and Pulp. Reading just the
SRPM log misses most of the work.

## What can change the critical path

- The previous release was 15 days earlier. All five Rust caches missed.
  GitHub [removes inactive caches after seven days by default](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching#usage-limits-and-eviction-policy).
  Cold builds need a fast path even when the previous release succeeded.
- A cache hit can still redo all the compilation. The [0.2.1 run](https://github.com/aaditagrawal/shadowroom/actions/runs/46377614670)
  restored an exact Fedora cache of 811 MiB, then logged 563 Cargo compile
  lines. Portable Linux logged six. Changing only the versioned parent of
  the extracted RPM sources reproduced the invalidation locally. Cargo's
  stored path fingerprint for a vendored crate changed despite identical bytes.
- Cargo took 83% of the longest COPR worker. It used all four advertised
  CPUs. Shortening polling changes when GitHub reports completion, with no
  effect on when DNF can fetch the package. COPR [advises against requesting
  special builders](https://docs.copr.fedorainfracloud.org/user_documentation/powerful_builders.html)
  for jobs this short because of queue and provisioning costs.
- Warm GitHub build directories cannot accelerate the separate clean COPR
  workers. Build settings in the source RPM can. Keep source-only builds,
  Fedora hardening and package checks, signed repositories, all active
  targets, exact-commit promotion and single-submission safeguards.

## Changes to the Linux jobs

- The [builder action](../.github/actions/linux-builder/action.yml) builds each
  pinned base and its RPM dependencies from the Containerfile alone. A successful
  main push can supply that image for 28 days, even across a long gap between
  releases. A changed recipe or a missing, expired or unverified artifact falls
  back to Docker and DNF. The loader checks the producing run and the download
  digest before using the image. Builder archives are outside the release
  artifact names. They contain no checkout, Cargo output or credentials.
- The installed package inventory, toolchain and build settings separate
  compiled caches. The patched xattr cache also covers the patch bytes and
  Cargo inputs, ignoring only a matching change of Shadowroom's own version
  in both files. A cache hit never substitutes an older application's binary.
- The Fedora rehearsal always unpacks the new SRPM offline, at a stable
  absolute vendor path in a fresh workspace. Only the compilation target is
  reused. COPR still reads its own relative source map and needs no cache.
  Parallel gzip speeds source preparation when available. DNF can fetch up to
  12 packages concurrently in the CI images and installation test.
- The Linux Cargo configuration (formerly `packaging/linux/release.toml`) keeps
  ThinLTO and uses eight code generation units. Versions 0.2.3 and 0.2.4
  built Shadowroom at level 3 with dependencies at level 2. Starting in
  0.2.5 both use level 2. Fedora passes global flags that take precedence
  over [Cargo profile settings](https://doc.rust-lang.org/cargo/reference/profiles.html).
  The spec removes just those two overrides. It keeps package notes, frame
  pointers and other distribution flags. The EL8 build and desktop tests use
  the same configuration. The Linux profile leaves macOS and ordinary
  developer builds unchanged.

## Release measurements

These [recorded timings](benchmarks/linux-builds.json) use UTC creation and
completion timestamps for each successful GitHub run. COPR is inside the
tag run. The total adds main and tag time, excluding the interval between
them. The three distribution builds overlap, so the last one to finish
determines when all three are available.

| Release | Main checks | Tag including COPR | COPR alone | Total CI time | Between runs |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0.2.2 | [17m03s](https://github.com/aaditagrawal/shadowroom/actions/runs/49461505722) | [15m10s](https://github.com/aaditagrawal/shadowroom/actions/runs/49465246502) | [13m46s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11492865/) | 32m13s | 11m07s |
| 0.2.3 | [6m02s](https://github.com/aaditagrawal/shadowroom/actions/runs/49480811024) | [13m23s](https://github.com/aaditagrawal/shadowroom/actions/runs/49483572020) | [11m13s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11493105/) | 19m25s | 13m25s |
| 0.2.4 | [6m36s](https://github.com/aaditagrawal/shadowroom/actions/runs/49489516980) | [17m53s](https://github.com/aaditagrawal/shadowroom/actions/runs/49491562790) | [16m03s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11493255/) | 24m29s | 6m52s |
| 0.2.5 | [9m52s](https://github.com/aaditagrawal/shadowroom/actions/runs/49514121418) | [16m16s](https://github.com/aaditagrawal/shadowroom/actions/runs/49516502057) | [13m37s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11493718/) | 26m08s | 3m14s |
| 0.2.6 | [5m26s](https://github.com/aaditagrawal/shadowroom/actions/runs/49521958337) | [11m38s](https://github.com/aaditagrawal/shadowroom/actions/runs/49523105155) | [9m54s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11493889/) | 17m04s | 1m02s |
| 0.2.7 | [8m48s](https://github.com/aaditagrawal/shadowroom/actions/runs/49609698465) | [21m12s](https://github.com/aaditagrawal/shadowroom/actions/runs/49612081307) | [19m33s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11495916/) | 30m00s | 2m44s |
| 0.2.8 | [18m38s](https://github.com/aaditagrawal/shadowroom/actions/runs/49619381579) | [19m01s](https://github.com/aaditagrawal/shadowroom/actions/runs/49623234432) | [17m09s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11496418/) | 37m39s | 0m05s |
| 0.2.9 | [8m06s](https://github.com/aaditagrawal/shadowroom/actions/runs/49625691498) | [23m43s](https://github.com/aaditagrawal/shadowroom/actions/runs/49627405116) | [21m48s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11496653/) | 31m49s | 0m12s |
| 0.2.10 | [6m40s](https://github.com/aaditagrawal/shadowroom/actions/runs/49641285010) | [14m05s](https://github.com/aaditagrawal/shadowroom/actions/runs/49642729563) | [12m24s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11497970/) | 20m45s | 0m33s |
| 0.2.11 | [5m56s](https://github.com/aaditagrawal/shadowroom/actions/runs/49651209956) | [15m34s](https://github.com/aaditagrawal/shadowroom/actions/runs/49652429187) | [13m38s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11500518/) | 21m30s | 0m12s |
| 0.2.12 | [5m41s](https://github.com/aaditagrawal/shadowroom/actions/runs/49666055034) | [12m49s](https://github.com/aaditagrawal/shadowroom/actions/runs/49667152189) | [10m49s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11501909/) | 18m30s | 0m24s |
| 0.2.13 | [7m46s](https://github.com/aaditagrawal/shadowroom/actions/runs/49671207864) | [13m07s](https://github.com/aaditagrawal/shadowroom/actions/runs/49672600856) | [11m03s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11504076/) | 20m53s | 0m17s |
| 0.2.14 | [7m37s](https://github.com/aaditagrawal/shadowroom/actions/runs/49678249493) | [16m06s](https://github.com/aaditagrawal/shadowroom/actions/runs/49679486573) | [13m51s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11505268/) | 23m43s | 0m13s |
| 0.2.15 | [5m55s](https://github.com/aaditagrawal/shadowroom/actions/runs/49683003617) | [12m39s](https://github.com/aaditagrawal/shadowroom/actions/runs/49683987991) | [11m06s](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/build/11505373/) | 18m34s | 0m20s |

The 0.2.2 checks missed all Rust caches. The [first run with the new Linux
settings](https://github.com/aaditagrawal/shadowroom/actions/runs/49478812929)
took 13m08s with fresh Linux builders and compiled caches. The Fedora job
fell from 16m37s to 9m23s. Portable Linux took 12m49s, **53s longer** than
in the original run. Cargo in that job took 402s compared with 335s before.
The fast warm runs below depend on successful cache reuse.

| Main job or step | 0.2.2 | 0.2.3 | 0.2.4 | 0.2.5 | 0.2.6 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fedora 44 job | 997s | 322s | 314s | 423s | 309s |
| Fedora build environment | 460s | 31s | 54s | 51s | 56s |
| Fedora SRPM | 39s | 26s | 17s | 18s | 23s |
| Fedora Cargo build | 388s | 169s | 149s | 275s | 128s |
| Portable Linux job | 716s | 315s | 277s | 573s | 240s |
| Ubuntu core job | 326s | 341s | 265s | 293s | 198s |

The 0.2.3 Fedora build compiled only Shadowroom. In 0.2.4 a change to
Ubuntu test concurrency invalidated the patched xattr cache in both Linux
package jobs. They rebuilt xattr, zed-async-tar, gpui_http_client and GPUI.
The Linux xattr keys now include the package recipes, compiler, installed
packages, Cargo inputs and patched source while excluding unrelated workflow
edits. Cargo still checks the compiler flags when restoring dependencies.
In 0.2.4, Ubuntu core tests used up to four CPUs. The three media
configurations took 77s, 77s and 78s, down from 102s, 100s and 102s.
The macOS package set the finish time for that main run.

For 0.2.5 both Linux image recipes and the Cargo profile changed. Fedora
compiled 563 crates and portable Linux logged 564 compilation steps,
including tests. Portable Linux finished last. Main took 7m11s less than
0.2.2, which also rebuilt both Linux packages from scratch. DNF mirror
speeds and runner availability varied. The [local comparison](#choosing-the-025-linux-settings)
isolates the compiler and SQLite changes.

In 0.2.6 both jobs loaded the saved images and got exact hits for xattr.
The new Fedora SRPM rebuilt only Shadowroom. Portable Linux compiled
Shadowroom once for release and once for its tests. No dependency crates
recompiled in either job. Image reuse alone did not always save time.
Preparing the Fedora builder from the saved image took 56s against 51s
to prepare it from scratch in the previous run.

COPR starts clean for every release. Elapsed time includes worker allocation,
package installation and publication, which vary across builders. The
following pairs show **Cargo seconds / total worker seconds**.

| Distribution | 0.2.2 | 0.2.3 | 0.2.4 | 0.2.5 | 0.2.6 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fedora 43 | 552 / 669 | 453 / 561 | 738 / 922 | 626 / 757 | 428 / 543 |
| Fedora 44 | 633 / 766 | 497 / 627 | 718 / 858 | 455 / 577 | 433 / 554 |
| Fedora 45 | 566 / 697 | 430 / 551 | 414 / 536 | 384 / 501 | 402 / 518 |

The [Fedora 43 worker](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-43-x86_64/11493255-shadowroom/)
and [Fedora 44 worker](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-44-x86_64/11493255-shadowroom/)
each reported two CPUs for 0.2.4. The [Fedora 45 worker](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-45-x86_64/11493255-shadowroom/)
reported four, as did all six earlier workers. The RPM set Cargo's job count
to match each allocation. A single source RPM took 8m56s on the Fedora 45
worker and 15m22s on Fedora 43. For 0.2.5, Fedora 43 received two CPUs
again and finished last. Fedora 44 and 45 each received four.
For 0.2.6, all three received four CPUs. The fifteen workers in the table used Fedora's
rustc 1.100.0.
The two-CPU workers reported AMD EPYC 7302 processors and the four-CPU
workers reported Intel Xeon Platinum 8488C processors. Machine allocation,
host load and source changes limit comparisons across releases.

### Recent release breakdown

| Release | Fedora 44 job | Fedora Cargo | Portable Linux job | Portable Cargo | macOS arm64 job |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0.2.7 | 510s | 376s | 330s | 194s | 490s |
| 0.2.8 | 386s | 263s | 268s | 139s | 1,054s |
| 0.2.9 | 280s | 131s | 358s | 185s | 469s |
| 0.2.10 | 299s | 136s | 299s | 172s | 383s |
| 0.2.11 | 295s | 140s | 310s | 139s | 338s |
| 0.2.12 | 307s | 173s | 317s | 180s | 291s |
| 0.2.13 | 324s | 179s | 324s | 136s | 451s |
| 0.2.14 | 288s | 136s | 300s | 175s | 421s |
| 0.2.15 | 257s | 132s | 237s | 116s | 328s |

In 0.2.7 the Fedora package gained a TurboJPEG runtime requirement.
A changed RPM recipe invalidated the compiled cache. The Fedora cache
key (formerly `scripts/ci-plan.py`) introduced in 0.2.8 separates runtime requirements
and the clean installation test from compilation inputs. It still covers
the build requirements, build commands, vendoring and patch files. The new
key started cold. Both 0.2.7 and 0.2.8 compiled 563 crates. Adding the
FFmpeg recommendation in 0.2.9 kept the cache warm. From 0.2.9 through 0.2.15,
Fedora compiled only Shadowroom. The portable job compiled Shadowroom
once for release and again for its desktop tests.

The tag waits for all required jobs. In 0.2.8 the [macOS package
job](https://github.com/aaditagrawal/shadowroom/actions/runs/49619381579/job/152810789340)
spent 646s building the app and 335s building and running the desktop
tests. Like 0.2.7 and 0.2.9, it missed the patched xattr cache. Its old key
changed with the application version. From 0.2.10 the job uses the same
version normalization as Linux and includes the target, toolchain and patch.
A [follow-up build](https://github.com/aaditagrawal/shadowroom/actions/runs/49644657765/job/152900773588)
restored that key and reused xattr. Cargo still rebuilt zed-async-tar,
gpui_http_client and GPUI. These runs used different hosted machines, so
the timings cannot isolate the cache savings.

**What happened on COPR.** Each cell lists seconds waiting for a VM,
seconds in Cargo and total worker seconds. Allocation and compilation
are both included in the total. The worker clock starts when the backend
marks a chroot as starting, before it has a machine.

| Release | Fedora 43 | Fedora 44 | Fedora 45 |
| --- | ---: | ---: | ---: |
| 0.2.7 | 318 / 440 / 877 | 318 / 453 / 892 | 318 / 645 / 1,106 |
| 0.2.8 | 198 / 668 / 989 | 198 / 438 / 744 | 198 / 615 / 944 |
| 0.2.9 | 438 / 674 / 1,248 | 438 / 475 / 1,045 | 318 / 384 / 816 |
| 0.2.10 | 68 / 492 / 688 | 88 / 463 / 673 | 108 / 386 / 614 |
| 0.2.11 | 6 / 638 / 768 | 6 / 437 / 571 | 6 / 601 / 738 |
| 0.2.12 | 3 / 473 / 595 | 3 / 444 / 565 | 3 / 436 / 580 |
| 0.2.13 | 3 / 494 / 620 | 3 / 443 / 571 | 3 / 432 / 566 |
| 0.2.14 | 3 / 477 / 600 | 3 / 545 / 692 | 3 / 624 / 761 |
| 0.2.15 | 3 / 430 / 542 | 3 / 475 / 602 | 3 / 409 / 529 |

For [0.2.9 on Fedora 43](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-43-x86_64/11496653-shadowroom/),
the backend took 438s to allocate a two-CPU VM. The [same target on
0.2.10](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-43-x86_64/11497970-shadowroom/)
waited 68s for four CPUs. That accounts for 370s of the 564s change in
COPR elapsed time before any compiler work.

For 0.2.10 the [uploaded SRPM](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/srpm-builds/11497970/)
matched the [release](https://github.com/aaditagrawal/shadowroom/releases/tag/v0.2.10)
and CI artifact byte for byte. It took 56s from submission until the
workers started. Fedora 43 finished last. Its 688s break down into about
70s before remote launch, 28s in the Mock source build, 492s in Cargo,
66s of other binary build work, 9s of other remote work and 24s to
collect, sign and publish. The individual values are rounded. The tag
job finished 21s after COPR.

In 0.2.11 all three VMs took six seconds to allocate. Fedora 43 and
45 received two CPUs each and Fedora 44 received four. The [source RPM](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/srpm-builds/11500518/)
matched the GitHub artifact byte for byte. The [Fedora 43 worker](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-43-x86_64/11500518-shadowroom/)
started 50s after submission. Of its 768s, roughly 8s went to allocation and
setup, 31s to the source build, 638s to Cargo, 62s to the rest of the binary
build, 7s to other remote work and 23s to collecting, signing and publishing.
Rounding accounts for the extra second. The GitHub tag run ended 28s after
COPR finished.

For 0.2.12 the [source RPM](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/srpm-builds/11501909/)
again matched the verified GitHub artifact byte for byte. The workers started
54 seconds after submission. Each received four CPUs. Fedora 43 spent about
4s on allocation and setup, 27s on the source build, 473s in Cargo, 60s on
the rest of the binary build, 9s on other remote work and 22s on retrieval,
signing and publication. Its 165s reduction in Cargo time accounts for most
of the 169s reduction in COPR time. The release profile stayed the same.

For 0.2.13 the [source RPM](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/srpm-builds/11504076/)
matched the GitHub release byte for byte. All three workers started 43s after
submission and received four CPUs each. Fedora 43 finished last. Its 620s
included 4s for allocation and setup, 25s for the source build, 494s for
Cargo, 67s for the rest of the binary build, 8s for other remote work and
22s for retrieval, signing and publication. GitHub completed the tag run
12s after COPR. The slower macOS package job accounted for most of the
increase in main checks. Both Linux jobs completed in 324s.

For 0.2.14, all workers began 70s after submission. Fedora 45 received
two CPUs and finished last. Its 761s included 39s for the source build,
624s for Cargo, 62s for the rest of the binary build and about 24s for
retrieval, signing and publication. Both four-CPU workers finished sooner.
The [source RPM](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/srpm-builds/11505268/)
matched the verified GitHub artifact byte for byte. The GitHub tag run
finished 21s after COPR.

For 0.2.15 all three workers began 64s after submission and each received
four CPUs. The [uploaded source RPM](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/srpm-builds/11505373/)
matched the verified GitHub release byte for byte. Fedora 44 finished last.
Its 602s included about 4s for allocation and setup, 32s for the source
build, 475s for Cargo, 61s for the rest of the binary build, 8s for other
remote work and 22s for retrieval, signing and publication. GitHub finished
6s after COPR. We verified the signed packages and used DNF to upgrade
0.2.14 on each Fedora version.

### Where the 9m54s went

COPR received 0.2.6 at 10:53:27. The [source worker](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/srpm-builds/11493889/)
ran from 10:53:46 to 10:53:54. The uploaded source RPM had the same
SHA-256 as the CI artifact's SRPM and the [GitHub release](https://github.com/aaditagrawal/shadowroom/releases/tag/v0.2.6)
asset. At 10:54:07 the API reported all three
workers running. [Fedora 44](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-44-x86_64/11493889-shadowroom/)
finished last at 11:03:21. Its logs account for the remaining 554 seconds.

| Stage | Seconds | Evidence |
| --- | ---: | --- |
| Allocate and check the VM, start the remote command | 4 | Backend start to remote launch |
| Build the target SRPM in Mock | 33 | First Mock duration |
| Compile in Cargo | 433 | Release profile completion |
| Other binary build work | 56 | Second Mock duration of 489s less Cargo, including build dependencies, unpacking, checks and packaging |
| Other remote work | 7 | Remote command window less both Mock durations |
| Collect results, sign packages and publish | 21 | 0.53s to signing, 3.70s to sign, 16.83s through Pulp publication and 0.24s to finish |

The [raw timings](benchmarks/linux-builds.json) include these intervals
for all 30 workers. Times outside Cargo can move independently. For
example, retrieving Fedora 43 results took 52.17s in 0.2.4 and 4.17s in
0.2.5. That accounts for 48s of the 165s change in worker time. Cargo
accounted for 112s. The logs do not identify a cause for the slow transfer.

### What the smaller spec removed

The following figures come from the BuildRequires transaction in each
worker's `builder-live.log.gz`. They exclude the initial Mock buildroot,
source archives and result uploads. DNF reports inbound sizes rounded to MiB.

| Worker logs | Packages, 0.2.4 → 0.2.5 | Inbound MiB, 0.2.4 → 0.2.5 |
| --- | ---: | ---: |
| [Fedora 43](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-43-x86_64/11493718-shadowroom/) | 122 → 100 | 299 → 219 |
| [Fedora 44](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-44-x86_64/11493718-shadowroom/) | 142 → 119 | 325 → 243 |
| [Fedora 45](https://download.copr.fedorainfracloud.org/results/aaditagrawal/apps/fedora-45-x86_64/11493718-shadowroom/) | 142 → 119 | 331 → 248 |

The signed Fedora 45 RPM shrank from 22,239,372 to 20,158,899 bytes.
The 0.2.5 COPR build took 2m26s less than 0.2.4. Main and tag combined
took 1m39s longer with the two Linux package jobs starting cold. The
0.2.6 workers reported the same dependency counts and sizes as 0.2.5.

After each publication, a fresh DNF query found the expected packages in
all three repositories. The downloaded signatures and payload digests
verified. Fresh Fedora 43, 44 and 45 containers tested each live upgrade
from 0.2.3 through 0.2.15, one version at a time. All passed
`rpm -V shadowroom`, `shadowroom --help` and `shadowroom-remote --version`.
The signed Fedora 45 builds passed the [native import checks](DESIGN-DECISIONS.md#regression-checks).
From 0.2.10 through 0.2.15, all three upgrades also produced a 384 × 216
preview from a synthetic H.264 clip. With documentation enabled each installed the offline
guide and illustrations. With the Fedora container's default `nodocs`
setting the embedded reader, practice set, Undo and search still worked on
Fedora 45. See [restoring the illustrations](FEDORA.md#missing-illustrations-in-the-guide).

### Installing a downloaded update

On Fedora 44, DNF took a median **1.29 s** to upgrade from 0.2.13 to either
0.2.14 or 0.2.15 with the signed RPM already downloaded. Four trials per
version gave ranges of 1.282–1.297 s and 1.273–1.348 s respectively.
These [eight trials](benchmarks/fedora-runtime.json) isolate the local
transaction. Refreshing repositories and downloading packages add time
to an ordinary upgrade.

Each trial used a new container from the same Fedora 44 snapshot with
dependencies installed. We alternated the order of the releases between
pairs. We timed the DNF command with networking and repositories disabled
and local package signature checks enabled. Container startup, separate
signature verification and the post-installation checks were outside the
timer. All eight upgrades passed those checks.

### Controlled local comparison

Both builds used the same 0.2.2 source and vendor archives, rustc 1.99.1,
a Fedora 44 build container, empty Cargo targets and four logical CPUs on
an Intel Core i5-10300H. The offline build times are one sample per profile.
Preparing the SRPM separately took 29.39s with gzip and 19.60s with pigz.
Both compressed source archives produced byte-identical tar streams after
decompression.

| Measurement | Original profile | Linux profile in 0.2.3 and 0.2.4 |
| --- | ---: | ---: |
| Offline rpmbuild | 398.990s | 334.518s |
| Cargo within rpmbuild | 376s | 309s |
| Compressed RPM | 21,089,966 bytes | 21,933,570 bytes |
| Installed payload | 61,388,064 bytes | 70,714,440 bytes |
| Offline DNF install, median of five | 0.757s | 0.796s |
| Startup, median of three | 0.156s | 0.156s |
| Index 10,000 paths, median of three | 40.49s | 40.28s |

The faster build trades 0.84 MB more download and 9.33 MB more installed
space for about 64s less local build time. Installation samples alternate
profiles in fresh Fedora 44 containers with dependencies already installed,
repositories disabled and local RPMs in the page cache. Container startup,
network latency and dependency installation are excluded.

The [native benchmark](../scripts/native-benchmark.py) ran the two Cargo
outputs alternately on Fedora 45 under Xvfb and software Vulkan. Its 10,000
paths are hard links to 16 distinct BMPs. This measures synthetic catalog
indexing. It cannot establish performance on a RAW shoot or card transfer.
The small indexing difference is within the observed variation. Disabling
ThinLTO shortened compilation further but made this workload slower.

### Choosing the 0.2.5 Linux settings

Four clean Fedora 44 builds used the same 0.2.4 source and vendor archives,
four logical CPUs, rustc 1.99.1, ThinLTO and eight code generation units.
The comparison image had SQLite development headers for all four builds.
Each cold build ran once. The Fedora and portable image changes below
were tested separately.

| SQLite | Optimization | Offline RPM build | Cargo | RPM bytes |
| --- | --- | ---: | ---: | ---: |
| Bundled | App 3, dependencies 2 | 325.786s | 299.8s | 22,007,331 |
| Fedora | App 3, dependencies 2 | 314.034s | 289.3s | 20,467,286 |
| Fedora | All 2 | 306.249s | 282.1s | 19,961,338 |
| Fedora | Mostly 1 | 286.312s | 262.4s | 19,709,052 |

SQLite’s build script ran for 52.43s in the first build and 0.04s in
the second. Other crates were compiling at the same time. The difference
between the two complete builds was 11.75s.

With the same native benchmark and offline installation procedure as above,
the following values are medians. The JPEG test used five fresh profiles.
It measured the time from starting import until each of twelve synthetic
4000 × 3000 JPEGs had produced a full-resolution preview. Source checksums
and modification times were unchanged.

| Test | 0.2.4 settings | Fedora SQLite, all 2 | Fedora SQLite, mostly 1 |
| --- | ---: | ---: | ---: |
| Offline DNF install, five runs | 0.805s | 0.763s | 0.763s |
| Startup, three runs | 0.155s | 0.156s | 0.156s |
| Index 10,000 paths, three runs | 44.543s | 44.943s | 44.424s |
| Import through last JPEG preview, five runs | 3.385s | 3.232s | 3.581s |

The fastest build kept Shadowroom, image, jpeg-decoder, moxcms and
libsqlite3-sys at level 2 and used level 1 elsewhere. It had the slowest
median JPEG result. The samples overlap and leave RAW, JPEG XL and
interactive editing unmeasured. We chose level 2 throughout. In these
trials that saved about 20s and 2 MB per RPM compared with 0.2.4 settings.

On the portable path SQLite stays bundled. To isolate the compiler change,
two fresh Fedora builds with bundled SQLite and two CPUs took 591.979s
and 584.684s at application levels 3 and 2. Rebuilding only Shadowroom
on four CPUs gave Cargo times of 138.1s and 137.2s at level 3, and 128.0s
and 127.5s at level 2. The [raw samples](benchmarks/linux-builds.json)
include the run order and fixture details.

### Rechecking link-time optimization with 0.2.11

We kept the Linux release profile. Disabling link-time optimization
saved 44 seconds on one clean build, but all four full-resolution photo
runs took longer. Letting Rust optimize within each crate took 21 seconds
longer to build than the current profile.

We rebuilt the [published 0.2.11 source RPM](https://github.com/aaditagrawal/shadowroom/releases/tag/v0.2.11)
offline on four physical cores of an i5-10300H. Each build started with an
empty Cargo target in the same Fedora 44 environment, using Rust 1.100.0,
optimization level 2 and eight code generation units. The only change to
the spec was the [LTO setting](https://doc.rust-lang.org/cargo/reference/profiles.html#lto).
All three builds compiled 563 crates, passed packaging checks and retained
the Fedora linker hardening flags.

| Cargo LTO | RPM build | Cargo | RPM bytes | Installed bytes |
| --- | ---: | ---: | ---: | ---: |
| ThinLTO | 401.961 s | 375.56 s | 23,946,411 | 72,987,551 |
| Off | 357.488 s | 328.91 s | 24,139,506 | 77,924,575 |
| Within each crate | 423.113 s | 396.99 s | 23,828,543 | 73,269,007 |

The table below shows medians for four runs per build in each comparison.
The current profile ran in both sets to account for changing machine load.
We alternated the order and used fresh application profiles. The display
test timed import through the last full-resolution display texture for
twelve 4000 × 3000 JPEGs with a 512 MiB preview budget. Both desktop tests
used Xvfb and software Vulkan on Fedora 45. The offline Fedora 44 upgrade
started from 0.2.10 with dependencies installed. Each upgrade passed
`rpm -V` and both command-line checks.

| Comparison | Profile | Launch | Index 10,000 paths | Display 12 JPEGs | DNF upgrade |
| --- | --- | ---: | ---: | ---: | ---: |
| A | ThinLTO | 0.157 s | 0.790 s | 3.630 s | 1.030 s |
| A | Off | 0.157 s | 0.715 s | 3.927 s | 1.046 s |
| B | ThinLTO | 0.156 s | 0.714 s | 3.650 s | 1.042 s |
| B | Within each crate | 0.156 s | 0.612 s | 3.674 s | 1.048 s |

Both alternatives had faster median synthetic catalog indexing. The samples
overlap, and the catalog test polls for completion at 50 ms intervals.
The display test polls with an 8 ms delay. The [individual samples](benchmarks/linux-builds.json)
include the build order, CPU time and package sizes. These are local
observations. A single cold build per profile cannot predict the time saved
on a particular COPR worker.

### Smaller build environments

The current Rust dependencies load Wayland and Vulkan at runtime.
The Fedora RPM still requires the Vulkan loader. The Fedora and EL8
builders drop unused development headers and Clang. Fedora also drops
CMake, the C++ compiler and unused audio and TLS development packages.
EL8 keeps CMake and C++ to compile the portable codecs, and disables
optional DNF dependencies during setup.

The local Fedora image went from 350 to 327 installed packages. EL8 went
from 322 to 291. The sums of installed RPM sizes fell by about 379 MB
and 670 MB respectively. These are observations from the local images.
Repository updates can change versions between builds, and installed
sizes differ from compressed downloads.
