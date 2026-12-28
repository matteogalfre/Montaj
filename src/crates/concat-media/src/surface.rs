// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pictures from a phone's video chip to its graphics chip, unread.
//!
//! MediaCodec hands a picture back in memory at the video's own size: at 4K
//! and sixty a second that is 750 MB a second for the processor to read,
//! turn, shrink and convert, for a preview a third as wide. Here the chip
//! writes into an `AImageReader` instead, whose buffers the graphics chip
//! samples where they lie; it turns, shrinks and converts the picture in
//! one pass, and only the small result is read back. A picture nobody asked
//! for - every one a seek walks past - is let go without being drawn.
//!
//! A GL context is taken for each picture, made current, and put back
//! after: readers move between threads, and the preview itself may be on
//! OpenGL ES on this one. As many as draw at once: most of a picture's time
//! is spent waiting for the chip, and with one for all of them a video laid
//! over another had them wait in line.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use ffmpeg_the_third::sys;
use ffmpeg_the_third::util::frame::video::Video;
use ndk::hardware_buffer::{
    HardwareBuffer, HardwareBufferDesc, HardwareBufferRef, HardwareBufferUsage,
};
use ndk::hardware_buffer_format::HardwareBufferFormat;
use ndk::media::image_reader::{AcquireResult, Image, ImageFormat, ImageReader};

/// How long the chip has to put a picture it already decoded in the queue.
const ARRIVES_WITHIN: Duration = Duration::from_millis(800);

/// Set once this phone has failed to draw a picture this way.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// Whether a reader may try: not once the way has failed in this process.
pub(crate) fn usable() -> bool {
    !REFUSED.load(Ordering::Relaxed)
}

/// Notes that it failed, and why; every reader after decodes into memory.
pub(crate) fn refuse(why: &str) {
    if !REFUSED.swap(true, Ordering::Relaxed) {
        log::warn!("pictures come back through memory from here on: {why}");
    }
}

/// What a picture is drawn as.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shape {
    pub width: u32,
    pub height: u32,
    /// Degrees clockwise, as `ffi::rotation` reads them.
    pub rotation: i64,
    /// The luma weights of red and blue in the stream's matrix.
    pub weights: (f32, f32),
    pub full_range: bool,
}

/// FFmpeg's `AVMediaCodecDeviceContext`, whose header its Rust bindings
/// leave out.
#[repr(C)]
struct MediaCodecDevice {
    surface: *mut c_void,
    native_window: *mut c_void,
    create_window: c_int,
}

unsafe extern "C" {
    fn av_mediacodec_release_buffer(buffer: *mut c_void, render: c_int) -> c_int;
}

/// Where one decoder's pictures arrive.
pub(crate) struct Stage {
    reader: ImageReader,
    arrived: Arc<(Mutex<u32>, Condvar)>,
    device: *mut sys::AVBufferRef,
}

// SAFETY: the image reader and the device reference are used by one thread at
// a time, the one holding the decoder; neither is bound to a thread.
unsafe impl Send for Stage {}

impl Stage {
    pub(crate) fn new(width: u32, height: u32) -> Result<Stage, String> {
        let mut reader = ImageReader::new_with_usage(
            width as i32,
            height as i32,
            ImageFormat::PRIVATE,
            HardwareBufferUsage::GPU_SAMPLED_IMAGE,
            3,
        )
        .map_err(|error| format!("no image reader: {error}"))?;
        let arrived = Arc::new((Mutex::new(0u32), Condvar::new()));
        let bell = Arc::clone(&arrived);
        reader
            .set_image_listener(Box::new(move |_| {
                *bell.0.lock().unwrap_or_else(|p| p.into_inner()) += 1;
                bell.1.notify_one();
            }))
            .map_err(|error| format!("no image listener: {error}"))?;
        let window = reader
            .window()
            .map_err(|error| format!("no window: {error}"))?;
        // SAFETY: a fresh device context, its typed half filled in before it
        // is initialised; FFmpeg releases the window reference it is given.
        let device = unsafe {
            let mut device = sys::av_hwdevice_ctx_alloc(sys::AVHWDeviceType::MEDIACODEC);
            if device.is_null() {
                return Err("no device context".to_owned());
            }
            let context = (*device).data as *mut sys::AVHWDeviceContext;
            let typed = (*context).hwctx as *mut MediaCodecDevice;
            (*typed).native_window = window.ptr().as_ptr().cast();
            std::mem::forget(window);
            let made = sys::av_hwdevice_ctx_init(device);
            if made < 0 {
                sys::av_buffer_unref(&mut device);
                return Err(format!("the device context would not start ({made})"));
            }
            device
        };
        Ok(Stage {
            reader,
            arrived,
            device,
        })
    }

    /// The device a codec is opened with to decode onto this stage.
    pub(crate) fn device(&self) -> *mut sys::AVBufferRef {
        self.device
    }

    /// Draws `frame`, a picture still on the chip, as `shape` and reads it
    /// back: RGBA, rows packed, upright.
    pub(crate) fn land(&self, frame: &Video, shape: &Shape) -> Result<Vec<u8>, String> {
        *self.arrived.0.lock().unwrap_or_else(|p| p.into_inner()) = 0;
        // SAFETY: a MEDIACODEC frame holds its buffer in the fourth plane.
        let released = unsafe {
            let buffer = (&(*frame.as_ptr()).data)[3];
            if buffer.is_null() {
                return Err("the picture has no buffer".to_owned());
            }
            av_mediacodec_release_buffer(buffer.cast(), 1)
        };
        if released < 0 {
            return Err(format!("the chip would not show the picture ({released})"));
        }
        let image = self.image()?;
        let spare = || {
            SPARE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        let kept = spare().pop();
        let mut gl = match kept {
            Some(gl) => gl,
            None => Gl::new()?,
        };
        let drawn = gl.draw(&image, shape);
        spare().push(gl);
        drawn
    }

    fn image(&self) -> Result<Image, String> {
        let (count, bell) = &*self.arrived;
        let waiting = count.lock().unwrap_or_else(|p| p.into_inner());
        let (_count, late) = bell
            .wait_timeout_while(waiting, ARRIVES_WITHIN, |count| *count == 0)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if late.timed_out() {
            return Err("the picture did not arrive".to_owned());
        }
        match self.reader.acquire_next_image() {
            Ok(AcquireResult::Image(image)) => Ok(image),
            Ok(_) => Err("the picture was not in the queue".to_owned()),
            Err(error) => Err(format!("the picture could not be taken: {error}")),
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // SAFETY: our own reference, released once.
        unsafe { sys::av_buffer_unref(&mut self.device) };
    }
}

type Handle = *mut c_void;

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglGetDisplay(native: Handle) -> Handle;
    fn eglInitialize(display: Handle, major: *mut i32, minor: *mut i32) -> u32;
    fn eglBindAPI(api: u32) -> u32;
    fn eglChooseConfig(d: Handle, want: *const i32, out: *mut Handle, n: i32, got: *mut i32)
    -> u32;
    fn eglCreateContext(d: Handle, config: Handle, share: Handle, want: *const i32) -> Handle;
    fn eglCreatePbufferSurface(d: Handle, config: Handle, want: *const i32) -> Handle;
    fn eglMakeCurrent(d: Handle, draw: Handle, read: Handle, context: Handle) -> u32;
    fn eglGetCurrentDisplay() -> Handle;
    fn eglGetCurrentContext() -> Handle;
    fn eglGetCurrentSurface(which: i32) -> Handle;
    fn eglGetError() -> i32;
    fn eglGetProcAddress(name: *const c_char) -> Handle;
}

#[link(name = "GLESv3")]
unsafe extern "C" {
    fn glCreateShader(kind: u32) -> u32;
    fn glShaderSource(shader: u32, n: i32, text: *const *const c_char, lengths: *const i32);
    fn glCompileShader(shader: u32);
    fn glGetShaderiv(shader: u32, what: u32, out: *mut i32);
    fn glGetShaderInfoLog(shader: u32, room: i32, length: *mut i32, out: *mut c_char);
    fn glDeleteShader(shader: u32);
    fn glCreateProgram() -> u32;
    fn glAttachShader(program: u32, shader: u32);
    fn glLinkProgram(program: u32);
    fn glGetProgramiv(program: u32, what: u32, out: *mut i32);
    fn glUseProgram(program: u32);
    fn glGetUniformLocation(program: u32, name: *const c_char) -> i32;
    fn glUniform1i(at: i32, value: i32);
    fn glUniform2i(at: i32, x: i32, y: i32);
    fn glUniform2f(at: i32, x: f32, y: f32);
    fn glUniform3f(at: i32, x: f32, y: f32, z: f32);
    fn glUniform4f(at: i32, x: f32, y: f32, z: f32, w: f32);
    fn glUniformMatrix3fv(at: i32, n: i32, transpose: u8, value: *const f32);
    fn glGenTextures(n: i32, out: *mut u32);
    fn glDeleteTextures(n: i32, names: *const u32);
    fn glBindTexture(target: u32, texture: u32);
    fn glTexParameteri(target: u32, name: u32, value: i32);
    fn glGenFramebuffers(n: i32, out: *mut u32);
    fn glDeleteFramebuffers(n: i32, names: *const u32);
    fn glBindFramebuffer(target: u32, framebuffer: u32);
    fn glFramebufferTexture2D(target: u32, at: u32, kind: u32, texture: u32, level: i32);
    fn glCheckFramebufferStatus(target: u32) -> u32;
    fn glViewport(x: i32, y: i32, width: i32, height: i32);
    fn glDrawArrays(mode: u32, first: i32, count: i32);
    fn glGetError() -> u32;
    fn glFinish();
}

const EGL_DRAW: i32 = 0x3059;
const EGL_READ: i32 = 0x305A;
const EGL_NONE: i32 = 0x3038;
const EXTERNAL: u32 = 0x8D65;
const TEXTURE_2D: u32 = 0x0DE1;
const FRAMEBUFFER: u32 = 0x8D40;
const LINEAR: i32 = 0x2601;
const CLAMP: i32 = 0x812F;

/// The picture's own YCbCr, sampled raw and converted here with the
/// stream's matrix and range: left to the driver, both would be its guess.
/// `taps` bilinear samples a side cover what one drawn pixel covers of the
/// picture, so shrinking it does not make fine detail crawl.
const VERTEX: &CStr = c"#version 300 es
out highp vec2 at;
void main() {
    vec2 corner = vec2(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0);
    at = corner * 0.5;
    gl_Position = vec4(corner, 0.0, 1.0);
}
";
const FRAGMENT: &CStr = c"#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
#extension GL_EXT_YUV_target : require
precision highp float;
uniform __samplerExternal2DY2YEXT picture;
uniform vec4 turn;
uniform vec4 crop;
uniform vec4 inside;
uniform vec2 tap;
uniform ivec2 taps;
uniform mat3 colour;
uniform vec3 zero;
in highp vec2 at;
out vec4 drawn;
void main() {
    vec2 turned = turn.xy * at.x + turn.zw * at.y + 0.5;
    vec2 middle = crop.xy + crop.zw * turned;
    vec2 first = middle - 0.5 * tap * vec2(taps - 1);
    vec3 sum = vec3(0.0);
    for (int y = 0; y < taps.y; y++)
        for (int x = 0; x < taps.x; x++)
            sum += texture(picture, clamp(first + tap * vec2(x, y), inside.xy, inside.zw)).xyz;
    drawn = vec4(clamp(colour * (sum / float(taps.x * taps.y) - zero), 0.0, 1.0), 1.0);
}
";

type ClientBuffer = unsafe extern "C" fn(*const c_void) -> Handle;
type CreateImage = unsafe extern "C" fn(Handle, Handle, u32, Handle, *const i32) -> Handle;
type DestroyImage = unsafe extern "C" fn(Handle, Handle) -> u32;
type TargetTexture = unsafe extern "C" fn(u32, Handle);

/// The contexts nobody draws with this moment: as many in all as readers
/// ever drew at once.
static SPARE: Mutex<Vec<Gl>> = Mutex::new(Vec::new());

struct Gl {
    display: Handle,
    context: Handle,
    surface: Handle,
    client_buffer: ClientBuffer,
    create_image: CreateImage,
    destroy_image: DestroyImage,
    target_texture: TargetTexture,
    program: u32,
    uniforms: [i32; 7],
    /// What pictures are drawn on, one a size.
    canvases: HashMap<(u32, u32), Canvas>,
}

/// A buffer the graphics chip draws on and the processor reads through its
/// caches: `glReadPixels` took 17 ms for a 1080p picture on a Galaxy S24+,
/// out of memory the processor reads a word at a time.
struct Canvas {
    buffer: HardwareBufferRef,
    /// The buffer's row, in pixels.
    stride: usize,
    image: Handle,
    texture: u32,
    framebuffer: u32,
}

// SAFETY: the context is current only inside `draw`, for whoever took it.
unsafe impl Send for Gl {}

/// Makes the context current, and what was current before again at the end.
struct Current {
    display: Handle,
    before: (Handle, Handle, Handle, Handle),
}

impl Current {
    fn enter(display: Handle, surface: Handle, context: Handle) -> Result<Current, String> {
        // SAFETY: live handles; the queries take nothing.
        unsafe {
            let before = (
                eglGetCurrentDisplay(),
                eglGetCurrentSurface(EGL_DRAW),
                eglGetCurrentSurface(EGL_READ),
                eglGetCurrentContext(),
            );
            if eglMakeCurrent(display, surface, surface, context) == 0 {
                return Err(format!(
                    "the context would not start ({:#x})",
                    eglGetError()
                ));
            }
            Ok(Current { display, before })
        }
    }
}

impl Drop for Current {
    fn drop(&mut self) {
        let (display, draw, read, context) = self.before;
        // SAFETY: the handles that were current on this thread, or none.
        unsafe {
            if context.is_null() {
                let none = ptr::null_mut();
                eglMakeCurrent(self.display, none, none, none);
            } else {
                eglMakeCurrent(display, draw, read, context);
            }
        }
    }
}

impl Gl {
    fn new() -> Result<Gl, String> {
        // SAFETY: EGL's own start-up order, every answer checked before it is
        // used; the attribute lists end in EGL_NONE.
        unsafe {
            let display = eglGetDisplay(ptr::null_mut());
            if display.is_null()
                || eglInitialize(display, ptr::null_mut(), ptr::null_mut()) == 0
                || eglBindAPI(0x30A0) == 0
            {
                return Err("no EGL display".to_owned());
            }
            // An ES 3 config with a pbuffer.
            let want = [
                0x3040, 0x40, 0x3033, 0x1, 0x3024, 8, 0x3023, 8, 0x3022, 8, EGL_NONE,
            ];
            let mut config = ptr::null_mut();
            let mut got = 0;
            if eglChooseConfig(display, want.as_ptr(), &mut config, 1, &mut got) == 0 || got < 1 {
                return Err("no EGL config".to_owned());
            }
            let version = [0x3098, 3, EGL_NONE];
            let context = eglCreateContext(display, config, ptr::null_mut(), version.as_ptr());
            let one = [0x3057, 1, 0x3056, 1, EGL_NONE];
            let surface = eglCreatePbufferSurface(display, config, one.as_ptr());
            if context.is_null() || surface.is_null() {
                return Err(format!("no EGL context ({:#x})", eglGetError()));
            }
            let find = |name: &CStr| {
                let found = eglGetProcAddress(name.as_ptr());
                (!found.is_null())
                    .then_some(found)
                    .ok_or_else(|| format!("no {}", name.to_string_lossy()))
            };
            let _current = Current::enter(display, surface, context)?;
            let program = program()?;
            let at = |name: &CStr| glGetUniformLocation(program, name.as_ptr());
            Ok(Gl {
                display,
                context,
                surface,
                client_buffer: std::mem::transmute::<Handle, ClientBuffer>(find(
                    c"eglGetNativeClientBufferANDROID",
                )?),
                create_image: std::mem::transmute::<Handle, CreateImage>(find(
                    c"eglCreateImageKHR",
                )?),
                destroy_image: std::mem::transmute::<Handle, DestroyImage>(find(
                    c"eglDestroyImageKHR",
                )?),
                target_texture: std::mem::transmute::<Handle, TargetTexture>(find(
                    c"glEGLImageTargetTexture2DOES",
                )?),
                program,
                uniforms: [
                    at(c"turn"),
                    at(c"crop"),
                    at(c"inside"),
                    at(c"tap"),
                    at(c"taps"),
                    at(c"colour"),
                    at(c"zero"),
                ],
                canvases: HashMap::new(),
            })
        }
    }

    fn draw(&mut self, image: &Image, shape: &Shape) -> Result<Vec<u8>, String> {
        let buffer = image
            .hardware_buffer()
            .map_err(|error| format!("the picture has no hardware buffer: {error}"))?;
        let described = buffer.describe();
        let held = (described.width as f32, described.height as f32);
        let crop = image
            .crop_rect()
            .map_err(|error| format!("the picture has no crop: {error}"))?;
        let (left, top) = (crop.left as f32, crop.top as f32);
        let shown = (crop.right as f32 - left, crop.bottom as f32 - top);
        if shown.0 < 1.0 || shown.1 < 1.0 {
            return Err("the picture is empty".to_owned());
        }
        let _current = Current::enter(self.display, self.surface, self.context)?;
        let (width, height) = (shape.width as i32, shape.height as i32);
        self.make_canvas(shape.width, shape.height)?;
        let canvas = &self.canvases[&(shape.width, shape.height)];
        // Where the drawn picture's right and down point in the source.
        let turn: [f32; 4] = match shape.rotation {
            90 => [0.0, -1.0, 1.0, 0.0],
            180 => [-1.0, 0.0, 0.0, -1.0],
            270 => [0.0, 1.0, -1.0, 0.0],
            _ => [1.0, 0.0, 0.0, 1.0],
        };
        let drawn = if shape.rotation.rem_euclid(180) == 90 {
            (shape.height as f32, shape.width as f32)
        } else {
            (shape.width as f32, shape.height as f32)
        };
        let ratio = (shown.0 / drawn.0, shown.1 / drawn.1);
        let taps = |ratio: f32| ((ratio / 2.0).ceil() as i32).clamp(1, 8);
        let taps = (taps(ratio.0), taps(ratio.1));
        let (colour, zero) = conversion(shape.weights, shape.full_range);
        // SAFETY: the context is current; the image, and so its buffer, lives
        // until `glFinish` has waited for the drawing.
        unsafe {
            while glGetError() != 0 {}
            let source = (self.create_image)(
                self.display,
                ptr::null_mut(),
                0x3140,
                (self.client_buffer)(buffer.as_ptr().cast()),
                [EGL_NONE].as_ptr(),
            );
            if source.is_null() {
                return Err(format!("the picture would not bind ({:#x})", eglGetError()));
            }
            let mut texture = 0;
            glGenTextures(1, &mut texture);
            glBindTexture(EXTERNAL, texture);
            (self.target_texture)(EXTERNAL, source);
            for (name, value) in [
                (0x2801, LINEAR),
                (0x2800, LINEAR),
                (0x2802, CLAMP),
                (0x2803, CLAMP),
            ] {
                glTexParameteri(EXTERNAL, name, value);
            }
            glBindFramebuffer(FRAMEBUFFER, canvas.framebuffer);
            glViewport(0, 0, width, height);
            glUseProgram(self.program);
            let [u_turn, u_crop, u_inside, u_tap, u_taps, u_colour, u_zero] = self.uniforms;
            glUniform4f(u_turn, turn[0], turn[1], turn[2], turn[3]);
            glUniform4f(
                u_crop,
                left / held.0,
                top / held.1,
                shown.0 / held.0,
                shown.1 / held.1,
            );
            glUniform4f(
                u_inside,
                (left + 0.5) / held.0,
                (top + 0.5) / held.1,
                (left + shown.0 - 0.5) / held.0,
                (top + shown.1 - 0.5) / held.1,
            );
            glUniform2f(
                u_tap,
                ratio.0 / taps.0 as f32 / held.0,
                ratio.1 / taps.1 as f32 / held.1,
            );
            glUniform2i(u_taps, taps.0, taps.1);
            glUniformMatrix3fv(u_colour, 1, 0, colour.as_ptr());
            glUniform3f(u_zero, zero[0], zero[1], zero[2]);
            glDrawArrays(4, 0, 3);
            glFinish();
            let error = glGetError();
            glBindFramebuffer(FRAMEBUFFER, 0);
            glDeleteTextures(1, &texture);
            (self.destroy_image)(self.display, source);
            if error != 0 {
                return Err(format!("the picture would not draw ({error:#x})"));
            }
        }
        canvas.read(shape.width as usize, shape.height as usize)
    }

    /// Makes the canvas of this size, the first time.
    fn make_canvas(&mut self, width: u32, height: u32) -> Result<(), String> {
        if self.canvases.contains_key(&(width, height)) {
            return Ok(());
        }
        let buffer = HardwareBuffer::allocate(HardwareBufferDesc {
            width,
            height,
            layers: 1,
            format: HardwareBufferFormat::R8G8B8A8_UNORM,
            usage: HardwareBufferUsage::GPU_FRAMEBUFFER | HardwareBufferUsage::CPU_READ_OFTEN,
            stride: 0,
        })
        .map_err(|error| format!("no canvas of {width}x{height}: {error}"))?;
        let stride = buffer.describe().stride as usize;
        // SAFETY: the context is current; names it made itself, and a buffer
        // the canvas keeps for as long as the image over it.
        unsafe {
            if self.canvases.len() >= 4 {
                for (_, canvas) in self.canvases.drain() {
                    glDeleteFramebuffers(1, &canvas.framebuffer);
                    glDeleteTextures(1, &canvas.texture);
                    (self.destroy_image)(self.display, canvas.image);
                }
            }
            let image = (self.create_image)(
                self.display,
                ptr::null_mut(),
                0x3140,
                (self.client_buffer)(buffer.as_ptr().cast()),
                [EGL_NONE].as_ptr(),
            );
            if image.is_null() {
                return Err(format!("the canvas would not bind ({:#x})", eglGetError()));
            }
            let (mut texture, mut framebuffer) = (0, 0);
            glGenTextures(1, &mut texture);
            glBindTexture(TEXTURE_2D, texture);
            (self.target_texture)(TEXTURE_2D, image);
            glGenFramebuffers(1, &mut framebuffer);
            glBindFramebuffer(FRAMEBUFFER, framebuffer);
            glFramebufferTexture2D(FRAMEBUFFER, 0x8CE0, TEXTURE_2D, texture, 0);
            let status = glCheckFramebufferStatus(FRAMEBUFFER);
            if status != 0x8CD5 {
                glDeleteFramebuffers(1, &framebuffer);
                glDeleteTextures(1, &texture);
                (self.destroy_image)(self.display, image);
                return Err(format!("no canvas of {width}x{height} ({status:#x})"));
            }
            self.canvases.insert(
                (width, height),
                Canvas {
                    buffer,
                    stride,
                    image,
                    texture,
                    framebuffer,
                },
            );
        }
        Ok(())
    }
}

impl Canvas {
    /// The drawn picture, its rows packed. The first row is the first
    /// drawn, which is the picture's top: nothing to flip.
    fn read(&self, width: usize, height: usize) -> Result<Vec<u8>, String> {
        let start = self
            .buffer
            .lock(HardwareBufferUsage::CPU_READ_OFTEN, None, None)
            .map_err(|error| format!("the canvas would not open: {error}"))?;
        let mut pixels = Vec::with_capacity(width * height * 4);
        for row in 0..height {
            // SAFETY: locked for reading, `height` rows of `stride` pixels,
            // each at least `width` long.
            pixels.extend_from_slice(unsafe {
                std::slice::from_raw_parts(start.cast::<u8>().add(row * self.stride * 4), width * 4)
            });
        }
        self.buffer
            .unlock()
            .map_err(|error| format!("the canvas would not close: {error}"))?;
        Ok(pixels)
    }
}

/// The matrix, by columns, and the zero that take sampled YCbCr to RGB.
fn conversion((kr, kb): (f32, f32), full: bool) -> ([f32; 9], [f32; 3]) {
    let kg = 1.0 - kr - kb;
    let (luma, chroma, black) = if full {
        (1.0, 1.0, 0.0)
    } else {
        (255.0 / 219.0, 255.0 / 224.0, 16.0 / 255.0)
    };
    let (red, blue) = (2.0 * (1.0 - kr) * chroma, 2.0 * (1.0 - kb) * chroma);
    (
        [
            luma,
            luma,
            luma,
            0.0,
            -blue * kb / kg,
            blue,
            red,
            -red * kr / kg,
            0.0,
        ],
        [black, 128.0 / 255.0, 128.0 / 255.0],
    )
}

fn program() -> Result<u32, String> {
    // SAFETY: a current context, NUL-terminated sources, and a log buffer
    // whose length is the one given.
    unsafe {
        let compile = |kind: u32, text: &CStr| -> Result<u32, String> {
            let shader = glCreateShader(kind);
            glShaderSource(shader, 1, &text.as_ptr(), ptr::null());
            glCompileShader(shader);
            let mut done = 0;
            glGetShaderiv(shader, 0x8B81, &mut done);
            if done == 0 {
                let mut said = [0 as c_char; 512];
                glGetShaderInfoLog(shader, 512, ptr::null_mut(), said.as_mut_ptr());
                let said = CStr::from_ptr(said.as_ptr()).to_string_lossy().into_owned();
                glDeleteShader(shader);
                return Err(format!("the shader would not compile: {said}"));
            }
            Ok(shader)
        };
        let vertex = compile(0x8B31, VERTEX)?;
        let fragment = compile(0x8B30, FRAGMENT)?;
        let program = glCreateProgram();
        glAttachShader(program, vertex);
        glAttachShader(program, fragment);
        glLinkProgram(program);
        glDeleteShader(vertex);
        glDeleteShader(fragment);
        let mut done = 0;
        glGetProgramiv(program, 0x8B82, &mut done);
        if done == 0 {
            return Err("the shader would not link".to_owned());
        }
        glUseProgram(program);
        glUniform1i(glGetUniformLocation(program, c"picture".as_ptr()), 0);
        Ok(program)
    }
}
