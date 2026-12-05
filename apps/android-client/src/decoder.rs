//! Android hardware video decoding: AMediaCodec → AImageReader → RGBA.
//!
//! # Why AImageReader (fixes the "black screen" design bug)
//! The previous revision asked MediaCodec to render straight into the
//! NativeActivity's ANativeWindow. Slint already renders its UI into that same
//! window through EGL, and an Android surface accepts only one producer, so
//! `AMediaCodec_configure` would fail (or the UI would be destroyed).
//!
//! Now MediaCodec renders into a private `AImageReader` surface (YUV_420_888).
//! The newest decoded image is converted to RGBA and shown by Slint as an
//! ordinary `Image`. This also makes the decoder independent of the activity
//! window's lifecycle (pause/resume/rotate never invalidates the decoder).
//!
//! # Codec-specific data
//! H.264: `csd-0` = SPS, `csd-1` = PPS. H.265: `csd-0` = VPS+SPS+PPS.
//! (See `sidescreen_video::mediacodec_csd`.)

use anyhow::Result;
use sidescreen_video::Codec;

/// A decoded frame converted to RGBA8, ready for display.
pub struct RgbaFrame {
    pub width:  u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[cfg(target_os = "android")]
pub use android::VideoDecoder;

#[cfg(not(target_os = "android"))]
pub struct VideoDecoder;

#[cfg(not(target_os = "android"))]
impl VideoDecoder {
    pub fn new(_: Codec, _: u32, _: u32, _: &[u8], _: Option<&[u8]>) -> Result<Self> {
        anyhow::bail!("MediaCodec is only available on Android")
    }
    pub fn decode(&mut self, _: &[u8], _: u64, _: bool) -> Result<()> { Ok(()) }
    pub fn latest_frame(&mut self, _: impl FnOnce(u32, u32) -> Option<Vec<u8>>) -> Option<RgbaFrame> { None }
}

#[cfg(target_os = "android")]
mod android {
    #![allow(non_camel_case_types)]
    use super::RgbaFrame;
    use anyhow::{bail, Result};
    use sidescreen_video::{yuv420_to_rgba, Codec, Plane};
    use std::ffi::c_void;
    use tracing::{info, warn};

    type AMediaCodec    = c_void;
    type AMediaFormat   = c_void;
    type ANativeWindow  = c_void;
    type AImageReader   = c_void;
    type AImage         = c_void;
    type media_status_t = i32;

    const AMEDIA_OK: media_status_t = 0;
    const AMEDIACODEC_BUFFER_FLAG_KEY_FRAME: u32 = 1;
    const AMEDIACODEC_INFO_TRY_AGAIN_LATER: isize = -1;
    const AIMAGE_FORMAT_YUV_420_888: i32 = 0x23;
    const READER_MAX_IMAGES: i32 = 4;

    #[repr(C)]
    #[derive(Default)]
    struct AMediaCodecBufferInfo {
        offset: i32,
        size: i32,
        presentation_time_us: i64,
        flags: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct AImageCropRect { left: i32, top: i32, right: i32, bottom: i32 }

    #[link(name = "mediandk")]
    unsafe extern "C" {
        fn AMediaCodec_createDecoderByType(mime: *const u8) -> *mut AMediaCodec;
        fn AMediaCodec_configure(codec: *mut AMediaCodec, fmt: *const AMediaFormat,
            surf: *mut ANativeWindow, crypto: *mut c_void, flags: u32) -> media_status_t;
        fn AMediaCodec_start(codec: *mut AMediaCodec) -> media_status_t;
        fn AMediaCodec_stop(codec: *mut AMediaCodec) -> media_status_t;
        fn AMediaCodec_delete(codec: *mut AMediaCodec) -> media_status_t;
        fn AMediaCodec_dequeueInputBuffer(codec: *mut AMediaCodec, timeout_us: i64) -> isize;
        fn AMediaCodec_getInputBuffer(codec: *mut AMediaCodec, idx: usize, out_size: *mut usize) -> *mut u8;
        fn AMediaCodec_queueInputBuffer(codec: *mut AMediaCodec, idx: usize, offset: isize,
            size: usize, pts_us: u64, flags: u32) -> media_status_t;
        fn AMediaCodec_dequeueOutputBuffer(codec: *mut AMediaCodec,
            info: *mut AMediaCodecBufferInfo, timeout_us: i64) -> isize;
        fn AMediaCodec_releaseOutputBuffer(codec: *mut AMediaCodec, idx: usize, render: bool) -> media_status_t;

        fn AMediaFormat_new() -> *mut AMediaFormat;
        fn AMediaFormat_delete(fmt: *mut AMediaFormat) -> media_status_t;
        fn AMediaFormat_setString(fmt: *mut AMediaFormat, name: *const u8, val: *const u8);
        fn AMediaFormat_setInt32(fmt: *mut AMediaFormat, name: *const u8, val: i32);
        fn AMediaFormat_setBuffer(fmt: *mut AMediaFormat, name: *const u8, data: *const c_void, size: usize);

        fn AImageReader_new(w: i32, h: i32, format: i32, max_images: i32, reader: *mut *mut AImageReader) -> media_status_t;
        fn AImageReader_delete(reader: *mut AImageReader);
        fn AImageReader_getWindow(reader: *mut AImageReader, window: *mut *mut ANativeWindow) -> media_status_t;
        fn AImageReader_acquireLatestImage(reader: *mut AImageReader, image: *mut *mut AImage) -> media_status_t;

        fn AImage_delete(image: *mut AImage);
        fn AImage_getWidth(image: *const AImage, w: *mut i32) -> media_status_t;
        fn AImage_getHeight(image: *const AImage, h: *mut i32) -> media_status_t;
        fn AImage_getCropRect(image: *const AImage, rect: *mut AImageCropRect) -> media_status_t;
        fn AImage_getPlaneRowStride(image: *const AImage, plane: i32, stride: *mut i32) -> media_status_t;
        fn AImage_getPlanePixelStride(image: *const AImage, plane: i32, stride: *mut i32) -> media_status_t;
        fn AImage_getPlaneData(image: *const AImage, plane: i32, data: *mut *mut u8, len: *mut i32) -> media_status_t;
    }

    pub struct VideoDecoder {
        codec:  *mut AMediaCodec,
        reader: *mut AImageReader,
        width:  u32,
        height: u32,
    }

    // The decoder is created, used and dropped on the session thread only.
    unsafe impl Send for VideoDecoder {}

    impl Drop for VideoDecoder {
        fn drop(&mut self) {
            unsafe {
                if !self.codec.is_null() {
                    AMediaCodec_stop(self.codec);
                    AMediaCodec_delete(self.codec);
                }
                // Delete the reader only after the codec stopped using its surface.
                if !self.reader.is_null() { AImageReader_delete(self.reader); }
            }
        }
    }

    impl VideoDecoder {
        pub fn new(codec: Codec, width: u32, height: u32, csd0: &[u8], csd1: Option<&[u8]>) -> Result<Self> {
            if csd0.is_empty() { bail!("missing codec parameter sets"); }
            let (mime, label): (&[u8], &str) = match codec {
                Codec::H264 => (b"video/avc\0", "H.264"),
                Codec::H265 => (b"video/hevc\0", "H.265"),
            };

            let mut dec = Self { codec: std::ptr::null_mut(), reader: std::ptr::null_mut(), width, height };

            unsafe {
                let st = AImageReader_new(width as i32, height as i32, AIMAGE_FORMAT_YUV_420_888,
                    READER_MAX_IMAGES, &mut dec.reader);
                if st != AMEDIA_OK || dec.reader.is_null() { bail!("AImageReader_new failed: {st}"); }
                let mut window: *mut ANativeWindow = std::ptr::null_mut();
                let st = AImageReader_getWindow(dec.reader, &mut window);
                if st != AMEDIA_OK || window.is_null() { bail!("AImageReader_getWindow failed: {st}"); }

                dec.codec = AMediaCodec_createDecoderByType(mime.as_ptr());
                if dec.codec.is_null() { bail!("no {label} hardware decoder on this device"); }

                let fmt = AMediaFormat_new();
                if fmt.is_null() { bail!("AMediaFormat_new failed"); }
                AMediaFormat_setString(fmt, b"mime\0".as_ptr(), mime.as_ptr());
                AMediaFormat_setInt32(fmt, b"width\0".as_ptr(), width as i32);
                AMediaFormat_setInt32(fmt, b"height\0".as_ptr(), height as i32);
                AMediaFormat_setBuffer(fmt, b"csd-0\0".as_ptr(), csd0.as_ptr().cast(), csd0.len());
                if let Some(c1) = csd1 {
                    AMediaFormat_setBuffer(fmt, b"csd-1\0".as_ptr(), c1.as_ptr().cast(), c1.len());
                }
                AMediaFormat_setInt32(fmt, b"low-latency\0".as_ptr(), 1); // Android 11+, ignored before
                AMediaFormat_setInt32(fmt, b"priority\0".as_ptr(), 0);    // real-time

                let st = AMediaCodec_configure(dec.codec, fmt, window, std::ptr::null_mut(), 0);
                AMediaFormat_delete(fmt);
                if st != AMEDIA_OK { bail!("AMediaCodec_configure failed: {st}"); }
                let st = AMediaCodec_start(dec.codec);
                if st != AMEDIA_OK { bail!("AMediaCodec_start failed: {st}"); }
            }
            info!(codec = label, width, height, "MediaCodec decoder started (AImageReader output)");
            Ok(dec)
        }

        fn drain_output(&mut self) {
            let mut info = AMediaCodecBufferInfo::default();
            loop {
                let idx = unsafe { AMediaCodec_dequeueOutputBuffer(self.codec, &mut info, 0) };
                if idx >= 0 {
                    // render=true sends the buffer to the AImageReader surface.
                    unsafe { AMediaCodec_releaseOutputBuffer(self.codec, idx as usize, true); }
                } else if idx == AMEDIACODEC_INFO_TRY_AGAIN_LATER {
                    break;
                }
                // -2 (format changed) / -3 (buffers changed): keep draining.
                else if idx < -3 {
                    warn!("dequeueOutputBuffer: {idx}");
                    break;
                }
            }
        }

        /// Queue one complete access unit and push any finished output to the reader.
        pub fn decode(&mut self, access_unit: &[u8], pts_us: u64, keyframe: bool) -> Result<()> {
            let mut idx = unsafe { AMediaCodec_dequeueInputBuffer(self.codec, 2_000) };
            if idx < 0 {
                // Free the codec by draining output, then try once more.
                self.drain_output();
                idx = unsafe { AMediaCodec_dequeueInputBuffer(self.codec, 8_000) };
                if idx < 0 {
                    warn!("decoder input full — frame dropped");
                    return Ok(());
                }
            }
            let mut cap = 0usize;
            let buf = unsafe { AMediaCodec_getInputBuffer(self.codec, idx as usize, &mut cap) };
            if buf.is_null() { bail!("getInputBuffer returned null"); }
            if access_unit.len() > cap {
                unsafe { AMediaCodec_queueInputBuffer(self.codec, idx as usize, 0, 0, pts_us, 0); }
                bail!("access unit ({} B) larger than decoder input buffer ({cap} B)", access_unit.len());
            }
            unsafe {
                std::ptr::copy_nonoverlapping(access_unit.as_ptr(), buf, access_unit.len());
                let flags = if keyframe { AMEDIACODEC_BUFFER_FLAG_KEY_FRAME } else { 0 };
                let st = AMediaCodec_queueInputBuffer(self.codec, idx as usize, 0, access_unit.len(), pts_us, flags);
                if st != AMEDIA_OK { bail!("queueInputBuffer failed: {st}"); }
            }
            self.drain_output();
            Ok(())
        }

        /// Convert the newest decoded image (if any) to RGBA.
        /// `alloc(width, height)` supplies the output buffer — it may return
        /// `None` to skip conversion (e.g. the UI has not shown the previous
        /// frame yet); the image is still consumed so the reader never stalls.
        pub fn latest_frame(&mut self, alloc: impl FnOnce(u32, u32) -> Option<Vec<u8>>) -> Option<RgbaFrame> {
            self.drain_output();
            let mut img: *mut AImage = std::ptr::null_mut();
            let st = unsafe { AImageReader_acquireLatestImage(self.reader, &mut img) };
            if st != AMEDIA_OK || img.is_null() { return None; }
            let out = unsafe { self.convert(img, alloc) };
            unsafe { AImage_delete(img); }
            out
        }

        unsafe fn convert(&self, img: *mut AImage, alloc: impl FnOnce(u32, u32) -> Option<Vec<u8>>) -> Option<RgbaFrame> {
            unsafe {
                let (mut iw, mut ih) = (0i32, 0i32);
                AImage_getWidth(img, &mut iw);
                AImage_getHeight(img, &mut ih);
                let mut crop = AImageCropRect::default();
                let (w, h) = if AImage_getCropRect(img, &mut crop) == AMEDIA_OK
                    && crop.right > crop.left && crop.bottom > crop.top {
                    ((crop.right - crop.left) as u32, (crop.bottom - crop.top) as u32)
                } else {
                    (iw.max(0) as u32, ih.max(0) as u32)
                };
                let (w, h) = (w.min(self.width).max(2), h.min(self.height).max(2));

                let mut planes = [Plane { data: &[], row_stride: 0, pixel_stride: 1 }; 3];
                for (i, p) in planes.iter_mut().enumerate() {
                    let (mut data, mut len, mut rs, mut ps) = (std::ptr::null_mut(), 0i32, 0i32, 0i32);
                    if AImage_getPlaneData(img, i as i32, &mut data, &mut len) != AMEDIA_OK || data.is_null() { return None; }
                    if AImage_getPlaneRowStride(img, i as i32, &mut rs) != AMEDIA_OK { return None; }
                    if AImage_getPlanePixelStride(img, i as i32, &mut ps) != AMEDIA_OK { return None; }
                    *p = Plane {
                        data: std::slice::from_raw_parts(data, len.max(0) as usize),
                        row_stride: rs.max(0) as usize,
                        pixel_stride: ps.max(1) as usize,
                    };
                }

                let mut pixels = alloc(w, h)?;
                if pixels.len() < (w * h * 4) as usize { pixels.resize((w * h * 4) as usize, 0); }
                if !yuv420_to_rgba(planes[0], planes[1], planes[2], w as usize, h as usize, &mut pixels) {
                    warn!("YUV image layout not understood — frame skipped");
                    return None;
                }
                Some(RgbaFrame { width: w, height: h, pixels })
            }
        }
    }
}
