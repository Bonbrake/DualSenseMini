#![windows_subsystem = "windows"]
//! DualSenseMini (Rust) - minimal PS5 DualSense tool for up to four controllers.
//! Settings-only dark egui UI: live input values, battery, light bar,
//! forwarding-rate control, Xbox 360 mode (ViGEmBus), idle
//! auto-disconnect over Bluetooth, LED control, and tray.
mod config;
mod hid;
mod update;
mod xbox;

use config::Config;
use hid::{DevInfo, DualSenseHid, InputState};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::Color32;

const WINDOW_BG: Color32 = ON_BRIGHT_DARK;
const SIDEBAR_BG: Color32 = Color32::from_rgb(38, 38, 40);
const CARD_BG: Color32 = Color32::from_rgb(44, 44, 46);

const TRACK_BG: Color32 = Color32::from_rgb(28, 28, 30);
const SEG_SEL: Color32 = Color32::from_rgb(99, 99, 102);
const BUTTON_BG: Color32 = Color32::from_rgb(58, 58, 60);
const TEXT1: Color32 = Color32::from_rgb(245, 245, 247);
const TEXT2: Color32 = Color32::from_rgb(174, 174, 178);
const TEXT3: Color32 = Color32::from_rgb(156, 156, 161);
const SEPARATOR: Color32 = Color32::from_rgb(56, 56, 58);
const APP_BLUE: Color32 = Color32::from_rgb(10, 132, 255);
const APP_GREEN: Color32 = Color32::from_rgb(48, 209, 88);
const APP_RED: Color32 = Color32::from_rgb(255, 95, 85);
const APP_YELLOW: Color32 = Color32::from_rgb(255, 214, 10);
const NAV_SEL_BG: Color32 = Color32::from_rgb(61, 61, 64);
const NAV_HOVER_BG: Color32 = Color32::from_rgb(51, 51, 53);
const TOGGLE_OFF_BG: Color32 = Color32::from_rgb(57, 57, 61);
const ON_BRIGHT_DARK: Color32 = Color32::from_rgb(30, 30, 30);
const VIGEMBUS_SYS: &str = r"C:\Windows\System32\drivers\ViGEmBus.sys";

const POLL_OPTIONS: [(&str, u64); 6] = [
    ("No cap", 0),
    ("250 Hz (4 ms)", 4),
    ("125 Hz (8 ms)", 8),
    ("60 Hz (16 ms)", 16),
    ("30 Hz (33 ms)", 33),
    ("15 Hz (66 ms)", 66),
];
const IDLE_OPTIONS: [(&str, u32); 7] = [
    ("Off", 0),
    ("1 min", 1),
    ("2 min", 2),
    ("5 min", 5),
    ("10 min", 10),
    ("15 min", 15),
    ("30 min", 30),
];

#[derive(Debug, Clone, Copy)]
struct DevSettings {
    led_pct: u32,
    player_on: bool,
    rgb: [u8; 3],
    motors: (u8, u8),
    test_gen: u32,
    last_write_ok: bool,
}

enum Cmd {
    ToggleX360(String, bool),
    PowerOff(String),
    SetLed(String, u32, bool, [u8; 3]),
    TestVibration(String),
    Shutdown,
}

struct DeviceEntry {
    id: String,
    bt: bool,
    label: String,
    core: Arc<DualSenseHid>,
    sink_holder: Arc<Mutex<Option<xbox::XboxSink>>>,
    settings: Arc<Mutex<DevSettings>>,
}

fn make_log_fn(tx: &mpsc::Sender<String>) -> Arc<dyn Fn(String) + Send + Sync> {
    let tx = tx.clone();
    Arc::new(move |s| {
        let _ = tx.send(s);
    })
}

fn enable_xbox(
    entry: &DeviceEntry,
    cfg: &Arc<Mutex<Config>>,
    log_tx: &mpsc::Sender<String>,
) -> bool {
    if entry.sink_holder.lock().unwrap().is_some() {
        return true;
    }
    let settings = entry.settings.clone();
    let rumble: Box<dyn Fn(u8, u8) + Send> = Box::new(move |l, r| {
        settings.lock().unwrap().motors = (l, r);
    });
    match xbox::XboxSink::connect(rumble) {
        Ok(sink) => {
            let warning = sink.warning().map(|s| s.to_string());
            *entry.sink_holder.lock().unwrap() = Some(sink);
            {
                let mut c = cfg.lock().unwrap();
                c.device_cfg(&entry.id).xbox360 = true;
                if !c.save() {
                    let _ = log_tx.send(format!(
                        "settings save failed for {} - not persisted",
                        hid::short_id(&entry.id)
                    ));
                }
            }
            let _ = log_tx.send(format!("Xbox 360 mode ON for {}", hid::short_id(&entry.id)));
            if let Some(w) = warning {
                let _ = log_tx.send(format!("{}: {w}", hid::short_id(&entry.id)));
            }
            true
        }
        Err(e) => {
            let _ = log_tx.send(format!(
                "Xbox 360 mode failed for {}: {e}",
                hid::short_id(&entry.id)
            ));
            // Keep the saved preference: a transient failure (driver
            //mid-install, DLL copied in later) must not permanently
            // turn Xbox mode off. Runtime state already shows OFF
            // (no sink), and the next connect retries auto-enable.
            false
        }
    }
}

fn disable_xbox(entry: &DeviceEntry, cfg: &Arc<Mutex<Config>>, log_tx: &mpsc::Sender<String>, silent: bool, persist: bool) {
    let taken_sink = entry.sink_holder.lock().unwrap().take();
    let had = taken_sink.is_some();
    drop(taken_sink);
    entry.settings.lock().unwrap().motors = (0, 0);
    if persist {
        let mut c = cfg.lock().unwrap();
        c.device_cfg(&entry.id).xbox360 = false;
        if !c.save() {
            let _ = log_tx.send(format!(
                "settings save failed for {} - not persisted",
                hid::short_id(&entry.id)
            ));
        }
    }
    if had && !silent {
        let _ = log_tx.send(format!("Xbox 360 mode OFF for {}", hid::short_id(&entry.id)));
    }
}

fn get_entry(
    devices: &Arc<Mutex<HashMap<String, Arc<DeviceEntry>>>>,
    id: &str,
) -> Option<Arc<DeviceEntry>> {
    devices.lock().unwrap().get(id).cloned()
}

/// Normalized identity tokens for matching collections of the same pad
/// across transport enumerations (comparisons only; stored ids and
/// config keys are unchanged). MACs are hex-normalized (12 digits);
/// serials are trimmed/uppercased as-is.
fn identity_tokens(mac: Option<&str>, serial: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(m) = mac {
        let n: String = m
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .collect::<String>()
            .to_uppercase();
        if n.len() == 12 {
            out.push(n);
        }
    }
    if let Some(s) = serial {
        let n = s.trim().to_uppercase();
        if !n.is_empty() {
            out.push(n);
        }
    }
    out
}

fn entry_tokens_match(
    map: &HashMap<String, Arc<DeviceEntry>>,
    tokens: &[String],
) -> bool {
    !tokens.is_empty()
        && map.values().any(|e| {
            let et = identity_tokens(
                e.core.info.mac.as_deref(),
                e.core.info.serial.as_deref(),
            );
            tokens.iter().any(|t| et.contains(t))
        })
}

fn scan_devices(
    cfg: &Arc<Mutex<Config>>,
    devices: &Arc<Mutex<HashMap<String, Arc<DeviceEntry>>>>,
    log_tx: &mpsc::Sender<String>,
    suppressed: &std::cell::RefCell<HashMap<String, Instant>>,
    misses: &std::cell::RefCell<HashMap<String, u32>>,
    failures: &std::cell::RefCell<HashMap<String, Instant>>,
) {
    // Connected pads keep their cached DevInfo: skip the per-second
    // CreateFile+caps+serial reopen for paths already open. Only
    // previously-unseen Sony paths pay the full inspection.
    let known: HashMap<String, DevInfo> = {
        let map = devices.lock().unwrap();
        map.values()
            .map(|e| (e.core.info.path.clone(), e.core.info.clone()))
            .collect()
    };
    let mut found: Vec<DevInfo> = Vec::new();
    for p in hid::enumerate_hid_paths() {
        let up = p.to_uppercase();
        if !up.contains("054C") && !up.contains("BTHENUM") {
            continue;
        }
        if let Some(info) = known.get(&p) {
            found.push(info.clone());
            continue;
        }
        if let Some(t) = failures.borrow().get(&p) {
            if t.elapsed() < Duration::from_secs(10) {
                continue;
            }
        }
        match hid::inspect_dualsense_path(&p) {
            Some(info) => {
                failures.borrow_mut().remove(&p);
                found.push(info);
            }
            None => {
                failures.borrow_mut().insert(p.clone(), Instant::now());
            }
        }
    }
    found.sort_by_key(|d| d.usage);
    let found_paths: HashSet<String> = found.iter().map(|d| d.path.clone()).collect();
    suppressed.borrow_mut().retain(|_, exp| Instant::now() < *exp);
    failures
        .borrow_mut()
        .retain(|p, t| found_paths.contains(p) || t.elapsed() < Duration::from_secs(10));
    // removals
    // A live pad missing from one enumeration is usually a transient
    // hiccup, not a disconnect: require 3 consecutive misses (~3s)
    // before tearing it down. Dead readers are removed immediately.
    let stale: Vec<String> = {
        let map = devices.lock().unwrap();
        let mut misses = misses.borrow_mut();
        misses.retain(|id, _| map.contains_key(id));
        let mut out = Vec::new();
        for e in map.values() {
            if !e.core.alive() {
                misses.remove(&e.id);
                out.push(e.id.clone());
            } else if !found_paths.contains(&e.core.info.path) {
                let n = misses.entry(e.id.clone()).or_insert(0);
                *n += 1;
                if *n >= 3 {
                    out.push(e.id.clone());
                }
            } else {
                misses.remove(&e.id);
            }
        }
        out
    };
    for id in stale {
        let entry = devices.lock().unwrap().remove(&id);
        if let Some(e) = entry {
            disable_xbox(&e, cfg, log_tx, true, false);
            e.core.close();
            if found_paths.contains(&e.core.info.path) {
                failures.borrow_mut().insert(e.core.info.path.clone(), Instant::now());
            }
            misses.borrow_mut().remove(&id);
            let _ = log_tx.send(format!("DualSense disconnected: {}", hid::short_id(&id)));
        }
    }
    // additions
    for info in found {
        let already = {
            let map = devices.lock().unwrap();
            map.values().any(|e| e.core.info.path == info.path)
        };
        if already {
            continue;
        }
        // Up to failures
        .borrow_mut()
        .retain(|p, t| found_paths.contains(p) || t.elapsed() < Duration::from_secs(10));
    // removals
    // A live pad missing from one enumeration is usually a transient
    // hiccup, not a disconnect: require 3 consecutive misses (~3s)
    // before tearing it down. Dead readers are removed immediately.
    let stale: Vec<String> = {
        let map = devices.lock().unwrap();
        let mut misses = misses.borrow_mut();
        misses.retain(|id, _| map.contains_key(id));
        let mut out = Vec::new();
        for e in map.values() {
            if !e.core.alive() {
                misses.remove(&e.id);
                out.push(e.id.clone());
            } else if !found_paths.contains(&e.core.info.path) {
                let n = misses.entry(e.id.clone()).or_insert(0);
                *n += 1;
                if *n >= 3 {
                    out.push(e.id.clone());
                }
            } else {
                misses.remove(&e.id);
            }
        }
        out
    };
    for id in stale {
        let entry = devices.lock().unwrap().remove(&id);
        if let Some(e) = entry {
            disable_xbox(&e, cfg, log_tx, true, false);
            e.core.close();
            if found_paths.contains(&e.core.info.path) {
                failures.borrow_mut().insert(e.core.info.path.clone(), Instant::now());
            }
            misses.borrow_mut().remove(&id);
            let _ = log_tx.send(format!("DualSense disconnected: {}", hid::short_id(&id)));
        }
    }
    // additions
    for info in found {
        let already = {
            let map = devices.lock().unwrap();
            map.values().any(|e| e.core.info.path == info.path)
        };
        if already {
            continue;
        }
        // Up to four pads are supported; extras are picked up
        // automatically when a slot frees (removals run above).
        if devices.lock().unwrap().len() >= 4 {
            continue;
        }
        let id = DualSenseHid::dev_id_of(&info);
        let tokens = identity_tokens(info.mac.as_deref(), info.serial.as_deref());
        // Same pad can enumerate twice (game + mouse collections) with
        // different fallback ids; dedup by id and by mac/serial tokens
        // or the twin burns a slot and leaks its reader.
        {
            let map = devices.lock().unwrap();
            if map.contains_key(&id) || entry_tokens_match(&map, &tokens) {
                continue;
            }
        }
        if let Some(t) = failures.borrow().get(&info.path) {
            if t.elapsed() < Duration::from_secs(5) {
                continue;
            }
        }
        let suppressed_key = {
            let sup = suppressed.borrow();
            if sup.contains_key(&id) {
                Some(id.clone())
            } else {
                tokens.iter().find(|t| sup.contains_key(*t)).cloned()
            }
        };
        if let Some(key) = suppressed_key {
            if let Some(exp) = suppressed.borrow().get(&key).copied() {
                if Instant::now() < exp {
                    continue;
                }
            }
            suppressed.borrow_mut().remove(&key);
        }
        let (led_pct, player_on, want_xbox, rgb_init) = {
            let c = cfg.lock().unwrap();
            let d = c.devices.get(&id).cloned().unwrap_or_default();
            (d.led_pct, d.player_on, d.xbox360, d.rgb)
        };
        let sink_holder: Arc<Mutex<Option<xbox::XboxSink>>> = Arc::new(Mutex::new(None));
        let settings_arc = Arc::new(Mutex::new(DevSettings {
            led_pct,
            player_on,
            rgb: rgb_init,
            motors: (0, 0),
            test_gen: 0,
            last_write_ok: true,
        }));
        let settings_cb = settings_arc.clone();
        let last_out = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
        let core_slot: Arc<Mutex<Option<Arc<DualSenseHid>>>> = Arc::new(Mutex::new(None));
        let core_slot_cb = core_slot.clone();
        let cfg_cb = cfg.clone();
        let holder_cb = sink_holder.clone();
        let xbox_err_reported = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let xbox_err_reported_cb = xbox_err_reported.clone();
        let log_tx_cb = log_tx.clone();
        let last_fwd = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
        let cb: Arc<dyn Fn(&InputState) + Send + Sync> = Arc::new(move |st| {
            let (poll, dz) = {
                let c = cfg_cb.lock().unwrap();
                (c.poll_ms, c.deadzone_pct)
            };
            let forward = if poll > 0 {
                let mut lf = last_fwd.lock().unwrap();
                if lf.elapsed().as_millis() < poll as u128 {
                    false
                } else {
                    *lf = Instant::now();
                    true
                }
            } else {
                true
            };
            let guard = holder_cb.lock().unwrap();
            if forward {
                if let Some(sink) = guard.as_ref() {
                    let code = sink.send(st, dz);
                    if code == 0 || code == xbox::VIGEM_ERROR_NONE {
                        // Recovery re-arms the one-shot failure log.
                        xbox_err_reported_cb.store(false, Ordering::Relaxed);
                    } else if !xbox_err_reported_cb.swap(true, Ordering::Relaxed) {
                        let _ = log_tx_cb.send(format!(
                            "Xbox 360 update failed: 0x{code:08X} (virtual pad may be frozen)"
                        ));
                    }
                }
            }
            drop(guard);
            let do_out = {
                let mut lo = last_out.lock().unwrap();
                if lo.elapsed() >= Duration::from_millis(8) {
                    *lo = Instant::now();
                    true
                } else {
                    false
                }
            };
            if do_out {
                let (motors, led_pct2, rgb2) = {
                    let s = settings_cb.lock().unwrap();
                    (s.motors, s.led_pct, s.rgb)
                };
                let cap = cfg_cb.lock().unwrap().vibration_cap_pct as f32 / 100.0;
                if let Some(core) = core_slot_cb.lock().unwrap().clone() {
                    let out_ok = core.send_output(
                        (motors.0 as f32 * cap) as u8,
                        (motors.1 as f32 * cap) as u8,
                        led_pct2,
                        (rgb2[0], rgb2[1], rgb2[2]),
                    );
                    settings_cb.lock().unwrap().last_write_ok = out_ok;
                }
            }
        });
        let log_fn = make_log_fn(log_tx);
        match DualSenseHid::open(info.clone(), Some(cb), log_fn) {
            Ok(core) => {
                let label = format!(
                    "DualSense {} {}",
                    if info.bt { "Bluetooth" } else { "USB-C" },
                    hid::short_id(info.mac.as_deref().or(info.serial.as_deref()).unwrap_or(&id))
                );
                *core_slot.lock().unwrap() = Some(core.clone());
                let init_ok = core.send_output(0, 0, led_pct, (rgb_init[0], rgb_init[1], rgb_init[2]));
                let init_player_ok = core.send_player_leds(if player_on { hid::PLAYER_LEDS_ON } else { hid::PLAYER_LEDS_OFF });
                if !init_ok || !init_player_ok {
                    let _ = log_tx.send(format!(
                        "initial LED write failed for {}",
                        hid::short_id(&id)
                    ));
                }
                settings_arc.lock().unwrap().last_write_ok = init_ok && init_player_ok;
                failures.borrow_mut().remove(&info.path);
                let entry = Arc::new(DeviceEntry {
                    id: id.clone(),
                    bt: info.bt,
                    label,
                    core: core.clone(),
                    sink_holder,
                    settings: settings_arc.clone(),
                });
                // Atomic recheck at insert: if a twin beat us to this id
                // (or the cap filled), close the just-opened core instead
                // of orphaning its reader.
                let inserted = {
                    let mut map = devices.lock().unwrap();
                    if map.len() >= 4 || map.contains_key(&id) || entry_tokens_match(&map, &tokens) {
                        false
                    } else {
                        map.insert(id.clone(), entry.clone());
                        true
                    }
                };
                if !inserted {
                    core.close();
                    continue;
                }
                let _ = log_tx.send(format!(
                    "DualSense connected: {} ({}) in_len={}",
                    hid::short_id(&id),
                    if info.bt { "Bluetooth" } else { "USB-C" },
                    info.in_len
                ));
                if want_xbox {
                    enable_xbox(&entry, cfg, log_tx);
                }
            }
            Err(e) => {
                // Back off retries for a few seconds and only log the
                // first failure of a streak (scan runs every second).
                let first_failure = {
                    let mut f = failures.borrow_mut();
                    let first = !f.contains_key(&info.path);
                    f.insert(info.path.clone(), Instant::now());
                    first
                };
                if first_failure {
                    let _ = log_tx.send(format!("open failed {}: {e}", hid::short_id(&id)));
                }
            }
        }
    }
}

fn handle_cmd(
    cmd: Cmd,
    cfg: &Arc<Mutex<Config>>,
    devices: &Arc<Mutex<HashMap<String, Arc<DeviceEntry>>>>,
    log_tx: &mpsc::Sender<String>,
    suppressed: &std::cell::RefCell<HashMap<String,         // (or the cap filled), close the just-opened core instead
                // of orphaning its reader.
                let inserted = {
                    let mut map = devices.lock().unwrap();
                    if map.len() >= 4 || map.contains_key(&id) || entry_tokens_match(&map, &tokens) {
                        false
                    } else {
                        map.insert(id.clone(), entry.clone());
                        true
                    }
                };
                if !inserted {
                    core.close();
                    continue;
                }
                let _ = log_tx.send(format!(
                    "DualSense connected: {} ({}) in_len={}",
                    hid::short_id(&id),
                    if info.bt { "Bluetooth" } else { "USB-C" },
                    info.in_len
                ));
                if want_xbox {
                    enable_xbox(&entry, cfg, log_tx);
                }
            }
            Err(e) => {
                // Back off retries for a few seconds and only log the
                // first failure of a streak (scan runs every second).
                let first_failure = {
                    let mut f = failures.borrow_mut();
                    let first = !f.contains_key(&info.path);
                    f.insert(info.path.clone(), Instant::now());
                    first
                };
                if first_failure {
                    let _ = log_tx.send(format!("open failed {}: {e}", hid::short_id(&id)));
                }
            }
        }
    }
}

fn handle_cmd(
    cmd: Cmd,
    cfg: &Arc<Mutex<Config>>,
    devices: &Arc<Mutex<HashMap<String, Arc<DeviceEntry>>>>,
    log_tx: &mpsc::Sender<String>,
    suppressed: &std::cell::RefCell<HashMap<String, Instant>>,
) {
    match cmd {
        Cmd::ToggleX360(id, on) => {
            if let Some(e) = get_entry(devices, &id) {
                if on {
                    enable_xbox(&e, cfg, log_tx);
                } else {
                    disable_xbox(&e, cfg, log_tx, false, true);
                }
            }
        }
        Cmd::PowerOff(id) => {
            if let Some(e) = get_entry(devices, &id) {
                if !e.bt {
                    let _ = log_tx.send(format!(
                        "power off {}: wired pad cannot power off over HID (unplug USB-C to turn off)",
                        hid::short_id(&id)
                    ));
                } else {
                    // Runtime only: keep the saved xbox360 preference so a
                    // woken pad re-emulates automatically.
                    let taken_sink = e.sink_holder.lock().unwrap().take();
                    drop(taken_sink);
                    e.settings.lock().unwrap().motors = (0, 0);
                    let ok = e.core.power_off();
                    let _ = log_tx.send(format!(
                        "power off {}: Bluetooth disconnect -> {} (pad ignored for 30s after power-off)",
                        hid::short_id(&id),
                        if ok { "sent" } else { "failed (pad may stay on; press PS to reconnect)" }
                    ));
                    e.core.close();
                    devices.lock().unwrap().remove(&id);
                    if ok {
                        // Only suppress re-open when the link actually
                        // dropped; a failed power-off leaves the pad on
                        // and it should reappear on the next scan.
                        let exp = Instant::now() + Duration::from_secs(30);
                        let mut sup = suppressed.borrow_mut();
                        sup.insert(id.clone(), exp);
                        for t in identity_tokens(e.core.info.mac.as_deref(), e.core.info.serial.as_deref()) {
                            sup.insert(t, exp);
                        }
                    }
                }
            }
        }
        Cmd::TestVibration(id) => {
            if let Some(e) = get_entry(devices, &id) {
                let gen = {
                    let mut s = e.settings.lock().unwrap();
                    s.test_gen += 1;
                    s.motors = (255, 255);
                    s.test_gen
                };
                let settings = e.settings.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(1000));
                    let mut s = settings.lock().unwrap();
                    if s.test_gen == gen {
                        s.motors = (0, 0);
                    }
                });
            }
        }
        Cmd::SetLed(id, pct, player_on, rgb) => {
            let pct = pct.min(100);
            if let Some(e) = get_entry(devices, &id) {
                {
                    let mut s = e.settings.lock().unwrap();
                    s.led_pct = pct;
                    s.player_on = player_on;
                    s.rgb = rgb;
                }
                {
                    let mut c = cfg.lock().unwrap();
                    let d = c.device_cfg(&id);
                    d.led_pct = pct;
                    d.player_on = player_on;
                    d.rgb = rgb;
                    if !c.save() {
                        let _ = log_tx.send(format!(
                            "settings save failed for {} - not persisted",
                            hid::short_id(&id)
                        ));
                    }
                }
                let motors_now = e.settings.lock().unwrap().motors;
                let cap_now = cfg.lock().unwrap().vibration_cap_pct;
                let ok = e.core.send_output(
                    (motors_now.0 as f32 * cap_now as f32 / 100.0) as u8,
                    (motors_now.1 as f32 * cap_now as f32 / 100.0) as u8,
                    pct,
                    (rgb[0], rgb[1], rgb[2]),
                );
                let player_ok = e.core.send_player_leds(if player_on { hid::PLAYER_LEDS_ON } else { hid::PLAYER_LEDS_OFF });
                e.settings.lock().unwrap().last_write_ok = ok && player_ok;
                if !ok || !player_ok {
                    let _ = log_tx.send(format!("LED update for {}: write failed", hid::short_id(&id)));
                }
            }
        }
        // Intercepted in run_manager; never dispatched to handle_cmd.
        Cmd::Shutdown => {}
    }
}

/// Sets the done flag when the manager thread exits for any reason
/// (including a panic), so the UI thread can never wait on close forever.
struct ManagerDoneGuard(Arc<std::sync::atomic::AtomicBool>);
impl Drop for ManagerDoneGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn run_manager(
    cmd_rx: mpsc::Receiver<Cmd>,
    cfg: Arc<Mutex<Config>>,
    devices: Arc<Mutex<HashMap<String, Arc<DeviceEntry>>>>,
    log_tx: mpsc::Sender<String>,
    done: Arc<std::sync::atomic::AtomicBool>,
) {
    let _guard = ManagerDoneGuard(done.clone());
    let mut last_scan = Instant::now() - Duration::from_secs(2);
    let suppressed: std::cell::RefCell<HashMap<String, Instant>> = std::cell::RefCell::new(HashMap::new());
    let misses: std::cell::RefCell<HashMap<String, u32>> = std::cell::RefCell::new(HashMap::new());
    let failures: std::cell::RefCell<HashMap<String, Instant>> = std::cell::RefCell::new(HashMap::new());
    // Block on the channel until a command arrives or the next scan is
    // due: no fixed-interval polling loop burning wakeups at idle.
    let dispatch = |c: Cmd| {
        // A panicking command must not kill the manager (the guard
        // would end shutdown, but pads would die).
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle_cmd(c, &cfg, &devices, &log_tx, &suppressed)
        }));
        if res.is_err() {
            let _ = log_tx.send("command panicked (recovered)".to_string());
        }
    };
    loop {
        let mut shutdown = false;
        let timeout =
            (last_scan + Duration::from_secs(1)).saturating_duration_since(Instant::now());
        match cmd_rx.recv_timeout(timeout) {
            Ok(Cmd::Shutdown) => shutdown = true,
            Ok(c) => {
                dispatch(c);
                loop {
                    match cmd_rx.try_recv() {
                        Ok(Cmd::Shutdown) => {
                            shutdown = true;
                            break;
                        }
                        Ok(c2) => dispatch(c2),
                        Err(_) => break,
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => shutdown = true,
        }
        if shutdown {
            let entries: Vec<Arc<DeviceEntry>> = devices.lock().unwrap().drain().map(|(_, v)| v).collect();
            for e in entries {
                let taken_sink = e.sink_holder.lock().unwrap().take();
                drop(taken_sink);
                if e.bt {
                    let ok = e.core.power_off();
                    let _ = log_tx.send(format!(
                        "shutdown: power off {} -> {}",
                        hid::short_id(&e.id),
                        if ok { "sent" } else { "failed" }
                    ));
                }
                e.core.close();
            }
            done.store(true, Ordering::Relaxed);
            return;
        }
        if last_scan.elapsed() >= Duration::from_secs(1) {
            let log_tx_scan = log_tx.clone();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scan_devices(&cfg, &devices, &log_tx_scan, &suppressed, &misses, &failures);
            }));
            if res.is_err() {
                let _ = log_tx.send("scan panicked (recovered)".to_string());
            }
            last_scan = Instant::now();
        }
    }
}

fn set_autostart(on: bool) -> bool {
    let So = true,
            Ok(c) => {
                dispatch(c);
                loop {
                    match cmd_rx.try_recv() {
                        Ok(Cmd::Shutdown) => {
                            shutdown = true;
                            break;
                        }
                        Ok(c2) => dispatch(c2),
                        Err(_) => break,
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => shutdown = true,
        }
        if shutdown {
            let entries: Vec<Arc<DeviceEntry>> = devices.lock().unwrap().drain().map(|(_, v)| v).collect();
            for e in entries {
                let taken_sink = e.sink_holder.lock().unwrap().take();
                drop(taken_sink);
                if e.bt {
                    let ok = e.core.power_off();
                    let _ = log_tx.send(format!(
                        "shutdown: power off {} -> {}",
                        hid::short_id(&e.id),
                        if ok { "sent" } else { "failed" }
                    ));
                }
                e.core.close();
            }
            done.store(true, Ordering::Relaxed);
            return;
        }
        if last_scan.elapsed() >= Duration::from_secs(1) {
            let log_tx_scan = log_tx.clone();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scan_devices(&cfg, &devices, &log_tx_scan, &suppressed, &misses, &failures);
            }));
            if res.is_err() {
                let _ = log_tx.send("scan panicked (recovered)".to_string());
            }
            last_scan = Instant::now();
        }
    }
}

fn set_autostart(on: bool) -> bool {
    let Some(lib) = hid::load_library("advapi32.dll") else {
        return false;
    };
    type FnOpen =
        unsafe extern "system" fn(usize, *const u16, u32, u32, *mut usize) -> i32;
    type FnSet =
        unsafe extern "system" fn(usize, *const u16, u32, u32, *const u8, u32) -> i32;
    type FnDel = unsafe extern "system" fn(usize, *const u16) -> i32;
    type FnClose = unsafe extern "system" fn(usize) -> i32;
    let Some(open_addr) = hid::get_proc(lib, "RegOpenKeyExW") else { return false };
    let open: FnOpen = hid::transmute_fn(open_addr);
    let subkey = hid::wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    const HKCU: usize = 0x8000_0001;
    const KEY_SET_VALUE: u32 = 0x0002;
    let mut key: usize = 0;
    let open_rc = unsafe { open(HKCU, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut key) };
    if open_rc != 0 {
        let e = hid::last_error();
        crate::try_log_file(&format!("autostart registry open failed err={e}"));
        return false;
    }
    let mut ok = false;
    if on {
        if let Some(a) = hid::get_proc(lib, "RegSetValueExW") {
            let set: FnSet = hid::transmute_fn(a);
            if let Ok(exe) = std::env::current_exe() {
                if !exe.as_os_str().is_empty() {
                    let quoted = format!("\"{}\" --tray", exe.to_string_lossy());
                    let data = hid::wide(&quoted);
                    let name = hid::wide("DualSenseMini");
                    let rc = unsafe {
                        set(key, name.as_ptr(), 0, 1, data.as_ptr() as *const u8, (data.len() * 2) as u32)
                    };
                    ok = rc == 0;
                    if !ok {
                        let e = hid::last_error();
                        crate::try_log_file(&format!("autostart registry write failed err={e}"));
                    }
                }
            }
        } else {
            crate::try_log_file("autostart: RegSetValueExW unavailable");
        }
    } else if let Some(a) = hid::get_proc(lib, "RegDeleteValueW") {
        let del: FnDel = hid::transmute_fn(a);
        let name = hid::wide("DualSenseMini");
        let rc = unsafe { del(key, name.as_ptr()) };
        ok = rc == 0 || rc == 2; // ERROR_FILE_NOT_FOUND: already off
        if !ok {
            let e = hid::last_error();
            crate::try_log_file(&format!("autostart registry delete failed err={e}"));
        }
    }
    if let Some(a) = hid::get_proc(lib, "RegCloseKey") {
        let close: FnClose = hid::transmute_fn(a);
        unsafe {
            close(key);
        }
    }
    ok
}

// ---------- tray ----------
struct TrayState {
    _icon: tray_icon::TrayIcon,
    show_id: tray_icon::menu::MenuId,
    quit_id: tray_icon::menu::MenuId,
    _show_item: tray_icon::menu::MenuItem,
    _quit_item: tray_icon::menu::MenuItem,
}

fn setup_tray(log_tx: &mpsc::Sender<String>) -> Option<TrayState> {
    use tray_icon::menu::{Menu, MenuItem};
    use tray_icon::{Icon, TrayIconBuilder};
    let mut rgba = vec![0u8; 32 * 32 * 4];
    for y in 0..32u32 {
        for x in 0..32u32 {
            let i = ((y * 32 + x) * 4) as usize;
            // rounded-rectangle SDF: white controller body with two dark sticks
            let qx = (x as f32 - 16.0).abs() - 7.0;
            let qy = (y as f32 - 16.0).abs() - 1.0;
            let sdf = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - 7.0;
            let d1 = (x as f32 - 10.0).powi(2) + (y as f32 - 17.0).powi(2);
            let d2 = (x as f32 - 22.0).powi(2) + (y as f32 - 17.0).powi(2);
            if sdf < 0.0 {
                if d1 < 9.0 || d2 < 9.0 {
                    rgba[i] = 24;
                    rgba[i + 1] = 26;
                    rgba[i + 2] = 32;
                } else {
                    rgba[i] = 235;
                    rgba[i + 1] = 236;
                    rgba[i + 2] = 240;
                }
                rgba[i + 3] = 255;
            }
        }
    }
    let icon = match Icon::from_rgba(rgba, 32, 32) {
        Ok(i) => i,
        Err(e) => {
            let _ = log_tx.send(format!("tray icon unavailable ({e}); closing the window will quit"));
            return None;
        }
    };
    let menu = Menu::new();
    let show_item = MenuItem::new("Show DualSenseMini", true, None);
    let quit_item = MenuItem::new("Quit", true, None);
    if let Err(e) = menu.append(&show_item).and_then(|()| menu.append(&quit_item)) {
        let _ = log_tx.send(format!("tray menu unavailable ({e}); closing the window will quit"));
        return None;
    }
    let show_id = show_item.id().clone();
    let quit_id = quit_item.id().clone();
    let tray = match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("DualSenseMini")
        .with_icon(icon)
        .build()
    {
        Ok(t) => t,
        Err(e) => {
            let _ = log_tx.send(format!("tray unavailable ({e}); closing the window will quit"));
            return None;
        }
    };
    let _ = log_tx.send("tray icon active (click to show, right-click to quit)".to_string());
    Some(TrayState {
        _icon: tray,
        show_id,
        quit_id,
        _show_item: show_item,
        _quit_item: quit_item,
    })
}

// ---------- app ----------
enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available { version: String, zip_url: String, sums_url: String },
    Downloading { done: u64, total: u64 },
    Failed(String),
}

struct App {
    cfg: Arc<Mutex<Config>>,
    devices: Arc<Mutex<HashMap<String, Arc<DeviceEntry>>>>,
    cmd_tx: mpsc::Sender<Cmd>,
    log_rx: mpsc::Receiver<String>,
    logs: VecDeque<String>,
    tray: Option<TrayState>,
    sent_off: HashMap<String, Instant>,
    quitting: bool,
    nav: Option<String>,
    manager_done: Arc<std::sync::atomic::AtomicBool>,
    manager_handle: Option<std::thread::JoinHandle<()>>,
    last_tooltip: String,
    confirm_reset: bool,
    low_batt_warned: HashSet<String>,
    show_report: bool,
    report_title: String,
    report_body: String,
    report_focus_pending: bool,
    report_cache: Option<(String, String, String)>,
    update_state: UpdateState,
    update_rx: Option<mpsc::Receiver<update::UpdateEvent>>,
    confirm_poweroff: Option<(String, Instant)>,
    notice: Option<String>,
    watchdog_fired: bool,
    confirm_reset_at: Option<Instant>,
    window_hidden: bool,
    vigem_ok: bool,
    vigem_checked_at: Instant,
    prev_pad_count: usize,
    seen_pad: bool,
    cleaned_backups: bool,
    quitting_since: Option<Instant>,
    show_event: usize,
}

fn card(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::default()
        .fill(CARD_BG)
        .rounding(egui::Rounding::same(10.0))
        .stroke(egui::Stroke::new(1.0_f32, SEPARATOR))
        .inner_margin(egui::Margin::symmetric(16.0, 6.0))
        .show(ui, body)
        .response;
}

fn caption(ui: &mut egui::Ui, text: &str) {
    ui.add_space(16.0);
    ui.label(
        egui::RichText::new(text)
            .size(12.0)
            .strong()
            .color(TEXT3),
    );
    ui.add_space(6.0);
}

fn hairline(ui: &mut egui::Ui) {
    ui.add_space(5.0);
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 1.0), egui::Sense::hover());
    ui.painter()
        .hline(rect.x_range(), rect.min.y, egui::Stroke::new(1.0_f32, SEPARATOR));
    ui.add_space(5.0);
}

fn apple_toggle(ui: &mut egui::Ui, on: &mut bool) -> bool {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(51.0, 31.0), egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
    }
    let t = ui.ctx().animate_bool(resp.id, *on);
    let mix = |a: Color32, b: Color32| {
        Color32::from_rgb(
            (a.r() as f32 + (b.r() as f32 - a.r() as f32) * t) as u8,
            (a.g() as f32 + (b.g() as f32 - a.g() as f32) * t) as u8,
            (a.b() as f32 + (b.b() as f32 - a.b() as f32) * t) as u8,
        )
    };
    let track = mix(TOGGLE_OFF_BG, APP_GREEN);
    let p = ui.painter();
    p.rect_filled(rect, egui::Rounding::same(15.5), track);
    if resp.has_focus() {
        p.rect_stroke(
            rect,
            en: bool,
    vigem_ok: bool,
    vigem_checked_at: Instant,
    prev_pad_count: usize,
    seen_pad: bool,
    cleaned_backups: bool,
    quitting_since: Option<Instant>,
    show_event: usize,
}

fn card(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::default()
        .fill(CARD_BG)
        .rounding(egui::Rounding::same(10.0))
        .stroke(egui::Stroke::new(1.0_f32, SEPARATOR))
        .inner_margin(egui::Margin::symmetric(16.0, 6.0))
        .show(ui, body)
        .response;
}

fn caption(ui: &mut egui::Ui, text: &str) {
    ui.add_space(16.0);
    ui.label(
        egui::RichText::new(text)
            .size(12.0)
            .strong()
            .color(TEXT3),
    );
    ui.add_space(6.0);
}

fn hairline(ui: &mut egui::Ui) {
    ui.add_space(5.0);
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 1.0), egui::Sense::hover());
    ui.painter()
        .hline(rect.x_range(), rect.min.y, egui::Stroke::new(1.0_f32, SEPARATOR));
    ui.add_space(5.0);
}

fn apple_toggle(ui: &mut egui::Ui, on: &mut bool) -> bool {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(51.0, 31.0), egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
    }
    let t = ui.ctx().animate_bool(resp.id, *on);
    let mix = |a: Color32, b: Color32| {
        Color32::from_rgb(
            (a.r() as f32 + (b.r() as f32 - a.r() as f32) * t) as u8,
            (a.g() as f32 + (b.g() as f32 - a.g() as f32) * t) as u8,
            (a.b() as f32 + (b.b() as f32 - a.b() as f32) * t) as u8,
        )
    };
    let track = mix(TOGGLE_OFF_BG, APP_GREEN);
    let p = ui.painter();
    p.rect_filled(rect, egui::Rounding::same(15.5), track);
    if resp.has_focus() {
        p.rect_stroke(
            rect,
            egui::Rounding::same(15.5),
            egui::Stroke::new(2.0_f32, TEXT1),
        );
    }
    let cx = rect.left() + 2.0 + 13.5 + t * 20.0;
    let cy = rect.center().y;
    p.add(egui::epaint::CircleShape {
        center: egui::pos2(cx, cy + 1.5),
        radius: 13.5,
        fill: Color32::from_rgba_unmultiplied(0, 0, 0, 70),
        stroke: egui::Stroke::NONE,
    });
    p.add(egui::epaint::CircleShape {
        center: egui::pos2(cx, cy),
        radius: 13.5,
        fill: Color32::WHITE,
        stroke: egui::Stroke::new(0.5_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 25)),
    });
    resp.clicked()
}

fn toggle_row(ui: &mut egui::Ui, label: &str, on: &mut bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).size(14.0).color(TEXT1));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if apple_toggle(ui, on) {
                changed = true;
            }
        });
    });
    changed
}

fn segmented(ui: &mut egui::Ui, opts: &[&str], sel: &mut usize) -> bool {
    let mut changed = false;
    egui::Frame::default()
        .fill(TRACK_BG)
        .rounding(egui::Rounding::same(8.0))
        .stroke(egui::Stroke::new(1.0_f32, SEPARATOR))
        .inner_margin(egui::Margin::same(2.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let w = ui.available_width() / opts.len() as f32;
                for (i, label) in opts.iter().enumerate() {
                    let on = *sel == i;
                    let btn = egui::Button::new(
                        egui::RichText::new(*label)
                            .size(if w < 88.0 { 12.0 } else { 13.0 })
                            .color(if on { TEXT1 } else { TEXT2 }),
                    )
                    .fill(if on { SEG_SEL } else { Color32::TRANSPARENT })
                    .rounding(egui::Rounding::same(6.0))
                    .stroke(egui::Stroke::NONE)
                    .min_size(egui::vec2(w, 24.0));
                    if ui.add(btn).clicked() {
                        *sel = i;
                        changed = true;
                    }
                }
            });
        });
    changed
}

fn slider_row(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut i32,
    min: i32,
    max: i32,
    suffix: &str,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let (label_rect, _) =
            ui.allocate_exact_size(egui::vec2(120.0, 18.0), egui::Sense::hover());
        ui.painter().text(
            label_rect.left_center(),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::new(14.0, egui::FontFamily::Proportional),
            TEXT1,
        );
        let w = (ui.available_width() - 52.0).clamp(140.0, 560.0);
        ui.style_mut().spacing.slider_width = w;
        if ui.add(egui::Slider::new(value, min..=max).step_by(1.0).show_value(false)).changed() {
            changed = true;
        }
        let (vrect, _) =
            ui.allocate_exact_size(egui::vec2(44.0, 18.0), egui::Sense::hover());
        ui.painter().text(
            vrect.right_center(),
            egui::Align2::RIGHT_CENTER,
            format!("{value}{suffix}"),
            egui::FontId::new(13.0, egui::FontFamily::Monospace),
            TEXT2,
        );
    });
    changed
}

fn battery_capsule(ui: &mut egui::Ui, pct: Option<u8>, charging: bool) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(29.0, 13.0), egui::Sense::hover());
    let Some(p) = pct else {
        // Empty outline keeps the row layout stable when a pad reports
        // no battery (minimal Bluetooth mode).
        ui.painter().rect_stroke(
            egui::Rect::from_min_size(rect.min, egui::vec2(25.0, 13.0)),
            egui::Rounding::same(3.5),
            egui::Stroke::new(1.0_f32, TEXT3),
        );
        return;
    };
    let color = if charging {
        APP_GREEN
    } else if p < 20 {
        APP_RED
    } else if p < 50 {
        APP_YELLOW
    } else {
        TEXT1
    };
    let pnt = ui.painter();
    pnt.rect_stroke(
        egui::Rect::from_min_size(rect.min, egui::vec2(25.0, 13.0)),
        egui::Rounding::same(3.5),
        egui::Stroke::new(1.0_f32, TEXT2),
    );
    let nub = egui::Rect::from_min_size(
        egui::pos2(rect.min.x + 25.5, rect.min.y + 4.0),
        egui::vec2(2.0, 5.0),
    );
    pnt.rect_filled(nub, egui::Rounding::same(1.0), TEXT2);
    let inner_w = 21.0 * (p as f32 / 100.0);
    if inner_w > 0.5 {
        pnt.rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.min.x + 2.0, rect.min.y + 2.0),
                egui::vec2(inner_w, 9.0),
            ),
            egui::Rounding::same((inner_w / 2.0).min(2.0)),
            color,
        );
    }
}

fn live_row(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    ui.horizontal(|ui| {
        let (r, _) =
            ui.allocate_exact_size(egui::vec2(150.0, 18.0), egui::Sense::hover());
        ui.painter().text(
            r.left_center(),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::new(13.0, egui::FontFamily::Proportional),
            TEXT2,
        );
        ui.label(
            egui::RichText::new(value)
                .monospace()
                .size(13.0)
                .color(color),
        );
    });
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = WINDOW_BG;
        visuals.window_fill = CARD_BG;
        visuals.extreme_bg_color = WINDOW_BG;
        visuals.selection.bg_fill = APP_BLUE;
        visuals.selection.stroke = egui::Stroke::new(1.0_f32, TEXT1);
        visuals.hyperlink_color = APP_BLUE;
        visuals.handle_shape = egui::style::HandleShape::Circle;
        visuals.window_rounding = egui::Rounding::same(10.0);
        visuals.menu_rounding = egui::Rounding::same(8.0);
        for w in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.noninteractive,
            &mut visuals.widgets.open,
        ] {
            w.rounding = egui::Rounding::same(6.0);
            w.bg_stroke = egui::Stroke::new(1.0_f32, SEPARATOR);
            w.expansion = 0.0;
        }
        visuals.widgets.inactive.bg_fill = BUTTON_BG;
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(72, 72, 74);
        visuals.widgets.active.bg_fill = APP_BLUE;
        visuals.widgets.noninteractive.bg_fill = CARD_BG;
        cc.egui_ctx.set_visuals(visuals);
        let mut style = (*cc.egui_ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 5.0);
        style.spacing.window_margin = egui::Margin::same(0.0);
        style.spacing.menu_margin = egui::Margin::same(6.0);
        cc.egui_ctx.set_style(style);
        {
            let mut fonts = egui::FontDefinitions::default();
            if let Ok(b) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
                fonts.font_data.insert("segoe".into(), egui::FontData::from_owned(b));
                fonts
                    .families
                    .get_mut(&egui::FontFamily::Proportional)
                    .unwrap()
                    .insert(0, "segoe".into());
            }
            if let Ok(b) = std::fs::read(r"C:\Windows\Fonts\segoeuib.ttf") {
                fonts.font_data.insert("segoe-bold".into(), egui::FontData::from_owned(b));
                fonts
                    .families
                    .get_mut(&egui::FontFamily::Proportional)
                    .unwrap()
                    .insert(1, "segoe-bold".into());
            }
            cc.egui_ctx.set_fonts(fonts);
        }
        let cfg = Arc::new(Mutex::new(Config::load()));
        let devices: Arc<Mutex<HashMap<String, Arc<DeviceEntry>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
   e = egui::Stroke::new(1.0_f32, SEPARATOR);
            w.expansion = 0.0;
        }
        visuals.widgets.inactive.bg_fill = BUTTON_BG;
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(72, 72, 74);
        visuals.widgets.active.bg_fill = APP_BLUE;
        visuals.widgets.noninteractive.bg_fill = CARD_BG;
        cc.egui_ctx.set_visuals(visuals);
        let mut style = (*cc.egui_ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 5.0);
        style.spacing.window_margin = egui::Margin::same(0.0);
        style.spacing.menu_margin = egui::Margin::same(6.0);
        cc.egui_ctx.set_style(style);
        {
            let mut fonts = egui::FontDefinitions::default();
            if let Ok(b) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
                fonts.font_data.insert("segoe".into(), egui::FontData::from_owned(b));
                fonts
                    .families
                    .get_mut(&egui::FontFamily::Proportional)
                    .unwrap()
                    .insert(0, "segoe".into());
            }
            if let Ok(b) = std::fs::read(r"C:\Windows\Fonts\segoeuib.ttf") {
                fonts.font_data.insert("segoe-bold".into(), egui::FontData::from_owned(b));
                fonts
                    .families
                    .get_mut(&egui::FontFamily::Proportional)
                    .unwrap()
                    .insert(1, "segoe-bold".into());
            }
            cc.egui_ctx.set_fonts(fonts);
        }
        let cfg = Arc::new(Mutex::new(Config::load()));
        let devices: Arc<Mutex<HashMap<String, Arc<DeviceEntry>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (log_tx, log_rx) = mpsc::channel::<String>();
        let manager_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let manager_handle = {
            let cfg2 = cfg.clone();
            let devices2 = devices.clone();
            let log2 = log_tx.clone();
            let done2 = manager_done.clone();
            std::thread::Builder::new()
                .name("ds-manager".to_string())
                .spawn(move || run_manager(cmd_rx, cfg2, devices2, log2, done2))
                .ok()
        };
        let tray = setup_tray(&log_tx);
        let start_hidden = tray.is_some() && std::env::args().any(|a| a == "--tray");
        // --tray starts hidden; without a tray icon there would be no way
        // back to the window (and single-instance blocks a relaunch).
        if tray.is_none() && std::env::args().any(|a| a == "--tray") {
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
        let mut app = Self {
            cfg,
            devices,
            cmd_tx,
            log_rx,
            logs: VecDeque::new(),
            tray,
            sent_off: HashMap::new(),
            quitting: false,
            nav: None,
            manager_done,
            manager_handle,
            last_tooltip: String::new(),
            confirm_reset: false,
            low_batt_warned: HashSet::new(),
            show_report: false,
            report_title: String::new(),
            report_body: String::new(),
            report_focus_pending: false,
            report_cache: None,
            update_state: UpdateState::Idle,
            update_rx: None,
            confirm_poweroff: None,
            notice: None,
            watchdog_fired: false,
            confirm_reset_at: None,
            window_hidden: start_hidden,
            vigem_ok: std::path::Path::new(VIGEMBUS_SYS).exists(),
            vigem_checked_at: Instant::now(),
            prev_pad_count: 0,
            seen_pad: false,
            cleaned_backups: false,
            quitting_since: None,
            show_event: {
                let name = hid::wide("Local\\DualSenseMiniShow");
                let h = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, name.as_ptr()) };
                if h.is_null() { 0 } else { h as usize }
            },
        };
        // A hidden window may not run update() frames at all (eframe
        // suspends redraws), so a watcher thread owns the show event:
        // a second launch signals it and we raise the window from here.
        if app.show_event != 0 {
            let ev_addr = app.show_event;
            let ctx2 = cc.egui_ctx.clone();
            if let Err(e) = std::thread::Builder::new()
                .name("ds-show-watch".to_string())
                .spawn(move || {
                    let ev = ev_addr as *mut std::ffi::c_void;
                    loop {
                        // Reset before waiting so a signal landing
                        // between wait-return and reset is not lost.
                        unsafe {
                            ResetEvent(ev);
                        }
                        if unsafe { WaitForSingleObject(ev, 0xFFFF_FFFF) } != 0 {
                            break;
                        }
                        try_log_file("second launch - showing window");
                        // egui viewport commands are only flushed by a
                        // frame, and hidden windows may not get frames -
                        // show the window directly instead.
                        let title =
                            hid::wide(&format!("DualSenseMini v{}", env!("CARGO_PKG_VERSION")));
                        unsafe {
                            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
                            if !hwnd.is_null() {
                                ShowWindow(hwnd, 9); // SW_RESTORE
                                SetForegroundWindow(hwnd);
                            }
                        }
                        ctx2.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        ctx2.send_viewport_cmd(egui::ViewportCommand::Focus);
                        ctx2.request_repaint();
                    }
                })
            {
                try_log_file(&format!("show watcher spawn failed ({e})"));
            }
        }
        app.push_log("DualSenseMini started. Wake a pad with the PS button if none listed.".to_string());
        if app.show_event == 0 {
            app.push_log("second-launch show event unavailable".to_string());
        }
        if app.manager_handle.is_none() {
            app.manager_done.store(true, Ordering::Relaxed);
            app.push_log("device manager failed to start; pads unavailable".to_string());
        }
        app
    }

    fn push_log(&mut self, s: String) {
        let line = format!("{} {}", chrono_now_hms(), s);
        try_log_file(&line);
        self.logs.push_back(line);
        while self.logs.len() > 200 {
            self.logs.pop_front();
        }
        // Actionable failures also surface as a dismissible notice so
        // they are visible from any page, not only the Activity log.
        if s.contains("failed")
            || s.contains("disconnected")
            || s.contains("low battery")
            || s.contains("unavailable")
            || s.contains("panicked")
        {
            self.notice = Some(s.chars().take(140).collect());
        }
    }

    /// Prefilled GitHub issue title/body with diagnostics attached.
    /// Contains no settings file and only last-4 device-id chars
    /// (log lines are written that way already) - safe to paste publicly.
    fn report_payload(&self, entries: &[Arc<DeviceEntry>]) -> (String, String) {
        let title: String = self.report_title.trim().chars().take(120).collect();
        let title = if title.is_empty() {
            "Bug report".to_string()
        } else {
            title
        };
        let mut setup = format!(
            "- DualSenseMini v{}\n- {}\n- ViGEmBus driver file: {}\n- Controllers connected: {}",
            env!("CARGO_PKG_VERSION"),
            windows_version(),
            if self.vigem_ok { "present" } else { "missing" },
            entries.len()
        );
        for e in entries {
            let st = e.core.snapshot_state();
            let batt = match st.battery_pct {
                Some(p) => format!("{p}%"),
                None => "Unknown".to_string(),
            };
            setup.push_str(&format!(
                "\n  - {} ({}, battery {})",
                e.label,
                if e.bt { "Bluetooth" } else { "USB-C" },
                batt
            ));
        }
        // Scrub full ids defensively: log lines are last-4 by construction
        // today, but never trust future producers blindly. Backticks are
        // also stripped so a stray one cannot break the markdown fence.
        let secrets: Vec<String> = entries
            .iter()
            .flat_map(|e| {
                let mut v = vec![e.id.clone()];
                if let Some(m) = &e.core.info.mac {
                    v.push(m.clone());
                }
                if let Some(s) = &e.core.info.serial {
                    v.push(s.clone());
                }
                v.into_iter().filter(|s| s.len() >= 4)
            })
            .collect();
        let scrub = |line: &str| {
            let mut out = line.replace('`', "'");
            for sec in &secrets {
                out = out.replace(sec.as_str(), &hid::short_id(sec));
            }
            out
        };
        let mut recent: Vec<String> =
            self.logs.iter().rev().take(15).map(|s| scrub(s)).collect();
        recent.reverse();
        let trimmed = self.report_body.trim();
        let shown: String = trimmed.chars().take(1500).collect();
        let desc = if shown.is_empty() {
            "_(No description provided.)_".to_string()
        } else if trimmed.chars().count() > 1500 {
            format!("{shown}\n\n_(description truncated)_")
        } else {
            shown
        };
et st = e.core.snapshot_state();
            let batt = match st.battery_pct {
                Some(p) => format!("{p}%"),
                None => "Unknown".to_string(),
            };
            setup.push_str(&format!(
                "\n  - {} ({}, battery {})",
                e.label,
                if e.bt { "Bluetooth" } else { "USB-C" },
                batt
            ));
        }
        // Scrub full ids defensively: log lines are last-4 by construction
        // today, but never trust future producers blindly. Backticks are
        // also stripped so a stray one cannot break the markdown fence.
        let secrets: Vec<String> = entries
            .iter()
            .flat_map(|e| {
                let mut v = vec![e.id.clone()];
                if let Some(m) = &e.core.info.mac {
                    v.push(m.clone());
                }
                if let Some(s) = &e.core.info.serial {
                    v.push(s.clone());
                }
                v.into_iter().filter(|s| s.len() >= 4)
            })
            .collect();
        let scrub = |line: &str| {
            let mut out = line.replace('`', "'");
            for sec in &secrets {
                out = out.replace(sec.as_str(), &hid::short_id(sec));
            }
            out
        };
        let mut recent: Vec<String> =
            self.logs.iter().rev().take(15).map(|s| scrub(s)).collect();
        recent.reverse();
        let trimmed = self.report_body.trim();
        let shown: String = trimmed.chars().take(1500).collect();
        let desc = if shown.is_empty() {
            "_(No description provided.)_".to_string()
        } else if trimmed.chars().count() > 1500 {
            format!("{shown}\n\n_(description truncated)_")
        } else {
            shown
        };
        // GitHub prefill GETs truncate around ~8k encoded chars; drop the
        // oldest log lines until the encoded body fits with headroom.
        let mut body: String;
        loop {
            body = format!(
                "**What happened**\n\n{desc}\n\n**Setup (auto-filled by DualSenseMini)**\n\n{setup}\n\n**Recent log (device ids shortened to last 4 chars)**\n\n```text\n{}\n```\n",
                recent.join("\n")
            );
            if url_encode(&body).len() <= 7500 || recent.len() <= 3 {
                break;
            }
            recent.remove(0);
        }
        (title, body)
    }

    fn send_cmd(&mut self, cmd: Cmd) {
        if self.cmd_tx.send(cmd).is_err() {
            self.push_log("device manager unavailable - command not delivered".to_string());
        }
    }

    fn start_update_check(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        self.update_state = UpdateState::Checking;
        if let Err(e) = std::thread::Builder::new()
            .name("ds-update-check".to_string())
            .spawn(move || update::fetch_latest(tx))
        {
            self.update_state = UpdateState::Failed(format!("could not start update check ({e})"));
            self.update_rx = None;
        }
    }

    fn start_update_download(&mut self) {
        let UpdateState::Available {
            zip_url, sums_url, ..
        } = std::mem::replace(
            &mut self.update_state,
            UpdateState::Downloading { done: 0, total: 0 },
        ) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        if let Err(e) = std::thread::Builder::new()
            .name("ds-update-download".to_string())
            .spawn(move || update::download_and_verify(tx, zip_url, sums_url))
        {
            self.update_state = UpdateState::Failed(format!("could not start download ({e})"));
            self.update_rx = None;
        }
    }

    fn shutdown(&mut self) {
        if !self.quitting {
            self.quitting = true;
            self.quitting_since = Some(Instant::now());
            let _ = self.cmd_tx.send(Cmd::Shutdown);
        }
    }

    fn poll_tray(&mut self, ctx: &egui::Context) {
        use tray_icon::menu::MenuEvent;
        use tray_icon::TrayIconEvent;
        let mut show = false;
        let mut quit = false;
        if let Some(tray) = &self.tray {
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                if matches!(ev, TrayIconEvent::Click { .. } | TrayIconEvent::DoubleClick { .. }) {
                    show = true;
                }
            }
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                if ev.id == tray.quit_id {
                    quit = true;
                } else if ev.id == tray.show_id {
                    show = true;
                }
            }
        }
        if show {
            self.window_hidden = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if quit {
            self.shutdown();
        }
    }

    fn draw_pad_detail(&mut self, ui: &mut egui::Ui, entry: &Arc<DeviceEntry>) {
        let st = entry.core.snapshot_state();
        let settings = *entry.settings.lock().unwrap();
        let label = entry.label.clone();
        let id = entry.id.clone();
        let hz = entry.core.hz();
        let (xon, xbox_warning) = {
            let guard = entry.sink_holder.lock().unwrap();
            match guard.as_ref() {
                Some(sink) => (true, sink.warning().map(|s| s.to_string())),
                None => (false, None),
            }
        };
        let vigem_ok = if self.vigem_checked_at.elapsed() >= Duration::from_secs(1) {
            self.vigem_ok = std::path::Path::new(VIGEMBUS_SYS).exists();
            self.vigem_checked_at = Instant::now();
            self.vigem_ok
        } else {
            self.vigem_ok
        };
        let (dz, vib_cap) = {
            let c = self.cfg.lock().unwrap();
            (c.deadzone_pct as f32 / 100.0, c.vibration_cap_pct)
        };
        let norm = |v: u8| ((v as f32 - 127.5) / 127.5).clamp(-1.0, 1.0);
        let dz_apply = |x: f32, y: f32| -> (f32, f32) {
            let m = (x * x + y * y).sqrt();
            if m < dz || m == 0.0 {
                (0.0, 0.0)
            } else {
                let s = (m - dz) / (1.0 - dz) / m;
                (x * s, y * s)
            }
        };
        let (plax, play) = dz_apply(norm(st.lx), norm(st.ly));
        let (prax, pray) = dz_apply(norm(st.rx), norm(st.ry));
        let dpad = st
            .hat
            .map(|h| ["N", "NE", "E", "SE", "S", "SW", "W", "NW"][h as usize])
            .unwrap_or("None");
        let pressed: Vec<String> = hid::BUTTON_NAMES
            .iter()
            .filter(|&&(_, bit)| st.pressed(bit))
            .map(|&(name, _)| name.to_string())
            .collect();
        let bright = settings.led_pct as f32 / 100.0;
        let swatch = Color32::from_rgb(
            (settings.rgb[0] as f32 * bright) as u8,
            (settings.rgb[1] as f32 * bright) as u8,
            (settings.rgb[2] as f32 * bright) as u8,
        );
        let conn_txt = if entry.bt { "Bluetooth" } else { "USB-C" };
        let fmt_txt = match st.fmt {
            "bt-full" => "Bluetooth (full) report",
            "bt-min" => "Bluetooth (minimal) report",
            "usb" => "USB-C report",
            "" => "Waiting for first report…",
            _ => "Unknown report type",
        };
        let subtitle_txt = if st.fmt.is_empty() {
            fmt_txt.to_string()
        } else {
            format!("{fmt_txt} · measured {hz:.0} Hz")
        };

        ui.label(egui::RichText::new(label).size(27.0).strong().color(TEXT1));
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(subtitle_txt)
                .size(13.0)
                .color(TEXT2),
        );

        caption(ui, "STATUS");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(36.0);
                ui.label(egui::RichText::new("Battery").size(14.0).color(TEXT1));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(match st.battery_pct {
                            Some(p) => format!("{p}%{}", if st.charging { " · Charging" } else { "" }),
                            None => "Unknown".to_string(),
                        })
                        .size(14.0)
                        .color(TEXT2),
                    );
                    battery_capsule(ui, st.battery_pct, st.charging);
                });
            });
            if st.battery_pct.is_none() {
                ui.label(
                    egui::RichText::new("(minimal Bluetooth report — battery/motion/touchpad unavailable; try USB-C)")
                        .size(12.0)
                        .color(TEXT2),
                );
            }
            hairline(ui);
            ui.horizontal(|ui| {
                ui.set_min_height(36.0);
                ui.label(egui::RichText::new("Connection").size(14.0).color(TEXT1));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(conn_txt).size(14.0).color(TEXT2));
                });
            });
        });

        caption(ui, "LIGHTBAR");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(36.0);
                ui.label(egui::RichText::new("Color").size(14.0).color(TEXT1));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (r, _) =
                        ui.allocate_exact_size(egui::vec2(56.0, 20.0), egui::Sense::hover());
                    let pnt = ui.painter();
                    pnt.rect_filled(r, egui::Rounding::same(6.0), swatch);
                    pnt.rect_stroke(
                        r,
                      ui.label(
                        egui::RichText::new(match st.battery_pct {
                            Some(p) => format!("{p}%{}", if st.charging { " · Charging" } else { "" }),
                            None => "Unknown".to_string(),
                        })
                        .size(14.0)
                        .color(TEXT2),
                    );
                    battery_capsule(ui, st.battery_pct, st.charging);
                });
            });
            if st.battery_pct.is_none() {
                ui.label(
                    egui::RichText::new("(minimal Bluetooth report — battery/motion/touchpad unavailable; try USB-C)")
                        .size(12.0)
                        .color(TEXT2),
                );
            }
            hairline(ui);
            ui.horizontal(|ui| {
                ui.set_min_height(36.0);
                ui.label(egui::RichText::new("Connection").size(14.0).color(TEXT1));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(conn_txt).size(14.0).color(TEXT2));
                });
            });
        });

        caption(ui, "LIGHTBAR");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(36.0);
                ui.label(egui::RichText::new("Color").size(14.0).color(TEXT1));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (r, _) =
                        ui.allocate_exact_size(egui::vec2(56.0, 20.0), egui::Sense::hover());
                    let pnt = ui.painter();
                    pnt.rect_filled(r, egui::Rounding::same(6.0), swatch);
                    pnt.rect_stroke(
                        r,
                        egui::Rounding::same(6.0),
                        egui::Stroke::new(1.0_f32, SEPARATOR),
                    );
                });
            });
            ui.add_space(4.0);
            let mut r = settings.rgb[0] as i32;
            let mut g = settings.rgb[1] as i32;
            let mut b = settings.rgb[2] as i32;
            let mut rgb_changed = false;
            if slider_row(ui, "Red", &mut r, 0, 255, "") {
                rgb_changed = true;
            }
            if slider_row(ui, "Green", &mut g, 0, 255, "") {
                rgb_changed = true;
            }
            if slider_row(ui, "Blue", &mut b, 0, 255, "") {
                rgb_changed = true;
            }
            if rgb_changed {
                let rgb = [r as u8, g as u8, b as u8];
                self.send_cmd(Cmd::SetLed(
                    id.clone(),
                    settings.led_pct,
                    settings.player_on,
                    rgb,
                ));
            }
            hairline(ui);
            ui.horizontal_wrapped(|ui| {
                for (name, col) in [
                    ("Blue", [40u8, 120, 255]),
                    ("Red", [255, 40, 40]),
                    ("Green", [40, 255, 90]),
                    ("Purple", [170, 60, 255]),
                    ("White", [255, 255, 255]),
                    ("Cyan", [0, 220, 255]),
                ] {
                    let selected = settings.rgb == col;
                    let lum = (0.299f32 * col[0] as f32 + 0.587f32 * col[1] as f32 + 0.114f32 * col[2] as f32) / 255.0f32;
                    let txt = if lum > 0.6 {
                        ON_BRIGHT_DARK
                    } else {
                        Color32::WHITE
                    };
                    let btn = egui::Button::new(
                        egui::RichText::new(name).size(13.0).color(txt),
                    )
                    .fill(Color32::from_rgb(col[0], col[1], col[2]))
                    .rounding(egui::Rounding::same(6.0))
                    .stroke(if selected {
                        egui::Stroke::new(2.0_f32, TEXT1)
                    } else {
                        egui::Stroke::new(1.0_f32, SEPARATOR)
                    })
                    .min_size(egui::vec2(84.0, 30.0));
                    if ui.add(btn).clicked() {
                        self.send_cmd(Cmd::SetLed(
                            id.clone(),
                            settings.led_pct.max(1),
                            settings.player_on,
                            col,
                        ));
                    }
                }
            });
            hairline(ui);
            let mut pct = settings.led_pct as i32;
            if slider_row(ui, "Brightness", &mut pct, 0, 100, "%") {
                self.send_cmd(Cmd::SetLed(
                    id.clone(),
                    pct as u32,
                    settings.player_on,
                    settings.rgb,
                ));
            }
            hairline(ui);
            let mut pon = settings.player_on;
            if toggle_row(ui, "Player LED", &mut pon) {
                self.send_cmd(Cmd::SetLed(
                    id.clone(),
                    settings.led_pct,
                    pon,
                    settings.rgb,
                ));
            }
            ui.label(
                egui::RichText::new(
                    "Changes apply instantly and are saved for this pad. Brightness 0% turns the light bar off; Player LED is the row of dots below the touchpad.",
                )
                .size(12.0)
                .color(TEXT2),
            );
            if !settings.last_write_ok {
                ui.label(
                    egui::RichText::new("Output write failed - pad may not update")
                        .size(12.0)
                        .color(APP_RED),
                );
            }
        });

        caption(ui, "CONTROLLER");
        card(ui, |ui| {
            let mut xon_local = xon;
            if toggle_row(ui, "Xbox 360 mode", &mut xon_local) {
                self.send_cmd(Cmd::ToggleX360(id.clone(), xon_local));
            }
            if let Some(w) = &xbox_warning {
                ui.label(egui::RichText::new(w).size(12.0).color(TEXT2));
            } else if vigem_ok {
                ui.label(
                    egui::RichText::new("Creates a virtual Xbox 360 pad for games.")
                        .size(12.0)
                        .color(TEXT3),
                );
            } else {
                ui.label(
                    egui::RichText::new(
                        "Needs the free ViGEmBus driver (not installed). Your pad still works normally.",
                    )
                    .size(12.0)
                    .color(TEXT2),
                );
                ui.hyperlink_to(
                    egui::RichText::new("Download ViGEmBus").size(12.0).underline(),
                    "https://github.com/nefarius/ViGEmBus/releases",
                );
            }
            hairline(ui);
            ui.horizontal(|ui| {
                ui.set_min_height(36.0);
                ui.label(
                    egui::RichText::new("Test vibration")
                        .size(14.0)
                        .color(TEXT1),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn = egui::Button::new(
                        egui::RichText::new("Test")
                            .size(13.0)
                            .color(TEXT1),
                    )
                    .fill(BUTTON_BG)
                    .rounding(egui::Rounding::same(6.0))
                    .min_size(egui::vec2(72.0, 28.0));
                    if ui.add(btn).clicked() {
                        self.send_cmd(Cmd::TestVibration(id.clone()));
                    }
                });
            });
        });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!(
                "Runs for 1s at your vibration cap (currently {vib_cap}%). Change it on General."
            ))
            .size(12.0)
            .color(TEXT2),
        );

        ui.add_space(18.0);
        egui::Frame::default()
            .fill(CARD_BG)
            .rounding(egui::Rounding::same(10.0))
            .stroke(egui::Stroke::new(1.0_f32, SEPARATOR))
            .inner_margin(egui::Margin::same(0.0))
            .show(ui, |ui| {
                if entry.bt {
                    let w = ui.available_width();
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(w, 44.0), egui::Sense::click());
                    let armed = matches!(&self.confirm_poweroff, Some((pid, t)) if pid == &id && t.elapsed() < Duration::from_secs(5));
                    if resp.clicked() {
                        if armed {
                            self.confirm_poweroff = None;
                            self.send_cmd(Cmd::PowerOff(id.clone()));
                        } else {
                            self.confirm_poweroff = Some((id.clone(), Instant::now()));
                        }
                    }
                    let fill = if armed {
                        Color32::from_rgba_unmultiplied(APP_RED.r(), APP_RED.g(), APP_RED.b(), 38)
                    } else if resp.hovered() || resp.has_focus() {
                        Color32::from_rgba_unmultiplied(APP_RED.r(), APP_RED.g(), APP_RED.b(), 26)
                    } else {
                        Color32::TRANSPARENT
                    };
                    let pnt = ui.painter();
                    pnt.rect_filled(rect, egui::Rounding::same(10.0), fill);
                    if resp.has_focus() {
                        pnt.rect_stroke(
                            rect,
                            egui::Rounding::same(10.0),
                            egui::Stroke::new(2.0_f32, TEXT1),
                        );
                    }
                    pnt.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                              .stroke(egui::Stroke::new(1.0_f32, SEPARATOR))
            .inner_margin(egui::Margin::same(0.0))
            .show(ui, |ui| {
                if entry.bt {
                    let w = ui.available_width();
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(w, 44.0), egui::Sense::click());
                    let armed = matches!(&self.confirm_poweroff, Some((pid, t)) if pid == &id && t.elapsed() < Duration::from_secs(5));
                    if resp.clicked() {
                        if armed {
                            self.confirm_poweroff = None;
                            self.send_cmd(Cmd::PowerOff(id.clone()));
                        } else {
                            self.confirm_poweroff = Some((id.clone(), Instant::now()));
                        }
                    }
                    let fill = if armed {
                        Color32::from_rgba_unmultiplied(APP_RED.r(), APP_RED.g(), APP_RED.b(), 38)
                    } else if resp.hovered() || resp.has_focus() {
                        Color32::from_rgba_unmultiplied(APP_RED.r(), APP_RED.g(), APP_RED.b(), 26)
                    } else {
                        Color32::TRANSPARENT
                    };
                    let pnt = ui.painter();
                    pnt.rect_filled(rect, egui::Rounding::same(10.0), fill);
                    if resp.has_focus() {
                        pnt.rect_stroke(
                            rect,
                            egui::Rounding::same(10.0),
                            egui::Stroke::new(2.0_f32, TEXT1),
                        );
                    }
                    pnt.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        if armed { "Press again to power off" } else { "Power off pad" },
                        egui::FontId::new(13.0, egui::FontFamily::Proportional),
                        if armed { Color32::WHITE } else { APP_RED },
                    );
                } else {
                    let w = ui.available_width();
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(w, 44.0), egui::Sense::hover());
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Power off unavailable over USB",
                        egui::FontId::new(13.0, egui::FontFamily::Proportional),
                        TEXT3,
                    );
                }
            })
            .response;
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(if entry.bt {
                "Disconnects this pad over Bluetooth. Press PS to wake - the app may ignore it for up to 30s after power-off."
            } else {
                "Wired pads can't power off over USB — unplug to turn off."
            })
            .size(12.0)
            .color(TEXT2),
        );

        caption(ui, "LIVE INPUT");
        card(ui, |ui| {
            live_row(
                ui,
                "Sticks (pad-ready)",
                &format!("L ({plax:+.2}, {play:+.2})  R ({prax:+.2}, {pray:+.2})"),
                TEXT1,
            );
            live_row(
                ui,
                "Sticks (raw)",
                &format!("L ({}, {})  R ({}, {})", st.lx, st.ly, st.rx, st.ry),
                TEXT2,
            );
            live_row(
                ui,
                "Triggers",
                &format!("L2 {}  R2 {}  D-pad {}", st.l2, st.r2, dpad),
                TEXT1,
            );
            if pressed.is_empty() {
                live_row(ui, "Buttons", "None pressed", TEXT3);
            } else {
                live_row(ui, "Buttons", &pressed.join(", "), TEXT1);
            }
            live_row(
                ui,
                "Gyro",
                &format!(
                    "{:+.0} {:+.0} {:+.0} deg/s",
                    st.gyro[0] as f32 / 1024.0,
                    st.gyro[1] as f32 / 1024.0,
                    st.gyro[2] as f32 / 1024.0
                ),
                TEXT2,
            );
            live_row(
                ui,
                "Accel",
                &format!(
                    "{:+.2} {:+.2} {:+.2} g · Seq {}",
                    st.accel[0] as f32 / 8192.0,
                    st.accel[1] as f32 / 8192.0,
                    st.accel[2] as f32 / 8192.0,
                    st.seq
                ),
                TEXT2,
            );
            match st.touch {
                Some((x, y)) => live_row(ui, "Touchpad", &format!("{x}, {y}"), TEXT1),
                None => live_row(ui, "Touchpad", "No contact", TEXT3),
            }
        });
    }

    fn draw_general(&mut self, ui: &mut egui::Ui, entries: &[Arc<DeviceEntry>]) {
        let (snap_poll, snap_dz, snap_vib, snap_idle, snap_auto) = {
            let c = self.cfg.lock().unwrap();
            (
                c.poll_ms,
                c.deadzone_pct,
                c.vibration_cap_pct,
                c.idle_min,
                c.autostart,
            )
        };
        let vigem_ok = if self.vigem_checked_at.elapsed() >= Duration::from_secs(1) {
            self.vigem_ok = std::path::Path::new(VIGEMBUS_SYS).exists();
            self.vigem_checked_at = Instant::now();
            self.vigem_ok
        } else {
            self.vigem_ok
        };
        let mut pending_nav: Option<String> = None;
        let mut pending_reset = false;
        let mut pending_log: Option<String> = None;

        ui.label(egui::RichText::new("General").size(27.0).strong().color(TEXT1));
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(if entries.is_empty() {
                "No pads connected - listening for a connection".to_string()
            } else if self.nav.is_none() {
                format!(
                    "{} pad{} connected · click a pad to view it live",
                    entries.len(),
                    if entries.len() == 1 { "" } else { "s" }
                )
            } else {
                format!(
                    "{} pad{} connected · applies to all pads",
                    entries.len(),
                    if entries.len() == 1 { "" } else { "s" }
                )
            })
            .size(13.0)
            .color(TEXT2),
        );

        caption(ui, "CONTROLLERS");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(36.0);
                ui.label(egui::RichText::new("ViGEmBus").size(14.0).color(TEXT1));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(if vigem_ok { "Ready" } else { "Missing" })
                            .size(14.0)
                            .color(TEXT2),
                    );
                    let (r, _) =
                        ui.allocate_exact_size(egui::vec2(12.0, 18.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        r.center(),
                        4.0,
                        if vigem_ok { APP_GREEN } else { APP_RED },
                    );
                });
            });
            hairline(ui);
            if !vigem_ok {
                ui.label(
                    egui::RichText::new(
                        "Xbox 360 mode needs the free ViGEmBus driver. Live readout works without it.",
                    )
                    .size(12.0)
                    .color(TEXT2),
                );
                ui.hyperlink_to(
                    egui::RichText::new("Download ViGEmBus from GitHub").size(12.0).underline(),
                    "https://github.com/nefarius/ViGEmBus/releases",
                );
                ui.add_space(4.0);
            } else {
                ui.label(
                    egui::RichText::new(
                        "Ready only means the driver file is present - reinstall ViGEmBus if Xbox 360 mode still fails.",
                    )
                    .size(12.0)
                    .color(TEXT3),
                );
                ui.add_space(4.0);
            }
            if entries.is_empty() && self.manager_handle.is_none() {
                ui.horizontal(|ui| {
                    ui.set_min_height(36.0);
                    ui.label(
                        egui::RichText::new("Device service unavailable")
                            .size(14.0)
                            .color(APP_RED),
                    );
                });
                ui.label(
                    egui::RichText::new(
                        "The device manager failed to start, so pads cannot be detected. Please restart DualSenseMini.",
                    )
                    .size(12.0)
                    .color(TEXT2),
                );
            } else if entries.is_empty() {
                ui.horizontal(|ui| {
                    ui.set_min_height(36.0);
                    ui.label(
                        egui::RichText::new("No pad found yet - listening...")
                            .size(14.0)
                            .color(TEXT3),
                    );
                });
                ui.label(
                    egui::RichText::new(
                        "1) Pair in Windows Bluetooth settings (hold PS + Create on the pad), or plug in USB-C. \
                         2) Press PS to wake it. 3) Click it in the sidebar. Still nothing? Try USB-C once - it should appear within a second.",
                    )
                    .size(12.0)
                    .color(TEXT2),
                );
                ui.hyperlink_to(
                    egui::RichText::new("Open Bluetooth settings").size(12.0).underline(),
                    "ms-settings:bluetooth",
                );
            } else {
                for )
                    .color(TEXT3),
                );
                ui.add_space(4.0);
            }
            if entries.is_empty() && self.manager_handle.is_none() {
                ui.horizontal(|ui| {
                    ui.set_min_height(36.0);
                    ui.label(
                        egui::RichText::new("Device service unavailable")
                            .size(14.0)
                            .color(APP_RED),
                    );
                });
                ui.label(
                    egui::RichText::new(
                        "The device manager failed to start, so pads cannot be detected. Please restart DualSenseMini.",
                    )
                    .size(12.0)
                    .color(TEXT2),
                );
            } else if entries.is_empty() {
                ui.horizontal(|ui| {
                    ui.set_min_height(36.0);
                    ui.label(
                        egui::RichText::new("No pad found yet - listening...")
                            .size(14.0)
                            .color(TEXT3),
                    );
                });
                ui.label(
                    egui::RichText::new(
                        "1) Pair in Windows Bluetooth settings (hold PS + Create on the pad), or plug in USB-C. \
                         2) Press PS to wake it. 3) Click it in the sidebar. Still nothing? Try USB-C once - it should appear within a second.",
                    )
                    .size(12.0)
                    .color(TEXT2),
                );
                ui.hyperlink_to(
                    egui::RichText::new("Open Bluetooth settings").size(12.0).underline(),
                    "ms-settings:bluetooth",
                );
            } else {
                for e in entries {
                    let est = e.core.snapshot_state();
                    let w = ui.available_width();
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(w, 36.0), egui::Sense::click());
                    if resp.clicked() {
                        pending_nav = Some(e.id.clone());
                    }
                    if resp.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            egui::Rounding::same(6.0),
                            NAV_HOVER_BG,
                        );
                    }
                    if resp.has_focus() {
                        ui.painter().rect_stroke(
                            rect,
                            egui::Rounding::same(6.0),
                            egui::Stroke::new(2.0_f32, TEXT1),
                        );
                    }
                    let pnt = ui.painter();
                    pnt.text(
                        egui::pos2(rect.min.x, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        if e.bt { "DualSense Bluetooth" } else { "DualSense USB-C" },
                        egui::FontId::new(14.0, egui::FontFamily::Proportional),
                        TEXT1,
                    );
                    let trailing = match est.battery_pct {
                        Some(p) => {
                            format!("{p}%{}", if est.charging { " · Charging" } else { "" })
                        }
                        None => "Battery unknown".to_string(),
                    };
                    pnt.text(
                        egui::pos2(rect.max.x, rect.center().y),
                        egui::Align2::RIGHT_CENTER,
                        trailing,
                        egui::FontId::new(14.0, egui::FontFamily::Proportional),
                        TEXT2,
                    );
                }
            }
        });

        caption(ui, "INPUT · ALL PADS");
        card(ui, |ui| {
            ui.label(
                egui::RichText::new("Virtual pad rate cap")
                    .size(14.0)
                    .color(TEXT1),
            );
            ui.add_space(4.0);
            let mut poll_idx = POLL_OPTIONS.iter().position(|&(_, v)| v == snap_poll).unwrap_or(0);
            if segmented(
                ui,
                &["No cap", "250 Hz", "125 Hz", "60 Hz", "30 Hz", "15 Hz"],
                &mut poll_idx,
            ) {
                let v = POLL_OPTIONS[poll_idx].1;
                let saved = {
                    let mut c = self.cfg.lock().unwrap();
                    c.poll_ms = v;
                    c.save()
                };
                pending_log = Some(format!(
                    "virtual pad rate cap = {}{}",
                    POLL_OPTIONS[poll_idx].0,
                    if saved { "" } else { " (save failed - settings not persisted)" }
                ));
            }
            hairline(ui);
            let mut dzv = snap_dz as i32;
            if slider_row(ui, "Stick deadzone", &mut dzv, 0, 30, "%") {
                let saved = {
                    let mut c = self.cfg.lock().unwrap();
                    c.deadzone_pct = dzv as u32;
                    c.save()
                };
                if !saved && pending_log.is_none() {
                    pending_log = Some("settings save failed - not persisted".to_string());
                }
            }
            hairline(ui);
            let mut vv = snap_vib as i32;
            if slider_row(ui, "Vibration cap", &mut vv, 0, 100, "%") {
                let saved = {
                    let mut c = self.cfg.lock().unwrap();
                    c.vibration_cap_pct = vv as u32;
                    c.save()
                };
                if !saved && pending_log.is_none() {
                    pending_log = Some("settings save failed - not persisted".to_string());
                }
            }
        });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "The virtual pad rate cap limits forwarding to the virtual Xbox 360 pad. Deadzone applies to the virtual pad — watch pad-ready values live on a controller page.",
            )
            .size(12.0)
            .color(TEXT2),
        );

        caption(ui, "AUTOMATION · ALL PADS");
        card(ui, |ui| {
            ui.label(
                egui::RichText::new("Auto power-off after idle")
                    .size(14.0)
                    .color(TEXT1),
            );
            ui.add_space(4.0);
            let mut idle_idx = IDLE_OPTIONS.iter().position(|&(_, v)| v == snap_idle).unwrap_or(0);
            if segmented(
                ui,
                &["Off", "1 min", "2 min", "5 min", "10 min", "15 min", "30 min"],
                &mut idle_idx,
            ) {
                let v = IDLE_OPTIONS[idle_idx].1;
                let saved = {
                    let mut c = self.cfg.lock().unwrap();
                    c.idle_min = v;
                    c.save()
                };
                pending_log = Some(format!(
                    "auto power-off = {}{}",
                    IDLE_OPTIONS[idle_idx].0,
                    if saved { "" } else { " (save failed - settings not persisted)" }
                ));
            }
            ui.label(
                egui::RichText::new(
                    "With nothing pressed or moved for that long, Bluetooth pads power off to save battery (wired pads unaffected) and disconnect in games. Wake with the PS button.",
                )
                .size(12.0)
                .color(TEXT2),
            );
            hairline(ui);
            let mut on = snap_auto;
            if toggle_row(ui, "Start with Windows", &mut on) {
                let ok = set_autostart(on);
                let saved = {
                    let mut c = self.cfg.lock().unwrap();
                    c.autostart = if ok { on } else { !on };
                    c.save()
                };
                pending_log = Some(format!(
                    "autostart {}{}{}",
                    if on { "on" } else { "off" },
                    if ok { "" } else { " (registry failed)" },
                    if saved { "" } else { " (save failed - settings not persisted)" }
                ));
            }
            ui.label(
                egui::RichText::new(
                    "Starts hidden in the tray at login (no window - find it via ^, bottom-right). Keep the exe in this folder; moving it breaks autostart.",
                )
                .size(12.0)
                .color(TEXT3),
            );
            hairline(ui);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Reset global settings")
                        .size(14.0)
                        .color(TEXT1),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let reset_armed = self.confirm_reset
                        && self
                            .confirm_reset_at
                            .map(|t| t.elapsed() < Duration::from_secs(10))
                            .unwrap_or(false);
                    let label = if reset_armed {
                        "Press again to confirm"
                    } else {
                        "Reset to defaults"
                    };
                    let btn = egui::Button::new(
                        egui::RichText::new(label)
                            .size(13.0)
                            .color(if reset_armed { Color32::WHITE } else { TEXT1 }),
                    )
                    .fill(if reset_armed { APP_RED } else { BUTTON_BG })
                    .rounding(egui::Rounding::same(6.0));
                    if ui.add(btn).clicked() {
                        if reset_armed {
                            pending_reset = true;
                            self.confirm_reset = false;
                            self.confirm_reset_at = None;
                        } else {
               
                ));
            }
            ui.label(
                egui::RichText::new(
                    "Starts hidden in the tray at login (no window - find it via ^, bottom-right). Keep the exe in this folder; moving it breaks autostart.",
                )
                .size(12.0)
                .color(TEXT3),
            );
            hairline(ui);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Reset global settings")
                        .size(14.0)
                        .color(TEXT1),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let reset_armed = self.confirm_reset
                        && self
                            .confirm_reset_at
                            .map(|t| t.elapsed() < Duration::from_secs(10))
                            .unwrap_or(false);
                    let label = if reset_armed {
                        "Press again to confirm"
                    } else {
                        "Reset to defaults"
                    };
                    let btn = egui::Button::new(
                        egui::RichText::new(label)
                            .size(13.0)
                            .color(if reset_armed { Color32::WHITE } else { TEXT1 }),
                    )
                    .fill(if reset_armed { APP_RED } else { BUTTON_BG })
                    .rounding(egui::Rounding::same(6.0));
                    if ui.add(btn).clicked() {
                        if reset_armed {
                            pending_reset = true;
                            self.confirm_reset = false;
                            self.confirm_reset_at = None;
                        } else {
                            self.confirm_reset = true;
                            self.confirm_reset_at = Some(Instant::now());
                        }
                    }
                });
            });
            ui.label(
                egui::RichText::new(
                    "Restores the virtual pad rate cap (No cap), stick deadzone (8%), vibration cap (100%) and idle timer (Off). Per-pad settings and autostart are kept.",
                )
                .size(12.0)
                .color(TEXT3),
            );
        });

        caption(ui, "ACTIVITY");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Log lines also go to dualsense_mini.log beside the exe. Clear empties this panel only.")
                        .size(12.0)
                        .color(TEXT3),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn = egui::Button::new(
                        egui::RichText::new("Clear").size(13.0).color(TEXT1),
                    )
                    .fill(BUTTON_BG)
                    .rounding(egui::Rounding::same(6.0))
                    .min_size(egui::vec2(64.0, 28.0));
                    if ui.add(btn).clicked() {
                        self.logs.clear();
                    }
                });
            });
            ui.add_space(6.0);
            egui::Frame::default()
                .fill(WINDOW_BG)
                .rounding(egui::Rounding::same(6.0))
                .inner_margin(egui::Margin::same(10.0))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(128.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.logs.is_empty() {
                                ui.label(
                                    egui::RichText::new("No activity yet")
                                        .size(12.0)
                                        .color(TEXT3),
                                );
                            }
                            for line in self.logs.iter().skip(self.logs.len().saturating_sub(40)) {
                                ui.label(
                                    egui::RichText::new(line)
                                        .monospace()
                                        .size(12.0)
                                        .color(TEXT2),
                                );
                            }
                        });
                })
                .response;
        });

        caption(ui, "ABOUT");
        card(ui, |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "DualSenseMini v{} — a small tray app for Sony DualSense (PS5) controllers.",
                    env!("CARGO_PKG_VERSION")
                ))
                .size(13.0)
                .color(TEXT1),
            );
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Everything stays on this PC: settings in config.json and logs beside the exe. Log lines only ever show the last 4 characters of a device id. The app only touches the network when you click Check for updates.",
                )
                .size(12.0)
                .color(TEXT2),
            );
            ui.add_space(6.0);
            let report_btn = egui::Button::new(
                egui::RichText::new("Report an issue\u{2026}").size(13.0).color(TEXT1),
            )
            .fill(BUTTON_BG)
            .rounding(egui::Rounding::same(6.0));
            if ui.add(report_btn).clicked() {
                self.show_report = true;
                self.report_focus_pending = true;
                self.report_cache = None;
            }
            ui.label(
                egui::RichText::new(
                    "Opens a pre-filled GitHub issue with diagnostics attached - nothing leaves this PC until you click Open; it loads pre-filled in your browser.",
                )
                .size(12.0)
                .color(TEXT3),
            );
            ui.add_space(6.0);
            {
                let (checking, up_to_date, available, downloading, failed) =
                    match &self.update_state {
                        UpdateState::Idle => (false, false, None, None, None),
                        UpdateState::Checking => (true, false, None, None, None),
                        UpdateState::UpToDate => (false, true, None, None, None),
                        UpdateState::Available { version, .. } => {
                            (false, false, Some(version.clone()), None, None)
                        }
                        UpdateState::Downloading { done, total } => {
                            (false, false, None, Some((*done, *total)), None)
                        }
                        UpdateState::Failed(e) => (false, false, None, None, Some(e.clone())),
                    };
                ui.horizontal(|ui| {
                    if checking {
                        ui.add_enabled(false, egui::Button::new("Checking for updates..."));
                    } else if let Some(version) = available {
                        ui.label(
                            egui::RichText::new(format!("DualSenseMini v{version} is available."))
                                .size(12.0)
                                .color(TEXT1),
                        );
                        if ui.button("Update now").clicked() {
                            self.start_update_download();
                        }
                    } else if let Some((done, total)) = downloading {
                        let pct = if total > 0 { done * 100 / total } else { 0 };
                        ui.add_enabled(
                            false,
                            egui::Button::new(format!("Downloading update... {pct}%")),
                        );
                    } else if let Some(e) = failed {
                        ui.label(
                            egui::RichText::new(format!("Update failed: {e}"))
                                .size(12.0)
                                .color(APP_RED),
                        );
                        if ui.button("Try again").clicked() {
                            self.start_update_check();
                        }
                    } else if up_to_date {
                        ui.label(
                            egui::RichText::new("You're up to date.")
                                .size(12.0)
                                .color(TEXT2),
                        );
                        if ui.button("Check again").clicked() {
                            self.start_update_check();
                        }
                    } else if ui.button("Check for updates").clicked() {
                        self.start_update_check();
                    }
                });
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.hyperlink_to(
                    egui::RichText::new("Project page").size(12.0).underline(),
                    "https://github.com/Bonbrake/DualSenseMini",
                );
                ui.label(egui::RichText::new("·").size(12.0).color(TEXT3));
                ui.hyperlink_to(
                    egui::RichText::new("Releases").size(12.0).underline(),
                    "https://github.com/Bonbrake/DualSenseMini/releases/latest",
                );
                ui.label(egui::RichText::new("·").size(12.0).color(TEXT3));
                ui.hyperlink_to(
                    egui::RichText::new("Open issues").size(12.0).underline(),
                    "https://github.com/Bonbrake/DualSenseMini/issues",
                );
            });
        });

        if pending_reset {
            let saved = {
                let mut c = self.cfg.lock().unwrap();
                let autostart = c.autostart;
                let devices_saved = std::mem::take(&mut c.devices);
                *c = Confui.button("Try again").clicked() {
                            self.start_update_check();
                        }
                    } else if up_to_date {
                        ui.label(
                            egui::RichText::new("You're up to date.")
                                .size(12.0)
                                .color(TEXT2),
                        );
                        if ui.button("Check again").clicked() {
                            self.start_update_check();
                        }
                    } else if ui.button("Check for updates").clicked() {
                        self.start_update_check();
                    }
                });
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.hyperlink_to(
                    egui::RichText::new("Project page").size(12.0).underline(),
                    "https://github.com/Bonbrake/DualSenseMini",
                );
                ui.label(egui::RichText::new("·").size(12.0).color(TEXT3));
                ui.hyperlink_to(
                    egui::RichText::new("Releases").size(12.0).underline(),
                    "https://github.com/Bonbrake/DualSenseMini/releases/latest",
                );
                ui.label(egui::RichText::new("·").size(12.0).color(TEXT3));
                ui.hyperlink_to(
                    egui::RichText::new("Open issues").size(12.0).underline(),
                    "https://github.com/Bonbrake/DualSenseMini/issues",
                );
            });
        });

        if pending_reset {
            let saved = {
                let mut c = self.cfg.lock().unwrap();
                let autostart = c.autostart;
                let devices_saved = std::mem::take(&mut c.devices);
                *c = Config::default();
                c.autostart = autostart;
                c.devices = devices_saved;
                c.save()
            };
            self.push_log(format!(
                "global settings reset to defaults{}",
                if saved { "" } else { " (save failed - settings not persisted)" }
            ));
        }
        if let Some(id) = pending_nav {
            self.nav = Some(id);
        }
        if let Some(s) = pending_log {
            self.push_log(s);
        }
    }
}

#[repr(C)]
struct SystemTimeParts {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    millis: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(t: *mut SystemTimeParts);
}

fn chrono_now_hms() -> String {
    let mut t = SystemTimeParts {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        millis: 0,
    };
    unsafe {
        GetLocalTime(&mut t);
    }
    format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
}

fn try_log_file(line: &str) {
    use std::io::Write;
    // Primary: beside the exe. Fallback: temp dir - this is the only
    // channel for config/panic errors, so it must not fail just because
    // the exe folder is unwritable.
    let primary = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("dualsense_mini.log")));
    let fallback = std::env::temp_dir().join("dualsense_mini.log");
    for p in primary.into_iter().chain([fallback]) {
        // Bound growth: rotate once past ~1 MiB.
        if let Ok(m) = std::fs::metadata(&p) {
            if m.len() > 1_000_000 {
                let old = p.with_extension("log.old");
                let _ = std::fs::rename(&p, &old);
            }
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
            let _ = writeln!(f, "{line}");
            return;
        }
    }
}

/// Percent-encode a URL query value (GitHub prefilled-issue links).
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

fn windows_version() -> String {
    // Process-invariant: resolve once instead of LoadLibrary per call.
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(windows_version_uncached).clone()
}

fn windows_version_uncached() -> String {
    #[repr(C)]
    struct OsVersionInfoExW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
        service_pack_major: u16,
        service_pack_minor: u16,
        suite_mask: u32,
        product_type: u8,
        reserved: u8,
    }
    type FnRtlGetVersion = unsafe extern "system" fn(*mut OsVersionInfoExW) -> i32;
    let Some(lib) = hid::load_library("ntdll.dll") else {
        return "Windows".to_string();
    };
    let Some(addr) = hid::get_proc(lib, "RtlGetVersion") else {
        return "Windows".to_string();
    };
    let get_version: FnRtlGetVersion = hid::transmute_fn(addr);
    let mut v = OsVersionInfoExW {
        size: std::mem::size_of::<OsVersionInfoExW>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        csd: [0; 128],
        service_pack_major: 0,
        service_pack_minor: 0,
        suite_mask: 0,
        product_type: 0,
        reserved: 0,
    };
    if unsafe { get_version(&mut v) } != 0 {
        return "Windows".to_string();
    }
    match (v.major, v.build) {
        (10, b) if b >= 22000 => format!("Windows 11 (build {b})"),
        (10, b) => format!("Windows 10 (build {b})"),
        _ => format!("Windows {}.{} (build {})", v.major, v.minor, v.build),
    }
}

#[cfg(test)]
mod tests {
    use super::url_encode;

    #[test]
    fn encodes_query_values() {
        assert_eq!(url_encode("a b\nc/d?e"), "a%20b%0Ac%2Fd%3Fe");
        assert_eq!(url_encode("DualSenseMini v2.4.0"), "DualSenseMini%20v2.4.0");
        assert_eq!(url_encode("caf\u{e9}"), "caf%C3%A9");
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {

        let watchdog_expired = self.quitting
            && !self.manager_done.load(Ordering::Relaxed)
            && self
                .quitting_since
                .map(|t| t.elapsed() > Duration::from_secs(5))
                .unwrap_or(false);
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.quitting && !self.manager_done.load(Ordering::Relaxed) && !watchdog_expired {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else if self.quitting {
                // manager finished cleanup; let the close proceed
            } else if self.tray.is_some() {
                // Park in the tray; quit from the tray menu or the Quit
                // button so a title-bar close never powers pads off.
                self.push_log("close_requested: parking to tray".to_string());
                self.window_hidden = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else {
                self.push_log("close_requested: quitting".to_string());
                self.shutdown();
                // Hold the close until the manager finishes cleanup,
                // otherwise eframe exits this frame and abandons it.
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }
        // Drain updater events (check/download run on worker threads).
        if self.update_rx.is_some() {
            let rx = self.update_rx.take().unwrap();
            let mut events = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                let terminal = !matches!(ev, update::UpdateEvent::Progress { .. });
                events.push(ev);
                if terminal {
                    break;
                }
            }
            for ev in events {
                match ev {
                    update::UpdateEvent::UpToDate(_) => {
                        self.update_state = UpdateState::UpToDate;
                    }
                    update::UpdateEvent::Available {
                        version,
                        zip_url,
                        sums_url,
                    } => {
                        self.push_log(format!("update available: v{version}"));
                        self.update_state = UpdateState::Available {
                            version,
                            zip_url,
                            sums_url,
                        };
                    }
                    update::UpdateEvent::Progress { done, total } => {
                        self.update_state = UpdateState::Downloading { done, total };
                    }
                    update::UpdateEvent::Downloaded(path) => {
                        match update::install_from_zip(&path) {
                            Ok(()) => {
                                try_log_file("update installed; restarting");
                                std::thread::sleep(Duration::from_millis(300));
                                std::process::exit(0);
                            }
                            Err(e) => {
                                self.push_log(format!("update install failed: {e}"));
                                self.update_state = UpdateState::Failed(e);
                            }
                        }
                    }
                    update::UpdateEvent::Failed(e) => {
                        selfdate::UpdateEvent::Progress { .. });
                events.push(ev);
                if terminal {
                    break;
                }
            }
            for ev in events {
                match ev {
                    update::UpdateEvent::UpToDate(_) => {
                        self.update_state = UpdateState::UpToDate;
                    }
                    update::UpdateEvent::Available {
                        version,
                        zip_url,
                        sums_url,
                    } => {
                        self.push_log(format!("update available: v{version}"));
                        self.update_state = UpdateState::Available {
                            version,
                            zip_url,
                            sums_url,
                        };
                    }
                    update::UpdateEvent::Progress { done, total } => {
                        self.update_state = UpdateState::Downloading { done, total };
                    }
                    update::UpdateEvent::Downloaded(path) => {
                        match update::install_from_zip(&path) {
                            Ok(()) => {
                                try_log_file("update installed; restarting");
                                std::thread::sleep(Duration::from_millis(300));
                                std::process::exit(0);
                            }
                            Err(e) => {
                                self.push_log(format!("update install failed: {e}"));
                                self.update_state = UpdateState::Failed(e);
                            }
                        }
                    }
                    update::UpdateEvent::Failed(e) => {
                        self.push_log(format!("update failed: {e}"));
                        self.update_state = UpdateState::Failed(e);
                    }
                }
            }
            if matches!(
                self.update_state,
                UpdateState::Checking | UpdateState::Downloading { .. }
            ) {
                self.update_rx = Some(rx);
            }
        }
        self.poll_tray(ctx);
        // Watchdog: if the manager wedges during shutdown (a hung BT
        // call has no timeout), close anyway after 5s instead of
        // trapping the window forever. Dropping the JoinHandle
        // detaches the thread; process exit reclaims it.
        if watchdog_expired {
            if !self.watchdog_fired {
                self.watchdog_fired = true;
                self.push_log(
                    "device manager did not shut down within 5s - closing anyway".to_string(),
                );
                self.manager_handle = None;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.quitting && self.manager_done.load(Ordering::Relaxed) {
            if let Some(h) = self.manager_handle.take() {
                let _ = h.join();
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        while let Ok(s) = self.log_rx.try_recv() {
            self.push_log(s);
        }

        let mut entries: Vec<Arc<DeviceEntry>> = self.devices.lock().unwrap().values().cloned().collect();
        entries.sort_by(|a, b| a.id.cmp(&b.id));

        // Auto-select a pad that (re)appears after having been absent
        // this session; a pad already present at launch keeps General.
        if !entries.is_empty() {
            if self.seen_pad && self.prev_pad_count == 0 && entries.len() == 1 {
                self.nav = Some(entries[0].id.clone());
            }
            self.seen_pad = true;
        }
        self.prev_pad_count = entries.len();

        // One-time-per-pad low-battery heads-up (lowest battery step,
        // not charging) so a fading pad never dies mid-session silently.
        {
            self.low_batt_warned.retain(|id| entries.iter().any(|e| &e.id == id));
            for e in &entries {
                if self.low_batt_warned.contains(&e.id) {
                    continue;
                }
                let st = e.core.snapshot_state();
                if let Some(p) = st.battery_pct {
                    if p <= 15 && !st.charging {
                        self.low_batt_warned.insert(e.id.clone());
                        self.push_log(format!(
                            "low battery on {}: {p}% - plug in USB-C to charge",
                            hid::short_id(&e.id)
                        ));
                    }
                }
            }
        }

        {
            let tip = if entries.is_empty() {
                "DualSenseMini — no controllers".to_string()
            } else {
                let parts: Vec<String> = entries
                    .iter()
                    .map(|e| {
                        let st = e.core.snapshot_state();
                        let batt = match st.battery_pct {
                            Some(p) => format!("{p}%{}", if st.charging { " · Charging" } else { "" }),
                            None => "Battery unknown".to_string(),
                        };
                        format!("{} · {}", e.label, batt)
                    })
                    .collect();
                format!("DualSenseMini — {}", parts.join(" · "))
            };
            if tip != self.last_tooltip {
                self.last_tooltip = tip.clone();
                let mut tooltip_err: Option<String> = None;
                if let Some(tray) = &self.tray {
                    if let Err(e) = tray._icon.set_tooltip(Some(&tip)) {
                        tooltip_err = Some(format!("{e:?}"));
                    }
                }
                if let Some(e) = tooltip_err {
                    self.push_log(format!("tray tooltip update failed ({e})"));
                }
            }
        }

        if self.notice.is_some() {
            let mut dismiss = false;
            egui::TopBottomPanel::top("notice")
                .frame(
                    egui::Frame::default()
                        .fill(CARD_BG)
                        .stroke(egui::Stroke::new(1.0_f32, APP_RED))
                        .inner_margin(egui::Margin::same(8.0)),
                )
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(self.notice.as_deref().unwrap())
                            .size(12.0)
                            .color(TEXT1),
                    );
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Dismiss").clicked() {
                                dismiss = true;
                            }
                        });
                    });
                });
            if dismiss {
                self.notice = None;
            }
        }

        let vigem_ok = if self.vigem_checked_at.elapsed() >= Duration::from_secs(1) {
            self.vigem_ok = std::path::Path::new(VIGEMBUS_SYS).exists();
            self.vigem_checked_at = Instant::now();
            self.vigem_ok
        } else {
            self.vigem_ok
        };
        egui::SidePanel::left("nav")
            .exact_width(232.0)
            .resizable(false)
            .frame(
                egui::Frame::default()
                    .fill(SIDEBAR_BG)
                    .inner_margin(egui::Margin::same(12.0)),
            )
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("DualSenseMini")
                        .size(15.0)
                        .strong()
                        .color(TEXT1),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let (r, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 14.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        r.center(),
                        4.0,
                        if vigem_ok { APP_GREEN } else { APP_RED },
                    );
                    ui.label(
                        egui::RichText::new(if vigem_ok {
                            "ViGEmBus: Ready"
                        } else {
                            "ViGEmBus: Missing (Xbox only)"
                        })
                        .size(11.0)
                        .color(TEXT2),
                    );
                });

                caption(ui, "CONTROLLERS");
                if entries.is_empty() && self.manager_handle.is_none() {
                    ui.label(
                        egui::RichText::new("No controllers")
                            .size(13.0)
                            .color(APP_RED),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Device manager failed to start - pads unavailable. Please restart DualSenseMini.",
                        )
                        .size(12.0)
                        .color(TEXT2),
                    );
                } else if entries.is_empty() {
                    ui.label(
                        egui::RichText::new("No controllers")
                            .size(13.0)
                            .color(TEXT3),
                    );
                    ui.label(
                        egui::RichText::new("No pad yet? Pair in Bluetooth settings, then press PS.")
                            .size(12.0)
                            .color(TEXT2),
                    );
                    ui.label(
                        egui::RichText::new("Or plug in USB-C.")
                            .size(12.0)
                            .color(TEXT2),
                    );
                    ui.hyperlink_to(
                        eg_ok { APP_GREEN } else { APP_RED },
                    );
                    ui.label(
                        egui::RichText::new(if vigem_ok {
                            "ViGEmBus: Ready"
                        } else {
                            "ViGEmBus: Missing (Xbox only)"
                        })
                        .size(11.0)
                        .color(TEXT2),
                    );
                });

                caption(ui, "CONTROLLERS");
                if entries.is_empty() && self.manager_handle.is_none() {
                    ui.label(
                        egui::RichText::new("No controllers")
                            .size(13.0)
                            .color(APP_RED),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Device manager failed to start - pads unavailable. Please restart DualSenseMini.",
                        )
                        .size(12.0)
                        .color(TEXT2),
                    );
                } else if entries.is_empty() {
                    ui.label(
                        egui::RichText::new("No controllers")
                            .size(13.0)
                            .color(TEXT3),
                    );
                    ui.label(
                        egui::RichText::new("No pad yet? Pair in Bluetooth settings, then press PS.")
                            .size(12.0)
                            .color(TEXT2),
                    );
                    ui.label(
                        egui::RichText::new("Or plug in USB-C.")
                            .size(12.0)
                            .color(TEXT2),
                    );
                    ui.hyperlink_to(
                        egui::RichText::new("Open Bluetooth settings").size(12.0).underline(),
                        "ms-settings:bluetooth",
                    );
                }
                for (idx, e) in entries.iter().enumerate() {
                    let selected = self.nav.as_deref() == Some(e.id.as_str());
                    let est = e.core.snapshot_state();
                    let settings = *e.settings.lock().unwrap();
                    let bright = settings.led_pct as f32 / 100.0;
                    let mut tile_col = Color32::from_rgb(
                        (settings.rgb[0] as f32 * bright) as u8,
                        (settings.rgb[1] as f32 * bright) as u8,
                        (settings.rgb[2] as f32 * bright) as u8,
                    );
                    if tile_col == Color32::BLACK {
                        tile_col = SEG_SEL;
                    }
                    let batt = match est.battery_pct {
                        Some(p) => format!("{p}%{}", if est.charging { " · Charging" } else { "" }),
                        None => "Unknown".to_string(),
                    };
                    let sid = hid::short_id(&e.id).to_uppercase();
                    let sub = format!(
                        "{} · {} · {} · {:.0} Hz",
                        if e.bt { "BT" } else { "USB-C" },
                        batt,
                        sid,
                        e.core.hz()
                    );
                    let w = ui.available_width();
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(w, 46.0), egui::Sense::click());
                    if resp.clicked() {
                        self.nav = Some(e.id.clone());
                    }
                    let pnt = ui.painter();
                    if selected {
                        pnt.rect_filled(
                            rect,
                            egui::Rounding::same(6.0),
                            NAV_SEL_BG,
                        );
                    } else if resp.hovered() {
                        pnt.rect_filled(
                            rect,
                            egui::Rounding::same(6.0),
                            NAV_HOVER_BG,
                        );
                    }
                    if resp.has_focus() {
                        pnt.rect_stroke(
                            rect,
                            egui::Rounding::same(6.0),
                            egui::Stroke::new(2.0_f32, TEXT1),
                        );
                    }
                    let tile = egui::Rect::from_min_size(
                        egui::pos2(rect.min.x + 8.0, rect.min.y + 9.0),
                        egui::vec2(28.0, 28.0),
                    );
                    pnt.rect_filled(tile, egui::Rounding::same(7.0), tile_col);
                    let tile_lum = (0.299f32 * tile_col.r() as f32
                        + 0.587f32 * tile_col.g() as f32
                        + 0.114f32 * tile_col.b() as f32)
                        / 255.0f32;
                    pnt.text(
                        tile.center(),
                        egui::Align2::CENTER_CENTER,
                        format!("{}", idx + 1),
                        egui::FontId::new(14.0, egui::FontFamily::Proportional),
                        if tile_lum > 0.6 {
                            ON_BRIGHT_DARK
                        } else {
                            Color32::WHITE
                        },
                    );
                    let tx = rect.min.x + 44.0;
                    pnt.text(
                        egui::pos2(tx, rect.min.y + 13.0),
                        egui::Align2::LEFT_CENTER,
                        if e.bt { "DualSense Bluetooth" } else { "DualSense USB-C" },
                        egui::FontId::new(13.0, egui::FontFamily::Proportional),
                        if selected { TEXT1 } else { TEXT2 },
                    );
                    pnt.text(
                        egui::pos2(tx, rect.min.y + 31.0),
                        egui::Align2::LEFT_CENTER,
                        sub,
                        egui::FontId::new(12.0, egui::FontFamily::Proportional),
                        TEXT2,
                    );
                }

                caption(ui, "SETTINGS");
                {
                    let selected = self.nav.is_none();
                    let w = ui.available_width();
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(w, 46.0), egui::Sense::click());
                    if resp.clicked() {
                        self.nav = None;
                    }
                    let pnt = ui.painter();
                    if selected {
                        pnt.rect_filled(
                            rect,
                            egui::Rounding::same(6.0),
                            NAV_SEL_BG,
                        );
                    } else if resp.hovered() {
                        pnt.rect_filled(
                            rect,
                            egui::Rounding::same(6.0),
                            NAV_HOVER_BG,
                        );
                    }
                    if resp.has_focus() {
                        pnt.rect_stroke(
                            rect,
                            egui::Rounding::same(6.0),
                            egui::Stroke::new(2.0_f32, TEXT1),
                        );
                    }
                    let tile = egui::Rect::from_min_size(
                        egui::pos2(rect.min.x + 8.0, rect.min.y + 9.0),
                        egui::vec2(28.0, 28.0),
                    );
                    pnt.rect_filled(tile, egui::Rounding::same(7.0), SEG_SEL);
                    for (dy, knob_x) in [(8.0, 15.0), (14.0, 11.0), (20.0, 18.0)] {
                        let y = tile.min.y + dy;
                        pnt.line_segment(
                            [
                                egui::pos2(tile.min.x + 7.0, y),
                                egui::pos2(tile.max.x - 7.0, y),
                            ],
                            egui::Stroke::new(2.0_f32, Color32::WHITE),
                        );
                        pnt.circle_filled(
                            egui::pos2(tile.min.x + knob_x, y),
                            3.0,
                            Color32::WHITE,
                        );
                    }
                    let tx = rect.min.x + 44.0;
                    pnt.text(
                        egui::pos2(tx, rect.min.y + 13.0),
                        egui::Align2::LEFT_CENTER,
                        "General",
                        egui::FontId::new(13.0, egui::FontFamily::Proportional),
                        if selected { TEXT1 } else { TEXT2 },
                    );
                    pnt.text(
                        egui::pos2(tx, rect.min.y + 31.0),
                        egui::Align2::LEFT_CENTER,
                        "Rate cap · Automation",
                        egui::FontId::new(12.0, egui::FontFamily::Proportional),
                        TEXT2,
                    );
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("Quit also powers off Bluetooth pads.")
                            .size(11.0)
                            .color(TEXT3),
                    );
                    ui.label(
                        egui::RichText::new(if self.tray.is_some() {
                            "Closing hides to the tray (bottom-right; tap ^ to find it). Click the tray icon to reopen, right-click it for Quit."
                        } else {
                            "No tray icon - close window to quit"
                        })
                        .size(11.0)
                        .color(TEXT3),
                    );
                    let quit_btn = egui::Button::new(
                        egui::RichText::new("Quit").size(13.0).color(TEXT1),
                                 3.0,
                            Color32::WHITE,
                        );
                    }
                    let tx = rect.min.x + 44.0;
                    pnt.text(
                        egui::pos2(tx, rect.min.y + 13.0),
                        egui::Align2::LEFT_CENTER,
                        "General",
                        egui::FontId::new(13.0, egui::FontFamily::Proportional),
                        if selected { TEXT1 } else { TEXT2 },
                    );
                    pnt.text(
                        egui::pos2(tx, rect.min.y + 31.0),
                        egui::Align2::LEFT_CENTER,
                        "Rate cap · Automation",
                        egui::FontId::new(12.0, egui::FontFamily::Proportional),
                        TEXT2,
                    );
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("Quit also powers off Bluetooth pads.")
                            .size(11.0)
                            .color(TEXT3),
                    );
                    ui.label(
                        egui::RichText::new(if self.tray.is_some() {
                            "Closing hides to the tray (bottom-right; tap ^ to find it). Click the tray icon to reopen, right-click it for Quit."
                        } else {
                            "No tray icon - close window to quit"
                        })
                        .size(11.0)
                        .color(TEXT3),
                    );
                    let quit_btn = egui::Button::new(
                        egui::RichText::new("Quit").size(13.0).color(TEXT1),
                    )
                    .fill(BUTTON_BG)
                    .rounding(egui::Rounding::same(6.0))
                    .min_size(egui::vec2(ui.available_width(), 32.0));
                    if ui.add(quit_btn).clicked() {
                        self.shutdown();
                    }
                });
            });

        let selected_entry: Option<Arc<DeviceEntry>> = match &self.nav {
            Some(id) => entries.iter().find(|e| &e.id == id).cloned(),
            None => None,
        };
        if self.nav.is_some() && selected_entry.is_none() {
            self.nav = None;
        }
        if self
            .confirm_poweroff
            .as_ref()
            .map(|(pid, _)| !entries.iter().any(|e| &e.id == pid))
            .unwrap_or(false)
        {
            self.confirm_poweroff = None;
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::default()
                    .fill(WINDOW_BG)
                    .inner_margin(egui::Margin::symmetric(32.0, 20.0)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    match &selected_entry {
                        Some(entry) => {
                            let entry = entry.clone();
                            self.draw_pad_detail(ui, &entry);
                        }
                        None => {
                            let all = entries.clone();
                            self.draw_general(ui, &all);
                        }
                    }
                });
            });

        if self.show_report {
            if self.report_cache.is_none() {
                let (t, b) = self.report_payload(&entries);
                let u = format!(
                    "https://github.com/Bonbrake/DualSenseMini/issues/new?title={}&body={}",
                    url_encode(&t),
                    url_encode(&b)
                );
                self.report_cache = Some((t, b, u));
            }
            let (title, body, issue_url) = self.report_cache.as_ref().unwrap();
            let mut close_after = false;
            let mut dirty = false;
            egui::Window::new("Report an issue")
                .open(&mut self.show_report)
                .default_width(560.0)
                .show(ctx, |ui| {
                    if ui
                        .ctx()
                        .input(|i| i.key_pressed(egui::Key::Escape))
                    {
                        close_after = true;
                    }
                    ui.label("Describe the problem, then send it as a pre-filled GitHub issue. Diagnostics (version, Windows build, connections, recent log) are attached automatically - your settings file and full device ids are never included. (Esc to close.)");
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Title").size(12.0).color(TEXT3));
                    let title_resp = ui.text_edit_singleline(&mut self.report_title);
                    if self.report_focus_pending {
                        title_resp.request_focus();
                        self.report_focus_pending = false;
                    }
                    if title_resp.changed() {
                        dirty = true;
                    }
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("What happened?").size(12.0).color(TEXT3));
                    let body_resp = ui.add(
                        egui::TextEdit::multiline(&mut self.report_body)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY),
                    );
                    if body_resp.changed() {
                        dirty = true;
                    }
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("Attached diagnostics (preview)")
                            .size(12.0)
                            .color(TEXT3),
                    );
                    egui::ScrollArea::vertical()
                        .max_height(110.0)
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(body.as_str())
                                    .monospace()
                                    .size(11.0)
                                    .color(TEXT2),
                            );
                        });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let can_open = !self.report_body.trim().is_empty();
                        let open_resp = ui.add_enabled(
                            can_open,
                            egui::Button::new(
                                egui::RichText::new("Open GitHub issue")
                                    .size(13.0)
                                    .color(Color32::WHITE),
                            )
                            .fill(APP_BLUE)
                            .rounding(egui::Rounding::same(6.0)),
                        );
                        if open_resp.clicked() {
                            ui.ctx().open_url(egui::OpenUrl {
                                url: issue_url.clone(),
                                new_tab: true,
                            });
                            close_after = true;
                        }
                        if ui.button("Copy diagnostics").clicked() {
                            ui.ctx().copy_text(format!("{title}\n\n{body}"));
                        }
                        if ui.button("Close").clicked() {
                            close_after = true;
                        }
                    });
                });
            if dirty {
                self.report_cache = None;
            }
            if close_after {
                self.show_report = false;
                self.report_cache = None;
            }
        }

        // idle auto-disconnect
        let idle_min = self.cfg.lock().unwrap().idle_min;
        if idle_min > 0 {
            self.sent_off.retain(|id, _| entries.iter().any(|e| &e.id == id));
            for e in &entries {
                if !e.bt {
                    continue;
                }
                let idle_ms = hid::now_ms().saturating_sub(e.core.last_active_ms.load(Ordering::Relaxed));
                if idle_ms > (idle_min as u64) * 60_000 && !self.sent_off.contains_key(&e.id) {
                    self.sent_off.insert(e.id.clone(), Instant::now());
                    self.push_log(format!("idle {idle_min} min: powering off {}", hid::short_id(&e.id)));
                    self.send_cmd(Cmd::PowerOff(e.id.clone()));
                }
            }
        }

        // Defer old-backup cleanup until after the first frame has
        // run: a build that panics on its first frame keeps its
        // .old.exe rollback available.
        if !self.cleaned_backups {
            self.cleaned_backups = true;
            update::cleanup_old_backups();
        }

        // Adaptive repaint: live surfaces (pad page, dialog, dragging,
        // quitting) run at frame rate; everything else - including the
        // tray-parked heartbeat that polls tray/log/idle logic - runs
        // at 4 fps instead of burning a core at 60 fps forever. egui
        // still repaints immediately on real input events.
        if ctx.input(|i| i.viewport().focused) == Some(true) {
            self.window_hidden = false;
        }
        let hidden = self.window_hidden
            || ctx.input(|i| i.viewport().minimized) == Some(true);
        let fast = !hidden
            && (self.quitting
                || self.show_report
                || self.nav.is_some()
                || ctx.input(|i| i.pointer.primary_down()));
        ctx.request_repaint_after(Duration::from_millis(if fast { 16 } else { 250 }));
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        attrs: *mut std::ffi::c_void,
        owner: i32,
        name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn SetLastError(code: u32);
 g_sub(e.core.last_active_ms.load(Ordering::Relaxed));
                if idle_ms > (idle_min as u64) * 60_000 && !self.sent_off.contains_key(&e.id) {
                    self.sent_off.insert(e.id.clone(), Instant::now());
                    self.push_log(format!("idle {idle_min} min: powering off {}", hid::short_id(&e.id)));
                    self.send_cmd(Cmd::PowerOff(e.id.clone()));
                }
            }
        }

        // Defer old-backup cleanup until after the first frame has
        // run: a build that panics on its first frame keeps its
        // .old.exe rollback available.
        if !self.cleaned_backups {
            self.cleaned_backups = true;
            update::cleanup_old_backups();
        }

        // Adaptive repaint: live surfaces (pad page, dialog, dragging,
        // quitting) run at frame rate; everything else - including the
        // tray-parked heartbeat that polls tray/log/idle logic - runs
        // at 4 fps instead of burning a core at 60 fps forever. egui
        // still repaints immediately on real input events.
        if ctx.input(|i| i.viewport().focused) == Some(true) {
            self.window_hidden = false;
        }
        let hidden = self.window_hidden
            || ctx.input(|i| i.viewport().minimized) == Some(true);
        let fast = !hidden
            && (self.quitting
                || self.show_report
                || self.nav.is_some()
                || ctx.input(|i| i.pointer.primary_down()));
        ctx.request_repaint_after(Duration::from_millis(if fast { 16 } else { 250 }));
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        attrs: *mut std::ffi::c_void,
        owner: i32,
        name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn SetLastError(code: u32);
    fn FindWindowW(class: *const u16, title: *const u16) -> *mut std::ffi::c_void;
    fn ShowWindow(h: *mut std::ffi::c_void, cmd: i32) -> i32;
    fn SetForegroundWindow(h: *mut std::ffi::c_void) -> i32;
    fn CreateEventW(
        attrs: *mut std::ffi::c_void,
        manual: i32,
        init: i32,
        name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> *mut std::ffi::c_void;
    fn SetEvent(h: *mut std::ffi::c_void) -> i32;
    fn ResetEvent(h: *mut std::ffi::c_void) -> i32;
    fn WaitForSingleObject(h: *mut std::ffi::c_void, ms: u32) -> u32;
}

fn main() {
    // Single instance: a second launch exits so two managers never compete
    // for the same pads. Handle lives for the process lifetime.
    let mutex_name: Vec<u16> = "Local\\DualSenseMiniSingleInstance"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // Clear first so a stale ERROR_ALREADY_EXISTS from startup cannot make
    // the first launch exit, and read it back immediately after the call.
    unsafe { SetLastError(0) };
    let mut _instance_mutex =
        unsafe { CreateMutexW(std::ptr::null_mut(), 0, mutex_name.as_ptr()) };
    let mut create_error = hid::last_error();
    if create_error == 183 && std::env::var_os("DUALSENSEMINI_UPDATED").is_some() {
        // Update restart: the old process exits right after spawning
        // us; wait for it to release the mutex instead of bouncing off.
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(100));
            unsafe { SetLastError(0); }
            _instance_mutex =
                unsafe { CreateMutexW(std::ptr::null_mut(), 0, mutex_name.as_ptr()) };
            create_error = hid::last_error();
            if !_instance_mutex.is_null() && create_error != 183 {
                break;
            }
        }
    }
    if _instance_mutex.is_null() || create_error == 183 {
        // Already running: ask the live instance to show its window
        // (it may be parked in the tray, where double-clicking the exe
        // would otherwise appear to do nothing).
        if std::env::var_os("DUALSENSEMINI_UPDATED").is_some() {
            try_log_file(
                "update restart: previous instance still running after 5s - relaunch manually",
            );
        }
        if !_instance_mutex.is_null() {
            let event_name: Vec<u16> = "Local\\DualSenseMiniShow"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let ev = OpenEventW(0x001F0003, 0, event_name.as_ptr());
                let open_err = hid::last_error();
                if !ev.is_null() {
                    let _ = SetEvent(ev);
                } else {
                    try_log_file(&format!(
                        "already running: show event open failed err={open_err}"
                    ));
                }
            }
        }
        return;
    }
    let start_hidden = std::env::args().any(|a| a == "--tray");
    if std::env::args().any(|a| a == "--check-updates") {
        let (tx, rx) = mpsc::channel();
        update::fetch_latest(tx);
        match rx.recv() {
            Ok(update::UpdateEvent::UpToDate(v)) => {
                try_log_file(&format!("update check: already at latest ({v})"));
            }
            Ok(update::UpdateEvent::Available { version, .. }) => {
                try_log_file(&format!("update check: v{version} available"));
            }
            Ok(update::UpdateEvent::Failed(e)) => {
                try_log_file(&format!("update check failed: {e}"));
            }
            _ => {}
        }
        return;
    }
    if std::env::args().any(|a| a == "--download-update") {
        let (tx, rx) = mpsc::channel();
        update::fetch_latest(tx);
        match rx.recv() {
            Ok(update::UpdateEvent::Available { zip_url, sums_url, .. }) => {
                let (tx2, rx2) = mpsc::channel();
                update::download_and_verify(tx2, zip_url, sums_url);
                match rx2.recv() {
                    Ok(update::UpdateEvent::Downloaded(p)) => {
                        try_log_file(&format!("update downloaded + verified: {}", p.display()));
                    }
                    Ok(update::UpdateEvent::Failed(e)) => {
                        try_log_file(&format!("update download failed: {e}"));
                    }
                    _ => {}
                }
            }
            Ok(update::UpdateEvent::UpToDate(v)) => {
                try_log_file(&format!("update check: already at latest ({v})"));
            }
            Ok(update::UpdateEvent::Failed(e)) => {
                try_log_file(&format!("update check failed: {e}"));
            }
            _ => {}
        }
        return;
    }
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("PANIC: {info}");
        try_log_file(&msg);
        eprintln!("{msg}");
    }));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1240.0, 900.0])
            .with_min_inner_size([760.0, 560.0])
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icon-256.rgba").to_vec(),
                width: 256,
                height: 256,
            })
            .with_visible(!start_hidden),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native(
        &format!("DualSenseMini v{}", env!("CARGO_PKG_VERSION")),
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    ) {
        try_log_file(&format!("renderer failed to start ({e})"));
    }
}