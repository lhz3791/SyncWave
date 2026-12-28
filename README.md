<div align="center">
  <img src="src-tauri/icons/128x128.png" width="84" height="84" alt="SyncWave" />
  <h1>SyncWave</h1>
  <p><strong>Copy here. Paste anywhere.</strong><br />Sync text and screenshots across computers. Download files on demand.</p>
  <p><strong>English</strong> · <a href="./README.zh-CN.md">简体中文</a></p>
  <p>
    <a href="https://github.com/lhz3791/SyncWave/releases/latest"><img src="https://img.shields.io/github/v/release/lhz3791/SyncWave?style=flat-square&color=525252&label=Release" alt="Latest release" /></a>
    <a href="https://github.com/lhz3791/SyncWave/actions/workflows/build.yml"><img src="https://img.shields.io/github/actions/workflow/status/lhz3791/SyncWave/build.yml?branch=main&style=flat-square&label=CI" alt="CI" /></a>
    <img src="https://img.shields.io/badge/Platform-Linux%20%7C%20Windows%20%7C%20macOS-525252?style=flat-square" alt="Platforms" />
    <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-525252?style=flat-square" alt="MIT license" /></a>
  </p>
  <p>
    <a href="#download">Download</a> · <a href="#quick-start">Quick start</a> ·
    <a href="#highlights">Highlights</a> · <a href="#updates">Updates</a> · <a href="#keyboard-shortcuts">Shortcuts</a> ·
    <a href="#build-from-source">Build from source</a>
  </p>
</div>

<p align="center">
  <img src="design/preview-light.png" width="344" alt="Light Linux panel showing the actions button on the hovered entry" />
  <img src="design/preview-dark.png" width="345" alt="Dark Windows panel with a cloud icon beside a file ready to download" />
  <br />
  <sub>Linux in light mode · Windows in dark mode (captured in Wine)</sub>
</p>

Take a screenshot on your laptop and paste it into a chat on your desktop. For files and folders, click the cloud icon on the receiving computer to start the download. Keep the source computer online until it finishes.

SyncWave runs in the system tray. Paired computers connect directly over a LAN or Tailscale, with no SyncWave account or server to set up. SyncWave combines a Rust and Tokio sync engine with native interfaces built using Win32, GTK 3 and AppKit.

## Download

**[v0.1.7 for Windows and Linux](https://github.com/lhz3791/SyncWave/releases/tag/v0.1.7)** · [What changed](./CHANGELOG.md)

On Linux, run the install command from your download directory.

| Platform | Package | Install |
| --- | --- | --- |
| Debian / Ubuntu · x64 | [`syncwave_0.1.7_amd64.deb`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.7/syncwave_0.1.7_amd64.deb) | `sudo apt install ./syncwave_0.1.7_amd64.deb` |
| Fedora · x64 | [`syncwave-0.1.7-1.x86_64.rpm`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.7/syncwave-0.1.7-1.x86_64.rpm) | `sudo dnf install ./syncwave-0.1.7-1.x86_64.rpm` |
| Windows 10 / 11 · x64 | [`SyncWave_0.1.7_x64-setup.exe`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.7/SyncWave_0.1.7_x64-setup.exe) | Run the per-user installer |
| Windows portable · x64 | [`SyncWave_portable.exe`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.7/SyncWave_portable.exe) | Run directly |
| macOS · Apple Silicon · v0.1.3 | [`SyncWave_0.1.3_arm64.dmg`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.3/SyncWave_0.1.3_arm64.dmg) | Drag SyncWave into Applications |

Linux needs GTK 3, a session D-Bus, and a StatusNotifierItem tray. On GNOME, enable an AppIndicator extension. SyncWave uses data-control on Wayland and falls back to X11 when available. SyncWave reads the system language at each launch. Chinese locales use Simplified Chinese. All other locales default to English.

> Check the file against `SHA256SUMS` from the matching release. SyncWave signs its update manifest separately. The RPM and Windows packages lack native signatures. The macOS disk image is from [v0.1.3](https://github.com/lhz3791/SyncWave/releases/tag/v0.1.3) and contains an ad-hoc signed, unnotarized app.

## Quick start

1. Launch SyncWave on both computers. Click each tray icon to open the compact panel (double-click with Ubuntu AppIndicators). Use the same LAN or enable Tailscale discovery on both devices.
2. Click the monitor with signal waves at the right end of the device row to find devices. Hover over an icon to see the computer name. Click the icon and choose **Pair**. Confirm only if the six-digit PIN matches on both screens.
3. With **Auto sync** enabled, copy text or a screenshot, then paste it on the other computer. For files, click the entry in the receiving computer’s tray menu. Once the download finishes, paste into the destination folder.

**Tray icon** — Right-click for **Quit** only. With Ubuntu AppIndicators, a single left-click also shows **Quit**. Double-click or middle-click to open the compact panel.

**Move the panel** — On Windows and Linux, drag the short gray bar above the search box. Use the filter on the right to narrow history to text, links, images, or files.

**Appearance** — The panel follows your system’s light or dark theme by default. On GNOME, the panel updates even while it’s open.

**Download folder** — Click the folder icon at the bottom of the menu to open the folder. Hover over it to see the full path.

**Reuse a clip** — Click a local entry to copy it and dismiss the menu. A cloud on the right marks an item awaiting download. Click the cloud or the entry to download and copy it. Hover over the entry to replace the cloud with **⋯**. Open **⋯** to see the time and source, sync it again, show downloaded files in their folder, or delete the entry.

**Device icons** — Online computers light up and offline computers appear gray. Click the leftmost icon to rename this computer. With v0.1.2 or later on both computers, paired devices see the new name while connected or the next time they reconnect. Existing history entries keep their original source names.

**Upgrading from DataShare?** Quit the old app before installing. SyncWave reuses the old profile when it finds an existing identity or instance lock and no new identity. Configured receive folders, pairing and history stay in place.

## Highlights

| What you copy | What happens on the other computer |
| --- | --- |
| Text, a URL, or a path as text | Ready to paste. A path string never authorizes file access. |
| A screenshot or image pixels | The image downloads automatically, up to 100 MiB. A slow image never replaces a newer copy. |
| Files or folders, including image files copied in a file manager | Download only when requested. The default 5 GiB receive limit blocks new downloads rather than deleting existing files. |

**Consecutive file copies** — Starting with v0.1.7, SyncWave compares SHA-256 hashes of file contents. A new file with the same name and size syncs if its contents differ. Renaming a file or changing its timestamp alone won’t trigger another sync. Large files and folders can take longer to appear because SyncWave reads them in full before announcing them.

**Privacy** — Pair only trusted computers. The connection is encrypted, but local history and received files are not encrypted by SyncWave. **Pausing sync still records local history.** Quit from the tray to stop recording. History keeps up to 50 entries within a 256 MiB default cache budget. [Security policy](./SECURITY.md)

### Updates

SyncWave checks for updates when you open the tray panel. When a dot appears beside the version number, click the version to upgrade. SyncWave verifies the Ed25519 signature on the update manifest, then checks the package size and SHA-256 hash.

- **Windows installer** — Starting with v0.1.6, the installer waits for SyncWave to exit before replacing its files and reopening the app. If the wait times out, quit SyncWave from the tray and select **Retry**.
- **System installations on Linux** — Authorize the installation. The new version takes effect the next time you launch SyncWave.
- **Windows portable and custom Linux installations** — SyncWave opens the folder containing the verified package for manual replacement or installation.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+V` / `⌘V` | Paste in the destination app |
| `Ctrl+F` | Search summaries and device names in the tray menu on Linux and Windows |
| `Enter` | In the search box, copy the first result if already on this device |
| `Esc` | Clear the search, reset the filter, then dismiss the menu on Linux and Windows |

## Build from source

<details>
<summary><strong>Requirements, build commands, and packaging</strong></summary>

Use Rust 1.92+ and a native toolchain. Run commands from the repository root. The directory name `src-tauri` is historical; Tauri is not required.

- **Linux:** GTK 3 development headers, a C compiler, and pkg-config. On Ubuntu: `sudo apt install build-essential pkg-config libgtk-3-dev xdg-utils curl ca-certificates`. RPM packaging requires `rpmbuild` (`rpm` on Ubuntu, `rpm-build` on Fedora).
- **Windows:** Rust MSVC, Visual Studio C++ Build Tools, Windows SDK and NSIS 3.
- **macOS:** Xcode Command Line Tools. The packaging script builds for the host architecture.

```sh
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo build --release --locked --manifest-path src-tauri/Cargo.toml
# Both --settings and --history open the same menu. The latter focuses search.
src-tauri/target/release/syncwave --history

# Linux: deb (default), rpm, or all
scripts/package-linux.sh all
scripts/test-linux-packages.sh  # also needs rpm2cpio, cpio and dpkg-deb

# macOS
scripts/package-macos.sh
```

```powershell
# Windows
.\scripts\package-windows.ps1
```

Outputs go to `dist/`. Source builds do not trust an update server by default. [Release and signing guide](./docs/RELEASING.md) · [Contributing](./CONTRIBUTING.md)

</details>

<details>
<summary><strong>Network, storage, and compatibility</strong></summary>

- Devices discover one another over mDNS (UDP 5353) and connect over TCP 41830 by default. Allow only trusted networks. For Tailscale, both computers need a working Tailscale CLI. SyncWave tries saved addresses before scanning again.
- Confirm the PIN on both computers. Sessions use X25519 and HKDF with AES-256-GCM or ChaCha20-Poly1305. Transfers check SHA-256 before completion.
- New profiles live in `~/.local/share/syncwave/`, `%APPDATA%\syncwave\`, or `~/Library/Application Support/SyncWave/`. Protect `identity.json`, `peers.json`, settings and history. The default receive directory is `~/SyncWave/received`.
- To change the receive limit, quit SyncWave, edit `receive_limit_gb` in your profile’s `settings.json`, then start SyncWave again. Use a positive whole number in GiB (1024³ bytes). The default is 5. `history_limit_mb` controls the separate history cache. Removing a history entry never removes a received file.

</details>

## License

SyncWave code and artwork are available under the [MIT license](./LICENSE). See [third-party notices and source links](./THIRD-PARTY-NOTICES.txt) for bundled components.
