<img src="build/nova.png" width="68" alt="Nova">

# Nova

A file manager and download manager for Windows and Linux. Browse folders in grid, list or tree view, search across drives, and manage downloads and file transfers in one queue.

**0.2.18 review build** · Windows distribution is on hold pending investigation of a Defender report. Keep flagged files quarantined. See [testing notes](build/Testing.md).

Nova has no in-app update check. Downloads and network folder access remain available.

## Quick tips

- Right-click the sort row to open the folder menu even when the file pane is full.

- Search for `images, here` to see pictures in the open folder. Use `images` to include indexed drives.
- Choose **Rename other** to keep an incoming file named `Report.pdf` and move the existing version to `Report (2).pdf`. **Rename** numbers the incoming file instead.
- Enable **Portable mode** in Settings and restart to store settings, history and cache in a NovaData folder beside the app.

## Build from source

The app lives in [main.rs](main.rs). Download the entire repository for the Rust manifest, locked dependencies and icons. Install Rust and a native compiler. On Windows use a Visual Studio developer shell with the Windows SDK.

```sh
cd build
cargo build --release --locked
```

Find the executable in `build/target/release`. For Linux tests, run `cargo test --locked` from the build directory. To package an AppImage, install squashfs-tools, curl and xz-utils and run `bash packaging/linux.sh` there.

[Testing](build/Testing.md) · [Dependencies](build/Dependencies.txt) · [Third-party notices](build/notices/THIRD-PARTY.txt)
