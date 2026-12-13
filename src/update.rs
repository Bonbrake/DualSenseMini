//! Opt-in self-update: check GitHub Releases, download the zip,
//! verify it against the release SHA256SUMS, swap the exe/dll in
//! place (keeping the previous build as a .old backup beside the
//! exe), and relaunch. Nothing runs unless the user clicks
//! Check for updates / Update now in the About card.
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use sha2::Digest;
use std::time::Duration;

pub const LATEST_API: &str =
    "https://api.github.com/repos/Bonbrake/DualSenseMini/releases/latest";

#[derive(Debug)]
pub enum UpdateEvent {
    UpToDate(String),
    Available {
        version: String,
        zip_url: String,
        sums_url: String,
    },
    Progress {
        done: u64,
        total: u64,
    },
    Downloaded(PathBuf),
    Failed(String),
}

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("DualSenseMini-Updater")
        .build()
        .map_err(|e| e.to_string())
}

pub fn parse_version(v: &str) -> (u64, u64, u64) {
    let clean = v.trim().trim_start_matches('v');
    let mut it = clean.split('.');
    let mut part = || it.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    (part(), part(), part())
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    parse_version(latest) > parse_version(current)
}

/// Find the hash for `zip_name` in a SHA256SUMS.txt body.
pub fn parse_sum(sums: &str, zip_name: &str) -> Option<String> {
    for line in sums.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(hash), Some(name)) = (parts.next(), parts.next()) {
            if name == zip_name {
                return Some(hash.to_lowercase());
            }
        }
    }
    None
}

/// Check the latest GitHub release and report via the channel.
/// Sends exactly one terminal event (UpToDate / Available / Failed).
pub fn fetch_latest(tx: Sender<UpdateEvent>) {
    let run = || -> Result<UpdateEvent, String> {
        let client = client()?;
        let json: serde_json::Value = client
            .get(LATEST_API)
            .send()
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?
            .json()
            .map_err(|e| e.to_string())?;
        let tag = json["tag_name"].as_str().unwrap_or("").to_string();
        if tag.is_empty() {
            return Err("latest release response had no tag".to_string());
        }
        if !is_newer(&tag, env!("CARGO_PKG_VERSION")) {
            return Ok(UpdateEvent::UpToDate(tag));
        }
        let assets = json["assets"].as_array().cloned().unwrap_or_default();
        let find = |suffix: &str| -> Option<String> {
            assets.iter().find_map(|a| {
                let name = a["name"].as_str().unwrap_or("");
                if name.ends_with(suffix) {
                    a["browser_download_url"].as_str().map(|s| s.to_string())
                } else {
                    None
                }
            })
        };
        let zip_url = find("-windows-x64.zip")
            .ok_or_else(|| "release has no windows zip asset".to_string())?;
        let sums_url = find("SHA256SUMS.txt")
            .ok_or_else(|| "release has no SHA256SUMS.txt asset".to_string())?;
        if !zip_url.starts_with("https://") || !sums_url.starts_with("https://") {
            return Err("release asset URL is not https".to_string());
        }
        Ok(UpdateEvent::Available {
            version: tag.trim_start_matches('v').to_string(),
            zip_url,
            sums_url,
        })
    };
    let _ = tx.send(match run() {
        Ok(ev) => ev,
        Err(e) => UpdateEvent::Failed(e),
    });
}

/// Download the release zip to a temp file, verify its SHA256 against
/// the release sums asset, then report Downloaded(path).
pub fn download_and_verify(tx: Sender<UpdateEvent>, zip_url: String, sums_url: String) {
    let run = || -> Result<PathBuf, String> {
        let client = client()?;
        let zip_name = zip_url.rsplit('/').next().unwrap_or("update.zip").to_string();
        let sums = client
            .get(&sums_url)
            .send()
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?
            .text()
            .map_err(|e| e.to_string())?;
        let expected = parse_sum(&sums, &zip_name)
            .ok_or_else(|| format!("no checksum entry for {zip_name}"))?;
        let mut resp = client
            .get(&zip_url)
            .send()
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?;
        let total = resp.content_length().unwrap_or(0);
        let path = std::env::temp_dir().join("dualsense-mini-update.zip");
        let mut file =
            std::fs::File::create(&path).map_err(|e| format!("temp file: {e}"))?;
        let mut hasher = sha2::Sha256::new();
        let mut done: u64 = 0;
        let mut last_sent: u64 = 0;
        let mut buf = vec![0u8; 65536];
        loop {
            let n = resp.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .map_err(|e| format!("temp file write: {e}"))?;
            sha2::Digest::update(&mut hasher, &buf[..n]);
            done += n as u64;
            if done - last_sent >= 262_144 || (total > 0 && done >= total) {
                let _ = tx.send(UpdateEvent::Progress { done, total });
                last_sent = done;
            }
        }
        let actual = format!("{:x}", hasher.finalize());
        if actual != expected {
            let _ = std::fs::remove_file(&path);
            return Err(format!(
                "checksum mismatch (expected {expected}, got {actual}) - download rejected"
            ));
        }
        Ok(path)
    };
    let _ = tx.send(match run() {
        Ok(p) => UpdateEvent::Downloaded(p),
        Err(e) => UpdateEvent::Failed(e),
    });
}

fn entry_file_name(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// Swap in the exe (and DLL, if present) from a verified release zip.
/// The running exe is renamed to dualsense-mini.old.exe first (Windows
/// allows renaming a running exe), the new build written in its
/// place, then relaunched with the same arguments. Rolls back if the
/// new exe cannot be written or launched. Callers should exit(0)
/// shortly after Ok so the new instance can take the mutex (it also
/// retries acquisition when DUALSENSEMINI_UPDATED is set).
pub fn install_from_zip(zip_path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(zip_path).map_err(|e| format!("read zip: {e}"))?;
    let mut out: std::collections::HashMap<String, Vec<u8>> = std::collections::HashMap::new();
    {
        let mut archive =
            zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            let fname = entry_file_name(entry.name()).to_string();
            if fname == "dualsense-mini.exe" || fname == "ViGEmClient.dll" {
                if entry.size() > 64 * 1024 * 1024 {
                    return Err(format!("zip entry too large: {fname}"));
                }
                let mut data = Vec::new();
                entry.read_to_end(&mut data).map_err(|e| e.to_string())?;
                out.insert(fname, data);
            }
        }
    }
    let new_exe = out
        .remove("dualsense-mini.exe")
        .ok_or_else(|| "zip has no dualsense-mini.exe".to_string())?;
    let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "exe has no folder".to_string())?
        .to_path_buf();
    let old_exe = exe_dir.join("dualsense-mini.old.exe");
    let _ = std::fs::remove_file(&old_exe);
    std::fs::rename(&exe_path, &old_exe)
        .map_err(|e| format!("backup current exe: {e}"))?;
    let rollback = |old: &Path, cur: &Path| {
        let _ = std::fs::remove_file(cur);
        let _ = std::fs::rename(old, cur);
    };
    std::fs::write(&exe_path, &new_exe).map_err(|e| {
        rollback(&old_exe, &exe_path);
        format!("write new exe: {e} (previous version restored)")
    })?;
    // DLL swap mirrors the exe swap: rename-aside, write new, and on
    // any later failure remove the (possibly partial) new file BEFORE
    // renaming the backup back (Windows rename fails onto existing
    // destinations).
    let mut dll_backup: Option<(PathBuf, PathBuf)> = None;
    if let Some(dll) = out.get("ViGEmClient.dll") {
        let dll_path = exe_dir.join("ViGEmClient.dll");
        let old_dll = exe_dir.join("ViGEmClient.old.dll");
        let _ = std::fs::remove_file(&old_dll);
        let had_dll = dll_path.exists();
        if had_dll {
            let _ = std::fs::rename(&dll_path, &old_dll);
            dll_backup = Some((dll_path.clone(), old_dll));
        }
        if let Err(e) = std::fs::write(&dll_path, dll) {
            match &dll_backup {
                Some((cur, bak)) => {
                    let _ = std::fs::remove_file(cur);
                    let _ = std::fs::rename(bak, cur);
                }
                None => {
                    let _ = std::fs::remove_file(&dll_path);
                }
            }
            rollback(&old_exe, &exe_path);
            return Err(format!("write new dll: {e} (previous version restored)"));
        }
    }
    std::process::Command::new(&exe_path)
        .args(std::env::args().skip(1))
        .env("DUALSENSEMINI_UPDATED", "1")
        .spawn()
        .map_err(|e| {
            rollback(&old_exe, &exe_path);
            if let Some((cur, bak)) = &dll_backup {
                let _ = std::fs::remove_file(cur);
               &Path| {
        let _ = std::fs::remove_file(cur);
        let _ = std::fs::rename(old, cur);
    };
    std::fs::write(&exe_path, &new_exe).map_err(|e| {
        rollback(&old_exe, &exe_path);
        format!("write new exe: {e} (previous version restored)")
    })?;
    // DLL swap mirrors the exe swap: rename-aside, write new, and on
    // any later failure remove the (possibly partial) new file BEFORE
    // renaming the backup back (Windows rename fails onto existing
    // destinations).
    let mut dll_backup: Option<(PathBuf, PathBuf)> = None;
    if let Some(dll) = out.get("ViGEmClient.dll") {
        let dll_path = exe_dir.join("ViGEmClient.dll");
        let old_dll = exe_dir.join("ViGEmClient.old.dll");
        let _ = std::fs::remove_file(&old_dll);
        let had_dll = dll_path.exists();
        if had_dll {
            let _ = std::fs::rename(&dll_path, &old_dll);
            dll_backup = Some((dll_path.clone(), old_dll));
        }
        if let Err(e) = std::fs::write(&dll_path, dll) {
            match &dll_backup {
                Some((cur, bak)) => {
                    let _ = std::fs::remove_file(cur);
                    let _ = std::fs::rename(bak, cur);
                }
                None => {
                    let _ = std::fs::remove_file(&dll_path);
                }
            }
            rollback(&old_exe, &exe_path);
            return Err(format!("write new dll: {e} (previous version restored)"));
        }
    }
    std::process::Command::new(&exe_path)
        .args(std::env::args().skip(1))
        .env("DUALSENSEMINI_UPDATED", "1")
        .spawn()
        .map_err(|e| {
            rollback(&old_exe, &exe_path);
            if let Some((cur, bak)) = &dll_backup {
                let _ = std::fs::remove_file(cur);
                let _ = std::fs::rename(bak, cur);
            }
            format!("launch new exe: {e} (previous version restored)")
        })?;
    Ok(())
}

/// Remove previous-version backups left beside the exe by an update.
/// Called once at startup, after the window exists, when the running
/// exe is known to be the new build.
pub fn cleanup_old_backups() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let _ = std::fs::remove_file(dir.join("dualsense-mini.old.exe"));
            let _ = std::fs::remove_file(dir.join("ViGEmClient.old.dll"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_newer, parse_sum, parse_version};

    #[test]
    fn version_compare() {
        assert!(is_newer("v2.10.0", "2.9.9"));
        assert!(is_newer("2.8.0", "2.7.9"));
        assert!(!is_newer("v2.7.0", "2.7.0"));
        assert!(!is_newer("2.6.9", "2.7.0"));
        assert_eq!(parse_version("v2.10.3"), (2, 10, 3));
    }

    #[test]
    fn sum_parse() {
        let sums = "abc123  DualSenseMini-v2.8.0-windows-x64.zip\ndef456  other.zip\n";
        assert_eq!(
            parse_sum(sums, "DualSenseMini-v2.8.0-windows-x64.zip"),
            Some("abc123".to_string())
        );
        assert_eq!(parse_sum(sums, "missing.zip"), None);
    }
}
