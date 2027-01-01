# Building the Blood desktop

Run the commands in the [build guide](../../docs/BUILD.md) from the project root. The [module map](../../docs/BLOOD.md) explains which libraries the application uses and how its Blood adapters interact with them.

- [prepare](prepare) verifies the compiler, BloodUI revision and renderer.
- [build](build) stages the programs in a temporary directory and checks their dependencies before installation.
- [verify](verify) checks the release executables. [workflows](workflows) drives the desktop on a private display.
- [archive](archive) creates a source bundle that can reproduce itself after extraction.

See the [changelog](../../CHANGELOG.md) and [application guide](../../README.md) for user-facing changes and controls.
