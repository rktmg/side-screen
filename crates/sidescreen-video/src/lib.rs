//! Platform-neutral video contracts — codecs, formats, frame types, queues, ABR.
use std::fmt;
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec { H264, H265 }

impl Codec {
    pub fn wire_id(self)    -> u8  { match self { Codec::H264 => 1, Codec::H265 => 2 } }
    pub fn from_wire_id(id: u8) -> Option<Self> { match id { 1=>Some(Self::H264), 2=>Some(Self::H265), _=>None } }
    pub fn as_str(self)     -> &'static str { match self { Codec::H264 => "h264", Codec::H265 => "h265" } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFormat {
    pub width:       u32,
    pub height:      u32,
    pub fps:         u16,
    pub bitrate_bps: u32,
    pub codec:       Codec,
}

impl VideoFormat {
    pub fn validate(&self) -> Result<(), VideoError> {
        if !(320..=16384).contains(&self.width)
            || !(240..=16384).contains(&self.height)
            || !(1..=240).contains(&self.fps)
            || !(64_000..=500_000_000).contains(&self.bitrate_bps)
        { return Err(VideoError::InvalidFormat); }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    pub timestamp_micros: u64,
    pub sequence:         u64,
    pub keyframe:         bool,
    pub format:           VideoFormat,
    pub bytes:            Vec<u8>,
}

impl EncodedFrame {
    pub const MAX_BYTES: usize = 32 * 1024 * 1024;
    pub fn validate(&self) -> Result<(), VideoError> {
        self.format.validate()?;
        if self.bytes.is_empty()           { return Err(VideoError::EmptyFrame); }
        if self.bytes.len() > Self::MAX_BYTES { return Err(VideoError::FrameTooLarge); }
        Ok(())
    }
}

/// Codec configuration data (SPS/PPS for H.264, VPS/SPS/PPS for H.265).
#[derive(Debug, Clone)]
pub struct CodecConfig {
    pub codec: Codec,
    pub data:  Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum VideoError {
    InvalidFormat,
    EmptyFrame,
    FrameTooLarge,
    BackendUnavailable(&'static str),
}

impl fmt::Display for VideoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat => write!(f, "invalid video dimensions or frame rate"),
            Self::EmptyFrame => write!(f, "encoded frame is empty"),
            Self::FrameTooLarge => write!(f, "frame exceeds maximum size"),
            Self::BackendUnavailable(m) => write!(f, "hardware encoder unavailable: {m}"),
        }
    }
}

impl std::error::Error for VideoError {}

/// Bounded frame queue — drops oldest when full.
pub struct LatestFrameQueue<T> {
    capacity: usize,
    items:    VecDeque<T>,
    dropped:  u64,
}

impl<T> LatestFrameQueue<T> {
    pub fn new(cap: usize) -> Self { Self { capacity: cap.max(1), items: VecDeque::new(), dropped: 0 } }
    pub fn push(&mut self, item: T) {
        if self.items.len() == self.capacity { self.items.pop_front(); self.dropped += 1; }
        self.items.push_back(item);
    }
    pub fn pop(&mut self)   -> Option<T> { self.items.pop_front() }
    pub fn len(&self)       -> usize { self.items.len() }
    pub fn is_empty(&self)  -> bool  { self.items.is_empty() }
    pub fn dropped(&self)   -> u64   { self.dropped }
}

/// Simple adaptive bitrate controller.
pub struct AdaptiveBitrateController {
    target_bps:         u32,
    min_bps:            u32,
    max_bps:            u32,
    window:             u64,
    frames_in_window:   u64,
    drops_in_window:    u64,
}

impl AdaptiveBitrateController {
    pub fn new(initial_bps: u32, min_bps: u32, max_bps: u32) -> Self {
        Self { target_bps: initial_bps.clamp(min_bps, max_bps), min_bps, max_bps,
               window: 60, frames_in_window: 0, drops_in_window: 0 }
    }
    pub fn report_frame_sent(&mut self)    { self.frames_in_window += 1; }
    pub fn report_frame_dropped(&mut self) { self.drops_in_window += 1; self.frames_in_window += 1; }
    pub fn step(&mut self) -> Option<u32> {
        if self.frames_in_window < self.window { return None; }
        let drop_rate = self.drops_in_window as f64 / self.frames_in_window as f64;
        self.frames_in_window = 0; self.drops_in_window = 0;
        let new_bps = if drop_rate > 0.05 {
            ((self.target_bps as f64 * 0.75) as u32).max(self.min_bps)
        } else if drop_rate < 0.01 {
            ((self.target_bps as f64 * 1.10) as u32).min(self.max_bps)
        } else { self.target_bps };
        if new_bps != self.target_bps { self.target_bps = new_bps; Some(new_bps) } else { None }
    }
    pub fn current_bps(&self) -> u32 { self.target_bps }
}

// ── Annex-B helpers ───────────────────────────────────────────────────────

/// Split an Annex-B byte stream into NAL units (start codes removed).
/// Accepts both 3-byte (00 00 01) and 4-byte (00 00 00 01) start codes.
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // (start_code_pos, payload_pos)
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let sc = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((sc, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &(_, payload)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map(|&(sc, _)| sc).unwrap_or(data.len());
        if end > payload { out.push(&data[payload..end]); }
    }
    out
}

/// MediaCodec codec-specific data buffers for a parameter-set blob.
///
/// * H.264: `csd-0` = SPS, `csd-1` = PPS (each with a 4-byte start code), as
///   required by Android's MediaCodec documentation.
/// * H.265: `csd-0` = VPS + SPS + PPS together, `csd-1` unused.
pub fn mediacodec_csd(codec: Codec, annexb: &[u8]) -> (Vec<u8>, Option<Vec<u8>>) {
    const SC: [u8; 4] = [0, 0, 0, 1];
    match codec {
        Codec::H265 => {
            let mut csd0 = Vec::with_capacity(annexb.len());
            for nal in split_annexb(annexb) { csd0.extend_from_slice(&SC); csd0.extend_from_slice(nal); }
            (csd0, None)
        }
        Codec::H264 => {
            let (mut sps, mut pps) = (Vec::new(), Vec::new());
            for nal in split_annexb(annexb) {
                match nal[0] & 0x1F {
                    7 => { sps.extend_from_slice(&SC); sps.extend_from_slice(nal); }
                    8 => { pps.extend_from_slice(&SC); pps.extend_from_slice(nal); }
                    _ => {}
                }
            }
            (sps, if pps.is_empty() { None } else { Some(pps) })
        }
    }
}

// ── YUV → RGBA ────────────────────────────────────────────────────────────

/// One plane of a YUV 4:2:0 image (layout as reported by Android AImage).
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a> {
    pub data:         &'a [u8],
    pub row_stride:   usize,
    pub pixel_stride: usize,
}

/// Convert YUV 4:2:0 (planar or semi-planar, any strides) to packed RGBA8.
/// Uses BT.709 limited-range coefficients, which VideoToolbox uses for HD
/// content. `out` must hold `width * height * 4` bytes.
pub fn yuv420_to_rgba(y: Plane, u: Plane, v: Plane, width: usize, height: usize, out: &mut [u8]) -> bool {
    if out.len() < width * height * 4 || width == 0 || height == 0 { return false; }
    let last_y = (height - 1) * y.row_stride + (width - 1) * y.pixel_stride;
    let cw = width.div_ceil(2) - 1;
    let ch = height.div_ceil(2) - 1;
    let last_u = ch * u.row_stride + cw * u.pixel_stride;
    let last_v = ch * v.row_stride + cw * v.pixel_stride;
    if last_y >= y.data.len() || last_u >= u.data.len() || last_v >= v.data.len() { return false; }

    // Fixed-point (×1024) BT.709 limited range.
    for row in 0..height {
        let yr = row * y.row_stride;
        let ur = (row / 2) * u.row_stride;
        let vr = (row / 2) * v.row_stride;
        let o  = row * width * 4;
        for col in 0..width {
            let yy = i32::from(y.data[yr + col * y.pixel_stride]) - 16;
            let uu = i32::from(u.data[ur + (col / 2) * u.pixel_stride]) - 128;
            let vv = i32::from(v.data[vr + (col / 2) * v.pixel_stride]) - 128;
            let c = 1192 * yy.max(0);
            let r = (c + 1836 * vv) >> 10;
            let g = (c - 218 * uu - 546 * vv) >> 10;
            let b = (c + 2163 * uu) >> 10;
            let px = o + col * 4;
            out[px]     = r.clamp(0, 255) as u8;
            out[px + 1] = g.clamp(0, 255) as u8;
            out[px + 2] = b.clamp(0, 255) as u8;
            out[px + 3] = 255;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn queue_drops_oldest() { let mut q=LatestFrameQueue::new(2); q.push(1);q.push(2);q.push(3); assert_eq!(q.pop(),Some(2)); assert_eq!(q.dropped(),1); }
    #[test] fn valid_format()       { VideoFormat{width:1920,height:1080,fps:60,bitrate_bps:10_000_000,codec:Codec::H264}.validate().unwrap(); }
    #[test] fn invalid_format()     { assert!(VideoFormat{width:1,height:1,fps:60,bitrate_bps:1_000_000,codec:Codec::H264}.validate().is_err()); }
    #[test] fn codec_roundtrip()    { assert_eq!(Codec::from_wire_id(Codec::H265.wire_id()),Some(Codec::H265)); }
    #[test]
    fn annexb_split_mixed_start_codes() {
        let d = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4];
        let n = split_annexb(&d);
        assert_eq!(n, vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4][..]]);
    }
    #[test]
    fn h264_csd_split_into_sps_and_pps() {
        let d = [0, 0, 0, 1, 0x67, 9, 0, 0, 0, 1, 0x68, 8];
        let (c0, c1) = mediacodec_csd(Codec::H264, &d);
        assert_eq!(c0, vec![0, 0, 0, 1, 0x67, 9]);
        assert_eq!(c1, Some(vec![0, 0, 0, 1, 0x68, 8]));
    }
    #[test]
    fn hevc_csd_is_single_buffer() {
        let d = [0, 0, 0, 1, 0x40, 1, 0, 0, 0, 1, 0x42, 2, 0, 0, 0, 1, 0x44, 3];
        let (c0, c1) = mediacodec_csd(Codec::H265, &d);
        assert_eq!(c0, d.to_vec());
        assert_eq!(c1, None);
    }
    #[test]
    fn yuv_white_black_and_bounds() {
        // 2x2 image, semi-planar (NV12-like): U and V interleaved.
        let y = [235u8, 235, 16, 16];
        let uv = [128u8, 128];
        let up = Plane { data: &uv[..], row_stride: 2, pixel_stride: 2 };
        let vp = Plane { data: &uv[1..], row_stride: 2, pixel_stride: 2 };
        let yp = Plane { data: &y, row_stride: 2, pixel_stride: 1 };
        let mut out = [0u8; 16];
        assert!(yuv420_to_rgba(yp, up, vp, 2, 2, &mut out));
        assert!(out[0] >= 254 && out[1] >= 254 && out[2] >= 254);
        assert_eq!(&out[8..11], &[0, 0, 0]);
        assert_eq!(out[3], 255);
        let mut small = [0u8; 4];
        assert!(!yuv420_to_rgba(yp, up, vp, 2, 2, &mut small));
    }
}
