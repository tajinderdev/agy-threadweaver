use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub ucm_dir: PathBuf,
    pub store_dir: PathBuf,
    pub db_path: PathBuf,
    pub pid_file: PathBuf,
    pub token_file: PathBuf,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub log_level: String,
}

impl Default for Config {
    fn default() -> Self {
        let home = get_home_dir().unwrap_or_else(|| PathBuf::from("."));
        let ucm_dir = home.join(".ucm");
        let store_dir = ucm_dir.join("store");
        let db_path = store_dir.join("ucm_graph.sqlite");
        let pid_file = ucm_dir.join("ucm.pid");
        let token_file = ucm_dir.join("token");

        Self {
            ucm_dir,
            store_dir,
            db_path,
            pid_file,
            token_file,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 43110,
            log_level: "info".to_string(),
        }
    }
}

impl Config {
    pub fn new_with_dir(base_dir: &Path, port_override: Option<u16>) -> Self {
        let ucm_dir = base_dir.to_path_buf();
        let store_dir = ucm_dir.join("store");
        let db_path = store_dir.join("ucm_graph.sqlite");
        let pid_file = ucm_dir.join("ucm.pid");
        let token_file = ucm_dir.join("token");

        Self {
            ucm_dir,
            store_dir,
            db_path,
            pid_file,
            token_file,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: port_override.unwrap_or(43110),
            log_level: "info".to_string(),
        }
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.ucm_dir)?;
        std::fs::create_dir_all(&self.store_dir)?;
        Ok(())
    }
}

pub fn get_home_dir() -> Option<PathBuf> {
    if let Ok(userprofile) = std::env::var("USERPROFILE") {
        if !userprofile.is_empty() {
            return Some(PathBuf::from(userprofile));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return Some(PathBuf::from(home));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.proxy_port, 43110);
        assert_eq!(config.proxy_host, "127.0.0.1");
        assert!(config.ucm_dir.to_string_lossy().contains(".ucm"));
    }

    #[test]
    fn test_custom_dir_config() {
        let temp = std::env::temp_dir().join("test_ucm_config");
        let config = Config::new_with_dir(&temp, Some(45000));
        assert_eq!(config.proxy_port, 45000);
        assert_eq!(config.ucm_dir, temp);
        assert_eq!(config.store_dir, temp.join("store"));
    }
}
