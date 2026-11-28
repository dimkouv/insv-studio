//! H.264 / HEVC encoding through FFmpeg, from NV12 frames (BT.709 limited
//! range) to length-prefixed samples ready for MP4.
//!
//! Prefers the VAAPI hardware encoders (as fast as the GPU readback and, at
//! these bitrates, as good as x264), then libx264 / libx265. No B-frames, so
//! samples come out in input order. `INSV_ENCODER` forces one: `vaapi`,
//! `software`, or an FFmpeg encoder name.
//!
//! Encoding runs on its own thread (as VideoToolbox's does), so it overlaps
//! rendering the next frame.

use std::{
    ffi::c_int,
    ptr,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    thread::JoinHandle,
};

use insv_ffmpeg::{self as ff, BufferRef, CodecContext, EAGAIN, EOF, Error as FfError, Packet, check, nal, sys};

use crate::Result;
pub use crate::codec::{Codec, EncodedSample, EncoderConfig};

/// One FFmpeg encoder; driven from the worker thread.
struct Session {
    ctx: CodecContext,
    codec: Codec,
    name: &'static str,
    /// VAAPI surface pool frames are uploaded into (hardware encoders only).
    hw_frames: Option<BufferRef>,
    /// Software encoders that want planar 4:2:0 instead of NV12.
    planar: bool,
    packet: Packet,
    frame_index: i64,
    samples: Vec<EncodedSample>,
    /// Latest parameter sets: VPS (HEVC only), SPS, PPS.
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    width: usize,
    height: usize,
    flushed: bool,
}

/// Candidate encoders in order of preference.
fn candidates(codec: Codec, hardware: bool) -> Vec<String> {
    let (hw, sw) = match codec {
        Codec::H264 => ("h264_vaapi", "libx264"),
        Codec::Hevc => ("hevc_vaapi", "libx265"),
    };
    let list: &[&str] = match std::env::var("INSV_ENCODER").ok().as_deref() {
        Some("vaapi") => &[hw],
        Some("software") => &[sw, ""],
        Some(name) if !name.is_empty() => return vec![name.to_string()],
        _ if hardware && ff::vaapi_device().is_some() => &[hw, sw, ""],
        _ => &[sw, ""],
    };
    list.iter().map(|s| s.to_string()).collect()
}

impl Session {
    /// The best available encoder (`hardware`: VAAPI allowed).
    fn new(cfg: EncoderConfig, hardware: bool) -> Result<Self> {
        ff::init();
        if cfg.width < 2 || cfg.height < 2 || !cfg.width.is_multiple_of(2) || !cfg.height.is_multiple_of(2) || cfg.width > 16384 || cfg.height > 16384
        {
            return Err(
                FfError::other("encoder", format!("unsupported video size {}×{} (needs even sizes from 2 to 16384)", cfg.width, cfg.height)).into()
            );
        }
        if !(cfg.fps.is_finite() && cfg.fps > 0.0) {
            return Err(FfError::other("encoder", format!("unsupported frame rate {}", cfg.fps)).into());
        }
        let mut last = None;
        for name in candidates(cfg.codec, hardware) {
            // Some Intel drivers only offer the low-power VAAPI encoder.
            let modes: &[bool] = if name.ends_with("_vaapi") { &[false, true] } else { &[false] };
            for &low_power in modes {
                match Self::open(cfg, &name, low_power) {
                    Ok(e) => return Ok(e),
                    Err(e) => last = Some(e),
                }
            }
        }
        Err(last.unwrap_or_else(|| FfError::other("encoder", "no encoder available").into()))
    }

    fn open(cfg: EncoderConfig, name: &str, low_power: bool) -> Result<Self> {
        let codec = if name.is_empty() {
            ff::Codec::encoder(match cfg.codec {
                Codec::H264 => sys::AVCodecID::AV_CODEC_ID_H264,
                Codec::Hevc => sys::AVCodecID::AV_CODEC_ID_HEVC,
            })
        } else {
            ff::Codec::encoder_by_name(name)
        };
        let codec = codec.ok_or_else(|| FfError::other("avcodec_find_encoder", format!("encoder {name:?} not available")))?;
        let name = codec.name();
        let vaapi = name.ends_with("_vaapi");
        let planar = !vaapi && name != "libx264" && name != "h264";
        let mut ctx = CodecContext::new(codec)?;
        // SAFETY: plain conversion.
        let rate = unsafe { sys::av_d2q(cfg.fps, 120_000) };
        ctx.width = cfg.width as c_int;
        ctx.height = cfg.height as c_int;
        ctx.framerate = rate;
        ctx.time_base = sys::AVRational { num: rate.den, den: rate.num };
        ctx.gop_size = cfg.keyframe_interval.max(1) as c_int;
        ctx.max_b_frames = 0;
        ctx.bit_rate = cfg.bitrate as i64;
        // Variable bitrate with headroom for busy scenes, ~2 s of buffer.
        ctx.rc_max_rate = cfg.bitrate as i64 * 3 / 2;
        ctx.rc_buffer_size = (cfg.bitrate as i64 * 2).min(i32::MAX as i64) as c_int;
        ctx.flags |= sys::AV_CODEC_FLAG_GLOBAL_HEADER as c_int;
        ctx.color_range = sys::AVColorRange::AVCOL_RANGE_MPEG;
        ctx.color_primaries = sys::AVColorPrimaries::AVCOL_PRI_BT709;
        ctx.color_trc = sys::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        ctx.colorspace = sys::AVColorSpace::AVCOL_SPC_BT709;
        ctx.pix_fmt = if vaapi {
            sys::AVPixelFormat::AV_PIX_FMT_VAAPI
        } else if planar {
            sys::AVPixelFormat::AV_PIX_FMT_YUV420P
        } else {
            sys::AVPixelFormat::AV_PIX_FMT_NV12
        };

        let mut hw_frames = None;
        if vaapi {
            let device = ff::vaapi_device().ok_or_else(|| FfError::other("vaapi", "no VAAPI device"))?;
            hw_frames = Some(Self::surfaces(device, cfg.width, cfg.height)?);
            ctx.hw_frames_ctx = hw_frames.as_ref().unwrap().new_ref();
            ctx.set_option("rc_mode", "VBR")?;
            if low_power {
                ctx.set_option("low_power", "1")?;
            }
            ctx.profile = match cfg.codec {
                Codec::H264 => sys::AV_PROFILE_H264_HIGH as c_int,
                Codec::Hevc => sys::AV_PROFILE_HEVC_MAIN as c_int,
            };
        } else {
            ctx.thread_count = 0;
            match name {
                "libx264" => {
                    ctx.set_option("preset", "medium")?;
                    ctx.set_option("profile", "high")?;
                }
                "libx265" => {
                    ctx.set_option("preset", "fast")?;
                    ctx.set_option("x265-params", "bframes=0:log-level=error")?;
                }
                _ => {}
            }
        }
        ctx.open(codec)?;

        let mut encoder = Self {
            ctx,
            codec: cfg.codec,
            name,
            hw_frames,
            planar,
            packet: Packet::new(),
            frame_index: 0,
            samples: Vec::new(),
            vps: None,
            sps: None,
            pps: None,
            width: cfg.width as usize,
            height: cfg.height as usize,
            flushed: false,
        };
        let extradata = encoder.ctx.extradata().to_vec();
        encoder.note_parameter_sets(&nal::annexb(&extradata));
        Ok(encoder)
    }

    /// A pool of VAAPI NV12 surfaces for the encoder's input.
    fn surfaces(device: &BufferRef, width: u32, height: u32) -> Result<BufferRef> {
        // SAFETY: allocates and initialises a frames context on the device;
        // the reference is owned by the returned BufferRef.
        unsafe {
            let frames = sys::av_hwframe_ctx_alloc(device.as_ptr());
            let frames = BufferRef::from_raw(frames).ok_or_else(|| FfError::other("av_hwframe_ctx_alloc", "out of memory"))?;
            let fc = &mut *((*frames.as_ptr()).data as *mut sys::AVHWFramesContext);
            fc.format = sys::AVPixelFormat::AV_PIX_FMT_VAAPI;
            fc.sw_format = sys::AVPixelFormat::AV_PIX_FMT_NV12;
            fc.width = width as c_int;
            fc.height = height as c_int;
            fc.initial_pool_size = 16;
            check("av_hwframe_ctx_init", sys::av_hwframe_ctx_init(frames.as_ptr()))?;
            Ok(frames)
        }
    }

    /// Queues one NV12 frame for encoding: a luma plane and an interleaved
    /// CbCr plane at half resolution, rows `y_row` / `uv_row` bytes apart.
    fn encode_nv12(&mut self, y: &[u8], y_row: usize, uv: &[u8], uv_row: usize) -> Result<()> {
        let (w, h) = (self.width, self.height);
        if y.len() < y_row * (h - 1) + w || uv.len() < uv_row * (h / 2 - 1) + w {
            return Err(FfError::other("encode", "frame planes are smaller than the encoder's size").into());
        }
        let mut frame = ff::Frame::new();
        frame.width = w as c_int;
        frame.height = h as c_int;
        if self.planar {
            frame.format = sys::AVPixelFormat::AV_PIX_FMT_YUV420P.0;
            // SAFETY: allocates planes for `frame`'s format and size.
            check("av_frame_get_buffer", unsafe { sys::av_frame_get_buffer(frame.as_mut_ptr(), 0) })?;
            // SAFETY: every row written lies within the allocated planes.
            unsafe {
                for r in 0..h {
                    ptr::copy_nonoverlapping(y.as_ptr().add(r * y_row), frame.data[0].add(r * frame.linesize[0] as usize), w);
                }
                for r in 0..h / 2 {
                    let src = &uv[r * uv_row..][..w];
                    let u = std::slice::from_raw_parts_mut(frame.data[1].add(r * frame.linesize[1] as usize), w / 2);
                    let v = std::slice::from_raw_parts_mut(frame.data[2].add(r * frame.linesize[2] as usize), w / 2);
                    for ((pair, u), v) in src.as_chunks::<2>().0.iter().zip(u).zip(v) {
                        *u = pair[0];
                        *v = pair[1];
                    }
                }
            }
        } else {
            // Borrow the caller's planes; FFmpeg copies (or uploads) them before returning.
            frame.format = sys::AVPixelFormat::AV_PIX_FMT_NV12.0;
            frame.data[0] = y.as_ptr().cast_mut();
            frame.data[1] = uv.as_ptr().cast_mut();
            frame.linesize[0] = y_row as c_int;
            frame.linesize[1] = uv_row as c_int;
        }

        let mut input = match &self.hw_frames {
            Some(frames) => {
                let mut surface = ff::Frame::new();
                // SAFETY: a surface from our pool, then an upload of `frame` into it.
                unsafe {
                    check("av_hwframe_get_buffer", sys::av_hwframe_get_buffer(frames.as_ptr(), surface.as_mut_ptr(), 0))?;
                    check("av_hwframe_transfer_data", sys::av_hwframe_transfer_data(surface.as_mut_ptr(), frame.as_ptr(), 0))?;
                }
                drop(frame);
                surface
            }
            None => frame,
        };
        input.pts = self.frame_index;
        input.color_range = sys::AVColorRange::AVCOL_RANGE_MPEG;
        self.frame_index += 1;
        // SAFETY: valid context and frame. A frame borrowing the caller's
        // planes has no buffer references: FFmpeg copies it before returning,
        // and dropping it frees nothing of the caller's.
        check("avcodec_send_frame", unsafe { sys::avcodec_send_frame(self.ctx.as_mut_ptr(), input.as_ptr()) })?;
        self.drain()
    }

    /// Collects finished packets.
    fn drain(&mut self) -> Result<()> {
        loop {
            // SAFETY: valid context and packet.
            let ret = unsafe { sys::avcodec_receive_packet(self.ctx.as_mut_ptr(), self.packet.as_mut_ptr()) };
            if ret == EAGAIN || ret == EOF {
                return Ok(());
            }
            check("avcodec_receive_packet", ret)?;
            let keyframe = self.packet.flags & sys::AV_PKT_FLAG_KEY as c_int != 0;
            let data = self.packet.data().to_vec();
            self.packet.unref();
            let nals = nal::annexb(&data);
            self.note_parameter_sets(&nals);
            let hevc = self.codec == Codec::Hevc;
            // Parameter sets live in the sample entry; access unit delimiters aren't needed.
            let keep = nals.into_iter().filter(|n| {
                if hevc {
                    !matches!(nal::hevc_type(n), nal::HEVC_VPS | nal::HEVC_SPS | nal::HEVC_PPS | nal::HEVC_AUD)
                } else {
                    !matches!(nal::h264_type(n), nal::H264_SPS | nal::H264_PPS | nal::H264_AUD)
                }
            });
            self.samples.push(EncodedSample { data: nal::length_prefixed(keep), keyframe });
        }
    }

    fn note_parameter_sets(&mut self, nals: &[&[u8]]) {
        for n in nals {
            let slot = if self.codec == Codec::Hevc {
                match nal::hevc_type(n) {
                    nal::HEVC_VPS => &mut self.vps,
                    nal::HEVC_SPS => &mut self.sps,
                    nal::HEVC_PPS => &mut self.pps,
                    _ => continue,
                }
            } else {
                match nal::h264_type(n) {
                    nal::H264_SPS => &mut self.sps,
                    nal::H264_PPS => &mut self.pps,
                    _ => continue,
                }
            };
            if slot.is_none() {
                *slot = Some(n.to_vec());
            }
        }
    }

    /// Encoded samples produced so far, in presentation (= input) order.
    fn take_samples(&mut self) -> Vec<EncodedSample> {
        std::mem::take(&mut self.samples)
    }

    /// Flushes the encoder; returns the remaining samples.
    fn finish(&mut self) -> Result<Vec<EncodedSample>> {
        if !self.flushed {
            self.flushed = true;
            // SAFETY: a null frame starts draining.
            check("avcodec_send_frame", unsafe { sys::avcodec_send_frame(self.ctx.as_mut_ptr(), ptr::null()) })?;
            self.drain()?;
        }
        Ok(self.take_samples())
    }

    /// Payload of the avcC / hvcC box, available after the first frame is encoded.
    fn config(&self) -> Option<Vec<u8>> {
        let (sps, pps) = (self.sps.as_ref()?, self.pps.as_ref()?);
        match self.codec {
            Codec::H264 => nal::avcc(sps, pps),
            Codec::Hevc => nal::hvcc(self.vps.as_ref()?, sps, pps),
        }
    }
}

/// Frames queued for the encoder thread before `encode_nv12` waits.
const QUEUE: usize = 2;

enum Job {
    /// Tightly packed planes.
    Frame {
        y: Vec<u8>,
        uv: Vec<u8>,
    },
    Finish,
}

#[derive(Default)]
struct Shared {
    error: Option<String>,
    config: Option<Vec<u8>>,
    /// The encoder in use after a fallback.
    name: Option<&'static str>,
}

pub struct Encoder {
    codec: Codec,
    name: &'static str,
    width: usize,
    height: usize,
    jobs: Option<SyncSender<Job>>,
    samples: Receiver<Vec<EncodedSample>>,
    /// Plane buffers coming back from the worker for reuse.
    spare: Receiver<(Vec<u8>, Vec<u8>)>,
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
}

impl Encoder {
    pub fn new(cfg: EncoderConfig) -> Result<Self> {
        // Open on the caller's thread so configuration errors surface here.
        let session = Session::new(cfg, true)?;
        let (codec, name) = (session.codec, session.name);
        let (jobs, job_rx) = mpsc::sync_channel::<Job>(QUEUE);
        let (sample_tx, samples) = mpsc::channel();
        let (spare_tx, spare) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let worker_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("insv-encode".into())
            .spawn(move || {
                let mut session = session;
                let fail = |e: crate::Error| worker_shared.lock().unwrap().error.get_or_insert(e.to_string()).clone();
                for job in job_rx {
                    let result = match job {
                        Job::Frame { y, uv } => {
                            let w = session.width;
                            let mut r = session.encode_nv12(&y, w, &uv, w).map(|_| session.take_samples());
                            // A hardware encoder that rejects the stream outright (limits
                            // of the driver or chip): start over in software.
                            if let Err(e) = &r
                                && session.frame_index <= 1
                                && session.hw_frames.is_some()
                                && let Ok(software) = Session::new(cfg, false)
                            {
                                eprintln!("{} failed ({e}); encoding with {} instead", session.name, software.name);
                                session = software;
                                worker_shared.lock().unwrap().name = Some(session.name);
                                r = session.encode_nv12(&y, w, &uv, w).map(|_| session.take_samples());
                            }
                            let _ = spare_tx.send((y, uv));
                            r
                        }
                        Job::Finish => session.finish(),
                    };
                    match result {
                        Ok(s) => {
                            if session.sps.is_some() {
                                let config = session.config();
                                worker_shared.lock().unwrap().config = config;
                            }
                            if !s.is_empty() && sample_tx.send(s).is_err() {
                                return;
                            }
                        }
                        Err(e) => {
                            fail(e);
                            return;
                        }
                    }
                }
            })
            .map_err(|e| FfError::other("spawning encoder thread", e.to_string()))?;
        Ok(Self {
            codec,
            name,
            width: cfg.width as usize,
            height: cfg.height as usize,
            jobs: Some(jobs),
            samples,
            spare,
            shared,
            thread: Some(thread),
        })
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// The FFmpeg encoder in use (e.g. `h264_vaapi`, `libx264`).
    pub fn name(&self) -> &'static str {
        self.shared.lock().unwrap().name.unwrap_or(self.name)
    }

    fn check_error(&self) -> Result<()> {
        match &self.shared.lock().unwrap().error {
            Some(e) => Err(FfError::other("encode", e.clone()).into()),
            None => Ok(()),
        }
    }

    /// Queues one NV12 frame for encoding: a luma plane and an interleaved
    /// CbCr plane at half resolution, rows `y_row` / `uv_row` bytes apart.
    pub fn encode_nv12(&mut self, y: &[u8], y_row: usize, uv: &[u8], uv_row: usize, _pts: i64, _timescale: i32) -> Result<()> {
        self.check_error()?;
        let (w, h) = (self.width, self.height);
        if y.len() < y_row * (h - 1) + w || uv.len() < uv_row * (h / 2 - 1) + w {
            return Err(FfError::other("encode", "frame planes are smaller than the encoder's size").into());
        }
        let (mut ty, mut tuv) = self.spare.try_recv().unwrap_or_default();
        ty.clear();
        tuv.clear();
        for r in 0..h {
            ty.extend_from_slice(&y[r * y_row..][..w]);
        }
        for r in 0..h / 2 {
            tuv.extend_from_slice(&uv[r * uv_row..][..w]);
        }
        let sent = self.jobs.as_ref().is_some_and(|j| j.send(Job::Frame { y: ty, uv: tuv }).is_ok());
        if !sent {
            self.check_error()?;
            return Err(FfError::other("encode", "encoder thread stopped").into());
        }
        Ok(())
    }

    /// Encoded samples produced so far, in presentation (= input) order.
    pub fn take_samples(&mut self) -> Vec<EncodedSample> {
        self.samples.try_iter().flatten().collect()
    }

    /// Flushes the encoder; returns the remaining samples.
    pub fn finish(&mut self) -> Result<Vec<EncodedSample>> {
        if let Some(jobs) = self.jobs.take() {
            let _ = jobs.send(Job::Finish);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.check_error()?;
        Ok(self.take_samples())
    }

    /// Payload of the avcC / hvcC box, available after the first frame is encoded.
    pub fn config(&self) -> Option<Vec<u8>> {
        self.shared.lock().unwrap().config.clone()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
