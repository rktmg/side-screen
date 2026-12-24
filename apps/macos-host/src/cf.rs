//! CoreFoundation basics shared by the other modules.

use std::ffi::{c_char, c_void};
use std::ptr::null;

pub type CFTypeRef = *const c_void;

#[repr(C)]
pub struct CFCallbacks([u8; 0]);

#[cfg_attr(target_vendor = "apple", link(name = "CoreFoundation", kind = "framework"))]
extern "C" {
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFNumberCreate(alloc: CFTypeRef, kind: isize, value: *const c_void) -> CFTypeRef;
    fn CFDictionaryCreate(
        alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, count: isize,
        key_callbacks: *const CFCallbacks, value_callbacks: *const CFCallbacks,
    ) -> CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: CFCallbacks;
    static kCFTypeDictionaryValueCallBacks: CFCallbacks;
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
}

/// Run this thread's event loop for about `seconds`. macOS only refreshes a
/// program's view of the displays while its main thread does this.
pub fn run_event_loop(seconds: f64) {
    extern "C" {
        fn CFRunLoopRunInMode(mode: CFTypeRef, seconds: f64, return_after_source: u8) -> i32;
        static kCFRunLoopDefaultMode: CFTypeRef;
    }
    const FINISHED: i32 = 1; // nothing to wait for
    if unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, 0) } == FINISHED {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    }
}

/// An owned CoreFoundation reference.
pub struct Cf(CFTypeRef);

// Safety: CoreFoundation reference counting is thread-safe, and the wrapped
// objects are immutable or documented as thread-safe.
unsafe impl Send for Cf {}
unsafe impl Sync for Cf {}

impl Cf {
    /// Take ownership of a +1 reference. `None` if null.
    ///
    /// # Safety
    /// `r` must be null or a CoreFoundation object owned by the caller.
    pub unsafe fn own(r: CFTypeRef) -> Option<Cf> {
        // Lazy on purpose: a `Cf` holding null would crash when dropped.
        if r.is_null() { None } else { Some(Cf(r)) }
    }
    pub fn get(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

pub fn boolean(v: bool) -> CFTypeRef {
    unsafe { if v { kCFBooleanTrue } else { kCFBooleanFalse } }
}

pub fn int(v: i32) -> Cf {
    // kCFNumberSInt32Type
    Cf(unsafe { CFNumberCreate(null(), 3, (&raw const v).cast()) })
}

pub fn double(v: f64) -> Cf {
    // kCFNumberFloat64Type
    Cf(unsafe { CFNumberCreate(null(), 6, (&raw const v).cast()) })
}

pub fn dictionary(entries: &[(CFTypeRef, CFTypeRef)]) -> Cf {
    let keys: Vec<_> = entries.iter().map(|e| e.0).collect();
    let values: Vec<_> = entries.iter().map(|e| e.1).collect();
    Cf(unsafe {
        CFDictionaryCreate(
            null(), keys.as_ptr(), values.as_ptr(), entries.len() as isize,
            &raw const kCFTypeDictionaryKeyCallBacks, &raw const kCFTypeDictionaryValueCallBacks,
        )
    })
}

/// Look up a function that may not exist in every macOS release.
///
/// # Safety
/// `F` must be the correct function pointer type for `name`.
pub unsafe fn optional_symbol<F: Copy>(name: &std::ffi::CStr) -> Option<F> {
    extern "C" {
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    let p = unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) };
    (!p.is_null()).then(|| unsafe { std::mem::transmute_copy(&p) })
}
