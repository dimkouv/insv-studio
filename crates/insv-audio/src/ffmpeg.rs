//! FFmpeg / cpal backend (Linux and other non-Apple platforms): decoding
//! audio files with libavformat + libswresample, AAC-LC decoding/encoding
//! with libavcodec, and the output device through cpal.

use std::{
    ffi::{CString, c_int},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use insv_ffmpeg::{self as ff, CodecContext, EAGAIN, EOF, Input, Packet, Resampler, check, sys};

use crate::{CHANNELS, RATE, aac::AacConfig, output::Shared};

fn stereo_layout() -> sys::AVChannelLayout {
    let mut layout = sys::AVChannelLayout::default();
    // SAFETY: fills a plain struct for a native 2-channel layout.
    unsafe { sys::av_channel_layout_default(&mut layout, CHANNELS as c_int) };
    layout
}

/// A resampler from `frame`'s format to interleaved stereo f32 at [`RATE`]
/// (SoX's high-quality resampler when FFmpeg has it).
fn resampler(layout: &sys::AVChannelLayout, format: c_int, rate: c_int) -> Result<Resampler> {
    let out = stereo_layout();
    let mut input = *layout;
    if input.order == sys::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC {
        // SAFETY: plain struct fill.
        unsafe { sys::av_channel_layout_default(&mut input, layout.nb_channels.max(1)) };
    }
    for soxr in [true, false] {
        let mut swr = ptr::null_mut();
        // SAFETY: allocates a context for the given layouts/formats.
        check("swr_alloc_set_opts2", unsafe {
            sys::swr_alloc_set_opts2(
                &mut swr,
                &out,
                sys::AVSampleFormat::AV_SAMPLE_FMT_FLT,
                RATE as c_int,
                &input,
                sys::AVSampleFormat(format),
                rate,
                0,
                ptr::null_mut(),
            )
        })?;
        // SAFETY: `swr` is a new, owned context.
        let mut swr = unsafe { Resampler::from_raw(swr) }.context("swr_alloc_set_opts2")?;
        if soxr && rate != RATE as c_int && swr.set_option("resampler", "soxr").is_err() {
            continue;
        }
        // SAFETY: configured context.
        if unsafe { sys::swr_init(swr.as_mut_ptr()) } >= 0 {
            return Ok(swr);
        }
    }
    bail!("can't convert {} Hz audio to {RATE} Hz stereo", rate)
}

/// Runs `frame` (or a flush, with `None`) through `swr` and appends the output to `pcm`.
fn convert(swr: &mut Resampler, frame: Option<&ff::Frame>, pcm: &mut Vec<f32>) -> Result<()> {
    // SAFETY: the output buffer has room for `room` frames; input pointers
    // come from a decoded frame.
    unsafe {
        let (data, samples) = match frame {
            Some(f) => (f.extended_data as *const *const u8, f.nb_samples),
            None => (ptr::null(), 0),
        };
        let room = sys::swr_get_out_samples(swr.as_mut_ptr(), samples).max(0) as usize + 32;
        let start = pcm.len();
        pcm.resize(start + room * CHANNELS as usize, 0.0);
        let mut out = pcm[start..].as_mut_ptr() as *mut u8;
        // `as _`: the pointer parameters' constness differs between FFmpeg
        // versions (`uint8_t **` before 7.0, `uint8_t * const *` since).
        let n = check("swr_convert", sys::swr_convert(swr.as_mut_ptr(), &raw mut out as _, room as c_int, data as _, samples))?;
        pcm.truncate(start + n as usize * CHANNELS as usize);
    }
    Ok(())
}

/// Decodes any file FFmpeg can read (mp3, m4a/aac, wav, aiff, flac, ogg,
/// opus, ...) to interleaved stereo f32 at [`RATE`].
pub fn decode_file(path: &Path) -> Result<Vec<f32>> {
    ff::init();
    // Only local files: the path can come from a project file someone else
    // made, and FFmpeg would otherwise also accept URLs and pseudo-protocols
    // (http:, concat:, subfile:, …), for this file and anything it refers to.
    let meta = std::fs::metadata(path).with_context(|| format!("can't open {}", path.display()))?;
    if !meta.is_file() {
        bail!("{} is not a file", path.display());
    }
    let absolute = std::fs::canonicalize(path).with_context(|| format!("can't open {}", path.display()))?;
    let mut url = b"file:".to_vec();
    url.extend_from_slice(absolute.as_os_str().as_bytes());
    let c_url = CString::new(url).with_context(|| format!("invalid path {}", path.display()))?;
    let mut fmt = ptr::null_mut();
    let mut options = ptr::null_mut();
    // SAFETY: builds an options dictionary, opens the file into a new
    // context with it, then frees what FFmpeg didn't consume.
    let opened = unsafe {
        sys::av_dict_set(&mut options, c"protocol_whitelist".as_ptr(), c"file".as_ptr(), 0);
        let ret = sys::avformat_open_input(&mut fmt, c_url.as_ptr(), ptr::null(), &mut options);
        sys::av_dict_free(&mut options);
        ret
    };
    check("avformat_open_input", opened).with_context(|| format!("can't open {} as audio", path.display()))?;
    // SAFETY: owned on success.
    let mut input = unsafe { Input::from_raw(fmt) }.context("avformat_open_input")?;
    // SAFETY: valid context.
    check("avformat_find_stream_info", unsafe { sys::avformat_find_stream_info(input.as_mut_ptr(), ptr::null_mut()) })?;
    // SAFETY: valid context.
    let stream = unsafe { sys::av_find_best_stream(input.as_mut_ptr(), sys::AVMediaType::AVMEDIA_TYPE_AUDIO, -1, -1, ptr::null_mut(), 0) };
    let stream = check("av_find_best_stream", stream).with_context(|| format!("{} has no audio", path.display()))?;
    // SAFETY: the stream index is valid.
    let codec_id = unsafe { (*(**input.streams.add(stream as usize)).codecpar).codec_id };
    let codec = ff::Codec::decoder(codec_id).with_context(|| format!("no decoder for the audio in {}", path.display()))?;
    let mut ctx = CodecContext::new(codec)?;
    // SAFETY: the stream index is valid; parameters copy into our context.
    unsafe {
        let params = (**input.streams.add(stream as usize)).codecpar;
        check("avcodec_parameters_to_context", sys::avcodec_parameters_to_context(ctx.as_mut_ptr(), params))?;
    }
    ctx.thread_count = 0;
    ctx.open(codec)?;

    let mut pcm = Vec::new();
    // The resampler and the input format it was set up for.
    let mut swr: Option<(Resampler, c_int, c_int, sys::AVChannelLayout)> = None;
    let mut packet = Packet::new();
    let mut frame = ff::Frame::new();
    let mut flushing = false;
    loop {
        if !flushing {
            // SAFETY: valid context and packet.
            let ret = unsafe { sys::av_read_frame(input.as_mut_ptr(), packet.as_mut_ptr()) };
            if ret == EOF {
                flushing = true;
                // SAFETY: a null packet starts draining.
                unsafe { sys::avcodec_send_packet(ctx.as_mut_ptr(), ptr::null()) };
            } else {
                check("av_read_frame", ret)?;
                if packet.stream_index != stream {
                    packet.unref();
                    continue;
                }
                // SAFETY: valid context and packet. Damaged packets are skipped.
                unsafe { sys::avcodec_send_packet(ctx.as_mut_ptr(), packet.as_ptr()) };
                packet.unref();
            }
        }
        loop {
            // SAFETY: valid context and frame.
            let ret = unsafe { sys::avcodec_receive_frame(ctx.as_mut_ptr(), frame.as_mut_ptr()) };
            if ret == EAGAIN || ret == EOF {
                break;
            }
            check("avcodec_receive_frame", ret)?;
            // The format can change mid-stream (e.g. concatenated files).
            let same = |s: &(Resampler, c_int, c_int, sys::AVChannelLayout)| {
                // SAFETY: both layouts are valid.
                s.1 == frame.format && s.2 == frame.sample_rate && unsafe { sys::av_channel_layout_compare(&s.3, &frame.ch_layout) } == 0
            };
            if !swr.as_ref().is_some_and(same) {
                if let Some((mut old, _, _, mut old_layout)) = swr.take() {
                    convert(&mut old, None, &mut pcm)?;
                    // SAFETY: frees a custom channel map, if any.
                    unsafe { sys::av_channel_layout_uninit(&mut old_layout) };
                }
                let mut layout = sys::AVChannelLayout::default();
                // SAFETY: deep copy of a valid layout.
                check("av_channel_layout_copy", unsafe { sys::av_channel_layout_copy(&mut layout, &frame.ch_layout) })?;
                swr = Some((resampler(&frame.ch_layout, frame.format, frame.sample_rate)?, frame.format, frame.sample_rate, layout));
            }
            convert(&mut swr.as_mut().unwrap().0, Some(&frame), &mut pcm)?;
            frame.unref();
        }
        if flushing {
            break;
        }
    }
    if let Some((mut s, _, _, mut layout)) = swr {
        convert(&mut s, None, &mut pcm)?;
        // SAFETY: frees a custom channel map, if any.
        unsafe { sys::av_channel_layout_uninit(&mut layout) };
    }
    pcm.shrink_to_fit();
    Ok(pcm)
}

fn aac_codec(decoder: bool) -> Result<ff::Codec> {
    let codec = if decoder {
        ff::Codec::decoder(sys::AVCodecID::AV_CODEC_ID_AAC)
    } else {
        // Fraunhofer's encoder when FFmpeg was built with it, else FFmpeg's own.
        ff::Codec::encoder_by_name("libfdk_aac").or_else(|| ff::Codec::encoder(sys::AVCodecID::AV_CODEC_ID_AAC))
    };
    codec.with_context(|| format!("FFmpeg was built without an AAC {}", if decoder { "decoder" } else { "encoder" }))
}

/// Appends a planar or interleaved float frame to `out` as interleaved stereo.
fn append_stereo(frame: &ff::Frame, out: &mut Vec<f32>) -> Result<()> {
    let n = frame.nb_samples.max(0) as usize;
    let channels = frame.ch_layout.nb_channels.max(1) as usize;
    let format = sys::AVSampleFormat(frame.format);
    // SAFETY: a decoded float frame holds `n` samples per channel, either one
    // plane per channel (FLTP) or interleaved in plane 0 (FLT).
    unsafe {
        let plane = |c: usize| std::slice::from_raw_parts(*frame.extended_data.add(c) as *const f32, n);
        if format == sys::AVSampleFormat::AV_SAMPLE_FMT_FLTP {
            let (l, r) = (plane(0), plane(1.min(channels - 1)));
            out.extend(l.iter().zip(r).flat_map(|(&l, &r)| [l, r]));
        } else if format == sys::AVSampleFormat::AV_SAMPLE_FMT_FLT {
            let data = std::slice::from_raw_parts(*frame.extended_data as *const f32, n * channels);
            out.extend(data.chunks_exact(channels).flat_map(|s| [s[0], s[1.min(channels - 1)]]));
        } else {
            bail!("unexpected AAC decoder sample format {}", frame.format);
        }
    }
    Ok(())
}

/// Decodes AAC packets to interleaved stereo f32 at the stream's own rate.
pub struct AacDecoder {
    ctx: CodecContext,
    packet: Packet,
    frame: ff::Frame,
    /// Damaged packets replaced with silence so far.
    damaged: u64,
}

/// Frames per AAC-LC packet.
const PACKET_FRAMES: usize = 1024;

impl AacDecoder {
    pub fn new(config: &AacConfig) -> Result<Self> {
        ff::init();
        let codec = aac_codec(true)?;
        let mut ctx = CodecContext::new(codec)?;
        ctx.set_extradata(&config.asc)?;
        ctx.sample_rate = config.rate as c_int;
        // SAFETY: plain struct fill.
        unsafe { sys::av_channel_layout_default(&mut ctx.ch_layout, config.channels as c_int) };
        ctx.open(codec)?;
        Ok(Self { ctx, packet: Packet::new(), frame: ff::Frame::new(), damaged: 0 })
    }

    /// Forgets decoder state, e.g. before decoding from a new position.
    pub fn reset(&mut self) {
        // SAFETY: valid context.
        unsafe { sys::avcodec_flush_buffers(self.ctx.as_mut_ptr()) };
    }

    /// Decodes `packets` and appends the samples to `out`.
    pub fn decode(&mut self, packets: &[&[u8]], out: &mut Vec<f32>) -> Result<()> {
        for p in packets {
            self.packet.data = p.as_ptr().cast_mut();
            self.packet.size = p.len() as c_int;
            // SAFETY: valid context; the non-refcounted packet is copied.
            let ret = unsafe { sys::avcodec_send_packet(self.ctx.as_mut_ptr(), self.packet.as_ptr()) };
            self.packet.data = ptr::null_mut();
            self.packet.size = 0;
            let mut produced = 0;
            if ret >= 0 {
                loop {
                    // SAFETY: valid context and frame.
                    let ret = unsafe { sys::avcodec_receive_frame(self.ctx.as_mut_ptr(), self.frame.as_mut_ptr()) };
                    if ret == EAGAIN || ret == EOF || ret < 0 {
                        break;
                    }
                    let before = out.len();
                    append_stereo(&self.frame, out)?;
                    produced += (out.len() - before) / CHANNELS as usize;
                    self.frame.unref();
                }
            }
            // A damaged packet (from a damaged recording): silence in its
            // place keeps everything after it in sync.
            if produced == 0 {
                self.damaged += 1;
                if self.damaged == 1 || self.damaged.is_power_of_two() {
                    eprintln!("damaged audio: {} packet(s) replaced with silence", self.damaged);
                }
                out.resize(out.len() + PACKET_FRAMES * CHANNELS as usize, 0.0);
            }
        }
        Ok(())
    }
}

/// Encodes interleaved stereo f32 at [`RATE`] to AAC-LC packets.
pub struct AacEncoder {
    ctx: CodecContext,
    /// Interleaved samples waiting for a full frame.
    pending: Vec<f32>,
    frame_size: usize,
    next_pts: i64,
    packet: Packet,
    flushed: bool,
    /// Encoder delay: silent frames at the start of the stream that an MP4
    /// edit list must skip.
    pub priming: u32,
    pub config: AacConfig,
    pub bitrate: u32,
}

impl AacEncoder {
    pub fn new(bitrate: u32) -> Result<Self> {
        ff::init();
        let codec = aac_codec(false)?;
        let mut ctx = CodecContext::new(codec)?;
        ctx.sample_rate = RATE as c_int;
        ctx.ch_layout = stereo_layout();
        ctx.sample_fmt = sys::AVSampleFormat::AV_SAMPLE_FMT_FLTP;
        ctx.bit_rate = bitrate as i64;
        ctx.time_base = sys::AVRational { num: 1, den: RATE as c_int };
        ctx.profile = sys::AV_PROFILE_AAC_LOW as c_int;
        ctx.flags |= sys::AV_CODEC_FLAG_GLOBAL_HEADER as c_int;
        if codec.name() == "libfdk_aac" {
            ctx.set_option("afterburner", "1")?;
        }
        ctx.open(codec)?;
        let config = AacConfig::from_asc(ctx.extradata().to_vec()).context("AAC encoder produced no AudioSpecificConfig")?;
        let frame_size = if ctx.frame_size > 0 { ctx.frame_size as usize } else { 1024 };
        let priming = ctx.initial_padding.max(0) as u32;
        Ok(Self { ctx, pending: Vec::new(), frame_size, next_pts: 0, packet: Packet::new(), flushed: false, priming, config, bitrate })
    }

    /// Encodes `pcm` (whole 1024-frame packets are best; any remainder is
    /// buffered) and appends finished packets to `out`. With `eof` the
    /// encoder is flushed.
    pub fn encode(&mut self, pcm: &[f32], eof: bool, out: &mut Vec<Vec<u8>>) -> Result<()> {
        if self.flushed {
            return Ok(());
        }
        self.pending.extend_from_slice(pcm);
        let chunk = self.frame_size * CHANNELS as usize;
        let mut used = 0;
        while self.pending.len() - used >= chunk || (eof && self.pending.len() > used) {
            let n = ((self.pending.len() - used) / CHANNELS as usize).min(self.frame_size);
            self.send(used, n)?;
            used += n * CHANNELS as usize;
            self.receive(out)?;
        }
        self.pending.drain(..used);
        if eof {
            self.flushed = true;
            // SAFETY: a null frame starts draining.
            check("AAC encode", unsafe { sys::avcodec_send_frame(self.ctx.as_mut_ptr(), ptr::null()) })?;
            self.receive(out)?;
        }
        Ok(())
    }

    /// Sends `n` frames of `pending` starting at sample `from`.
    fn send(&mut self, from: usize, n: usize) -> Result<()> {
        let mut frame = ff::Frame::new();
        frame.nb_samples = n as c_int;
        frame.format = sys::AVSampleFormat::AV_SAMPLE_FMT_FLTP.0;
        frame.sample_rate = RATE as c_int;
        frame.ch_layout = stereo_layout();
        frame.pts = self.next_pts;
        self.next_pts += n as i64;
        // SAFETY: allocates two float planes of `n` samples, then fills them.
        unsafe {
            check("av_frame_get_buffer", sys::av_frame_get_buffer(frame.as_mut_ptr(), 0))?;
            let l = std::slice::from_raw_parts_mut(frame.data[0] as *mut f32, n);
            let r = std::slice::from_raw_parts_mut(frame.data[1] as *mut f32, n);
            for (i, s) in self.pending[from..from + n * CHANNELS as usize].as_chunks::<2>().0.iter().enumerate() {
                l[i] = s[0];
                r[i] = s[1];
            }
            check("AAC encode", sys::avcodec_send_frame(self.ctx.as_mut_ptr(), frame.as_ptr()))?;
        }
        Ok(())
    }

    fn receive(&mut self, out: &mut Vec<Vec<u8>>) -> Result<()> {
        loop {
            // SAFETY: valid context and packet.
            let ret = unsafe { sys::avcodec_receive_packet(self.ctx.as_mut_ptr(), self.packet.as_mut_ptr()) };
            if ret == EAGAIN || ret == EOF {
                return Ok(());
            }
            check("AAC encode", ret)?;
            out.push(self.packet.data().to_vec());
            self.packet.unref();
        }
    }
}

/// Callback/control handshake: like CoreAudio's, `stop` returns only once
/// the callback can no longer touch the ring.
#[derive(Default)]
struct Gate {
    enabled: AtomicBool,
    in_callback: AtomicBool,
}

/// The output device: a cpal stream draining the shared ring.
pub(crate) struct Unit {
    stream: cpal::Stream,
    gate: Arc<Gate>,
    playing: AtomicBool,
}

impl Unit {
    pub(crate) fn new(shared: &Arc<Shared>) -> Result<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device().context("no audio output device")?;
        let supported: Vec<_> = device.supported_output_configs().context("querying audio output formats")?.collect();
        // Stereo at our rate; f32 preferred, then the common integer formats.
        let pick = [cpal::SampleFormat::F32, cpal::SampleFormat::I16, cpal::SampleFormat::I32].into_iter().find_map(|format| {
            supported
                .iter()
                .find(|c| {
                    c.channels() == CHANNELS as u16 && c.sample_format() == format && (c.min_sample_rate()..=c.max_sample_rate()).contains(&RATE)
                })
                .map(|c| (c.with_sample_rate(RATE), format))
        });
        let Some((config, format)) = pick else {
            bail!("the audio output doesn't support {RATE} Hz stereo");
        };
        // Small device buffers keep the latency (which we compensate) low.
        let buffer_size = match config.buffer_size() {
            cpal::SupportedBufferSize::Range { min, max } => cpal::BufferSize::Fixed(1024.clamp(*min, *max)),
            cpal::SupportedBufferSize::Unknown => cpal::BufferSize::Default,
        };
        let stream_config = cpal::StreamConfig { channels: CHANNELS as u16, sample_rate: RATE, buffer_size };
        let gate = Arc::new(Gate::default());
        let build = |config: &cpal::StreamConfig| match format {
            cpal::SampleFormat::F32 => Self::build::<f32>(&device, config, shared, &gate, |s| s),
            cpal::SampleFormat::I16 => Self::build::<i16>(&device, config, shared, &gate, |s| (s.clamp(-1.0, 1.0) * 32767.0) as i16),
            _ => Self::build::<i32>(&device, config, shared, &gate, |s| (s.clamp(-1.0, 1.0) as f64 * 2147483647.0) as i32),
        };
        // Some devices reject a fixed buffer size; then let them choose.
        let stream = build(&stream_config)
            .or_else(|_| build(&cpal::StreamConfig { buffer_size: cpal::BufferSize::Default, ..stream_config }))
            .context("opening the audio output")?;
        // Streams may start playing on creation; stay idle until `start`.
        let _ = stream.pause();
        Ok(Self { stream, gate, playing: AtomicBool::new(false) })
    }

    fn build<T: cpal::SizedSample + Send + 'static>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        shared: &Arc<Shared>,
        gate: &Arc<Gate>,
        from_f32: fn(f32) -> T,
    ) -> Result<cpal::Stream, cpal::Error> {
        let (shared, gate) = (shared.clone(), gate.clone());
        let mut scratch: Vec<f32> = Vec::new();
        let mut reported = false;
        device.build_output_stream::<T, _, _>(
            *config,
            move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
                gate.in_callback.store(true, Ordering::SeqCst);
                if !gate.enabled.load(Ordering::SeqCst) {
                    out.fill(from_f32(0.0));
                    gate.in_callback.store(false, Ordering::SeqCst);
                    return;
                }
                scratch.resize(out.len(), 0.0);
                let n = shared.ring.pop(&mut scratch);
                scratch[n..].fill(0.0);
                for (o, &s) in out.iter_mut().zip(&scratch) {
                    *o = from_f32(s);
                }
                let ts = info.timestamp();
                let latency = ts.playback.duration_since(ts.callback).as_secs_f64() * RATE as f64;
                // Everything handed over in earlier callbacks is either audible or queued.
                shared.latency.store(latency.round() as i64, Ordering::Release);
                shared.played.fetch_add((n / CHANNELS as usize) as i64, Ordering::Release);
                gate.in_callback.store(false, Ordering::SeqCst);
            },
            move |e| {
                if !reported {
                    eprintln!("audio output: {e}");
                    reported = true;
                }
            },
            None,
        )
    }

    pub(crate) fn start(&self) {
        self.gate.enabled.store(true, Ordering::SeqCst);
        if !self.playing.swap(true, Ordering::AcqRel)
            && let Err(e) = self.stream.play()
        {
            eprintln!("audio output: {e}");
        }
    }

    /// Returns once the callback has stopped reading the ring.
    pub(crate) fn stop(&self) {
        self.gate.enabled.store(false, Ordering::SeqCst);
        while self.gate.in_callback.load(Ordering::SeqCst) {
            std::hint::spin_loop();
        }
        if self.playing.swap(false, Ordering::AcqRel) {
            let _ = self.stream.pause();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Song paths come from project files others may have made: only
    /// regular local files are opened.
    #[test]
    fn refuses_urls_and_pseudo_protocols() {
        for path in [
            "https://example.com/song.mp3",
            "concat:/etc/hostname|/etc/hostname",
            "subfile:,start,0,end,10,:/etc/hostname",
            "/",
            "/nonexistent/song.mp3",
        ] {
            assert!(decode_file(Path::new(path)).is_err(), "{path} was opened");
        }
    }

    /// Encodes a 1 kHz sine at −6 dBFS in several containers, rates and
    /// channel counts with the ffmpeg CLI and checks what we decode.
    #[test]
    fn decodes_common_formats_to_48k_stereo() {
        let dir = std::env::temp_dir().join(format!("insv-audio-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases = [
            ("mp3", "44100", "2", vec!["-c:a", "libmp3lame", "-b:a", "192k"]),
            ("m4a", "48000", "2", vec!["-c:a", "aac", "-b:a", "192k"]),
            ("flac", "96000", "2", vec![]),
            ("wav", "44100", "1", vec!["-c:a", "pcm_s24le"]),
            ("aiff", "48000", "2", vec![]),
            ("opus", "48000", "2", vec!["-c:a", "libopus"]),
        ];
        for (ext, rate, channels, codec) in cases {
            let path = dir.join(format!("sine.{ext}"));
            let status = std::process::Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!("sine=frequency=1000:sample_rate={rate}:duration=3,volume=0.5"))
                .args(["-ac", channels])
                .args(&codec)
                .arg(&path)
                .status();
            if !status.is_ok_and(|s| s.success()) {
                eprintln!("skipping {ext}: ffmpeg CLI couldn't make it");
                continue;
            }
            let pcm = decode_file(&path).unwrap();
            let secs = pcm.len() as f64 / 2.0 / RATE as f64;
            assert!((secs - 3.0).abs() < 0.1, "{ext}: {secs} s");
            // Reference: the ffmpeg CLI's own decode to 48 kHz stereo float.
            let reference = std::process::Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-i"])
                .arg(&path)
                .args(["-ac", "2", "-ar", "48000", "-af", "aresample=resampler=soxr", "-f", "f32le", "-"])
                .output()
                .unwrap()
                .stdout;
            let reference: Vec<f32> = reference.as_chunks::<4>().0.iter().map(|&b| f32::from_le_bytes(b)).collect();
            let rms = |s: &[f32]| (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt();
            let (mid, ref_mid) = (&pcm[2 * RATE as usize..4 * RATE as usize], &reference[2 * RATE as usize..4 * RATE as usize]);
            assert!(rms(ref_mid) > 0.01, "{ext}: silent reference");
            assert!((rms(mid) / rms(ref_mid) - 1.0).abs() < 0.01, "{ext}: rms {} vs {}", rms(mid), rms(ref_mid));
            // Same signal, aligned: the difference is tiny next to the signal.
            let diff: Vec<f32> = mid.iter().zip(ref_mid).map(|(a, b)| a - b).collect();
            assert!(rms(&diff) < 0.01 * rms(ref_mid), "{ext}: differs from ffmpeg by {} (signal {})", rms(&diff), rms(ref_mid));
            // Both channels carry the signal.
            assert!((rms(&mid.iter().skip(1).step_by(2).copied().collect::<Vec<_>>()) / rms(mid) - 1.0).abs() < 0.01, "{ext}: unbalanced channels");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
