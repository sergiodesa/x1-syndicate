//! App preferences changed from the window (settings.json in the settings folder).

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Publish the SC6000's beat as an Ableton Link session for Syndicate to follow.
    pub link_sync: bool,
    /// Shift Syndicate's beat against the players' (ms, + = earlier) to make up
    /// for different audio output latencies.
    pub link_offset_ms: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { link_sync: false, link_offset_ms: 0.0 }
    }
}

impl Settings {
    fn path() -> std::path::PathBuf {
        crate::paths::config_dir().join("settings.json")
    }

    pub fn load() -> Settings {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(), text);
        }
    }
}
