# BitChord PC CommandZtain

A community-maintained Windows continuation of BitChord PC, developed independently for Windows desktop use.

This project is not an official release of, or endorsed by, the original BitChord PC authors.

## Current release: v2.5.1

Get the release packages from the [v2.5.1 GitHub release](https://github.com/Unknown-CommandZtain/BitChord-PC-CommandZtain/releases/tag/v2.5.1).

| Package | Description |
|---|---|
| `BitChord-PC-CommandZtain-v2.5.1-Setup.exe` | Setup bootstrapper for installing the application. |
| `BitChord-PC-CommandZtain-v2.5.1-win64.msi` | Windows Installer package. |
| `BitChord-PC-CommandZtain-v2.5.1-portable-win64.zip` | Portable package. Extract it before running the application. |
| `BitChord-PC-CommandZtain-v2.5.1-Source.zip` | Curated source package for inspection and building. |

The release also includes `SHA256SUMS.txt` for package checksum verification, release notes, and a QA report.

For the latest published version, visit the [GitHub Releases page](https://github.com/Unknown-CommandZtain/BitChord-PC-CommandZtain/releases/latest).

## Project overview

CommandZtain is a Windows desktop music application combining music playback, lyrics, and integrated video functionality. It includes a vendored SoundTouch source build for its native audio processing dependency.

FFmpeg and FFprobe are not bundled with v2.5.1. They are only relevant to certain specialised add-on HLS/DASH manifest-audio paths and are not required for ordinary playback.

## Building from source

### Requirements

- Windows 10 or Windows 11, x64.
- Rust stable with the `x86_64-pc-windows-msvc` target.
- Visual Studio C++ Build Tools and a Windows SDK.
- LLVM/Clang with `libclang` available for the vendored `bindgen` build dependency.

### Build commands

Open a PowerShell session in the source directory and run:

```powershell
cargo fmt --all -- --check
cargo test --locked
cargo build --release --locked
```

If bindgen cannot locate `libclang.dll`, set `LIBCLANG_PATH` to the LLVM `bin` directory before running Cargo. For example:

```powershell
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
```

The release executable is written to `target\release\bitchord-commandztain.exe`.

For details about the vendored SoundTouch sources, native compilation, and relinking, see [SOURCE-BUILD-AND-RELINK.md](SOURCE-BUILD-AND-RELINK.md).

## Security and verification

The v2.5.1 Windows installers are currently unsigned. Windows may display publisher or reputation warnings. Read [CODE_SIGNING.md](CODE_SIGNING.md) before installing, and compare downloaded package hashes against the release checksum file.

## Sponsor the project

BitChord PC CommandZtain is independently maintained. Sponsorship helps support continued development, maintenance, bug fixes, compatibility improvements, and future updates.

Thank you for supporting the project and helping keep its development moving.

[Become a sponsor on GitHub](https://github.com/sponsors/Unknown-CommandZtain)

## Issues and contributions

Report bugs and discuss project changes through the [GitHub Issues](https://github.com/Unknown-CommandZtain/BitChord-PC-CommandZtain/issues) page.

## License

See the [LICENSE](LICENSE) file for the applicable license terms.
