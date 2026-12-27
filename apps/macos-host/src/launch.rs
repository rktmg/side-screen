//! Starts Google's `adb` and nothing else, and without this app's permissions.

use crate::cf::{optional_symbol, Cf, CFTypeRef};
use sidescreen_base::{bail, Context, Result};
use sidescreen_usb::System;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

/// Signed by Google with a certificate that Apple has issued to it. The ten
/// characters are Google's team identifier. The numbers are Apple's marks of a
/// Developer ID certificate and its issuer.
const GOOGLE: &CStr = c"anchor apple generic \
    and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
    and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
    and certificate leaf[subject.OU] = \"EQHXZ8M8AV\"";

const UTF8: u32 = 0x0800_0100;
/// kSecCSCheckAllArchitectures, kSecCSStrictValidate
const THOROUGHLY: u32 = 1 | 1 << 4;

#[cfg_attr(target_vendor = "apple", link(name = "Security", kind = "framework"))]
extern "C" {
    fn SecStaticCodeCreateWithPath(path: CFTypeRef, flags: u32, out: *mut CFTypeRef) -> i32;
    fn SecRequirementCreateWithString(text: CFTypeRef, flags: u32, out: *mut CFTypeRef) -> i32;
    fn SecStaticCodeCheckValidity(code: CFTypeRef, flags: u32, requirement: CFTypeRef) -> i32;
}

#[cfg_attr(target_vendor = "apple", link(name = "CoreFoundation", kind = "framework"))]
extern "C" {
    fn CFStringCreateWithCString(alloc: CFTypeRef, text: *const c_char, encoding: u32) -> CFTypeRef;
    fn CFURLCreateFromFileSystemRepresentation(alloc: CFTypeRef, path: *const u8, length: isize, is_folder: u8) -> CFTypeRef;
}

// On macOS both types are pointers that the functions fill in.
type Attributes = *mut c_void;
type FileActions = *mut c_void;

extern "C" {
    fn posix_spawnattr_init(a: *mut Attributes) -> c_int;
    fn posix_spawnattr_destroy(a: *mut Attributes) -> c_int;
    fn posix_spawnattr_setflags(a: *mut Attributes, flags: i16) -> c_int;
    fn posix_spawn_file_actions_init(f: *mut FileActions) -> c_int;
    fn posix_spawn_file_actions_destroy(f: *mut FileActions) -> c_int;
    fn posix_spawn_file_actions_addopen(f: *mut FileActions, fd: c_int, path: *const c_char, flags: c_int, mode: u16) -> c_int;
    fn posix_spawn(
        pid: *mut i32, path: *const c_char, files: *const FileActions, attributes: *const Attributes,
        args: *const *const c_char, environment: *const *const c_char,
    ) -> c_int;
    fn waitpid(pid: i32, status: *mut c_int, options: c_int) -> i32;
    fn kill(pid: i32, signal: c_int) -> c_int;
}

/// Close every open file that is not mentioned.
const POSIX_SPAWN_CLOEXEC_DEFAULT: i16 = 0x4000;
const O_RDWR: c_int = 2;
const WNOHANG: c_int = 1;
const SIGKILL: c_int = 9;
const TIMEOUT: Duration = Duration::from_secs(20);

/// Makes the new program answer for itself. Otherwise macOS would treat it as a
/// part of this app, and Screen Recording and Accessibility would extend to it.
/// Apple does not document it; browsers and debuggers use it since macOS 10.14.
type Disclaim = unsafe extern "C" fn(*mut Attributes, c_int) -> c_int;

pub struct MacSystem;

impl System for MacSystem {
    fn check_signature(&self, program: &Path) -> Result<()> {
        let path = program.as_os_str().as_bytes();
        let made = |status: i32, what: CFTypeRef| unsafe { Cf::own(what) }.filter(|_| status == 0);
        unsafe {
            let url = Cf::own(CFURLCreateFromFileSystemRepresentation(null(), path.as_ptr(), path.len() as isize, 0));
            let url = url.context("adb's path")?;
            let text = Cf::own(CFStringCreateWithCString(null(), GOOGLE.as_ptr(), UTF8)).context("the signature rule")?;
            let (mut code, mut rule) = (null(), null());
            let status = SecStaticCodeCreateWithPath(url.get(), 0, &mut code);
            let code = made(status, code).context("adb's signature")?;
            let status = SecRequirementCreateWithString(text.get(), 0, &mut rule);
            let rule = made(status, rule).context("the signature rule")?;
            let status = SecStaticCodeCheckValidity(code.get(), THOROUGHLY, rule.get());
            if status != 0 {
                bail!("{} is not signed by Google ({status}). Install it with: brew install android-platform-tools", program.display());
            }
        }
        Ok(())
    }

    fn run(&self, program: &Path, args: &[&str]) -> Result<()> {
        let Some(disclaim) = (unsafe { optional_symbol::<Disclaim>(c"responsibility_spawnattrs_setdisclaim") }) else {
            bail!("this macOS cannot start it without SideScreen's permissions. Start it in Terminal with: adb start-server");
        };
        let text = |s: &[u8]| CString::new(s).context("a zero in an argument");
        let program = text(program.as_os_str().as_bytes())?;
        let mut arguments = vec![program.clone()];
        for a in args {
            arguments.push(text(a.as_bytes())?);
        }
        let environment = environment(|name| std::env::var_os(name).map(|v| v.as_bytes().to_vec()));
        let environment = environment.iter().map(|e| text(e)).collect::<Result<Vec<_>>>()?;
        let pointers = |list: &[CString]| -> Vec<*const c_char> { list.iter().map(|s| s.as_ptr()).chain([null()]).collect() };

        let ok = |status: c_int, what: &str| if status == 0 { Ok(()) } else { bail!("{what}: error {status}") };
        let mut pid = 0;
        unsafe {
            let (mut attributes, mut files) = (null_mut(), null_mut());
            ok(posix_spawnattr_init(&mut attributes), "posix_spawnattr_init")?;
            let mut attributes = Freed(attributes, posix_spawnattr_destroy);
            ok(posix_spawn_file_actions_init(&mut files), "posix_spawn_file_actions_init")?;
            let mut files = Freed(files, posix_spawn_file_actions_destroy);
            ok(posix_spawnattr_setflags(&mut attributes.0, POSIX_SPAWN_CLOEXEC_DEFAULT), "posix_spawnattr_setflags")?;
            ok(disclaim(&mut attributes.0, 1), "giving up responsibility")?;
            for fd in 0..3 {
                ok(posix_spawn_file_actions_addopen(&mut files.0, fd, c"/dev/null".as_ptr(), O_RDWR, 0), "/dev/null")?;
            }
            let status = posix_spawn(
                &mut pid, program.as_ptr(), &files.0, &attributes.0,
                pointers(&arguments).as_ptr(), pointers(&environment).as_ptr(),
            );
            ok(status, "posix_spawn")?;
        }
        wait_for(pid)
    }
}

/// Only what adb needs. In particular nothing that makes the system load other
/// code into it.
fn environment(value: impl Fn(&str) -> Option<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut out = vec![b"PATH=/usr/bin:/bin:/usr/sbin:/sbin".to_vec()];
    for name in ["HOME", "USER", "TMPDIR", "ANDROID_ADB_SERVER_PORT"] {
        out.extend(value(name).map(|v| [name.as_bytes(), b"=", &v].concat()));
    }
    out
}

/// `adb start-server` ends as soon as the server runs in the background.
fn wait_for(pid: i32) -> Result<()> {
    let until = Instant::now() + TIMEOUT;
    let mut status = 0;
    loop {
        match unsafe { waitpid(pid, &mut status, WNOHANG) } {
            0 if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            0 => {
                unsafe {
                    kill(pid, SIGKILL);
                    waitpid(pid, &mut status, 0);
                }
                bail!("it does not answer");
            }
            n if n == pid && status == 0 => return Ok(()),
            n if n == pid => bail!("it ended with status {status}"),
            _ => return Err(std::io::Error::last_os_error()).context("waitpid"),
        }
    }
}

/// Something that `posix_spawn` works with, and how to free it.
struct Freed(*mut c_void, unsafe extern "C" fn(*mut *mut c_void) -> c_int);
impl Drop for Freed {
    fn drop(&mut self) {
        unsafe { (self.1)(&mut self.0) };
    }
}

/// Apple's programs for the setup that the user asks for.
fn apple(program: &str, args: &[&std::ffi::OsStr]) -> Result<()> {
    let output = std::process::Command::new(program).args(args).env_clear().output().context(program)?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

impl sidescreen_usb::setup::Tools for MacSystem {
    fn download(&self, url: &str, to: &Path) -> Result<()> {
        let fixed = ["--fail", "--silent", "--show-error", "--location", "--proto", "=https", "--proto-redir", "=https", "--max-time", "600", "--output"];
        let mut args: Vec<&std::ffi::OsStr> = fixed.iter().map(std::ffi::OsStr::new).collect();
        args.extend([to.as_os_str(), url.as_ref()]);
        apple("/usr/bin/curl", &args)
    }

    fn unzip(&self, archive: &Path, into: &Path) -> Result<()> {
        apple("/usr/bin/ditto", &["-x".as_ref(), "-k".as_ref(), archive.as_os_str(), into.as_os_str()])
    }

    /// Only for an `adb` whose signature was checked. It gets the same small
    /// environment as the server.
    fn output(&self, program: &Path, args: &[&str]) -> Result<String> {
        let mut command = std::process::Command::new(program);
        command.args(args).env_clear();
        for name in ["HOME", "USER", "TMPDIR", "ANDROID_ADB_SERVER_PORT"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let output = command.output().context("adb")?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        if !output.status.success() && text.trim().is_empty() {
            bail!("adb ended with {}", output.status);
        }
        Ok(text)
    }
}
