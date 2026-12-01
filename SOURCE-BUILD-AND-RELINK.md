# BitChord PC CommandZtain v2.5.1

## Build requirements
- Windows 10/11 x64
- Rust stable with the MSVC target
- Visual Studio C++ Build Tools and Windows SDK
- Bindgen/Clang prerequisites required by soundtouch-ffi

## Build
Run from the folder containing Cargo.toml:
    cargo test --locked
    cargo build --release --locked

## SoundTouch source and relinking
The application uses soundtouch 0.5.4 and soundtouch-ffi 0.4.1.
The FFI crate includes native SoundTouch 2.3.2 source.
Cargo.toml patches both crates to local directories under:
third_party/soundtouch/
Cargo.lock corresponds to this local-source configuration.
Keep the patch entries and source directories intact.
The FFI build script compiles the native C++ sources into a static library.
License texts are included with the crates and native source.

## Optional FFmpeg
FFmpeg and FFprobe are not bundled with v2.5.1.
They are required only for the specialised FLAC/ALAC manifest-audio path
used by some Hi-Res add-ons. Ordinary playback and the separate Dolby
Atmos DASH path do not require them.

This package provides source and build materials; it is not a legal
opinion or certification of license compliance.
