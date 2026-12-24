//! VideoToolbox encoder. HEVC only where the Mac encodes it in hardware,
//! otherwise H.264.
//!
//! Output arrives on a VideoToolbox thread and goes straight to the session's
//! [`VideoOutput`]; nothing waits for the next captured frame.

use crate::cf::{self, CFTypeRef, Cf};
use crate::surface::Surface;
use sidescreen_base::{bail, info, warn, Result};
use sidescreen_session::host::VideoOutput;
use sidescreen_video::{Codec, CodecConfig, EncodedFrame, VideoFormat};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}
const INVALID_TIME: CMTime = CMTime { value: 0, timescale: 0, flags: 0, epoch: 0 };

type OutputCallback = unsafe extern "C" fn(*mut c_void, *mut c_void, i32, u32, CFTypeRef);

#[cfg_attr(target_vendor = "apple", link(name = "VideoToolbox", kind = "framework"))]
extern "C" {
    fn VTCompressionSessionCreate(
        alloc: CFTypeRef, width: i32, height: i32, codec: u32, spec: CFTypeRef, source_attrs: CFTypeRef,
        data_alloc: CFTypeRef, callback: OutputCallback, context: *mut c_void, out: *mut CFTypeRef,
    ) -> i32;
    fn VTCompressionSessionEncodeFrame(
        s: CFTypeRef, image: CFTypeRef, pts: CMTime, duration: CMTime, props: CFTypeRef,
        frame_context: *mut c_void, flags_out: *mut u32,
    ) -> i32;
    fn VTCompressionSessionPrepareToEncodeFrames(s: CFTypeRef) -> i32;
    fn VTCompressionSessionCompleteFrames(s: CFTypeRef, until: CMTime) -> i32;
    fn VTCompressionSessionInvalidate(s: CFTypeRef);
    fn VTSessionSetProperty(s: CFTypeRef, key: CFTypeRef, value: CFTypeRef) -> i32;

    static kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: CFTypeRef;
    static kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: CFTypeRef;
    static kVTCompressionPropertyKey_RealTime: CFTypeRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFTypeRef;
    static kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: CFTypeRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFTypeRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFTypeRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFTypeRef;
    static kVTProfileLevel_H264_Main_AutoLevel: CFTypeRef;
    static kVTProfileLevel_HEVC_Main_AutoLevel: CFTypeRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFTypeRef;
}

type ParameterSetFn = unsafe extern "C" fn(CFTypeRef, usize, *mut *const u8, *mut usize, *mut usize, *mut i32) -> i32;

#[cfg_attr(target_vendor = "apple", link(name = "CoreMedia", kind = "framework"))]
extern "C" {
    fn CMSampleBufferGetDataBuffer(s: CFTypeRef) -> CFTypeRef;
    fn CMSampleBufferGetFormatDescription(s: CFTypeRef) -> CFTypeRef;
    fn CMBlockBufferGetDataLength(b: CFTypeRef) -> usize;
    fn CMBlockBufferCopyDataBytes(b: CFTypeRef, offset: usize, len: usize, dst: *mut c_void) -> i32;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        d: CFTypeRef, index: usize, data: *mut *const u8, size: *mut usize, count: *mut usize, nal_len: *mut i32,
    ) -> i32;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        d: CFTypeRef, index: usize, data: *mut *const u8, size: *mut usize, count: *mut usize, nal_len: *mut i32,
    ) -> i32;
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

// ── Bitstream helpers ─────────────────────────────────────────────────────

/// Convert VideoToolbox's length-prefixed NAL units to Annex-B and report
/// whether the picture is a keyframe. All units are examined: VideoToolbox
/// usually puts an SEI unit in front of the actual picture data.
fn to_annexb(avcc: &[u8], codec: Codec) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(avcc.len() + 16);
    let mut keyframe = false;
    let mut rest = avcc;
    while let Some((len, tail)) = rest.split_first_chunk::<4>() {
        let len = u32::from_be_bytes(*len) as usize;
        let Some(nal) = tail.get(..len) else { break };
        rest = &tail[len..];
        let Some(&first) = nal.first() else { continue };
        keyframe |= match codec {
            Codec::H264 => first & 0x1f == 5,                      // IDR slice
            Codec::H265 => (16..=21).contains(&((first >> 1) & 0x3f)), // IRAP pictures
        };
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(nal);
    }
    (out, keyframe)
}

fn parameter_sets(format: CFTypeRef, codec: Codec) -> Option<Vec<u8>> {
    let get: ParameterSetFn = match codec {
        Codec::H264 => CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
        Codec::H265 => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex,
    };
    let mut out = Vec::new();
    let (mut index, mut count) = (0, 1);
    while index < count {
        let (mut data, mut size) = (null(), 0);
        let st = unsafe { get(format, index, &mut data, &mut size, &mut count, null_mut()) };
        if st != 0 || data.is_null() {
            return None;
        }
        out.extend_from_slice(&START_CODE);
        // Safety: valid as long as the format description, i.e. this call.
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(data, size) });
        index += 1;
    }
    (!out.is_empty()).then_some(out)
}

// ── Encoder ───────────────────────────────────────────────────────────────

struct Shared {
    out: VideoOutput,
    format: VideoFormat,
    /// Parameter sets sent last, to detect changes.
    params: Mutex<Vec<u8>>,
    sequence: AtomicU64,
}

pub struct Encoder {
    session: Cf,
    shared: *mut Shared,
    format: VideoFormat,
}

// Safety: VTCompressionSession is thread-safe; `shared` is only freed in Drop.
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

unsafe extern "C" fn on_output(context: *mut c_void, frame: *mut c_void, status: i32, _: u32, sample: CFTypeRef) {
    // Safety: created by `encode`; the callback runs exactly once per frame.
    let surface = unsafe { Arc::from_raw(frame.cast::<Surface>().cast_const()) };
    let shared = unsafe { &*context.cast::<Shared>() };
    if status != 0 {
        warn!("encoder error {status}");
        return;
    }
    if sample.is_null() {
        return; // dropped by the encoder
    }
    let codec = shared.format.codec;
    let data = unsafe {
        let block = CMSampleBufferGetDataBuffer(sample);
        if block.is_null() {
            return;
        }
        let mut raw = vec![0u8; CMBlockBufferGetDataLength(block)];
        if CMBlockBufferCopyDataBytes(block, 0, raw.len(), raw.as_mut_ptr().cast()) != 0 {
            return;
        }
        raw
    };
    let (bytes, keyframe) = to_annexb(&data, codec);
    if bytes.is_empty() {
        return;
    }
    if keyframe {
        let params = parameter_sets(unsafe { CMSampleBufferGetFormatDescription(sample) }, codec);
        if let (Some(params), Ok(mut last)) = (params, shared.params.lock()) {
            if *last != params {
                last.clone_from(&params);
                shared.out.codec_config(CodecConfig { codec, data: params });
            }
        }
    }
    shared.out.frame(EncodedFrame {
        timestamp_micros: surface.timestamp_micros(),
        sequence: shared.sequence.fetch_add(1, Ordering::Relaxed),
        keyframe,
        format: shared.format,
        bytes,
    });
}

impl Encoder {
    pub fn new(mut format: VideoFormat, out: &VideoOutput) -> Result<Self> {
        if format.codec == Codec::H265 {
            match Self::create(format, out) {
                Ok(e) => return Ok(e),
                Err(e) => info!("No hardware HEVC encoder ({e}); using H.264"),
            }
        }
        format.codec = Codec::H264;
        Self::create(format, out)
    }

    fn create(format: VideoFormat, out: &VideoOutput) -> Result<Self> {
        let (codec_type, spec_key, profile) = unsafe {
            match format.codec {
                // 'avc1'
                Codec::H264 => (0x6176_6331, kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder, kVTProfileLevel_H264_Main_AutoLevel),
                // 'hvc1'; software HEVC would be far too slow for live video
                Codec::H265 => (0x6876_6331, kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder, kVTProfileLevel_HEVC_Main_AutoLevel),
            }
        };
        let shared = Box::into_raw(Box::new(Shared {
            out: out.clone(),
            format,
            params: Mutex::new(Vec::new()),
            sequence: AtomicU64::new(0),
        }));
        let spec = cf::dictionary(&[(spec_key, cf::boolean(true))]);
        let mut session = null();
        let st = unsafe {
            VTCompressionSessionCreate(
                null(), format.width as i32, format.height as i32, codec_type, spec.get(), null(), null(),
                on_output, shared.cast(), &mut session,
            )
        };
        let session = match unsafe { Cf::own(session) } {
            Some(s) if st == 0 => s,
            _ => {
                drop(unsafe { Box::from_raw(shared) });
                bail!("video encoder unavailable (error {st})");
            }
        };
        let encoder = Self { session, shared, format };

        let set = |key: CFTypeRef, value: CFTypeRef, what: &str| {
            let st = unsafe { VTSessionSetProperty(encoder.session.get(), key, value) };
            if st != 0 {
                info!("encoder ignores {what} ({st})");
            }
        };
        unsafe {
            set(kVTCompressionPropertyKey_RealTime, cf::boolean(true), "RealTime");
            set(kVTCompressionPropertyKey_AllowFrameReordering, cf::boolean(false), "AllowFrameReordering");
            set(kVTCompressionPropertyKey_ProfileLevel, profile, "ProfileLevel");
            set(kVTCompressionPropertyKey_AverageBitRate, cf::int(format.bitrate_bps as i32).get(), "AverageBitRate");
            set(kVTCompressionPropertyKey_ExpectedFrameRate, cf::int(i32::from(format.fps)).get(), "ExpectedFrameRate");
            // The cable loses nothing, so periodic keyframes are only a safety net.
            set(kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, cf::int(10).get(), "MaxKeyFrameIntervalDuration");
            VTCompressionSessionPrepareToEncodeFrames(encoder.session.get());
        }
        info!("Encoder ready: {}x{} {}", format.width, format.height, format.codec.as_str());
        Ok(encoder)
    }

    pub fn format(&self) -> VideoFormat {
        self.format
    }

    /// Queue one picture. `pts_micros` must increase from call to call.
    pub fn encode(&self, surface: &Arc<Surface>, pts_micros: u64, keyframe: bool) -> Result<()> {
        let options = keyframe.then(|| {
            cf::dictionary(&[(unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame }, cf::boolean(true))])
        });
        let pts = CMTime { value: pts_micros as i64, timescale: 1_000_000, flags: 1, epoch: 0 };
        // The surface must not be reused by the capture until it is encoded.
        let held = Arc::into_raw(Arc::clone(surface));
        let st = unsafe {
            VTCompressionSessionEncodeFrame(
                self.session.get(), surface.pixel_buffer(), pts, INVALID_TIME,
                options.as_ref().map_or(null(), Cf::get), held.cast_mut().cast(), null_mut(),
            )
        };
        if st != 0 {
            // Rejected frames get no callback.
            drop(unsafe { Arc::from_raw(held) });
            bail!("encoding failed ({st})");
        }
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            // After Invalidate no callback runs any more, so `shared` can go.
            VTCompressionSessionCompleteFrames(self.session.get(), INVALID_TIME);
            VTCompressionSessionInvalidate(self.session.get());
            drop(Box::from_raw(self.shared));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn avcc(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter().flat_map(|n| (n.len() as u32).to_be_bytes().into_iter().chain(n.iter().copied())).collect()
    }

    #[test]
    fn keyframe_is_found_behind_sei() {
        let (out, key) = to_annexb(&avcc(&[&[0x06, 5], &[0x65, 1, 2]]), Codec::H264);
        assert!(key);
        assert_eq!(out, [0, 0, 0, 1, 0x06, 5, 0, 0, 0, 1, 0x65, 1, 2]);
        assert!(!to_annexb(&avcc(&[&[0x06, 5], &[0x41, 1]]), Codec::H264).1);
    }

    #[test]
    fn hevc_keyframes() {
        assert!(to_annexb(&avcc(&[&[0x4e, 1], &[0x26, 1]]), Codec::H265).1); // IDR_W_RADL
        assert!(to_annexb(&avcc(&[&[0x2a, 1]]), Codec::H265).1); // CRA
        assert!(!to_annexb(&avcc(&[&[0x02, 1]]), Codec::H265).1);
    }

    #[test]
    fn truncated_input_is_not_read_past_the_end() {
        assert!(to_annexb(&[0, 0, 0, 9, 0x65], Codec::H264).0.is_empty());
        assert!(to_annexb(&[0, 0], Codec::H264).0.is_empty());
    }
}
