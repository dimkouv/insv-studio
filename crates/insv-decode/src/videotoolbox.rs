//! Hardware HEVC decoding through VideoToolbox (macOS): NV12 frames in
//! IOSurface-backed pixel buffers.

use std::{
    collections::HashMap,
    ffi::c_void,
    ptr::{self, NonNull},
    sync::{Condvar, Mutex},
    time::Duration,
};

use insv::mp4::HevcConfig;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, kCFAllocatorNull};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMVideoFormatDescriptionCreateFromHEVCParameterSets,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord, VTDecompressionSession,
    kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
};

use crate::{Error, Plane, Result, check};

/// A decoded NV12 (full-range 4:2:0, two-plane) frame in an IOSurface-backed
/// pixel buffer.
pub struct Frame(CFRetained<CVPixelBuffer>);

// SAFETY: CVPixelBuffers are reference-counted CF objects whose retain/release
// and lock/unlock are thread-safe; we only ever read the pixel data.
unsafe impl Send for Frame {}
unsafe impl Sync for Frame {}

/// CPU read access to a frame's planes; unlocks on drop.
pub struct Locked<'a> {
    frame: &'a Frame,
    pub planes: [Plane<'a>; 2],
}

impl Frame {
    pub fn pixel_buffer(&self) -> &CVPixelBuffer {
        &self.0
    }

    /// Width and height of plane `i` (0 = luma, 1 = interleaved chroma).
    pub fn plane_size(&self, i: usize) -> (usize, usize) {
        (CVPixelBufferGetWidthOfPlane(&self.0, i), CVPixelBufferGetHeightOfPlane(&self.0, i))
    }

    pub fn lock(&self) -> Locked<'_> {
        let pb = &*self.0;
        // SAFETY: read-only lock of a valid pixel buffer; the plane slices
        // borrow `self` and the buffer stays locked until `Locked` drops.
        unsafe {
            CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly);
            let plane = |i| {
                let (width, height) = (CVPixelBufferGetWidthOfPlane(pb, i), CVPixelBufferGetHeightOfPlane(pb, i));
                let bytes_per_row = CVPixelBufferGetBytesPerRowOfPlane(pb, i);
                let base = CVPixelBufferGetBaseAddressOfPlane(pb, i) as *const u8;
                Plane { data: std::slice::from_raw_parts(base, bytes_per_row * height), width, height, bytes_per_row }
            };
            Locked { frame: self, planes: [plane(0), plane(1)] }
        }
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: balances the lock taken in `Frame::lock`.
        unsafe { CVPixelBufferUnlockBaseAddress(&self.frame.0, CVPixelBufferLockFlags::ReadOnly) };
    }
}

/// Decoded outputs keyed by the frame index passed to [`Decoder::submit`].
#[derive(Default)]
struct Slot {
    outputs: Mutex<HashMap<usize, Result<Frame>>>,
    ready: Condvar,
}

/// How long to wait for a submitted frame before giving up.
const DECODE_TIMEOUT: Duration = Duration::from_secs(5);

/// One VideoToolbox decompression session for one HEVC track.
pub struct Decoder {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
    timescale: i32,
    /// Written by the output callback; boxed so its address is stable.
    slot: Box<Slot>,
}

// SAFETY: VideoToolbox sessions may be used from any thread; `Decoder` is
// only driven from one thread at a time (`&mut self`).
unsafe impl Send for Decoder {}

unsafe extern "C-unwind" fn on_output(
    refcon: *mut c_void,
    frame_refcon: *mut c_void,
    status: i32,
    flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _pts: CMTime,
    _duration: CMTime,
) {
    // SAFETY: `refcon` is the `Slot` owned by the `Decoder`, which outlives the session.
    let slot = unsafe { &*(refcon as *const Slot) };
    let result = match NonNull::new(image) {
        _ if status != 0 => Err(Error::Os("decode", status)),
        _ if flags.contains(VTDecodeInfoFlags::FrameDropped) => return,
        // SAFETY: VideoToolbox hands us a valid buffer that we retain.
        Some(image) => Ok(Frame(unsafe { CFRetained::retain(image) })),
        None => return,
    };
    slot.outputs.lock().unwrap().insert(frame_refcon as usize, result);
    slot.ready.notify_all();
}

impl Decoder {
    pub fn new(cfg: &HevcConfig, timescale: u32) -> Result<Self> {
        if cfg.parameter_sets.is_empty() {
            return Err(Error::NoHevcConfig);
        }
        let mut ptrs: Vec<NonNull<u8>> = cfg.parameter_sets.iter().map(|p| NonNull::new(p.as_ptr().cast_mut()).unwrap()).collect();
        let mut sizes: Vec<usize> = cfg.parameter_sets.iter().map(Vec::len).collect();
        let mut format: *const CMFormatDescription = ptr::null();
        // SAFETY: pointer/size arrays describe live parameter-set buffers.
        check("CMVideoFormatDescriptionCreateFromHEVCParameterSets", unsafe {
            CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                None,
                ptrs.len(),
                NonNull::new(ptrs.as_mut_ptr()).unwrap(),
                NonNull::new(sizes.as_mut_ptr()).unwrap(),
                cfg.nal_length_size as i32,
                None,
                NonNull::from(&mut format),
            )
        })?;
        // SAFETY: on success the out-pointer holds a +1 reference.
        let format = unsafe { CFRetained::from_raw(NonNull::new(format.cast_mut()).unwrap()) };

        // SAFETY: the framework key constants are valid static CFStrings.
        let (spec, attrs) = unsafe {
            let yes: &CFType = CFBoolean::new(true);
            let spec = CFDictionary::<CFString, CFType>::from_slices(&[kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder], &[yes]);
            let pixel_format = CFNumber::new_i32(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange as i32);
            let iosurface = CFDictionary::<CFString, CFType>::empty();
            let attrs = CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey],
                &[&pixel_format, &iosurface, yes],
            );
            (spec, attrs)
        };

        let slot: Box<Slot> = Box::default();
        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(on_output),
            decompressionOutputRefCon: (&*slot as *const Slot).cast_mut().cast(),
        };
        let mut session: *mut VTDecompressionSession = ptr::null_mut();
        // SAFETY: all inputs are valid; the callback record is copied by VideoToolbox.
        check("VTDecompressionSessionCreate", unsafe {
            VTDecompressionSession::create(None, &format, Some(spec.as_opaque()), Some(attrs.as_opaque()), &callback, NonNull::from(&mut session))
        })?;
        // SAFETY: on success the out-pointer holds a +1 reference.
        let session = unsafe { CFRetained::from_raw(NonNull::new(session).unwrap()) };
        Ok(Self { session, format, timescale: timescale as i32, slot })
    }

    /// Queues one sample for asynchronous decoding; several may be in flight.
    /// `data` must stay alive until the frame is output (or [`Decoder::flush`]).
    /// With `output == false` the frame is decoded only as a reference (used
    /// when seeking); otherwise collect it with [`Decoder::wait`].
    pub fn submit(&mut self, data: &[u8], pts: i64, output: bool, index: usize) -> Result<()> {
        let mut block: *mut CMBlockBuffer = ptr::null_mut();
        // SAFETY: wraps `data` without copying (kCFAllocatorNull = don't free).
        check("CMBlockBufferCreateWithMemoryBlock", unsafe {
            CMBlockBuffer::create_with_memory_block(
                None,
                data.as_ptr().cast_mut().cast(),
                data.len(),
                kCFAllocatorNull,
                ptr::null(),
                0,
                data.len(),
                0,
                NonNull::from(&mut block),
            )
        })?;
        // SAFETY: on success the out-pointer holds a +1 reference.
        let block = unsafe { CFRetained::from_raw(NonNull::new(block).unwrap()) };

        // SAFETY: plain value construction / FFI with valid arguments.
        let sample = unsafe {
            let timing = CMSampleTimingInfo {
                duration: CMTime::new(0, self.timescale),
                presentationTimeStamp: CMTime::new(pts, self.timescale),
                decodeTimeStamp: CMTime::new(pts, self.timescale),
            };
            let size = data.len();
            let mut sample: *mut CMSampleBuffer = ptr::null_mut();
            check(
                "CMSampleBufferCreateReady",
                CMSampleBuffer::create_ready(None, Some(&block), Some(&self.format), 1, 1, &timing, 1, &size, NonNull::from(&mut sample)),
            )?;
            CFRetained::from_raw(NonNull::new(sample).unwrap())
        };

        let mut flags = VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression;
        if !output {
            flags |= VTDecodeFrameFlags::Frame_DoNotOutputFrame;
        }
        // SAFETY: the session and sample buffer are valid.
        check("VTDecompressionSessionDecodeFrame", unsafe { self.session.decode_frame(&sample, flags, index as *mut c_void, ptr::null_mut()) })
    }

    /// Blocks until frame `index` (submitted with `output`) is decoded.
    pub fn wait(&self, index: usize) -> Result<Frame> {
        let mut outputs = self.slot.outputs.lock().unwrap();
        loop {
            if let Some(result) = outputs.remove(&index) {
                // Outputs of earlier frames nobody will collect (e.g. after a seek).
                outputs.retain(|&i, _| i > index);
                return result;
            }
            let (guard, timeout) = self.slot.ready.wait_timeout(outputs, DECODE_TIMEOUT).unwrap();
            outputs = guard;
            if timeout.timed_out() && !outputs.contains_key(&index) {
                return Err(Error::Os("decode timed out", -1));
            }
        }
    }

    /// Takes frame `index` (submitted with `output`) and drops it.
    pub fn skip(&mut self, index: usize) -> Result<()> {
        self.wait(index).map(drop)
    }

    /// Completes all in-flight frames and discards their outputs.
    pub fn flush(&mut self) -> Result<()> {
        // SAFETY: the session is valid.
        check("VTDecompressionSessionWaitForAsynchronousFrames", unsafe { self.session.wait_for_asynchronous_frames() })?;
        self.slot.outputs.lock().unwrap().clear();
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: stops callbacks before `slot` is freed.
        unsafe {
            self.session.wait_for_asynchronous_frames();
            self.session.invalidate();
        }
    }
}
