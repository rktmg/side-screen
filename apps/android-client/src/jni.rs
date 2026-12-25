//! Calls into Android's Java framework, for the few things without an NDK
//! function. Uses the function table layout fixed by the JNI specification.
//!
//! Every call is checked: a missing method or a Java exception gives `None`,
//! never a crash, so older and newer Android versions are both fine.

use crate::ffi::ANativeActivity;
use std::cell::Cell;
use std::ffi::{c_void, CStr};

pub type Object = *mut c_void;
type Env = *mut *const [*const c_void; 229];

// Slots in the JNINativeInterface table.
const FIND_CLASS: usize = 6;
const EXCEPTION_OCCURRED: usize = 15;
const EXCEPTION_CLEAR: usize = 17;
const PUSH_LOCAL_FRAME: usize = 19;
const POP_LOCAL_FRAME: usize = 20;
const NEW_GLOBAL_REF: usize = 21;
const DELETE_GLOBAL_REF: usize = 22;
const NEW_OBJECT_A: usize = 30;
const GET_OBJECT_CLASS: usize = 31;
const IS_INSTANCE_OF: usize = 32;
const GET_METHOD_ID: usize = 33;
const CALL_OBJECT_METHOD_A: usize = 36;
const CALL_BOOLEAN_METHOD_A: usize = 39;
const CALL_INT_METHOD_A: usize = 51;
const CALL_VOID_METHOD_A: usize = 63;
const GET_FIELD_ID: usize = 94;
const GET_FLOAT_FIELD: usize = 102;
const GET_STATIC_METHOD_ID: usize = 113;
const CALL_STATIC_OBJECT_METHOD_A: usize = 116;
const CALL_STATIC_INT_METHOD_A: usize = 131;
const NEW_STRING: usize = 163;
const GET_STRING_LENGTH: usize = 164;
const GET_STRING_UTF_LENGTH: usize = 168;
const GET_ARRAY_LENGTH: usize = 171;
const NEW_OBJECT_ARRAY: usize = 172;
const NEW_BYTE_ARRAY: usize = 176;
const GET_BYTE_ARRAY_REGION: usize = 200;
const SET_BYTE_ARRAY_REGION: usize = 208;
const GET_STRING_UTF_REGION: usize = 221;
const EXCEPTION_CHECK: usize = 228;
// Slots in the JNIInvokeInterface table, which belongs to the virtual machine.
const ATTACH_CURRENT_THREAD: usize = 4;
const DETACH_CURRENT_THREAD: usize = 5;

/// An argument. A `jvalue` is an 8-byte union; on the little-endian targets
/// of this app smaller integers are its first bytes.
pub fn int(v: i32) -> i64 {
    i64::from(v)
}
pub fn object(o: Object) -> i64 {
    o as i64
}

/// Access to Java on the thread it was made for.
pub struct Jni {
    env: Env,
    /// What the last call threw, or null.
    thrown: Cell<Object>,
}

type Call<R> = unsafe extern "C" fn(Env, Object, *mut c_void, *const i64) -> R;

impl Jni {
    /// Run `f` with access to Java. Objects it gets are released afterwards.
    ///
    /// # Safety
    /// Must be called on the activity's UI thread with a valid activity.
    pub unsafe fn with<R>(activity: *mut ANativeActivity, f: impl FnOnce(&Jni, Object) -> Option<R>) -> Option<R> {
        unsafe { Self::on((*activity).env.cast(), (*activity).clazz, f) }
    }

    /// The same on another thread, which must have no access to Java yet.
    ///
    /// # Safety
    /// The activity must be valid until this returns.
    pub unsafe fn on_this_thread<R>(activity: *mut ANativeActivity, f: impl FnOnce(&Jni, Object) -> Option<R>) -> Option<R> {
        type Vm = *mut *const [*const c_void; 8];
        unsafe {
            let vm: Vm = (*activity).vm.cast();
            let attach: unsafe extern "C" fn(Vm, *mut Env, *mut c_void) -> i32 = std::mem::transmute((**vm)[ATTACH_CURRENT_THREAD]);
            let detach: unsafe extern "C" fn(Vm) -> i32 = std::mem::transmute((**vm)[DETACH_CURRENT_THREAD]);
            let mut env: Env = std::ptr::null_mut();
            if attach(vm, &mut env, std::ptr::null_mut()) != 0 || env.is_null() {
                return None;
            }
            let result = Self::on(env, (*activity).clazz, f);
            detach(vm);
            result
        }
    }

    unsafe fn on<R>(env: Env, activity: Object, f: impl FnOnce(&Jni, Object) -> Option<R>) -> Option<R> {
        let jni = Jni { env, thrown: Cell::new(std::ptr::null_mut()) };
        unsafe {
            let push: unsafe extern "C" fn(Env, i32) -> i32 = jni.slot(PUSH_LOCAL_FRAME);
            let pop: unsafe extern "C" fn(Env, Object) -> Object = jni.slot(POP_LOCAL_FRAME);
            if push(jni.env, 128) != 0 {
                jni.failed();
                return None;
            }
            let result = f(&jni, activity);
            jni.failed();
            pop(jni.env, std::ptr::null_mut());
            result
        }
    }

    /// Safety: `F` must be the type of the function at `index`.
    unsafe fn slot<F: Copy>(&self, index: usize) -> F {
        assert_eq!(size_of::<F>(), size_of::<*const c_void>());
        unsafe { std::mem::transmute_copy(&(**self.env)[index]) }
    }

    /// Did the last call throw? Clears the exception.
    fn failed(&self) -> bool {
        unsafe {
            let check: unsafe extern "C" fn(Env) -> u8 = self.slot(EXCEPTION_CHECK);
            if check(self.env) == 0 {
                self.thrown.set(std::ptr::null_mut());
                return false;
            }
            let occurred: unsafe extern "C" fn(Env) -> Object = self.slot(EXCEPTION_OCCURRED);
            self.thrown.set(occurred(self.env));
            let clear: unsafe extern "C" fn(Env) = self.slot(EXCEPTION_CLEAR);
            clear(self.env);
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
            self.member_of(kind, class_of(self.env, obj), name, signature)
        }
    }

    fn member_of(&self, kind: usize, class: Object, name: &CStr, signature: &CStr) -> Option<*mut c_void> {
        unsafe {
            let find: unsafe extern "C" fn(Env, Object, *const i8, *const i8) -> *mut c_void = self.slot(kind);
            self.not_null(find(self.env, class, name.as_ptr().cast(), signature.as_ptr().cast()))
        }
    }

    fn call<R>(&self, slot: usize, obj: Object, name: &CStr, signature: &CStr, args: &[i64]) -> Option<R> {
        let method = self.member(GET_METHOD_ID, obj, name, signature)?;
        // Safety: callers below pair every slot with its return type, and the
        // signature was accepted by the class.
        let result = unsafe { self.slot::<Call<R>>(slot)(self.env, obj, method, args.as_ptr()) };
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
    /// Like `Intent.getIntExtra(name, otherwise)`.
    pub fn get_int_by_name(&self, obj: Object, method: &CStr, name: &str, otherwise: i32) -> Option<i32> {
        self.call(CALL_INT_METHOD_A, obj, method, c"(Ljava/lang/String;I)I", &[object(self.string(name)?), int(otherwise)])
    }
    pub fn run(&self, obj: Object, name: &CStr, signature: &CStr, args: &[i64]) -> Option<()> {
        self.call(CALL_VOID_METHOD_A, obj, name, signature, args)
    }
    pub fn float_field(&self, obj: Object, name: &CStr) -> Option<f32> {
        let field = self.member(GET_FIELD_ID, obj, name, c"F")?;
        let read: unsafe extern "C" fn(Env, Object, *mut c_void) -> f32 = unsafe { self.slot(GET_FLOAT_FIELD) };
        self.checked(unsafe { read(self.env, obj, field) })
    }

    /// `new Class(args)`
    pub fn new_object(&self, class: &CStr, signature: &CStr, args: &[i64]) -> Option<Object> {
        unsafe {
            let class = self.class(class)?;
            let constructor = self.member_of(GET_METHOD_ID, class, c"<init>", signature)?;
            self.not_null(self.slot::<Call<Object>>(NEW_OBJECT_A)(self.env, class, constructor, args.as_ptr()))
        }
    }

    /// `Class.method(args)`
    pub fn get_static(&self, class: &CStr, name: &CStr, signature: &CStr, args: &[i64]) -> Option<Object> {
        let class = self.class(class)?;
        let method = self.member_of(GET_STATIC_METHOD_ID, class, name, signature)?;
        self.not_null(unsafe { self.slot::<Call<Object>>(CALL_STATIC_OBJECT_METHOD_A)(self.env, class, method, args.as_ptr()) })
    }

    /// `Class.method(args)` for a method that returns an `int`.
    pub fn get_static_int(&self, class: &CStr, name: &CStr, signature: &CStr, args: &[i64]) -> Option<i32> {
        let class = self.class(class)?;
        let method = self.member_of(GET_STATIC_METHOD_ID, class, name, signature)?;
        self.checked(unsafe { self.slot::<Call<i32>>(CALL_STATIC_INT_METHOD_A)(self.env, class, method, args.as_ptr()) })
    }

    fn class(&self, name: &CStr) -> Option<Object> {
        let find: unsafe extern "C" fn(Env, *const i8) -> Object = unsafe { self.slot(FIND_CLASS) };
        self.not_null(unsafe { find(self.env, name.as_ptr().cast()) })
    }

    /// Whether the last call failed with an exception, rather than with null.
    pub fn has_thrown(&self) -> bool {
        !self.thrown.get().is_null()
    }

    /// Whether the last call threw this.
    pub fn threw(&self, class: &CStr) -> bool {
        let thrown = self.thrown.get();
        if thrown.is_null() {
            return false;
        }
        let is_one = self.class(class).is_some_and(|c| {
            let instance_of: unsafe extern "C" fn(Env, Object, Object) -> u8 = unsafe { self.slot(IS_INSTANCE_OF) };
            unsafe { instance_of(self.env, thrown, c) != 0 }
        });
        self.thrown.set(thrown);
        is_one
    }

    pub fn string(&self, text: &str) -> Option<Object> {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let new: unsafe extern "C" fn(Env, *const u16, i32) -> Object = self.slot(NEW_STRING);
            self.not_null(new(self.env, utf16.as_ptr(), utf16.len() as i32))
        }
    }

    pub fn text(&self, string: Object) -> Option<String> {
        unsafe {
            let length: unsafe extern "C" fn(Env, Object) -> i32 = self.slot(GET_STRING_LENGTH);
            let bytes: unsafe extern "C" fn(Env, Object) -> i32 = self.slot(GET_STRING_UTF_LENGTH);
            let read: unsafe extern "C" fn(Env, Object, i32, i32, *mut u8) = self.slot(GET_STRING_UTF_REGION);
            let size = usize::try_from(bytes(self.env, string)).ok()?;
            let mut out = vec![0; size + 1]; // some versions add a zero
            read(self.env, string, 0, length(self.env, string), out.as_mut_ptr());
            out.truncate(size);
            self.checked(String::from_utf8(out).ok())?
        }
    }

    pub fn string_array(&self, text: &str) -> Option<Object> {
        let (class, text) = (self.class(c"java/lang/String")?, self.string(text)?);
        let new: unsafe extern "C" fn(Env, i32, Object, Object) -> Object = unsafe { self.slot(NEW_OBJECT_ARRAY) };
        self.not_null(unsafe { new(self.env, 1, class, text) })
    }

    pub fn byte_array(&self, bytes: &[u8]) -> Option<Object> {
        unsafe {
            let new: unsafe extern "C" fn(Env, i32) -> Object = self.slot(NEW_BYTE_ARRAY);
            let array = self.not_null(new(self.env, bytes.len() as i32))?;
            let write: unsafe extern "C" fn(Env, Object, i32, i32, *const u8) = self.slot(SET_BYTE_ARRAY_REGION);
            write(self.env, array, 0, bytes.len() as i32, bytes.as_ptr());
            self.checked(array)
        }
    }

    pub fn bytes(&self, array: Object) -> Option<Vec<u8>> {
        unsafe {
            let length: unsafe extern "C" fn(Env, Object) -> i32 = self.slot(GET_ARRAY_LENGTH);
            let mut out = vec![0; usize::try_from(length(self.env, array)).ok()?];
            let read: unsafe extern "C" fn(Env, Object, i32, i32, *mut u8) = self.slot(GET_BYTE_ARRAY_REGION);
            read(self.env, array, 0, out.len() as i32, out.as_mut_ptr());
            self.checked(out)
        }
    }

    /// Keep an object beyond [`Jni::with`]. Must be released.
    pub fn keep(&self, obj: Object) -> Option<Object> {
        let keep: unsafe extern "C" fn(Env, Object) -> Object = unsafe { self.slot(NEW_GLOBAL_REF) };
        self.not_null(unsafe { keep(self.env, obj) })
    }
    pub fn release(&self, kept: Object) {
        unsafe {
            let delete: unsafe extern "C" fn(Env, Object) = self.slot(DELETE_GLOBAL_REF);
            delete(self.env, kept);
        }
    }
}
