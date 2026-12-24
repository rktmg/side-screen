//! Hides the status and navigation bars. There is no NDK call for this, so it
//! goes through JNI using the function table layout fixed by the JNI spec.

use crate::ffi::ANativeActivity;
use std::ffi::{c_char, c_void};

type Object = *mut c_void;
type Env = *mut *const [*const c_void; 233];

// Slots in the JNINativeInterface table.
const EXCEPTION_CLEAR: usize = 17;
const DELETE_LOCAL_REF: usize = 23;
const GET_OBJECT_CLASS: usize = 31;
const GET_METHOD_ID: usize = 33;
const CALL_OBJECT_METHOD_A: usize = 36;
const CALL_VOID_METHOD_A: usize = 63;
const EXCEPTION_CHECK: usize = 228;

/// LAYOUT_STABLE | LAYOUT_HIDE_NAVIGATION | LAYOUT_FULLSCREEN |
/// HIDE_NAVIGATION | FULLSCREEN | IMMERSIVE_STICKY
const FLAGS: i64 = 0x100 | 0x200 | 0x400 | 0x2 | 0x4 | 0x1000;

unsafe fn slot<F: Copy>(env: Env, index: usize) -> F {
    assert_eq!(size_of::<F>(), size_of::<*const c_void>());
    unsafe { std::mem::transmute_copy(&(**env)[index]) }
}

/// Look up an instance method. `None` (with the exception cleared) if absent.
unsafe fn method(env: Env, obj: Object, name: *const c_char, sig: *const c_char) -> Option<*mut c_void> {
    unsafe {
        let class_of: unsafe extern "C" fn(Env, Object) -> Object = slot(env, GET_OBJECT_CLASS);
        let find: unsafe extern "C" fn(Env, Object, *const c_char, *const c_char) -> *mut c_void = slot(env, GET_METHOD_ID);
        let class = class_of(env, obj);
        let id = find(env, class, name, sig);
        release(env, class);
        if failed(env) { None } else { Some(id) }
    }
}

unsafe fn failed(env: Env) -> bool {
    unsafe {
        let check: unsafe extern "C" fn(Env) -> u8 = slot(env, EXCEPTION_CHECK);
        if check(env) == 0 {
            return false;
        }
        let clear: unsafe extern "C" fn(Env) = slot(env, EXCEPTION_CLEAR);
        clear(env);
        true
    }
}

unsafe fn release(env: Env, obj: Object) {
    unsafe {
        let delete: unsafe extern "C" fn(Env, Object) = slot(env, DELETE_LOCAL_REF);
        delete(env, obj);
    }
}

unsafe fn get(env: Env, obj: Object, name: *const c_char, sig: *const c_char) -> Option<Object> {
    unsafe {
        let id = method(env, obj, name, sig)?;
        let call: unsafe extern "C" fn(Env, Object, *mut c_void, *const i64) -> Object = slot(env, CALL_OBJECT_METHOD_A);
        let out = call(env, obj, id, std::ptr::null());
        if failed(env) || out.is_null() { None } else { Some(out) }
    }
}

/// # Safety
/// Must be called on the activity's UI thread with a valid activity.
pub unsafe fn hide_system_bars(activity: *mut ANativeActivity) {
    unsafe {
        let env: Env = (*activity).env.cast();
        let Some(window) = get(env, (*activity).clazz, c"getWindow".as_ptr(), c"()Landroid/view/Window;".as_ptr()) else { return };
        if let Some(view) = get(env, window, c"getDecorView".as_ptr(), c"()Landroid/view/View;".as_ptr()) {
            if let Some(id) = method(env, view, c"setSystemUiVisibility".as_ptr(), c"(I)V".as_ptr()) {
                let call: unsafe extern "C" fn(Env, Object, *mut c_void, *const i64) = slot(env, CALL_VOID_METHOD_A);
                // A jvalue is an 8-byte union; little-endian puts the int first.
                call(env, view, id, &FLAGS);
                failed(env);
            }
            release(env, view);
        }
        release(env, window);
    }
}
