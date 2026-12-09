//! XDG autostart entry (`~/.config/autostart/pipeduck.desktop`).

use anyhow::{Context, Result};
use std::path::PathBuf;

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("autostart").join("pipeduck.desktop"))
}

pub fn enabled() -> bool {
    path().is_some_and(|p| p.exists())
}

pub fn set(on: bool) -> Result<()> {
    let p = path().context("no home directory")?;
    if !on {
        return match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(p.parent().unwrap())?;
    let exe =
        std::env::current_exe().ok().and_then(|e| e.to_str().map(String::from)).unwrap_or_else(|| "pipeduck".into());
    let quoted = format!("\"{}\"", exe.replace('\\', "\\\\").replace('"', "\\\""));
    std::fs::write(&p, format!("[Desktop Entry]\nType=Application\nName=PipeDuck\nComment=Automatic audio ducking\nExec={quoted} tray\nIcon=pipeduck\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"))?;
    Ok(())
}
