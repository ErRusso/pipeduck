# Contributing to PipeDuck

Thanks for helping improve PipeDuck. Bug reports, feature ideas, documentation fixes and pull
requests are all welcome.

## Reporting bugs

Please include:

- Your distribution and PipeWire/WirePlumber versions (`pipewire --version`, `pactl info`).
- Whether the bug affects call ducking, microphone ducking, the tray, a tuner or CLI routing.
- The contents of `~/.config/pipeduck/config.toml` with any private stream names redacted.
- Output from `pipeduck status` and, for routing problems, `pipeduck sources`.
- Relevant log output. Running `pipeduck route --yes-really-route` in a terminal prints VAD and
  routing events that are useful for diagnosis.

If the bug is a security concern, do not open a public issue; see [SECURITY.md](SECURITY.md).

## Development setup

```bash
git clone https://github.com/ErRusso/pipeduck.git
cd pipeduck
cargo build
cargo test --workspace
```

You need a Rust toolchain (1.80+), `clang`, `pkg-config` and the development files for PipeWire,
libpulse, GTK 4 and libadwaita.

## Coding style

- Format with `cargo fmt --all` and keep `cargo clippy --workspace --all-targets -- -D warnings`
  clean; CI enforces both.
- Keep audio-graph changes in the core crate (`engine.rs`, `routing.rs`) behind the `Graph` trait
  and keep teardown safe: never destroy the virtual sink while streams are still attached to it.
- Add or update unit tests for logic changes. The in-memory `MockGraph` (`crates/core/src/mock.rs`)
  supports failure injection for routing and restore tests.

## Regenerating icons

The logo sources are SVG files in `assets/icons`:

- `source-pipeduck.svg`: full logo with wordmark (1024x1024)
- `source-pipeduck-mark.svg`: application and tray icon
- `source-pipeduck-symbolic.svg`: monochrome glyph

After you change a source, regenerate the PNG and ARGB files. You need `rsvg-convert` (librsvg)
and Pillow:

```bash
python3 -m pip install pillow
scripts/generate-icons.py
```

The script writes:

- `assets/icons/source-pipeduck.png`
- `assets/icons/hicolor/<size>/apps/pipeduck.png`
- `assets/icons/hicolor/<size>/apps/pipeduck-symbolic.png`
- `assets/icons/pixmap/pipeduck-<size>.argb`
- `assets/icons/pixmap/pipeduck-on-<size>.argb`

Commit the generated assets together with the sources. The tray embeds the ARGB pixmaps at build
time.

## Integration testing

The unit suite does not require an audio server or a display.

To test against a live PipeWire session safely, use a temporary prefix, config directory and a
separate null sink. The recipe below never touches your real output or saved configuration:

```bash
export PIPEDUCK_TEST_ROOT=$(mktemp -d)
mkdir -p "$PIPEDUCK_TEST_ROOT/config"
null_module=$(pactl load-module module-null-sink sink_name=pipeduck-itest \
  sink_properties=device.description=pipeduck-itest)

# Make the test sink the default only for this shell.
pactl set-default-sink pipeduck-itest

# Generate a quiet test tone into the test sink for a few seconds.
# ffmpeg is only needed for this diagnostic; it is not a PipeDuck dependency.
ffmpeg -f lavfi -i sine=frequency=440:duration=5 -f pulse default pipeduck-itest-tone &

XDG_CONFIG_HOME="$PIPEDUCK_TEST_ROOT/config" \
  target/debug/pipeduck init-config
XDG_CONFIG_HOME="$PIPEDUCK_TEST_ROOT/config" \
  target/debug/pipeduck sources
XDG_CONFIG_HOME="$PIPEDUCK_TEST_ROOT/config" \
  target/debug/pipeduck route-once --seconds 3 --yes-really-route

# Clean up.
pactl unload-module "$null_module"
rm -rf "$PIPEDUCK_TEST_ROOT"
```

Run the install smoke test after changing the install rules in the `Makefile`:

```bash
prefix=$(mktemp -d)
make PREFIX="$prefix" install
tests/install_smoke.sh "$prefix"
rm -rf "$prefix"
```

Test the following before a routing change:

1. The selected call stream is excluded and stays on its original sink.
2. Other streams move to the `pipeduck-*` sink.
3. Speech activity ducks and idle speech restores volume smoothly.
4. Stopping the process restores every stream to its original sink and leaves a default-sink switch
   made during the session intact.
5. Killing a playback client does not crash the ducking worker.
6. With `release_fade_ms` set to 1500-3000 and the `mic` trigger, speak again during the return
   fade. The volume must start decreasing from its current value instead of continuing to rise.

## Pull requests

- Keep changes focused and explain the user-visible effect.
- Update README/config documentation when adding options.
- Make sure CI passes: rustfmt, clippy, tests, the install smoke test and the package builds.
- Commits should have clear messages. Squashing is fine.

## Release checklist

Version numbers live in these places:

- `version` under `[workspace.package]` in `Cargo.toml` (and `Cargo.lock`);
- `pkgver` in `packaging/arch/pipeduck/PKGBUILD` and the top entry of `debian/changelog`;
- the version and date in the `.TH` line of `docs/pipeduck.1`;
- the newest entry in `CHANGELOG.md`.

To publish a release:

1. Bump all versions in one commit and confirm the changelog describes user-visible changes.
2. Run the local checks: `cargo fmt --check`, `cargo clippy`, `cargo test` and the install smoke
   test.
3. Create an annotated tag: `git tag -a vX.Y.Z -m "PipeDuck X.Y.Z"`.
4. Push the commit and tag: `git push origin main --follow-tags` (or push the tag explicitly).
5. The `Release` workflow checks out the tag, tests the workspace, runs the install
   smoke test, creates `pipeduck-X.Y.Z.tar.gz` plus a SHA-256 sidecar, and only then publishes the
   GitHub release.
6. Verify that the release contains the archive and checksum and that `sha256sum -c` passes after
   downloading it.

Distribution-specific packages are optional follow-up work; the release publishes source artifacts
only.

## License

By contributing you agree that your contribution is licensed under the MIT License, the same as
this project.
