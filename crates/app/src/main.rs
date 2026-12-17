mod autostart;
mod controller;
mod tray;
mod ui;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use pipeduck_audio::Backend;
use pipeduck_core::config::{validate_profile_name, Config, Trigger};
use pipeduck_core::engine::{run_until_stopped, RoutingOptions, RunContext, SettingsStore};
use pipeduck_core::graph::Graph;
use pipeduck_core::identity::{configured_source_from_identity, display_name, AudioIdentity};
use pipeduck_core::live::DuckEvent;
use pipeduck_core::paths;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "pipeduck", version, about = "Automatic audio ducking for PipeWire")]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

/// Settings that can be given on the command line; they are saved to the config.
#[derive(clap::Args, Default, Clone)]
struct Tuning {
    /// Volume of other audio while ducked, 0-100
    #[arg(long)]
    duck_percent: Option<i32>,
    /// Call voice threshold (0.0025-0.2)
    #[arg(long)]
    vad_threshold: Option<f64>,
    /// Microphone voice threshold (0.0025-0.2)
    #[arg(long)]
    mic_vad_threshold: Option<f64>,
    /// Keep ducking this long after speech stops
    #[arg(long)]
    hold_ms: Option<i32>,
    /// Fade time for both directions, in milliseconds
    #[arg(long)]
    fade_ms: Option<i32>,
    /// What triggers ducking: call, mic or both
    #[arg(long)]
    trigger: Option<Trigger>,
}

impl Tuning {
    fn is_empty(&self) -> bool {
        self.duck_percent.is_none()
            && self.vad_threshold.is_none()
            && self.mic_vad_threshold.is_none()
            && self.hold_ms.is_none()
            && self.fade_ms.is_none()
            && self.trigger.is_none()
    }

    /// Writes the config only when something was given.
    fn apply(&self) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        Config::update(|c| {
            let s = &mut c.settings;
            if let Some(v) = self.duck_percent {
                s.duck_percent = v;
            }
            if let Some(v) = self.vad_threshold {
                s.vad_threshold = v;
            }
            if let Some(v) = self.mic_vad_threshold {
                s.mic_follows_call = false;
                s.mic_vad_threshold = v;
            }
            if let Some(v) = self.hold_ms {
                s.hold_ms = v;
            }
            if let Some(v) = self.fade_ms {
                s.attack_fade_ms = v;
                s.release_fade_ms = v;
            }
            if let Some(v) = self.trigger {
                s.trigger = v;
            }
            s.clone_from(&s.normalized());
        })
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the tray icon and run ducking (default)
    Tray(#[command(flatten)] Tuning),
    /// Like `tray`, and open the settings window right away
    #[command(alias = "tune-gui", alias = "tune")]
    Settings(#[command(flatten)] Tuning),
    /// Turn ducking on or off in the running instance
    Toggle,
    /// Turn ducking on in the running instance
    On,
    /// Turn ducking off in the running instance
    Off,
    /// Show the configuration and what is currently detected
    Status,
    /// List playback streams that can be chosen as the voice call
    Sources,
    /// Choose the voice-call stream by its number from `sources`
    SelectSource { index: u32 },
    /// List microphones
    MicSources,
    /// Choose the microphone by name (or "default")
    SelectMic { name: String },
    /// List saved profiles
    Profiles,
    /// Save the current settings as a profile
    ProfileSave { name: String },
    /// Activate a saved profile
    ProfileSelect { name: String },
    /// Delete a profile
    ProfileDelete { name: String },
    /// Give an app its own duck level, 0-100 (NAME as shown by `sources`)
    AppLevel { name: String, percent: i32 },
    /// Remove an app's own duck level
    AppLevelRemove { name: String },
    /// Send a test desktop notification
    #[command(hide = true)]
    NotifyTest,
    /// Print the config file path
    ConfigPath,
    /// Write a default config file if none exists
    InitConfig,
    /// Run the ducking engine in the foreground (moves your audio streams)
    Route {
        #[arg(long)]
        yes_really_route: bool,
        /// Stop after this many seconds
        #[arg(long)]
        seconds: Option<u64>,
        #[command(flatten)]
        tuning: Tuning,
    },
}

fn backend() -> Result<Arc<Backend>> {
    Backend::connect()
}

fn main() {
    env_logger::init();
    if let Err(e) = run() {
        eprintln!("pipeduck: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let cli_cmd = cli.command.unwrap_or(Cmd::Tray(Tuning::default()));
    match cli_cmd {
        Cmd::Tray(ref tuning) | Cmd::Settings(ref tuning) => {
            let open = matches!(cli_cmd, Cmd::Settings(_));
            let _lock = match paths::InstanceLock::acquire() {
                Ok(l) => l,
                Err(paths::LockError::AlreadyRunning(pid)) => {
                    // A second launch (the desktop icon) shows the running instance's window.
                    if ui::activate_running_instance() {
                        println!("pipeduck is already running; opened its settings window.");
                        return Ok(());
                    }
                    bail!("pipeduck is already running{}", pid.map(|p| format!(" as process {p}")).unwrap_or_default());
                }
                Err(e) => bail!("{e}"),
            };
            tuning.apply()?;
            let graph: Arc<dyn Graph> = backend()?;
            let ctl = controller::Controller::new(graph.clone())?;
            let quit = Arc::new(AtomicBool::new(false));
            let q2 = quit.clone();
            ctrlc::set_handler(move || q2.store(true, Ordering::SeqCst))?;
            let handle = match tray::start(ctl.clone(), quit.clone()) {
                Ok(h) => Some(h),
                Err(e) => {
                    // No tray host (for example GNOME without an AppIndicator extension).
                    // Keep running: the settings window and `pipeduck toggle` still work.
                    log::warn!("{e:#}");
                    eprintln!("pipeduck: {e:#}; continuing with the settings window only");
                    None
                }
            };
            ui::set_tray_active(handle.is_some());
            ui::run(ctl.clone(), graph, quit, open || handle.is_none());
            if !ctl.shutdown() {
                eprintln!("pipeduck: cleanup did not finish; check for a leftover pipeduck sink");
            }
            if let Some(h) = handle {
                h.shutdown();
            }
        }
        Cmd::Toggle | Cmd::On | Cmd::Off => {
            let action = match cli_cmd {
                Cmd::Toggle => ui::ACTION_TOGGLE,
                Cmd::On => ui::ACTION_ON,
                _ => ui::ACTION_OFF,
            };
            if !ui::send_action(action) {
                bail!("pipeduck is not running; start it with `pipeduck tray` first");
            }
        }
        Cmd::AppLevel { name, percent } => {
            if !(0..=100).contains(&percent) {
                bail!("percent must be between 0 and 100");
            }
            // Prefer a stream that is playing now: it gives the most exact identity.
            let live = backend().ok().and_then(|g| {
                g.sink_inputs()
                    .ok()?
                    .into_iter()
                    .map(|i| i.identity())
                    .find(|id| id.is_playback_stream() && display_name(id).eq_ignore_ascii_case(&name))
            });
            let source = match live {
                Some(id) => configured_source_from_identity(&display_name(&id), &id),
                None => pipeduck_core::config::ConfiguredSource {
                    label: Some(name.clone()),
                    application_name: Some(name.clone()),
                    ..Default::default()
                },
            };
            Config::update(|c| {
                c.app_levels.retain(|a| a.source.display() != source.display());
                c.app_levels.push(pipeduck_core::config::AppLevel { source: source.clone(), percent });
            })?;
            println!("{} ducks to {percent}%", source.display());
        }
        Cmd::AppLevelRemove { name } => {
            let removed = Config::update(|c| {
                let before = c.app_levels.len();
                c.app_levels.retain(|a| !a.source.display().eq_ignore_ascii_case(&name));
                before != c.app_levels.len()
            })?;
            if !removed {
                bail!("no app level for '{name}'");
            }
            println!("removed the level for {name}");
        }
        Cmd::NotifyTest => ui::notify_test(),
        Cmd::ConfigPath => println!("{}", paths::config_path()?.display()),
        Cmd::InitConfig => {
            let path = paths::config_path()?;
            if path.exists() {
                println!("{} already exists", path.display());
            } else {
                Config::default().save()?;
                println!("wrote {}", path.display());
            }
        }
        Cmd::Status => {
            let c = Config::load()?;
            println!("config:   {}", paths::config_path()?.display());
            println!("trigger:  {}", c.settings.trigger.name());
            println!("duck to:  {}%", c.settings.duck_percent);
            println!(
                "voice:    {}",
                c.voice_source.as_ref().map(|s| s.display()).unwrap_or_else(|| "(not selected)".into())
            );
            println!("mic:      {}", c.mic_source.as_ref().map(|m| m.display()).unwrap_or_else(|| "default".into()));
            if let Some(p) = &c.active_profile {
                println!("profile:  {p}");
            }
            for a in &c.app_levels {
                println!("app level: {} -> {}%", a.source.display(), a.percent);
            }
            if !c.never_duck.is_empty() {
                println!("never duck: {}", c.never_duck.iter().map(|s| s.display()).collect::<Vec<_>>().join(", "));
            }
        }
        Cmd::Sources => {
            let g = backend()?;
            for i in g.sink_inputs()?.iter().filter(|i| i.identity().is_playback_stream()) {
                let mark = if i.identity().is_suggested_call_app() { '*' } else { ' ' };
                println!("{:>4} {mark} {}", i.index, display_name(&i.identity()));
            }
        }
        Cmd::SelectSource { index } => {
            let g = backend()?;
            let inputs = g.sink_inputs()?;
            let input =
                inputs.iter().find(|i| i.index == index).with_context(|| format!("no playback stream #{index}"))?;
            let id: AudioIdentity = input.identity();
            let src = configured_source_from_identity(&display_name(&id), &id);
            Config::update(|c| c.voice_source = Some(src.clone()))?;
            println!("voice source set to {}", src.display());
        }
        Cmd::MicSources => {
            let g = backend()?;
            for s in g.sources()?.iter().filter(|s| !s.is_monitor) {
                println!("{}  ({})", s.name, s.description);
            }
        }
        Cmd::SelectMic { name } => {
            Config::update(|c| {
                c.mic_source = if name == "default" {
                    None
                } else {
                    Some(pipeduck_core::config::ConfiguredMic { name: Some(name.clone()), label: None })
                }
            })?;
            println!("microphone set to {name}");
        }
        Cmd::Profiles => {
            let c = Config::load()?;
            for n in c.profiles.keys() {
                println!("{}{n}", if c.active_profile.as_deref() == Some(n) { "* " } else { "  " });
            }
        }
        Cmd::ProfileSave { name } => {
            validate_profile_name(&name)?;
            Config::update(|c| {
                let p = c.snapshot_profile();
                c.profiles.insert(name.clone(), p);
                c.active_profile = Some(name.clone());
            })?;
            println!("saved profile {name}");
        }
        Cmd::ProfileSelect { name } => {
            Config::update(|c| c.apply_profile(&name))??;
            println!("activated profile {name}");
        }
        Cmd::ProfileDelete { name } => {
            let existed = Config::update(|c| {
                if c.active_profile.as_deref() == Some(&name) {
                    c.active_profile = None;
                }
                c.profiles.remove(&name).is_some()
            })?;
            if !existed {
                bail!("unknown profile '{name}'");
            }
            println!("deleted profile {name}");
        }
        Cmd::Route { yes_really_route, seconds, tuning } => {
            if !yes_really_route {
                bail!("`route` moves your audio streams onto a virtual sink; pass --yes-really-route to continue");
            }
            let _lock = paths::InstanceLock::acquire().map_err(|e| anyhow::anyhow!("{e}"))?;
            tuning.apply()?;
            let g: Arc<dyn Graph> = backend()?;
            let config = Config::load()?;
            let store = SettingsStore::new(config.settings.clone());
            let stop = Arc::new(AtomicBool::new(false));
            let s2 = stop.clone();
            ctrlc::set_handler(move || s2.store(true, Ordering::SeqCst))?;
            if let Some(n) = seconds {
                let s3 = stop.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(n));
                    s3.store(true, Ordering::SeqCst);
                });
            }
            let load = || Config::load();
            let ctx = RunContext {
                stop: &stop,
                settings: &store,
                reload_config: true,
                graph: g,
                options: RoutingOptions::default(),
                load_config: &load,
            };
            let r = run_until_stopped(&ctx, &mut |e| match e {
                DuckEvent::Levels { .. } => {}
                other => println!("{other:?}"),
            });
            if let Err(m) = r {
                bail!("{m}");
            }
        }
    }
    Ok(())
}
