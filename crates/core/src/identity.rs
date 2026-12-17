//! Describing and matching audio streams.

use crate::config::ConfiguredSource;
use std::collections::BTreeMap;

pub type Props = BTreeMap<String, String>;

pub const PLAYBACK_CLASS: &str = "Stream/Output/Audio";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioIdentity {
    pub application_name: Option<String>,
    pub application_process_binary: Option<String>,
    pub media_name: Option<String>,
    pub media_role: Option<String>,
    pub media_class: Option<String>,
    pub node_name: Option<String>,
}

fn get(props: &Props, key: &str) -> Option<String> {
    props.get(key).filter(|v| !v.is_empty()).cloned()
}

fn field_matches(configured: &Option<String>, actual: &Option<String>) -> bool {
    match configured {
        None => true,
        Some(c) if c.is_empty() => true,
        Some(c) => actual.as_deref() == Some(c.as_str()),
    }
}

fn same_present(left: &Option<String>, right: &Option<String>) -> bool {
    matches!((left, right), (Some(l), Some(r)) if !l.is_empty() && l == r)
}

/// Heuristic used to suggest call streams and to accept a re-created stream.
pub fn looks_like_voice_text<'a>(parts: impl IntoIterator<Item = &'a Option<String>>) -> bool {
    let text: String = parts
        .into_iter()
        .filter_map(|p| p.as_deref())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    [
        "voice",
        "webrtc",
        "discord",
        "communication",
        "playstream",
        "zoom",
        "teams",
        "telegram",
        "signal",
        "mumble",
        "teamspeak",
        "skype",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

impl AudioIdentity {
    pub fn from_props(props: &Props) -> Self {
        Self {
            application_name: get(props, "application.name"),
            application_process_binary: get(props, "application.process.binary"),
            media_name: get(props, "media.name"),
            media_role: get(props, "media.role"),
            media_class: get(props, "media.class"),
            node_name: get(props, "node.name"),
        }
    }

    pub fn is_playback_stream(&self) -> bool {
        self.media_class.as_deref() == Some(PLAYBACK_CLASS)
    }

    fn parts(&self) -> [&Option<String>; 5] {
        [&self.application_name, &self.application_process_binary, &self.media_name, &self.media_role, &self.node_name]
    }

    pub fn looks_like_voice_source(&self) -> bool {
        looks_like_voice_text(self.parts())
    }

    /// True for streams that are probably a voice call: the voice heuristic above
    /// plus more well-known call apps. Used only to suggest a call stream; it never
    /// decides which stream is ducked or excluded.
    pub fn is_suggested_call_app(&self) -> bool {
        const EXTRA: [&str; 7] = ["slack", "element", "webex", "jitsi", "meet", "whatsapp", "facetime"];
        if !self.is_playback_stream() {
            return false;
        }
        if self.looks_like_voice_source() {
            return true;
        }
        let text = [&self.application_name, &self.application_process_binary]
            .into_iter()
            .filter_map(|p| p.as_deref())
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        EXTRA.iter().any(|n| text.contains(n))
    }

    /// Every configured field equals the stream's value; no fuzzy matching.
    pub fn matches_exactly(&self, s: &ConfiguredSource) -> bool {
        field_matches(&s.application_name, &self.application_name)
            && field_matches(&s.application_process_binary, &self.application_process_binary)
            && field_matches(&s.media_name, &self.media_name)
            && field_matches(&s.media_role, &self.media_role)
            && field_matches(&s.media_class, &self.media_class)
            && field_matches(&s.node_name, &self.node_name)
    }

    /// Same application and a candidate that itself looks like a voice stream.
    /// A saved voice hint alone must not let every stream of the same binary
    /// (notification sounds, music in the same browser) stand in for the call.
    fn matches_voice_variant(&self, s: &ConfiguredSource) -> bool {
        self.is_playback_stream()
            && field_matches(&s.media_class, &self.media_class)
            && same_present(&s.application_process_binary, &self.application_process_binary)
            && self.looks_like_voice_source()
    }

    pub fn matches_configured_source(&self, s: &ConfiguredSource) -> bool {
        self.matches_exactly(s) || self.matches_voice_variant(s)
    }

    /// Stable application identity, ignoring volatile fields such as the media
    /// name: what a stream re-created by the same application looks like.
    pub fn matches_stable_source(&self, s: &ConfiguredSource) -> bool {
        if !self.is_playback_stream() || !field_matches(&s.media_class, &self.media_class) {
            return false;
        }
        if s.application_process_binary.as_deref().is_some_and(|b| !b.is_empty()) {
            return same_present(&s.application_process_binary, &self.application_process_binary);
        }
        if s.application_name.as_deref().is_some_and(|n| !n.is_empty()) {
            return same_present(&s.application_name, &self.application_name);
        }
        false
    }

    /// How closely this stream resembles a saved source. Used to pick the best
    /// candidate when several streams could match.
    pub fn similarity(&self, s: &ConfiguredSource) -> u32 {
        let mut score = 0;
        let mut add = |c: &Option<String>, a: &Option<String>, weight: u32| {
            if same_present(c, a) {
                score += weight;
            }
        };
        add(&s.application_process_binary, &self.application_process_binary, 8);
        add(&s.application_name, &self.application_name, 4);
        add(&s.media_name, &self.media_name, 4);
        add(&s.media_role, &self.media_role, 2);
        add(&s.node_name, &self.node_name, 2);
        score
    }

    pub fn label(&self) -> String {
        source_label(self)
    }
}

pub fn source_label(identity: &AudioIdentity) -> String {
    let v = |o: &Option<String>, fallback: &str| {
        o.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| fallback.to_string())
    };
    format!(
        "{} / {} / {}",
        v(&identity.application_name, "unknown-app"),
        v(&identity.application_process_binary, "unknown-bin"),
        v(&identity.media_name, "unknown-media")
    )
}

/// Application names that describe a library, not the app the user knows.
const GENERIC_APP_NAMES: &[&str] = &[
    "webrtc voiceengine",
    "chromium",
    "chromium input",
    "chrome",
    "libcanberra",
    "alsa plug-in",
    "pipewire alsa",
    "pulseaudio",
    "audio stream",
    "playback",
    "unknown-app",
];

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// The name a person would give the app: "Discord", "Spotify", "Firefox".
pub fn display_name(identity: &AudioIdentity) -> String {
    let clean = |o: &Option<String>| o.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let app = clean(&identity.application_name);
    let bin = clean(&identity.application_process_binary).filter(|b| !b.eq_ignore_ascii_case("unknown-bin"));
    let generic = app.as_deref().map(|a| GENERIC_APP_NAMES.contains(&a.to_lowercase().as_str())).unwrap_or(true);
    match (app, bin) {
        (Some(a), _) if !generic => a,
        (_, Some(b)) => {
            let base = b.rsplit('/').next().unwrap_or(&b).trim_end_matches(".exe").to_string();
            // Binaries are often lower-case ("discord"): present them as names.
            if base.chars().any(|c| c.is_uppercase()) {
                base
            } else {
                title_case(&base)
            }
        }
        (Some(a), None) => a,
        (None, None) => {
            clean(&identity.node_name).or_else(|| clean(&identity.media_name)).unwrap_or_else(|| "Unknown app".into())
        }
    }
}

pub fn configured_source_from_identity(label: &str, identity: &AudioIdentity) -> ConfiguredSource {
    let _ = label;
    ConfiguredSource {
        label: Some(display_name(identity)),
        application_name: identity.application_name.clone(),
        application_process_binary: identity.application_process_binary.clone(),
        media_name: identity.media_name.clone(),
        media_role: identity.media_role.clone(),
        media_class: identity.media_class.clone(),
        node_name: identity.node_name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(pairs: &[(&str, &str)]) -> AudioIdentity {
        AudioIdentity::from_props(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }

    #[test]
    fn suggests_known_call_apps_only() {
        let call = identity(&[
            ("application.name", "Slack"),
            ("application.process.binary", "slack"),
            ("media.name", "audio stream"),
            ("media.class", "Stream/Output/Audio"),
        ]);
        assert!(call.is_suggested_call_app());
        let music = identity(&[
            ("application.name", "Spotify"),
            ("application.process.binary", "spotify"),
            ("media.name", "Song"),
            ("media.class", "Stream/Output/Audio"),
        ]);
        assert!(!music.is_suggested_call_app());
        let discord = identity(&[
            ("application.name", "WEBRTC VoiceEngine"),
            ("application.process.binary", "discord"),
            ("media.class", "Stream/Output/Audio"),
        ]);
        assert!(discord.is_suggested_call_app());
    }

    #[test]
    fn discord_webrtc_variant_matches() {
        let call = identity(&[
            ("application.name", "WEBRTC VoiceEngine"),
            ("application.process.binary", "discord"),
            ("media.class", "Stream/Output/Audio"),
        ]);
        let saved = ConfiguredSource {
            application_name: Some("Discord".into()),
            application_process_binary: Some("discord".into()),
            media_class: Some(PLAYBACK_CLASS.into()),
            ..Default::default()
        };
        assert!(call.matches_configured_source(&saved));
        assert!(!call.matches_exactly(&saved));
    }

    #[test]
    fn saved_voice_hint_alone_does_not_match_music() {
        let saved = ConfiguredSource {
            application_process_binary: Some("firefox".into()),
            media_name: Some("WebRTC call".into()),
            media_class: Some(PLAYBACK_CLASS.into()),
            ..Default::default()
        };
        let music = identity(&[
            ("application.name", "Firefox"),
            ("application.process.binary", "firefox"),
            ("media.name", "Album Track"),
            ("media.class", "Stream/Output/Audio"),
        ]);
        assert!(!music.matches_configured_source(&saved));
        assert!(music.matches_stable_source(&saved));
    }

    #[test]
    fn stable_match_needs_an_anchor() {
        let none = ConfiguredSource { media_name: Some("x".into()), ..Default::default() };
        let id = identity(&[("media.class", "Stream/Output/Audio"), ("media.name", "x")]);
        assert!(!id.matches_stable_source(&none));
    }

    #[test]
    fn similarity_prefers_closer_streams() {
        let saved = ConfiguredSource {
            application_process_binary: Some("firefox".into()),
            media_name: Some("call-tab".into()),
            ..Default::default()
        };
        let a = identity(&[("application.process.binary", "firefox"), ("media.name", "other")]);
        let b = identity(&[("application.process.binary", "firefox"), ("media.name", "call-tab")]);
        assert!(b.similarity(&saved) > a.similarity(&saved));
    }

    #[test]
    fn label_has_fallbacks() {
        assert_eq!(source_label(&AudioIdentity::default()), "unknown-app / unknown-bin / unknown-media");
    }

    #[test]
    fn display_name_prefers_the_app_people_know() {
        let id = |app: &str, bin: &str| AudioIdentity {
            application_name: Some(app.into()),
            application_process_binary: Some(bin.into()),
            ..Default::default()
        };
        assert_eq!(display_name(&id("WEBRTC VoiceEngine", "Discord")), "Discord");
        assert_eq!(display_name(&id("WEBRTC VoiceEngine", "discord")), "Discord");
        assert_eq!(display_name(&id("Spotify", "unknown-bin")), "Spotify");
        assert_eq!(display_name(&id("Firefox", "firefox")), "Firefox");
        assert_eq!(display_name(&AudioIdentity::default()), "Unknown app");
    }
}
