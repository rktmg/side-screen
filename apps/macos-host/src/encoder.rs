//! VideoToolbox hardware video encoder — macOS 10.8+ H.264, 10.13+ H.265.
//!
//! # Callback ownership safety
//! VTCompressionSessionCreate's `outputCallbackRefCon` receives a leaked
//! `Box<Mutex<EncoderShared>>`. It is reclaimed ONLY after
//! `VTCompressionSessionInvalidate()` returns in `VtEncoder::drop()`.
//! This matches Apple's documented safe pattern.
//!
//! # H.264 / H.265 fallback
//! Attempts HEVC first, falls back to H.264.
//!
//! # Codec configuration data (SPS/PPS)
//! VT output is AVCC/HVCC format (4-byte length-prefix + NALU).
//! We convert to Annex-B (4-byte start-code 00 00 00 01 + NALU).
//! SPS/PPS/VPS are extracted from CMFormatDescription and must be delivered
//! to MediaCodec separately — NOT embedded in the first IDR frame.
//!
//! # NAL keyframe detection
//! H.264 IDR NAL type = 5 (0x05). SPS = type 7, PPS = type 8.
//! H.265 IDR_W_RADL = 19, IDR_N_LP = 20. SPS/PPS/VPS have different types.
//! We check the first NALU after the start code for IDR type only.
//! SPS/PPS NALUs are NOT keyframes — do not mark them as such.

#![allow(non_camel_case_types, non_upper_case_globals, dead_code)]

use anyhow::{bail, Result};
use sidescreen_video::{Codec, CodecConfig, EncodedFrame, VideoFormat};
use std::ffi::c_void;
use std::sync::Mutex;
use tracing::{info, warn};

// ── Type aliases ──────────────────────────────────────────────────────────
type OSStatus              = i32;
type VTCompressionSessionRef = *mut c_void;
type CMSampleBufferRef     = *mut c_void;
type CVImageBufferRef      = *mut c_void;
type CMFormatDescriptionRef = *mut c_void;
type CFDictionaryRef       = *mut c_void;
type CFStringRef           = *const c_void;
type CFNumberRef           = *mut c_void;
type CFAllocatorRef        = *mut c_void;
type CFTypeRef             = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CMTime {
    value:     i64,
    timescale: i32,
    flags:     u32,
    epoch:     i64,
}
impl CMTime {
    fn invalid() -> Self { Self::default() }
    fn micros(us: u64) -> Self {
        Self { value: us as i64, timescale: 1_000_000, flags: 1, epoch: 0 }
    }
}

// ── VideoToolbox ──────────────────────────────────────────────────────────
#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTCompressionSessionCreate(
        allocator: CFAllocatorRef,
        width: i32, height: i32, codec_type: u32,
        encoder_specification: CFDictionaryRef,
        source_image_buffer_attrs: CFDictionaryRef,
        compressed_data_allocator: CFAllocatorRef,
        output_callback: unsafe extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CMSampleBufferRef),
        output_callback_ref_con: *mut c_void,
        compression_session_out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(
        session: VTCompressionSessionRef,
        image_buffer: CVImageBufferRef,
        pts: CMTime, duration: CMTime,
        frame_props: CFDictionaryRef,
        source_ref_con: *mut c_void,
        flags_out: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(session: VTCompressionSessionRef, until: CMTime) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: VTCompressionSessionRef);
    fn VTSessionSetProperty(session: VTCompressionSessionRef, key: CFStringRef, value: CFTypeRef) -> OSStatus;
}

// ── CoreMedia ─────────────────────────────────────────────────────────────
#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetDataBuffer(sbuf: CMSampleBufferRef) -> *mut c_void;
    fn CMBlockBufferGetDataLength(bb: *mut c_void) -> usize;
    fn CMBlockBufferCopyDataBytes(bb: *mut c_void, offset: usize, len: usize, dst: *mut u8) -> OSStatus;
    fn CMSampleBufferGetFormatDescription(sbuf: CMSampleBufferRef) -> CMFormatDescriptionRef;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        desc: CMFormatDescriptionRef, index: usize,
        data: *mut *const u8, size: *mut usize, count: *mut usize, nal_len: *mut i32,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        desc: CMFormatDescriptionRef, index: usize,
        data: *mut *const u8, size: *mut usize, count: *mut usize, nal_len: *mut i32,
    ) -> OSStatus;
}

// ── CoreVideo ─────────────────────────────────────────────────────────────
#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferCreate(
        alloc: CFAllocatorRef, w: usize, h: usize, fmt: u32,
        attrs: CFDictionaryRef, out: *mut CVImageBufferRef,
    ) -> OSStatus;
    fn CVPixelBufferLockBaseAddress(pb: CVImageBufferRef, flags: u32) -> OSStatus;
    fn CVPixelBufferUnlockBaseAddress(pb: CVImageBufferRef, flags: u32) -> OSStatus;
    fn CVPixelBufferGetBaseAddress(pb: CVImageBufferRef) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(pb: CVImageBufferRef) -> usize;
    fn CVBufferRelease(buf: CVImageBufferRef);
}

// ── CoreFoundation ────────────────────────────────────────────────────────
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFNumberCreate(alloc: CFAllocatorRef, the_type: i64, val: *const c_void) -> CFNumberRef;
    fn CFDictionaryCreateMutable(
        alloc: CFAllocatorRef, cap: isize,
        key_cbs: *const c_void, val_cbs: *const c_void,
    ) -> CFDictionaryRef;
    fn CFDictionarySetValue(dict: CFDictionaryRef, key: CFTypeRef, val: CFTypeRef);
    fn CFStringCreateWithCString(alloc: CFAllocatorRef, s: *const u8, enc: u32) -> CFStringRef;
}

extern "C" {
    static kCFTypeDictionaryKeyCallBacks:   c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFBooleanTrue:  *const c_void;
    static kCFBooleanFalse: *const c_void;
}

const K_CF_NUMBER_SINT32:  i64 = 3;
const K_CF_NUMBER_SINT64:  i64 = 4;
const K_CF_STRING_UTF8:    u32 = 0x08000100;
const K_CV_PIXEL_FMT_BGRA: u32 = 0x42475241;
const K_CMV_H264:          u32 = 0x61766331;
const K_CMV_HEVC:          u32 = 0x68766331;

// ── CF helpers ────────────────────────────────────────────────────────────

unsafe fn cf_string(s: &[u8]) -> CFStringRef {
    CFStringCreateWithCString(std::ptr::null_mut(), s.as_ptr(), K_CF_STRING_UTF8)
}
unsafe fn cf_int32(v: i32) -> CFNumberRef {
    CFNumberCreate(std::ptr::null_mut(), K_CF_NUMBER_SINT32, &v as *const i32 as *const c_void)
}
unsafe fn cf_int64(v: i64) -> CFNumberRef {
    CFNumberCreate(std::ptr::null_mut(), K_CF_NUMBER_SINT64, &v as *const i64 as *const c_void)
}
unsafe fn make_dict() -> CFDictionaryRef {
    CFDictionaryCreateMutable(
        std::ptr::null_mut(), 0,
        &kCFTypeDictionaryKeyCallBacks as *const c_void,
        &kCFTypeDictionaryValueCallBacks as *const c_void,
    )
}

// ── AVCC → Annex-B conversion ─────────────────────────────────────────────

/// Convert VT's length-prefixed AVCC/HVCC NALUs to Annex-B start-code format.
/// Each NALU: [4-byte BE length][NALU bytes] → [00 00 00 01][NALU bytes]
pub fn avcc_to_annexb(avcc: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(avcc.len() + 16);
    let mut i = 0;
    while i + 4 <= avcc.len() {
        let nalu_len = u32::from_be_bytes([avcc[i], avcc[i+1], avcc[i+2], avcc[i+3]]) as usize;
        i += 4;
        if i + nalu_len > avcc.len() { break; }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&avcc[i..i + nalu_len]);
        i += nalu_len;
    }
    out
}

/// Determine if a first NALU in an Annex-B stream is an IDR frame.
///
/// H.264 NAL types (nal_unit_type = byte[4] & 0x1F):
///   1 = non-IDR slice, 5 = IDR slice, 7 = SPS, 8 = PPS
/// H.265 NAL types (nal_unit_type = (byte[4] >> 1) & 0x3F):
///   19 = IDR_W_RADL, 20 = IDR_N_LP, 32 = VPS, 33 = SPS, 34 = PPS
///
/// SPS/PPS/VPS are NOT IDR frames. Only types 5 (H.264) and 19/20 (H.265)
/// indicate a keyframe.
fn is_idr_annexb(annexb: &[u8], codec: Codec) -> bool {
    if annexb.len() <= 4 { return false; }
    // Skip the 4-byte start code
    let nal_byte = annexb[4];
    match codec {
        Codec::H264 => (nal_byte & 0x1F) == 5,  // IDR_SLICE only
        Codec::H265 => matches!((nal_byte >> 1) & 0x3F, 19 | 20), // IDR_W_RADL | IDR_N_LP
    }
}

// ── Parameter set extraction ───────────────────────────────────────────────

fn extract_h264_param_sets(desc: CMFormatDescriptionRef) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for idx in 0..2usize {
        let mut ptr: *const u8 = std::ptr::null();
        let mut sz = 0usize; let mut cnt = 0usize; let mut nal_len = 0i32;
        let st = unsafe {
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(desc, idx, &mut ptr, &mut sz, &mut cnt, &mut nal_len)
        };
        if st != 0 || ptr.is_null() { continue; }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, sz) });
    }
    if out.is_empty() { None } else { Some(out) }
}

fn extract_hevc_param_sets(desc: CMFormatDescriptionRef) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for idx in 0..3usize { // VPS=0, SPS=1, PPS=2
        let mut ptr: *const u8 = std::ptr::null();
        let mut sz = 0usize; let mut cnt = 0usize; let mut nal_len = 0i32;
        let st = unsafe {
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(desc, idx, &mut ptr, &mut sz, &mut cnt, &mut nal_len)
        };
        if st != 0 || ptr.is_null() { continue; }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, sz) });
    }
    if out.is_empty() { None } else { Some(out) }
}

// ── Shared encoder state ──────────────────────────────────────────────────

struct EncoderShared {
    frames:       Vec<EncodedFrame>,
    codec_config: Option<CodecConfig>,
    sequence:     u64,
    format:       VideoFormat,
    codec:        Codec,
    config_sent:  bool,
}

// ── VT output callback ────────────────────────────────────────────────────

/// # Safety
/// `ref_con` is a leaked `Box<Mutex<EncoderShared>>`.
/// Valid until `VTCompressionSessionInvalidate()` returns in `VtEncoder::drop()`.
unsafe extern "C" fn vt_callback(
    ref_con:     *mut c_void,
    _source_ref: *mut c_void,
    status:      OSStatus,
    _info:       u32,
    sbuf:        CMSampleBufferRef,
) {
    if status != 0 || sbuf.is_null() {
        if status != 0 { warn!("VT callback error: {status}"); }
        return;
    }

    let shared_mutex = unsafe { &*(ref_con as *const Mutex<EncoderShared>) };
    let mut shared   = match shared_mutex.lock() { Ok(g) => g, Err(_) => return };

    // Extract codec config (SPS/PPS) from CMFormatDescription on the first frame.
    if !shared.config_sent {
        let desc = unsafe { CMSampleBufferGetFormatDescription(sbuf) };
        if !desc.is_null() {
            let config_bytes = match shared.codec {
                Codec::H264 => extract_h264_param_sets(desc),
                Codec::H265 => extract_hevc_param_sets(desc),
            };
            if let Some(data) = config_bytes {
                shared.codec_config = Some(CodecConfig { codec: shared.codec, data });
                shared.config_sent  = true;
            }
        }
    }

    // Extract encoded bytes and convert AVCC→Annex-B.
    let annexb = unsafe {
        let bb  = CMSampleBufferGetDataBuffer(sbuf);
        if bb.is_null() { return; }
        let len = CMBlockBufferGetDataLength(bb);
        if len == 0 { return; }
        let mut raw = vec![0u8; len];
        if CMBlockBufferCopyDataBytes(bb, 0, len, raw.as_mut_ptr()) != 0 { return; }
        avcc_to_annexb(&raw)
    };
    if annexb.is_empty() { return; }

    // Keyframe detection: check for IDR NAL type only.
    // SPS (type 7) and PPS (type 8) are NOT keyframes.
    let keyframe = is_idr_annexb(&annexb, shared.codec);

    shared.sequence = shared.sequence.wrapping_add(1);
    let seq    = shared.sequence;
    let format = shared.format;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0);

    shared.frames.push(EncodedFrame {
        timestamp_micros: ts,
        sequence:  seq,
        keyframe,
        format,
        bytes: annexb,
    });
}

// ── VtEncoder ─────────────────────────────────────────────────────────────

pub struct VtEncoder {
    session:        VTCompressionSessionRef,
    shared_ptr:     *mut Mutex<EncoderShared>,
    format:         VideoFormat,
    force_keyframe: bool,
}

unsafe impl Send for VtEncoder {}

impl Drop for VtEncoder {
    fn drop(&mut self) {
        unsafe {
            // Flush pending output, then tear down. Invalidate guarantees no
            // further callbacks, so the shared state can be freed afterwards.
            VTCompressionSessionCompleteFrames(self.session, CMTime::invalid());
            VTCompressionSessionInvalidate(self.session);
            CFRelease(self.session as CFTypeRef);
            drop(Box::from_raw(self.shared_ptr));
        }
    }
}

impl VtEncoder {
    pub fn new(mut format: VideoFormat) -> Result<Self> {
        let candidates: &[Codec] = match format.codec {
            Codec::H265 => &[Codec::H265, Codec::H264],
            Codec::H264 => &[Codec::H264],
        };
        for &codec in candidates {
            format.codec = codec;
            match Self::create_session(format) {
                Ok(enc) => {
                    info!(codec = codec.as_str(), w = format.width, h = format.height, "VT encoder ready");
                    return Ok(enc);
                }
                Err(e) => warn!(codec = codec.as_str(), err = %e, "VT session failed"),
            }
        }
        bail!("All VideoToolbox codec attempts failed")
    }

    fn create_session(format: VideoFormat) -> Result<Self> {
        let codec_type = match format.codec { Codec::H264 => K_CMV_H264, Codec::H265 => K_CMV_HEVC };

        let shared = Box::new(Mutex::new(EncoderShared {
            frames: Vec::new(), codec_config: None, sequence: 0,
            format, codec: format.codec, config_sent: false,
        }));
        let shared_ptr = Box::into_raw(shared);

        let mut session: VTCompressionSessionRef = std::ptr::null_mut();
        let st = unsafe {
            // HEVC must be hardware-accelerated, otherwise fall back to H.264
            // (a 2014 Intel Mac has no HEVC encoder; software HEVC is far too
            // slow for real time). H.264 prefers hardware but may use software.
            let spec = make_dict();
            let key = cf_string(match format.codec {
                Codec::H265 => b"RequireHardwareAcceleratedVideoEncoder\0".as_slice(),
                Codec::H264 => b"EnableHardwareAcceleratedVideoEncoder\0".as_slice(),
            });
            CFDictionarySetValue(spec, key as CFTypeRef, kCFBooleanTrue as CFTypeRef);
            CFRelease(key as CFTypeRef);
            let st = VTCompressionSessionCreate(
                std::ptr::null_mut(),
                format.width as i32, format.height as i32,
                codec_type,
                spec, std::ptr::null_mut(), std::ptr::null_mut(),
                vt_callback, shared_ptr as *mut c_void, &mut session,
            );
            CFRelease(spec as CFTypeRef);
            st
        };
        if st != 0 || session.is_null() {
            unsafe { drop(Box::from_raw(shared_ptr)); }
            bail!("VTCompressionSessionCreate status={st}");
        }

        unsafe {
            // Real-time, low-latency encoding
            let k = cf_string(b"RealTime\0");
            VTSessionSetProperty(session, k, kCFBooleanTrue as CFTypeRef);
            CFRelease(k as CFTypeRef);

            let k = cf_string(b"AverageBitRate\0");
            let v = cf_int64(format.bitrate_bps as i64);
            VTSessionSetProperty(session, k, v as CFTypeRef);
            CFRelease(k as CFTypeRef); CFRelease(v as CFTypeRef);

            let k = cf_string(b"MaxKeyFrameIntervalDuration\0");
            let v = cf_int32(2);
            VTSessionSetProperty(session, k, v as CFTypeRef);
            CFRelease(k as CFTypeRef); CFRelease(v as CFTypeRef);

            let k = cf_string(b"AllowFrameReordering\0");
            VTSessionSetProperty(session, k, kCFBooleanFalse as CFTypeRef);
            CFRelease(k as CFTypeRef);

            // Ask for zero frames of encoder-side buffering (lowest latency).
            // Some encoders reject this key; the status is deliberately ignored.
            let k = cf_string(b"MaxFrameDelayCount\0");
            let v = cf_int32(0);
            VTSessionSetProperty(session, k, v as CFTypeRef);
            CFRelease(k as CFTypeRef); CFRelease(v as CFTypeRef);

            // Main profile is decodable by every Android hardware decoder.
            let k = cf_string(b"ProfileLevel\0");
            let v = cf_string(match format.codec {
                Codec::H264 => b"H264_Main_AutoLevel\0".as_slice(),
                Codec::H265 => b"HEVC_Main_AutoLevel\0".as_slice(),
            });
            VTSessionSetProperty(session, k, v as CFTypeRef);
            CFRelease(k as CFTypeRef); CFRelease(v as CFTypeRef);

            let k = cf_string(b"ExpectedFrameRate\0");
            let v = cf_int32(format.fps as i32);
            VTSessionSetProperty(session, k, v as CFTypeRef);
            CFRelease(k as CFTypeRef); CFRelease(v as CFTypeRef);
        }

        Ok(Self { session, shared_ptr, format, force_keyframe: false })
    }

    pub fn request_keyframe(&mut self) { self.force_keyframe = true; }

    pub fn actual_codec(&self) -> Codec { self.format.codec }

    pub fn take_codec_config(&mut self) -> Option<CodecConfig> {
        unsafe { (*self.shared_ptr).lock().ok().and_then(|mut s| s.codec_config.take()) }
    }

    pub fn format(&self) -> VideoFormat { self.format }

    /// Take every access unit the encoder has produced so far.
    /// VideoToolbox delivers output asynchronously on its own thread; the
    /// session loop calls this on every iteration so frames leave promptly
    /// without forcing a pipeline flush per frame.
    pub fn drain(&mut self) -> Vec<EncodedFrame> {
        match unsafe { (*self.shared_ptr).lock() } {
            Ok(mut shared) => std::mem::take(&mut shared.frames),
            Err(_) => Vec::new(),
        }
    }

    /// Submit one BGRA frame. Output is collected later with `drain()`.
    pub fn encode_bgra(&mut self, bgra: &[u8], width: u32, height: u32, timestamp_micros: u64) -> Result<()> {
        if width != self.format.width || height != self.format.height {
            bail!("frame size {width}x{height} does not match encoder {}x{}", self.format.width, self.format.height);
        }
        let stride = (self.format.width * 4) as usize;
        let needed = stride * self.format.height as usize;
        if bgra.len() < needed {
            bail!("BGRA buffer too small: {} < {needed}", bgra.len());
        }

        let mut pb: CVImageBufferRef = std::ptr::null_mut();
        let st = unsafe {
            CVPixelBufferCreate(
                std::ptr::null_mut(),
                self.format.width as usize, self.format.height as usize,
                K_CV_PIXEL_FMT_BGRA, std::ptr::null_mut(), &mut pb,
            )
        };
        if st != 0 || pb.is_null() { bail!("CVPixelBufferCreate failed: {st}"); }

        unsafe {
            CVPixelBufferLockBaseAddress(pb, 0);
            let dst_base = CVPixelBufferGetBaseAddress(pb);
            let dst_bpr  = CVPixelBufferGetBytesPerRow(pb);
            for row in 0..self.format.height as usize {
                std::ptr::copy_nonoverlapping(
                    bgra.as_ptr().add(row * stride),
                    dst_base.add(row * dst_bpr),
                    stride,
                );
            }
            CVPixelBufferUnlockBaseAddress(pb, 0);
        }

        let frame_props: CFDictionaryRef = if self.force_keyframe {
            self.force_keyframe = false;
            unsafe {
                let dict = make_dict();
                let key  = cf_string(b"ForceKeyFrame\0");
                CFDictionarySetValue(dict, key as CFTypeRef, kCFBooleanTrue as CFTypeRef);
                CFRelease(key as CFTypeRef);
                dict
            }
        } else {
            std::ptr::null_mut()
        };

        let mut flags = 0u32;
        let st = unsafe {
            VTCompressionSessionEncodeFrame(
                self.session, pb,
                CMTime::micros(timestamp_micros), CMTime::invalid(),
                frame_props, std::ptr::null_mut(), &mut flags,
            )
        };
        if !frame_props.is_null() { unsafe { CFRelease(frame_props as CFTypeRef); } }
        unsafe { CVBufferRelease(pb); }

        if st != 0 { bail!("VTCompressionSessionEncodeFrame status={st}"); }
        Ok(())
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avcc_to_annexb_single_nalu() {
        let avcc = vec![0, 0, 0, 3, 0x65, 0x00, 0x00];
        let result = avcc_to_annexb(&avcc);
        assert_eq!(&result[..4], &[0, 0, 0, 1]);
        assert_eq!(&result[4..], &[0x65, 0x00, 0x00]);
    }

    #[test]
    fn avcc_to_annexb_two_nalus() {
        let mut avcc = vec![0, 0, 0, 2, 0x67, 0x42]; // SPS
        avcc.extend_from_slice(&[0, 0, 0, 2, 0x68, 0xce]); // PPS
        let r = avcc_to_annexb(&avcc);
        assert_eq!(&r[..4],   &[0, 0, 0, 1]);
        assert_eq!(&r[4..6],  &[0x67, 0x42]);
        assert_eq!(&r[6..10], &[0, 0, 0, 1]);
        assert_eq!(&r[10..],  &[0x68, 0xce]);
    }

    #[test]
    fn avcc_to_annexb_empty() {
        assert!(avcc_to_annexb(&[]).is_empty());
    }

    #[test]
    fn idr_detection_h264() {
        // IDR slice (type 5): 0x65 & 0x1F == 5
        let idr = vec![0, 0, 0, 1, 0x65, 0x88];
        assert!(is_idr_annexb(&idr, Codec::H264));

        // SPS (type 7): 0x67 & 0x1F == 7 — NOT a keyframe
        let sps = vec![0, 0, 0, 1, 0x67, 0x42];
        assert!(!is_idr_annexb(&sps, Codec::H264));

        // Non-IDR slice (type 1): 0x41 & 0x1F == 1
        let non_idr = vec![0, 0, 0, 1, 0x41, 0x9A];
        assert!(!is_idr_annexb(&non_idr, Codec::H264));

        // PPS (type 8): NOT a keyframe
        let pps = vec![0, 0, 0, 1, 0x68, 0xce];
        assert!(!is_idr_annexb(&pps, Codec::H264));
    }

    #[test]
    fn idr_detection_h265() {
        // IDR_W_RADL: (byte[4] >> 1) & 0x3F == 19
        // NAL byte for IDR_W_RADL: (19 << 1) | 0 = 38 = 0x26
        let idr = vec![0, 0, 0, 1, 0x26, 0x01];
        assert!(is_idr_annexb(&idr, Codec::H265));

        // IDR_N_LP: (20 << 1) = 40 = 0x28
        let idr2 = vec![0, 0, 0, 1, 0x28, 0x01];
        assert!(is_idr_annexb(&idr2, Codec::H265));

        // SPS (type 33): (33 << 1) = 66 = 0x42 — NOT a keyframe
        let sps = vec![0, 0, 0, 1, 0x42, 0x01];
        assert!(!is_idr_annexb(&sps, Codec::H265));
    }

    #[test]
    fn idr_detection_too_short() {
        assert!(!is_idr_annexb(&[0, 0, 0, 1], Codec::H264));
        assert!(!is_idr_annexb(&[], Codec::H264));
    }
}
