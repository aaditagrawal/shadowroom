# Contributing

Start with the [build guide](docs/BUILD.md) and [documentation index](docs/README.md).
Keep changes focused and explain the behavior being changed, how it was checked,
and any platform limitations.

Before changing an established workflow, check the
[human design decisions](docs/DESIGN-DECISIONS.md). If a proposed change would
reverse one, ask for human input and record the new decision and its rationale.
Keep the matching regression test up to date.

## Local checks

Use a clean Linux x86-64 environment with the packages in the [build guide](docs/BUILD.md). Check and test the source, then verify the executable set that will run together.

```sh
make check
make test
make build
make verify
uv run --no-project python -m unittest discover -s scripts/tests
uv run --no-project python scripts/check-docs.py
```

For a review of native dependencies or a clean build measurement, see [disk use and reproducible builds](README.md#disk-use-and-reproducible-builds). Leave the pinned compiler and lockfile in place unless the change deliberately updates the corresponding verification steps. Run development scripts with uv for Python and Bun for TypeScript.

### Desktop workflows

A desktop change should cover pointer input, keyboard navigation, AT-SPI names, roles and values, and matching live MCP actions where applicable. Handle Ctrl+Q or Cmd+Q before view-specific routing in every dialog and field. Drain in-flight writes and exports before exit. Test generated or copied data in a private session. `make live` checks the actual desktop and MCP process. `make smoke` checks the accessible tree and persisted decisions. Record OS and display server when reporting failures.

The older `native-*.py` scripts represent additional scenarios from earlier releases. Their defaults point at the current launcher. Some still assume the earlier interface or catalog layout. Confirm their individual prerequisites before using them as acceptance tests.

### Offline user guide

The guide documents the earlier release series. If you change its chapters in [docs/guide](docs/guide/README.md), rebuild the standalone HTML with the existing templates.

```sh
bun scripts/build-guide.ts
bun scripts/build-guide.ts --check
uv run --no-project python scripts/check-docs.py
```

## Source layout

Start with the [Blood module map](docs/BLOOD.md) and the [native desktop notes](desktop-blood/README.md). Maintain the shared MCP contracts, deterministic media fixtures and packaging checks when changing a protocol. Keep private catalogs, personal photographs and credentials out of all build inputs.
