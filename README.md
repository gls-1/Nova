<img src="nova.png" width="76" alt="Nova flame">

# Nova

A desktop file manager and download queue for Windows and Linux. Browse in grid, list or tree view, search across drives, and track transfers from one Processes panel.

## Get started

Open **Releases**, choose a build and expand **Assets**. This is an unsigned testing preview. Use disposable files for initial tests and leave your default file manager in place until you are comfortable with Nova.

| Edition | Download | Start |
| --- | --- | --- |
| Windows x64 | Nova-0.2.9-Clean-Windows-x64.exe | Double-click the executable. |
| Linux x86-64 | Nova-0.2.9-Clean-x86_64.AppImage | Enable execution in file properties, then open it. |
| Rust source | Nova-0.2.9-Clean-source.zip | Extract and build with Cargo. See below. |

The Windows and Linux binaries run without Rust or Python. Press **F1** for keyboard shortcuts and help. Press **Ctrl+N** to open a second window. Use **+ Download** to queue a direct link. Leave the file name blank to use the name in the URL.

### Linux notes

Use a graphical X11 or Wayland session with OpenGL, libxkbcommon and glibc 2.39 or newer. Check the version with `ldd --version`. An older system may need a local build. From the download folder you can also run

```sh
chmod +x Nova-0.2.9-Clean-x86_64.AppImage
./Nova-0.2.9-Clean-x86_64.AppImage
```

If mounting fails, append `--appimage-extract-and-run`. For a minimal i3 setup, install xdg-utils and set TERMINAL to your preferred terminal executable. Optional integrations use GTK 3 for Open With, GVfs for remote folders, and udisks2 with a polkit agent for drive management. The portable editions omit the optional browser helper. Keep default folder handling disabled for portable installations.

## Build from source

Use a recent stable Rust toolchain. On Windows use a Visual Studio x64 developer terminal with C++ build tools and the Windows SDK. On Linux install a C compiler and linker. Keep the Cargo files, build script and icon files alongside main.rs.

```sh
cargo build --locked --release
```

Look for nova or nova.exe under target/release. On Linux, run `cargo test --locked` for local tests. To build both Linux packages install squashfs-tools, curl and xz-utils, then run `bash packaging/linux.sh`. It verifies the AppImage runtime against a pinned SHA-256. Set RUNTIME to a local copy if the upstream asset is unavailable.

## Artwork

Nova Clean is the two-layer flame on a white squircle. Keep nova.ico and nova.png together when updating the artwork. Windows uses all nine icon sizes. Both app windows load the first 256 px PNG from the ICO. The Linux desktop entry uses nova.png.

## Preparing a GitHub release

1. Commit the contents of this folder, including .github and .gitignore. Keep binaries out of Git.
2. Run **Build Nova** from Actions or push a version tag such as v0.2.9. The workflow produces downloadable artifacts and leaves publication to the maintainer.
3. Test the builds using [Testing.md](Testing.md). Create a prerelease and attach the versioned Windows executable, AppImage and Rust source ZIP. Include checksums for those exact files if available. GitHub supplies the source archives.
4. Choose a license for Nova before inviting redistribution. See Dependencies.txt and notices for third-party terms. The AppImage runtime license is in packaging.

