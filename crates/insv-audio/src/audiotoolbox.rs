//! AudioToolbox / CoreAudio (macOS): decoding audio files, AAC-LC
//! decoding/encoding through AudioConverter, and the output unit.

use std::{
    ffi::c_void,
    path::Path,
    ptr,
    sync::{Arc, atomic::Ordering},
};

use anyhow::{Context, Result};

use crate::{
    CHANNELS, RATE,
    aac::{AacConfig, find_descriptor},
    ffi::{self, AudioBufferList, AudioConverterRef, AudioStreamBasicDescription, AudioStreamPacketDescription, OSStatus, check},
    output::Shared,
};

/// Returned from input callbacks when the caller has no more data for now.
const NO_MORE_INPUT: OSStatus = 0x6e6f6d6f; // 'nomo'

/// Decodes any file AudioToolbox can read (mp3, m4a/aac, wav, aiff, flac,
/// ...) to interleaved stereo f32 at [`RATE`].
pub fn decode_file(path: &Path) -> Result<Vec<f32>> {
    let bytes = path.as_os_str().as_encoded_bytes();
    // SAFETY: CF/ExtAudioFile calls with valid pointers; the URL and file are
    // released on every path.
    unsafe {
        let url = ffi::CFURLCreateFromFileSystemRepresentation(ptr::null(), bytes.as_ptr(), bytes.len() as isize, 0);
        if url.is_null() {
            anyhow::bail!("invalid path {}", path.display());
        }
        let mut file = ptr::null_mut();
        let status = ffi::ExtAudioFileOpenURL(url, &mut file);
        ffi::CFRelease(url);
        check("ExtAudioFileOpenURL", status).with_context(|| format!("can't open {} as audio", path.display()))?;
        struct Close(ffi::ExtAudioFileRef);
        impl Drop for Close {
            fn drop(&mut self) {
                // SAFETY: opened above.
                unsafe { ffi::ExtAudioFileDispose(self.0) };
            }
        }
        let file = Close(file);
        let client = AudioStreamBasicDescription::float(RATE as f64, CHANNELS);
        check(
            "ExtAudioFileSetProperty",
            ffi::ExtAudioFileSetProperty(
                file.0,
                ffi::kExtAudioFileProperty_ClientDataFormat,
                size_of_val(&client) as u32,
                (&client as *const AudioStreamBasicDescription).cast(),
            ),
        )?;
        let mut pcm: Vec<f32> = Vec::new();
        let chunk = 1 << 15;
        loop {
            let start = pcm.len();
            pcm.resize(start + chunk * CHANNELS as usize, 0.0);
            let mut n = chunk as u32;
            let mut list = AudioBufferList::single(CHANNELS, pcm[start..].as_mut_ptr() as *mut c_void, (chunk * CHANNELS as usize * 4) as u32);
            check("ExtAudioFileRead", ffi::ExtAudioFileRead(file.0, &mut n, &mut list))?;
            pcm.truncate(start + n as usize * CHANNELS as usize);
            if n == 0 {
                break;
            }
        }
        pcm.shrink_to_fit();
        Ok(pcm)
    }
}

struct Converter(AudioConverterRef);

// SAFETY: an AudioConverter has no thread affinity; it's used through `&mut`.
unsafe impl Send for Converter {}

impl Converter {
    fn new(from: &AudioStreamBasicDescription, to: &AudioStreamBasicDescription) -> Result<Self> {
        let mut c = ptr::null_mut();
        // SAFETY: valid descriptions and out pointer.
        check("AudioConverterNew", unsafe { ffi::AudioConverterNew(from, to, &mut c) })?;
        Ok(Self(c))
    }

    fn set<T>(&self, id: u32, value: &T) -> Result<()> {
        // SAFETY: `value` is a valid `T` of the size passed.
        check("AudioConverterSetProperty", unsafe { ffi::AudioConverterSetProperty(self.0, id, size_of::<T>() as u32, (value as *const T).cast()) })
    }

    fn get_bytes(&self, id: u32) -> Result<Vec<u8>> {
        let (mut size, mut writable) = (0u32, 0u8);
        // SAFETY: out pointers are valid; the buffer has the reported size.
        unsafe {
            check("AudioConverterGetPropertyInfo", ffi::AudioConverterGetPropertyInfo(self.0, id, &mut size, &mut writable))?;
            let mut data = vec![0u8; size as usize];
            check("AudioConverterGetProperty", ffi::AudioConverterGetProperty(self.0, id, &mut size, data.as_mut_ptr().cast()))?;
            data.truncate(size as usize);
            Ok(data)
        }
    }

    fn get<T: Default>(&self, id: u32) -> Result<T> {
        let mut value = T::default();
        let mut size = size_of::<T>() as u32;
        // SAFETY: `value` has room for `size` bytes.
        check("AudioConverterGetProperty", unsafe { ffi::AudioConverterGetProperty(self.0, id, &mut size, (&mut value as *mut T).cast()) })?;
        Ok(value)
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: created by AudioConverterNew.
        unsafe { ffi::AudioConverterDispose(self.0) };
    }
}

/// Decodes AAC packets to interleaved stereo f32 at the stream's own rate.
pub struct AacDecoder {
    conv: Converter,
    channels: u32,
}

struct DecodeInput<'a> {
    packets: &'a [&'a [u8]],
    next: usize,
    channels: u32,
    desc: AudioStreamPacketDescription,
}

unsafe extern "C" fn decode_input(
    _c: AudioConverterRef,
    packets: *mut u32,
    data: *mut AudioBufferList,
    descriptions: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> OSStatus {
    // SAFETY: `user` is the `DecodeInput` passed to FillComplexBuffer; the
    // packet bytes outlive that call.
    unsafe {
        let input = &mut *(user as *mut DecodeInput);
        let Some(p) = input.packets.get(input.next) else {
            *packets = 0;
            return NO_MORE_INPUT;
        };
        input.next += 1;
        input.desc = AudioStreamPacketDescription { mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: p.len() as u32 };
        *packets = 1;
        (*data).mNumberBuffers = 1;
        (*data).mBuffers[0] = ffi::AudioBuffer { mNumberChannels: input.channels, mDataByteSize: p.len() as u32, mData: p.as_ptr() as *mut c_void };
        if !descriptions.is_null() {
            *descriptions = &mut input.desc;
        }
        0
    }
}

impl AacDecoder {
    pub fn new(config: &AacConfig) -> Result<Self> {
        let from = AudioStreamBasicDescription::aac(config.rate as f64, config.channels);
        let to = AudioStreamBasicDescription::float(config.rate as f64, CHANNELS);
        let conv = Converter::new(&from, &to)?;
        let cookie = config.es_descriptor(0);
        // SAFETY: cookie bytes are valid for the call.
        check("set AAC magic cookie", unsafe {
            ffi::AudioConverterSetProperty(conv.0, ffi::kAudioConverterDecompressionMagicCookie, cookie.len() as u32, cookie.as_ptr().cast())
        })?;
        Ok(Self { conv, channels: config.channels })
    }

    /// Forgets decoder state, e.g. before decoding from a new position.
    pub fn reset(&mut self) {
        // SAFETY: valid converter.
        unsafe { ffi::AudioConverterReset(self.conv.0) };
    }

    /// Decodes `packets` and appends the samples to `out`.
    pub fn decode(&mut self, packets: &[&[u8]], out: &mut Vec<f32>) -> Result<()> {
        let mut input = DecodeInput { packets, next: 0, channels: self.channels, desc: Default::default() };
        let chunk = 4096usize;
        loop {
            let start = out.len();
            out.resize(start + chunk * CHANNELS as usize, 0.0);
            let mut frames = chunk as u32;
            let mut list = AudioBufferList::single(CHANNELS, out[start..].as_mut_ptr().cast(), (chunk * CHANNELS as usize * 4) as u32);
            // SAFETY: the output buffer holds `chunk` frames; `input` outlives the call.
            let status = unsafe {
                ffi::AudioConverterFillComplexBuffer(
                    self.conv.0,
                    decode_input,
                    (&mut input as *mut DecodeInput).cast(),
                    &mut frames,
                    &mut list,
                    ptr::null_mut(),
                )
            };
            out.truncate(start + frames as usize * CHANNELS as usize);
            if status != 0 && status != NO_MORE_INPUT {
                check("AAC decode", status)?;
            }
            if status == NO_MORE_INPUT || frames == 0 {
                return Ok(());
            }
        }
    }
}

/// Encodes interleaved stereo f32 at [`RATE`] to AAC-LC packets.
pub struct AacEncoder {
    conv: Converter,
    max_packet: usize,
    /// Encoder delay: silent frames at the start of the stream that an MP4
    /// edit list must skip.
    pub priming: u32,
    pub config: AacConfig,
    pub bitrate: u32,
}

struct EncodeInput<'a> {
    pcm: &'a [f32],
    /// Signal end of stream (rather than "no more for now") once `pcm` is consumed.
    eof: bool,
}

unsafe extern "C" fn encode_input(
    _c: AudioConverterRef,
    packets: *mut u32,
    data: *mut AudioBufferList,
    _descriptions: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> OSStatus {
    // SAFETY: `user` is the `EncodeInput` passed to FillComplexBuffer.
    unsafe {
        let input = &mut *(user as *mut EncodeInput);
        let frames = (input.pcm.len() / CHANNELS as usize).min(*packets as usize);
        if frames == 0 {
            *packets = 0;
            (*data).mBuffers[0].mDataByteSize = 0;
            return if input.eof { 0 } else { NO_MORE_INPUT };
        }
        *packets = frames as u32;
        (*data).mNumberBuffers = 1;
        (*data).mBuffers[0] = ffi::AudioBuffer {
            mNumberChannels: CHANNELS,
            mDataByteSize: (frames * CHANNELS as usize * 4) as u32,
            mData: input.pcm.as_ptr() as *mut c_void,
        };
        input.pcm = &input.pcm[frames * CHANNELS as usize..];
        0
    }
}

impl AacEncoder {
    pub fn new(bitrate: u32) -> Result<Self> {
        let from = AudioStreamBasicDescription::float(RATE as f64, CHANNELS);
        let to = AudioStreamBasicDescription::aac(RATE as f64, CHANNELS);
        let conv = Converter::new(&from, &to)?;
        conv.set(ffi::kAudioConverterEncodeBitRate, &bitrate)?;
        let max_packet = conv.get::<u32>(ffi::kAudioConverterPropertyMaximumOutputPacketSize)? as usize;
        let priming = conv.get::<ffi::AudioConverterPrimeInfo>(ffi::kAudioConverterPrimeInfo)?.leadingFrames;
        let cookie = conv.get_bytes(ffi::kAudioConverterCompressionMagicCookie)?;
        let asc = find_descriptor(&cookie, 5).context("encoder cookie has no AudioSpecificConfig")?;
        let config = AacConfig::from_asc(asc.to_vec())?;
        Ok(Self { conv, max_packet, priming, config, bitrate })
    }

    /// Encodes `pcm` (whole 1024-frame packets are best; any remainder is
    /// buffered) and appends finished packets to `out`. With `eof` the
    /// encoder is flushed.
    pub fn encode(&mut self, pcm: &[f32], eof: bool, out: &mut Vec<Vec<u8>>) -> Result<()> {
        let mut input = EncodeInput { pcm, eof };
        const PACKETS: usize = 16;
        let mut buf = vec![0u8; self.max_packet * PACKETS];
        let mut descs = [AudioStreamPacketDescription::default(); PACKETS];
        loop {
            let mut packets = PACKETS as u32;
            let mut list = AudioBufferList::single(CHANNELS, buf.as_mut_ptr().cast(), buf.len() as u32);
            // SAFETY: buffers sized for `PACKETS` packets; `input` outlives the call.
            let status = unsafe {
                ffi::AudioConverterFillComplexBuffer(
                    self.conv.0,
                    encode_input,
                    (&mut input as *mut EncodeInput).cast(),
                    &mut packets,
                    &mut list,
                    descs.as_mut_ptr(),
                )
            };
            if status != 0 && status != NO_MORE_INPUT {
                check("AAC encode", status)?;
            }
            for d in &descs[..packets as usize] {
                out.push(buf[d.mStartOffset as usize..][..d.mDataByteSize as usize].to_vec());
            }
            if status == NO_MORE_INPUT || packets == 0 {
                return Ok(());
            }
        }
    }
}

unsafe extern "C" fn render(
    ref_con: *mut c_void,
    _flags: *mut u32,
    _timestamp: *const c_void,
    _bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> i32 {
    // SAFETY: `ref_con` is the `Shared` kept alive by `Output`; CoreAudio
    // passes one interleaved buffer of `frames` frames.
    unsafe {
        let shared = &*(ref_con as *const Shared);
        let buffer = &mut (*data).mBuffers[0];
        let out = std::slice::from_raw_parts_mut(buffer.mData as *mut f32, frames as usize * CHANNELS as usize);
        let n = shared.ring.pop(out);
        out[n..].fill(0.0);
        shared.played.fetch_add((n / CHANNELS as usize) as i64, Ordering::Release);
    }
    0
}

pub(crate) struct Unit(ffi::AudioUnit);

// SAFETY: output units may be started and stopped from any thread.
unsafe impl Send for Unit {}

impl Unit {
    pub(crate) fn new(shared: &Arc<Shared>) -> Result<Self> {
        let desc = ffi::AudioComponentDescription {
            componentType: ffi::kAudioUnitType_Output,
            componentSubType: ffi::kAudioUnitSubType_DefaultOutput,
            componentManufacturer: ffi::kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        // SAFETY: plain AudioUnit setup; the callback's ref-con (`Shared`)
        // outlives the unit, which `Output` disposes first.
        unsafe {
            let component = ffi::AudioComponentFindNext(ptr::null_mut(), &desc);
            if component.is_null() {
                anyhow::bail!("no default audio output");
            }
            let mut unit = ptr::null_mut();
            check("AudioComponentInstanceNew", ffi::AudioComponentInstanceNew(component, &mut unit))?;
            let unit = Unit(unit);
            let format = AudioStreamBasicDescription::float(RATE as f64, CHANNELS);
            check(
                "set output format",
                ffi::AudioUnitSetProperty(
                    unit.0,
                    ffi::kAudioUnitProperty_StreamFormat,
                    ffi::kAudioUnitScope_Input,
                    0,
                    (&format as *const AudioStreamBasicDescription).cast(),
                    size_of_val(&format) as u32,
                ),
            )?;
            let callback = ffi::AURenderCallbackStruct { inputProc: render, inputProcRefCon: Arc::as_ptr(shared) as *mut c_void };
            check(
                "set render callback",
                ffi::AudioUnitSetProperty(
                    unit.0,
                    ffi::kAudioUnitProperty_SetRenderCallback,
                    ffi::kAudioUnitScope_Input,
                    0,
                    (&callback as *const ffi::AURenderCallbackStruct).cast(),
                    size_of_val(&callback) as u32,
                ),
            )?;
            check("AudioUnitInitialize", ffi::AudioUnitInitialize(unit.0))?;
            Ok(unit)
        }
    }

    pub(crate) fn start(&self) {
        // SAFETY: initialized unit.
        unsafe { ffi::AudioOutputUnitStart(self.0) };
    }

    pub(crate) fn stop(&self) {
        // SAFETY: initialized unit; returns once the callback has stopped.
        unsafe { ffi::AudioOutputUnitStop(self.0) };
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        // SAFETY: created in `new`.
        unsafe {
            ffi::AudioOutputUnitStop(self.0);
            ffi::AudioUnitUninitialize(self.0);
            ffi::AudioComponentInstanceDispose(self.0);
        }
    }
}
