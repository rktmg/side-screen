//! A captured picture that stays on the GPU.

use crate::cf::{CFRetain, CFTypeRef, Cf};
use std::ptr::null;

#[cfg_attr(target_vendor = "apple", link(name = "IOSurface", kind = "framework"))]
extern "C" {
    fn IOSurfaceIncrementUseCount(s: CFTypeRef);
    fn IOSurfaceDecrementUseCount(s: CFTypeRef);
}
#[cfg_attr(target_vendor = "apple", link(name = "CoreVideo", kind = "framework"))]
extern "C" {
    fn CVPixelBufferCreateWithIOSurface(alloc: CFTypeRef, s: CFTypeRef, attrs: CFTypeRef, out: *mut CFTypeRef) -> i32;
}

/// Holds an IOSurface "in use" so the capture does not draw into it again
/// while it is being encoded or kept for repetition.
pub struct Surface {
    surface: Cf,
    pixels: Cf,
    timestamp_micros: u64,
}

impl Surface {
    /// # Safety
    /// `surface` must be a valid IOSurfaceRef.
    pub unsafe fn new(surface: CFTypeRef, timestamp_micros: u64) -> Option<Self> {
        unsafe {
            let mut pixels = null();
            if CVPixelBufferCreateWithIOSurface(null(), surface, null(), &mut pixels) != 0 {
                return None;
            }
            let pixels = Cf::own(pixels)?;
            let surface = Cf::own(CFRetain(surface))?;
            IOSurfaceIncrementUseCount(surface.get());
            Some(Self { surface, pixels, timestamp_micros })
        }
    }
    pub fn pixel_buffer(&self) -> CFTypeRef {
        self.pixels.get()
    }
    pub fn timestamp_micros(&self) -> u64 {
        self.timestamp_micros
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { IOSurfaceDecrementUseCount(self.surface.get()) };
    }
}
