//! HEVC decoding through FFmpeg: VAAPI hardware decoding when a driver is
//! available (surfaces downloaded to NV12 in system memory, halved by the GPU
//! first for a half-resolution preview), otherwise software decoding with
//! slice/WPP threading. Both keep zero output latency for the camera's
//! B-frame-less streams, so a submitted frame can be collected right away,
//! as with VideoToolbox.

use std::{
    collections::BTreeMap,
    ffi::c_int,
    marker::PhantomData,
    ptr::{self, NonNull},
    slice,
};

use insv::mp4::HevcConfig;
use insv_ffmpeg::{self as ff, BufferRef, CodecContext, EAGAIN, EOF, Error as FfError, INVALIDDATA, Packet, check, nal, sys};

use crate::{Error, Plane, Resolution, Result};

/// How frames are being decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Vaapi,
    Software,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Vaapi => "VAAPI",
            Backend::Software => "software",
        }
    }
}

/// A decoded NV12 (full-range 4:2:0, two-plane) frame in system memory.
pub struct Frame(ff::Frame);

impl Frame {
    /// Width and height of plane `i` (0 = luma, 1 = interleaved chroma).
    pub fn plane_size(&self, i: usize) -> (usize, usize) {
        let (w, h) = (self.0.width as usize, self.0.height as usize);
        if i == 0 { (w, h) } else { (w.div_ceil(2), h.div_ceil(2)) }
    }

    pub fn lock(&self) -> Locked<'_> {
        let plane = |i: usize| {
            let (width, height) = self.plane_size(i);
            // Validated positive when the frame was made (see `nv12_from`).
            let bytes_per_row = self.0.linesize[i].max(0) as usize;
            // SAFETY: NV12 frames we build hold `linesize * height` bytes per
            // plane for as long as the frame is referenced.
            let data = unsafe { std::slice::from_raw_parts(self.0.data[i], bytes_per_row * height) };
            Plane { data, width, height, bytes_per_row }
        };
        Locked { planes: [plane(0), plane(1)], _frame: PhantomData }
    }
}

/// CPU read access to a frame's planes.
pub struct Locked<'a> {
    pub planes: [Plane<'a>; 2],
    _frame: PhantomData<&'a Frame>,
}

/// A pool of equally sized buffers for NV12 frames, so steady-state decoding
/// doesn't map and fault in fresh memory for every frame.
struct Pool {
    pool: NonNull<sys::AVBufferPool>,
    size: usize,
}

// SAFETY: AVBufferPool is thread-safe; buffers may be returned from any thread.
unsafe impl Send for Pool {}

impl Pool {
    fn new(size: usize) -> Self {
        // SAFETY: default allocator; null only on OOM.
        let pool = unsafe { sys::av_buffer_pool_init(size, None) };
        Self { pool: NonNull::new(pool).expect("av_buffer_pool_init"), size }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let mut p = self.pool.as_ptr();
        // SAFETY: the pool is freed once its last outstanding buffer returns.
        unsafe { sys::av_buffer_pool_uninit(&mut p) };
    }
}

/// Row alignment of the NV12 frames we hand out.
const ROW_ALIGN: usize = 64;
/// Hardware surfaces beyond the decoder's references that we may hold while
/// downloading.
const EXTRA_HW_FRAMES: c_int = 4;

unsafe extern "C" fn pick_vaapi(ctx: *mut sys::AVCodecContext, formats: *const sys::AVPixelFormat) -> sys::AVPixelFormat {
    // SAFETY: FFmpeg passes a list terminated by AV_PIX_FMT_NONE.
    unsafe {
        let mut f = formats;
        while *f != sys::AVPixelFormat::AV_PIX_FMT_NONE {
            if *f == sys::AVPixelFormat::AV_PIX_FMT_VAAPI {
                return *f;
            }
            f = f.add(1);
        }
        sys::avcodec_default_get_format(ctx, formats)
    }
}

/// Downloads a VAAPI surface into `dst` (NV12, same size) by mapping it and
/// copying with streaming loads: the mapping is uncached (write-combined)
/// memory, which plain `memcpy` reads several times slower. `false` if the
/// surface can't be mapped (the caller then uses FFmpeg's transfer).
fn download_mapped(src: &ff::Frame, dst: &mut ff::Frame) -> bool {
    let mut mapped = ff::Frame::new();
    mapped.format = sys::AVPixelFormat::AV_PIX_FMT_NV12.0;
    // SAFETY: maps a decoded surface for reading; unmapped when `mapped` drops.
    if unsafe { sys::av_hwframe_map(mapped.as_mut_ptr(), src.as_ptr(), sys::AV_HWFRAME_MAP_READ.0 as c_int) } < 0
        || mapped.format != sys::AVPixelFormat::AV_PIX_FMT_NV12.0
        || mapped.width < dst.width
        || mapped.height < dst.height
    {
        return false;
    }
    let dst_data = [dst.data[0], dst.data[1], ptr::null_mut(), ptr::null_mut()];
    let dst_lines = [dst.linesize[0] as isize, dst.linesize[1] as isize, 0, 0];
    let src_data = [mapped.data[0] as *const u8, mapped.data[1] as *const u8, ptr::null(), ptr::null()];
    let src_lines = [mapped.linesize[0] as isize, mapped.linesize[1] as isize, 0, 0];
    // SAFETY: both frames hold NV12 planes of at least `dst`'s size.
    unsafe {
        sys::av_image_copy_uc_from(
            dst_data.as_ptr(),
            dst_lines.as_ptr(),
            src_data.as_ptr(),
            src_lines.as_ptr(),
            sys::AVPixelFormat::AV_PIX_FMT_NV12,
            dst.width,
            dst.height,
        )
    };
    true
}

/// `VA_INVALID_ID`.
const VA_INVALID: u32 = u32::MAX;

fn va(what: &'static str, status: sys::VAStatus) -> Result<()> {
    if status == sys::VA_STATUS_SUCCESS as sys::VAStatus { Ok(()) } else { Err(FfError::other(what, format!("VA-API status {status}")).into()) }
}

fn surface_id(frame: &ff::Frame) -> sys::VASurfaceID {
    // A VAAPI frame carries its surface ID in place of the fourth plane pointer.
    frame.data[3] as usize as sys::VASurfaceID
}

/// Halves VAAPI surfaces on the GPU (VA-API video processing), so that
/// downloading a frame copies a quarter of the pixels.
struct Scaler {
    display: sys::VADisplay,
    config: sys::VAConfigID,
    context: sys::VAContextID,
    /// Where the halved frames go.
    surfaces: BufferRef,
    /// Size of the frames it halves.
    source: (c_int, c_int),
    /// Frames in a row it failed to halve.
    failures: u32,
}

/// Failures in a row after which a decoder stops halving frames.
const SCALING_ATTEMPTS: u32 = 8;

// SAFETY: VA-API calls on one display are thread-safe; each scaler's
// context is only used by the decoder that owns it.
unsafe impl Send for Scaler {}

impl Scaler {
    fn halving(device: &BufferRef, (width, height): (c_int, c_int)) -> Result<Self> {
        let (w, h) = (width / 2, height / 2);
        let mut scaler = Self {
            display: ff::vaapi_display(device),
            config: VA_INVALID,
            context: VA_INVALID,
            surfaces: ff::vaapi_surfaces(device, w, h, 0)?,
            source: (width, height),
            failures: 0,
        };
        // SAFETY: a valid display and out-pointers; `Drop` releases what was made.
        unsafe {
            let (profile, entrypoint) = (sys::VAProfile::VAProfileNone, sys::VAEntrypoint::VAEntrypointVideoProc);
            va("vaCreateConfig", sys::vaCreateConfig(scaler.display, profile, entrypoint, ptr::null_mut(), 0, &mut scaler.config))?;
            let progressive = sys::VA_PROGRESSIVE as c_int;
            va("vaCreateContext", sys::vaCreateContext(scaler.display, scaler.config, w, h, progressive, ptr::null_mut(), 0, &mut scaler.context))?;
        }
        Ok(scaler)
    }

    /// A halved copy of the surface `src`.
    fn scale(&self, src: &ff::Frame) -> Result<ff::Frame> {
        let mut dst = ff::Frame::new();
        // SAFETY: takes a surface from our pool into `dst`.
        check("av_hwframe_get_buffer", unsafe { sys::av_hwframe_get_buffer(self.surfaces.as_ptr(), dst.as_mut_ptr(), 0) })?;
        let region = |f: &ff::Frame| sys::VARectangle { x: 0, y: 0, width: f.width as u16, height: f.height as u16 };
        let (from, to) = (region(src), region(&dst));
        // Same colours in and out: only the size changes.
        let colours = sys::VAProcColorProperties { color_range: sys::VA_SOURCE_RANGE_FULL as u8, ..Default::default() };
        let mut params = sys::VAProcPipelineParameterBuffer {
            surface: surface_id(src),
            surface_region: &from,
            surface_color_standard: sys::VAProcColorStandardType::VAProcColorStandardBT709,
            output_region: &to,
            output_color_standard: sys::VAProcColorStandardType::VAProcColorStandardBT709,
            filter_flags: sys::VA_FILTER_SCALING_HQ,
            input_color_properties: colours,
            output_color_properties: colours,
            ..Default::default()
        };
        // SAFETY: valid display, context and surfaces; the parameters outlive
        // the calls, and the buffer is destroyed after the picture is done.
        unsafe {
            let mut buffer = VA_INVALID;
            let kind = sys::VABufferType::VAProcPipelineParameterBufferType;
            let size = size_of_val(&params) as u32;
            va("vaCreateBuffer", sys::vaCreateBuffer(self.display, self.context, kind, size, 1, (&raw mut params).cast(), &mut buffer))?;
            let done = va("vaBeginPicture", sys::vaBeginPicture(self.display, self.context, surface_id(&dst))).and_then(|()| {
                let rendered = va("vaRenderPicture", sys::vaRenderPicture(self.display, self.context, &mut buffer, 1));
                rendered.and(va("vaEndPicture", sys::vaEndPicture(self.display, self.context)))
            });
            sys::vaDestroyBuffer(self.display, buffer);
            done?;
        }
        Ok(dst)
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        // SAFETY: destroys the IDs this scaler created (if it got that far).
        unsafe {
            if self.context != VA_INVALID {
                sys::vaDestroyContext(self.display, self.context);
            }
            if self.config != VA_INVALID {
                sys::vaDestroyConfig(self.display, self.config);
            }
        }
    }
}

/// Whether a decoder can halve VAAPI frames on the GPU.
enum Scaling {
    /// Not needed so far.
    Untried,
    Ready(Scaler),
    /// The driver can't: frames stay full size.
    Unavailable,
}

/// Planar 4:2:0 `src` into the NV12 frame `dst`, which is either the same
/// size or, with `half`, half of it (each pixel the mean of a 2×2 block, so
/// sizes must be multiples of 4).
fn planar_to_nv12(src: &ff::Frame, dst: &mut ff::Frame, half: bool) {
    let (w, h) = (dst.width as usize, dst.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    // SAFETY: `nv12_from` checked that the source planes hold rows of their
    // widths, and `dst` is a pooled frame of its size; every row is in bounds.
    let row = |plane: usize, y: usize, len: usize| unsafe { slice::from_raw_parts(src.data[plane].add(y * src.linesize[plane] as usize), len) };
    let row_mut =
        |plane: usize, y: usize, len: usize| unsafe { slice::from_raw_parts_mut(dst.data[plane].add(y * dst.linesize[plane] as usize), len) };
    let mean = |a: &[u8; 2], b: &[u8; 2]| ((a[0] as u16 + a[1] as u16 + b[0] as u16 + b[1] as u16 + 2) >> 2) as u8;
    for y in 0..h {
        let out = row_mut(0, y, w);
        if half {
            let (a, b) = (row(0, 2 * y, 2 * w).as_chunks().0, row(0, 2 * y + 1, 2 * w).as_chunks().0);
            for ((o, a), b) in out.iter_mut().zip(a).zip(b) {
                *o = mean(a, b);
            }
        } else {
            out.copy_from_slice(row(0, y, w));
        }
    }
    for y in 0..ch {
        let out = row_mut(1, y, 2 * cw).as_chunks_mut::<2>().0;
        if half {
            let pairs = |plane| (row(plane, 2 * y, 2 * cw).as_chunks().0, row(plane, 2 * y + 1, 2 * cw).as_chunks().0);
            let ((u0, u1), (v0, v1)) = (pairs(1), pairs(2));
            for (x, o) in out.iter_mut().enumerate() {
                *o = [mean(&u0[x], &u1[x]), mean(&v0[x], &v1[x])];
            }
        } else {
            for ((o, &u), &v) in out.iter_mut().zip(row(1, y, cw)).zip(row(2, y, cw)) {
                *o = [u, v];
            }
        }
    }
}

/// One FFmpeg HEVC decoder for one track.
pub struct Decoder {
    ctx: CodecContext,
    packet: Packet,
    /// Decoded frames not yet collected, by index (hardware surfaces or software frames).
    outputs: BTreeMap<usize, ff::Frame>,
    pool: Option<Pool>,
    backend: Backend,
    scaling: Scaling,
    /// The last frame handed out, repeated in place of frames that fail to
    /// decode (damaged recordings), as players do.
    last: Option<ff::Frame>,
    /// Frames concealed that way so far.
    concealed: u64,
}

impl Decoder {
    pub fn new(cfg: &HevcConfig, _timescale: u32) -> Result<Self> {
        ff::init();
        let find = |kind| cfg.parameter_sets.iter().find(|p| nal::hevc_type(p) == kind);
        let (Some(vps), Some(sps), Some(pps)) = (find(nal::HEVC_VPS), find(nal::HEVC_SPS), find(nal::HEVC_PPS)) else {
            return Err(Error::NoHevcConfig);
        };
        let mut hvcc = nal::hvcc(vps, sps, pps).ok_or(Error::NoHevcConfig)?;
        hvcc[21] = (hvcc[21] & !3) | (cfg.nal_length_size.clamp(1, 4) - 1);

        let device = ff::vaapi_device();
        match Self::open(&hvcc, device) {
            Ok(d) => Ok(d),
            // A driver that can't take this stream: decode it in software.
            Err(_) if device.is_some() => Self::open(&hvcc, None),
            Err(e) => Err(e),
        }
    }

    fn open(hvcc: &[u8], device: Option<&ff::BufferRef>) -> Result<Self> {
        let codec = ff::Codec::decoder(sys::AVCodecID::AV_CODEC_ID_HEVC)
            .ok_or_else(|| FfError::other("avcodec_find_decoder", "FFmpeg was built without an HEVC decoder"))?;
        let mut ctx = CodecContext::new(codec)?;
        ctx.set_extradata(hvcc)?;
        match device {
            Some(device) => {
                ctx.hw_device_ctx = device.new_ref();
                ctx.get_format = Some(pick_vaapi);
                ctx.extra_hw_frames = EXTRA_HW_FRAMES;
                ctx.thread_count = 1;
            }
            None => {
                // WPP/slice threading parallelises the camera's streams
                // without the output delay of frame threading.
                ctx.thread_type = sys::FF_THREAD_SLICE as c_int;
                ctx.thread_count = ff::cpu_threads();
            }
        }
        ctx.open(codec)?;
        Ok(Self {
            ctx,
            packet: Packet::new(),
            outputs: BTreeMap::new(),
            pool: None,
            backend: if device.is_some() { Backend::Vaapi } else { Backend::Software },
            scaling: Scaling::Untried,
            last: None,
            concealed: 0,
        })
    }

    /// The backend this decoder is using (VAAPI may still refuse a stream
    /// at its first frame and fall back to software).
    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// Queues one sample for decoding. With `output == false` the frame is
    /// decoded only as a reference (used when seeking); otherwise collect it
    /// with [`Decoder::wait`].
    pub fn submit(&mut self, data: &[u8], _pts: i64, output: bool, index: usize) -> Result<()> {
        // Not reference counted: FFmpeg copies the bytes (with padding).
        let size = c_int::try_from(data.len()).map_err(|_| FfError::other("decode", "sample too large"))?;
        let p = &mut *self.packet;
        p.data = data.as_ptr().cast_mut();
        p.size = size;
        p.pts = index as i64;
        p.dts = index as i64;
        p.flags = if output { 0 } else { sys::AV_PKT_FLAG_DISCARD as c_int };
        loop {
            // SAFETY: valid context and packet; the packet data is copied.
            let ret = unsafe { sys::avcodec_send_packet(self.ctx.as_mut_ptr(), self.packet.as_ptr()) };
            if ret == EAGAIN && self.receive()? {
                continue;
            }
            self.packet.data = ptr::null_mut();
            self.packet.size = 0;
            // A damaged packet: its frame is concealed in `wait`.
            if ret == INVALIDDATA {
                return Ok(());
            }
            check("avcodec_send_packet", ret)?;
            return Ok(());
        }
    }

    /// Moves one decoded frame into `outputs`; `false` if none is ready.
    fn receive(&mut self) -> Result<bool> {
        let mut frame = ff::Frame::new();
        // SAFETY: valid context and frame.
        let ret = unsafe { sys::avcodec_receive_frame(self.ctx.as_mut_ptr(), frame.as_mut_ptr()) };
        if ret == EAGAIN || ret == EOF {
            return Ok(false);
        }
        check("avcodec_receive_frame", ret)?;
        let pts = if frame.pts != ff::NOPTS { frame.pts } else { frame.best_effort_timestamp };
        if pts >= 0 {
            self.outputs.insert(pts as usize, frame);
        }
        Ok(true)
    }

    /// Returns frame `index` (submitted with `output`) once decoded, at
    /// `resolution` if the decoder can scale it.
    pub fn wait(&mut self, index: usize, resolution: Resolution) -> Result<Frame> {
        loop {
            if let Some(frame) = self.outputs.remove(&index) {
                // Outputs of earlier frames nobody will collect (e.g. after a seek).
                self.outputs.retain(|&i, _| i > index);
                return match self.nv12_from(frame, resolution) {
                    Ok(f) => {
                        self.last = f.0.new_ref();
                        Ok(f)
                    }
                    // The hardware rejects damaged frames outright (software
                    // decoding conceals the damage itself).
                    Err(e) => self.conceal(index, e),
                };
            }
            let received = match self.receive() {
                Ok(r) => r,
                Err(e) => return self.conceal(index, e),
            };
            if !received {
                let e = FfError::other("decode", format!("frame {index} could not be decoded")).into();
                return self.conceal(index, e);
            }
        }
    }

    /// Takes frame `index` (submitted with `output`) from the decoder and
    /// drops it without copying it out (the costly part of a hardware frame).
    pub fn skip(&mut self, index: usize) -> Result<()> {
        loop {
            if self.outputs.remove(&index).is_some() {
                self.outputs.retain(|&i, _| i > index);
                return Ok(());
            }
            if !self.receive()? {
                return Ok(());
            }
        }
    }

    /// Repeats the last good frame in place of frame `index`, or returns
    /// `error` if there's none (e.g. right after a seek).
    fn conceal(&mut self, index: usize, error: Error) -> Result<Frame> {
        let Some(last) = self.last.as_ref().and_then(ff::Frame::new_ref) else { return Err(error) };
        self.concealed += 1;
        if self.concealed == 1 || self.concealed.is_power_of_two() {
            eprintln!("damaged video: repeated the previous frame for frame {index} ({} so far): {error}", self.concealed);
        }
        Ok(Frame(last))
    }

    /// Completes all in-flight frames and discards their outputs.
    pub fn flush(&mut self) -> Result<()> {
        // SAFETY: valid context.
        unsafe { sys::avcodec_flush_buffers(self.ctx.as_mut_ptr()) };
        self.outputs.clear();
        // Don't repeat a frame from before a seek.
        self.last = None;
        Ok(())
    }

    /// An empty NV12 frame of `width × height` backed by the pool.
    fn nv12_frame(&mut self, width: usize, height: usize) -> Result<ff::Frame> {
        let stride = width.next_multiple_of(ROW_ALIGN);
        let size = stride * height + stride * height.div_ceil(2);
        if self.pool.as_ref().is_none_or(|p| p.size != size) {
            self.pool = Some(Pool::new(size));
        }
        let pool = self.pool.as_ref().unwrap();
        let mut f = ff::Frame::new();
        // SAFETY: the buffer holds both planes at `stride`; the frame owns
        // the buffer reference and frees it with itself.
        unsafe {
            let buf = sys::av_buffer_pool_get(pool.pool.as_ptr());
            if buf.is_null() {
                return Err(FfError::other("av_buffer_pool_get", "out of memory").into());
            }
            f.buf[0] = buf;
            f.data[0] = (*buf).data;
            f.data[1] = (*buf).data.add(stride * height);
        }
        f.linesize[0] = stride as c_int;
        f.linesize[1] = stride as c_int;
        f.width = width as c_int;
        f.height = height as c_int;
        f.format = sys::AVPixelFormat::AV_PIX_FMT_NV12.0;
        Ok(f)
    }

    /// A decoded frame as NV12 in system memory, halved if asked and the
    /// sizes allow (multiples of 4).
    fn nv12_from(&mut self, src: ff::Frame, resolution: Resolution) -> Result<Frame> {
        use sys::AVPixelFormat as F;
        let bad = |what: &str| -> Error { FfError::other("decode", format!("the decoder produced an unusable frame ({what})")).into() };
        let (w, h) = match (usize::try_from(src.width), usize::try_from(src.height)) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => (w, h),
            _ => return Err(bad("size")),
        };
        let half = resolution == Resolution::Half && w.is_multiple_of(4) && h.is_multiple_of(4);
        let format = F(src.format);
        // Planes must exist and rows hold at least a row of pixels (FFmpeg
        // allows negative strides; we don't use frames laid out that way).
        let plane_ok = |i: usize, min_row: usize| !src.data[i].is_null() && usize::try_from(src.linesize[i]).is_ok_and(|l| l >= min_row);
        let cw = w.div_ceil(2);
        self.backend = if format == F::AV_PIX_FMT_VAAPI { Backend::Vaapi } else { Backend::Software };
        match format {
            F::AV_PIX_FMT_VAAPI => {
                if half {
                    match self.halved_on_gpu(&src).map(|halved| self.download(&halved)) {
                        Some(Ok(frame)) => {
                            self.note_scaling(Ok(()));
                            return Ok(frame);
                        }
                        Some(Err(e)) => self.note_scaling(Err(e)),
                        None => {}
                    }
                }
                self.download(&src)
            }
            F::AV_PIX_FMT_YUVJ420P | F::AV_PIX_FMT_YUV420P => {
                if !(plane_ok(0, w) && plane_ok(1, cw) && plane_ok(2, cw)) {
                    return Err(bad("planes"));
                }
                let mut dst = if half { self.nv12_frame(w / 2, h / 2)? } else { self.nv12_frame(w, h)? };
                planar_to_nv12(&src, &mut dst, half);
                Ok(Frame(dst))
            }
            F::AV_PIX_FMT_NV12 if plane_ok(0, w) && plane_ok(1, 2 * cw) => Ok(Frame(src)),
            F::AV_PIX_FMT_NV12 => Err(bad("planes")),
            _ => Err(FfError::other("decode", format!("unsupported pixel format {}", src.format)).into()),
        }
    }

    /// Copies the VAAPI surface `src` into an NV12 frame in system memory.
    fn download(&mut self, src: &ff::Frame) -> Result<Frame> {
        let mut dst = self.nv12_frame(src.width as usize, src.height as usize)?;
        if !download_mapped(src, &mut dst) {
            // SAFETY: valid frames; `dst` is allocated as NV12 of the same size.
            check("av_hwframe_transfer_data", unsafe { sys::av_hwframe_transfer_data(dst.as_mut_ptr(), src.as_ptr(), 0) })?;
        }
        Ok(Frame(dst))
    }

    /// `src` (a VAAPI surface) being halved by the GPU, or `None` if it can't
    /// be (the frame is then shown full size).
    fn halved_on_gpu(&mut self, src: &ff::Frame) -> Option<ff::Frame> {
        let size = (src.width, src.height);
        if matches!(&self.scaling, Scaling::Ready(s) if s.source != size) {
            self.scaling = Scaling::Untried;
        }
        if matches!(self.scaling, Scaling::Untried) {
            self.scaling = match ff::vaapi_device().map(|device| Scaler::halving(device, size)) {
                Some(Ok(scaler)) => Scaling::Ready(scaler),
                Some(Err(e)) => {
                    eprintln!("the GPU can't scale video, so the preview stays at full resolution: {e}");
                    Scaling::Unavailable
                }
                None => Scaling::Unavailable,
            };
        }
        let Scaling::Ready(scaler) = &self.scaling else { return None };
        scaler.scale(src).map_err(|e| self.note_scaling(Err(e))).ok()
    }

    /// Notes how halving a frame went. The GPU can fail a job now and then
    /// (busy with an export, say): that frame is then shown full size, and
    /// after several failures in a row the preview stays full size.
    fn note_scaling(&mut self, result: Result<()>) {
        let Scaling::Ready(scaler) = &mut self.scaling else { return };
        let Err(e) = result else {
            scaler.failures = 0;
            return;
        };
        scaler.failures += 1;
        if scaler.failures == 1 {
            eprintln!("halving a frame on the GPU failed, so it's shown at full resolution: {e}");
        }
        if scaler.failures == SCALING_ATTEMPTS {
            eprintln!("halving frames on the GPU keeps failing, so the preview stays at full resolution");
            self.scaling = Scaling::Unavailable;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{ops::Range, sync::Arc};

    use insv::Insv;

    use super::*;
    use crate::Player;

    fn sample() -> Option<Arc<Insv>> {
        Insv::open(concat!(env!("CARGO_MANIFEST_DIR"), "/../../sample.insv")).ok().map(Arc::new)
    }

    fn luma(frame: &Frame) -> Vec<u8> {
        let l = frame.lock();
        let p = &l.planes[0];
        (0..p.height).flat_map(|y| p.data[y * p.bytes_per_row..][..p.width].to_vec()).collect()
    }

    fn chroma(frame: &Frame) -> Vec<u8> {
        let l = frame.lock();
        let p = &l.planes[1];
        (0..p.height).flat_map(|y| p.data[y * p.bytes_per_row..][..2 * p.width].to_vec()).collect()
    }

    /// Hashes of a frame's luma and chroma: enough to compare frames without keeping them.
    fn fingerprint(frame: &Frame) -> (u64, u64) {
        use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
        let hasher = BuildHasherDefault::<DefaultHasher>::default();
        (hasher.hash_one(luma(frame)), hasher.hash_one(chroma(frame)))
    }

    fn decode(file: &Insv, lens: usize, hardware: bool, frames: Range<usize>) -> Vec<Frame> {
        decode_at(file, lens, hardware, frames, Resolution::Full)
    }

    fn decode_at(file: &Insv, lens: usize, hardware: bool, frames: Range<usize>, resolution: Resolution) -> Vec<Frame> {
        decode_where(file, lens, hardware, frames.end, |i| frames.contains(&i).then_some(resolution), |f| f)
    }

    /// Fingerprints of frames `frames` at full size.
    fn fingerprints(file: &Insv, lens: usize, hardware: bool, frames: Range<usize>) -> Vec<(u64, u64)> {
        decode_where(file, lens, hardware, frames.end, |i| frames.contains(&i).then_some(Resolution::Full), |f| fingerprint(&f))
    }

    /// Decodes frames `0..end`, outputting those `output` gives a resolution
    /// and handing them to `keep`.
    fn decode_where<T>(
        file: &Insv,
        lens: usize,
        hardware: bool,
        end: usize,
        output: impl Fn(usize) -> Option<Resolution>,
        keep: impl Fn(Frame) -> T,
    ) -> Vec<T> {
        let track = file.video_tracks().nth(lens).unwrap();
        let cfg = track.hevc.as_ref().unwrap();
        let find = |kind| cfg.parameter_sets.iter().find(|p| nal::hevc_type(p) == kind).unwrap();
        let hvcc = nal::hvcc(find(nal::HEVC_VPS), find(nal::HEVC_SPS), find(nal::HEVC_PPS)).unwrap();
        let mut d = Decoder::open(&hvcc, if hardware { ff::vaapi_device() } else { None }).unwrap();
        let bytes = file.bytes();
        let mut out = Vec::new();
        for (i, s) in track.samples[..end].iter().enumerate() {
            let output = output(i);
            d.submit(&bytes[s.offset as usize..][..s.size as usize], s.pts(), output.is_some(), i).unwrap();
            if let Some(resolution) = output {
                out.push(keep(d.wait(i, resolution).unwrap()));
            }
        }
        assert_eq!(d.backend(), if hardware { Backend::Vaapi } else { Backend::Software });
        out
    }

    /// `plane` of `frame` halved with a 2×2 box filter (`channels` interleaved samples per pixel).
    fn box_halved(frame: &Frame, plane: usize, channels: usize) -> Vec<u8> {
        let l = frame.lock();
        let p = &l.planes[plane];
        let row = |y: usize| &p.data[y * p.bytes_per_row..][..p.width * channels];
        let mut out = Vec::new();
        for y in 0..p.height / 2 {
            let (a, b) = (row(2 * y), row(2 * y + 1));
            for x in 0..p.width / 2 {
                for c in 0..channels {
                    let i = 2 * x * channels + c;
                    let sum = a[i] as u16 + a[i + channels] as u16 + b[i] as u16 + b[i + channels] as u16;
                    out.push(((sum + 2) >> 2) as u8);
                }
            }
        }
        out
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        let mse = a.iter().zip(b).map(|(&a, &b)| (a as f64 - b as f64).powi(2)).sum::<f64>() / a.len() as f64;
        10.0 * (255.0f64.powi(2) / mse.max(1e-9)).log10()
    }

    fn mean(v: &[u8]) -> f64 {
        v.iter().map(|&x| x as f64).sum::<f64>() / v.len() as f64
    }

    #[test]
    fn halved_frames_show_the_same_picture() {
        let Some(file) = sample() else { return };
        for hardware in [false, ff::vaapi_device().is_some()] {
            let (full, half) = (decode(&file, 0, hardware, 30..33), decode_at(&file, 0, hardware, 30..33, Resolution::Half));
            for (f, h) in full.iter().zip(&half) {
                let (w, height) = f.plane_size(0);
                assert_eq!(h.plane_size(0), (w / 2, height / 2));
                let (y, uv) = ((box_halved(f, 0, 1), luma(h)), (box_halved(f, 1, 2), chroma(h)));
                if hardware {
                    // The GPU's own, sharper filter (Intel's sits half a source pixel up
                    // and left: 35 dB from a 2×2 mean): the same picture, no shift in
                    // brightness or colour.
                    assert!(
                        psnr(&y.0, &y.1) > 30.0 && psnr(&uv.0, &uv.1) > 30.0,
                        "luma {:.1} dB, chroma {:.1} dB",
                        psnr(&y.0, &y.1),
                        psnr(&uv.0, &uv.1)
                    );
                    assert!((mean(&y.0) - mean(&y.1)).abs() < 0.5 && (mean(&uv.0) - mean(&uv.1)).abs() < 0.5);
                } else {
                    assert!(y.0 == y.1 && uv.0 == uv.1, "software halving is a 2×2 mean");
                }
            }
        }
    }

    #[test]
    fn planar_frames_convert_to_nv12_at_full_and_half_size() {
        let (w, h) = (8, 4);
        let mut src = ff::Frame::new();
        (src.width, src.height, src.format) = (w, h, sys::AVPixelFormat::AV_PIX_FMT_YUV420P.0);
        // SAFETY: allocates the planes for the frame's format and size.
        check("av_frame_get_buffer", unsafe { sys::av_frame_get_buffer(src.as_mut_ptr(), 0) }).unwrap();
        let value = |plane: usize, x: usize, y: usize| (plane * 100 + y * 10 + x) as u8;
        for plane in 0..3 {
            let (pw, ph) = if plane == 0 { (w as usize, h as usize) } else { (w as usize / 2, h as usize / 2) };
            for y in 0..ph {
                for x in 0..pw {
                    // SAFETY: within the allocated plane.
                    unsafe { *src.data[plane].add(y * src.linesize[plane] as usize + x) = value(plane, x, y) };
                }
            }
        }
        let nv12 = |half: bool| {
            let (dw, dh) = if half { (w / 2, h / 2) } else { (w, h) };
            let mut dst = ff::Frame::new();
            (dst.width, dst.height, dst.format) = (dw, dh, sys::AVPixelFormat::AV_PIX_FMT_NV12.0);
            // SAFETY: allocates the planes for the frame's format and size.
            check("av_frame_get_buffer", unsafe { sys::av_frame_get_buffer(dst.as_mut_ptr(), 0) }).unwrap();
            planar_to_nv12(&src, &mut dst, half);
            Frame(dst)
        };
        let full = nv12(false);
        assert_eq!(luma(&full), (0..4).flat_map(|y| (0..8).map(move |x| value(0, x, y))).collect::<Vec<_>>());
        assert_eq!(chroma(&full), (0..2).flat_map(|y| (0..4).flat_map(move |x| [value(1, x, y), value(2, x, y)])).collect::<Vec<_>>());
        // Each pixel of the half-size frame is the rounded mean of a 2×2 block.
        let half = nv12(true);
        assert_eq!(luma(&half), [6, 8, 10, 12, 26, 28, 30, 32]);
        assert_eq!(chroma(&half), [106, 206, 108, 208]);
    }

    #[test]
    fn hardware_matches_software_bit_for_bit() {
        let Some(file) = sample() else { return };
        if ff::vaapi_device().is_none() {
            eprintln!("no VAAPI device; skipping");
            return;
        }
        let (hw, sw) = (fingerprints(&file, 0, true, 0..12), fingerprints(&file, 0, false, 0..12));
        for (i, (h, s)) in hw.iter().zip(&sw).enumerate() {
            assert!(h == s, "frame {i} differs");
        }
        let y = luma(&decode(&file, 0, false, 0..1)[0]);
        assert!(y.iter().min() != y.iter().max(), "decoded a flat frame");
    }

    /// Decoding frames without outputting them (seeking, catching up) must
    /// leave the decoder exactly where outputting them would.
    #[test]
    fn decode_only_frames_keep_references_intact() {
        let Some(file) = sample() else { return };
        for hardware in [false, ff::vaapi_device().is_some()] {
            let target = 40;
            let all = fingerprints(&file, 0, hardware, 0..target + 1);
            let skipped = fingerprints(&file, 0, hardware, target..target + 1);
            assert!(all[target] == skipped[0], "frame {target} differs after decode-only frames (hardware: {hardware})");
        }
    }

    /// Playback that falls behind mixes output and decode-only frames.
    #[test]
    fn interleaved_decode_only_frames_keep_references_intact() {
        let Some(file) = sample() else { return };
        for hardware in [false, ff::vaapi_device().is_some()] {
            let all = fingerprints(&file, 0, hardware, 0..90);
            let some = decode_where(&file, 0, hardware, 90, |i| (i % 3 == 0).then_some(Resolution::Full), |f| fingerprint(&f));
            for (k, frame) in some.iter().enumerate() {
                assert!(*frame == all[3 * k], "frame {} differs (hardware: {hardware})", 3 * k);
            }
        }
    }

    /// A player whose consumer keeps skipping ahead (playback catching up)
    /// still delivers exactly the right frames.
    #[test]
    fn catching_up_delivers_correct_frames() {
        let Some(file) = sample() else { return };
        let reference = fingerprints(&file, 0, ff::vaapi_device().is_some(), 0..300);
        let player = Player::new(file.clone()).unwrap();
        let _ = player.next();
        player.set_playing(true);
        let mut checked = 0;
        loop {
            let Some(Ok(f)) = player.next() else { break };
            if f.index >= 290 {
                break;
            }
            assert!(fingerprint(&f.lenses[0]) == reference[f.index], "frame {} differs while catching up", f.index);
            checked += 1;
            player.skip_until(f.index + 7);
        }
        assert!(checked > 20, "only {checked} frames delivered");
    }

    #[test]
    fn seeking_matches_sequential_decoding() {
        let Some(file) = sample() else { return };
        let target = 75;
        let mut player = Player::new(file.clone()).unwrap();
        player.seek(target);
        let frame = player.next().unwrap().unwrap();
        assert_eq!(frame.index, target);
        for (lens, decoded) in frame.lenses.iter().enumerate() {
            let sequential = fingerprints(&file, lens, ff::vaapi_device().is_some(), target..target + 1);
            assert!(fingerprint(decoded) == sequential[0], "lens {lens} differs after seek");
        }
    }

    /// Stepping faster than frames arrive (an arrow key held down) seeks again
    /// to frames the decoder has just decoded or is decoding: each must show.
    #[test]
    fn seeking_again_to_a_decoded_frame_shows_it() {
        let Some(file) = sample() else { return };
        let reference = fingerprints(&file, 0, ff::vaapi_device().is_some(), 0..11);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut player = Player::new(file).unwrap();
            let mut shown = Vec::new();
            player.seek(5);
            shown.push(player.next().unwrap().unwrap());
            player.seek(5);
            shown.push(player.next().unwrap().unwrap());
            for target in 6..=10 {
                player.seek(target);
            }
            shown.push(player.next().unwrap().unwrap());
            let _ = tx.send(shown.iter().map(|f| (f.index, fingerprint(&f.lenses[0]))).collect::<Vec<_>>());
        });
        let shown = rx.recv_timeout(std::time::Duration::from_secs(30)).expect("a seek never delivered its frame");
        assert_eq!(shown.iter().map(|s| s.0).collect::<Vec<_>>(), [5, 5, 10]);
        for (index, print) in shown {
            assert!(print == reference[index], "frame {index} differs");
        }
    }

    /// Frames come out at the playback resolution while playing, and full
    /// size while paused.
    #[test]
    fn playback_resolution_applies_while_playing() {
        let Some(file) = sample() else { return };
        let full = file.video_tracks().next().unwrap().width as usize;
        let mut player = Player::new(file.clone()).unwrap();
        player.set_playback_resolution(Resolution::Half);
        let paused = player.next().unwrap().unwrap();
        assert_eq!((paused.resolution, paused.lenses[0].plane_size(0).0), (Resolution::Full, full));
        player.set_playing(true);
        let playing: Vec<_> = (0..20).map(|_| player.next().unwrap().unwrap()).collect();
        let last = playing.last().unwrap();
        assert_eq!((last.resolution, last.lenses[1].plane_size(0).0), (Resolution::Half, full / 2));
        player.set_playing(false);
        player.seek(last.index);
        let sharp = player.next().unwrap().unwrap();
        assert_eq!((sharp.index, sharp.resolution, sharp.lenses[0].plane_size(0).0), (last.index, Resolution::Full, full));
    }
}
