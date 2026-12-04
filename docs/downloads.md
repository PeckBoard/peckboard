---
title: Downloads
nav_order: 3
---

# Downloads

PeckBoard publishes binaries in three release streams.

- **Server and remote agent** — tags like `0.1.189`. The latest-release
  links below follow this stream.
- **Providers** — tags like `provider-antigravity-0.1.0`. On PeckBoard
  `0.1.189` or later, open **Plugins → Browse Plugins** to install or update
  a provider. PeckBoard verifies its signed manifest and binary checksum
  before activation. See the [provider catalog](https://github.com/PeckBoard/peckboard/blob/provider-catalog/provider-index.json).
- **Phone and desktop apps** — tags like `mobile-0.1.9`. Direct links below
  point at the current app release. Newer ones appear on the
  [releases page](https://github.com/PeckBoard/peckboard/releases) under
  `mobile-*` tags.

## The Server

The PeckBoard server is one binary: web UI, database, and TLS are all inside.
Download, make it executable, run it — see
[Getting Started]({{ "/getting-started.html" | relative_url }}).

| Platform             | Download                                                                                                                         | Checksum                                                                                                        | Notes                                                       |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------- |
| Linux x86_64         | [peckboard-linux-x86_64](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-linux-x86_64)                 | [sha256](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-linux-x86_64.sha256)         | Server/CLI, no desktop deps                                 |
| Linux x86_64 desktop | [peckboard-linux-x86_64-desktop](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-linux-x86_64-desktop) | [sha256](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-linux-x86_64-desktop.sha256) | Adds `--desktop` native window; needs `libwebkit2gtk-4.1-0` |
| macOS Apple Silicon  | [peckboard-macos-arm64](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-macos-arm64)                   | [sha256](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-macos-arm64.sha256)          | Server + desktop window                                     |
| Windows x86_64       | [peckboard-windows-x86_64.exe](https://github.com/PeckBoard/peckboard/releases/download/0.1.189/peckboard-windows-x86_64.exe)    | [sha256](https://github.com/PeckBoard/peckboard/releases/download/0.1.189/peckboard-windows-x86_64.exe.sha256)  | Server + desktop window (WebView2). Last build 0.1.189      |

The Windows server build is made on demand rather than with every release:
the latest Windows build is 0.1.189. The remote agent and the app are built
for every platform.
On Linux and macOS, mark the download executable before the first run:

```bash
chmod +x peckboard-linux-x86_64
./peckboard-linux-x86_64
```

## The Remote Agent

`peckboard-agent` runs on another machine and dials home to your server over
an outbound WebSocket, so sessions can drive that machine. Setup:
[Remote Agent]({{ "/remote-agent.html" | relative_url }}).

| Platform            | Download                                                                                                                                 | Checksum                                                                                                            | Notes                                             |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------- |
| Linux x86_64        | [peckboard-agent-linux-x86_64](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-linux-x86_64)             | [sha256](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-linux-x86_64.sha256)       | Needs `libxcb1` (preinstalled on desktop distros) |
| Linux arm64         | [peckboard-agent-linux-arm64](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-linux-arm64)               | [sha256](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-linux-arm64.sha256)        | Needs `libxcb1`                                   |
| macOS Apple Silicon | [peckboard-agent-macos-arm64](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-macos-arm64)               | [sha256](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-macos-arm64.sha256)        |                                                   |
| macOS Intel         | [peckboard-agent-macos-x86_64](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-macos-x86_64)             | [sha256](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-macos-x86_64.sha256)       |                                                   |
| Windows x86_64      | [peckboard-agent-windows-x86_64.exe](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-windows-x86_64.exe) | [sha256](https://github.com/PeckBoard/peckboard/releases/latest/download/peckboard-agent-windows-x86_64.exe.sha256) |                                                   |

## The App (Phone and Desktop Remote Client)

The PeckBoard app pairs with your server once and then reaches it from
anywhere — setup in
[Remote Access]({{ "/remote-access.html" | relative_url }}). Current app
release: **mobile-0.1.9**.

| Platform              | Download                                                                                                                                             | Checksum                                                                                                                     | Notes                                                                                                                                         |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS (universal)     | [PeckBoard-0.1.9-macos-universal.dmg](https://github.com/PeckBoard/peckboard/releases/download/mobile-0.1.9/PeckBoard-0.1.9-macos-universal.dmg)     | [sha256](https://github.com/PeckBoard/peckboard/releases/download/mobile-0.1.9/PeckBoard-0.1.9-macos-universal.dmg.sha256)   | Signed and notarized; Apple Silicon + Intel                                                                                                   |
| Windows x64 installer | [PeckBoard-0.1.9-windows-x64-setup.exe](https://github.com/PeckBoard/peckboard/releases/download/mobile-0.1.9/PeckBoard-0.1.9-windows-x64-setup.exe) | [sha256](https://github.com/PeckBoard/peckboard/releases/download/mobile-0.1.9/PeckBoard-0.1.9-windows-x64-setup.exe.sha256) | Unsigned: SmartScreen warns — More info → Run anyway. Per-user install, no admin                                                              |
| Windows x64 MSI       | [PeckBoard-0.1.9-windows-x64.msi](https://github.com/PeckBoard/peckboard/releases/download/mobile-0.1.9/PeckBoard-0.1.9-windows-x64.msi)             | [sha256](https://github.com/PeckBoard/peckboard/releases/download/mobile-0.1.9/PeckBoard-0.1.9-windows-x64.msi.sha256)       | Same app, MSI packaging                                                                                                                       |
| iPhone                | App Store — in review                                                                                                                                | —                                                                                                                            | TestFlight today; the App Store listing is being reviewed                                                                                     |
| Android               | [peckboard-android-0.1.9.apk](https://github.com/PeckBoard/peckboard/releases/download/mobile-0.1.9/peckboard-android-0.1.9.apk)                     | [sha256](https://github.com/PeckBoard/peckboard/releases/download/mobile-0.1.9/peckboard-android-0.1.9.apk.sha256)           | Sideload; allow your browser to install unknown apps. Signing cert SHA-256 `26734fd51c7c488592afd5d359109751672ebd6584bd4d7795f2a9f7a9c5f24f` |

## Verifying a Download

The server, remote agent, and app downloads listed here come with `.sha256`
files. Compare the expected checksum to the file you downloaded.

```bash
# Linux
sha256sum -c peckboard-linux-x86_64.sha256

# macOS (from the same directory as both files)
shasum -a 256 -c peckboard-macos-arm64.sha256
```

```powershell
# Windows: print both and compare
certutil -hashfile peckboard-windows-x86_64.exe SHA256
type peckboard-windows-x86_64.exe.sha256
```

The checksum files are generated by the same CI run that builds the binaries
and are attached to the release together.
