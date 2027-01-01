# Build and install

Start in the source tree with the [Blood application guide](../README.md). The supported build here is Linux x86-64. The earlier AppImage, macOS and Rust performance reports in this repository refer to prior releases.

## Local development

```sh
make prepare
make check
make test
make build
make verify
make workflows
scripts/dev.sh run -- /absolute/path/to/photos
```

The desktop, engine, MCP bridge, launcher and network helper have separate `package.blood` manifests. The [top-level Makefile](../Makefile) invokes [the development script](../scripts/dev.sh) and the [native builder](../scripts/blood-native/build). The user-facing command resolves the companion executables from the same directory. The build stages and audits the release before replacing its executables.

`make check` type-checks the components. `make test` includes native launcher, renderer, engine, desktop and remote tests. The MCP suite runs in `make verify` against the real engines and a disposable live desktop. `make workflows` drives the graphical application through X11 and AT-SPI on private displays. See the [scenario list](../desktop-blood/README.md).

Run `scripts/build-agent.sh test` to exercise the optional inspector. To include reference camera files in verification, set `SHADOWROOM_RAW_SAMPLES` to the sample directory described by the [engine tests](../engine-blood/tests/test_engine.py).

Use `make install` for a user-local desktop entry and command links. It refuses to replace other installations in `~/.local/bin`. `make uninstall` removes only this checkout's registration. Use `scripts/dev.sh cli help` for the engine or `scripts/dev.sh run --mcp-config` to print the MCP configuration.

## Linux

On Fedora install the development and test dependencies with the package manager. In the full repository, `.github/workflows/ci.yml` lists the packages for a minimal machine, including those used to exercise Vulkan with a software driver. A regular desktop can use its existing driver. Use uv with Python 3.12 or newer for the tooling. The release executables do not run Python.

The build supports `BLOOD_NATIVE_HOME` to relocate the shared toolchain cache, `BLOOD_ARCHIVE` and `DAWN_ARCHIVE` to supply verified downloads, and `BLOODUI_DIR` to supply a clean checkout of the exact revision in [prepare](../scripts/blood-native/prepare). The first dependency fetch verifies the desktop graph against [desktop.lock](../scripts/blood-native/desktop.lock). Changes to package sources, native input integration or lockfiles need a repeat of both desktop test suites. See [the module map](BLOOD.md).

## Local build measurements

Use an idle machine, record the CPU and toolchain, and compare the same source archives with the same number of workers. Record the output of the following command with each result.

```sh
uv run --no-project python scripts/benchmark-builds.py --command build --samples 3
```

The timed steps use prepared dependencies and fresh compiler workspaces. They exclude initial downloads. Earlier benchmark reports cover different executables and cannot establish the performance of this build.

## Native packages

To make a clean source release, pass an unused absolute output path.

```sh
make archive OUTPUT=/absolute/path/shadowroom-blood-source.tar.xz
```

In the full repository, `scripts/ci-fedora-build.sh /absolute/empty/directory` compiles the extracted copy, runs the engine and desktop checks including all twelve graphical workflows, exercises the optional catalog inspector and checks that repacking gives the same bytes. The source archive contains the inputs to build the local Linux edition.
