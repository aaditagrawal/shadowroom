# Fedora RPM and DNF distribution

## Fedora repository

The [aaditagrawal/apps COPR](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/) builds `shadowroom-blood`, `photonic-blood` and `blood-photo-runtime` for Fedora x86-64. A single source RPM produces all three. The preview uses separate package names, commands and desktop entries. The runtime is installed as a dependency.

```sh
sudo dnf copr enable aaditagrawal/apps
sudo dnf install shadowroom-blood
/usr/bin/shadowroom-blood --cli help
```

Use `sudo dnf upgrade --refresh shadowroom-blood` to update an existing installation. Installing the package does not migrate old databases. Read [catalog import](../engine-blood/README.md#bring-over-a-rust-catalog) before choosing a copy of an old catalog to import. Keep backups and test exports on a separate folder.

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
