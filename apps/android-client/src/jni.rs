//! Calls into Android's Java framework, for the few things without an NDK
//! function. Uses the function table layout fixed by the JNI specification.
//!
//! Every call is checked: a missing method or a Java exception gives `None`,
//! never a crash, so older and newer Android versions are both fine.

use crate::ffi::ANativeActivity;
use std::ffi::{c_void, CStr};

pub type Object = *mut c_void;
type Env = *mut *const [*const c_void; 229];

// Slots in the JNINativeInterface table.
const FIND_CLASS: usize = 6;
const EXCEPTION_CLEAR: usize = 17;
const PUSH_LOCAL_FRAME: usize = 19;
const POP_LOCAL_FRAME: usize = 20;
const NEW_GLOBAL_REF: usize = 21;
const DELETE_GLOBAL_REF: usize = 22;
const NEW_OBJECT_A: usize = 30;
const GET_OBJECT_CLASS: usize = 31;
const GET_METHOD_ID: usize = 33;
const CALL_OBJECT_METHOD_A: usize = 36;
const CALL_BOOLEAN_METHOD_A: usize = 39;
const CALL_INT_METHOD_A: usize = 51;
const CALL_VOID_METHOD_A: usize = 63;
const GET_FIELD_ID: usize = 94;
const GET_FLOAT_FIELD: usize = 102;
const NEW_STRING: usize = 163;
const EXCEPTION_CHECK: usize = 228;

/// An argument. A `jvalue` is an 8-byte union; on the little-endian targets
/// of this app smaller integers are its first bytes.
pub fn int(v: i32) -> i64 {
    i64::from(v)
}
pub fn object(o: Object) -> i64 {
    o as i64
}

/// Access to Java on the thread it was made for.
pub struct Jni(Env);

type Call<R> = unsafe extern "C" fn(Env, Object, *mut c_void, *const i64) -> R;

impl Jni {
    /// Run `f` with access to Java. Objects it gets are released afterwards.
    ///
    /// # Safety
    /// Must be called on the activity's UI thread with a valid activity.
    pub unsafe fn with<R>(activity: *mut ANativeActivity, f: impl FnOnce(&Jni, Object) -> Option<R>) -> Option<R> {
        let jni = Jni(unsafe { (*activity).env.cast() });
        unsafe {
            let push: unsafe extern "C" fn(Env, i32) -> i32 = jni.slot(PUSH_LOCAL_FRAME);
            let pop: unsafe extern "C" fn(Env, Object) -> Object = jni.slot(POP_LOCAL_FRAME);
            if push(jni.0, 128) != 0 {
                jni.failed();
                return None;
            }
            let result = f(&jni, (*activity).clazz);
            jni.failed();
            pop(jni.0, std::ptr::null_mut());
            result
        }
    }

    /// Safety: `F` must be the type of the function at `index`.
    unsafe fn slot<F: Copy>(&self, index: usize) -> F {
        assert_eq!(size_of::<F>(), size_of::<*const c_void>());
        unsafe { std::mem::transmute_copy(&(**self.0)[index]) }
    }

    /// Did the last call throw? Clears the exception.
    fn failed(&self) -> bool {
        unsafe {
            let check: unsafe extern "C" fn(Env) -> u8 = self.slot(EXCEPTION_CHECK);
            if check(self.0) == 0 {
                return false;
            }
            let clear: unsafe extern "C" fn(Env) = self.slot(EXCEPTION_CLEAR);
            clear(self.0);
            true
        }
    }

    fn checked<T>(&self, value: T) -> Option<T> {
        (!self.failed()).then_some(value)
    }

    fn not_null(&self, o: Object) -> Option<Object> {
        self.checked(o).filter(|o| !o.is_null())
    }

    /// Method or field of an object's class.
    fn member(&self, kind: usize, obj: Object, name: &CStr, signature: &CStr) -> Option<*mut c_void> {
        unsafe {
            let class_of: unsafe extern "C" fn(Env, Object) -> Object = self.slot(GET_OBJECT_CLASS);
            self.member_of(kind, class_of(self.0, obj), name, signature)
        }
    }

    fn member_of(&self, kind: usize, class: Object, name: &CStr, signature: &CStr) -> Option<*mut c_void> {
        unsafe {
            let find: unsafe extern "C" fn(Env, Object, *const i8, *const i8) -> *mut c_void = self.slot(kind);
            self.not_null(find(self.0, class, name.as_ptr().cast(), signature.as_ptr().cast()))
        }
    }

    fn call<R>(&self, slot: usize, obj: Object, name: &CStr, signature: &CStr, args: &[i64]) -> Option<R> {
        let method = self.member(GET_METHOD_ID, obj, name, signature)?;
        // Safety: callers below pair every slot with its return type, and the
        // signature was accepted by the class.
        let result = unsafe { self.slot::<Call<R>>(slot)(self.0, obj, method, args.as_ptr()) };
        self.checked(result)
    }

    /// `None` also if the method returns null.
    pub fn get(&self, obj: Object, name: &CStr, signature: &CStr, args: &[i64]) -> Option<Object> {
        self.call(CALL_OBJECT_METHOD_A, obj, name, signature, args).filter(|o: &Object| !o.is_null())
    }
    pub fn get_bool(&self, obj: Object, name: &CStr) -> Option<bool> {
        self.call::<u8>(CALL_BOOLEAN_METHOD_A, obj, name, c"()Z", &[]).map(|v| v != 0)
    }
    pub fn get_int(&self, obj: Object, name: &CStr) -> Option<i32> {
        self.call(CALL_INT_METHOD_A, obj, name, c"()I", &[])
    }
    pub fn run(&self, obj: Object, name: &CStr, signature: &CStr, args: &[i64]) -> Option<()> {
        self.call(CALL_VOID_METHOD_A, obj, name, signature, args)
    }
    pub fn float_field(&self, obj: Object, name: &CStr) -> Option<f32> {
        let field = self.member(GET_FIELD_ID, obj, name, c"F")?;
        let read: unsafe extern "C" fn(Env, Object, *mut c_void) -> f32 = unsafe { self.slot(GET_FLOAT_FIELD) };
        self.checked(unsafe { read(self.0, obj, field) })
    }

    /// `new Class(args)`
    pub fn new_object(&self, class: &CStr, signature: &CStr, args: &[i64]) -> Option<Object> {
        unsafe {
            let find: unsafe extern "C" fn(Env, *const i8) -> Object = self.slot(FIND_CLASS);
            let class = self.not_null(find(self.0, class.as_ptr().cast()))?;
            let constructor = self.member_of(GET_METHOD_ID, class, c"<init>", signature)?;
            self.not_null(self.slot::<Call<Object>>(NEW_OBJECT_A)(self.0, class, constructor, args.as_ptr()))
        }
    }

    pub fn string(&self, text: &str) -> Option<Object> {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let new: unsafe extern "C" fn(Env, *const u16, i32) -> Object = self.slot(NEW_STRING);
            self.not_null(new(self.0, utf16.as_ptr(), utf16.len() as i32))
        }
    }

    /// Keep an object beyond [`Jni::with`]. Must be released.
    pub fn keep(&self, obj: Object) -> Option<Object> {
        let keep: unsafe extern "C" fn(Env, Object) -> Object = unsafe { self.slot(NEW_GLOBAL_REF) };
        self.not_null(unsafe { keep(self.0, obj) })
    }
    pub fn release(&self, kept: Object) {
        unsafe {
            let delete: unsafe extern "C" fn(Env, Object) = self.slot(DELETE_GLOBAL_REF);
            delete(self.0, kept);
        }
    }
}
