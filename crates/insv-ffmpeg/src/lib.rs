//! Minimal FFmpeg bindings for the Linux backend: raw `sys` bindings
//! generated against the installed headers, RAII owners for the few FFmpeg
//! objects we hold, the shared VAAPI device, and NAL-unit helpers for moving
//! between Annex B and MP4's length-prefixed form.
//!
//! Empty on macOS, which uses VideoToolbox / AudioToolbox instead.

#![cfg(not(target_os = "macos"))]

pub mod nal;

#[allow(non_camel_case_types, non_snake_case, non_upper_case_globals, dead_code, unnecessary_transmutes, clippy::all)]
pub mod sys {
    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr::{self, NonNull},
    sync::{Once, OnceLock},
};

#[derive(Debug, thiserror::Error)]
#[error("{what}: {message} ({code})")]
pub struct Error {
    pub what: &'static str,
    pub code: i32,
    pub message: String,
}

impl Error {
    pub fn new(what: &'static str, code: i32) -> Self {
        let mut buf = [0 as c_char; 128];
        // SAFETY: av_strerror writes a NUL-terminated string into `buf`.
        let message = unsafe {
            sys::av_strerror(code, buf.as_mut_ptr(), buf.len());
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        };
        Self { what, code, message }
    }

    /// An error that isn't an FFmpeg return code.
    pub fn other(what: &'static str, message: impl Into<String>) -> Self {
        Self { what, code: -1, message: message.into() }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// FFmpeg's `AVERROR(e)`.
pub const fn averror(errno: i32) -> i32 {
    -errno
}

const fn fftag(a: u8, b: u8, c: u8, d: u8) -> i32 {
    -((a as i32) | ((b as i32) << 8) | ((c as i32) << 16) | ((d as i32) << 24))
}

pub const EAGAIN: i32 = averror(11);
/// `AVERROR_INVALIDDATA`: damaged input.
pub const INVALIDDATA: i32 = fftag(b'I', b'N', b'D', b'A');
/// `AV_NOPTS_VALUE` (a cast macro bindgen can't evaluate).
pub const NOPTS: i64 = i64::MIN;
pub const EOF: i32 = fftag(b'E', b'O', b'F', b' ');

/// Passes non-negative return values through; negative ones become errors.
pub fn check(what: &'static str, ret: c_int) -> Result<c_int> {
    if ret < 0 { Err(Error::new(what, ret)) } else { Ok(ret) }
}

/// Keeps FFmpeg's own logging to real errors (and `INSV_FFMPEG_LOG=1` for everything).
pub fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let level = if std::env::var_os("INSV_FFMPEG_LOG").is_some_and(|v| v != "0") { sys::AV_LOG_VERBOSE } else { sys::AV_LOG_ERROR };
        // SAFETY: plain setter.
        unsafe { sys::av_log_set_level(level as c_int) };
    });
}

macro_rules! owner {
    ($(#[$m:meta])* $name:ident, $ty:ty, $free:expr) => {
        $(#[$m])*
        pub struct $name(NonNull<$ty>);

        // SAFETY: owned exclusively; FFmpeg objects have no thread affinity.
        unsafe impl Send for $name {}

        impl $name {
            pub fn as_ptr(&self) -> *const $ty {
                self.0.as_ptr()
            }

            pub fn as_mut_ptr(&mut self) -> *mut $ty {
                self.0.as_ptr()
            }

            /// # Safety
            /// `p` must be a valid, owned object of this type.
            pub unsafe fn from_raw(p: *mut $ty) -> Option<Self> {
                NonNull::new(p).map(Self)
            }
        }

        impl std::ops::Deref for $name {
            type Target = $ty;
            fn deref(&self) -> &$ty {
                // SAFETY: valid while owned.
                unsafe { self.0.as_ref() }
            }
        }

        impl std::ops::DerefMut for $name {
            fn deref_mut(&mut self) -> &mut $ty {
                // SAFETY: valid and exclusively owned.
                unsafe { self.0.as_mut() }
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                let mut p = self.0.as_ptr();
                // SAFETY: frees the object we own exactly once.
                unsafe { $free(&mut p) };
            }
        }
    };
}

owner!(
    /// An `AVFrame` (its data buffers are reference counted).
    Frame,
    sys::AVFrame,
    |p: &mut *mut sys::AVFrame| sys::av_frame_free(p)
);
owner!(
    /// An `AVPacket`.
    Packet,
    sys::AVPacket,
    |p: &mut *mut sys::AVPacket| sys::av_packet_free(p)
);
owner!(
    /// An `AVCodecContext`.
    CodecContext,
    sys::AVCodecContext,
    |p: &mut *mut sys::AVCodecContext| sys::avcodec_free_context(p)
);
owner!(
    /// An `SwrContext`.
    Resampler,
    sys::SwrContext,
    |p: &mut *mut sys::SwrContext| sys::swr_free(p)
);
owner!(
    /// An opened input (`AVFormatContext`).
    Input,
    sys::AVFormatContext,
    |p: &mut *mut sys::AVFormatContext| sys::avformat_close_input(p)
);

// SAFETY: a frame's buffers are immutable once decoded and their reference
// counts are atomic, so shared reads from several threads are fine. Through
// a shared `&Frame` only reads are possible (`Deref` gives `&AVFrame`);
// mutating needs `&mut Frame`, which can't coexist with other references.
unsafe impl Sync for Frame {}

impl Frame {
    pub fn new() -> Self {
        // SAFETY: allocation; null only on OOM.
        unsafe { Self::from_raw(sys::av_frame_alloc()) }.expect("av_frame_alloc")
    }

    /// A new frame referencing the same data (no copy).
    pub fn new_ref(&self) -> Option<Self> {
        // SAFETY: valid frame; av_frame_clone takes new references.
        unsafe { Self::from_raw(sys::av_frame_clone(self.as_ptr())) }
    }

    /// Drops the data references (keeps the allocation for reuse).
    pub fn unref(&mut self) {
        // SAFETY: valid frame.
        unsafe { sys::av_frame_unref(self.as_mut_ptr()) };
    }
}

impl Default for Frame {
    fn default() -> Self {
        Self::new()
    }
}

impl Packet {
    pub fn new() -> Self {
        // SAFETY: allocation; null only on OOM.
        unsafe { Self::from_raw(sys::av_packet_alloc()) }.expect("av_packet_alloc")
    }

    /// The packet's payload.
    pub fn data(&self) -> &[u8] {
        if self.data.is_null() || self.size <= 0 {
            return &[];
        }
        // SAFETY: `data` holds `size` bytes while the packet is referenced.
        unsafe { std::slice::from_raw_parts(self.data, self.size as usize) }
    }

    pub fn unref(&mut self) {
        // SAFETY: valid packet.
        unsafe { sys::av_packet_unref(self.as_mut_ptr()) };
    }
}

impl Default for Packet {
    fn default() -> Self {
        Self::new()
    }
}

/// A codec from FFmpeg's registry (static for the life of the process).
#[derive(Clone, Copy)]
pub struct Codec(NonNull<sys::AVCodec>);

// SAFETY: registry entries are immutable statics.
unsafe impl Send for Codec {}
unsafe impl Sync for Codec {}

impl Codec {
    pub fn decoder(id: sys::AVCodecID) -> Option<Self> {
        // SAFETY: registry lookup.
        NonNull::new(unsafe { sys::avcodec_find_decoder(id) }.cast_mut()).map(Self)
    }

    pub fn encoder(id: sys::AVCodecID) -> Option<Self> {
        // SAFETY: registry lookup.
        NonNull::new(unsafe { sys::avcodec_find_encoder(id) }.cast_mut()).map(Self)
    }

    pub fn encoder_by_name(name: &str) -> Option<Self> {
        let name = CString::new(name).ok()?;
        // SAFETY: registry lookup with a NUL-terminated name.
        NonNull::new(unsafe { sys::avcodec_find_encoder_by_name(name.as_ptr()) }.cast_mut()).map(Self)
    }

    pub fn as_ptr(self) -> *const sys::AVCodec {
        self.0.as_ptr()
    }

    pub fn name(self) -> &'static str {
        // SAFETY: registry entries have static, NUL-terminated names.
        unsafe { CStr::from_ptr((*self.0.as_ptr()).name) }.to_str().unwrap_or("?")
    }
}

impl CodecContext {
    pub fn new(codec: Codec) -> Result<Self> {
        // SAFETY: `codec` is a registry entry.
        unsafe { Self::from_raw(sys::avcodec_alloc_context3(codec.as_ptr())) }.ok_or_else(|| Error::other("avcodec_alloc_context3", "out of memory"))
    }

    /// Copies `data` into the context's (padded) extradata.
    pub fn set_extradata(&mut self, data: &[u8]) -> Result<()> {
        let padding = sys::AV_INPUT_BUFFER_PADDING_SIZE as usize;
        let size = c_int::try_from(data.len() + padding).map_err(|_| Error::other("extradata", "too large"))? - padding as c_int;
        // SAFETY: av_mallocz returns a zeroed buffer of the requested size; the
        // context frees it.
        unsafe {
            let buf = sys::av_mallocz(data.len() + padding) as *mut u8;
            assert!(!buf.is_null(), "av_mallocz");
            ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
            if !self.extradata.is_null() {
                sys::av_free(self.extradata.cast());
            }
            self.extradata = buf;
            self.extradata_size = size;
        }
        Ok(())
    }

    pub fn extradata(&self) -> &[u8] {
        if self.extradata.is_null() || self.extradata_size <= 0 {
            return &[];
        }
        // SAFETY: extradata holds `extradata_size` bytes.
        unsafe { std::slice::from_raw_parts(self.extradata, self.extradata_size as usize) }
    }

    /// Sets a private/AVOption on the context (searching its children too).
    pub fn set_option(&mut self, key: &str, value: &str) -> Result<()> {
        // SAFETY: an AVCodecContext is AVClass-enabled.
        unsafe { set_option(self.as_mut_ptr().cast(), key, value) }
    }

    /// `avcodec_open2`.
    pub fn open(&mut self, codec: Codec) -> Result<()> {
        // SAFETY: valid context and codec.
        check("avcodec_open2", unsafe { sys::avcodec_open2(self.as_mut_ptr(), codec.as_ptr(), ptr::null_mut()) })?;
        Ok(())
    }
}

impl Resampler {
    pub fn set_option(&mut self, key: &str, value: &str) -> Result<()> {
        // SAFETY: an SwrContext is AVClass-enabled.
        unsafe { set_option(self.as_mut_ptr().cast(), key, value) }
    }
}

/// `av_opt_set`, searching the object's children too.
///
/// # Safety
/// `obj` must point to a live AVClass-enabled FFmpeg object.
unsafe fn set_option(obj: *mut c_void, key: &str, value: &str) -> Result<()> {
    let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) else { return Err(Error::other("av_opt_set", "option contains a NUL byte")) };
    // SAFETY: per the contract; strings are NUL-terminated.
    check("av_opt_set", unsafe { sys::av_opt_set(obj, k.as_ptr(), v.as_ptr(), sys::AV_OPT_SEARCH_CHILDREN as c_int) }).map(drop)
}

/// A reference to an `AVBufferRef`-counted object (devices, pools).
pub struct BufferRef(NonNull<sys::AVBufferRef>);

// SAFETY: AVBufferRef reference counting is atomic; the referenced hardware
// device context is thread-safe for the operations FFmpeg performs on it.
unsafe impl Send for BufferRef {}
unsafe impl Sync for BufferRef {}

impl BufferRef {
    /// # Safety
    /// `p` must be an owned buffer reference (or null).
    pub unsafe fn from_raw(p: *mut sys::AVBufferRef) -> Option<Self> {
        NonNull::new(p).map(Self)
    }

    pub fn as_ptr(&self) -> *mut sys::AVBufferRef {
        self.0.as_ptr()
    }

    /// A new reference (for handing ownership to FFmpeg).
    pub fn new_ref(&self) -> *mut sys::AVBufferRef {
        // SAFETY: valid reference.
        unsafe { sys::av_buffer_ref(self.0.as_ptr()) }
    }
}

impl Drop for BufferRef {
    fn drop(&mut self) {
        let mut p = self.0.as_ptr();
        // SAFETY: releases our reference.
        unsafe { sys::av_buffer_unref(&mut p) };
    }
}

/// Whether hardware acceleration is allowed (`INSV_HWACCEL=0` turns it off).
pub fn hwaccel_enabled() -> bool {
    std::env::var("INSV_HWACCEL").map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

/// The process-wide VAAPI device (`INSV_VAAPI_DEVICE` picks the render node),
/// or `None` if there's no usable VAAPI driver.
pub fn vaapi_device() -> Option<&'static BufferRef> {
    static DEVICE: OnceLock<Option<BufferRef>> = OnceLock::new();
    DEVICE
        .get_or_init(|| {
            init();
            if !hwaccel_enabled() {
                return None;
            }
            let node = std::env::var("INSV_VAAPI_DEVICE")
                .ok()
                .and_then(|s| CString::new(s).map_err(|_| eprintln!("INSV_VAAPI_DEVICE contains a NUL byte; using the default GPU")).ok());
            let mut device = ptr::null_mut();
            // SAFETY: out-pointer receives a new device reference on success.
            let ret = unsafe {
                sys::av_hwdevice_ctx_create(
                    &mut device,
                    sys::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                    node.as_ref().map_or(ptr::null(), |n| n.as_ptr()),
                    ptr::null_mut(),
                    0,
                )
            };
            if ret < 0 {
                if std::env::var_os("INSV_FFMPEG_LOG").is_some() {
                    eprintln!("VAAPI unavailable: {}", Error::new("av_hwdevice_ctx_create", ret));
                }
                return None;
            }
            NonNull::new(device).map(BufferRef)
        })
        .as_ref()
}

/// The VA-API display behind a VAAPI device from [`vaapi_device`].
pub fn vaapi_display(device: &BufferRef) -> sys::VADisplay {
    // SAFETY: a VAAPI device context's `hwctx` is an AVVAAPIDeviceContext.
    unsafe {
        let device = &*((*device.as_ptr()).data as *const sys::AVHWDeviceContext);
        (*(device.hwctx as *const sys::AVVAAPIDeviceContext)).display
    }
}

/// A pool of `width × height` VAAPI NV12 surfaces on `device`, `count` of
/// them made up front (0: as many as are needed).
pub fn vaapi_surfaces(device: &BufferRef, width: c_int, height: c_int, count: c_int) -> Result<BufferRef> {
    // SAFETY: allocates and initialises a frames context on the device; the
    // reference is owned by the returned BufferRef.
    unsafe {
        let frames =
            BufferRef::from_raw(sys::av_hwframe_ctx_alloc(device.as_ptr())).ok_or_else(|| Error::other("av_hwframe_ctx_alloc", "out of memory"))?;
        let fc = &mut *((*frames.as_ptr()).data as *mut sys::AVHWFramesContext);
        fc.format = sys::AVPixelFormat::AV_PIX_FMT_VAAPI;
        fc.sw_format = sys::AVPixelFormat::AV_PIX_FMT_NV12;
        fc.width = width;
        fc.height = height;
        fc.initial_pool_size = count;
        check("av_hwframe_ctx_init", sys::av_hwframe_ctx_init(frames.as_ptr()))?;
        Ok(frames)
    }
}

/// Number of CPU threads to give a software codec.
pub fn cpu_threads() -> c_int {
    std::thread::available_parallelism().map_or(4, |n| n.get()).min(16) as c_int
}
