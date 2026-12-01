# Build environment

Everything builds natively on Windows (cargo for the client/server, UE 5.8 for tools/binkhelper).

Windows builds link the C runtime statically (`.cargo/config.toml`, `+crt-static`), so players need
no VC++ redistributable. Oodle is decoded in Rust (`vendor/oozextract`), so nothing is fetched at
first run. Linux/macOS: see docs/design/portability.md.

Windows Smart App Control can block unsigned local builds, including build scripts. If it blocks a
file, report the file; never change build settings to get past a block.
