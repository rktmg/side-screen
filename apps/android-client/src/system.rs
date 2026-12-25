//! What the app asks Android for through Java: hiding the system bars, and
//! the user's display and accessibility settings.

use crate::ffi::ANativeActivity;
use crate::jni::{int, object, Jni, Object};
use sidescreen_core::phone::Rotation;
use sidescreen_session::discovery::Usb;
use sidescreen_ui::Metrics;

/// LAYOUT_STABLE | LAYOUT_HIDE_NAVIGATION | LAYOUT_FULLSCREEN |
/// HIDE_NAVIGATION | FULLSCREEN | IMMERSIVE_STICKY
pub const FLAGS: i32 = 0x100 | 0x200 | 0x400 | 0x2 | 0x4 | 0x1000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Environment {
    pub metrics: Metrics,
    /// A screen reader such as TalkBack is in use.
    pub screen_reader: bool,
}

impl Default for Environment {
    fn default() -> Self {
        // Replaced before the first picture; 2 is right for many phones.
        Self { metrics: Metrics { density: 2.0, ..Metrics::default() }, screen_reader: false }
    }
}

fn decor_view(jni: &Jni, activity: Object) -> Option<Object> {
    let window = jni.get(activity, c"getWindow", c"()Landroid/view/Window;", &[])?;
    jni.get(window, c"getDecorView", c"()Landroid/view/View;", &[])
}

/// `None` if Android refused.
///
/// # Safety
/// Must be called on the activity's UI thread with a valid activity.
pub unsafe fn hide_system_bars(activity: *mut ANativeActivity) -> Option<()> {
    unsafe {
        Jni::with(activity, |jni, a| {
            jni.run(decor_view(jni, a)?, c"setSystemUiVisibility", c"(I)V", &[int(FLAGS)])
        })
    }
}

/// What is left of [`FLAGS`].
///
/// # Safety
/// Must be called on the activity's UI thread with a valid activity.
pub unsafe fn bar_flags(activity: *mut ANativeActivity) -> Option<i32> {
    unsafe { Jni::with(activity, |jni, a| jni.get_int(decor_view(jni, a)?, c"getSystemUiVisibility")) }
}

/// # Safety
/// Must be called on the activity's UI thread with a valid activity.
pub unsafe fn environment(activity: *mut ANativeActivity) -> Environment {
    let mut out = Environment::default();
    unsafe {
        Jni::with(activity, |jni, a| {
            let resources = jni.get(a, c"getResources", c"()Landroid/content/res/Resources;", &[])?;
            let display = jni.get(resources, c"getDisplayMetrics", c"()Landroid/util/DisplayMetrics;", &[])?;
            if let Some(d) = jni.float_field(display, c"density").filter(|d| *d > 0.0) {
                out.metrics.density = d;
            }
            let configuration = jni.get(resources, c"getConfiguration", c"()Landroid/content/res/Configuration;", &[])?;
            if let Some(f) = jni.float_field(configuration, c"fontScale").filter(|f| *f > 0.0) {
                out.metrics.font_scale = f;
            }
            Some(())
        });
        Jni::with(activity, |jni, a| {
            out.metrics.insets = cutout(jni, a)?;
            Some(())
        });
        Jni::with(activity, |jni, a| {
            let name = jni.string("accessibility")?;
            let manager = jni.get(a, c"getSystemService", c"(Ljava/lang/String;)Ljava/lang/Object;", &[object(name)])?;
            out.screen_reader = jni.get_bool(manager, c"isTouchExplorationEnabled")?;
            Some(())
        });
    }
    out
}

/// What Android knows about the cable. `None` for what it does not say.
///
/// # Safety
/// Must be called on the activity's UI thread with a valid activity.
pub unsafe fn usb(activity: *mut ANativeActivity) -> Usb {
    let debugging = unsafe {
        Jni::with(activity, |jni, a| {
            let resolver = jni.get(a, c"getContentResolver", c"()Landroid/content/ContentResolver;", &[])?;
            let args = [object(resolver), object(jni.string("adb_enabled")?), int(-1)];
            let signature = c"(Landroid/content/ContentResolver;Ljava/lang/String;I)I";
            jni.get_static_int(c"android/provider/Settings$Global", c"getInt", signature, &args)
        })
    };
    let power = unsafe {
        Jni::with(activity, |jni, a| {
            // Without a receiver this only returns what was announced last.
            let action = jni.string("android.intent.action.BATTERY_CHANGED")?;
            let filter = jni.new_object(c"android/content/IntentFilter", c"(Ljava/lang/String;)V", &[object(action)])?;
            let signature = c"(Landroid/content/BroadcastReceiver;Landroid/content/IntentFilter;)Landroid/content/Intent;";
            let battery = jni.get(a, c"registerReceiver", signature, &[0, object(filter)])?;
            jni.get_int_by_name(battery, c"getIntExtra", "plugged", -1)
        })
    };
    let known = |v: Option<i32>| v.filter(|v| *v >= 0).map(|v| v != 0);
    Usb { debugging: known(debugging), power: known(power) }
}

/// `None` if Android refused.
///
/// # Safety
/// Must be called on the activity's UI thread with a valid activity.
pub unsafe fn set_rotation(activity: *mut ANativeActivity, rotation: Rotation) -> Option<()> {
    // SCREEN_ORIENTATION_…
    let wish = match rotation {
        Rotation::Auto => 10,     // FULL_SENSOR, as in the manifest
        Rotation::Portrait => 7,  // SENSOR_PORTRAIT
        Rotation::Landscape => 6, // SENSOR_LANDSCAPE
    };
    unsafe { Jni::with(activity, |jni, a| jni.run(a, c"setRequestedOrientation", c"(I)V", &[int(wish)])) }
}

/// Pixels hidden by the camera: left, top, right, bottom. Android 9 and newer.
fn cutout(jni: &Jni, activity: Object) -> Option<[f32; 4]> {
    let view = decor_view(jni, activity)?;
    let insets = jni.get(view, c"getRootWindowInsets", c"()Landroid/view/WindowInsets;", &[])?;
    let cutout = jni.get(insets, c"getDisplayCutout", c"()Landroid/view/DisplayCutout;", &[])?;
    let mut out = [0.0; 4];
    let sides = [c"getSafeInsetLeft", c"getSafeInsetTop", c"getSafeInsetRight", c"getSafeInsetBottom"];
    for (side, name) in out.iter_mut().zip(sides) {
        *side = jni.get_int(cutout, name)? as f32;
    }
    Some(out)
}
