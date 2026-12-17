//! Configuration: a TOML file that stays compatible with the C++ releases.
//!
//! Reading is lenient (unknown keys are ignored); writing edits the existing
//! document in place with `toml_edit`, so comments and ordering survive. Saves
//! are atomic, follow symlinks (dotfile managers) and keep file permissions.

use crate::paths;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use toml_edit::{value, Array, ArrayOfTables, DocumentMut, Item, Table, Value};

pub const DEFAULT_VAD: f64 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Trigger {
    #[default]
    Call,
    Mic,
    Both,
}

impl Trigger {
    pub const ALL: [Trigger; 3] = [Trigger::Call, Trigger::Mic, Trigger::Both];

    pub fn name(self) -> &'static str {
        match self {
            Trigger::Call => "call",
            Trigger::Mic => "mic",
            Trigger::Both => "both",
        }
    }

    pub fn wants_call(self) -> bool {
        matches!(self, Trigger::Call | Trigger::Both)
    }
    pub fn wants_mic(self) -> bool {
        matches!(self, Trigger::Mic | Trigger::Both)
    }
}

impl std::str::FromStr for Trigger {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_lowercase().as_str() {
            "call" | "voice" | "call-stream" => Ok(Trigger::Call),
            "mic" | "microphone" | "my-voice" => Ok(Trigger::Mic),
            "both" | "any" | "call+mic" | "mic+call" => Ok(Trigger::Both),
            other => bail!("invalid trigger '{other}' (expected call, mic or both)"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfiguredSource {
    pub label: Option<String>,
    pub application_name: Option<String>,
    pub application_process_binary: Option<String>,
    pub media_name: Option<String>,
    pub media_role: Option<String>,
    pub media_class: Option<String>,
    pub node_name: Option<String>,
}

impl ConfiguredSource {
    pub fn has_match_fields(&self) -> bool {
        self.application_name.is_some()
            || self.application_process_binary.is_some()
            || self.media_name.is_some()
            || self.media_role.is_some()
            || self.media_class.is_some()
            || self.node_name.is_some()
    }

    pub fn display(&self) -> String {
        self.label
            .clone()
            .or_else(|| self.application_name.clone())
            .or_else(|| self.application_process_binary.clone())
            .unwrap_or_else(|| "configured source".into())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfiguredMic {
    pub name: Option<String>,
    pub label: Option<String>,
}

impl ConfiguredMic {
    pub fn display(&self) -> String {
        self.label.clone().or_else(|| self.name.clone()).unwrap_or_else(|| "default".into())
    }
}

/// The tunable ducking parameters, shared by the config, profiles and engine.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub duck_percent: i32,
    pub vad_threshold: f64,
    /// True while `mic_vad_threshold` is unset: the microphone follows
    /// `vad_threshold`. Setting it explicitly clears the link.
    pub mic_follows_call: bool,
    pub mic_vad_threshold: f64,
    pub hold_ms: i32,
    pub attack_fade_ms: i32,
    pub release_fade_ms: i32,
    pub trigger: Trigger,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            duck_percent: 25,
            vad_threshold: DEFAULT_VAD,
            mic_follows_call: true,
            mic_vad_threshold: DEFAULT_VAD,
            hold_ms: 700,
            attack_fade_ms: 80,
            release_fade_ms: 320,
            trigger: Trigger::Call,
        }
    }
}

fn clamp_threshold(v: f64) -> f64 {
    (if v.is_finite() { v } else { DEFAULT_VAD }).clamp(0.0025, 0.2)
}

impl Settings {
    pub fn normalized(&self) -> Settings {
        let mut s = self.clone();
        s.duck_percent = s.duck_percent.clamp(0, 100);
        s.vad_threshold = clamp_threshold(s.vad_threshold);
        s.mic_vad_threshold = if s.mic_follows_call { s.vad_threshold } else { clamp_threshold(s.mic_vad_threshold) };
        s.hold_ms = s.hold_ms.clamp(0, 4000);
        s.attack_fade_ms = s.attack_fade_ms.clamp(0, 2000);
        s.release_fade_ms = s.release_fade_ms.clamp(0, 3000);
        s
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Profile {
    pub settings: Settings,
    pub voice_source: Option<ConfiguredSource>,
    pub mic_source: Option<ConfiguredMic>,
}

/// An app that ducks to its own level instead of the global one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLevel {
    pub source: ConfiguredSource,
    /// Volume of this app while others are fully ducked, 0-100.
    pub percent: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub settings: Settings,
    pub active_profile: Option<String>,
    pub voice_source: Option<ConfiguredSource>,
    pub mic_source: Option<ConfiguredMic>,
    pub profiles: BTreeMap<String, Profile>,
    /// Streams that are never ducked (for example a music player you always want to hear).
    pub never_duck: Vec<ConfiguredSource>,
    /// Apps that duck to their own level (see `AppLevel`).
    pub app_levels: Vec<AppLevel>,
    /// Desktop notifications for restore failures and recoveries.
    pub notifications: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            settings: Settings::default(),
            active_profile: None,
            voice_source: None,
            mic_source: None,
            profiles: BTreeMap::new(),
            never_duck: Vec::new(),
            app_levels: Vec::new(),
            notifications: true,
        }
    }
}

pub fn validate_profile_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("profile name must not be empty");
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("invalid profile name '{name}' (use letters, digits, '-' or '_')");
    }
    Ok(())
}

// ---------------------------------------------------------------- parsing

fn get_int(t: &Table, key: &str) -> Result<Option<i32>> {
    match t.get(key) {
        None => Ok(None),
        Some(item) => {
            let n = item.as_integer().ok_or_else(|| anyhow!("{key}: expected an integer"))?;
            Ok(Some(n.clamp(i32::MIN as i64, i32::MAX as i64) as i32))
        }
    }
}

fn get_float(t: &Table, key: &str) -> Result<Option<f64>> {
    match t.get(key) {
        None => Ok(None),
        Some(item) => {
            let f = item
                .as_float()
                .or_else(|| item.as_integer().map(|i| i as f64))
                .ok_or_else(|| anyhow!("{key}: expected a number"))?;
            if !f.is_finite() {
                bail!("{key}: expected a finite number");
            }
            Ok(Some(f))
        }
    }
}

fn get_str(t: &Table, key: &str) -> Result<Option<String>> {
    match t.get(key) {
        None => Ok(None),
        Some(item) => Ok(Some(item.as_str().ok_or_else(|| anyhow!("{key}: expected a quoted string"))?.to_string())),
    }
}

fn parse_settings(t: &Table) -> Result<(Settings, bool)> {
    let mut s = Settings::default();
    if let Some(v) = get_int(t, "duck_percent")? {
        s.duck_percent = v;
    }
    if let Some(v) = get_float(t, "vad_threshold")? {
        s.vad_threshold = v;
    }
    if let Some(v) = get_float(t, "mic_vad_threshold")? {
        s.mic_vad_threshold = v;
        s.mic_follows_call = false;
    }
    if let Some(v) = get_int(t, "hold_ms")? {
        s.hold_ms = v;
    }
    if let Some(v) = get_int(t, "attack_fade_ms")? {
        s.attack_fade_ms = v;
    }
    if let Some(v) = get_int(t, "release_fade_ms")? {
        s.release_fade_ms = v;
    }
    if let Some(v) = get_str(t, "trigger")? {
        s.trigger = v.parse()?;
    }
    Ok((s.normalized(), !s.mic_follows_call))
}

fn parse_source(t: &Table) -> Result<ConfiguredSource> {
    Ok(ConfiguredSource {
        label: get_str(t, "label")?,
        application_name: get_str(t, "application_name")?,
        application_process_binary: get_str(t, "application_process_binary")?,
        media_name: get_str(t, "media_name")?,
        media_role: get_str(t, "media_role")?,
        media_class: get_str(t, "media_class")?,
        node_name: get_str(t, "node_name")?,
    })
}

fn parse_mic(t: &Table) -> Result<ConfiguredMic> {
    Ok(ConfiguredMic { name: get_str(t, "name")?, label: get_str(t, "label")? })
}

impl Config {
    pub fn parse(text: &str) -> Result<Config> {
        let doc: DocumentMut = text.parse().map_err(|e| anyhow!("{e}"))?;
        let root = doc.as_table();
        let mut config = Config::default();
        config.settings = parse_settings(root)?.0;
        if let Some(name) = get_str(root, "active_profile")? {
            validate_profile_name(&name)?;
            config.active_profile = Some(name);
        }
        if let Some(t) = root.get("voice_source").and_then(Item::as_table) {
            config.voice_source = Some(parse_source(t)?);
        }
        if let Some(t) = root.get("mic_source").and_then(Item::as_table) {
            config.mic_source = Some(parse_mic(t)?);
        }
        if let Some(arr) = root.get("never_duck").and_then(Item::as_array_of_tables) {
            for t in arr.iter() {
                config.never_duck.push(parse_source(t)?);
            }
        }
        if let Some(arr) = root.get("app_level").and_then(Item::as_array_of_tables) {
            for t in arr.iter() {
                let percent = get_int(t, "percent")?.unwrap_or(100).clamp(0, 100);
                config.app_levels.push(AppLevel { source: parse_source(t)?, percent });
            }
        }
        if let Some(v) = root.get("notifications").and_then(Item::as_bool) {
            config.notifications = v;
        }
        if let Some(profiles) = root.get("profiles").and_then(Item::as_table) {
            for (name, item) in profiles.iter() {
                validate_profile_name(name)?;
                let Some(t) = item.as_table() else { continue };
                let (settings, _) = parse_settings(t)?;
                config.profiles.insert(
                    name.to_string(),
                    Profile {
                        settings,
                        voice_source: t.get("voice_source").and_then(Item::as_table).map(parse_source).transpose()?,
                        mic_source: t.get("mic_source").and_then(Item::as_table).map(parse_mic).transpose()?,
                    },
                );
            }
        }
        Ok(config)
    }

    /// Loads the config, or the defaults when no file exists yet.
    pub fn load() -> Result<Config> {
        Self::load_from(&paths::config_path()?)
    }

    pub fn load_from(path: &Path) -> Result<Config> {
        match fs::read_to_string(path) {
            Ok(text) => Config::parse(&text).with_context(|| format!("invalid TOML in {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    pub fn exists() -> bool {
        paths::config_path().map(|p| p.exists()).unwrap_or(false)
    }

    /// Reads the current file, applies `change` and writes it back. Always
    /// edits the latest on-disk state so concurrent writers lose less.
    pub fn update<R>(change: impl FnOnce(&mut Config) -> R) -> Result<R> {
        let path = paths::config_path()?;
        let mut config = Self::load_from(&path)?;
        let result = change(&mut config);
        config.save_to(&path)?;
        Ok(result)
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&paths::config_path()?)
    }

    pub fn apply_profile(&mut self, name: &str) -> Result<()> {
        let profile = self.profiles.get(name).cloned().ok_or_else(|| {
            let available: Vec<&str> = self.profiles.keys().map(String::as_str).collect();
            if available.is_empty() {
                anyhow!("unknown profile '{name}'; no profiles are configured")
            } else {
                anyhow!("unknown profile '{name}'; available profiles: {}", available.join(", "))
            }
        })?;
        self.settings = profile.settings.normalized();
        if profile.voice_source.is_some() {
            self.voice_source = profile.voice_source;
        }
        if profile.mic_source.is_some() {
            self.mic_source = profile.mic_source;
        }
        self.active_profile = Some(name.to_string());
        Ok(())
    }

    pub fn snapshot_profile(&self) -> Profile {
        Profile {
            settings: self.settings.clone(),
            voice_source: self.voice_source.clone(),
            mic_source: self.mic_source.clone(),
        }
    }

    // ---------------------------------------------------------------- writing

    pub fn serialize_into(&self, existing: Option<&str>) -> String {
        let mut doc: DocumentMut = existing.and_then(|t| t.parse().ok()).unwrap_or_else(|| {
            let mut d = DocumentMut::new();
            d.decor_mut().set_prefix("# pipeduck configuration\n# https://github.com/ErRusso/pipeduck\n\n");
            d
        });
        let root = doc.as_table_mut();
        write_settings(root, &self.settings);
        set_opt_str(root, "active_profile", self.active_profile.as_deref());
        set_section(root, "voice_source", self.voice_source.as_ref().map(source_table));
        set_section(root, "mic_source", self.mic_source.as_ref().map(mic_table));
        if self.never_duck.is_empty() {
            root.remove("never_duck");
        } else {
            let mut arr = ArrayOfTables::new();
            for s in &self.never_duck {
                arr.push(source_table(s));
            }
            root.insert("never_duck", Item::ArrayOfTables(arr));
        }
        if self.app_levels.is_empty() {
            root.remove("app_level");
        } else {
            let mut arr = ArrayOfTables::new();
            for a in &self.app_levels {
                let mut t = source_table(&a.source);
                t.insert("percent", value(i64::from(a.percent)));
                arr.push(t);
            }
            root.insert("app_level", Item::ArrayOfTables(arr));
        }
        set_scalar(root, "notifications", Value::from(self.notifications));

        if self.profiles.is_empty() {
            root.remove("profiles");
        } else {
            if !root.get("profiles").is_some_and(Item::is_table) {
                let mut t = Table::new();
                t.set_implicit(true);
                root.insert("profiles", Item::Table(t));
            }
            let profiles = root["profiles"].as_table_mut().expect("profiles is a table");
            let stale: Vec<String> =
                profiles.iter().map(|(k, _)| k.to_string()).filter(|k| !self.profiles.contains_key(k)).collect();
            for key in stale {
                profiles.remove(&key);
            }
            for (name, profile) in &self.profiles {
                if !profiles.get(name).is_some_and(Item::is_table) {
                    profiles.insert(name, Item::Table(Table::new()));
                }
                let t = profiles[name.as_str()].as_table_mut().expect("profile is a table");
                // Profiles always record the microphone threshold explicitly.
                let mut settings = profile.settings.clone();
                if settings.mic_follows_call {
                    settings.mic_vad_threshold = settings.vad_threshold;
                }
                write_settings(t, &Settings { mic_follows_call: false, ..settings });
                set_section(t, "voice_source", profile.voice_source.as_ref().map(source_table));
                set_section(t, "mic_source", profile.mic_source.as_ref().map(mic_table));
            }
        }
        doc.to_string()
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        // Write through symlinks: replace the real file, never the link.
        let target: PathBuf = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let parent = target.parent().ok_or_else(|| anyhow!("config path has no parent"))?;
        fs::create_dir_all(parent)?;
        let existing = fs::read_to_string(&target).ok();
        let text = self.normalized_for_save().serialize_into(existing.as_deref());

        let mode = fs::metadata(&target).map(|m| m.permissions().mode() & 0o7777).unwrap_or(0o644);
        let tmp = parent.join(format!(
            ".{}.tmp.{}.{}",
            target.file_name().and_then(|n| n.to_str()).unwrap_or("config"),
            std::process::id(),
            TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let result = (|| -> Result<()> {
            let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &target).with_context(|| format!("failed to replace {}", target.display()))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
            return result;
        }
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    fn normalized_for_save(&self) -> Config {
        let mut c = self.clone();
        c.settings = c.settings.normalized();
        for p in c.profiles.values_mut() {
            p.settings = p.settings.normalized();
        }
        c
    }
}

static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Sets a scalar while keeping the comment and spacing around an existing value.
fn set_scalar(t: &mut Table, key: &str, mut new: Value) {
    // Edit in place: the comments above a key live on the key, and the comment
    // after it on the old value.
    if let Some(Item::Value(old)) = t.get_mut(key) {
        *new.decor_mut() = old.decor().clone();
        *old = new;
        return;
    }
    t.insert(key, Item::Value(new));
}

fn set_opt_str(t: &mut Table, key: &str, v: Option<&str>) {
    match v {
        Some(s) => set_scalar(t, key, Value::from(s)),
        None => {
            t.remove(key);
        }
    }
}

fn write_settings(t: &mut Table, s: &Settings) {
    set_scalar(t, "duck_percent", Value::from(s.duck_percent as i64));
    set_scalar(t, "vad_threshold", Value::from(round4(s.vad_threshold)));
    if s.mic_follows_call {
        t.remove("mic_vad_threshold");
    } else {
        set_scalar(t, "mic_vad_threshold", Value::from(round4(s.mic_vad_threshold)));
    }
    set_scalar(t, "hold_ms", Value::from(s.hold_ms as i64));
    set_scalar(t, "attack_fade_ms", Value::from(s.attack_fade_ms as i64));
    set_scalar(t, "release_fade_ms", Value::from(s.release_fade_ms as i64));
    set_scalar(t, "trigger", Value::from(s.trigger.name()));
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn set_section(t: &mut Table, key: &str, section: Option<Table>) {
    match section {
        None => {
            t.remove(key);
        }
        Some(new) => {
            if let Some(existing) = t.get_mut(key).and_then(Item::as_table_mut) {
                // Replace values but keep the table's own decor (comments above it).
                let decor = existing.decor().clone();
                *existing = new;
                *existing.decor_mut() = decor;
            } else {
                t.insert(key, Item::Table(new));
            }
        }
    }
}

fn source_table(s: &ConfiguredSource) -> Table {
    let mut t = Table::new();
    for (key, v) in [
        ("label", &s.label),
        ("application_name", &s.application_name),
        ("application_process_binary", &s.application_process_binary),
        ("media_name", &s.media_name),
        ("media_role", &s.media_role),
        ("media_class", &s.media_class),
        ("node_name", &s.node_name),
    ] {
        if let Some(v) = v {
            t.insert(key, value(v.as_str()));
        }
    }
    t
}

fn mic_table(m: &ConfiguredMic) -> Table {
    let mut t = Table::new();
    if let Some(n) = &m.name {
        t.insert("name", value(n.as_str()));
    }
    if let Some(l) = &m.label {
        t.insert("label", value(l.as_str()));
    }
    t
}

#[allow(dead_code)]
fn _array_unused(_: Array) {}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const SAMPLE: &str = r#"
# my notes
duck_percent = 30 # quieter please
vad_threshold = 0.02
trigger = "both"
active_profile = "meeting"

[voice_source]
label = "Discord"
application_name = "Discord"
media_class = "Stream/Output/Audio"

[mic_source]
name = "alsa_input.usb"

[profiles.meeting]
duck_percent = 15
trigger = "mic"
mic_vad_threshold = 0.03

[profiles.meeting.voice_source]
application_name = "Zoom"
"#;

    #[test]
    fn parses_the_cpp_format() {
        let c = Config::parse(SAMPLE).unwrap();
        assert_eq!(c.settings.duck_percent, 30);
        assert_eq!(c.settings.trigger, Trigger::Both);
        assert!(c.settings.mic_follows_call);
        assert_eq!(c.voice_source.as_ref().unwrap().application_name.as_deref(), Some("Discord"));
        assert_eq!(c.mic_source.as_ref().unwrap().name.as_deref(), Some("alsa_input.usb"));
        let p = &c.profiles["meeting"];
        assert_eq!(p.settings.duck_percent, 15);
        assert!(!p.settings.mic_follows_call);
        assert_eq!(p.voice_source.as_ref().unwrap().application_name.as_deref(), Some("Zoom"));
        assert_eq!(c.active_profile.as_deref(), Some("meeting"));
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::parse("duck_percent = \"x\"").is_err());
        assert!(Config::parse("vad_threshold = nan").is_err());
        assert!(Config::parse("trigger = \"loud\"").is_err());
        assert!(Config::parse("[profiles.\"bad name\"]\nduck_percent = 1").is_err());
        assert!(Config::parse("duck_percent =").is_err());
    }

    #[test]
    fn clamps_out_of_range_values() {
        let c = Config::parse("duck_percent = 400\nvad_threshold = 9.0\nhold_ms = -5").unwrap();
        assert_eq!(c.settings.duck_percent, 100);
        assert_eq!(c.settings.vad_threshold, 0.2);
        assert_eq!(c.settings.hold_ms, 0);
    }

    #[test]
    fn saving_preserves_comments_and_unset_mic_threshold() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, SAMPLE).unwrap();
        let mut c = Config::load_from(&path).unwrap();
        c.settings.duck_percent = 40;
        c.save_to(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my notes"));
        assert!(text.contains("duck_percent = 40 # quieter please"), "{text}");
        let top = text.split("[profiles").next().unwrap();
        assert!(!top.contains("mic_vad_threshold"), "{text}");
        let again = Config::load_from(&path).unwrap();
        assert_eq!(again.settings.duck_percent, 40);
        assert!(again.settings.mic_follows_call);
    }

    #[test]
    fn saving_follows_symlinks_and_keeps_mode() {
        let dir = tempdir().unwrap();
        let real = dir.path().join("dotfiles.toml");
        let link = dir.path().join("config.toml");
        fs::write(&real, "duck_percent = 10\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut c = Config::load_from(&link).unwrap();
        c.settings.duck_percent = 33;
        c.save_to(&link).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(fs::read_to_string(&real).unwrap().contains("duck_percent = 33"));
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
    }

    #[test]
    fn concurrent_saves_never_leave_partial_files() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let handles: Vec<_> = (0..4)
            .map(|w| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for i in 0..25 {
                        let mut c = Config::default();
                        c.settings.duck_percent = (w * 25 + i) % 101;
                        c.save_to(&path).unwrap();
                    }
                })
            })
            .collect();
        for _ in 0..50 {
            if path.exists() {
                Config::load_from(&path).unwrap();
            }
        }
        for h in handles {
            h.join().unwrap();
        }
        let leftovers = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn profiles_round_trip_and_apply() {
        let mut c = Config::default();
        c.voice_source = Some(ConfiguredSource { application_name: Some("Zoom".into()), ..Default::default() });
        c.settings.duck_percent = 12;
        c.profiles.insert("focus".into(), c.snapshot_profile());
        c.settings.duck_percent = 80;
        let text = c.serialize_into(None);
        let back = Config::parse(&text).unwrap();
        assert_eq!(back.profiles["focus"].settings.duck_percent, 12);
        let mut back = back;
        back.apply_profile("focus").unwrap();
        assert_eq!(back.settings.duck_percent, 12);
        assert_eq!(back.active_profile.as_deref(), Some("focus"));
        assert!(back.apply_profile("nope").is_err());
    }

    #[test]
    fn never_duck_list_round_trips() {
        let mut c = Config::default();
        c.never_duck.push(ConfiguredSource { application_name: Some("Spotify".into()), ..Default::default() });
        let back = Config::parse(&c.serialize_into(None)).unwrap();
        assert_eq!(back.never_duck.len(), 1);
        assert_eq!(back.never_duck[0].application_name.as_deref(), Some("Spotify"));
    }

    #[test]
    fn app_levels_round_trip_and_clamp() {
        let mut c = Config::default();
        c.app_levels.push(AppLevel {
            source: ConfiguredSource { application_name: Some("Firefox".into()), ..Default::default() },
            percent: 60,
        });
        let back = Config::parse(&c.serialize_into(None)).unwrap();
        assert_eq!(back.app_levels, c.app_levels);
        let text = "[[app_level]]\napplication_name = \"X\"\npercent = 900\n";
        assert_eq!(Config::parse(text).unwrap().app_levels[0].percent, 100);
    }

    #[test]
    fn settings_mic_follows_call_when_linked() {
        let mut s = Settings::default();
        s.vad_threshold = 0.05;
        assert_eq!(s.normalized().mic_vad_threshold, 0.05);
        s.mic_follows_call = false;
        s.mic_vad_threshold = 0.5;
        assert_eq!(s.normalized().mic_vad_threshold, 0.2);
    }
}
