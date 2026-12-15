use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

fn default_rgb() -> [u8; 3] {
    [40, 120, 255]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DevCfg {
    pub led_pct: u32,
    pub player_on: bool,
    #[serde(default = "default_rgb")]
    pub rgb: [u8; 3],
    pub xbox360: bool,
}

impl Default for DevCfg {
    fn default() -> Self {
        Self {
            led_pct: 70,
            player_on: true,
            rgb: default_rgb(),
            xbox360: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub poll_ms: u64,
    pub deadzone_pct: u32,
    pub vibration_cap_pct: u32,
    pub idle_min: u32,
    pub autostart: bool,
    pub devices: HashMap<String, DevCfg>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            poll_ms: 0,
            deadzone_pct: 8,
            vibration_cap_pct: 100,
            idle_min: 0,
            autostart: false,
            devices: HashMap::new(),
        }
    }
}

impl Config {
    fn path() -> PathBuf {
        let mut p = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dualsense-mini.exe"));
        p.pop();
        p.push("config.json");
        p
    }

    /// Best-effort copy of an unreadable config.json to config.json.bak,
    /// so the first later save() cannot silently destroy the original.
    fn preserve_unreadable() {
        let path = Self::path();
        let mut bak = path.clone().into_os_string();
        bak.push(".bak");
        let _ = std::fs::copy(&path, PathBuf::from(bak));
    }

    pub fn load() -> Self {
        let mut cfg: Config = match std::fs::read_to_string(Self::path()) {
            Ok(s) => match serde_json::from_str(&s) {
                Ok(c) => c,
                Err(e) => {
                    // windows_subsystem builds have no console; the log
                    // file is the only place this can surface.
                    Self::preserve_unreadable();
                    crate::try_log_file(&format!(
                        "config.json unreadable ({e}); using defaults for this run"
                    ));
                    Self::default()
                }
            },
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Self::preserve_unreadable();
                crate::try_log_file(&format!("config.json load failed ({e}); using defaults"));
                Self::default()
            }
            Err(_) => Self::default(),
        };
        cfg.deadzone_pct = cfg.deadzone_pct.min(30);
        cfg.vibration_cap_pct = cfg.vibration_cap_pct.min(100);
        cfg.idle_min = cfg.idle_min.min(30);
        for d in cfg.devices.values_mut() {
            d.led_pct = d.led_pct.min(100);
        }
        // poll_ms has no clamp: an unlisted value from a hand-edited file
        // would silently freeze virtual-pad forwarding while the UI
        // renders it as "No cap". Allowlist to the segmented options.
        if !matches!(cfg.poll_ms, 0 | 4 | 8 | 16 | 33 | 66) {
            crate::try_log_file(&format!(
                "config poll_ms {} is not a known option; reset to 0",
                cfg.poll_ms
            ));
            cfg.poll_ms = 0;
        }
        // Pure-default entries are identical to absent ones; pruning them
        // at load keeps the file from accumulating zombie pads. Entries
        // may reappear during the session via device_cfg(); they are
        // pruned again at the next load.
        cfg.devices.retain(|_, d| *d != DevCfg::default());
        cfg
    }

    pub fn save(&self) -> bool {
        let s = match serde_json::to_string_pretty(self) {
            Ok(s) => s,
            Err(e) => {
                crate::try_log_file(&format!("config save failed ({e})"));
                return false;
            }
        };
        let path = Self::path();
        let mut tmp = path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        match std::fs::write(&tmp, &s).and_then(|()| std::fs::rename(&tmp, &path)) {
            Ok(()) => true,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                crate::try_log_file(&format!("config save failed ({e})"));
                false
            }
        }
    }

    pub fn device_cfg(&mut self, id: &str) -> &mut DevCfg {
        self.devices.entry(id.to_string()).or_default()
    }
}
