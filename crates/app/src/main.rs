mod controller;
mod tray;
mod ui;
mod autostart;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use pipeduck_audio::Backend;
use pipeduck_core::config::{validate_profile_name, Config};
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

#[derive(Subcommand)]
enum Cmd {
    /// Show the tray icon and run ducking (default)
    Tray,
    /// Like `tray`, and open the settings window right away
    Settings,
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
    /// Print the config file path
    ConfigPath,
    /// Write a default config file if none exists
    InitConfig,
    /// Run the ducking engine in the foreground (moves your audio streams)
    Route {
        #[arg(long)]
        yes_really_route: bool,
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
    let cli_cmd = cli.command.unwrap_or(Cmd::Tray);
    match cli_cmd {
        Cmd::Tray | Cmd::Settings => {
            let open = matches!(cli_cmd, Cmd::Settings);
            let _lock = paths::InstanceLock::acquire().map_err(|e| anyhow::anyhow!("{e}"))?;
            let graph: Arc<dyn Graph> = backend()?;
            let ctl = controller::Controller::new(graph.clone())?;
            let quit = Arc::new(AtomicBool::new(false));
            let q2 = quit.clone();
            ctrlc::set_handler(move || q2.store(true, Ordering::SeqCst))?;
            let handle = tray::start(ctl.clone(), quit.clone())?;
            ui::run(ctl.clone(), graph, quit, open);
            if !ctl.shutdown() {
                eprintln!("pipeduck: cleanup did not finish; check for a leftover pipeduck sink");
            }
            handle.shutdown();
        }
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
            println!("voice:    {}", c.voice_source.as_ref().map(|s| s.display()).unwrap_or_else(|| "(not selected)".into()));
            println!("mic:      {}", c.mic_source.as_ref().map(|m| m.display()).unwrap_or_else(|| "default".into()));
            if let Some(p) = &c.active_profile {
                println!("profile:  {p}");
            }
            if !c.never_duck.is_empty() {
                println!("never duck: {}", c.never_duck.iter().map(|s| s.display()).collect::<Vec<_>>().join(", "));
            }
        }
        Cmd::Sources => {
            let g = backend()?;
            for i in g.sink_inputs()?.iter().filter(|i| i.identity().is_playback_stream()) {
                println!("{:>4}  {}", i.index, display_name(&i.identity()));
            }
        }
        Cmd::SelectSource { index } => {
            let g = backend()?;
            let inputs = g.sink_inputs()?;
            let input = inputs.iter().find(|i| i.index == index).with_context(|| format!("no playback stream #{index}"))?;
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
        Cmd::Route { yes_really_route } => {
            if !yes_really_route {
                bail!("`route` moves your audio streams onto a virtual sink; pass --yes-really-route to continue");
            }
            let _lock = paths::InstanceLock::acquire().map_err(|e| anyhow::anyhow!("{e}"))?;
            let g: Arc<dyn Graph> = backend()?;
            let config = Config::load()?;
            let store = SettingsStore::new(config.settings.clone());
            let stop = Arc::new(AtomicBool::new(false));
            let s2 = stop.clone();
            ctrlc::set_handler(move || s2.store(true, Ordering::SeqCst))?;
            let load = || Config::load();
            let ctx = RunContext { stop: &stop, settings: &store, reload_config: true, graph: g, options: RoutingOptions::default(), load_config: &load };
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
