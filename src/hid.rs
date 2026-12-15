//! DualSense HID backend for Windows via raw Win32 FFI.
//!
//! SetupAPI + hid.dll are loaded dynamically; kernel32 is linked directly.
//! Report layouts follow the Linux kernel hid-playstation driver:
//! USB input 0x01 (64B), BT input 0x31 (78B full) / 0x01 (78B minimal),
//! USB output 0x02 (63B), BT output 0x31 (78B incl. CRC32 seed 0xA2).
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

type Handle = *mut c_void;
const INVALID_HANDLE_VALUE: Handle = -1isize as *mut c_void;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_READ: u32 = 0x1;
const FILE_SHARE_WRITE: u32 = 0x2;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const ERROR_IO_PENDING: u32 = 997;
const DIGCF_PRESENT: u32 = 0x02;
const DIGCF_DEVICEINTERFACE: u32 = 0x10;
const SONY_VID: u16 = 0x054C;
const DUALSENSE_PID: u16 = 0x0CE6;

const HID_GUID: [u8; 16] = [
    0xb2, 0x55, 0x1e, 0x4d, 0x6f, 0xf1, 0xcf, 0x11, 0x88, 0xcb, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30,
];
const BT_GUID: [u8; 16] = [
    0x24, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x80, 0x5f, 0x9b, 0x34, 0xfb,
];

#[repr(C)]
#[derive(Default)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: Handle,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        sec: *mut c_void,
        disp: u32,
        flags: u32,
        templ: *mut c_void,
    ) -> Handle;
    fn ReadFile(h: Handle, buf: *mut u8, len: u32, read: *mut u32, ovl: *mut Overlapped) -> i32;
    fn WriteFile(
        h: Handle,
        buf: *const u8,
        len: u32,
        written: *mut u32,
        ovl: *mut Overlapped,
    ) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn FreeLibrary(h: Handle) -> i32;
    fn CancelIoEx(h: Handle, ovl: *const c_void) -> i32;
    fn CreateEventW(attrs: *mut c_void, manual: i32, init: i32, name: *const u16) -> Handle;
    fn ResetEvent(h: Handle) -> i32;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    fn GetOverlappedResult(h: Handle, ovl: *const Overlapped, out: *mut u32, wait: i32) -> i32;
    fn GetLastError() -> u32;
    fn LoadLibraryW(name: *const u16) -> Handle;
    fn GetProcAddress(h: Handle, name: *const u8) -> *const c_void;
    fn DeviceIoControl(
        h: Handle,
        code: u32,
        in_buf: *const c_void,
        in_len: u32,
        out_buf: *mut c_void,
        out_len: u32,
        returned: *mut u32,
        ovl: *mut c_void,
    ) -> i32;
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn load_library(name: &str) -> Option<usize> {
    let w = wide(name);
    let h = unsafe { LoadLibraryW(w.as_ptr()) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        None
    } else {
        Some(h as usize)
    }
}

pub fn free_library(lib: usize) {
    unsafe {
        FreeLibrary(lib as Handle);
    }
}

pub fn get_proc(lib: usize, name: &str) -> Option<usize> {
    let mut bytes = name.as_bytes().to_vec();
    bytes.push(0);
    let p = unsafe { GetProcAddress(lib as Handle, bytes.as_ptr()) };
    if p.is_null() {
        None
    } else {
        Some(p as usize)
    }
}

pub fn transmute_fn<T: Copy>(addr: usize) -> T {
    unsafe { std::mem::transmute_copy(&addr) }
}

pub fn last_error() -> u32 {
    unsafe { GetLastError() }
}

fn start_instant() -> Instant {
    static S: OnceLock<Instant> = OnceLock::new();
    *S.get_or_init(Instant::now)
}

pub fn now_ms() -> u64 {
    start_instant().elapsed().as_millis() as u64
}

/// Player-LED masks for the split player-indicator report.
pub const PLAYER_LEDS_ON: u8 = 0x21;
pub const PLAYER_LEDS_OFF: u8 = 0x20;

/// Last-4 form of a device id (MAC/serial/path tail) for logs and labels,
/// so shared logs and screenshots never carry a full Bluetooth MAC.
pub(crate) fn short_id(id: &str) -> String {
    let tail: String = id.chars().rev().take(4).collect();
    tail.chars().rev().collect()
}

// ---------- SetupAPI ----------
#[repr(C)]
struct DeviceInterfaceData {
    cb_size: u32,
    guid: [u8; 16],
    flags: u32,
    reserved: usize,
}

#[repr(C)]
struct HidAttributes {
    size: u32,
    vendor_id: u16,
    product_id: u16,
    version_number: u16,
}

#[repr(C)]
struct HidCaps {
    usage: u16,
    usage_page: u16,
    input_len: u16,
    output_len: u16,
    feature_len: u16,
    reserved: [u16; 59],
}

impl Default for HidCaps {
    fn default() -> Self {
        Self {
            usage: 0,
            usage_page: 0,
            input_len: 0,
            output_len: 0,
            feature_len: 0,
            reserved: [0; 59],
        }
    }
}

type FnGetClassDevs = unsafe extern "system" fn(*const u8, *const u16, *mut c_void, u32) -> Handle;
type FnEnumInterfaces =
    unsafe extern "system" fn(Handle, *mut c_void, *const u8, u32, *mut c_void) -> i32;
type FnGetDetail =
    unsafe extern "system" fn(Handle, *mut c_void, *mut u16, u32, *mut u32, *mut c_void) -> i32;
type FnDestroy = unsafe extern "system" fn(Handle) -> i32;
type FnGetAttributes = unsafe extern "system" fn(Handle, *mut HidAttributes) -> i32;
type FnGetPreparsed = unsafe extern "system" fn(Handle, *mut Handle) -> i32;
type FnFreePreparsed = unsafe extern "system" fn(Handle) -> i32;
type FnGetCaps = unsafe extern "system" fn(*const c_void, *mut HidCaps) -> i32;
// HidD_GetFeature(handle, reportBuffer, reportBufferLength)
type FnGetFeature = unsafe extern "system" fn(Handle, *mut u8, u32) -> i32;
type FnGetSerial = unsafe extern "system" fn(Handle, *mut u16, u32) -> i32;
type FnBtDisconnect = unsafe extern "system" fn(*const BtSearchKey) -> i32;

struct SetupApi {
    get_class_devs: FnGetClassDevs,
    enum_interfaces: FnEnumInterfaces,
    get_detail: FnGetDetail,
    destroy: FnDestroy,
}

struct HidApi {
    get_attributes: FnGetAttributes,
    get_preparsed: FnGetPreparsed,
    free_preparsed: FnFreePreparsed,
    get_caps: FnGetCaps,
    get_feature: FnGetFeature,
    get_serial: FnGetSerial,
}

fn setup_api() -> &'static SetupApi {
    static API: OnceLock<SetupApi> = OnceLock::new();
    API.get_or_init(|| {
        let h = load_library("setupapi.dll").expect("setupapi.dll");
        SetupApi {
            get_class_devs: transmute_fn(
                get_proc(h, "SetupDiGetClassDevsW").expect("SetupDiGetClassDevsW"),
            ),
            enum_interfaces: transmute_fn(
                get_proc(h, "SetupDiEnumDeviceInterfaces").expect("SetupDiEnumDeviceInterfaces"),
            ),
            get_detail: transmute_fn(
                get_proc(h, "SetupDiGetDeviceInterfaceDetailW")
                    .expect("SetupDiGetDeviceInterfaceDetailW"),
            ),
            destroy: transmute_fn(
                get_proc(h, "SetupDiDestroyDeviceInfoList").expect("SetupDiDestroyDeviceInfoList"),
            ),
        }
    })
}

fn hid_api() -> &'static HidApi {
    static API: OnceLock<HidApi> = OnceLock::new();
    API.get_or_init(|| {
        let h = load_library("hid.dll").expect("hid.dll");
        HidApi {
            get_attributes: transmute_fn(
                get_proc(h, "HidD_GetAttributes").expect("HidD_GetAttributes"),
            ),
            get_preparsed: transmute_fn(
                get_proc(h, "HidD_GetPreparsedData").expect("HidD_GetPreparsedData"),
            ),
            free_preparsed: transmute_fn(
                get_proc(h, "HidD_FreePreparsedData").expect("HidD_FreePreparsedData"),
            ),
            get_caps: transmute_fn(get_proc(h, "HidP_GetCaps").expect("HidP_GetCaps")),
            get_feature: transmute_fn(get_proc(h, "HidD_GetFeature").expect("HidD_GetFeature")),
            get_serial: transmute_fn(
                get_proc(h, "HidD_GetSerialNumberString").expect("HidD_GetSerialNumberString"),
            ),
        }
    })
}

fn paths_for_guid(guid: &[u8; 16], flags: u32) -> Vec<String> {
    let api = setup_api();
    let devs = unsafe {
        (api.get_class_devs)(guid.as_ptr(), std::ptr::null(), std::ptr::null_mut(), flags)
    };
    if devs.is_null() || devs == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut idx: u32 = 0;
    loop {
        let mut data = DeviceInterfaceData {
            cb_size: std::mem::size_of::<DeviceInterfaceData>() as u32,
            guid: *guid,
            flags: 0,
            reserved: 0,
        };
        let ok = unsafe {
            (api.enum_interfaces)(
                devs,
                std::ptr::null_mut(),
                guid.as_ptr(),
                idx,
                &mut data as *mut _ as *mut c_void,
            )
        };
        if ok == 0 {
            break;
        }
        idx += 1;
        let mut need: u32 = 0;
        unsafe {
            (api.get_detail)(
                devs,
                &mut data as *mut _ as *mut c_void,
                std::ptr::null_mut(),
                0,
                &mut need,
                std::ptr::null_mut(),
            )
        };
        if need == 0 {
            continue;
        }
        let mut buf = vec![0u8; need as usize + 8];
        buf[0..4].copy_from_slice(&8u32.to_le_bytes());
        let ok2 = unsafe {
            (api.get_detail)(
                devs,
                &mut data as *mut _ as *mut c_void,
                buf.as_mut_ptr() as *mut u16,
                need,
                &mut need,
                std::ptr::null_mut(),
            )
        };
        if ok2 == 0 {
            continue;
        }
        let units: &[u16] = unsafe {
            std::slice::from_raw_parts(buf.as_ptr().add(4) as *const u16, (buf.len() - 4) / 2)
        };
        let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        let s = String::from_utf16_lossy(&units[..end]);
        if s.starts_with("\\\\?\\") {
            out.push(s);
        }
    }
    unsafe {
        (api.destroy)(devs);
    }
    out
}

pub(crate) fn enumerate_hid_paths() -> Vec<String> {
    // HID GUID without PRESENT catches USB pads (ghosts filtered later by a
    // successful open). Live Bluetooth DualSenses only appear under the BT
    // HID service GUID with PRESENT; HID-GUID enumeration misses them here.
    let mut seen: Vec<String> = Vec::new();
    for p in paths_for_guid(&HID_GUID, DIGCF_DEVICEINTERFACE) {
        if !seen.contains(&p) {
            seen.push(p);
        }
    }
    for p in paths_for_guid(&BT_GUID, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) {
        if !seen.contains(&p) {
            seen.push(p);
        }
    }
    seen
}

fn open_handle(path: &str, access: u32, overlapped: bool) -> Option<usize> {
    let w = wide(path);
    let flags = if overlapped { FILE_FLAG_OVERLAPPED } else { 0 };
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        None
    } else {
        Some(h as usize)
    }
}

fn attrs_caps(h: usize) -> Option<(HidAttributes, HidCaps)> {
    let api = hid_api();
    let mut attr = HidAttributes {
        size: std::mem::size_of::<HidAttributes>() as u32,
        vendor_id: 0,
        product_id: 0,
        version_number: 0,
    };
    if unsafe { (api.get_attributes)(h as Handle, &mut attr) } == 0 {
        return None;
    }
    let mut caps = HidCaps::default();
    let mut preparsed: Handle = std::ptr::null_mut();
    if unsafe { (api.get_preparsed)(h as Handle, &mut preparsed) } != 0 {
        let ok = unsafe { (api.get_caps)(preparsed, &mut caps) };
        unsafe {
            (api.free_preparsed)(preparsed);
        }
        if ok == 0 {
            return None;
        }
    } else {
        return None;
    }
    Some((attr, caps))
}

fn get_serial(h: usize) -> Option<String> {
    let api = hid_api();
    let mut buf = vec![0u16; 256];
    if unsafe { (api.get_serial)(h as Handle, buf.as_mut_ptr(), buf.len() as u32) } != 0 {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]);
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    } else {
        None
    }
}

fn parse_mac(path: &str) -> Option<String> {
    let up = path.to_uppercase();
    let end = up.find("_C00000000")?;
    if end < 12 {
        return None;
    }
    let mac = &up[end - 12..end];
    if mac.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(mac.to_string())
    } else {
        None
    }
}

/// Bluetooth address for disconnect calls. Pads first enumerated via
/// the HID GUID have no MAC in their path (parse_mac is None) and the
/// BT-GUID twin loses dedup, so recover the address from the serial:
/// over BT the DualSense serial number is the 12-hex address.
fn bt_mac(mac: &Option<String>, serial: Option<&str>, bt: bool) -> Option<String> {
    if let Some(m) = mac {
        return Some(m.clone());
    }
    if !bt {
        return None;
    }
    let hex: String = serial?.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() == 12 {
        Some(hex.to_uppercase())
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct DevInfo {
    pub path: String,
    vid: u16,
    pid: u16,
    usage_page: u16,
    pub(crate) usage: u16,
    pub in_len: u16,
    out_len: u16,
    feat_len: u16,
    pub mac: Option<String>,
    pub serial: Option<String>,
    pub bt: bool,
}

fn inspect_path(path: &str) -> Option<DevInfo> {
    let h = open_handle(path, GENERIC_READ | GENERIC_WRITE, false)?;
    let (attr, caps) = match attrs_caps(h) {
        Some(v) => v,
        None => {
            unsafe {
                CloseHandle(h as Handle);
            }
            return None;
        }
    };
    let serial = get_serial(h);
    unsafe {
        CloseHandle(h as Handle);
    }
    Some(DevInfo {
        path: path.to_string(),
        vid: attr.vendor_id,
        pid: attr.product_id,
        usage_page: caps.usage_page,
        usage: caps.usage,
        in_len: caps.input_len,
        out_len: caps.output_len,
        feat_len: caps.feature_len,
        mac: parse_mac(path),
        serial,
        bt: path.to_uppercase().contains("BTHENUM") || path.to_uppercase().contains("00001124"),
    })
}

/// Build a synthetic full-report state for `--demo` mode.
#[allow(clippy::too_many_arguments)]
pub(crate) fn demo_state(
    lx: u8,
    ly: u8,
    rx: u8,
    ry: u8,
    l2: u8,
    r2: u8,
    hat: Option<u8>,
    buttons: u32,
    touch: Option<(u16, u16)>,
    gyro: [i16; 3],
    accel: [i16; 3],
    seq: u8,
) -> InputState {
    InputState {
        lx,
        ly,
        rx,
        ry,
        l2,
        r2,
        hat,
        buttons,
        touch,
        gyro,
        accel,
        seq,
        battery_pct: Some(85),
        charging: false,
        fmt: "bt-full",
    }
}

/// Inspect one path and keep it only if it is a DualSense gamepad
/// collection. Shared by the scan loop for previously-unseen paths.
pub(crate) fn inspect_dualsense_path(path: &str) -> Option<DevInfo> {
    let info = inspect_path(path)?;
    if info.vid == SONY_VID
        && info.pid == DUALSENSE_PID
        && info.usage_page == 0x01
        && (info.usage == 0x04 || info.usage == 0x05)
    {
        Some(info)
    } else {
        None
    }
}

// ---------- input report ----------
pub const BUTTON_NAMES: &[(&str, u32)] = &[
    ("SQUARE", B_SQUARE),
    ("CROSS", B_CROSS),
    ("CIRCLE", B_CIRCLE),
    ("TRIANGLE", B_TRIANGLE),
    ("L1", B_L1),
    ("R1", B_R1),
    ("L2", B_L2D),
    ("R2", B_R2D),
    ("CREATE", B_CREATE),
    ("OPTIONS", B_OPTIONS),
    ("L3", B_L3),
    ("R3", B_R3),
    ("PS", B_PS),
    ("TOUCHPAD", B_TOUCHPAD),
    ("MIC", B_MIC),
];

pub const B_SQUARE: u32 = 1 << 0;
pub const B_CROSS: u32 = 1 << 1;
pub const B_CIRCLE: u32 = 1 << 2;
pub const B_TRIANGLE: u32 = 1 << 3;
pub const B_L1: u32 = 1 << 4;
pub const B_R1: u32 = 1 << 5;
const B_L2D: u32 = 1 << 6;
const B_R2D: u32 = 1 << 7;
pub const B_CREATE: u32 = 1 << 8;
pub const B_OPTIONS: u32 = 1 << 9;
pub const B_L3: u32 = 1 << 10;
pub const B_R3: u32 = 1 << 11;
pub const B_PS: u32 = 1 << 12;
const B_TOUCHPAD: u32 = 1 << 13;
const B_MIC: u32 = 1 << 14;

#[derive(Debug, Clone)]
pub struct InputState {
    pub lx: u8,
    pub ly: u8,
    pub rx: u8,
    pub ry: u8,
    pub l2: u8,
    pub r2: u8,
    pub hat: Option<u8>, // 0=N 1=NE 2=E 3=SE 4=S 5=SW 6=W 7=NW
    buttons: u32,
    pub gyro: [i16; 3],
    pub accel: [i16; 3],
    pub touch: Option<(u16, u16)>,
    pub battery_pct: Option<u8>,
    pub charging: bool,
    pub seq: u8,
    pub fmt: &'static str,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            lx: 128,
            ly: 128,
            rx: 128,
            ry: 128,
            l2: 0,
            r2: 0,
            hat: None,
            buttons: 0,
            gyro: [0; 3],
            accel: [0; 3],
            touch: None,
            battery_pct: None,
            charging: false,
            seq: 0,
            fmt: "",
        }
    }
}

impl InputState {
    fn is_active(&self) -> bool {
        if self.buttons != 0 || self.touch.is_some() || self.hat.is_some() {
            return true;
        }
        if self.l2 > 12 || self.r2 > 12 {
            return true;
        }
        [self.lx, self.ly, self.rx, self.ry]
            .iter()
            .any(|&v| (v as i32 - 128).abs() > 32)
    }
    pub fn pressed(&self, bit: u32) -> bool {
        self.buttons & bit != 0
    }
}

fn i16le(d: &[u8], o: usize) -> i16 {
    i16::from_le_bytes([d[o], d[o + 1]])
}

fn decode_buttons(b0: u8, b1: u8, b2: u8) -> (Option<u8>, u32) {
    let hatv = b0 & 0x0F;
    let hat = if hatv <= 7 { Some(hatv) } else { None };
    let mut m: u32 = 0;
    if b0 & 0x10 != 0 {
        m |= B_SQUARE;
    }
    if b0 & 0x20 != 0 {
        m |= B_CROSS;
    }
    if b0 & 0x40 != 0 {
        m |= B_CIRCLE;
    }
    if b0 & 0x80 != 0 {
        m |= B_TRIANGLE;
    }
    if b1 & 0x01 != 0 {
        m |= B_L1;
    }
    if b1 & 0x02 != 0 {
        m |= B_R1;
    }
    if b1 & 0x04 != 0 {
        m |= B_L2D;
    }
    if b1 & 0x08 != 0 {
        m |= B_R2D;
    }
    if b1 & 0x10 != 0 {
        m |= B_CREATE;
    }
    if b1 & 0x20 != 0 {
        m |= B_OPTIONS;
    }
    if b1 & 0x40 != 0 {
        m |= B_L3;
    }
    if b1 & 0x80 != 0 {
        m |= B_R3;
    }
    if b2 & 0x01 != 0 {
        m |= B_PS;
    }
    if b2 & 0x02 != 0 {
        m |= B_TOUCHPAD;
    }
    if b2 & 0x04 != 0 {
        m |= B_MIC;
    }
    (hat, m)
}

fn parse_report(data: &[u8]) -> InputState {
    let mut st = InputState::default();
    if data.is_empty() {
        return st;
    }
    let rid = data[0];
    let n = data.len();

    let b: usize = if rid == 0x31 && n >= 78 {
        st.fmt = "bt-full";
        2
    } else if rid == 0x01 && n >= 78 {
        st.fmt = "bt-min";
        st.lx = data[1];
        st.ly = data[2];
        st.rx = data[3];
        st.ry = data[4];
        st.l2 = data[8];
        st.r2 = data[9];
        let (hat, m) = decode_buttons(data[5], data[6], data[7]);
        st.hat = hat;
        st.buttons = m;
        return st;
    } else if rid == 0x01 && n >= 11 {
        st.fmt = "usb";
        1
    } else {
        st.fmt = "unknown";
        return st;
    };
    st.lx = data[b];
    st.ly = data[b + 1];
    st.rx = data[b + 2];
    st.ry = data[b + 3];
    st.l2 = data[b + 4];
    st.r2 = data[b + 5];
    let (hat, m) = decode_buttons(data[b + 7], data[b + 8], data[b + 9]);
    st.hat = hat;
    st.buttons = m;
    if n >= b + 27 {
        st.gyro = [
            i16le(data, b + 15),
            i16le(data, b + 17),
            i16le(data, b + 19),
        ];
        st.accel = [
            i16le(data, b + 21),
            i16le(data, b + 23),
            i16le(data, b + 25),
        ];
    }
    for i in 0..4 {
        let o = b + 32 + i * 4;
        if o + 3 >= n {
            break;
        }
        let contact = data[o];
        if contact & 0x80 == 0 {
            let x = data[o + 1] as u16 | (((data[o + 2] & 0x0F) as u16) << 8);
            let y = ((data[o + 2] >> 4) as u16) | ((data[o + 3] as u16) << 4);
            if (x > 0 || y > 0) && x < 1920 && y < 943 {
                st.touch = Some((x, y));
                break;
            }
        }
    }
    if n > b + 52 {
        // Kernel status: high nibble 0=discharging, 1=charging, 2=full.
        let status0 = data[b + 52];
        let level = (status0 & 0x0F).min(9);
        match status0 >> 4 {
            0 => st.battery_pct = Some(level * 10 + 5),
            1 => {
                st.battery_pct = Some(level * 10 + 5);
                st.charging = true;
            }
            2 => {
                st.battery_pct = Some(100);
                st.charging = true;
            }
            _ => {}
        }
    }
    st.seq = data[b + 6];
    st
}

// ---------- output report ----------
const FLAG0_COMPAT_VIB: u8 = 0x01;
const FLAG0_HAPTICS_SELECT: u8 = 0x02;
const FLAG1_LIGHTBAR: u8 = 0x04;
const FLAG1_PLAYER_INDICATOR: u8 = 0x10;
const FLAG2_LIGHTBAR_SETUP: u8 = 0x02;
const LIGHTBAR_SETUP_LIGHT_OUT: u8 = 0x02;

fn build_output_common(
    motor_left: u8,
    motor_right: u8,
    led_brightness_pct: u32,
    rgb: (u8, u8, u8),
) -> [u8; 47] {
    // Kernel-style: zeroed block, set only the valid bits for fields sent
    // in this report. Brightness is done by scaling RGB (kernel never
    // writes the led_brightness byte), so it stays 0.
    let mut c = [0u8; 47];
    let pct = led_brightness_pct.min(100);
    if motor_left > 0 || motor_right > 0 {
        c[0] = FLAG0_COMPAT_VIB | FLAG0_HAPTICS_SELECT;
        c[2] = motor_right;
        c[3] = motor_left;
    }
    // Proven minimal format: lightbar bit only, mask byte stays 0.
    // Player LEDs go out as their own report (send_player_leds) so a
    // rejected player report can never take the light bar down with it.
    c[1] = FLAG1_LIGHTBAR;
    c[43] = 0;
    c[44] = ((rgb.0 as u32 * pct) / 100) as u8;
    c[45] = ((rgb.1 as u32 * pct) / 100) as u8;
    c[46] = ((rgb.2 as u32 * pct) / 100) as u8;
    c
}

fn bt_crc32(data: &[u8]) -> u32 {
    // Kernel hid-playstation: crc32_le(0xFFFFFFFF, &[0xA2]) then
    // ~crc32_le(crc, data). Linux crc32_le is raw reflected CRC.
    fn raw(mut crc: u32, data: &[u8]) -> u32 {
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB88320u32 & (0u32.wrapping_sub(crc & 1)));
            }
        }
        crc
    }
    !raw(raw(0xFFFF_FFFF, &[0xA2]), data)
}

fn build_output_report(bt: bool, seq: u8, common: &[u8; 47]) -> Vec<u8> {
    if bt {
        let mut buf = vec![0u8; 78];
        buf[0] = 0x31;
        buf[1] = (seq & 0x0F) << 4;
        buf[2] = 0x10;
        buf[3..50].copy_from_slice(common);
        let crc = bt_crc32(&buf[..74]);
        buf[74..78].copy_from_slice(&crc.to_le_bytes());
        buf
    } else {
        let mut buf = vec![0u8; 63];
        buf[0] = 0x02;
        buf[1..48].copy_from_slice(common);
        buf
    }
}

#[repr(C)]
struct BtSearchKey {
    size: u32,
    issue_inquiry: i32,
    return_authenticated: i32,
    addr: u64,
}

fn bt_disconnect_fn() -> Option<FnBtDisconnect> {
    static F: OnceLock<Option<FnBtDisconnect>> = OnceLock::new();
    *F.get_or_init(|| {
        let h = load_library("bluetoothapis.dll")?;
        let addr = get_proc(h, "BluetoothDisconnectDevice")?;
        Some(transmute_fn(addr))
    })
}

fn bluetooth_disconnect(mac_hex: &str) -> (bool, u32) {
    let Some(f) = bt_disconnect_fn() else {
        return (false, last_error());
    };
    let Ok(addr) = u64::from_str_radix(mac_hex, 16) else {
        return (false, 0);
    };
    let key = BtSearchKey {
        size: std::mem::size_of::<BtSearchKey>() as u32,
        issue_inquiry: 0,
        return_authenticated: 0,
        addr,
    };
    // Returns ERROR_SUCCESS (0) on success.
    let rc = unsafe { f(&key) };
    (rc == 0, rc as u32)
}

type FnBtSetService = unsafe extern "system" fn(*const BtSearchKey, *const u8, i32) -> i32;

fn bt_set_service_fn() -> Option<FnBtSetService> {
    static F: OnceLock<Option<FnBtSetService>> = OnceLock::new();
    *F.get_or_init(|| {
        let h = load_library("bluetoothapis.dll")?;
        let addr = get_proc(h, "BluetoothSetServiceState")?;
        Some(transmute_fn(addr))
    })
}

/// Enable/disable a Bluetooth service on a paired device. Disabling the
/// HIDP service ({00001124-...}) drops the HID link; the pad powers down.
fn bluetooth_set_service_state(mac_hex: &str, enable: bool) -> (bool, u32) {
    let Some(f) = bt_set_service_fn() else {
        return (false, last_error());
    };
    let Ok(addr) = u64::from_str_radix(mac_hex, 16) else {
        return (false, 0);
    };
    let key = BtSearchKey {
        size: std::mem::size_of::<BtSearchKey>() as u32,
        issue_inquiry: 0,
        return_authenticated: 0,
        addr,
    };
    // Returns ERROR_SUCCESS (0) on success, unlike the BOOL APIs.
    let rc = unsafe { f(&key, BT_GUID.as_ptr(), if enable { 1 } else { 0 }) };
    (rc == 0, rc as u32)
}

type FnFindFirstRadio = unsafe extern "system" fn(*const u32, *mut usize) -> usize;
type FnFindRadioClose = unsafe extern "system" fn(usize) -> i32;

fn bt_radio_fns() -> Option<(FnFindFirstRadio, FnFindRadioClose)> {
    static F: OnceLock<Option<(FnFindFirstRadio, FnFindRadioClose)>> = OnceLock::new();
    *F.get_or_init(|| {
        let h = load_library("bluetoothapis.dll")?;
        Some((
            transmute_fn(get_proc(h, "BluetoothFindFirstRadio")?),
            transmute_fn(get_proc(h, "BluetoothFindRadioClose")?),
        ))
    })
}

/// Force-disconnect a classic-BT device via IOCTL_BTH_DISCONNECT_DEVICE.
/// The legacy BluetoothDisconnectDevice/SetServiceState APIs fail on this
/// Win11 TP-Link stack (ERROR_INVALID_HANDLE / ERROR_BAD_CONFIGURATION);
/// the radio IOCTL drops the link and the pad powers down. Verified live.
fn bluetooth_ioctl_disconnect(mac_hex: &str) -> (bool, u32) {
    let Some((find_first, find_close)) = bt_radio_fns() else {
        return (false, last_error());
    };
    let Ok(addr) = u64::from_str_radix(mac_hex, 16) else {
        return (false, 0);
    };
    let params_size: u32 = 4;
    let mut radio: usize = 0;
    let find_handle = unsafe { find_first(&params_size, &mut radio) };
    if find_handle == 0 || radio == 0 {
        let err = last_error();
        unsafe {
            if radio != 0 {
                CloseHandle(radio as Handle);
            }
            if find_handle != 0 {
                find_close(find_handle);
            }
        }
        return (false, err);
    }
    let in_buf = addr.to_le_bytes();
    let mut returned: u32 = 0;
    let ioctl_ok = unsafe {
        DeviceIoControl(
            radio as Handle,
            0x0041_000C,
            in_buf.as_ptr() as *const c_void,
            8,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    let err = if ioctl_ok != 0 { 0 } else { last_error() };
    unsafe {
        CloseHandle(radio as Handle);
        find_close(find_handle);
    }
    (ioctl_ok != 0, err)
}

// ---------- live device ----------
type StateCallback = Arc<dyn Fn(&InputState) + Send + Sync>;

pub struct DualSenseHid {
    pub info: DevInfo,
    dev_id: String,
    read_h: Mutex<Option<usize>>,
    write_h: Mutex<Option<usize>>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    state: Arc<Mutex<InputState>>,
    hz_milli: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    pub last_active_ms: Arc<AtomicU64>,
    write_lock: Mutex<()>,
    seq: Mutex<u8>,
    bufsize: usize,
    log: Arc<dyn Fn(String) + Send + Sync>,
    write_reported: AtomicU8,
    write_evt: Mutex<Option<usize>>,
    closed: AtomicBool,
    closing: AtomicBool,
}

/// Ensures the reader event handle is closed and `alive` is cleared on
/// every exit path, including panic unwinds through the loop.
struct ReaderCleanup {
    alive: Arc<AtomicBool>,
    evt: usize,
}

impl Drop for ReaderCleanup {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        if self.evt != 0 {
            unsafe {
                CloseHandle(self.evt as Handle);
            }
        }
    }
}

impl DualSenseHid {
    /// Fake device used by `--demo` mode: no handles, synthetic state
    /// feeds the exact same UI paths as a real pad.
    pub(crate) fn demo_core() -> Arc<Self> {
        Arc::new(Self {
            info: DevInfo {
                path: "demo".to_string(),
                vid: SONY_VID,
                pid: DUALSENSE_PID,
                usage_page: 0x01,
                usage: 0x05,
                in_len: 78,
                out_len: 63,
                feat_len: 0,
                mac: None,
                serial: None,
                bt: true,
            },
            dev_id: "demo".to_string(),
            read_h: Mutex::new(None),
            write_h: Mutex::new(None),
            stop: Arc::new(AtomicBool::new(false)),
            thread: Mutex::new(None),
            state: Arc::new(Mutex::new(InputState::default())),
            hz_milli: Arc::new(AtomicU64::new(20_000)),
            alive: Arc::new(AtomicBool::new(true)),
            last_active_ms: Arc::new(AtomicU64::new(now_ms())),
            write_lock: Mutex::new(()),
            seq: Mutex::new(0),
            bufsize: 78,
            log: Arc::new(|_| {}),
            write_reported: AtomicU8::new(1),
            write_evt: Mutex::new(None),
            closed: AtomicBool::new(false),
            closing: AtomicBool::new(false),
        })
    }

    pub(crate) fn set_demo_state(&self, st: &InputState) {
        *self.state.lock().unwrap() = st.clone();
        self.last_active_ms.store(now_ms(), Ordering::Relaxed);
    }

    pub fn dev_id_of(info: &DevInfo) -> String {
        info.mac
            .clone()
            .or_else(|| info.serial.clone())
            .unwrap_or_else(|| info.path.clone())
    }

    pub fn open(
        info: DevInfo,
        on_state: Option<StateCallback>,
        log: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Result<Arc<Self>, String> {
        let bt = info.bt;
        let dev_id = Self::dev_id_of(&info);
        // 78 covers BT full reports even if caps/path classify the pad
        // as USB; ReadFile returns the real byte count for USB anyway.
        let bufsize = std::cmp::max(info.in_len as usize, 78);
        let read_h = open_handle(&info.path, GENERIC_READ | GENERIC_WRITE, true)
            .ok_or_else(|| format!("CreateFile(read) failed err={}", last_error()))?;
        let write_h = open_handle(&info.path, GENERIC_WRITE, false);
        if write_h.is_none() {
            log("write handle unavailable; LED/rumble output disabled".to_string());
        }
        let dev = Arc::new(Self {
            info,
            dev_id: dev_id.clone(),
            read_h: Mutex::new(Some(read_h)),
            write_h: Mutex::new(write_h),
            stop: Arc::new(AtomicBool::new(false)),
            thread: Mutex::new(None),
            state: Arc::new(Mutex::new(InputState::default())),
            hz_milli: Arc::new(AtomicU64::new(0)),
            alive: Arc::new(AtomicBool::new(true)),
            last_active_ms: Arc::new(AtomicU64::new(now_ms())),
            write_lock: Mutex::new(()),
            seq: Mutex::new(0),
            bufsize,
            log: log.clone(),
            write_reported: AtomicU8::new(0),
            write_evt: Mutex::new(None),
            closed: AtomicBool::new(false),
            closing: AtomicBool::new(false),
        });
        if bt {
            dev.upgrade_bt_stream(&log);
        }
        dev.send_setup_pulse();
        let dev2 = dev.clone();
        let handle = std::thread::Builder::new()
            .name(format!("ds-read-{}", short_id(&dev_id)))
            .spawn(move || dev2.reader_loop(on_state, log))
            .map_err(|e| e.to_string())?;
        *dev.thread.lock().unwrap() = Some(handle);
        Ok(dev)
    }

    fn upgrade_bt_stream(&self, log: &Arc<dyn Fn(String) + Send + Sync>) {
        let api = hid_api();
        let Some(h) = open_handle(&self.info.path, GENERIC_READ | GENERIC_WRITE, false) else {
            log("feature upgrade: temp handle open failed".to_string());
            return;
        };
        // Windows validates the buffer length against the caps feature
        // length; the kernel's 0x05 calibration report is 41 bytes (+1
        // for the report id byte). Try each distinct size once and record
        // the Win32 error so a mismatch is diagnosable from the log.
        let feat_len = self.info.feat_len as usize;
        let mut sizes = Vec::new();
        for s in [feat_len, 42usize, 41] {
            if s > 0 && !sizes.contains(&s) {
                sizes.push(s);
            }
        }
        for fsz in sizes {
            let mut buf = vec![0u8; fsz];
            buf[0] = 0x05;
            let ok = unsafe { (api.get_feature)(h as Handle, buf.as_mut_ptr(), fsz as u32) };
            let err = if ok != 0 { 0 } else { last_error() };
            log(format!(
                "feature 0x05 (BT full-report upgrade, usage=0x{:02X} feat_len={feat_len} buf={fsz}) ok={} err={err}",
                self.info.usage,
                ok != 0
            ));
            if ok != 0 {
                break;
            }
        }
        unsafe {
            CloseHandle(h as Handle);
        }
    }

    fn reader_loop(
        self: Arc<Self>,
        on_state: Option<StateCallback>,
        log: Arc<dyn Fn(String) + Send + Sync>,
    ) {
        let rh = match *self.read_h.lock().unwrap() {
            Some(h) => h,
            None => {
                self.alive.store(false, Ordering::Relaxed);
                return;
            }
        } as Handle;
        let evt = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
        if evt.is_null() || evt == INVALID_HANDLE_VALUE {
            log("CreateEvent failed".to_string());
            self.alive.store(false, Ordering::Relaxed);
            return;
        }
        let _cleanup = ReaderCleanup {
            alive: self.alive.clone(),
            evt: evt as usize,
        };
        let mut buf = vec![0u8; self.bufsize];
        let mut win_start = Instant::now();
        let mut win_count: u64 = 0;
        let mut stop_err: u32 = 0;
        let mut gor_logged = false;
        let mut cb_panic_logged = false;
        'outer: while !self.stop.load(Ordering::Relaxed) {
            unsafe {
                ResetEvent(evt);
            }
            let mut ovl = Overlapped {
                event: evt,
                ..Default::default()
            };
            let r = unsafe {
                ReadFile(
                    rh,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    std::ptr::null_mut(),
                    &mut ovl,
                )
            };

            let nre: usize = if r != 0 {
                // Synchronous completion: recover the actual byte count
                // instead of assuming the whole buffer was filled.
                let mut readn: u32 = 0;
                if unsafe { GetOverlappedResult(rh, &ovl, &mut readn, 0) } != 0 {
                    readn as usize
                } else {
                    if !gor_logged {
                        gor_logged = true;
                        let e = last_error();
                        log(format!("sync read count failed err={e} (skipping report)"));
                    }
                    0 // unknown count: skip rather than parse a stale buffer
                }
            } else {
                let pending_err = last_error();
                if pending_err != ERROR_IO_PENDING {
                    stop_err = pending_err;
                    break;
                }
                loop {
                    if self.stop.load(Ordering::Relaxed) {
                        // Cancel and reap the pending read before leaving,
                        // so the buffer/event cannot be freed under it.
                        unsafe {
                            CancelIoEx(rh, &ovl as *const Overlapped as *const c_void);
                            let mut n: u32 = 0;
                            let _ = GetOverlappedResult(rh, &ovl, &mut n, 1);
                        }
                        break 'outer;
                    }
                    if unsafe { WaitForSingleObject(evt, 500) } == 0 {
                        break;
                    }
                }
                let mut readn: u32 = 0;
                if unsafe { GetOverlappedResult(rh, &ovl, &mut readn, 0) } == 0 {
                    if !gor_logged {
                        gor_logged = true;
                        let e = last_error();
                        log(format!("pending read failed err={e} (retrying)"));
                    }
                    // Reap before leaving so ovl/buf are never freed under
                    // a read the kernel may still own.
                    unsafe {
                        CancelIoEx(rh, &ovl as *const Overlapped as *const c_void);
                        let mut n: u32 = 0;
                        let _ = GetOverlappedResult(rh, &ovl, &mut n, 1);
                    }
                    if self.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    continue;
                }
                readn as usize
            };
            if nre == 0 || nre > buf.len() {
                continue;
            }
            let st = parse_report(&buf[..nre]);
            if st.fmt == "unknown" {
                continue;
            }
            {
                let mut s = self.state.lock().unwrap();
                *s = st.clone();
            }
            if st.is_active() {
                self.last_active_ms.store(now_ms(), Ordering::Relaxed);
            }
            win_count += 1;
            let now = Instant::now();
            if now.duration_since(win_start) >= Duration::from_millis(500) {
                let hz = win_count as f64 / now.duration_since(win_start).as_secs_f64();
                self.hz_milli.store((hz * 1000.0) as u64, Ordering::Relaxed);
                win_start = now;
                win_count = 0;
            }
            if let Some(cb) = &on_state {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(&st))).is_err()
                    && !cb_panic_logged
                {
                    cb_panic_logged = true;
                    log(
                        "input callback panicked (forwarding/output may be interrupted)"
                            .to_string(),
                    );
                }
            }
        }
        log(format!(
            "reader stopped for {} err={stop_err}",
            short_id(&self.dev_id)
        ));
        // _cleanup drops here: closes the event and clears alive.
    }

    pub fn snapshot_state(&self) -> InputState {
        self.state.lock().unwrap().clone()
    }

    pub fn hz(&self) -> f64 {
        self.hz_milli.load(Ordering::Relaxed) as f64 / 1000.0
    }

    pub fn send_output(
        &self,
        motor_left: u8,
        motor_right: u8,
        led_pct: u32,
        rgb: (u8, u8, u8),
    ) -> bool {
        let common = build_output_common(motor_left, motor_right, led_pct, rgb);
        self.send_common(&common)
    }

    pub fn send_player_leds(&self, mask: u8) -> bool {
        let mut c = [0u8; 47];
        c[1] = FLAG1_PLAYER_INDICATOR;
        c[43] = mask & 0x3F;
        self.send_common(&c)
    }

    fn send_setup_pulse(&self) {
        // Kernel sends this once at probe: lightbar setup = fade out.
        let mut c = [0u8; 47];
        c[38] = FLAG2_LIGHTBAR_SETUP;
        c[41] = LIGHTBAR_SETUP_LIGHT_OUT;
        let _ = self.send_common(&c);
    }

    fn send_common(&self, common: &[u8; 47]) -> bool {
        let seq = {
            let mut s = self.seq.lock().unwrap();
            let v = *s;
            *s = (*s + 1) & 0x0F;
            v
        };
        let report = build_output_report(self.info.bt, seq, common);
        let out_len = if self.info.bt {
            report.len()
        } else {
            (self.info.out_len as usize).max(report.len())
        };
        let mut buf = vec![0u8; out_len];
        buf[..report.len()].copy_from_slice(&report);
        let _guard = self.write_lock.lock().unwrap();
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        if let Some(wh) = *self.write_h.lock().unwrap() {
            let mut written: u32 = 0;
            let ok = unsafe {
                WriteFile(
                    wh as Handle,
                    buf.as_ptr(),
                    buf.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok != 0 && written as usize >= report.len() {
                self.report_write_result(true, "write-handle");
                return true;
            }
        }
        let rh = match *self.read_h.lock().unwrap() {
            Some(h) => h,
            None => {
                self.report_write_result(false, "no-read-handle");
                return false;
            }
        };
        let evt = {
            let mut g = self.write_evt.lock().unwrap();
            if g.is_none() {
                let e = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
                if e.is_null() || e == INVALID_HANDLE_VALUE {
                    self.report_write_result(false, "create-event");
                    return false;
                }
                *g = Some(e as usize);
            }
            g.unwrap()
        } as Handle;
        unsafe {
            ResetEvent(evt);
        }
        let mut ovl = Overlapped {
            event: evt,
            ..Default::default()
        };
        let mut written2: u32 = 0;
        let r = unsafe {
            WriteFile(
                rh as Handle,
                buf.as_ptr(),
                buf.len() as u32,
                &mut written2,
                &mut ovl,
            )
        };
        let complete = if r != 0 {
            written2 as usize >= report.len()
        } else if last_error() == ERROR_IO_PENDING {
            if unsafe { WaitForSingleObject(evt, 100) } != 0 {
                // Reap the pending write before buf/ovl are freed.
                unsafe {
                    CancelIoEx(rh as Handle, &ovl as *const Overlapped as *const c_void);
                    let mut n: u32 = 0;
                    let _ = GetOverlappedResult(rh as Handle, &ovl, &mut n, 1);
                }
                false
            } else {
                let mut n: u32 = 0;
                let gr = unsafe { GetOverlappedResult(rh as Handle, &ovl, &mut n, 0) };
                gr != 0 && n as usize >= report.len()
            }
        } else {
            false
        };
        self.report_write_result(complete, "read-handle-overlapped");
        complete
    }

    fn report_write_result(&self, ok: bool, path: &str) {
        // Edge-triggered: log only on ok<->fail transitions (0=unreported,
        // 1=ok, 2=fail), so a later failure after an early success - and
        // recovery after a failure - are both visible exactly once.
        let new = if ok { 1 } else { 2 };
        if self.write_reported.swap(new, Ordering::Relaxed) != new {
            if ok {
                (self.log)(format!("output write ok via {path}"));
            } else {
                (self.log)("output write failed on both paths".to_string());
            }
        }
    }

    pub fn power_off(&self) -> bool {
        let _ = self.send_output(0, 0, 0, (0, 0, 0));
        let _ = self.send_player_leds(PLAYER_LEDS_OFF);
        let mac = bt_mac(&self.info.mac, self.info.serial.as_deref(), self.info.bt);
        // Disconnect the BT link before closing the HID handles.
        let disconnected = match &mac {
            Some(mac) => {
                let (ok, err) = bluetooth_ioctl_disconnect(mac);
                (self.log)(format!(
                    "power off {}: ioctl_disconnect ok={ok} err={err}",
                    short_id(mac)
                ));
                if ok {
                    true
                } else {
                    let (a, a_err) = bluetooth_disconnect(mac);
                    if a {
                        // Disconnect succeeded: leave the HID service
                        // enabled (disabling it is a persistent side effect).
                        (self.log)(format!(
                            "power off {}: bt_disconnect ok={a} err={a_err} (service left enabled)",
                            short_id(mac)
                        ));
                        true
                    } else {
                        let (b, b_err) = bluetooth_set_service_state(mac, false);
                        (self.log)(format!(
                            "power off {}: bt_disconnect ok={a} err={a_err}, set_service_off ok={b} err={b_err}",
                            short_id(mac)
                        ));
                        b
                    }
                }
            }
            None => {
                (self.log)(format!(
                    "power off {}: no Bluetooth address available - pad stays on",
                    short_id(&self.dev_id)
                ));
                false
            }
        };
        self.close();
        disconnected
    }

    pub fn close(&self) {
        // Single-claim: concurrent closers (manager + Drop) must not
        // race handle teardown; later calls are no-ops. The drain
        // barrier waits for any in-flight send_common to finish before
        // handles are closed underneath it (not held across the join).
        if self.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        self.closed.store(true, Ordering::Relaxed);
        {
            let _g = self.write_lock.lock().unwrap();
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = *self.read_h.lock().unwrap() {
            unsafe {
                CancelIoEx(h as Handle, std::ptr::null());
            }
        }
        if let Some(t) = self.thread.lock().unwrap().take() {
            // Drop can run on the reader thread itself; never join self.
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
        if let Some(h) = self.read_h.lock().unwrap().take() {
            unsafe {
                CloseHandle(h as Handle);
            }
        }
        if let Some(h) = self.write_h.lock().unwrap().take() {
            unsafe {
                CloseHandle(h as Handle);
            }
        }
        if let Some(h) = self.write_evt.lock().unwrap().take() {
            unsafe {
                CloseHandle(h as Handle);
            }
        }
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }
}

impl Drop for DualSenseHid {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::{bt_mac, parse_mac};

    #[test]
    fn bt_mac_prefers_path_mac() {
        let mac = Some("48188D6928F6".to_string());
        assert_eq!(
            bt_mac(&mac, Some("24a6faf8c3af"), true).as_deref(),
            Some("48188D6928F6")
        );
    }

    #[test]
    fn bt_mac_falls_back_to_serial() {
        // HID-GUID enumeration: no MAC in path, serial is the address.
        assert_eq!(
            bt_mac(&None, Some("48188d6928f6"), true).as_deref(),
            Some("48188D6928F6")
        );
    }

    #[test]
    fn bt_mac_rejects_wired_and_non_mac_serials() {
        assert_eq!(bt_mac(&None, Some("48188d6928f6"), false), None);
        assert_eq!(bt_mac(&None, Some("1234"), true), None);
        assert_eq!(bt_mac(&None, None, true), None);
    }

    #[test]
    fn hid_guid_path_has_no_mac_bt_path_does() {
        // Regression (v2.9.0 shipped broken power-off): on Win11 both
        // pads enumerate first via the HID GUID, whose path has no
        // _C00000000 segment, so parse_mac is None and power_off must
        // recover the address from the BT serial.
        let hid_path = r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0ce6#a&1e779a21&3&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(parse_mac(hid_path), None);
        let bt_path = r"\\?\bthenum#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0ce6#9&1f2fab83&0&48188d6928f6_c00000000#{00001124-0000-1000-8000-00805f9b34fb}";
        assert_eq!(parse_mac(bt_path).as_deref(), Some("48188D6928F6"));
    }
}
