//! Display enumeration and virtual display creation via CGVirtualDisplay.
//!
//! # Virtual Display — private Apple API
//! CGVirtualDisplay / CGVirtualDisplayDescriptor / CGVirtualDisplaySettings /
//! CGVirtualDisplayMode are undocumented Objective-C classes in
//! CoreGraphics.framework (macOS 10.14+). The call sequence used here is the
//! one used by public open-source projects (Chromium's virtual display test
//! utility, FluffyDisplay, BetterDummy):
//!
//! ```text
//! desc = [CGVirtualDisplayDescriptor new]
//! desc.name / maxPixelsWide / maxPixelsHigh / sizeInMillimeters /
//!      productID / vendorID / serialNum / queue
//! vd   = [[CGVirtualDisplay alloc] initWithDescriptor:desc]
//! mode = [[CGVirtualDisplayMode alloc] initWithWidth:w height:h refreshRate:hz]
//! set  = [CGVirtualDisplaySettings new]; set.hiDPI = 0/1; set.modes = @[mode]
//! ok   = [vd applySettings:set]
//! id   = vd.displayID
//! ```
//!
//! The previous revision called `setWidth:` / `setHeight:` /
//! `setRefreshRate:` on CGVirtualDisplaySettings. Those selectors do not exist
//! on that class and would raise an Objective-C exception (abort).
//!
//! Before sending any selector we check `respondsToSelector:` so that a
//! future macOS that renames a property returns an error instead of crashing.
//!
//! # Extend / Mirror mode
//! Public CoreGraphics configuration API (CGBeginDisplayConfiguration…),
//! applied for the current login session only (kCGConfigureForSession).
//!
//! # Risks
//! - Private API — not allowed in the Mac App Store.
//! - May change in future macOS releases; must be tested on real hardware.

#![allow(non_camel_case_types, dead_code, clippy::missing_safety_doc)]

mod extra;
mod lifecycle;
mod select;
pub use extra::{Idle, Preferences, Size, KEEP_WITHOUT_PHONE};
pub use lifecycle::{Asked, InUse, Removal, Screen, Spec, Want, DISPLAY_TIMEOUT};
pub use select::{menu, menu_index, ChangeDetector, Source};

use sidescreen_json::{
    required_bool, required_str, required_uint, FromJson, SchemaError, ToJson, Value,
};
#[cfg(target_os = "macos")]
use std::sync::OnceLock;
use std::fmt;

// ── Public types ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayDescriptor {
    pub id:          String,
    pub name:        String,
    pub width:       u32,
    pub height:      u32,
    pub scale_milli: u32,
    pub is_virtual:  bool,
    pub refresh_hz:  u16,
    /// True for the display that holds the menu bar. Missing means false.
    pub is_main:     bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode { Extended, Mirror }

#[derive(Debug)]
pub enum DisplayError {
    Unavailable,
    VirtualDisplayApiMissing,
    VirtualDisplayFailed(String),
    Operation(String),
    NotFound(String),
}

impl fmt::Display for DisplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => write!(f, "display API unavailable on this platform"),
            Self::VirtualDisplayApiMissing => write!(
                f,
                "CGVirtualDisplay class not present in this macOS version (needs macOS 10.15+)"
            ),
            Self::VirtualDisplayFailed(m) => write!(f, "virtual display creation failed: {m}"),
            Self::Operation(m) => write!(f, "display operation failed: {m}"),
            Self::NotFound(m) => write!(f, "display ID not found: {m}"),
        }
    }
}

impl std::error::Error for DisplayError {}

impl ToJson for DisplayDescriptor {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("id", self.id.as_str().into()),
            ("name", self.name.as_str().into()),
            ("width", self.width.into()),
            ("height", self.height.into()),
            ("scale_milli", self.scale_milli.into()),
            ("is_virtual", self.is_virtual.into()),
            ("refresh_hz", self.refresh_hz.into()),
            ("is_main", self.is_main.into()),
        ])
    }
}

impl FromJson for DisplayDescriptor {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            id: required_str(v, "id")?,
            name: required_str(v, "name")?,
            width: required_uint(v, "width")?,
            height: required_uint(v, "height")?,
            scale_milli: required_uint(v, "scale_milli")?,
            is_virtual: required_bool(v, "is_virtual")?,
            refresh_hz: required_uint(v, "refresh_hz")?,
            is_main: match v.get("is_main") {
                Some(_) => required_bool(v, "is_main")?,
                None => false,
            },
        })
    }
}

/// Capture configuration passed to the capture module.
#[derive(Debug, Clone)]
pub struct CaptureConfig {
    pub display_id: u32,
    pub width:      u32,
    pub height:     u32,
    pub fps:        u16,
}

/// Largest even-sized resolution that fits inside `max_w × max_h` and keeps
/// the display's aspect ratio (no stretching). Video encoders need even sizes.
pub fn fit_stream_size(display_w: u32, display_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if display_w == 0 || display_h == 0 || max_w == 0 || max_h == 0 {
        return (max_w & !1, max_h & !1);
    }
    let (dw, dh) = (u64::from(display_w), u64::from(display_h));
    let (mut w, mut h) = (u64::from(max_w), u64::from(max_w) * dh / dw);
    if h > u64::from(max_h) {
        h = u64::from(max_h);
        w = u64::from(max_h) * dw / dh;
    }
    // Never upscale beyond the native size.
    if w > dw || h > dh { w = dw; h = dh; }
    (((w as u32).max(2)) & !1, ((h as u32).max(2)) & !1)
}

// ── Backend trait ─────────────────────────────────────────────────────────

pub trait DisplayBackend {
    fn enumerate(&self) -> Result<Vec<DisplayDescriptor>, DisplayError>;
    fn create_virtual(&self, w: u32, h: u32, hz: u16, hidpi: bool) -> Result<DisplayDescriptor, DisplayError>;
    fn remove_virtual(&self, id: &str) -> Result<(), DisplayError>;
    /// Set the arrangement of the given display relative to the main display.
    /// For Mirror: the specified display mirrors the main display.
    /// For Extended: the specified display is placed to the right of the main display.
    fn set_mode(&self, virtual_display_id: u32, mode: DisplayMode) -> Result<(), DisplayError>;
    /// The top left corner of a display on the desktop.
    fn origin(&self, id: u32) -> Option<(i32, i32)>;
    fn move_to(&self, id: u32, origin: (i32, i32)) -> Result<(), DisplayError>;
}

#[derive(Default)]
pub struct NativeDisplayBackend;

impl DisplayBackend for NativeDisplayBackend {
    fn enumerate(&self) -> Result<Vec<DisplayDescriptor>, DisplayError> {
        #[cfg(target_os = "macos")] return macos::enumerate();
        #[cfg(not(target_os = "macos"))] Err(DisplayError::Unavailable)
    }
    fn create_virtual(&self, w: u32, h: u32, hz: u16, hidpi: bool) -> Result<DisplayDescriptor, DisplayError> {
        #[cfg(target_os = "macos")] return macos::create_virtual(w, h, hz, hidpi);
        #[cfg(not(target_os = "macos"))] { let _ = (w, h, hz, hidpi); Err(DisplayError::Unavailable) }
    }
    fn remove_virtual(&self, id: &str) -> Result<(), DisplayError> {
        #[cfg(target_os = "macos")] return macos::remove_virtual(id);
        #[cfg(not(target_os = "macos"))] { let _ = id; Err(DisplayError::Unavailable) }
    }
    fn set_mode(&self, virtual_display_id: u32, mode: DisplayMode) -> Result<(), DisplayError> {
        #[cfg(target_os = "macos")] return macos::set_mode(virtual_display_id, mode);
        #[cfg(not(target_os = "macos"))] { let _ = (virtual_display_id, mode); Err(DisplayError::Unavailable) }
    }
    fn origin(&self, id: u32) -> Option<(i32, i32)> {
        #[cfg(target_os = "macos")] return Some(macos::origin(id));
        #[cfg(not(target_os = "macos"))] { let _ = id; None }
    }
    fn move_to(&self, id: u32, origin: (i32, i32)) -> Result<(), DisplayError> {
        #[cfg(target_os = "macos")] return macos::move_to(id, origin);
        #[cfg(not(target_os = "macos"))] { let _ = (id, origin); Err(DisplayError::Unavailable) }
    }
}

// ── macOS implementation ──────────────────────────────────────────────────

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::{collections::HashMap, ffi::c_void, sync::Mutex};

    // ── CoreGraphics public APIs ──────────────────────────────────────
    #[cfg_attr(target_vendor = "apple", link(name = "CoreGraphics", kind = "framework"))]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayPixelsWide(id: u32) -> usize;
        fn CGDisplayPixelsHigh(id: u32) -> usize;
        fn CGDisplayIsBuiltin(id: u32) -> i32;
        fn CGDisplayIsMain(id: u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayCopyDisplayMode(id: u32) -> *mut c_void;
        fn CGDisplayModeGetRefreshRate(mode: *mut c_void) -> f64;
        fn CGDisplayModeGetPixelWidth(mode: *mut c_void) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: *mut c_void) -> usize;
        fn CGDisplayModeRelease(mode: *mut c_void);

        fn CGBeginDisplayConfiguration(config: *mut *mut c_void) -> i32;
        fn CGConfigureDisplayMirrorOfDisplay(config: *mut c_void, display: u32, master: u32) -> i32;
        fn CGConfigureDisplayOrigin(config: *mut c_void, display: u32, x: i32, y: i32) -> i32;
        fn CGCompleteDisplayConfiguration(config: *mut c_void, option: u32) -> i32;
        fn CGCancelDisplayConfiguration(config: *mut c_void) -> i32;
        fn CGDisplayBounds(id: u32) -> CGRectFFI;
        fn CGDisplayMirrorsDisplay(id: u32) -> u32;
    }

    #[cfg_attr(target_vendor = "apple", link(name = "System", kind = "dylib"))]
    unsafe extern "C" {
        fn dispatch_queue_create(label: *const u8, attr: *mut c_void) -> *mut c_void;
    }

    // CGConfigureOption: kCGConfigureForAppOnly = 0, ForSession = 1, Permanently = 2.
    const K_CG_CONFIGURE_FOR_SESSION: u32 = 1;
    // kCGNullDirectDisplay = 0 (master for "no mirroring")
    const K_CG_NULL_DIRECT_DISPLAY: u32 = 0;

    // ── Virtual display object store ──────────────────────────────────
    struct VdStore { map: HashMap<String, *mut c_void> }
    unsafe impl Send for VdStore {}
    unsafe impl Sync for VdStore {}
    static VD_STORE: OnceLock<Mutex<VdStore>> = OnceLock::new();
    fn vd_store() -> &'static Mutex<VdStore> {
        VD_STORE.get_or_init(|| Mutex::new(VdStore { map: HashMap::new() }))
    }
    /// Always the same, so that macOS knows the display again and keeps what
    /// the user set up for it.
    const SERIAL: u32 = 1;

    #[repr(C)] struct CGRectFFI { x: f64, y: f64, width: f64, height: f64 }

    struct QueuePtr(*mut c_void);
    unsafe impl Send for QueuePtr {}
    unsafe impl Sync for QueuePtr {}
    static VD_QUEUE: OnceLock<QueuePtr> = OnceLock::new();
    fn vd_queue() -> *mut c_void {
        VD_QUEUE.get_or_init(|| QueuePtr(unsafe {
            dispatch_queue_create(b"com.sidescreen.virtual-display\0".as_ptr(), std::ptr::null_mut())
        })).0
    }

    // ── dlopen / dlsym ────────────────────────────────────────────────
    unsafe fn dl_open(name: &[u8]) -> *mut c_void {
        unsafe extern "C" { fn dlopen(p: *const u8, f: i32) -> *mut c_void; }
        unsafe { dlopen(name.as_ptr(), 1) }
    }
    unsafe fn dl_sym(h: *mut c_void, sym: &[u8]) -> Option<*mut c_void> {
        unsafe extern "C" { fn dlsym(h: *mut c_void, s: *const u8) -> *mut c_void; }
        let p = unsafe { dlsym(h, sym.as_ptr()) };
        if p.is_null() { None } else { Some(p) }
    }

    // ── Typed objc_msgSend casts (never call objc_msgSend as variadic) ─
    type Id         = *mut c_void;
    type Sel        = *mut c_void;
    type MsgId      = unsafe extern "C" fn(Id, Sel) -> Id;
    type MsgIdId    = unsafe extern "C" fn(Id, Sel, Id) -> Id;
    type MsgVU32    = unsafe extern "C" fn(Id, Sel, u32);
    type MsgVId     = unsafe extern "C" fn(Id, Sel, Id);
    type MsgU32     = unsafe extern "C" fn(Id, Sel) -> u32;
    type MsgStr     = unsafe extern "C" fn(Id, Sel, *const u8) -> Id;
    type MsgMode    = unsafe extern "C" fn(Id, Sel, u32, u32, f64) -> Id;
    /// ObjC BOOL is one byte on both arm64 (bool) and x86_64 (signed char).
    /// Reading it as i32 (as the previous revision did) reads garbage upper bits.
    type MsgBoolSel = unsafe extern "C" fn(Id, Sel, Sel) -> i8;
    type MsgApply   = unsafe extern "C" fn(Id, Sel, Id) -> i8;

    #[repr(C)] struct CGSizeFFI { width: f64, height: f64 }
    type MsgVCGSize = unsafe extern "C" fn(Id, Sel, CGSizeFFI);

    struct ObjcRt {
        get_class: unsafe extern "C" fn(*const u8) -> Id,
        sel_reg:   unsafe extern "C" fn(*const u8) -> Sel,
        msg:       *mut c_void,
    }

    impl ObjcRt {
        unsafe fn load() -> Option<Self> {
            unsafe {
                let lib = dl_open(b"/usr/lib/libobjc.A.dylib\0");
                if lib.is_null() { return None; }
                Some(Self {
                    get_class: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const u8) -> Id>(
                        dl_sym(lib, b"objc_getClass\0")?),
                    sel_reg:   std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const u8) -> Sel>(
                        dl_sym(lib, b"sel_registerName\0")?),
                    msg:       dl_sym(lib, b"objc_msgSend\0")?,
                })
            }
        }
        unsafe fn cls(&self, n: &[u8]) -> Id { unsafe { (self.get_class)(n.as_ptr()) } }
        unsafe fn sel(&self, n: &[u8]) -> Sel { unsafe { (self.sel_reg)(n.as_ptr()) } }

        unsafe fn responds(&self, obj: Id, sel_name: &[u8]) -> bool {
            unsafe {
                let s = self.sel(sel_name);
                std::mem::transmute::<*mut c_void, MsgBoolSel>(self.msg)(
                    obj, self.sel(b"respondsToSelector:\0"), s) != 0
            }
        }
        unsafe fn id_id(&self, r: Id, s: Sel) -> Id {
            unsafe { std::mem::transmute::<*mut c_void, MsgId>(self.msg)(r, s) }
        }
        unsafe fn id_id_id(&self, r: Id, s: Sel, a: Id) -> Id {
            unsafe { std::mem::transmute::<*mut c_void, MsgIdId>(self.msg)(r, s, a) }
        }
        unsafe fn void_u32(&self, r: Id, s: Sel, v: u32) {
            unsafe { std::mem::transmute::<*mut c_void, MsgVU32>(self.msg)(r, s, v) }
        }
        unsafe fn void_id(&self, r: Id, s: Sel, v: Id) {
            unsafe { std::mem::transmute::<*mut c_void, MsgVId>(self.msg)(r, s, v) }
        }
        unsafe fn void_cgsize(&self, r: Id, s: Sel, w: f64, h: f64) {
            unsafe { std::mem::transmute::<*mut c_void, MsgVCGSize>(self.msg)(r, s, CGSizeFFI { width: w, height: h }) }
        }
        unsafe fn u32_id(&self, r: Id, s: Sel) -> u32 {
            unsafe { std::mem::transmute::<*mut c_void, MsgU32>(self.msg)(r, s) }
        }
        unsafe fn init_mode(&self, alloced: Id, w: u32, h: u32, hz: f64) -> Id {
            unsafe {
                std::mem::transmute::<*mut c_void, MsgMode>(self.msg)(
                    alloced, self.sel(b"initWithWidth:height:refreshRate:\0"), w, h, hz)
            }
        }
        unsafe fn apply_settings(&self, vd: Id, settings: Id) -> bool {
            unsafe {
                std::mem::transmute::<*mut c_void, MsgApply>(self.msg)(
                    vd, self.sel(b"applySettings:\0"), settings) != 0
            }
        }
        unsafe fn ns_string(&self, s: &str) -> Id {
            unsafe {
                let cls = self.cls(b"NSString\0");
                let sel = self.sel(b"stringWithUTF8String:\0");
                let c   = std::ffi::CString::new(s).unwrap_or_default();
                std::mem::transmute::<*mut c_void, MsgStr>(self.msg)(cls, sel, c.as_ptr() as *const u8)
            }
        }
        unsafe fn release(&self, obj: Id) {
            if !obj.is_null() { unsafe { self.id_id(obj, self.sel(b"release\0")); } }
        }

        /// Send a one-argument setter only if the object implements it.
        unsafe fn set_u32(&self, obj: Id, sel_name: &[u8], v: u32) -> Result<(), DisplayError> {
            unsafe {
                if !self.responds(obj, sel_name) { return Err(missing(sel_name)); }
                self.void_u32(obj, self.sel(sel_name), v);
            }
            Ok(())
        }
        unsafe fn set_id(&self, obj: Id, sel_name: &[u8], v: Id) -> Result<(), DisplayError> {
            unsafe {
                if !self.responds(obj, sel_name) { return Err(missing(sel_name)); }
                self.void_id(obj, self.sel(sel_name), v);
            }
            Ok(())
        }
    }

    fn missing(sel_name: &[u8]) -> DisplayError {
        let name = String::from_utf8_lossy(sel_name.strip_suffix(b"\0").unwrap_or(sel_name)).into_owned();
        DisplayError::VirtualDisplayFailed(format!(
            "this macOS version's CGVirtualDisplay API does not implement `{name}`"))
    }

    /// Releases the listed ObjC objects when dropped (error paths included).
    struct Releaser<'a> { rt: &'a ObjcRt, objs: Vec<Id> }
    impl Drop for Releaser<'_> {
        fn drop(&mut self) { for o in &self.objs { unsafe { self.rt.release(*o); } } }
    }

    // ── Enumerate displays ────────────────────────────────────────────

    pub fn enumerate() -> Result<Vec<DisplayDescriptor>, DisplayError> {
        let mut count = 0u32;
        if unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) } != 0 {
            return Err(DisplayError::Operation("CGGetActiveDisplayList count".into()));
        }
        let mut ids = vec![0u32; count as usize];
        if unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut count) } != 0 {
            return Err(DisplayError::Operation("CGGetActiveDisplayList".into()));
        }
        ids.truncate(count as usize);

        let vd_ids: std::collections::HashSet<String> = {
            vd_store().lock().map(|s| s.map.keys().cloned().collect()).unwrap_or_default()
        };

        Ok(ids.iter().map(|&id| {
            // Points; replaced by real pixels below (they differ on Retina).
            let mut w = unsafe { CGDisplayPixelsWide(id) } as u32;
            let mut h = unsafe { CGDisplayPixelsHigh(id) } as u32;
            let bi = unsafe { CGDisplayIsBuiltin(id) } != 0;
            let mi = unsafe { CGDisplayIsMain(id) } != 0;
            let hz = unsafe {
                let m = CGDisplayCopyDisplayMode(id);
                if m.is_null() { 60u16 } else {
                    let r = CGDisplayModeGetRefreshRate(m).round() as u16;
                    let (pw, ph) = (CGDisplayModeGetPixelWidth(m), CGDisplayModeGetPixelHeight(m));
                    if pw > 0 && ph > 0 { (w, h) = (pw as u32, ph as u32); }
                    CGDisplayModeRelease(m);
                    if r == 0 { 60 } else { r }
                }
            };
            let is_virtual = vd_ids.contains(&id.to_string());
            let name = if bi { "Built-in Display".into() }
                       else if mi { format!("Main Display ({id})") }
                       else { format!("Display {id}") };
            DisplayDescriptor {
                id: id.to_string(), name, width: w, height: h,
                scale_milli: 1000, is_virtual, refresh_hz: hz, is_main: mi,
            }
        }).collect())
    }

    // ── Virtual display creation ──────────────────────────────────────

    pub fn create_virtual(w: u32, h: u32, hz: u16, hidpi: bool) -> Result<DisplayDescriptor, DisplayError> {
        if w < 640 || h < 480 || w > 8192 || h > 8192 || hz == 0 {
            return Err(DisplayError::VirtualDisplayFailed(format!("unsupported mode {w}x{h}@{hz}")));
        }
        let rt = unsafe { ObjcRt::load() }.ok_or(DisplayError::VirtualDisplayApiMissing)?;

        unsafe {
            let vd_cls   = rt.cls(b"CGVirtualDisplay\0");
            let desc_cls = rt.cls(b"CGVirtualDisplayDescriptor\0");
            let sett_cls = rt.cls(b"CGVirtualDisplaySettings\0");
            let mode_cls = rt.cls(b"CGVirtualDisplayMode\0");
            if vd_cls.is_null() || desc_cls.is_null() || sett_cls.is_null() || mode_cls.is_null() {
                return Err(DisplayError::VirtualDisplayApiMissing);
            }
            let new_sel   = rt.sel(b"new\0");
            let alloc_sel = rt.sel(b"alloc\0");

            // ── Descriptor ────────────────────────────────────────────
            let desc = rt.id_id(desc_cls, new_sel);
            if desc.is_null() {
                return Err(DisplayError::VirtualDisplayFailed("CGVirtualDisplayDescriptor new failed".into()));
            }
            let mut guard = Releaser { rt: &rt, objs: vec![desc] };

            let (max_w, max_h) = if hidpi { (w * 2, h * 2) } else { (w, h) };
            rt.set_id(desc, b"setName:\0", rt.ns_string("SideScreen Virtual Display"))?;
            rt.set_u32(desc, b"setMaxPixelsWide:\0", max_w)?;
            rt.set_u32(desc, b"setMaxPixelsHigh:\0", max_h)?;
            // Physical size assumes ~110 DPI so macOS picks sensible scaling.
            if !rt.responds(desc, b"setSizeInMillimeters:\0") { return Err(missing(b"setSizeInMillimeters:\0")); }
            rt.void_cgsize(desc, rt.sel(b"setSizeInMillimeters:\0"),
                f64::from(w) / 110.0 * 25.4, f64::from(h) / 110.0 * 25.4);
            rt.set_u32(desc, b"setProductID:\0", 0x5353)?;
            rt.set_u32(desc, b"setVendorID:\0",  0x5349)?;
            rt.set_u32(desc, b"setSerialNum:\0", SERIAL)?;
            let queue = vd_queue();
            if !queue.is_null() { rt.set_id(desc, b"setQueue:\0", queue)?; }

            // ── Virtual display ───────────────────────────────────────
            let vd_raw = rt.id_id(vd_cls, alloc_sel);
            if vd_raw.is_null() {
                return Err(DisplayError::VirtualDisplayFailed("CGVirtualDisplay alloc failed".into()));
            }
            let vd = rt.id_id_id(vd_raw, rt.sel(b"initWithDescriptor:\0"), desc);
            if vd.is_null() {
                return Err(DisplayError::VirtualDisplayFailed(
                    "CGVirtualDisplay initWithDescriptor: returned nil".into()));
            }

            // ── Mode + settings ───────────────────────────────────────
            let mode = rt.init_mode(rt.id_id(mode_cls, alloc_sel), w, h, f64::from(hz));
            if mode.is_null() {
                rt.release(vd);
                return Err(DisplayError::VirtualDisplayFailed("CGVirtualDisplayMode init failed".into()));
            }
            guard.objs.push(mode);

            let settings = rt.id_id(sett_cls, new_sel);
            if settings.is_null() {
                rt.release(vd);
                return Err(DisplayError::VirtualDisplayFailed("CGVirtualDisplaySettings new failed".into()));
            }
            guard.objs.push(settings);

            let modes = rt.id_id_id(rt.cls(b"NSArray\0"), rt.sel(b"arrayWithObject:\0"), mode);
            let configured = rt.set_u32(settings, b"setHiDPI:\0", u32::from(hidpi))
                .and_then(|()| rt.set_id(settings, b"setModes:\0", modes));
            if let Err(e) = configured { rt.release(vd); return Err(e); }

            if !rt.apply_settings(vd, settings) {
                rt.release(vd);
                return Err(DisplayError::VirtualDisplayFailed(
                    "applySettings: returned NO (mode rejected by WindowServer)".into()));
            }

            let did = rt.u32_id(vd, rt.sel(b"displayID\0"));
            if did == 0 {
                rt.release(vd);
                return Err(DisplayError::VirtualDisplayFailed("displayID is 0 after applySettings".into()));
            }
            drop(guard);

            vd_store().lock().map_err(|_| DisplayError::Operation("store poisoned".into()))?
                .map.insert(did.to_string(), vd);

            Ok(DisplayDescriptor {
                id: did.to_string(),
                name: "SideScreen Virtual Display".into(),
                width: w, height: h,
                scale_milli: if hidpi { 2000 } else { 1000 },
                is_virtual: true,
                refresh_hz: hz,
                is_main: false,
            })
        }
    }

    pub fn remove_virtual(id: &str) -> Result<(), DisplayError> {
        let vd = vd_store().lock().map_err(|_| DisplayError::Operation("store poisoned".into()))?
            .map.remove(id)
            .ok_or_else(|| DisplayError::NotFound(id.into()))?;
        if let Some(rt) = unsafe { ObjcRt::load() } {
            // Releasing the last reference removes the display.
            unsafe { rt.release(vd); }
        }
        Ok(())
    }

    /// Mirror: the virtual display mirrors the main display.
    /// Extended: mirroring is removed; macOS or the user decides where the
    /// display is. Applies to the current login session only.
    pub fn set_mode(virtual_display_id: u32, mode: DisplayMode) -> Result<(), DisplayError> {
        let main_id = unsafe { CGMainDisplayID() };
        if main_id == virtual_display_id {
            return Err(DisplayError::Operation("refusing to reconfigure the main display".into()));
        }
        let master = match mode {
            DisplayMode::Mirror => main_id,
            DisplayMode::Extended => K_CG_NULL_DIRECT_DISPLAY,
        };
        if mode == DisplayMode::Extended && unsafe { CGDisplayMirrorsDisplay(virtual_display_id) } == 0 {
            return Ok(());
        }
        configure(|config| unsafe { CGConfigureDisplayMirrorOfDisplay(config, virtual_display_id, master) })
    }

    pub fn origin(id: u32) -> (i32, i32) {
        let bounds = unsafe { CGDisplayBounds(id) };
        (bounds.x as i32, bounds.y as i32)
    }

    pub fn move_to(id: u32, (x, y): (i32, i32)) -> Result<(), DisplayError> {
        if unsafe { CGMainDisplayID() } == id {
            return Err(DisplayError::Operation("refusing to move the main display".into()));
        }
        configure(|config| unsafe { CGConfigureDisplayOrigin(config, id, x, y) })
    }

    fn configure(change: impl FnOnce(*mut c_void) -> i32) -> Result<(), DisplayError> {
        let failed = |what: &str, st: i32| DisplayError::Operation(format!("{what} failed: {st}"));
        unsafe {
            let mut config: *mut c_void = std::ptr::null_mut();
            let st = CGBeginDisplayConfiguration(&mut config);
            if st != 0 {
                return Err(failed("CGBeginDisplayConfiguration", st));
            }
            let st = change(config);
            if st != 0 {
                CGCancelDisplayConfiguration(config);
                return Err(failed("configuring the display", st));
            }
            let st = CGCompleteDisplayConfiguration(config, K_CG_CONFIGURE_FOR_SESSION);
            if st != 0 {
                return Err(failed("CGCompleteDisplayConfiguration", st));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_descriptor_json_roundtrip() {
        let d = DisplayDescriptor {
            id: "1".into(), name: "Test".into(), width: 1920, height: 1080,
            scale_milli: 1000, is_virtual: false, refresh_hz: 60, is_main: true,
        };
        let text = d.to_json().to_json_string().unwrap();
        let back = DisplayDescriptor::from_json(&sidescreen_json::parse(text.as_bytes()).unwrap()).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn display_descriptor_is_main_defaults_to_false() {
        let text = br#"{"id":"2","name":"Ext","width":1,"height":1,"scale_milli":1000,"is_virtual":true,"refresh_hz":60}"#;
        let d = DisplayDescriptor::from_json(&sidescreen_json::parse(text).unwrap()).unwrap();
        assert!(!d.is_main);
        assert!(d.is_virtual);
    }

    #[test]
    fn fit_keeps_aspect_ratio() {
        assert_eq!(fit_stream_size(3840, 2160, 1920, 1080), (1920, 1080));
        assert_eq!(fit_stream_size(2560, 1600, 1920, 1080), (1728, 1080));
        assert_eq!(fit_stream_size(1080, 1920, 1920, 1080), (606, 1080));
        assert_eq!(fit_stream_size(1280, 720, 1920, 1080), (1280, 720));
    }

    #[test]
    fn fit_is_always_even() {
        let (w, h) = fit_stream_size(1366, 767, 1920, 1080);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }
}
