# PipeDuck

Automatic audio ducking for PipeWire (Rust workspace, GTK4/libadwaita UI).

## Commands
- Build: `cargo build` (release: `make`)
- Test: `cargo test --workspace --locked`
- Lint: `cargo fmt --check && cargo clippy --workspace --all-targets`

## Layout
- `crates/core`: config, identity matching, VAD, ramps, routing, the ducking engine. No audio-server calls: it uses the `Graph` trait. `mock.rs` is the test graph.
- `crates/audio`: the real `Graph` (PipeWire + libpulse).
- `crates/app`: CLI, tray (ksni), controller, settings window in `src/ui/` (`mod.rs` window/menu/actions, one file per tab: `home`, `sources`, `apps`, `activity`; shared helpers in `widgets.rs`). UI rules: libadwaita 1.4 widgets only, style classes not custom CSS, undo toasts not confirm dialogs. A local `designing-gnome-ui` skill helps with UI work (installed in `.claude/skills/`, not committed).
- `docs/pipeduck.1`, `README.md`, `CHANGELOG.md`: update all three for user-visible changes.

## Safety rules (do not break)
- Ducking uses ONE virtual sink. Streams are restored by verified identity (serial or node name), never by index alone.
- If a stream cannot be moved back, leave the sink alive (`abandon`); do not cut audio.
- Per-app volumes (`applevel.rs`) record the original volume first and restore it before teardown.
- Config writes go through `Config::update` (atomic, keeps comments).
- A second `pipeduck` run talks to the first over D-Bus (`APP_ID`); the installed copy may be running while you test.
