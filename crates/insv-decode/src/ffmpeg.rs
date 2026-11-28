//! HEVC decoding through FFmpeg: VAAPI hardware decoding when a driver is
//! available (surfaces downloaded to NV12 in system memory), otherwise
//! software decoding with slice/WPP threading. Both keep zero output
//! latency for the camera's B-frame-less streams, so a submitted frame can
//! be collected right away, as with VideoToolbox.

use std::{
    collections::BTreeMap,
    ffi::c_int,
    marker::PhantomData,
    ptr::{self, NonNull},
};

use insv::mp4::HevcConfig;
use insv_ffmpeg::{self as ff, CodecContext, EAGAIN, EOF, Error as FfError, INVALIDDATA, Packet, check, nal, sys};

use crate::{Error, Plane, Result};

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

/// One FFmpeg HEVC decoder for one track.
pub struct Decoder {
    ctx: CodecContext,
    packet: Packet,
    /// Decoded frames not yet collected, by index (hardware surfaces or software frames).
    outputs: BTreeMap<usize, ff::Frame>,
    pool: Option<Pool>,
    backend: Backend,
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

    /// Returns frame `index` (submitted with `output`) once decoded.
    pub fn wait(&mut self, index: usize) -> Result<Frame> {
        loop {
            if let Some(frame) = self.outputs.remove(&index) {
                // Outputs of earlier frames nobody will collect (e.g. after a seek).
                self.outputs.retain(|&i, _| i > index);
                return match self.nv12_from(frame) {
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

    fn nv12_from(&mut self, src: ff::Frame) -> Result<Frame> {
        let bad = |what: &str| -> Error { FfError::other("decode", format!("the decoder produced an unusable frame ({what})")).into() };
        let (w, h) = match (usize::try_from(src.width), usize::try_from(src.height)) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => (w, h),
            _ => return Err(bad("size")),
        };
        let format = sys::AVPixelFormat(src.format);
        // Planes must exist and rows hold at least a row of pixels (FFmpeg
        // allows negative strides; we don't use frames laid out that way).
        let plane_ok = |i: usize, min_row: usize| !src.data[i].is_null() && usize::try_from(src.linesize[i]).is_ok_and(|l| l >= min_row);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let _ = ch;
        match format {
            f if f == sys::AVPixelFormat::AV_PIX_FMT_NV12 && !(plane_ok(0, w) && plane_ok(1, 2 * cw)) => return Err(bad("planes")),
            f if (f == sys::AVPixelFormat::AV_PIX_FMT_YUVJ420P || f == sys::AVPixelFormat::AV_PIX_FMT_YUV420P)
                && !(plane_ok(0, w) && plane_ok(1, cw) && plane_ok(2, cw)) =>
            {
                return Err(bad("planes"));
            }
            _ => {}
        }
        self.backend = if format == sys::AVPixelFormat::AV_PIX_FMT_VAAPI { Backend::Vaapi } else { Backend::Software };
        if format == sys::AVPixelFormat::AV_PIX_FMT_NV12 {
            return Ok(Frame(src));
        }
        let mut dst = self.nv12_frame(w, h)?;
        if format == sys::AVPixelFormat::AV_PIX_FMT_VAAPI {
            if !download_mapped(&src, &mut dst) {
                // SAFETY: valid frames; `dst` is allocated as NV12 of the same size.
                check("av_hwframe_transfer_data", unsafe { sys::av_hwframe_transfer_data(dst.as_mut_ptr(), src.as_ptr(), 0) })?;
            }
            return Ok(Frame(dst));
        }
        if format != sys::AVPixelFormat::AV_PIX_FMT_YUVJ420P && format != sys::AVPixelFormat::AV_PIX_FMT_YUV420P {
            return Err(FfError::other("decode", format!("unsupported pixel format {}", src.format)).into());
        }
        // Planar 4:2:0 → NV12.
        let ch = h.div_ceil(2);
        // SAFETY: plane pointers/strides describe the decoded frame and the
        // pooled NV12 buffer; rows are read/written within their widths.
        unsafe {
            for y in 0..h {
                ptr::copy_nonoverlapping(src.data[0].add(y * src.linesize[0] as usize), dst.data[0].add(y * dst.linesize[0] as usize), w);
            }
            for y in 0..ch {
                let u = std::slice::from_raw_parts(src.data[1].add(y * src.linesize[1] as usize), cw);
                let v = std::slice::from_raw_parts(src.data[2].add(y * src.linesize[2] as usize), cw);
                let uv = std::slice::from_raw_parts_mut(dst.data[1].add(y * dst.linesize[1] as usize), 2 * cw);
                for ((o, &u), &v) in uv.as_chunks_mut::<2>().0.iter_mut().zip(u).zip(v) {
                    o[0] = u;
                    o[1] = v;
                }
            }
        }
        Ok(Frame(dst))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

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

    fn decode(file: &Insv, lens: usize, hardware: bool, frames: std::ops::Range<usize>) -> Vec<Frame> {
        decode_where(file, lens, hardware, frames.end, |i| frames.contains(&i))
    }

    /// Decodes frames `0..end`, outputting those `output` selects.
    fn decode_where(file: &Insv, lens: usize, hardware: bool, end: usize, output: impl Fn(usize) -> bool) -> Vec<Frame> {
        let track = file.video_tracks().nth(lens).unwrap();
        let cfg = track.hevc.as_ref().unwrap();
        let find = |kind| cfg.parameter_sets.iter().find(|p| nal::hevc_type(p) == kind).unwrap();
        let hvcc = nal::hvcc(find(nal::HEVC_VPS), find(nal::HEVC_SPS), find(nal::HEVC_PPS)).unwrap();
        let mut d = Decoder::open(&hvcc, if hardware { ff::vaapi_device() } else { None }).unwrap();
        let bytes = file.bytes();
        let mut out = Vec::new();
        for (i, s) in track.samples[..end].iter().enumerate() {
            let output = output(i);
            d.submit(&bytes[s.offset as usize..][..s.size as usize], s.pts(), output, i).unwrap();
            if output {
                out.push(d.wait(i).unwrap());
            }
        }
        assert_eq!(d.backend(), if hardware { Backend::Vaapi } else { Backend::Software });
        out
    }

    #[test]
    fn hardware_matches_software_bit_for_bit() {
        let Some(file) = sample() else { return };
        if ff::vaapi_device().is_none() {
            eprintln!("no VAAPI device; skipping");
            return;
        }
        let (hw, sw) = (decode(&file, 0, true, 0..12), decode(&file, 0, false, 0..12));
        for (i, (h, s)) in hw.iter().zip(&sw).enumerate() {
            assert_eq!(h.plane_size(0), s.plane_size(0));
            assert!(luma(h) == luma(s), "luma of frame {i} differs");
            assert!(chroma(h) == chroma(s), "chroma of frame {i} differs");
        }
        let y = luma(&sw[0]);
        assert!(y.iter().min() != y.iter().max(), "decoded a flat frame");
    }

    /// Decoding frames without outputting them (seeking, catching up) must
    /// leave the decoder exactly where outputting them would.
    #[test]
    fn decode_only_frames_keep_references_intact() {
        let Some(file) = sample() else { return };
        for hardware in [false, ff::vaapi_device().is_some()] {
            let target = 40;
            let all = decode(&file, 0, hardware, 0..target + 1);
            let skipped = decode(&file, 0, hardware, target..target + 1);
            assert!(luma(&all[target]) == luma(&skipped[0]), "frame {target} differs after decode-only frames (hardware: {hardware})");
            assert!(chroma(&all[target]) == chroma(&skipped[0]), "chroma of frame {target} differs (hardware: {hardware})");
        }
    }

    /// Playback that falls behind mixes output and decode-only frames.
    #[test]
    fn interleaved_decode_only_frames_keep_references_intact() {
        let Some(file) = sample() else { return };
        for hardware in [false, ff::vaapi_device().is_some()] {
            let all = decode(&file, 0, hardware, 0..90);
            let some = decode_where(&file, 0, hardware, 90, |i| i % 3 == 0);
            for (k, frame) in some.iter().enumerate() {
                assert!(luma(frame) == luma(&all[3 * k]), "frame {} differs (hardware: {hardware})", 3 * k);
            }
        }
    }

    /// A player whose consumer keeps skipping ahead (playback catching up)
    /// still delivers exactly the right frames.
    #[test]
    fn catching_up_delivers_correct_frames() {
        let Some(file) = sample() else { return };
        let reference = decode(&file, 0, ff::vaapi_device().is_some(), 0..300);
        let player = Player::new(file.clone()).unwrap();
        let _ = player.next();
        player.set_playing(true);
        let mut checked = 0;
        loop {
            let Some(Ok(f)) = player.next() else { break };
            if f.index >= 290 {
                break;
            }
            assert!(luma(&f.lenses[0]) == luma(&reference[f.index]), "frame {} differs while catching up", f.index);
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
            let sequential = decode(&file, lens, ff::vaapi_device().is_some(), target..target + 1);
            assert!(luma(decoded) == luma(&sequential[0]), "lens {lens} differs after seek");
            assert!(chroma(decoded) == chroma(&sequential[0]), "lens {lens} chroma differs after seek");
        }
    }
}
