//! What survives a restart: which robot, its PIN, how often to look at it.
//!
//! A GUI app on macOS never sees the shell profile, so `DUCK_ROBOT` and `DUCK_PIN` exported there
//! do not reach it. They are read once as a seed, and from then on this file is the answer.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// The advertised name passed as `--name`. `None` lets duckctl pick the first robot it finds.
    pub robot: Option<String>,
    /// Handed to duckctl as `DUCK_PIN` in its environment, never on its command line.
    pub pin: Option<String>,
    /// Minutes between background `health` reads. 0 turns them off: the robot is then only
    /// contacted when you ask for something.
    pub poll_minutes: u64,
    /// The battery percentage next to the icon.
    pub show_battery_in_bar: bool,
    /// Notify once when the battery falls below this.
    pub low_battery_percent: f64,
    /// Path to duckctl, when it is not somewhere the usual places cover.
    pub duckctl: Option<PathBuf>,
    /// Each robot's last address on the network, for the wifi lane. Learned, not set: a wrong one
    /// costs one failed connect, then the robot is reached over Bluetooth and the address renewed.
    pub addresses: std::collections::BTreeMap<String, std::net::IpAddr>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            robot: std::env::var("DUCK_ROBOT").ok().filter(|s| !s.is_empty()),
            pin: std::env::var("DUCK_PIN").ok().filter(|s| !s.is_empty()),
            poll_minutes: 5,
            show_battery_in_bar: true,
            low_battery_percent: 20.0,
            duckctl: None,
            addresses: Default::default(),
        }
    }
}

pub fn path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("microduck-companion")
        .join("config.json")
}

impl Config {
    pub fn load() -> Self {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(text) = serde_json::to_string_pretty(self) else { return };
        if std::fs::write(&p, text).is_ok() {
            // It holds the PIN.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
}
