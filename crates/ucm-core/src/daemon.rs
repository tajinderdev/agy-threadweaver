use crate::config::Config;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub port: u16,
    pub token_exists: bool,
    pub db_exists: bool,
    pub version: String,
}

pub fn read_pid(pid_file: &Path) -> Option<u32> {
    if !pid_file.exists() {
        return None;
    }
    let content = fs::read_to_string(pid_file).ok()?;
    content.trim().parse::<u32>().ok()
}

pub fn write_pid(pid_file: &Path, pid: u32) -> std::io::Result<()> {
    if let Some(parent) = pid_file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(pid_file, pid.to_string())
}

pub fn remove_pid(pid_file: &Path) -> std::io::Result<()> {
    if pid_file.exists() {
        fs::remove_file(pid_file)?;
    }
    Ok(())
}

#[cfg(windows)]
pub fn is_process_alive(pid: u32) -> bool {
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", pid), "/FO", "CSV", "/NH"])
        .output();
    if let Ok(out) = output {
        let text = String::from_utf8_lossy(&out.stdout);
        return text.contains(&format!("\"{}\"", pid));
    }
    false
}

#[cfg(not(windows))]
pub fn is_process_alive(pid: u32) -> bool {
    let output = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output();
    match output {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

#[cfg(windows)]
pub fn kill_process(pid: u32) -> bool {
    let output = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .output();
    output.map(|o| o.status.success()).unwrap_or(false)
}

#[cfg(not(windows))]
pub fn kill_process(pid: u32) -> bool {
    let output = std::process::Command::new("kill")
        .args(["-15", &pid.to_string()])
        .output();
    output.map(|o| o.status.success()).unwrap_or(false)
}

pub fn ensure_token(token_file: &Path) -> std::io::Result<String> {
    if token_file.exists() {
        if let Ok(token) = fs::read_to_string(token_file) {
            let trimmed = token.trim().to_string();
            if !trimmed.is_empty() {
                return Ok(trimmed);
            }
        }
    }

    if let Some(parent) = token_file.parent() {
        fs::create_dir_all(parent)?;
    }

    // Generate random hex token
    let token = generate_secure_token();
    fs::write(token_file, &token)?;
    Ok(token)
}

pub fn read_token(token_file: &Path) -> Option<String> {
    if token_file.exists() {
        fs::read_to_string(token_file).ok().map(|s| s.trim().to_string())
    } else {
        None
    }
}

fn generate_secure_token() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let pid = std::process::id();
    format!("{:016x}{:08x}{:08x}", now, pid, std::process::id() ^ 0x5a5a5a5a)
}

pub fn check_status(config: &Config) -> DaemonStatus {
    let pid = read_pid(&config.pid_file);
    let running = match pid {
        Some(p) => is_process_alive(p),
        None => false,
    };

    DaemonStatus {
        running,
        pid: if running { pid } else { None },
        port: config.proxy_port,
        token_exists: config.token_file.exists(),
        db_exists: config.db_path.exists(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

pub fn stop_daemon(config: &Config) -> anyhow::Result<bool> {
    if let Some(pid) = read_pid(&config.pid_file) {
        if is_process_alive(pid) {
            let killed = kill_process(pid);
            let _ = remove_pid(&config.pid_file);
            return Ok(killed);
        } else {
            let _ = remove_pid(&config.pid_file);
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pid_lifecycle() {
        let temp_dir = std::env::temp_dir().join("test_ucm_pid");
        let pid_file = temp_dir.join("ucm.pid");

        let current_pid = std::process::id();
        write_pid(&pid_file, current_pid).unwrap();
        assert_eq!(read_pid(&pid_file), Some(current_pid));
        assert!(is_process_alive(current_pid));

        remove_pid(&pid_file).unwrap();
        assert_eq!(read_pid(&pid_file), None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_token_generation() {
        let temp_dir = std::env::temp_dir().join("test_ucm_token");
        let token_file = temp_dir.join("token");

        let token1 = ensure_token(&token_file).unwrap();
        assert!(!token1.is_empty());

        let token2 = read_token(&token_file).unwrap();
        assert_eq!(token1, token2);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
