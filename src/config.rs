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

#[cfg(test)]
mod db_conf_tests {
    use super::*;

    #[test]
    fn parses_db_conf_with_defaults() {
        let c = parse_db_conf("url=mysql://laits_backup:secret@localhost:3306/laits_backup\n").unwrap();
        assert_eq!(c.url, "mysql://laits_backup:secret@localhost:3306/laits_backup");
        assert_eq!(c.interval_minutes, 60);
    }

    #[test]
    fn parses_interval_and_ignores_comments() {
        let c = parse_db_conf("# comment\nurl=mysql://u:p@localhost/laits_backup\ninterval_minutes=15\n").unwrap();
        assert_eq!(c.interval_minutes, 15);
    }

    #[test]
    fn rejects_missing_url_and_zero_interval() {
        assert!(parse_db_conf("interval_minutes=5\n").is_err());
        assert!(parse_db_conf("url=mysql://u:p@localhost/x\ninterval_minutes=0\n").is_err());
    }
}

/// Database settings from `db.conf`. The password is inside `url`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbConfig {
    pub url: String,
    pub interval_minutes: u64,
}

pub fn db_config_path() -> PathBuf {
    config_dir().join("db.conf")
}

/// Parse `key=value` lines. Blank lines and lines starting with `#` are ignored.
/// `url` is required; `interval_minutes` defaults to 60 and must be at least 1.
pub fn parse_db_conf(text: &str) -> Result<DbConfig, String> {
    let mut url = None;
    let mut interval = None;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("db.conf: expected key=value, got {line:?}"))?;
        match key.trim() {
            "url" => url = Some(value.trim().to_string()),
            "interval_minutes" => {
                let n: u64 = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("db.conf: interval_minutes is not a number: {value:?}"))?;
                interval = Some(n);
            }
            other => return Err(format!("db.conf: unknown key {other:?}")),
        }
    }
    let url = url.ok_or("db.conf: url is required")?;
    let interval_minutes = interval.unwrap_or(60);
    if interval_minutes < 1 {
        return Err("db.conf: interval_minutes must be at least 1".into());
    }
    Ok(DbConfig { url, interval_minutes })
}

/// `Ok(None)` when `db.conf` does not exist.
pub fn load_db_config() -> Result<Option<DbConfig>, String> {
    let path = db_config_path();
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    parse_db_conf(&text).map(Some)
}
