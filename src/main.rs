#![windows_subsystem = "windows"]
//! DualSenseMini (Rust) - minimal PS5 DualSense tool for up to four controllers.
//! Settings-only dark egui UI: live input values, battery, light bar,
//! forwarding-rate control, Xbox 360 mode (ViGEmBus), idle
//! auto-disconnect over Bluetooth, LED control, and tray.
mod config;
mod hid;
mod xbox;

use config::Config;
use hid::{DevInfo, DualSenseHid, InputState};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::Color32;

const WINDOW_BG: Color32 = Color32::from_rgb(30, 30, 30);
const SIDEBAR_BG: Color32 = Color32::from_rgb(38, 38, 40);
const CARD_BG: Color32 = Color32::from_rgb(44, 44, 46);

const TRACK_BG: Color32 = Color32::from_rgb(28, 28, 30);
const SEG_SEL: Color32 = Color32::from_rgb(99, 99, 102);
const BUTTON_BG: Color32 = Color32::from_rgb(58, 58, 60);
const TEXT1: Color32 = Color32::from_rgb(245, 245, 247);
const TEXT2: Color32 = Color32::from_rgb(174, 174, 178);
const TEXT3: Color32 = Color32::from_rgb(142, 142, 147);
const SEPARATOR: Color32 = Color32::from_rgb(56, 56, 58);
const APP_BLUE: Color32 = Color32::from_rgb(10, 132, 255);
const APP_GREEN: Color32 = Color32::from_rgb(48, 209, 88);
const APP_RED: Color32 = Color32::from_rgb(255, 69, 58);
const APP_YELLOW: Color32 = Color32::from_rgb(255, 214, 10);
const VIGEMBUS_SYS: &str = r"C:\Windows\System32\drivers\ViGEmBus.sys";

const POLL_OPTIONS: [(&str, u64); 6] = [
    ("Fastest (no cap)", 0),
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
                c.save();
            }
            let _ = log_tx.send(format!("Xbox 360 mode ON for {}", hid::short_id(&entry.id)));
            if let Some(w) = warning {
                let _ = log_tx.send(format!("{}: {w}", hid::short_id(&entry.id)));
            }
            true
        }
        Err(e) => {
            let _ = log_tx.send(format!(
                "Xbox 360 mode failed for {}: {e} (ViGEmBus driver installed?)",
                hid::short_id(&entry.id)
            ));
            let mut c = cfg.lock().unwrap();
            c.device_cfg(&entry.id).xbox360 = false;
            c.save();
            false
        }
    }
}

fn disable_xbox(entry: &DeviceEntry, cfg: &Arc<Mutex<Config>>, log_tx: &mpsc::Sender<String>, silent: bool, persist: bool) {
    let had = entry.sink_holder.lock().unwrap().take().is_some();
    entry.settings.lock().unwrap().motors = (0, 0);
    if persist {
        let mut c = cfg.lock().unwrap();
        c.device_cfg(&entry.id).xbox360 = false;
        c.save();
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

fn scan_devices(
    cfg: &Arc<Mutex<Config>>,
    devices: &Arc<Mutex<HashMap<String, Arc<DeviceEntry>>>>,
    log_tx: &mpsc::Sender<String>,
    suppressed: &std::cell::RefCell<HashMap<String, Instant>>,
) {
    let found: Vec<DevInfo> = hid::find_dualsenses();
    let found_paths: HashSet<String> = found.iter().map(|d| d.path.clone()).collect();
    suppressed.borrow_mut().retain(|_, exp| Instant::now() < *exp);
    // removals
    let stale: Vec<String> = {
        let map = devices.lock().unwrap();
        map.values()
            .filter(|e| !found_paths.contains(&e.core.info.path) || !e.core.alive())
            .map(|e| e.id.clone())
            .collect()
    };
    for id in stale {
        let entry = devices.lock().unwrap().remove(&id);
        if let Some(e) = entry {
            disable_xbox(&e, cfg, log_tx, true, false);
            e.core.close();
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
        // Same pad can enumerate twice (game + mouse collections); dedup
        // by device id or the overwritten map entry leaks its reader.
        if devices.lock().unwrap().contains_key(&id) {
            continue;
        }
        let suppressed_exp = { suppressed.borrow().get(&id).copied() };
        if let Some(exp) = suppressed_exp {
            if Instant::now() < exp {
                continue;
            }
            suppressed.borrow_mut().remove(&id);
        }
        let (led_pct, player_on, want_xbox) = {
            let mut c = cfg.lock().unwrap();
            let d = c.device_cfg(&id);
            (d.led_pct, d.player_on, d.xbox360)
        };
        let rgb_init = { cfg.lock().unwrap().device_cfg(&id).rgb };
        let sink_holder: Arc<Mutex<Option<xbox::XboxSink>>> = Arc::new(Mutex::new(None));
        let settings_arc = Arc::new(Mutex::new(DevSettings {
            led_pct,
            player_on,
            rgb: rgb_init,
            motors: (0, 0),
            test_gen: 0,
        }));
        let settings_cb = settings_arc.clone();
        let last_out = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
        let core_slot: Arc<Mutex<Option<Arc<DualSenseHid>>>> = Arc::new(Mutex::new(None));
        let core_slot_cb = core_slot.clone();
        let cfg_cb = cfg.clone();
        let holder_cb = sink_holder.clone();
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
                    sink.send(st, dz);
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
                let (motors, led_pct2, _player_on2, rgb2) = {
                    let s = settings_cb.lock().unwrap();
                    (s.motors, s.led_pct, s.player_on, s.rgb)
                };
                let cap = cfg_cb.lock().unwrap().vibration_cap_pct as f32 / 100.0;
                if let Some(core) = core_slot_cb.lock().unwrap().clone() {
                    core.send_output(
                        (motors.0 as f32 * cap) as u8,
                        (motors.1 as f32 * cap) as u8,
                        led_pct2,
                        (rgb2[0], rgb2[1], rgb2[2]),
                    );
                }
            }
        });
        let log_fn = make_log_fn(log_tx);
        match DualSenseHid::open(info.clone(), Some(cb), log_fn) {
            Ok(core) => {
                let label = format!(
                    "DualSense {} {}",
                    if info.bt { "BT" } else { "USB" },
                    hid::short_id(info.mac.as_deref().or(info.serial.as_deref()).unwrap_or(&id))
                );
                *core_slot.lock().unwrap() = Some(core.clone());
                core.send_output(0, 0, led_pct, (rgb_init[0], rgb_init[1], rgb_init[2]));
                core.send_player_leds(if player_on { hid::PLAYER_LEDS_ON } else { hid::PLAYER_LEDS_OFF });
                let entry = Arc::new(DeviceEntry {
                    id: id.clone(),
                    bt: info.bt,
                    label,
                    core: core.clone(),
                    sink_holder,
                    settings: settings_arc.clone(),
                });
                // Recheck at insert: if a twin beat us to this id, close
                // the just-opened core instead of orphaning its reader.
                if devices.lock().unwrap().contains_key(&id) {
                    core.close();
                    continue;
                }
                devices.lock().unwrap().insert(id.clone(), entry.clone());
                let _ = log_tx.send(format!(
                    "DualSense connected: {} ({}) in_len={}",
                    hid::short_id(&id),
                    if info.bt { "BT" } else { "USB" },
                    info.in_len
                ));
                if want_xbox {
                    enable_xbox(&entry, cfg, log_tx);
                }
            }
            Err(e) => {
                let _ = log_tx.send(format!("open failed {}: {e}", hid::short_id(&id)));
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
                    let _ = e.sink_holder.lock().unwrap().take();
                    e.settings.lock().unwrap().motors = (0, 0);
                    let ok = e.core.power_off();
                    let _ = log_tx.send(format!(
                        "power off {}: bluetooth disconnect -> {}",
                        hid::short_id(&id),
                        if ok { "sent" } else { "FAILED (pad may stay on; press PS to reconnect)" }
                    ));
                    e.core.close();
                    devices.lock().unwrap().remove(&id);
                    suppressed.borrow_mut().insert(id.clone(), Instant::now() + Duration::from_secs(30));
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
                    c.save();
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
                if !ok || !player_ok {
                    let _ = log_tx.send(format!("LED update for {}: WRITE FAILED", hid::short_id(&id)));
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
    loop {
        let mut shutdown = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(Cmd::Shutdown) => {
                    shutdown = true;
                    break;
                }
                Ok(c) => handle_cmd(c, &cfg, &devices, &log_tx, &suppressed),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    shutdown = true;
                    break;
                }
            }
        }
        if shutdown {
            let entries: Vec<Arc<DeviceEntry>> = devices.lock().unwrap().drain().map(|(_, v)| v).collect();
            for e in entries {
                let _ = e.sink_holder.lock().unwrap().take();
                if e.bt {
                    let ok = e.core.power_off();
                    let _ = log_tx.send(format!(
                        "shutdown: power off {} -> {}",
                        hid::short_id(&e.id),
                        if ok { "sent" } else { "FAILED" }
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
                scan_devices(&cfg, &devices, &log_tx_scan, &suppressed);
            }));
            if res.is_err() {
                let _ = log_tx.send("scan panicked (recovered)".to_string());
            }
            last_scan = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(30));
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
    if unsafe { open(HKCU, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut key) } != 0 {
        return false;
    }
    let mut ok = false;
    if on {
        if let Some(a) = hid::get_proc(lib, "RegSetValueExW") {
            let set: FnSet = hid::transmute_fn(a);
            let exe = std::env::current_exe().unwrap_or_default();
            let quoted = format!("\"{}\" --tray", exe.to_string_lossy());
            let data = hid::wide(&quoted);
            let name = hid::wide("DualSenseMini");
            ok = unsafe {
                set(key, name.as_ptr(), 0, 1, data.as_ptr() as *const u8, (data.len() * 2) as u32) == 0
            };
        }
    } else if let Some(a) = hid::get_proc(lib, "RegDeleteValueW") {
        let del: FnDel = hid::transmute_fn(a);
        let name = hid::wide("DualSenseMini");
        let rc = unsafe { del(key, name.as_ptr()) };
        ok = rc == 0 || rc == 2; // ERROR_FILE_NOT_FOUND: already off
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
            let _ = log_tx.send(format!("tray icon unavailable ({e:?}); closing the window will quit"));
            return None;
        }
    };
    let menu = Menu::new();
    let show_item = MenuItem::new("Show DualSenseMini", true, None);
    let quit_item = MenuItem::new("Quit", true, None);
    if let Err(e) = menu.append(&show_item).and_then(|()| menu.append(&quit_item)) {
        let _ = log_tx.send(format!("tray menu unavailable ({e:?}); closing the window will quit"));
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
    let track = mix(Color32::from_rgb(57, 57, 61), APP_GREEN);
    let p = ui.painter();
    p.rect_filled(rect, egui::Rounding::same(15.5), track);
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
                            .size(13.0)
                            .color(if on { TEXT1 } else { TEXT2 }),
                    )
                    .fill(if on { SEG_SEL } else { Color32::TRANSPARENT })
                    .rounding(egui::Rounding::same(5.0))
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
        ui.spacing_mut().item_spacing.x = 8.0;
        let (label_rect, _) =
            ui.allocate_exact_size(egui::vec2(96.0, 18.0), egui::Sense::hover());
        ui.painter().text(
            label_rect.left_center(),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::new(14.0, egui::FontFamily::Proportional),
            TEXT1,
        );
        let w = (ui.available_width() - 52.0).clamp(140.0, 560.0);
        ui.style_mut().spacing.slider_width = w;
        if ui.add(egui::Slider::new(value, min..=max).show_value(false)).changed() {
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
    let Some(p) = pct else { return };
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(29.0, 13.0), egui::Sense::hover());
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
            egui::Rounding::same(2.0),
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
        style.spacing.slider_width = 420.0;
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
        };
        app.push_log("DualSenseMini started. Wake a pad with the PS button if none listed.".to_string());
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
    }

    /// Prefilled GitHub issue title/body with diagnostics attached.
    /// Contains no settings file and only last-4 device-id chars
    /// (log lines are written that way already) - safe to paste publicly.
    fn report_payload(&self, entries: &[Arc<DeviceEntry>]) -> (String, String) {
        let title = if self.report_title.trim().is_empty() {
            "Bug report".to_string()
        } else {
            self.report_title.trim().to_string()
        };
        let mut setup = format!(
            "- DualSenseMini v{}\n- {}\n- ViGEmBus driver file: {}\n- Controllers connected: {}",
            env!("CARGO_PKG_VERSION"),
            windows_version(),
            if std::path::Path::new(VIGEMBUS_SYS).exists() {
                "present"
            } else {
                "missing"
            },
            entries.len()
        );
        for e in entries {
            let st = e.core.snapshot_state();
            let batt = match st.battery_pct {
                Some(p) => format!("{p}%"),
                None => "unknown".to_string(),
            };
            setup.push_str(&format!(
                "\n  - {} ({}, battery {})",
                e.label,
                if e.bt { "Bluetooth" } else { "USB" },
                batt
            ));
        }
        let mut recent: Vec<&str> = self.logs.iter().rev().take(15).map(|s| s.as_str()).collect();
        recent.reverse();
        let body = format!(
            "**What happened**\n\n{}\n\n**Setup (auto-filled by DualSenseMini)**\n\n{}\n\n**Recent log (device ids shortened to last 4 chars)**\n\n```text\n{}\n```\n",
            if self.report_body.trim().is_empty() {
                "_(describe the problem here - what you clicked, what happened, what you expected)_"
            } else {
                self.report_body.trim()
            },
            setup,
            recent.join("\n")
        );
        (title, body)
    }

    fn shutdown(&mut self) {
        if !self.quitting {
            self.quitting = true;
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
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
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
        let xon = entry.sink_holder.lock().unwrap().is_some();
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
            .unwrap_or("-");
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
        let battery_txt = match st.battery_pct {
            Some(p) => format!("{p}%{}", if st.charging { " Charging" } else { "" }),
            None => "Unknown".to_string(),
        };
        let conn_txt = if entry.bt { "Bluetooth" } else { "USB-C" };

        ui.label(egui::RichText::new(label).size(27.0).strong().color(TEXT1));
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(format!(
                "{conn_txt} · {} report · measured {hz:.0} Hz · Battery {battery_txt}",
                st.fmt
            ))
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
                    egui::RichText::new("(minimal BT report — battery unavailable)")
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

        caption(ui, "LIGHT BAR");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(28.0);
                ui.label(egui::RichText::new("Colour").size(14.0).color(TEXT1));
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
            ui.add_space(2.0);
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
                let _ = self.cmd_tx.send(Cmd::SetLed(
                    id.clone(),
                    settings.led_pct,
                    settings.player_on,
                    rgb,
                ));
            }
            hairline(ui);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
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
                        Color32::from_rgb(30, 30, 30)
                    } else {
                        Color32::WHITE
                    };
                    let btn = egui::Button::new(
                        egui::RichText::new(name).size(13.0).color(txt),
                    )
                    .fill(Color32::from_rgb(col[0], col[1], col[2]))
                    .rounding(egui::Rounding::same(8.0))
                    .stroke(if selected {
                        egui::Stroke::new(2.0_f32, TEXT1)
                    } else {
                        egui::Stroke::new(1.0_f32, SEPARATOR)
                    })
                    .min_size(egui::vec2(84.0, 30.0));
                    if ui.add(btn).clicked() {
                        let _ = self.cmd_tx.send(Cmd::SetLed(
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
                let _ = self.cmd_tx.send(Cmd::SetLed(
                    id.clone(),
                    pct as u32,
                    settings.player_on,
                    settings.rgb,
                ));
            }
            hairline(ui);
            let mut pon = settings.player_on;
            if toggle_row(ui, "Player LED", &mut pon) {
                let _ = self.cmd_tx.send(Cmd::SetLed(
                    id.clone(),
                    settings.led_pct,
                    pon,
                    settings.rgb,
                ));
            }
        });

        caption(ui, "CONTROLLER");
        card(ui, |ui| {
            let mut xon_local = xon;
            if toggle_row(ui, "Xbox 360 mode", &mut xon_local) {
                let _ = self.cmd_tx.send(Cmd::ToggleX360(id.clone(), xon_local));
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
                        egui::RichText::new("Test vibration")
                            .size(13.0)
                            .color(TEXT1),
                    )
                    .fill(BUTTON_BG)
                    .rounding(egui::Rounding::same(6.0))
                    .min_size(egui::vec2(128.0, 28.0));
                    if ui.add(btn).clicked() {
                        let _ = self.cmd_tx.send(Cmd::TestVibration(id.clone()));
                    }
                });
            });
        });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!(
                "Vibration cap {vib_cap}% applies to game rumble and this test."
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
                    if resp.clicked() {
                        let _ = self.cmd_tx.send(Cmd::PowerOff(id.clone()));
                    }
                    let fill = if resp.hovered() {
                        Color32::from_rgba_unmultiplied(255, 69, 58, 26)
                    } else {
                        Color32::TRANSPARENT
                    };
                    let pnt = ui.painter();
                    pnt.rect_filled(rect, egui::Rounding::same(10.0), fill);
                    pnt.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Power off pad",
                        egui::FontId::new(15.0, egui::FontFamily::Proportional),
                        APP_RED,
                    );
                } else {
                    let w = ui.available_width();
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(w, 44.0), egui::Sense::hover());
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Power off pad unavailable",
                        egui::FontId::new(15.0, egui::FontFamily::Proportional),
                        TEXT3,
                    );
                }
            })
            .response;
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(if entry.bt {
                "Disconnects this controller over Bluetooth. Press PS to wake."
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
                "Motion",
                &format!(
                    "Gyro {:+.0} {:+.0} {:+.0} deg/s · Accel {:+.2} {:+.2} {:+.2} g · Seq {}",
                    st.gyro[0] as f32 / 1024.0,
                    st.gyro[1] as f32 / 1024.0,
                    st.gyro[2] as f32 / 1024.0,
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
        let vigem_ok = std::path::Path::new(VIGEMBUS_SYS).exists();
        let mut pending_nav: Option<String> = None;
        let mut pending_reset = false;
        let mut pending_log: Option<String> = None;

        ui.label(egui::RichText::new("General").size(27.0).strong().color(TEXT1));
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(format!(
                "{} controller{} connected · applies to all pads",
                entries.len(),
                if entries.len() == 1 { "" } else { "s" }
            ))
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
                            .color(if vigem_ok { TEXT2 } else { APP_RED }),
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
                    egui::RichText::new("Download ViGEmBus from GitHub").size(12.0),
                    "https://github.com/nefarius/ViGEmBus/releases",
                );
                ui.add_space(4.0);
            }
            if entries.is_empty() {
                ui.horizontal(|ui| {
                    ui.set_min_height(36.0);
                    ui.label(
                        egui::RichText::new("No DualSense connected")
                            .size(14.0)
                            .color(TEXT3),
                    );
                });
                ui.label(
                    egui::RichText::new(
                        "New here? 1) Pair the pad in Windows Bluetooth settings, or plug in USB-C. \
                         2) Press the PS button to wake it. 3) It shows up here and in the sidebar.",
                    )
                    .size(12.0)
                    .color(TEXT2),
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
                            Color32::from_rgba_unmultiplied(255, 255, 255, 14),
                        );
                    }
                    let pnt = ui.painter();
                    pnt.text(
                        egui::pos2(rect.min.x, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        if e.bt { "DualSense BT" } else { "DualSense USB" },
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

        caption(ui, "INPUT");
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
                {
                    let mut c = self.cfg.lock().unwrap();
                    c.poll_ms = v;
                    c.save();
                }
                pending_log = Some(format!(
                    "input rate cap = {}",
                    POLL_OPTIONS[poll_idx].0
                ));
            }
            hairline(ui);
            let mut dzv = snap_dz as i32;
            if slider_row(ui, "Stick deadzone", &mut dzv, 0, 30, "%") {
                let mut c = self.cfg.lock().unwrap();
                c.deadzone_pct = dzv as u32;
                c.save();
            }
            hairline(ui);
            let mut vv = snap_vib as i32;
            if slider_row(ui, "Vibration cap", &mut vv, 0, 100, "%") {
                let mut c = self.cfg.lock().unwrap();
                c.vibration_cap_pct = vv as u32;
                c.save();
            }
        });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "The rate cap limits forwarding to the virtual Xbox pad. Deadzone applies to the virtual pad — watch pad-ready values live on a controller page.",
            )
            .size(12.0)
            .color(TEXT2),
        );

        caption(ui, "AUTOMATION");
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
                {
                    let mut c = self.cfg.lock().unwrap();
                    c.idle_min = v;
                    c.save();
                }
                pending_log = Some(format!(
                    "idle auto-off = {}",
                    IDLE_OPTIONS[idle_idx].0
                ));
            }
            hairline(ui);
            let mut on = snap_auto;
            if toggle_row(ui, "Start with Windows", &mut on) {
                let ok = set_autostart(on);
                {
                    let mut c = self.cfg.lock().unwrap();
                    c.autostart = if ok { on } else { !on };
                    c.save();
                }
                pending_log = Some(format!(
                    "autostart {}{}",
                    if on { "on" } else { "off" },
                    if ok { "" } else { " (registry failed)" }
                ));
            }
            hairline(ui);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Reset global settings")
                        .size(14.0)
                        .color(TEXT1),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if self.confirm_reset {
                        "Click again to confirm"
                    } else {
                        "Reset to defaults"
                    };
                    if ui.button(label).clicked() {
                        if self.confirm_reset {
                            pending_reset = true;
                            self.confirm_reset = false;
                        } else {
                            self.confirm_reset = true;
                        }
                    }
                });
            });
            ui.label(
                egui::RichText::new(
                    "Restores the forwarding cap, deadzone, vibration cap and idle timer. Per-pad settings and autostart are kept.",
                )
                .size(12.0)
                .color(TEXT3),
            );
        });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "With nothing pressed or moved for that long, the pad is powered off to save battery. Wake it with the PS button.",
            )
            .size(12.0)
            .color(TEXT2),
        );

        caption(ui, "ACTIVITY");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Log lines also go to dualsense_mini.log beside the exe.")
                        .size(12.0)
                        .color(TEXT3),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Clear").clicked() {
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
                            for line in &self.logs {
                                ui.label(
                                    egui::RichText::new(line)
                                        .monospace()
                                        .size(11.0)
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
                    "DualSenseMini v{} - a small tray app for Sony DualSense (PS5) controllers.",
                    env!("CARGO_PKG_VERSION")
                ))
                .size(13.0)
                .color(TEXT1),
            );
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Everything stays on this PC: settings in config.json and logs beside the exe. Log lines only ever show the last 4 characters of a device id.",
                )
                .size(12.0)
                .color(TEXT2),
            );
            ui.add_space(6.0);
            if ui.button("Report an issue...").clicked() {
                self.show_report = true;
            }
            ui.label(
                egui::RichText::new(
                    "Opens a pre-filled GitHub issue with diagnostics attached - nothing is sent until you submit it there.",
                )
                .size(12.0)
                .color(TEXT3),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.hyperlink_to(
                    egui::RichText::new("Project page").size(12.0),
                    "https://github.com/Bonbrake/DualSenseMini",
                );
                ui.label(egui::RichText::new("-").size(12.0).color(TEXT3));
                ui.hyperlink_to(
                    egui::RichText::new("Download updates").size(12.0),
                    "https://github.com/Bonbrake/DualSenseMini/releases",
                );
                ui.label(egui::RichText::new("-").size(12.0).color(TEXT3));
                ui.hyperlink_to(
                    egui::RichText::new("Open issues").size(12.0),
                    "https://github.com/Bonbrake/DualSenseMini/issues",
                );
            });
        });

        if pending_reset {
            {
                let mut c = self.cfg.lock().unwrap();
                let autostart = c.autostart;
                *c = Config::default();
                c.autostart = autostart;
                c.save();
            }
            self.push_log("global settings reset to defaults".to_string());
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
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("dualsense_mini.log");
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                use std::io::Write;
                let _ = writeln!(f, "{line}");
            }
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
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn windows_version() -> String {
    #[repr(C)]
    struct OsVersionInfoExW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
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
        ctx.request_repaint_after(Duration::from_millis(16));

        if ctx.input(|i| i.viewport().close_requested()) {
            if self.quitting && !self.manager_done.load(Ordering::Relaxed) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else if self.quitting {
                // manager finished cleanup; let the close proceed
            } else if self.tray.is_some() {
                // Park in the tray; quit from the tray menu or the Quit
                // button so a title-bar close never powers pads off.
                self.push_log("close_requested: parking to tray".to_string());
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
        self.poll_tray(ctx);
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

        // One-time-per-pad low-battery heads-up (lowest battery step,
        // not charging) so a fading pad never dies mid-session silently.
        {
            let live: HashSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
            self.low_batt_warned.retain(|id| live.contains(id.as_str()));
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
                            Some(p) => format!("{p}%{}", if st.charging { " Charging" } else { "" }),
                            None => "Battery unknown".to_string(),
                        };
                        format!("{} · {}", e.label, batt)
                    })
                    .collect();
                format!("DualSenseMini — {}", parts.join(" · "))
            };
            if tip != self.last_tooltip {
                self.last_tooltip = tip.clone();
                if let Some(tray) = &self.tray {
                    let _ = tray._icon.set_tooltip(Some(&tip));
                }
            }
        }

        let vigem_ok = std::path::Path::new(VIGEMBUS_SYS).exists();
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
                            "ViGEmBus: Missing"
                        })
                        .size(11.0)
                        .color(if vigem_ok { TEXT2 } else { APP_RED }),
                    );
                });

                ui.add_space(18.0);
                ui.label(
                    egui::RichText::new("CONTROLLERS")
                        .size(12.0)
                        .strong()
                        .color(TEXT3),
                );
                ui.add_space(6.0);
                if entries.is_empty() {
                    ui.label(
                        egui::RichText::new("No controllers")
                            .size(13.0)
                            .color(TEXT3),
                    );
                    ui.label(
                        egui::RichText::new("Wake a pad with the PS button.")
                            .size(11.0)
                            .color(TEXT3),
                    );
                    ui.label(
                        egui::RichText::new("Or plug in USB-C.")
                            .size(11.0)
                            .color(TEXT3),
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
                        Some(p) => format!("{p}%"),
                        None => "Unknown".to_string(),
                    };
                    let sid = hid::short_id(&e.id).to_uppercase();
                    let sub = format!(
                        "{} · {} · {} · {:.0} Hz",
                        if e.bt { "Bluetooth" } else { "USB" },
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
                            Color32::from_rgb(61, 61, 64),
                        );
                    } else if resp.hovered() {
                        pnt.rect_filled(
                            rect,
                            egui::Rounding::same(6.0),
                            Color32::from_rgb(51, 51, 53),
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
                            Color32::from_rgb(30, 30, 30)
                        } else {
                            Color32::WHITE
                        },
                    );
                    let tx = rect.min.x + 44.0;
                    pnt.text(
                        egui::pos2(tx, rect.min.y + 13.0),
                        egui::Align2::LEFT_CENTER,
                        if e.bt { "DualSense BT" } else { "DualSense USB" },
                        egui::FontId::new(13.0, egui::FontFamily::Proportional),
                        if selected { TEXT1 } else { TEXT2 },
                    );
                    pnt.text(
                        egui::pos2(tx, rect.min.y + 31.0),
                        egui::Align2::LEFT_CENTER,
                        sub,
                        egui::FontId::new(11.0, egui::FontFamily::Proportional),
                        TEXT2,
                    );
                }

                ui.add_space(16.0);
                ui.label(
                    egui::RichText::new("SETTINGS")
                        .size(12.0)
                        .strong()
                        .color(TEXT3),
                );
                ui.add_space(6.0);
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
                            Color32::from_rgb(61, 61, 64),
                        );
                    } else if resp.hovered() {
                        pnt.rect_filled(
                            rect,
                            egui::Rounding::same(6.0),
                            Color32::from_rgb(51, 51, 53),
                        );
                    }
                    let tile = egui::Rect::from_min_size(
                        egui::pos2(rect.min.x + 8.0, rect.min.y + 9.0),
                        egui::vec2(28.0, 28.0),
                    );
                    pnt.rect_filled(tile, egui::Rounding::same(7.0), SEG_SEL);
                    pnt.text(
                        tile.center(),
                        egui::Align2::CENTER_CENTER,
                        "G",
                        egui::FontId::new(14.0, egui::FontFamily::Proportional),
                        Color32::WHITE,
                    );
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
                        "Forwarding · automation",
                        egui::FontId::new(11.0, egui::FontFamily::Proportional),
                        TEXT2,
                    );
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(if self.tray.is_some() {
                            "Close window parks to tray"
                        } else {
                            "Close window to quit"
                        })
                        .size(11.0)
                        .color(TEXT3),
                    );
                    if ui.button("Quit").clicked() {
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
            let (title, body) = self.report_payload(&entries);
            let issue_url = format!(
                "https://github.com/Bonbrake/DualSenseMini/issues/new?title={}&body={}",
                url_encode(&title),
                url_encode(&body)
            );
            let mut close_after = false;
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
                    ui.label("Describe the problem, then send it as a pre-filled GitHub issue. Diagnostics (version, Windows build, connections, recent log) are attached automatically - your settings file and full device ids are never included.");
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Title").size(12.0).color(TEXT3));
                    ui.text_edit_singleline(&mut self.report_title);
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("What happened?").size(12.0).color(TEXT3));
                    ui.add(
                        egui::TextEdit::multiline(&mut self.report_body)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY),
                    );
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
                                egui::RichText::new(body.clone())
                                    .monospace()
                                    .size(11.0)
                                    .color(TEXT2),
                            );
                        });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Open GitHub issue").clicked() {
                            ui.ctx().open_url(egui::OpenUrl {
                                url: issue_url.clone(),
                                new_tab: true,
                            });
                        }
                        if ui.button("Copy diagnostics").clicked() {
                            ui.ctx().copy_text(body.clone());
                        }
                        if ui.button("Close").clicked() {
                            close_after = true;
                        }
                    });
                });
            if close_after {
                self.show_report = false;
            }
        }

        // idle auto-disconnect
        let idle_min = self.cfg.lock().unwrap().idle_min;
        if idle_min > 0 {
            let live: HashSet<String> = entries.iter().map(|e| e.id.clone()).collect();
            self.sent_off.retain(|id, _| live.contains(id));
            for e in &entries {
                let idle_ms = hid::now_ms().saturating_sub(e.core.last_active_ms.load(Ordering::Relaxed));
                if idle_ms > (idle_min as u64) * 60_000 && !self.sent_off.contains_key(&e.id) {
                    self.sent_off.insert(e.id.clone(), Instant::now());
                    self.push_log(format!("idle {idle_min} min: powering off {}", hid::short_id(&e.id)));
                    let _ = self.cmd_tx.send(Cmd::PowerOff(e.id.clone()));
                }
            }
        }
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
    let _instance_mutex =
        unsafe { CreateMutexW(std::ptr::null_mut(), 0, mutex_name.as_ptr()) };
    let create_error = hid::last_error();
    if _instance_mutex.is_null() || create_error == 183 {
        return; // ERROR_ALREADY_EXISTS
    }
    let start_hidden = std::env::args().any(|a| a == "--tray");
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("PANIC: {info}");
        try_log_file(&msg);
        eprintln!("{msg}");
    }));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1240.0, 900.0])
            .with_min_inner_size([900.0, 640.0])
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icon-256.rgba").to_vec(),
                width: 256,
                height: 256,
            })
            .with_visible(!start_hidden),
        ..Default::default()
    };
    let _ = eframe::run_native(
        &format!("DualSenseMini v{}", env!("CARGO_PKG_VERSION")),
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    );
}