//! Hardware decoding: AMediaCodec renders into a private AImageReader whose
//! images are GPU buffers. The render thread samples them directly, so pixels
//! are never copied by the CPU.

use crate::ffi::*;
use crate::sound::{now_micros, Controls, Speaker};
use sidescreen_audio::{Packet, VideoClock};
use sidescreen_base::{bail, info, warn, Context, Result};
use sidescreen_protocol::VideoConfig;
use sidescreen_session::client::{Rendered, VideoSink};
use sidescreen_video::{mediacodec_csd, Codec};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Images the reader may hand out: up to two are held by the renderer.
const MAX_IMAGES: i32 = 5;

/// The lowest Android version whose NDK declares a callback that reports a
/// picture as rendered onto the output surface (`AMediaCodec_setOnFrameRenderedCallback`, `__INTRODUCED_IN(__ANDROID_API_T__)`,
/// that is Android 13). Below it — this app's
/// floor is API 28 — the best evidence available is that releasing a decoded
/// output buffer to the surface succeeded.
const FIRST_API_WITH_FRAME_RENDERED_CALLBACK: i32 = 33;

/// Where frame-rendered evidence goes, if anyone currently wants it. Android
/// calls the NDK callback back on its own internal thread, which has no safe
/// way to reach a particular `Decoder` except through something of static
/// duration; the `userdata` it is given is only ever the plain generation
/// number, never a pointer, so nothing here is ever freed while a callback
/// could still be in flight. Replaced, never leaked, each time a `Player` is
/// built: exactly one is ever current.
static EVIDENCE_TX: Mutex<Option<SyncSender<Rendered>>> = Mutex::new(None);

unsafe extern "C" fn on_frame_rendered(_codec: *mut AMediaCodec, userdata: *mut c_void, _media_time_us: i64, _system_nano: i64) {
    let generation = userdata as usize as u64;
    if let Some(tx) = EVIDENCE_TX.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
        // Full only if nobody has polled in a very long time; losing one more
        // piece of evidence that a generation that already has plenty of it
        // is alive changes nothing.
        let _ = tx.try_send(Rendered { generation, confirmed: true });
    }
}

/// `AMediaCodec_setOnFrameRenderedCallback`, found once and kept: looking a
/// symbol up is not expensive, but there is no reason to repeat it for every
/// decoder a long session creates.
fn frame_rendered_setter() -> Option<AMediaCodecSetOnFrameRenderedCallback> {
    static CACHED: Mutex<Option<Option<usize>>> = Mutex::new(None);
    let mut cached = CACHED.lock().unwrap_or_else(PoisonError::into_inner);
    let found = *cached.get_or_insert_with(|| {
        let name = c"AMediaCodec_setOnFrameRenderedCallback";
        let ptr = unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) };
        (!ptr.is_null()).then_some(ptr as usize)
    });
    // Safety: `dlsym` found this exact name, which the NDK documents with
    // this exact signature from the API level that introduced it onward.
    found.map(|addr| unsafe { std::mem::transmute::<usize, AMediaCodecSetOnFrameRenderedCallback>(addr) })
}

// ── Decoded pictures ──────────────────────────────────────────────────────

/// Source of decoded pictures, shared by the decoder and the render thread.
pub struct FrameSource {
    reader: *mut AImageReader,
    pub width: u32,
    pub height: u32,
}

// Safety: the NDK documents AImageReader as thread-safe.
unsafe impl Send for FrameSource {}
unsafe impl Sync for FrameSource {}

unsafe extern "C" fn on_image(looper: *mut c_void, _: *mut AImageReader) {
    unsafe { ALooper_wake(looper.cast()) };
}

impl FrameSource {
    /// `looper` is woken for every new picture and must outlive this object.
    fn new(width: u32, height: u32, looper: *mut ALooper) -> Result<Arc<Self>> {
        let mut reader = null_mut();
        let st = unsafe {
            AImageReader_newWithUsage(
                width as i32, height as i32, AIMAGE_FORMAT_PRIVATE,
                AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE, MAX_IMAGES, &mut reader,
            )
        };
        if st != 0 || reader.is_null() {
            bail!("AImageReader: error {st}");
        }
        let source = Arc::new(Self { reader, width, height });
        let mut listener = AImageReader_ImageListener {
            context: looper.cast(),
            on_image_available: Some(on_image),
        };
        unsafe { AImageReader_setImageListener(reader, &mut listener) };
        Ok(source)
    }

    /// The newest picture, skipping older ones.
    pub fn latest(self: &Arc<Self>) -> Option<Picture> {
        let mut image = null_mut();
        let st = unsafe { AImageReader_acquireLatestImage(self.reader, &mut image) };
        (st == 0 && !image.is_null()).then(|| Picture { image, _source: Arc::clone(self) })
    }
}

impl Drop for FrameSource {
    fn drop(&mut self) {
        unsafe { AImageReader_delete(self.reader) };
    }
}

/// One decoded picture. Keeps its source alive.
pub struct Picture {
    image: *mut AImage,
    _source: Arc<FrameSource>,
}

impl Picture {
    /// GPU buffer plus the visible part as (left, top, right, bottom) in 0..1.
    pub fn buffer(&self) -> Option<(*mut AHardwareBuffer, [f32; 4])> {
        let mut buffer = null_mut();
        let mut crop = AImageCropRect::default();
        let mut desc = AHardwareBufferDesc::default();
        unsafe {
            if AImage_getHardwareBuffer(self.image, &mut buffer) != 0 || buffer.is_null() {
                return None;
            }
            AHardwareBuffer_describe(buffer, &mut desc);
            if AImage_getCropRect(self.image, &mut crop) != 0 || crop.right <= crop.left || crop.bottom <= crop.top {
                crop = AImageCropRect { left: 0, top: 0, right: desc.width as i32, bottom: desc.height as i32 };
            }
        }
        let (w, h) = (desc.width.max(1) as f32, desc.height.max(1) as f32);
        Some((buffer, [
            crop.left as f32 / w,
            crop.top as f32 / h,
            (crop.right as f32 / w).min(1.0),
            (crop.bottom as f32 / h).min(1.0),
        ]))
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        unsafe { AImage_delete(self.image) };
    }
}

// ── Decoder ───────────────────────────────────────────────────────────────

struct CodecPtr(*mut AMediaCodec);
// Safety: AMediaCodec allows input and output calls from different threads.
unsafe impl Send for CodecPtr {}

struct Decoder {
    codec: CodecPtr,
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    output: Option<JoinHandle<()>>,
    /// Released only after the codec stopped drawing into it.
    source: Arc<FrameSource>,
    /// Set once Android's own callback is registered, so it can be cleared
    /// again before this decoder is torn down.
    confirmed_rendering: Option<AMediaCodecSetOnFrameRenderedCallback>,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.output.take() {
            let _ = t.join();
        }
        // Ask Android to stop calling back into this decoder before it is
        // stopped and freed: once this returns, no further use of `self` can
        // reach the callback, whatever is already in flight on its own
        // internal thread (which is why the callback itself only ever reads
        // a plain integer out of `userdata`, never a pointer into here).
        if let Some(setter) = self.confirmed_rendering.take() {
            unsafe { setter(self.codec.0, None, null_mut()) };
        }
        unsafe {
            AMediaCodec_stop(self.codec.0);
            AMediaCodec_delete(self.codec.0);
        }
    }
}

impl Decoder {
    #[allow(clippy::too_many_arguments)]
    fn new(
        codec: Codec, width: u32, height: u32, annexb: &[u8], looper: *mut ALooper, clock: Arc<Mutex<VideoClock>>,
        generation: u64, sdk: i32, evidence: SyncSender<Rendered>,
    ) -> Result<Self> {
        let (csd0, csd1) = mediacodec_csd(codec, annexb);
        if csd0.is_empty() {
            bail!("the Mac sent no decoder parameters");
        }
        let mime = match codec {
            Codec::H264 => c"video/avc",
            Codec::H265 => c"video/hevc",
        };
        let source = FrameSource::new(width, height, looper)?;
        let mut window = null_mut();
        let st = unsafe { AImageReader_getWindow(source.reader, &mut window) };
        if st != 0 || window.is_null() {
            bail!("AImageReader_getWindow: error {st}");
        }

        let ptr = unsafe { AMediaCodec_createDecoderByType(mime.as_ptr()) };
        if ptr.is_null() {
            bail!("This phone has no {} decoder", codec.as_str());
        }
        let mut decoder = Self {
            codec: CodecPtr(ptr),
            stop: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
            output: None,
            source,
            confirmed_rendering: None,
        };

        unsafe {
            let f = AMediaFormat_new();
            AMediaFormat_setString(f, c"mime".as_ptr(), mime.as_ptr());
            AMediaFormat_setInt32(f, c"width".as_ptr(), width as i32);
            AMediaFormat_setInt32(f, c"height".as_ptr(), height as i32);
            AMediaFormat_setBuffer(f, c"csd-0".as_ptr(), csd0.as_ptr().cast(), csd0.len());
            if let Some(c1) = &csd1 {
                AMediaFormat_setBuffer(f, c"csd-1".as_ptr(), c1.as_ptr().cast(), c1.len());
            }
            AMediaFormat_setInt32(f, c"priority".as_ptr(), 0); // real-time
            AMediaFormat_setInt32(f, c"low-latency".as_ptr(), 1); // Android 11+
            let st = AMediaCodec_configure(ptr, f, window, null_mut(), 0);
            AMediaFormat_delete(f);
            if st != 0 {
                bail!("video decoder setup failed: {st}");
            }
            let st = AMediaCodec_start(ptr);
            if st != 0 {
                bail!("video decoder start failed: {st}");
            }
        }

        // Android's own word that a picture was rendered onto the surface, where this
        // version of it can give one. `userdata` is the generation number
        // itself, not a pointer: see `EVIDENCE_TX`.
        if sdk >= FIRST_API_WITH_FRAME_RENDERED_CALLBACK {
            if let Some(setter) = frame_rendered_setter() {
                let userdata = generation as usize as *mut c_void;
                let st = unsafe { setter(ptr, Some(on_frame_rendered), userdata) };
                if st == 0 {
                    decoder.confirmed_rendering = Some(setter);
                    info!("Frame-rendered confirmation: available");
                } else {
                    warn!("could not ask for frame-rendered confirmation: {st}");
                }
            }
        }
        if decoder.confirmed_rendering.is_none() {
            // Every supported API still has the weaker, decoder-output-side
            // evidence (see `output_loop`); this is only about the stronger,
            // platform-confirmed signal added in API 33.
            info!("Frame-rendered confirmation: not available (API {sdk})");
        }

        let (codec_ptr, stop, failed) = (CodecPtr(ptr), Arc::clone(&decoder.stop), Arc::clone(&decoder.failed));
        decoder.output = Some(
            std::thread::Builder::new()
                .name("sidescreen-video".into())
                .spawn(move || output_loop(&codec_ptr, &stop, &failed, &clock, generation, &evidence))?,
        );
        info!("Decoder ready: {}x{height} {}", width, codec.as_str());
        Ok(decoder)
    }

    fn decode(&self, unit: &[u8], timestamp_micros: u64, keyframe: bool) -> Result<()> {
        let codec = self.codec.0;
        let deadline = Instant::now() + Duration::from_millis(500);
        let index = loop {
            if self.failed.load(Ordering::Acquire) {
                bail!("decoder error");
            }
            match unsafe { AMediaCodec_dequeueInputBuffer(codec, 50_000) } {
                i if i >= 0 => break i as usize,
                -1 if Instant::now() < deadline => {}
                -1 => bail!("decoder is stuck"),
                e => bail!("decoder input error {e}"),
            }
        };
        let mut capacity = 0;
        let buffer = unsafe { AMediaCodec_getInputBuffer(codec, index, &mut capacity) };
        if buffer.is_null() || capacity < unit.len() {
            // The buffer must still be returned to the codec.
            unsafe { AMediaCodec_queueInputBuffer(codec, index, 0, 0, timestamp_micros, 0) };
            bail!("frame of {} bytes does not fit the decoder ({capacity})", unit.len());
        }
        let flags = if keyframe { AMEDIACODEC_BUFFER_FLAG_KEY_FRAME } else { 0 };
        let st = unsafe {
            std::ptr::copy_nonoverlapping(unit.as_ptr(), buffer, unit.len());
            AMediaCodec_queueInputBuffer(codec, index, 0, unit.len(), timestamp_micros, flags)
        };
        if st != 0 {
            bail!("decoder rejected a frame: {st}");
        }
        Ok(())
    }
}

/// Pass every decoded picture on to the image reader right away, tell the
/// sound which moment of the Mac's time is on the screen, and report real
/// evidence that a picture actually came out of the decoder and was handed
/// to the screen successfully — never merely that input was accepted.
fn output_loop(codec: &CodecPtr, stop: &AtomicBool, failed: &AtomicBool, clock: &Mutex<VideoClock>, generation: u64, evidence: &SyncSender<Rendered>) {
    while !stop.load(Ordering::Acquire) {
        let mut info = AMediaCodecBufferInfo::default();
        match unsafe { AMediaCodec_dequeueOutputBuffer(codec.0, &mut info, 100_000) } {
            i if i >= 0 => {
                let released = unsafe { AMediaCodec_releaseOutputBuffer(codec.0, i as usize, info.size > 0) };
                if info.size > 0 && released == 0 {
                    // The best evidence available where Android cannot yet
                    // confirm the picture was actually composited: a real
                    // decoded picture existed and handing it to the surface
                    // succeeded. A stronger, confirmed signal may follow
                    // through `on_frame_rendered`; this one never retracts.
                    let _ = evidence.try_send(Rendered { generation, confirmed: false });
                }
                if info.size > 0 && info.presentation_time_us >= 0 {
                    let mut clock = clock.lock().unwrap_or_else(PoisonError::into_inner);
                    clock.observe(info.presentation_time_us as u64, now_micros());
                }
            }
            -3..=-1 => {} // timeout, format change, buffers changed
            e => {
                warn!("decoder output error {e}");
                failed.store(true, Ordering::Release);
                return;
            }
        }
    }
}

// ── VideoSink ─────────────────────────────────────────────────────────────

/// How many pieces of render evidence may wait to be polled at once. Several
/// times what one `VideoFrame` round-trip could plausibly produce before the
/// session thread gets back to polling; past it, more evidence for a
/// generation already proven alive is simply not worth keeping.
const EVIDENCE_QUEUE: usize = 32;

/// Owned by the session thread.
pub struct Player<F: Fn(Arc<FrameSource>)> {
    pub looper: *mut ALooper,
    /// Tells the render thread about a new picture source.
    pub on_source: F,
    decoder: Option<Decoder>,
    /// Shared by the decoder, which sets it, and the speaker.
    clock: Arc<Mutex<VideoClock>>,
    speaker: Speaker,
    /// The phone's Android API level, read once from the activity: decides
    /// whether a stronger, platform-confirmed rendering signal is even worth
    /// looking for.
    sdk: i32,
    /// Set by `VideoSink::generation` right before `configure` creates the
    /// decoder it is for.
    generation: u64,
    evidence_tx: SyncSender<Rendered>,
    evidence_rx: Receiver<Rendered>,
}

impl<F: Fn(Arc<FrameSource>)> Player<F> {
    pub fn new(looper: *mut ALooper, sound: Arc<Controls>, sdk: i32, on_source: F) -> Self {
        let clock = Arc::new(Mutex::new(VideoClock::default()));
        let speaker = Speaker::new(crate::Looper(looper), Arc::clone(&clock), sound);
        let (evidence_tx, evidence_rx) = sync_channel(EVIDENCE_QUEUE);
        // Replaces whatever a previous session's Player left here: harmless,
        // since evidence is only ever matched by generation, never by which
        // channel it arrived on.
        *EVIDENCE_TX.lock().unwrap_or_else(PoisonError::into_inner) = Some(evidence_tx.clone());
        Self { looper, on_source, decoder: None, clock, speaker, sdk, generation: 0, evidence_tx, evidence_rx }
    }
}

impl<F: Fn(Arc<FrameSource>)> VideoSink for Player<F> {
    fn configure(&mut self, config: &VideoConfig, codec: Codec, annexb: &[u8]) -> Result<()> {
        self.decoder = None; // free the old hardware codec first
        let decoder = Decoder::new(
            codec, config.width, config.height, annexb, self.looper, Arc::clone(&self.clock),
            self.generation, self.sdk, self.evidence_tx.clone(),
        )?;
        (self.on_source)(Arc::clone(&decoder.source));
        self.decoder = Some(decoder);
        Ok(())
    }

    fn decode(&mut self, unit: &[u8], timestamp_micros: u64, keyframe: bool) -> Result<()> {
        self.decoder.as_ref().context("no decoder")?.decode(unit, timestamp_micros, keyframe)
    }

    fn sound(&mut self, packet: Packet) {
        self.speaker.play(&packet);
    }

    fn generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    fn rendered(&mut self) -> Vec<Rendered> {
        std::iter::from_fn(|| self.evidence_rx.try_recv().ok()).collect()
    }
}
