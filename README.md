<div align="center">
  <img src="resources/icons/128x128.png" width="72" height="72" alt="Dustterm icon" />
  <h1>Dustterm</h1>
  <p><strong>Native Rust + GPUI desktop terminal & remote workbench — multi-protocol sessions in one app.</strong></p>
  <p>
    <a href="#quick-start">Quick start</a> ·
    <a href="#architecture">Architecture</a> ·
    <a href="RELEASE_NOTES.md">Release notes</a>
  </p>
</div>

> **Dustterm is a modified version of [Kerminal](https://github.com/kongweiguang/Kerminal) 0.4.27 by kongweiguang**, changed since 27 December 2026. The license is the same as the original: GPL-3.0-or-later. The [main changes](#license) are listed below.

![Dustterm: serial ports, Android phones and hosts in groups, a split SSH terminal and the server information panel](docs/assets/readme/workbench.png)

Dustterm is a native desktop terminal workbench built with Rust, GPUI, and GPUI Kit. Run local shells, SSH, SFTP, Telnet, and serial sessions across colored tab groups, nested splits, and multiple windows; and open file transfers, container management, server monitoring and tmux from a customizable toolbar.

## Quick start

1. **Open a terminal or connect to a host.** Click `+` in the title bar to open a local shell, or click `+` at the bottom of the left sidebar to add SSH, SFTP, Telnet, serial, or local hosts — or import directly from `~/.ssh/config`.
2. **Split and organize.** Split panes right or down from the pane header (right-click a split button to pick another host for the new pane). Organize tabs into colored tab groups, zoom any pane temporarily, or detach tabs into independent windows without disconnecting.
3. **Open session tools.** Open files, containers, server monitoring, tmux, port forwarding, snippets, or command history from the right tool rail, or launch the dual-pane SFTP workspace from the top toolbar.

## What you can do

### Terminals & multi-protocol connections

- **Unified multi-protocol workbench.** Manage local shells (profile templates), SSH, standalone SFTP, Telnet, and serial devices (with a dedicated serial toolbar, speed changes in an open session, a filter that shows only the lines with a phrase, and an optional group of connected ports that fills itself). SSH supports passwords, private keys, SSH agents, configurable `known_hosts` policies, and an `~/.ssh/config` import wizard.
- **Power-user terminal features.** Colored tab groups (preset + HSV custom colors), nested splits and Pane Zoom, multi-window zero-disconnect tab detach/merge, Vi Copy Mode, Quick Select (highlight and copy visible paths, URLs, and tokens), shell prompt jumping and copy-last-output, safe multiline paste preview, asciicast session recording, cursor-anchored command suggestions, keyword highlighting, synchronized broadcast input to selected panes, auto-reconnect, and Quick Open.

### File transfers, built-in editor & remote ops

- **SFTP workspace.** Browse current-session files in the sidebar or transfer between endpoints in the dual-pane SFTP workspace with cancel, retry, conflict handling, and transfer recovery records. Devices without SFTP, such as OpenWrt routers with Dropbear, work too: Dustterm then uses shell commands over SSH.
- **Built-in native editor.** Open and edit local, SFTP, and container text/code files directly inside workspace tabs.
- **Remote operations.** Monitor server resources and processes over SSH; manage Docker, Podman, and Compose (logs, YAML, exec shells, container files); manage tmux sessions and SSH port forwarding. Available actions depend on the connection type, remote tooling, and account permissions.

### Customizable workspace & file-first configuration

- **Frameless Settings workspace tab.** Settings opens as a full-height singleton workspace tab so you can switch freely with terminal tabs, preview shell changes live, and rely on automatic saving.
- **Six-zone customizable toolbar.** Drag and reorder actions and tool buttons directly across six anchor zones (titlebar left/right, sidebar bottom-left/bottom-right, right rail upper/lower), toggle visibility, and choose each tool's panel placement (attached right, left, top, bottom, or floating window). Empty zones collapse automatically to reclaim canvas space.
- **Themes & TOML config.** Light, dark, or system mode × 6 app palettes (Dustterm, JetBrains, Fleet, Xcode, Claude, VS Code), independent terminal color schemes, 3 UI density presets, window opacity and wallpaper materials, per-platform shortcuts, human-editable TOML configs, and an `XChaCha20-Poly1305` encrypted credential vault. Everything stays in the local data folder; to make a backup, close Dustterm and copy it. See the [configuration guide](crates/application/resources/config-guide.md).

## Architecture

![Architecture of Dustterm](docs/assets/architecture.svg)

[Po polsku](docs/assets/architecture.pl.svg)

Dustterm is structured as a 6-crate Rust modular monolith: `dustterm-desktop` is the single composition root owning single-instance coordination, data-migration gating, and shared runtime wiring; `dustterm-ui` orchestrates use cases through `dustterm-application`; `dustterm-domain` has zero runtime dependencies, and `dustterm-terminal` has zero I/O dependencies. Local TOML configs, SQLite WAL command history, and the `XChaCha20-Poly1305` encrypted vault coordinate access under a root `.storage.lock`.

## SSH security

One rule decides: a method with a known weakness is never offered, everything safe is, also when it is slow. A server cannot talk the program down to a weak method, and no setting turns one on. A server that knows weak methods only has to be updated.

| | Offered |
| --- | --- |
| Key exchange, also safe against future quantum computers | `mlkem768x25519-sha256`, `mlkem768nistp256-sha256`, `mlkem1024nistp384-sha384` |
| Key exchange | `curve25519-sha256`, `diffie-hellman-group-exchange-sha256` (3072 bits or more), `diffie-hellman-group14-sha256`, `ecdh-sha2-nistp256`, `ecdh-sha2-nistp384`, `ecdh-sha2-nistp521` |
| Key exchange, safe but slow | `diffie-hellman-group16-sha512`, `diffie-hellman-group18-sha512`, `diffie-hellman-group17-sha512`, `diffie-hellman-group15-sha512` |
| Encryption | `chacha20-poly1305@openssh.com`, `aes256-gcm@openssh.com`, `aes256-ctr`, `aes192-ctr`, `aes128-ctr`, `aes128-gcm@openssh.com` |
| Integrity check | `hmac-sha2-512` and `hmac-sha2-256`, each also as `-etm@openssh.com` |
| Server keys | Ed25519, ECDSA, RSA with SHA-512 or SHA-256, ML-DSA |

Never offered:

| Method | Why |
| --- | --- |
| `diffie-hellman-group1-sha1`, `diffie-hellman-group14-sha1`, `diffie-hellman-group-exchange-sha1` | SHA-1 is broken, and the 1024-bit group 1 is too small |
| `ssh-rsa` (RSA signatures with SHA-1) | SHA-1 is broken. RSA keys themselves still work, with SHA-512 or SHA-256 |
| `aes*-cbc`, `3des-cbc` | CBC in SSH has known attacks; 3DES also uses too small blocks |
| `hmac-sha1`, `hmac-md5` | outdated hash functions |
| `ssh-dss` (DSA keys) | keys of 1024 bits only |

`sntrup761x25519-sha512` is safe but missing, because the library for it is not finished yet.

The server key is remembered on the first connection. If it changes later, Dustterm stops and asks before it sends a password.

## Is the host alive?

Dustterm can check whether an SSH, SFTP or Telnet host answers, and show it with the dot next to the host: green when it does, red when it does not, gray when the check is off. It is off by default and set for each host in its editor, under **Check whether the host is alive**:

- **Ping.** The host answers a ping.
- **Port.** The port of the host accepts a connection. Dustterm does not sign in, but the check may leave a line in the log of the server.
- **Ping + port.** The port is tried only when the ping gets no answer.

The check is repeated every 10 seconds to every hour, as you choose.

The dot of a serial port is green when the device is connected, red when another program has the port, and gray when the device is missing. On Linux Dustterm sees programs of the same user without touching the port. Windows tells that a port is taken only to a program that tries to open it, which would hold the port for a moment and reset many boards, so there the dot turns red after a connection that was refused.

## Key vault

The key vault holds the saved passwords and private keys, encrypted with XChaCha20-Poly1305. By default its own key lies next to it in `secrets/vault-key.toml`, so whoever can read your data folder can open it.

**Settings → Key vault** offers two ways to lock that key. The file then stays, but the key in it is encrypted; without the file the vault cannot be opened, so back up both files together:

- **Master password.** The key is computed from your password with Argon2id (256 MiB of memory, three passes), which makes guessing slow. Works on every system.

  This follows [RFC 9106, section 4](https://www.rfc-editor.org/rfc/rfc9106.html#section-4): Argon2id version 1.3 with a random 256-bit salt and a 256-bit result. It uses three passes like the second recommended option of the RFC, but four times its memory (256 MiB instead of 64 MiB), and one lane instead of four. It is also well above the minimum of the [OWASP Password Storage Cheat Sheet](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html) (19 MiB, two passes, one lane).
- **Security key**, on Windows. A FIDO2 key such as a YubiKey then computes a secret after its PIN and a touch, and only that secret opens the vault.

Nothing on the disk is then enough to open it. Dustterm keeps the opened key in memory only and drops it after an hour without use; you can choose from 15 minutes to 12 hours, or until the program closes. On Windows it can also lock together with the screen. That memory is kept out of the page file and out of crash reports; hibernation still writes it to the disk. A recovery code, shown once, opens the vault if you forget the password or lose the security key. Copies of the data folder made earlier still hold the old key, so delete them.

This protects a stolen disk or a copied folder. It does not protect against a program that already runs under your account while the vault is unlocked.

## What the server panel does on a server

The server information panel opens its own SSH connection as your user and runs a short shell script that only reads: `/proc`, `df`, `ps`, and `nvidia-smi`, `lspci` or `npu-smi` if they are there. It also works on small systems with BusyBox, such as OpenWrt. It uses no `sudo`, writes no files and installs nothing. [Read the whole script](docs/server-information.sh).

By default it reads every 3 seconds; the panel lets you choose from 1 second to 5 minutes, or only by hand. It stops when you close the panel. The log of the server shows an ordinary SSH login, and nothing is added to the shell history. A server that records every started program (for example with auditd) records these too, so choose a longer time there.

## What the container panel does on a server

The container panel runs the `docker` or `podman` program that is already on the server, over its own SSH connection and as your user. It installs nothing, uses no `sudo` and does not open the Docker socket to the network.

| When | What runs |
| --- | --- |
| The panel opens or you refresh it | `docker ps --no-trunc --all --format '{{json .}}'` |
| You open a container | `docker inspect`, `docker stats --no-stream`, `docker logs --tail …` |
| You click an action | `docker start`, `stop`, `restart` or `rm`; `docker compose up`, `stop`, `restart` or `down` |
| You open a terminal or the files of a container | `docker exec` |

Reading changes nothing on the server. The actions do, exactly as if you typed them, and removing asks first.

If the list does not appear, the panel tells why. Most often the user is not in the group `docker`: run `sudo usermod -aG docker USER` on the server and start Dustterm again. Whoever is in that group can do as much as root there. Rootless Podman shows only the containers of your own user.

## Privacy

Dustterm has no account and no telemetry, and the author receives no data from it. The [privacy policy](PRIVACY.md) lists what is stored on your computer and what is sent where.

## Updates

What changed in each version is in the [release notes](RELEASE_NOTES.md).

An installed or portable Dustterm asks GitHub once a day whether there is a newer [release](https://github.com/cosmicDustOfLightLength/Dustterm/releases). A button with the new version then appears in the title bar. Nothing is downloaded or installed without your click, and **Settings → About → Updates** turns the daily question off. GitHub sees your IP address; nothing else is sent.

Before installing, Dustterm checks the SHA-256 sum of the file and the Ed25519 signature of the list of sums. Someone who takes over the releases, but does not have the signing key, cannot push a changed program to you. Programs built from source only show that a new version exists.

## Build

You need [rustup](https://rustup.rs); it installs the pinned Rust version by itself.

- **Windows:** Visual Studio Build Tools with "Desktop development with C++".
- **Debian / Ubuntu:**

  ```bash
  sudo apt install build-essential cmake pkg-config libfontconfig1-dev libvulkan-dev \
    libwayland-dev libx11-dev libx11-xcb-dev libxcb-render0-dev libxcb-shape0-dev \
    libxcb-xfixes0-dev libxcb-randr0-dev libxcb-xkb-dev libxkbcommon-dev \
    libxkbcommon-x11-dev libegl1-mesa-dev libudev-dev
  ```
- **NixOS:** `nix-shell` in the project folder ([shell.nix](shell.nix)); build and start the program from that shell.

```bash
git clone https://github.com/cosmicDustOfLightLength/Dustterm.git
cd Dustterm
cargo build --profile fast -p dustterm-desktop   # everyday builds: target/fast/
cargo build --release -p dustterm-desktop        # smallest program: target/release/
```

Set `DUSTTERM_CONFIG_ROOT` to use another data folder. On the first start Dustterm copies the data of Kerminal to its own folder and leaves the original as it was.

### Changing the interface while the program runs

Install the [Dioxus CLI 0.7.10](https://github.com/DioxusLabs/dioxus/releases/tag/v0.7.10) (`dx`), then:

```sh
dx serve --desktop --hot-patch --addr 127.0.0.1 --features hot-reload -p dustterm-desktop --bin dustterm
```

Save a file in `crates/dustterm-ui/src` or `crates/dustterm-ui/locales/pl.tsv` and the open window changes; terminals stay connected. Start the program again after adding a field to a struct or changing code that runs once at start. Normal builds contain none of this.

Tests: `cargo test --workspace`.

### Windows installer and portable version

GitHub builds them ([release.yml](.github/workflows/release.yml)), and [Releases](https://github.com/cosmicDustOfLightLength/Dustterm/releases) has the finished files.

The installer is there as `setup.exe` and as `.msi`; take the first one, unless you need an `.msi` for managing computers. It needs no administrator: it puts the program in `%LOCALAPPDATA%\Programs\Dustterm`, for your account only, and keeps the data in `%USERPROFILE%\.dustterm`. Versions up to 0.1.9 were installed for all users in `Program Files`; `setup.exe` removes such a version by itself, for which Windows asks the administrator once. Before using the newer `.msi`, uninstall it in **Settings → Apps**. Your data stays. The portable version needs no installation: it keeps its data in the folder `dustterm-data` next to `dustterm.exe`. Anyone who copies that folder also has the key to the saved passwords, so look after it.

### Linux packages and AppImage

[Releases](https://github.com/cosmicDustOfLightLength/Dustterm/releases) also has files for 64-bit PCs (x86-64):

```bash
sudo apt install ./Dustterm-VERSION-x64.deb   # Ubuntu 24.04, Debian 13 and newer
sudo dnf install ./Dustterm-VERSION-x64.rpm   # Fedora 40 and newer
```

The AppImage is one file that needs no installation and no administrator. It is for other systems of the same age, such as Arch or openSUSE; NixOS has its own way, see below:

```bash
chmod +x Dustterm-VERSION-x64.AppImage
./Dustterm-VERSION-x64.AppImage
```

Dustterm tells when there is a newer version; download it and install or start it the same way. The data is in `~/.dustterm`. For serial ports your user must be in the group that owns them, usually `dialout`: `sudo usermod -aG dialout $USER`, then log in again.

### NixOS

Add this to `configuration.nix` and run `sudo nixos-rebuild switch`:

```nix
environment.systemPackages = [
  (pkgs.callPackage (fetchTarball "https://github.com/cosmicDustOfLightLength/Dustterm/archive/nix.tar.gz") { })
];
```

It installs the program from the newest release, without compiling, and each later `nixos-rebuild switch` also updates it. With flakes, use the input `github:cosmicDustOfLightLength/Dustterm/nix` and its package `packages.x86_64-linux.default`; `nix flake update` brings the new version.

### Making the Linux files yourself

To make the packages and the AppImage, build the release version on Debian or Ubuntu and run `bash installer/linux/package.sh`; the beginning of that file tells what it needs.

## License

Copyright (C) 2026 kongweiguang and Kerminal contributors. Changes copyright (C) 2026 cosmicDustOfLightLength.

Based on [Kerminal](https://github.com/kongweiguang/Kerminal) 0.4.27, commit `4e497cc`. Main changes: new name, icon and data folder; English and Polish interface; AI agents, MCP, plugins, settings sync, RDP, ZMODEM, jump hosts, proxies and the updates of the original program removed; server keys checked before connecting; weak SSH methods removed; optional security key for saved passwords. Dustterm is a separate project, so please do not report its problems to the author of Kerminal.

Dustterm is licensed under **GPL-3.0-or-later** and comes with no warranty. [License](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.md)
