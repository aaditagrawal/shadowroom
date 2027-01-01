# Fedora RPM and DNF distribution

## Fedora repository

The [aaditagrawal/apps COPR](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/) has signed packages for Fedora x86-64.

```sh
sudo dnf copr enable aaditagrawal/apps
sudo dnf install shadowroom
```

From 0.3.1, `shadowroom` is the Blood edition. One source RPM builds it with `photonic-blood` and their shared `blood-photo-runtime`, which is installed as a dependency.

### Upgrade from 0.2 or from shadowroom-blood

Quit Shadowroom, then run `sudo dnf upgrade --refresh`. The new package replaces both older ones. The first start brings over ratings, flags, labels, photos in Shadowroom's Trash, import history and preferences. It copies them once and leaves the old catalog in `~/.local/share/shadowroom`. Decisions you already made in `shadowroom-blood` win. If the old version is still open, the status line asks you to quit it and start again.

These need attention after an upgrade:

- **Network review.** Add your hosts again. `shadowroom-remote` now serves only the folders you name, so a host command needs `--root` for each one. See [remote review](../remote-blood/README.md). Ratings of photos on other computers stay in the old catalog.
- **Commands.** `shadowroom`, `shadowroom --mcp` and `shadowroom-remote` keep their names. `shadowroom-blood` still starts the same program.

### Go back to 0.2

```sh
sudo dnf install --allowerasing shadowroom-0.2.27
```

The old version opens its own catalog as you left it. Decisions made since the upgrade stay with the new one. To stay on 0.2, add `excludepkgs=shadowroom` to the repository's file in `/etc/yum.repos.d`.

### Missing illustrations in the guide

The illustrated material in [the offline guide](guide/README.md) covers earlier releases. Open `docs/guide/index.html` in the full repository for those examples. The Blood packages provide their own getting-started notes and do not depend on an older installation's guide assets.

## Build the source RPM

The release packager is a sibling project named `blood-photo-copr`. It accepts only checked source releases for both applications. It uses a pinned compiler, standard library sources, Dawn and an independent Blood adapter for the public package. The local application build uses the Mail-0 BloodUI checkout. See [the build guide](BUILD.md) to use that path.

## Rebuild and validate offline

The source RPM contains the inputs needed after BuildRequires are installed. Use a clean Fedora builder with networking disabled, run `rpmbuild --rebuild` on the source RPM, then test the generated packages together in a separate environment. Validate the signatures and exact version of each published package.

## Release automation and credentials

The combined distribution uses the release packager's explicit publish command. Local checks and source archive creation need no credentials. Keep the COPR configuration private and outside all source archives. The repository's earlier tag-based distribution workflow covers the historical package format.

## Runtime codecs

The desktop uses Vulkan on X11 or Wayland. SQLite, LibRaw, libheif and libjxl are provided by the distribution. Video support uses FFmpeg and ffprobe. Available decoding depends on installed codecs. No network service is started by RPM installation.
