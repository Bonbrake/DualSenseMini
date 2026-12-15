//! Virtual Xbox 360 pad via ViGEmClient.dll (loaded dynamically).
use crate::hid::{
    self, InputState, B_CIRCLE, B_CREATE, B_CROSS, B_L1, B_L3, B_OPTIONS, B_PS, B_R1, B_R3,
    B_SQUARE, B_TRIANGLE,
};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

pub(crate) const VIGEM_ERROR_NONE: u32 = 0x2000_0000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct X360Report {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    left_x: i16,
    left_y: i16,
    right_x: i16,
    right_y: i16,
}

const X_UP: u16 = 0x0001;
const X_DOWN: u16 = 0x0002;
const X_LEFT: u16 = 0x0004;
const X_RIGHT: u16 = 0x0008;
const X_START: u16 = 0x0010;
const X_BACK: u16 = 0x0020;
const X_L3: u16 = 0x0040;
const X_R3: u16 = 0x0080;
const X_LB: u16 = 0x0100;
const X_RB: u16 = 0x0200;
const X_GUIDE: u16 = 0x0400;
const X_A: u16 = 0x1000;
const X_B: u16 = 0x2000;
const X_X: u16 = 0x4000;
const X_Y: u16 = 0x8000;

type NotifCb = unsafe extern "system" fn(*mut c_void, *mut c_void, u8, u8, u8, *mut c_void);
type FnAlloc = unsafe extern "system" fn() -> *mut c_void;
type FnFree = unsafe extern "system" fn(*mut c_void);
type FnConnect = unsafe extern "system" fn(*mut c_void) -> u32;
type FnTargetAlloc = unsafe extern "system" fn(u32, *mut c_void) -> *mut c_void;
type FnTargetFree = unsafe extern "system" fn(*mut c_void);
type FnTargetAdd = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type FnTargetRemove = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type FnUpdate = unsafe extern "system" fn(*mut c_void, *mut c_void, *const X360Report) -> u32;
type FnRegisterNotif =
    unsafe extern "system" fn(*mut c_void, *mut c_void, NotifCb, *mut c_void) -> u32;

struct VigemApi {
    alloc: FnAlloc,
    free: FnFree,
    connect: FnConnect,
    target_alloc: FnTargetAlloc,
    target_free: FnTargetFree,
    target_add: FnTargetAdd,
    target_remove: FnTargetRemove,
    update: FnUpdate,
    register_notif: Option<FnRegisterNotif>,
}

fn dll_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            v.push(dir.join("ViGEmClient.dll"));
            // Dev-only layouts (repo root under target\, arbitrary cwd):
            // compiled out of release builds so a shipped exe can never
            // be steered to a stray DLL by its launch directory.
            #[cfg(debug_assertions)]
            v.push(dir.join("..").join("..").join("ViGEmClient.dll"));
        }
    }
    #[cfg(debug_assertions)]
    if let Ok(cwd) = std::env::current_dir() {
        v.push(cwd.join("ViGEmClient.dll"));
    }
    v.push(PathBuf::from(r"C:\Windows\System32\ViGEmClient.dll"));
    v
}

fn load_api() -> Result<&'static VigemApi, String> {
    static API: OnceLock<VigemApi> = OnceLock::new();
    if let Some(api) = API.get() {
        return Ok(api);
    }
    // Only a successful load is cached: if the DLL is copied in after a
    // failed toggle, the next attempt must be able to retry. Each
    // candidate is tried in full: a loadable but incomplete DLL does
    // not block trying the remaining candidates.
    fn resolve(lib: usize) -> Option<VigemApi> {
        let need = |name: &str| hid::get_proc(lib, name);
        let register_notif = [
            "vigem_target_x360_register_notification",
            "vigem_target_register_notification",
            "vigem_register_notification",
            "vigem_target_set_notification",
        ]
        .iter()
        .filter_map(|n| hid::get_proc(lib, n))
        .next()
        .map(hid::transmute_fn);
        Some(VigemApi {
            alloc: hid::transmute_fn(need("vigem_alloc")?),
            free: hid::transmute_fn(need("vigem_free")?),
            connect: hid::transmute_fn(need("vigem_connect")?),
            target_alloc: hid::transmute_fn(need("vigem_target_x360_alloc")?),
            target_free: hid::transmute_fn(need("vigem_target_free")?),
            target_add: hid::transmute_fn(need("vigem_target_add")?),
            target_remove: hid::transmute_fn(need("vigem_target_remove")?),
            update: hid::transmute_fn(need("vigem_target_x360_update")?),
            register_notif,
        })
    }
    let mut saw_incomplete = false;
    for cand in dll_candidates() {
        if cand.exists() {
            if let Some(lib) = hid::load_library(&cand.to_string_lossy()) {
                if let Some(api) = resolve(lib) {
                    return Ok(API.get_or_init(|| api));
                }
                // Incomplete candidate: release its refcount before
                // trying the next one (success keeps the module loaded
                // for the cached function pointers above).
                hid::free_library(lib);
                saw_incomplete = true;
            }
        }
    }
    // Bare-name fallback re-enters the full DLL search order (incl.
    // cwd/PATH); debug-only, since the candidates above already cover
    // the bundled exe-dir DLL and System32 installs in release builds.
    #[cfg(debug_assertions)]
    if let Some(lib) = hid::load_library("ViGEmClient.dll") {
        if let Some(api) = resolve(lib) {
            return Ok(API.get_or_init(|| api));
        }
        hid::free_library(lib);
        saw_incomplete = true;
    }
    Err(if saw_incomplete {
        "ViGEmClient.dll found but a required export is missing".to_string()
    } else {
        "ViGEmClient.dll not found (next to exe, project root, or System32)".to_string()
    })
}

struct RumbleHolder {
    cb: Box<dyn Fn(u8, u8) + Send>,
}

unsafe extern "system" fn notif_trampoline(
    _c: *mut c_void,
    _t: *mut c_void,
    large: u8,
    small: u8,
    _led: u8,
    user: *mut c_void,
) {
    if !user.is_null() {
        let holder = &*(user as *const RumbleHolder);
        // A panicking callback must never unwind across the FFI boundary.
        let _ =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (holder.cb)(large, small)));
    }
}

pub struct XboxSink {
    api: &'static VigemApi,
    client: *mut c_void,
    target: *mut c_void,
    // Owned for its lifetime only: ViGEm calls back through this pointer.
    _holder: Box<RumbleHolder>,
    warning: Option<String>,
}

unsafe impl Send for XboxSink {}

fn ok_code(code: u32) -> bool {
    code == 0 || code == VIGEM_ERROR_NONE
}

impl XboxSink {
    pub fn connect(on_rumble: Box<dyn Fn(u8, u8) + Send>) -> Result<Self, String> {
        let api = load_api()?;
        let client = unsafe { (api.alloc)() };
        if client.is_null() {
            return Err("vigem_alloc returned null".to_string());
        }
        let err = unsafe { (api.connect)(client) };
        if !ok_code(err) {
            unsafe { (api.free)(client) };
            return Err(format!(
                "vigem_connect failed: 0x{err:08X} (ViGEmBus driver running?)"
            ));
        }
        let holder = Box::new(RumbleHolder { cb: on_rumble });
        let user = &*holder as *const RumbleHolder as *mut c_void;
        // VIGEM_TARGET_X360 = 1
        let target = unsafe { (api.target_alloc)(1, user) };
        if target.is_null() {
            unsafe { (api.free)(client) };
            return Err("vigem_target_alloc returned null".to_string());
        }
        let err = unsafe { (api.target_add)(client, target) };
        if !ok_code(err) {
            unsafe {
                (api.target_free)(target);
                (api.free)(client);
            }
            return Err(format!("vigem_target_add failed: 0x{err:08X}"));
        }
        let warning = if let Some(reg) = api.register_notif {
            let rc = unsafe { reg(client, target, notif_trampoline, user) };
            if ok_code(rc) {
                None
            } else {
                Some(format!(
                    "game rumble unavailable (registration failed: 0x{rc:08X}); input still works"
                ))
            }
        } else {
            Some(
                "game rumble unavailable (no notification export in this ViGEmClient.dll); input still works"
                    .to_string(),
            )
        };
        Ok(Self {
            api,
            client,
            target,
            _holder: holder,
            warning,
        })
    }

    /// Non-fatal connect problem (e.g. rumble unavailable) to show in the
    /// app log instead of claiming full success silently.
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    pub fn send(&self, st: &InputState, deadzone_pct: u32) -> u32 {
        if self.target.is_null() {
            return 0;
        }
        let dz = (deadzone_pct.min(50) as f32) / 100.0;
        let axis = |v: u8| -> f32 { ((v as f32 - 127.5) / 127.5).clamp(-1.0, 1.0) };
        let apply = |x: f32, y: f32| -> (f32, f32) {
            let m = (x * x + y * y).sqrt();
            if m < dz || m == 0.0 {
                (0.0, 0.0)
            } else {
                let s = (m - dz) / (1.0 - dz) / m;
                (x * s, y * s)
            }
        };
        let (lx, ly) = apply(axis(st.lx), axis(st.ly));
        let (rx, ry) = apply(axis(st.rx), axis(st.ry));
        let mut b: u16 = 0;
        if st.pressed(B_CROSS) {
            b |= X_A;
        }
        if st.pressed(B_CIRCLE) {
            b |= X_B;
        }
        if st.pressed(B_SQUARE) {
            b |= X_X;
        }
        if st.pressed(B_TRIANGLE) {
            b |= X_Y;
        }
        if st.pressed(B_L1) {
            b |= X_LB;
        }
        if st.pressed(B_R1) {
            b |= X_RB;
        }
        if st.pressed(B_CREATE) {
            b |= X_BACK;
        }
        if st.pressed(B_OPTIONS) {
            b |= X_START;
        }
        if st.pressed(B_PS) {
            b |= X_GUIDE;
        }
        if st.pressed(B_L3) {
            b |= X_L3;
        }
        if st.pressed(B_R3) {
            b |= X_R3;
        }
        // L2/R2 digital buttons are carried by the analog triggers below.
        if let Some(hat) = st.hat {
            // 0=N 1=NE 2=E 3=SE 4=S 5=SW 6=W 7=NW
            if matches!(hat, 0 | 1 | 7) {
                b |= X_UP;
            }
            if matches!(hat, 3..=5) {
                b |= X_DOWN;
            }
            if matches!(hat, 5..=7) {
                b |= X_LEFT;
            }
            if matches!(hat, 1..=3) {
                b |= X_RIGHT;
            }
        }
        let report = X360Report {
            buttons: b,
            left_trigger: st.l2,
            right_trigger: st.r2,
            left_x: (lx * 32767.0).round() as i16,
            left_y: (-ly * 32767.0).round() as i16,
            right_x: (rx * 32767.0).round() as i16,
            right_y: (-ry * 32767.0).round() as i16,
        };
        unsafe { (self.api.update)(self.client, self.target, &report) }
    }

    pub fn disconnect(&mut self) {
        if !self.target.is_null() {
            unsafe {
                let rc = (self.api.target_remove)(self.client, self.target);
                if !ok_code(rc) {
                    crate::try_log_file(&format!("vigem target remove failed: 0x{rc:08X}"));
                }
                (self.api.target_free)(self.target);
            }
            self.target = std::ptr::null_mut();
        }
        if !self.client.is_null() {
            unsafe {
                (self.api.free)(self.client);
            }
            self.client = std::ptr::null_mut();
        }
    }
}

impl Drop for XboxSink {
    fn drop(&mut self) {
        self.disconnect();
    }
}
