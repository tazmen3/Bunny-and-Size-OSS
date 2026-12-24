# Build Bunny and Size 0.6.0

Use Rust 1.99.0. The source tree includes Cargo lockfiles and a local dependency mirror (`cargo-vendor`) for offline builds. On Windows, install Visual Studio Build Tools with C++ and the Windows SDK, then use an x64 Developer Shell. On Ubuntu, install `build-essential`, `pkg-config` and `libfontconfig1-dev`.

Run these commands from the source directory.

```sh
cargo build --frozen --release -p sortsize-cli --features inventory-report --bin bunny-and-size-cli
cargo build --frozen --release --manifest-path apps/sortsize-gui/Cargo.toml --bin bunny-and-size
```

The published Ubuntu executables were built on Ubuntu 24.04. A build made on a newer system may not start on 24.04. See the [release notes](../RELEASE_NOTES.md) for runtime requirements.

The Android sources in `apps/sortsize-gui` are work in progress. No Android package is published.
