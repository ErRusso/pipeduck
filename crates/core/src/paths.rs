//! Well-known paths and the single-instance lock.

use anyhow::{bail, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

pub fn config_dir() -> Result<PathBuf> {
    if let Some(dir) = env_path("XDG_CONFIG_HOME") {
        return Ok(dir);
    }
    match env_path("HOME") {
        Some(home) => Ok(home.join(".config")),
        None => bail!("cannot determine the configuration directory (HOME is unset)"),
    }
}

pub fn config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("pipeduck").join("config.toml"))
}

/// Directory for runtime state. Without `XDG_RUNTIME_DIR` a private per-user
/// directory is used and its ownership and mode are verified.
pub fn runtime_dir() -> Result<PathBuf> {
    if let Some(dir) = env_path("XDG_RUNTIME_DIR") {
        return Ok(dir);
    }
    let uid = unsafe { libc::getuid() };
    let dir = std::env::temp_dir().join(format!("pipeduck-run-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e).with_context(|| format!("cannot create {}", dir.display())),
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.permissions().mode() & 0o077 != 0 {
        bail!("{} is not a private directory owned by you; set XDG_RUNTIME_DIR", dir.display());
    }
    Ok(dir)
}

pub fn lock_path() -> Result<PathBuf> {
    let dir = runtime_dir()?.join("pipeduck");
    fs::create_dir_all(&dir)?;
    // The C++ release used the same name, so old and new builds exclude each other.
    Ok(dir.join("tray.lock"))
}

/// Holds the exclusive single-instance lock for as long as it lives.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("pipeduck is already running{}", .0.map(|p| format!(" as process {p}")).unwrap_or_default())]
    AlreadyRunning(Option<u32>),
    #[error("could not take the instance lock: {0}")]
    Io(#[from] anyhow::Error),
}

pub fn read_lock_holder(path: &Path) -> Option<u32> {
    let mut text = String::new();
    File::open(path).ok()?.read_to_string(&mut text).ok()?;
    text.trim().parse().ok().filter(|pid| *pid > 0)
}

impl InstanceLock {
    pub fn acquire() -> std::result::Result<Self, LockError> {
        let path = lock_path()?;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .with_context(|| format!("could not open {}", path.display()))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            return Err(LockError::AlreadyRunning(read_lock_holder(&path)));
        }
        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", std::process::id());
        Ok(Self { _file: file })
    }
}
