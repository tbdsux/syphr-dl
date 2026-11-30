<img src="assets/icon/icon.png" width="96" alt="Syphr icon">

# Syphr

A desktop download manager app. Paste a link and Syphr downloads it: plain files over parallel HTTP connections, and video or audio from sites like YouTube through [yt-dlp](https://github.com/yt-dlp/yt-dlp).

Built in Rust with [GPUI Kit](https://gpui-kit.com).

## Features

- **Fast direct downloads.** Files are split into byte ranges and fetched over up to 8 connections at once, like IDM.
- **Pause and resume.** A paused download keeps its finished parts and continues where it stopped.
- **Video and audio.** YouTube, Vimeo, Twitch, SoundCloud, Dailymotion and X links show a list of qualities (1080p60, 720p, audio only, …) with estimated sizes. Paste a playlist to add each of its videos at once, and have audio converted to MP3, M4A, Opus, FLAC or WAV as it downloads.
- **Queue.** Downloads beyond the concurrent limit wait their turn, oldest first.
- **Many ways to add links.** Copy a file or video link anywhere and Syphr offers to download it; drop or import a list of links; batch-download a pattern like `img[001-120].jpg`; grab every file linked from a page; or run `syphr-dl <link>` from a terminal.
- **Browser extension.** Downloads you start in Chrome, Edge, Brave, Firefox and others go to Syphr, with a download button over videos and a list of the files on a page. See [docs/browser-extension.md](docs/browser-extension.md).
- **Speed limit**, per-download connection count, and a chosen save folder.
- **Tools installed for you.** If yt-dlp or ffmpeg is missing, Syphr downloads checksum-verified copies into its own folder. Your own installs (Homebrew or PATH) are used first.
- **Updates itself.** When a new release is out, click **Update to vX.Y.Z** in the sidebar; Syphr downloads it, checks its SHA-256, and restarts.
- Themes (Catppuccin, Everforest, Flexoki, Gruvbox, Solarized, Tokyo Night), rebindable keyboard shortcuts, and notifications when a download finishes.

## Install

| OS | Status |
| --- | --- |
| macOS 15+ | Prebuilt DMG (Apple Silicon and Intel) |
| Linux | Prebuilt .deb, AppImage and tarball (x64) |
| Windows 10+ | Prebuilt installer and zip (x64) |

### macOS

Download `Syphr-vX.Y.Z.dmg` from [Releases](../../releases), open it, and drag Syphr into Applications. `Syphr-vX.Y.Z-full.dmg` is the same app with yt-dlp and ffmpeg included, for setting up without a download later.

Releases aren't notarized yet, so macOS blocks the first launch. Right-click Syphr in Applications and choose **Open**, or run:

```bash
xattr -dr com.apple.quarantine /Applications/Syphr.app
```

Syphr offers to install yt-dlp and ffmpeg for you the first time you add a video link.

### Linux

From [Releases](../../releases), download one of:

- `Syphr-vX.Y.Z-linux-amd64.deb` for Debian and Ubuntu: `sudo apt install ./Syphr-vX.Y.Z-linux-amd64.deb`. Update it the same way with each new `.deb`.
- `Syphr-vX.Y.Z-linux-x86_64.AppImage`: make it executable (`chmod +x`) and run it. It updates itself.
- `Syphr-vX.Y.Z-linux-x64.tar.gz`: unpack it and run `syphr-dl`. `Syphr-vX.Y.Z-linux-x64-full.tar.gz` also includes yt-dlp and ffmpeg.

Syphr needs a Wayland or X11 session and a Vulkan driver. On other architectures, build from source (see [Linux build requirements](#linux-1)).

Syphr can install yt-dlp for you, but install ffmpeg with your package manager:

```bash
sudo apt install ffmpeg
```

### Windows

Download `Syphr-vX.Y.Z-windows-x64-setup.exe` from [Releases](../../releases) and run it. It installs for your user only, with no admin prompt. Or download `Syphr-vX.Y.Z-windows-x64.zip`, unzip it, and run `syphr-dl.exe`. `Syphr-vX.Y.Z-windows-x64-full.zip` also includes yt-dlp and ffmpeg.

Releases aren't code-signed yet, so SmartScreen may warn on first launch. Choose **More info**, then **Run anyway**.

Syphr offers to install yt-dlp and ffmpeg for you the first time you add a video link.

## Build from source

Requires [Rust](https://rustup.rs) 1.92 or later. Then install your platform's build requirements below and run:

```bash
cargo build --release
```

### macOS

Xcode Command Line Tools:

```bash
xcode-select --install
```

### Windows

[Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the **Desktop development with C++** workload.

### Linux

A graphical Wayland or X11 session and a working Vulkan driver. On Ubuntu 24.04:

```bash
sudo apt install -y gcc g++ clang pkg-config libfontconfig-dev libwayland-dev libwebkit2gtk-4.1-dev libxkbcommon-x11-dev libx11-xcb-dev libssl-dev libzstd-dev vulkan-validationlayers libvulkan1
```

Other distributions need the equivalent development packages.

### Development

| Task | Command |
| --- | --- |
| Run | `cargo run` |
| Test | `cargo test` |
| Network tests | `cargo test -- --ignored` |
| Lint | `cargo clippy --all-targets -- -D warnings` |
| Format | `cargo fmt` |

## Documentation

- [How the app works](docs/architecture.md)
- [The download engine](docs/engine.md)
- [Tools: yt-dlp and ffmpeg](docs/tools.md)
- [CI and releases](docs/releasing.md)
- [App updates](docs/updates.md)
- [Browser extension](docs/browser-extension.md)

## License

[MIT](LICENSE). Bundled DM Sans fonts are under the [SIL Open Font License](assets/fonts/OFL.txt). The `-full` downloads also include yt-dlp and ffmpeg, separate programs under the GPLv3 (see [licenses](licenses/NOTICE.txt)).
