# GitHub Actions build and release performance

For the current Linux workflow, see [Linux builds](LINUX-BUILDS.md). It traces
the GitHub jobs and the separate COPR workers and explains how to reproduce
the measurements. This page records CI changes. Application startup
and photo review measurements are in [Performance](PERFORMANCE.md).

## Fewer tests, each run once per system

The suite had grown to 1,072 tests, and CI ran most of them four times. We looked
at every test, at each CI failure of the last 30 days and at the local runs of
coding agents in that time, then deleted, merged and shortened tests.

| | 0.2.26 | Warm builds (below) | Now |
| --- | ---: | ---: | ---: |
| Tests in the repository | 1,072 | 1,074 | 938 |
| Test runs per push | 4,696 | | 1,984 |
| Every feature set on one computer | 426 s | 311 s | 177 s |
| CPU time for that | 1,267 s | 518 s | 296 s |
| Rounds with a flaky failure | 3 of 10 | 0 of 1 | 0 of 10 |
| CI, warm caches | 9:57 | 6:21 to 7:18 | 5:21 to 5:32 |
| All CI jobs together | 33:08 | 23:49 to 24:39 | 19:30 to 19:53 |

The local times are medians on an eight-thread laptop with two groups of four test
threads. The last column has three CI runs:
[1](https://github.com/aaditagrawal/shadowroom/actions/runs/51676235852),
[2](https://github.com/aaditagrawal/shadowroom/actions/runs/51677662221) and
[3](https://github.com/aaditagrawal/shadowroom/actions/runs/51678464761). The median
of 37 successful runs in the 30 days before was 6:55; most of those ran before the
Blood kernels added a round of tests.

- **One full run per system.** 769 tests are identical in every feature set. Linux
  runs all core tests with the Blood kernels, macOS all core and desktop tests. The
  other feature sets run only the media modules, which are the only ones that
  contain code for them. Every remaining test still runs on Linux. Two tests about
  missing backends no longer run on macOS.
- **Kernels off without a second build.** `SHADOWROOM_BLOOD=0` runs the same test
  program as the Fedora package would, with the Rust code.
- **No release build just for tests on macOS.** The core job runs the desktop tests.
- **A split macOS build where nothing ships.** The application was compiled as one
  unit, mostly on one CPU, for four to five minutes. Pull requests now compile it in
  eight parts, as the Linux packages do, in two to three and a half. `main` and
  version tags still build it as one, so releases do not change.
- **Smaller fixtures and fewer random rounds.** To check that they still find
  mistakes, we planted 34 bugs that the deleted and shortened tests were there to
  catch. The remaining tests caught all of them.
- **Four flaky tests fixed.** Each expected something to be instant that is not: a
  free lock, a finished import, a file written in one step, a large reply encoded
  within two seconds.

Deleted tests also remove their names from `ci-score.ts --against`, which then
reports them as lost. [Contributing](../CONTRIBUTING.md) describes which tests to
keep and what the comment `Good test:` means.

What remains is the release build on EL8, Fedora and macOS, at about the same time
each.

## Shorter tests and warm builds after 0.2.26

The Blood kernels in 0.2.26 added a third round of tests: 4,696 instead of 3,576.
These changes took the time back without dropping a test or changing how the
shipped programs are compiled. All runs used warm caches; times are m:ss.

| Run | Elapsed | All jobs | Ubuntu core | macOS core | EL8 | Fedora | macOS package |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [0.2.26](https://github.com/aaditagrawal/shadowroom/actions/runs/51435102373) (1) | 9:57 | 33:08 | 8:21 | 4:18 | 5:49 | 4:33 | 9:34 |
| [After, first](https://github.com/aaditagrawal/shadowroom/actions/runs/51442032088) (1) | 6:26 | 23:49 | 4:45 | 3:36 | 6:09 | 4:37 | 4:13 |
| [After, second](https://github.com/aaditagrawal/shadowroom/actions/runs/51445909760) (2) | 7:18 | 24:39 | 4:00 | 3:31 | 5:42 | 4:07 | 6:48 |
| [After, third](https://github.com/aaditagrawal/shadowroom/actions/runs/51447370033) | 6:21 | 24:30 | 4:09 | 3:46 | 4:28 | 5:44 | 5:46 |

1. macOS core failed on the theme watcher test described below. Its later test
   programs did not run, so its time is slightly low.
2. Still built the Blood kernels. The third run took them from the cache.

About 3:20 of the macOS package time in the first row came from a damaged cache,
not from the code. Runners also vary: the macOS build compiled exactly the same
crates in 3:34, 5:45 and 5:00.

- **Optimized dependencies in tests.** Tests spend their time decoding and
  comparing photos. Cargo now optimizes the dependencies, and
  `crates/reference` holds the slow reference versions that the faster code is
  compared with. Shadowroom itself still compiles without optimization, with
  overflow and debug checks. Optimizing it too made tests faster but each build
  took over a minute longer. The main suite with Blood went from 605 to 182 CPU
  seconds on a four-core laptop.
- **Every CPU, and memory for temporary files** on Linux. macOS still tests a disk.
- **One release build per job.** The shipped programs and the desktop tests were
  built one after the other. `tests/binaries.rs` lets one command build both. The
  programs are byte-identical. This helps macOS; EL8 was already using every core.
- **No partial caches.** `cache-on-failure` saved a half-finished cache under its
  final name when a macOS run was cancelled. GitHub never replaces a cache, so
  each later run compiled GPUI again. Only complete builds save now.
- **Narrower cache keys.** A new Blood kernel or an empty Cargo feature no longer
  rebuilds the codecs or GPUI. The kernels have their own cache.
- **A watcher fix.** `changes_are_reported_without_waiting_for_the_next_look`
  failed on macOS because the app missed real theme changes: dropping a watched
  folder restarts the event stream. The old code failed 7 of 96 runs under load,
  the new code none of 96.

The [raw timings](benchmarks/actions-0.2.26.json) include every job and step.
What remains is mostly the optimized release build, which defines what users get.

## Original failure

The [original workflow run](https://github.com/aaditagrawal/shadowroom/actions/runs/40357926435)
failed during core tests on both operating systems. Ubuntu finished its failed
job in 98 seconds; macOS in 76 seconds. Neither native packaging job ran.
These failed jobs are diagnosis evidence, not a successful performance baseline.

The ingest tests depended on private JPEG files, and macOS exposed a lexical
`/var` versus canonical `/private/var` path comparison. The tests now generate
their JPEG/EXIF data and use canonical temporary roots. Core behavior and source
integrity assertions remain enabled.

## Measured repeat

Two successful attempts of commit `0d6c94148cf5d878771e40eeabc3984d6f9535de`
ran the same checks and packaging work on October 26, 2026 UTC:
[first verified run](https://github.com/aaditagrawal/shadowroom/actions/runs/40386475051/attempts/1)
and [repeat](https://github.com/aaditagrawal/shadowroom/actions/runs/40386475051/attempts/2).

| Measurement | First verified | Repeat |
| --- | ---: | ---: |
| Elapsed runner span | 20m39s | 9m26s |
| Summed job time | 45m56s | 22m11s |
| Linux package job | 18m50s | 5m08s |
| macOS package job | 10m27s | 6m11s |
| Fedora RPM job | 13m18s | 7m45s |
| Linux display-package setup | 5m21s | 15s |

Elapsed runner span decreased by **54.32%**, or 11m13s. This measures the combined
effect of cache reuse and hosted-runner variation, not an isolated CPU speedup.
The first attempt had empty native Cargo, patched-xattr, codec and DEB caches;
core caches and container-image layers were already warm. It was not a fully
cold environment. Both attempts passed every required check, including the
actual AppImage native preview and clean Fedora installation.

The repeat logs confirm Cargo, xattr, codec and DEB cache hits. APT reported
`0 B/17.6 MB` to download. Linux and macOS no longer compiled `xattr` or GPUI;
application binaries and desktop-test binaries still compiled. The Fedora RPM's
separate build tree still compiled its patched xattr/GPUI chain. These results
do not measure application startup, photo rendering or user-interface latency.

## Cross-commit Fedora correction

The [published v0.1.1 run](https://github.com/aaditagrawal/shadowroom/actions/runs/40391316246)
exposed a separate issue after the identical-commit comparison. Commit `549085d`
changed only documentation, with the same application and lockfile bytes, and
restored the same Fedora target cache. Nevertheless, its release compile took
7m51s and compiled 303 crates, versus 3m18s and five crates in the prior repeat.

The source-RPM preparer assigned every vendored registry file the new application
commit's timestamp. A small build-script probe reproduced Cargo marking an
unchanged dependency dirty through `rerun-if-changed`; the rebuild propagated to
its dependents. The preparer now fixes only locked registry inputs to January 1,
1980. Source0 application files and patched path dependencies keep their source
commit timestamps, and changed application source still rebuilds. Generated
notices and provenance retain the selected source commit.

The Fedora cache namespace also includes `Cargo.lock` and the preparation/build
scripts, preventing fallback across changed dependency or build-input identities.
A complete SRPM validation preserved all 37,541 registry files' bytes, modes and
membership and verified 747 package checksums and 36,794 file checksums. The
54.32% table above predates this correction; it is not a hosted measurement of
this additional fix.

## Build tuning

- Pin the Rust toolchain and release inputs so cache reuse has a stable basis.
- Cache Cargo dependencies separately for Ubuntu core, macOS core, EL8 Linux
  packages, and macOS packages. Mount the actual cached Linux target directory
  inside the container.
- Include container/specification and vendor hashes in `shared-key`: the pinned
  [Rust cache implementation](https://github.com/Swatinem/rust-cache/blob/e9d7b9f1e587218970671bac74e5511ed9506e6a/src/config.ts)
  ignores its separate `key` input when `shared-key` is set.
- Preserve only patched `xattr` dependency artifacts in a separate exact-key
  cache, saved before the Rust cache removes local path dependencies. Normalize
  only tracked `vendor/xattr` file mtimes; the key includes all vendor bytes,
  manifests, toolchain, platform and build configuration, with no fallback keys.
  Application sources retain normal rebuild behavior. A restored-cache Linux run
  still rebuilt `xattr` and GPUI in its 194-second release build; measure a
  successful warm run before attributing savings to this targeted cache.
- Disable incremental compilation and test/development debug information in CI
  to reduce cache size and linking work.
- Run the Linux desktop tests in the release profile already used for the package,
  avoiding a second GPUI dependency build in the debug profile. The macOS core job
  runs them in the debug profile together with the core tests.
- Disable unused DWARF generation in the main-only Fedora RPM while preserving
  the remaining Fedora Rust hardening flags and executable build-ID checks.
- Cache the EL8 build-image layers and verified codec outputs separately from
  application binaries. Changed application source must still rebuild.
- Check installed Ubuntu display/runtime tools before running APT. The first
  hosted package-setup step took 315 seconds; installed tools can be reused.
  Cache downloaded DEB archives for packages absent from the runner; APT still
  verifies packages and installs their declared dependencies.
- Upload already-compressed archives and RPMs without another compression pass.
- Bound compilation/test concurrency and cancel superseded branch runs while
  allowing an in-progress version-tag release to finish.
- Publish only after all required checks, native packages and source bundles
  succeed. Verify asset checksums before making the release public.

The [raw timing summary](benchmarks/actions.json) contains public run identifiers,
commit hashes and job/step durations, without runner logs or private files.

## Reproduce the timing comparison

Run a full successful workflow, then repeat the same revision after its caches
have been saved with `gh run rerun RUN_ID --repo aaditagrawal/shadowroom`.
Record cache hits from the workflow logs. Compare both:

```sh
bun scripts/ci-score.ts WARM_RUN_ID --against FIRST_RUN_ID --json actions.json
```

It lists the jobs and slow steps, then every test the first run had and the other
did not, by job and feature set. It fails if one is missing, so a run cannot look
faster by testing less. A rerun keeps its run ID and only its latest attempt is
read; to compare two runs of one commit, start the second with
`gh workflow run ci.yml --ref BRANCH`. Branches other than main do not save Rust
caches.

Runner elapsed time spans first job start through final job completion and
includes dependency waits. Summed job time counts parallel jobs separately.
Both are wall-clock measurements, including network and cache transfer; neither
is CPU execution time. Hosted-runner variation prevents attributing every second
of a rerun difference to caching alone. Failed runs are excluded from speed
comparisons.
