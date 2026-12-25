//! EGL / OpenGL ES 2 renderer: one full-screen UI texture and one video
//! texture backed directly by the decoder's GPU buffers.
#![allow(non_snake_case)]

use crate::ffi::{AHardwareBuffer, ANativeWindow, ANativeWindow_getHeight, ANativeWindow_getWidth};
use crate::video::Picture;
use sidescreen_base::{bail, warn, Context, Result};
use sidescreen_input::Placement;
use sidescreen_ui::Rect;
use std::ffi::{c_char, c_void};
use std::ptr::{null, null_mut};

type Egl = *mut c_void;

#[link(name = "EGL")]
extern "C" {
    fn eglGetDisplay(id: *mut c_void) -> Egl;
    fn eglInitialize(d: Egl, major: *mut i32, minor: *mut i32) -> u32;
    fn eglTerminate(d: Egl) -> u32;
    fn eglChooseConfig(d: Egl, attrs: *const i32, out: *mut Egl, size: i32, count: *mut i32) -> u32;
    fn eglCreateContext(d: Egl, config: Egl, share: Egl, attrs: *const i32) -> Egl;
    fn eglDestroyContext(d: Egl, c: Egl) -> u32;
    fn eglCreateWindowSurface(d: Egl, config: Egl, w: *mut ANativeWindow, attrs: *const i32) -> Egl;
    fn eglDestroySurface(d: Egl, s: Egl) -> u32;
    fn eglMakeCurrent(d: Egl, draw: Egl, read: Egl, c: Egl) -> u32;
    fn eglSwapBuffers(d: Egl, s: Egl) -> u32;
    fn eglSwapInterval(d: Egl, interval: i32) -> u32;
    fn eglGetProcAddress(name: *const c_char) -> *mut c_void;
    fn eglGetError() -> i32;
}

#[link(name = "GLESv2")]
extern "C" {
    fn glCreateShader(kind: u32) -> u32;
    fn glShaderSource(s: u32, count: i32, src: *const *const c_char, len: *const i32);
    fn glCompileShader(s: u32);
    fn glGetShaderiv(s: u32, name: u32, out: *mut i32);
    fn glGetShaderInfoLog(s: u32, max: i32, len: *mut i32, log: *mut u8);
    fn glCreateProgram() -> u32;
    fn glAttachShader(p: u32, s: u32);
    fn glBindAttribLocation(p: u32, index: u32, name: *const c_char);
    fn glLinkProgram(p: u32);
    fn glGetProgramiv(p: u32, name: u32, out: *mut i32);
    fn glUseProgram(p: u32);
    fn glGenTextures(n: i32, out: *mut u32);
    fn glBindTexture(target: u32, t: u32);
    fn glTexParameteri(target: u32, name: u32, v: i32);
    fn glTexImage2D(target: u32, level: i32, internal: i32, w: i32, h: i32, border: i32, format: u32, ty: u32, data: *const c_void);
    fn glEnableVertexAttribArray(i: u32);
    fn glVertexAttribPointer(i: u32, size: i32, ty: u32, norm: u8, stride: i32, data: *const c_void);
    fn glDrawArrays(mode: u32, first: i32, count: i32);
    fn glClearColor(r: f32, g: f32, b: f32, a: f32);
    fn glClear(mask: u32);
    fn glViewport(x: i32, y: i32, w: i32, h: i32);
    fn glEnable(cap: u32);
    fn glDisable(cap: u32);
    fn glBlendFunc(s: u32, d: u32);
}

type GetClientBuffer = unsafe extern "C" fn(*const AHardwareBuffer) -> *mut c_void;
type CreateImage = unsafe extern "C" fn(Egl, Egl, u32, *mut c_void, *const i32) -> Egl;
type DestroyImage = unsafe extern "C" fn(Egl, Egl) -> u32;
type TargetTexture = unsafe extern "C" fn(u32, Egl);

const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_TEXTURE_EXTERNAL_OES: u32 = 0x8D65;
const GL_BLEND: u32 = 0x0BE2;
const EGL_NATIVE_BUFFER_ANDROID: u32 = 0x3140;
const EGL_IMAGE_PRESERVED: i32 = 0x30D2;
const EGL_NONE: i32 = 0x3038;

const VERTEX: &str = "attribute vec2 pos; attribute vec2 uv; varying vec2 v;\n\
    void main() { v = uv; gl_Position = vec4(pos, 0.0, 1.0); }";
const UI_FRAGMENT: &str = "precision mediump float; varying vec2 v; uniform sampler2D t;\n\
    void main() { gl_FragColor = texture2D(t, v); }";
const VIDEO_FRAGMENT: &str = "#extension GL_OES_EGL_image_external : require\n\
    precision mediump float; varying highp vec2 v; uniform samplerExternalOES t;\n\
    void main() { gl_FragColor = vec4(texture2D(t, v).rgb, 1.0); }";

/// Everything that belongs to the window and dies with it.
pub struct Renderer {
    window: *mut ANativeWindow,
    display: Egl,
    surface: Egl,
    context: Egl,
    pub width: i32,
    pub height: i32,
    ui_program: u32,
    video_program: u32,
    ui_texture: u32,
    video_texture: u32,
    get_client_buffer: GetClientBuffer,
    create_image: CreateImage,
    destroy_image: DestroyImage,
    target_texture: TargetTexture,
}

/// # Safety
/// `F` must be the function pointer type of the named entry point.
unsafe fn proc_address<F: Copy>(name: &std::ffi::CStr) -> Result<F> {
    assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    let p = unsafe { eglGetProcAddress(name.as_ptr()) };
    if p.is_null() {
        bail!("this phone's graphics driver lacks {name:?}");
    }
    Ok(unsafe { std::mem::transmute_copy(&p) })
}

fn shader(kind: u32, source: &str) -> Result<u32> {
    unsafe {
        let s = glCreateShader(kind);
        glShaderSource(s, 1, &source.as_ptr().cast(), &(source.len() as i32));
        glCompileShader(s);
        let mut ok = 0;
        glGetShaderiv(s, 0x8B81, &mut ok); // COMPILE_STATUS
        if ok == 0 {
            let mut log = [0u8; 512];
            let mut len = 0;
            glGetShaderInfoLog(s, 512, &mut len, log.as_mut_ptr());
            bail!("shader: {}", String::from_utf8_lossy(&log[..len.clamp(0, 512) as usize]));
        }
        Ok(s)
    }
}

fn program(fragment: &str) -> Result<u32> {
    unsafe {
        let p = glCreateProgram();
        glAttachShader(p, shader(0x8B31, VERTEX)?);
        glAttachShader(p, shader(0x8B30, fragment)?);
        glBindAttribLocation(p, 0, c"pos".as_ptr());
        glBindAttribLocation(p, 1, c"uv".as_ptr());
        glLinkProgram(p);
        let mut ok = 0;
        glGetProgramiv(p, 0x8B82, &mut ok); // LINK_STATUS
        if ok == 0 {
            bail!("shader link failed");
        }
        Ok(p)
    }
}

fn texture(target: u32) -> u32 {
    let mut t = 0;
    unsafe {
        glGenTextures(1, &mut t);
        glBindTexture(target, t);
        for (name, value) in [(0x2801, 0x2601), (0x2800, 0x2601), (0x2802, 0x812F), (0x2803, 0x812F)] {
            glTexParameteri(target, name, value); // linear filtering, clamp to edge
        }
    }
    t
}

impl Renderer {
    /// # Safety
    /// `window` must stay valid until the renderer is dropped.
    pub unsafe fn new(window: *mut ANativeWindow) -> Result<Self> {
        unsafe {
            let display = eglGetDisplay(null_mut());
            if eglInitialize(display, null_mut(), null_mut()) == 0 {
                bail!("eglInitialize: {:#x}", eglGetError());
            }
            // RGB888, window surface, OpenGL ES 2
            let attrs = [0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3033, 4, 0x3040, 4, EGL_NONE];
            let (mut config, mut count) = (null_mut(), 0);
            eglChooseConfig(display, attrs.as_ptr(), &mut config, 1, &mut count);
            if count < 1 {
                bail!("no usable EGL configuration");
            }
            let context = eglCreateContext(display, config, null_mut(), [0x3098, 2, EGL_NONE].as_ptr());
            if context.is_null() {
                bail!("eglCreateContext: {:#x}", eglGetError());
            }
            let surface = eglCreateWindowSurface(display, config, window, null());
            if surface.is_null() || eglMakeCurrent(display, surface, surface, context) == 0 {
                let e = eglGetError();
                eglDestroyContext(display, context);
                bail!("EGL surface: {e:#x}");
            }
            // Never queue frames behind each other: newest wins.
            eglSwapInterval(display, 0);
            let mut r = Self {
                window,
                display,
                surface,
                context,
                width: 0,
                height: 0,
                ui_program: program(UI_FRAGMENT)?,
                video_program: program(VIDEO_FRAGMENT)?,
                ui_texture: texture(GL_TEXTURE_2D),
                video_texture: texture(GL_TEXTURE_EXTERNAL_OES),
                get_client_buffer: proc_address(c"eglGetNativeClientBufferANDROID")?,
                create_image: proc_address(c"eglCreateImageKHR")?,
                destroy_image: proc_address(c"eglDestroyImageKHR")?,
                target_texture: proc_address(c"glEGLImageTargetTexture2DOES")?,
            };
            r.update_size();
            Ok(r)
        }
    }

    /// Re-read the window size. Returns true if it changed.
    ///
    /// This asks the window itself. EGL may keep reporting the size of the
    /// last picture, so a resize would go unnoticed on a still screen.
    pub fn update_size(&mut self) -> bool {
        let (w, h) = unsafe { (ANativeWindow_getWidth(self.window), ANativeWindow_getHeight(self.window)) };
        if w <= 0 || h <= 0 {
            return false; // the window is going away
        }
        let changed = (w, h) != (self.width, self.height);
        (self.width, self.height) = (w, h);
        changed
    }

    /// Upload the UI picture (`width * height * 4` bytes, premultiplied).
    pub fn upload_ui(&self, pixels: &[u8]) {
        assert_eq!(pixels.len(), (self.width * self.height * 4) as usize);
        unsafe {
            glBindTexture(GL_TEXTURE_2D, self.ui_texture);
            glTexImage2D(GL_TEXTURE_2D, 0, 0x1908, self.width, self.height, 0, 0x1908, 0x1401, pixels.as_ptr().cast());
        }
    }

    /// Draw the video at its place and/or the given part of the UI picture, then present. Returns false if the window can no longer be drawn to.
    #[must_use]
    pub fn draw(&self, video: Option<(&Picture, Placement)>, ui: Option<Rect>) -> bool {
        unsafe {
            glViewport(0, 0, self.width, self.height);
            glClearColor(0.0, 0.0, 0.0, 1.0);
            glClear(0x4000);
            let image = video.map_or(null_mut(), |(p, place)| self.draw_video(p, place));
            if let Some(r) = ui {
                glEnable(GL_BLEND);
                glBlendFunc(1, 0x0303); // premultiplied alpha
                glUseProgram(self.ui_program);
                glBindTexture(GL_TEXTURE_2D, self.ui_texture);
                quad(self.clip(r.x, r.y, r.w, r.h), {
                    let (w, h) = (self.width as f32, self.height as f32);
                    [r.x / w, r.y / h, (r.x + r.w) / w, (r.y + r.h) / h]
                });
                glDisable(GL_BLEND);
            }
            let presented = eglSwapBuffers(self.display, self.surface) != 0;
            if !presented {
                warn!("eglSwapBuffers: {:#x}", eglGetError());
            }
            if !image.is_null() {
                (self.destroy_image)(self.display, image);
            }
            presented
        }
    }

    /// Pixels to OpenGL's coordinates: left, top, right, bottom.
    fn clip(&self, x: f32, y: f32, w: f32, h: f32) -> [f32; 4] {
        let (sw, sh) = (self.width as f32, self.height as f32);
        [x / sw * 2.0 - 1.0, 1.0 - y / sh * 2.0, (x + w) / sw * 2.0 - 1.0, 1.0 - (y + h) / sh * 2.0]
    }

    unsafe fn draw_video(&self, picture: &Picture, place: Placement) -> Egl {
        let Some((buffer, uv)) = picture.buffer() else {
            return null_mut();
        };
        unsafe {
            let client = (self.get_client_buffer)(buffer);
            let attrs = [EGL_IMAGE_PRESERVED, 1, EGL_NONE];
            let image = (self.create_image)(self.display, null_mut(), EGL_NATIVE_BUFFER_ANDROID, client, attrs.as_ptr());
            if image.is_null() {
                warn!("eglCreateImageKHR: {:#x}", eglGetError());
                return image;
            }
            glUseProgram(self.video_program);
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, self.video_texture);
            (self.target_texture)(GL_TEXTURE_EXTERNAL_OES, image);
            // The part of the picture that is seen, within the buffer.
            let [left, top, right, bottom] = uv;
            let (w, h) = (right - left, bottom - top);
            let [a, b, c, d] = place.part;
            quad(self.clip(place.x, place.y, place.w, place.h), [left + a * w, top + b * h, left + c * w, top + d * h]);
            image
        }
    }
}

/// Textured rectangle; both boxes are (left, top, right, bottom).
fn quad(p: [f32; 4], t: [f32; 4]) {
    let v: [f32; 16] = [
        p[0], p[1], t[0], t[1],
        p[2], p[1], t[2], t[1],
        p[0], p[3], t[0], t[3],
        p[2], p[3], t[2], t[3],
    ];
    unsafe {
        glEnableVertexAttribArray(0);
        glEnableVertexAttribArray(1);
        glVertexAttribPointer(0, 2, 0x1406, 0, 16, v.as_ptr().cast());
        glVertexAttribPointer(1, 2, 0x1406, 0, 16, v.as_ptr().add(2).cast());
        glDrawArrays(5, 0, 4); // reads `v` before returning
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            eglMakeCurrent(self.display, null_mut(), null_mut(), null_mut());
            eglDestroySurface(self.display, self.surface);
            eglDestroyContext(self.display, self.context);
            eglTerminate(self.display);
        }
    }
}

/// First available of the fonts every Android version ships.
pub fn system_font() -> Result<sidescreen_ui::Font> {
    sidescreen_ui::Font::load(&[
        "/system/fonts/Roboto-Regular.ttf",
        "/system/fonts/RobotoStatic-Regular.ttf",
        "/system/fonts/GoogleSans-Regular.ttf",
        "/system/fonts/NotoSans-Regular.ttf",
        "/system/fonts/DroidSans.ttf",
    ])
    .context("no usable system font")
}
