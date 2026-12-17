# Changelog

All notable changes to PipeDuck are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [2.1.0] - 2026-12-17

### Added

- Per-app duck levels: an app can duck to its own volume (`[[app_level]]` in the config, a
  "Per-app levels" group in the settings window, `pipeduck app-level NAME PERCENT`). The app's own
  volume is recorded first and restored when ducking ends.
- `pipeduck toggle`, `on` and `off` control the running instance over D-Bus.
- The call picker lists likely call apps first and offers a one-click "Use …" row; `pipeduck
  sources` marks them with `*`.
- Without a StatusNotifierItem tray host, PipeDuck keeps running, opens the settings window and
  shows a notice, instead of exiting.

### Fixed

- The microphone level and mic ducking now work when no other app is recording: the microphone
  capture is no longer passive, so it wakes an idle microphone.

### Changed

- The settings window is redesigned (GNOME HIG): four tabs (Home, Sources, Apps, Activity) in the
  header bar that move to a bottom bar in a narrow window, a large status card with one on/off
  button, live level meters, a "Duck to" slider, profiles with a save dialog, undo toasts instead
  of confirmations, and a main menu with Start at Login, Notifications and About. Needs GTK 4.10+.
- New logo, application icon, symbolic icon and tray icons: one bent pipe that forms a duck. The
  artwork now has SVG sources.

## [2.0.1] - 2026-12-09

### Fixed

- In microphone or "both" mode, a call that starts after ducking is already running is no longer
  moved onto the ducked sink and turned down with everything else.
- The PulseAudio connection now frees its context before its mainloop, on every reconnect and at
  shutdown, instead of the other way round.

## [2.0.0] - 2026-12-09

PipeDuck is rewritten in Rust. The config file format and the single-instance lock are unchanged,
so an existing `config.toml` keeps working.

### Added

- A libadwaita settings window (`pipeduck settings`, or "Open settings…" in the tray) with live call
  and microphone level meters, sliders for every tuning value, source pickers, profiles and a
  history of recent ducks and problems.
- A never-duck list (`[[never_duck]]` in the config): apps that always keep playing at full volume.
- Friendly application names ("Discord" instead of "WEBRTC VoiceEngine / Discord / playStream").
- Desktop notifications when audio could not be restored (`notifications` in the config), and a
  "Start at login" switch.
- Comments in `config.toml` are preserved when PipeDuck saves it.

### Changed

- PipeWire and libpulse are used directly (no `pw-link`, `pactl` or `pw-dump` subprocesses, no
  json-c, ncurses or hand-written D-Bus code).
- Apps that re-create their audio stream (Discord does this constantly) are followed by swapping
  only the voice capture; the route and every app's audio are no longer rebuilt, which removes
  audible glitches.
- The monitor volume is set on both channels of the stereo virtual sink.
- Starting PipeDuck while it is already running opens the running instance's settings window.
- `select-mic` takes a microphone name (or `default`), no longer an index.
- The desktop file is installed as `io.github.errusso.PipeDuck.desktop` so desktop notifications are
  attributed to PipeDuck.
- A saved call source that disappeared is re-matched to a single remaining stream of the same
  application instead of waiting forever.

### Removed

- The ncurses and GTK4 tuners (`tune`, `tune-gui`): `pipeduck tune` and `tune-gui` now open the
  settings window.
- `route-once`: use `pipeduck route --seconds N`.
- The C++ code base and CMake build; the project now builds with Cargo (`make` wraps it).

## [1.2.1] - 2026-12-09

### Added

- Arch Linux packaging (`packaging/arch/pipeduck` and `pipeduck-git` PKGBUILDs) and Debian
  packaging (`debian/`). The release workflow now builds and attaches a `.deb`, and CI builds both
  package types on every change (#25).

### Changed

- `route` and `route-once` now take the same single-instance lock as the tray, so two PipeDuck
  processes can no longer fight over the audio graph. Without `XDG_RUNTIME_DIR` the lock lives in a
  private per-user directory instead of a shared `/tmp/pipeduck` (#51).
- The tray stops asynchronously: toggling or quitting no longer blocks the tray's main loop while
  streams are restored, and the menu layout is built once per menu revision instead of on every
  D-Bus property request (#48).

### Fixed

- `route-once` handles Ctrl+C/SIGTERM and restores audio instead of dying mid-session (#42).
- Saving the config follows a symlinked `config.toml` (dotfile managers) and keeps file
  permissions, instead of replacing the link with a regular file (#43).
- Starting the tray only writes the config when a command-line setting was given, and an unset
  `mic_vad_threshold` stays unset instead of being pinned to `vad_threshold` on every save (#44).
- Voice detection no longer reads silence on control ticks that fall between capture buffers, which
  could prevent ducking from ever triggering with a large PipeWire quantum (#45).
- A failed PulseAudio list query no longer replaces the cached graph with a partial or empty
  snapshot (#46).
- A saved voice hint no longer lets unrelated streams of the same application match the call
  source, and an exact identity match now wins over a fuzzy one (#47).
- Monitor link verification runs off the control thread, so a slow `pw-link` cannot stall voice
  detection or fades, and it takes two consecutive failures to rebuild the route (#49).
- Capture streams no longer fall back to the default source when their target disappears, empty or
  corrupted PipeWire chunks count as silence, and capture starts before the graph is rebuilt so a
  capture failure cannot churn every application's audio (#50).
- Volume changes rejected by the PulseAudio server are now detected and retried, and libpulse
  contexts no longer try to autospawn a daemon (#52).
- Release builds no longer embed the absolute source path (`PIPEDUCK_DEV_ASSETS_PATH`) (#53).

- A call that moves from one device to another and back no longer leaves the tray with both the
  Ducking toggle and the Source menu disabled. The toggle stays actionable after an incomplete
  restore, routing menus unlock while ducking waits for its source, and a stream re-created by the
  same application is re-matched automatically when the match is unambiguous (#35).
- The shared PulseAudio graph cache reconnects after a failed or lost libpulse connection instead
  of staying unavailable until the tray restarts. This is what made ducking sit in "waiting" while
  source menus kept working through the `pactl` fallback (#36).
- Repeated `Activate` calls from a double click are coalesced, `Scroll` no longer toggles ducking,
  and `SecondaryActivate` no longer acts as a toggle (#39).
- Launching `pipeduck` (or the desktop icon) while the tray is running now forwards activation to
  the running instance instead of exiting silently (#40).
- Trigger, source, microphone and profile menus stay editable while ducking waits for its
  configured source, so a lost stream can be replaced without stopping ducking (#38).
- An incomplete restore no longer disables the Ducking toggle permanently: activating it moves
  streams off abandoned pipeduck sinks and starts a fresh session (#37).

## [1.2.0] - 2026-10-21

### Added

- Named ducking profiles stored in `[profiles.<name>]` tables, with `profiles`, `profile-save`,
  `profile-select` and `profile-delete` CLI commands and a tray Profile menu.
- The tray locks trigger, source, microphone and profile editing while ducking is running and
  explains how to unlock it.

### Fixed

- The ducking control tick never spawns a `pactl` fallback or blocks on an unavailable audio
  backend. Monitor-volume updates use a bounded exponential backoff and recreate the libpulse
  context when the backend returns.
- The control loop detects a missing virtual sink or output within the refresh interval, shows a
  recovering/degraded state instead of `ON`, and rebuilds the route with backoff.

## [1.1.0] - 2026-10-19

### Added

- Group playback streams by application and microphones by device in the tray menus.
- Refresh the source and microphone menus automatically when streams, microphones or the
  configuration change.
- Separate `mic_vad_threshold` setting, CLI override and tuner row for microphone-triggered
  ducking.
- DBusMenu/StatusNotifierItem integration test that runs under `dbus-run-session`.

### Changed

- PulseAudio/PipeWire state is read from a single libpulse event subscription instead of polling
  `pactl`, so the ducking loop and tray menus no longer spawn processes in steady state.
- Volume fades are non-blocking and driven by the control tick. Speech during a return fade now
  cancels it and fades down from the current volume.
- Ducking follows default-output changes while active.

### Fixed

- Stopping ducking no longer overwrites a default sink change made by the user while it was
  running.
- Microphone sensitivity can be tuned independently from call sensitivity.

## [1.0.0] - 2026-10-19

### Added

- Automatic ducking of non-call playback on PipeWire through a temporary virtual sink.
- Voice-call stream selection and exclusion.
- Microphone-triggered ducking with `call`, `mic` and `both` trigger modes.
- Smoothstep fade-down and fade-back volume ramps, including a configurable smooth return.
- Native libpulse volume control with `pactl` fallback.
- StatusNotifierItem tray with live state, source/mic/trigger menus and a toggle.
- Terminal and GTK4 tuners with live config reload.
- CLI: `tray`, `status`, `sources`, `select-source`, `mic-sources`, `select-mic`, `tune`,
  `tune-gui`, `route`, `route-once`, `config-path`, `init-config`.
- TOML configuration compatible with pw-duck's schema, extended with trigger and fade options.
- Safe teardown which leaves the virtual sink alive if streams cannot be moved away.
- Single-instance tray lock.
- CMake install rules, desktop entry, hicolor icons and man page.
- Unit tests and GitHub Actions CI.
- Original PipeDuck logo, tray mark, active-state icon and full hicolor/symbolic icon set.

### Fixed

- Tray right-click menu implemented as a single DBusMenu root item with the full `(iias)`
  `GetLayout` signature. This matches libdbusmenu/ksni and GNOME's AppIndicator extension, so the
  context menu opens reliably and exposes source, microphone, trigger, tuner and quit controls.
- `AboutToShow` returns `false` like ksni/Qt. GNOME otherwise rebuilds the whole menu while a
  submenu is opening, which immediately closed the Trigger and Source submenus.

### Credits

- Based on [pw-duck](https://github.com/geri1701/pw-duck) by Gerhard Schwanzer (MIT).
