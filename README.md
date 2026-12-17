<p align="center">
  <img src="assets/icons/source-pipeduck.png" alt="PipeDuck logo" width="320">
</p>

# PipeDuck

**Automatic audio ducking for PipeWire — for remote calls, your own microphone, or both.**

PipeDuck lowers music, games, videos and other playback while somebody is speaking in a selected
voice-call stream. It can also duck when *you* speak into your microphone, and it always fades back
smoothly to the correct volume instead of jumping.

Version 2 is a Rust rewrite of the original C++ app (itself a reimplementation of
[pw-duck](https://github.com/geri1701/pw-duck)) with a libadwaita settings window, a live voice
meter and a number of new features.

[![CI](https://github.com/ErRusso/pipeduck/actions/workflows/ci.yml/badge.svg)](https://github.com/ErRusso/pipeduck/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

## Features

- **Call, microphone or both** — detects speech in a selected voice-call stream, in your
  microphone, or either, with separate sensitivity per source.
- **Smooth fades** — configurable fade-down and fade-back times (smoothstep ramps in both
  directions).
- **Settings window** (libadwaita) — four tabs: *Home* (status, one on/off button, live call and
  microphone meters, "Duck to" slider, fine tuning, profiles), *Sources*, *Apps* (never-duck list
  and per-app levels) and *Activity* (recent ducks and problems). Changes apply immediately.
  Source pickers show friendly app names ("Discord", not "WEBRTC VoiceEngine"). `Ctrl+T` turns
  ducking on or off.
- **Never-duck list** — apps (a music player you always want to hear) that are never moved to the
  virtual sink.
- **Follows re-created streams** — apps such as Discord re-create their audio stream constantly;
  PipeDuck follows the new stream without rebuilding the routing, so there are no glitches.
- **Per-app levels** — an app (for example a browser) can duck to its own volume instead of the
  shared one. PipeDuck restores the app's own volume when ducking ends.
- **Call app suggestions** — the call picker lists likely call apps (Discord, Zoom, Teams, Slack
  and others) first and offers a one-click "Use …" row.
- **Remote control** — `pipeduck toggle`, `on` and `off` control the running instance, for
  example from a keyboard shortcut. Without a tray host the settings window opens with a notice.
- **Tray icon** — StatusNotifierItem tray with an on/off toggle (left click), trigger and profile
  menus, and "Open settings".
- **Notifications and autostart** — a desktop notification if audio could not be restored, and a
  "Start at login" switch.
- **Safe by design** — streams are restored by verified identity; your default output is never
  overwritten; if a stream cannot be moved back, the virtual sink is left alive instead of cutting
  its audio; recovery uses bounded backoff.

## Requirements

- PipeWire with `pipewire-pulse` (the PulseAudio compatibility server) and WirePlumber.
- GTK 4.10+ and libadwaita 1.4+.
- A StatusNotifierItem tray host to see the tray icon: KDE Plasma has one, GNOME needs an
  AppIndicator extension. The settings window works without a tray.

Build dependencies: a Rust toolchain (1.80 or newer), `clang`, `pkg-config` and the development
files for PipeWire, libpulse, GTK 4 and libadwaita.

## Install

### Arch Linux

```bash
yay -S pipeduck          # once published to the AUR
# or build the PKGBUILD in this repository:
cd packaging/arch/pipeduck && makepkg -si
```

`packaging/arch/pipeduck-git` builds the latest commit.

### Debian / Ubuntu

Download the `.deb` from the [releases page](https://github.com/ErRusso/pipeduck/releases) and
install it with `sudo apt install ./pipeduck_*.deb`. Ubuntu 24.04 or newer is recommended
(libadwaita 1.4+).

### From source

```bash
make
sudo make PREFIX=/usr install
```

## Quick start

```bash
pipeduck                  # start the tray; left-click toggles ducking
pipeduck settings         # start and open the settings window right away
```

Pick the call stream (for example Discord) under *Sources* in the settings window, choose a
trigger, and turn ducking on from the tray or the window.

## Commands

```text
pipeduck                 # start the tray (default)
pipeduck tray            # start the tray explicitly
pipeduck settings        # start the tray and open the settings window (aliases: tune, tune-gui)
pipeduck status          # show the configuration
pipeduck toggle          # turn ducking on or off in the running instance (also: on, off)
pipeduck sources         # list playback streams selectable as call audio (* = looks like a call app)
pipeduck app-level Firefox 60   # Firefox ducks to 60% instead of the shared level
pipeduck app-level-remove Firefox
pipeduck select-source 5 # save a playback stream by sink-input index
pipeduck mic-sources     # list microphones
pipeduck select-mic NAME # save a microphone by name ("default" for the system default)
pipeduck profiles        # list saved ducking profiles
pipeduck profile-save meeting   # snapshot the current settings as "meeting"
pipeduck profile-select meeting # apply a saved profile
pipeduck profile-delete meeting # delete a profile
pipeduck route           # route and duck in the foreground until Ctrl+C
pipeduck config-path     # print the config path
pipeduck init-config     # create a default config
```

`route` intentionally requires `--yes-really-route` because it modifies the live PipeWire graph
(`--seconds N` stops it after N seconds):

```bash
pipeduck route --trigger both --yes-really-route
```

### Common options

```text
--duck-percent N       volume for other audio while speech is active (0-100)
--vad-threshold F      base RMS threshold for call audio; speech starts above roughly 2x this value
--mic-vad-threshold F  base RMS threshold for the microphone (defaults to --vad-threshold)
--hold-ms N            stay ducked for N ms after speech stops
--fade-ms N            fade time in ms, both directions
--trigger MODE         call, mic or both
```

Options given on the command line are saved to the config.

## Configuration

Settings live in:

```text
~/.config/pipeduck/config.toml
```

Example:

```toml
duck_percent = 25
vad_threshold = 0.0100
mic_vad_threshold = 0.0250
hold_ms = 700
attack_fade_ms = 80
release_fade_ms = 320
trigger = "both"

[voice_source]
label = "Discord / discord / playStream"
application_name = "WEBRTC VoiceEngine"
application_process_binary = "discord"
media_name = "playStream"
media_class = "Stream/Output/Audio"

[mic_source]
name = "alsa_input.usb-Microphone-00.pro-input-0"
label = "USB Microphone"
```

| Key | Meaning |
| --- | --- |
| `duck_percent` | Target volume for non-call audio while speech is active. |
| `vad_threshold` | Base RMS threshold for call audio. `0.0025` is very sensitive, `0.2` disables detection. Speech has to exceed about twice this value to start and 0.75x to stay active. |
| `mic_vad_threshold` | Optional microphone-specific RMS threshold. When omitted or unset, `vad_threshold` is used, so older configs behave exactly as before. |
| `hold_ms` | How long ducking stays active after speech falls silent. |
| `attack_fade_ms` | Fade-down duration. `0` disables the fade. |
| `release_fade_ms` | Fade-back duration. `0` restores volume instantly. **This is the smooth-return control.** |
| `trigger` | `call`, `mic` or `both`. |
| `voice_source` | Optional voice-call stream to exclude from ducking. Routing follows the current default output. |
| `mic_source` | Optional microphone. When unset, the default microphone is used. |

Both thresholds use the same hysteresis: speech must exceed roughly twice the configured RMS value
to start ducking and stay above 0.75x of it to remain active. The tuners label these values as
`start` and the base threshold; a microphone therefore starts a little later than the call stream
at the same sensitivity. Non-finite values such as `nan` or `inf` are rejected instead of being
silently clamped.

If the configured call stream disappears and the application creates a new one (for example a
Discord call that moves from the desktop to the phone and back), the new stream is matched by the
application identity even when its index, media name or node name changed. The match is only used
when it is unambiguous; otherwise the tray waits and the **Source** menu stays editable so the
stream can be picked manually.

The configuration schema is compatible with pw-duck's `config.toml`; missing new keys receive the
defaults above.

### Per-app levels

```toml
[[app_level]]
application_name = "Firefox"
percent = 60
```

An app with a level is turned down (or up) in step with the shared duck, so it ends at `percent`
while the call is active and returns to its own volume afterwards. Limits: the duck level must be
above 0, and PipeDuck never raises a stream above 150%. A level far above the shared duck level may
therefore not be reached. If you change an app's own volume while ducking, PipeDuck sets it back
to the value it recorded when ducking began. Left/right balance is not kept: both channels return to the average volume. A crash while
ducked can leave an app at its turned volume; restart PipeDuck or adjust the app.

### Profiles

Named profiles bundle the ducking fields above with an optional call source and microphone, so you
can switch between meeting, gaming and streaming setups without editing the file by hand. Profiles
live in `[profiles.<name>]` tables; the top-level keys stay authoritative and selecting a profile
copies its values into them.

```toml
active_profile = "meeting"

[profiles.meeting]
duck_percent = 20
vad_threshold = 0.0100
hold_ms = 900
trigger = "both"

[profiles.meeting.voice_source]
application_name = "Zoom"

[profiles.meeting.mic_source]
name = "alsa_input.usb-Microphone-00.pro-input-0"
label = "USB Microphone"
```

Profile names may contain letters, digits, `-` and `_`. Manage them with `pipeduck profiles`,
`pipeduck profile-save NAME`, `pipeduck profile-select NAME` and `pipeduck profile-delete NAME`, or
select one from the tray's **Profile** menu. `pipeduck status` shows the active profile.

While ducking is running, the tray locks the **Trigger**, **Source**, **Microphone** and **Profile**
menus and labels them with *(stop ducking to change)*. The exception is the *waiting* state: when no
configured source is playing yet, those menus stay editable so the source can be corrected without
stopping ducking. The toggle itself always stays available. The CLI, both tuners and external
`config.toml` edits are unaffected.

## How it works

While ducking is enabled, PipeDuck creates a temporary `support.null-audio-sink` through PipeWire.
Its monitor ports are linked to the playback ports of the current default sink. Every playback
stream on that sink — except the configured call stream — is moved to the virtual sink. A single
libpulse subscription keeps the sink, source and stream lists current, so routing and the tray
menus react to changes without spawning `pactl`. If the default output changes while ducking is
active, the session is restarted against the new device.

The selected call stream stays on the real sink and is captured with a PipeWire stream
(`stream.capture.sink=true`). Microphone mode captures the selected source instead. Both feeds are
analyzed for RMS energy and passed through hysteresis-based voice activity detection with an attack
time, a release threshold and a configurable hold time.

The virtual sink's monitor volume is controlled directly through libpulse. Instead of switching
between two values, PipeDuck walks a smoothstep curve in small steps:

```text
speech active:   100% ──fade down──▶ duck_percent
speech stops:    duck_percent ──hold──▶ smoothstep ──▶ 100%
```

This is what makes the return to the correct volume sound smooth instead of like a jump. The fade is
advanced by the control loop rather than blocking it, so speech detected during a return fade
immediately cancels the upward ramp and fades back down from the current volume.

On shutdown, streams are moved back to their original sinks, monitor links are removed and the
virtual sink is destroyed. PipeDuck does not restore the default sink, because the user may have
switched outputs while ducking was active. Each routed stream is remembered by its `object.serial`
(PipeWire), `node.name` or application label, so a reused sink-input index is never mistaken for
the original stream.

If a stream cannot be moved away safely, the virtual sink is deliberately left alive so that active
application audio is not terminated. Cleanup then reports the failed and skipped stream indices:
`route` exits nonzero, and the tray and settings window show "Needs attention" and send a
notification instead of reporting "Off". The abandoned sink belongs to the running PipeDuck process; when
that process exits, PipeWire removes the node and normally moves any remaining streams to the
current default output.

While ducking is active, PipeDuck also verifies that the virtual sink, the real sink and the monitor
links still exist. If the graph changed (for example because WirePlumber restarted), the session is
rebuilt against the current default output with bounded backoff instead of silently reporting
`Ducked`. Volume updates never spawn `pactl` from the 25 ms control tick; if the libpulse backend is
lost, the tray reports a degraded state and the last rejected volume is retried when it returns.

## Tuning

- **Sensitivity (call)** — how easily speech in the call stream is detected. `0%` disables
  detection, `100%` is very sensitive. Internally this maps to `vad_threshold`.
- **Microphone sensitivity** — a separate threshold for microphone-triggered ducking, mapped to
  `mic_vad_threshold`. It falls back to the call sensitivity when unset.
- **Ducking volume** — volume for non-call audio while speech is active.
- **Hold** — delay before the return fade starts after speech stops.
- **Duck fade** — how quickly audio fades down when speech starts.
- **Return fade** — how gently audio returns to full volume.
- **Trigger** — call, microphone, or either.

The settings window writes to `config.toml` on every change, and a running instance picks the
changes up within a few hundred milliseconds. Edit the file by hand if you prefer: comments are
preserved when PipeDuck saves.

## Microphone mode

Microphone-triggered ducking monitors your actual microphone input. This works with any application,
including games and browsers that do not expose a separate call stream.

> **Tip:** use headphones. If your microphone picks up the speakers, ducked playback can re-trigger
> the detector and keep the volume low.

If the configured microphone disappears, PipeDuck falls back to the default microphone and reports
it in the tray tooltip.

## Troubleshooting

### No tray icon

- On GNOME, install and enable an AppIndicator/KStatusNotifierItem extension.
- Verify the SNI host is running: `busctl --user status org.kde.StatusNotifierWatcher`.
- Restart PipeDuck. If a tray host cached the old icon, restarting the host also helps.

### No call stream appears

- Join a call first; many applications only create a playback stream while audio is active.
- Run `pipeduck sources` and select the stream containing call audio.
- Some apps use separate streams for voice and sound effects. Selecting the WEBRTC/voice stream is
  usually correct.

### Ducking does not react

- Check the selected source or microphone.
- Increase sensitivity, or lower `vad_threshold`.
- Make sure sensitivity is not `0%` and the trigger matches the source you selected.
- Run `pipeduck status` and watch the tray details while speaking.
- For microphone mode, verify `pipeduck mic-sources` lists the intended device.

### Volume does not return to 100%

- Check `release_fade_ms`; `0` means instant, larger values mean a longer ramp.
- Run `pipeduck status` and inspect whether "Voice inactive" appears in the tray.
- If the tray reports `Degraded`, the libpulse volume backend is unavailable. Volume updates resume
  automatically when it returns; restarting the tray is a safe fallback if it does not.

### Configuration is rejected or ignored

PipeDuck refuses non-finite numbers (`nan`, `inf`, `-inf`) and malformed values instead of silently
accepting them. A bad edit is ignored while the tray is running, and the last valid settings stay
active. Validate the file without changing the graph:

```bash
pipeduck status
pipeduck init-config     # only creates the file when it is absent
pipeduck config-path
```

The error names the offending key. Restore a finite threshold such as `0.01` and save the file
again; the running tray reloads it within a few hundred milliseconds.

### A stream stayed on the virtual sink

If cleanup could not move every stream back, PipeDuck intentionally leaves the `pipeduck-*` sink
alive. This is safer than destroying the sink and terminating application audio. `route` exits
with status 1, and the tray shows `NeedsAttention` instead of `Off`; the message lists the stream
indices that could not be restored. Do not delete the sink while audio is playing. Move the stream
manually, then restart PipeDuck:

```bash
pactl list sink-inputs short
pactl move-sink-input <index> <your-sink>
```

The abandoned sink exists only for the lifetime of the PipeDuck process. After the process exits,
PipeWire removes it and normally moves any remaining streams to the current default output. This is
also why a crash or `SIGKILL` can leave a sink visible until the process is gone; use
`pactl list sinks short | grep pipeduck` to check.

### PipeWire or PulseAudio became unavailable

If WirePlumber or PipeWire restarts, the tray may briefly show `Recovering` and then resume with
`Ready`. PipeDuck re-creates the virtual sink, monitor links and routed streams against the current
default output. If recovery keeps failing, check the backend before restarting the app:

```bash
pactl info
pipewire --version
pw-link -l | head
systemctl --user status pipewire wireplumber
```

PipeDuck talks to PipeWire directly and to the PulseAudio compatibility server (`pipewire-pulse`)
through libpulse; it does not need `pactl` or `pw-link`, but they are handy for diagnosing.

### Running routing tests without touching the desktop

The unit suite needs no audio server. For routing changes, use a temporary config directory and a
dedicated null sink as described in [CONTRIBUTING.md](CONTRIBUTING.md). Never point a diagnostic
`route` command at your real output while other audio is playing.

## Development

```bash
cargo build
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

The workspace has three crates: `pipeduck-core` (config, matching, voice detection, routing and
the ducking engine behind a `Graph` trait, tested against an in-memory mock graph),
`pipeduck-audio` (PipeWire and libpulse backend) and `pipeduck` (CLI, tray and window). The unit
suite needs no audio server or display.

Regenerate the application, symbolic and tray icons after editing the SVG sources in `assets/icons`
(needs `rsvg-convert`):

```bash
python3 -m pip install pillow
scripts/generate-icons.py
```

## Differences from pw-duck

- Microphone-triggered ducking with a `call`/`mic`/`both` trigger mode.
- Smoothstep fades in both directions; the return volume is no longer a hard switch.
- Volume changes use libpulse directly rather than spawning `pactl` for every step.
- A tray, a settings window with live meters, a never-duck list and profiles.
- Same virtual-sink routing model, safe teardown behavior and TOML configuration style.

## Credits

PipeDuck is based on [pw-duck](https://github.com/geri1701/pw-duck) by
[Gerhard Schwanzer](https://github.com/geri1701), released under the MIT License. The original
routing architecture and command design are reused with attribution. The PipeDuck logo and icon
set are original project artwork; see [NOTICE](NOTICE).

## License

[MIT](LICENSE) © 2026 ErRusso and contributors.
