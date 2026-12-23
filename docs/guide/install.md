# Install or update Shadowroom

[User guide](README.md) · [Fedora](#fedora) · [Other Linux](#other-linux-distributions) · [macOS](#macos)

## Fedora

The Shadowroom packages are built for **Fedora 43, 44 and 45 on x86_64**. To check your machine, run `rpm -E %fedora` and `uname -m` in Terminal.

### First install

Enable the [aaditagrawal/apps COPR repository](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/) once. Review the repository prompt, then install the package.

```sh
sudo dnf copr enable aaditagrawal/apps
sudo dnf install shadowroom
```

Open **Shadowroom** from the application menu or run `shadowroom` in Terminal. You can also open a shoot directly with `shadowroom "$HOME/Pictures/Alps"`. That opens the folder in place.

If DNF says it doesn't know the `copr` command, run `sudo dnf install dnf5-plugins` and repeat the two install commands. If you previously enabled `aaditagrawal/shadowroom`, enable `aaditagrawal/apps` to receive current releases.

### Update an existing install

Finish any imports and exports, then quit with **Ctrl+Q**. Run the following commands and reopen Shadowroom.

```sh
sudo dnf --refresh upgrade shadowroom
rpm -q shadowroom
```

The second command prints the installed version. For example, `shadowroom-0.2.25-1.fc45.x86_64` means **0.2.25** for Fedora 45. A new GitHub release can appear while COPR is still building the Fedora packages. Check the [COPR builds](https://copr.fedorainfracloud.org/coprs/aaditagrawal/apps/builds/) for your Fedora version if DNF says there's nothing to do.

If a shortcut still opens an older release, run `/usr/bin/shadowroom` to start the RPM explicitly. An old AppImage or a copy in `~/.local/bin` can coexist with the RPM.

## Other Linux distributions

Use an **x86_64** machine with glibc 2.28 or newer, a graphical desktop and a working Vulkan driver. Download the Linux files from [the latest release](https://github.com/aaditagrawal/shadowroom/releases/latest). The numbers in the examples below are the version you downloaded.

### AppImage

Download `Shadowroom-0.2.25-x86_64.AppImage`. In the download folder, run the following commands.

```sh
chmod +x Shadowroom-0.2.25-x86_64.AppImage
./Shadowroom-0.2.25-x86_64.AppImage
```

To update, quit the app, download the newer AppImage and make it executable. Start that file and update any shortcut that still points to the old one.

### Linux archive

If your system can't mount an AppImage, download `shadowroom-0.2.25-linux-x86_64.tar.gz` instead. With Python 3 installed, run these commands from the download folder.

```sh
tar -xzf shadowroom-0.2.25-linux-x86_64.tar.gz
cd shadowroom-0.2.25-linux-x86_64
./install.sh
~/.local/bin/shadowroom
```

This installs just for your account. To update, quit Shadowroom and run the installer from the new archive.

## macOS

Use an **Apple silicon** Mac with macOS 12 or later. In [the latest release](https://github.com/aaditagrawal/shadowroom/releases/latest), download the file ending in `-macos-arm64.zip`. Unzip it, drag **Shadowroom.app** into **Applications**, then open it there. To update, quit with **Command+Q** and replace the app with the new copy.

The build is signed ad hoc and has no Apple notarization. If macOS blocks it, verify the download before deciding whether to allow this app. The release includes SHA-256 checksum files beside the downloads.

## First launch

Press **Ctrl+O** to try a folder in place or **Ctrl+I** to make verified copies. **F1** reopens Getting Started. On macOS, use Command in place of Ctrl.

On the first launch after an update, **What's New** highlights the changes. Press **Ctrl+K** and search for **What's New** to reopen it, or [read recent release notes](updates.md).

[Walk through a first shoot →](README.md#your-first-shoot) · [Fix a launch or update problem](troubleshooting.md)
