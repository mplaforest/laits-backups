use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A backup target. `connected` becomes true only after a successful SSH login
/// with the generated key; only connected servers appear in the Servers menu.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub connected: bool,
}

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Config {
    #[serde(default)]
    pub servers: Vec<Server>,
}

/// `~/.config/laits-backup` on Linux (platform equivalent elsewhere).
pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("laits-backup")
}

pub fn keys_dir() -> PathBuf {
    config_dir().join("keys")
}

pub fn known_hosts_path() -> PathBuf {
    config_dir().join("known_hosts")
}

pub fn private_key_path(id: &str) -> PathBuf {
    keys_dir().join(id)
}

fn servers_file() -> PathBuf {
    config_dir().join("servers.json")
}

impl Config {
    pub fn load() -> Result<Self, String> {
        let path = servers_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))
    }

    pub fn save(&self) -> Result<(), String> {
        fs::create_dir_all(config_dir()).map_err(|e| e.to_string())?;
        let path = servers_file();
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&tmp, text).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &path).map_err(|e| format!("replacing {}: {e}", path.display()))
    }
}
