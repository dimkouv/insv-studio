//! Hardware H.264 / HEVC encoding through VideoToolbox, from NV12 frames
//! (BT.709 limited range) to length-prefixed samples ready for MP4.

use std::{
    ffi::c_void,
    ptr::{self, NonNull},
    sync::Mutex,
};

use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMSampleBuffer, CMTime, kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, kCMTimeInvalid, kCMVideoCodecType_H264,
    kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferPool, CVPixelBufferUnlockBaseAddress, kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunction_ITU_R_709_2,
    kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelBufferWidthKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ColorPrimaries, kVTCompressionPropertyKey_ExpectedFrameRate,
    kVTCompressionPropertyKey_MaxKeyFrameInterval, kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTCompressionPropertyKey_TransferFunction, kVTCompressionPropertyKey_YCbCrMatrix, kVTProfileLevel_H264_High_AutoLevel,
    kVTProfileLevel_HEVC_Main_AutoLevel, kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder,
};

pub use crate::codec::{Codec, EncodedSample, EncoderConfig};
use crate::{Error, Result, check};

#[derive(Default)]
struct Output {
    samples: Vec<EncodedSample>,
    /// Payload of the avcC / hvcC box.
    config: Option<Vec<u8>>,
    error: Option<i32>,
    /// NAL header layout to read keyframes from.
    hevc: bool,
}

pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    pool: CFRetained<CVPixelBufferPool>,
    codec: Codec,
    width: usize,
    height: usize,
    out: Box<Mutex<Output>>,
}

// SAFETY: VideoToolbox sessions may be used from any thread; driven via `&mut self`.
unsafe impl Send for Encoder {}

unsafe extern "C-unwind" fn on_encoded(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    _flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY: `refcon` is the encoder's boxed `Output`, alive until the session is invalidated.
    let out = unsafe { &*(refcon as *const Mutex<Output>) };
    let mut out = out.lock().unwrap();
    if status != 0 {
        out.error = Some(status);
        return;
    }
    // SAFETY: a non-null sample buffer is valid for the duration of the callback.
    let Some(sample) = (unsafe { sample.as_ref() }) else { return };
    unsafe {
        if out.config.is_none() {
            out.config = sample.format_description().and_then(|fd| config_atom(&fd));
        }
        let Some(block) = sample.data_buffer() else { return };
        let len = block.data_length();
        let mut data = vec![0u8; len];
        if block.copy_data_bytes(0, len, NonNull::new(data.as_mut_ptr().cast()).unwrap()) != 0 {
            out.error = Some(-1);
            return;
        }
        let keyframe = is_keyframe(&data, out.hevc);
        out.samples.push(EncodedSample { data, keyframe });
    }
}

/// The avcC / hvcC payload from a format description's sample description atoms.
unsafe fn config_atom(fd: &objc2_core_media::CMFormatDescription) -> Option<Vec<u8>> {
    unsafe {
        let atoms = fd.extension(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms)?;
        let atoms = atoms.downcast_ref::<CFDictionary>()?;
        for key in ["avcC", "hvcC"] {
            let key = CFString::from_static_str(key);
            let value = atoms.value((&*key as *const CFString).cast());
            if let Some(data) = (value as *const CFData).as_ref() {
                return Some(data.to_vec());
            }
        }
        None
    }
}

/// Whether length-prefixed sample data contains an IDR (H.264) or IRAP (HEVC) NAL unit.
fn is_keyframe(data: &[u8], hevc: bool) -> bool {
    let mut i = 0;
    while i + 5 <= data.len() {
        let len = u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as usize;
        let header = data[i + 4];
        // The two codecs' NAL headers overlap: H.264 P slices with nal_ref_idc 1
        // (0x21) read as HEVC IRAP types, so the codec must decide.
        let key = if hevc { (16..=21).contains(&((header >> 1) & 0x3f)) } else { header & 0x1f == 5 && header & 0x80 == 0 };
        if key {
            return true;
        }
        i += 4 + len;
    }
    false
}

fn number(v: f64) -> CFRetained<CFNumber> {
    CFNumber::new_f64(v)
}

impl Encoder {
    pub fn new(cfg: EncoderConfig) -> Result<Self> {
        let out: Box<Mutex<Output>> = Box::new(Mutex::new(Output { hevc: cfg.codec == Codec::Hevc, ..Default::default() }));
        let codec_type = match cfg.codec {
            Codec::H264 => kCMVideoCodecType_H264,
            Codec::Hevc => kCMVideoCodecType_HEVC,
        };
        // SAFETY: framework constants are valid static CFStrings; all CF
        // objects passed below outlive the calls.
        unsafe {
            let yes: &CFType = CFBoolean::new(true);
            let spec = CFDictionary::<CFString, CFType>::from_slices(&[kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder], &[yes]);
            let (pixel_format, width, height) = (
                CFNumber::new_i32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as i32),
                CFNumber::new_i32(cfg.width as i32),
                CFNumber::new_i32(cfg.height as i32),
            );
            let iosurface = CFDictionary::<CFString, CFType>::empty();
            let source = CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey],
                &[&pixel_format, &width, &height, &iosurface],
            );

            let mut session: *mut VTCompressionSession = ptr::null_mut();
            check(
                "VTCompressionSessionCreate",
                VTCompressionSession::create(
                    None,
                    cfg.width as i32,
                    cfg.height as i32,
                    codec_type,
                    Some(spec.as_opaque()),
                    Some(source.as_opaque()),
                    None,
                    Some(on_encoded),
                    (&*out as *const Mutex<Output>).cast_mut().cast(),
                    NonNull::from(&mut session),
                ),
            )?;
            let session = CFRetained::from_raw(NonNull::new(session).unwrap());

            let profile = match cfg.codec {
                Codec::H264 => kVTProfileLevel_H264_High_AutoLevel,
                Codec::Hevc => kVTProfileLevel_HEVC_Main_AutoLevel,
            };
            let no: &CFType = CFBoolean::new(false);
            let properties: [(&CFString, &CFType); 9] = [
                (kVTCompressionPropertyKey_RealTime, no),
                (kVTCompressionPropertyKey_AllowFrameReordering, no),
                (kVTCompressionPropertyKey_ProfileLevel, profile),
                (kVTCompressionPropertyKey_AverageBitRate, &number(cfg.bitrate as f64)),
                (kVTCompressionPropertyKey_ExpectedFrameRate, &number(cfg.fps)),
                (kVTCompressionPropertyKey_MaxKeyFrameInterval, &number(cfg.keyframe_interval as f64)),
                (kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2),
                (kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2),
                (kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2),
            ];
            for (key, value) in properties {
                check("VTSessionSetProperty", VTSessionSetProperty(&session, key, Some(value)))?;
            }
            check("VTCompressionSessionPrepareToEncodeFrames", session.prepare_to_encode_frames())?;
            let pool = session.pixel_buffer_pool().ok_or(Error::Os("VTCompressionSessionGetPixelBufferPool", -1))?;
            Ok(Self { session, pool, codec: cfg.codec, width: cfg.width as usize, height: cfg.height as usize, out })
        }
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Queues one NV12 frame for encoding: a luma plane and an interleaved
    /// CbCr plane at half resolution, rows `y_row` / `uv_row` bytes apart.
    pub fn encode_nv12(&mut self, y: &[u8], y_row: usize, uv: &[u8], uv_row: usize, pts: i64, timescale: i32) -> Result<()> {
        // SAFETY: the pixel buffer comes from the session's pool and is
        // locked while we write each plane's rows within its stride.
        unsafe {
            let mut pb: *mut CVPixelBuffer = ptr::null_mut();
            check("CVPixelBufferPoolCreatePixelBuffer", CVPixelBufferPool::create_pixel_buffer(None, &self.pool, NonNull::from(&mut pb)))?;
            let pb = CFRetained::from_raw(NonNull::new(pb).unwrap());
            CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags::empty());
            for (plane, src, src_row, rows) in [(0, y, y_row, self.height), (1, uv, uv_row, self.height / 2)] {
                let dst = CVPixelBufferGetBaseAddressOfPlane(&pb, plane) as *mut u8;
                let dst_row = CVPixelBufferGetBytesPerRowOfPlane(&pb, plane);
                let width = dst_row.min(src_row).min(self.width);
                for r in 0..rows.min(src.len() / src_row) {
                    ptr::copy_nonoverlapping(src.as_ptr().add(r * src_row), dst.add(r * dst_row), width);
                }
            }
            CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags::empty());
            check(
                "VTCompressionSessionEncodeFrame",
                self.session.encode_frame(&pb, CMTime::new(pts, timescale), kCMTimeInvalid, None, ptr::null_mut(), ptr::null_mut()),
            )?;
        }
        self.check_error()
    }

    fn check_error(&self) -> Result<()> {
        match self.out.lock().unwrap().error {
            Some(status) => Err(Error::Os("encode", status)),
            None => Ok(()),
        }
    }

    /// Encoded samples produced so far, in presentation (= input) order.
    pub fn take_samples(&mut self) -> Vec<EncodedSample> {
        std::mem::take(&mut self.out.lock().unwrap().samples)
    }

    /// Flushes the encoder; returns the remaining samples.
    pub fn finish(&mut self) -> Result<Vec<EncodedSample>> {
        // SAFETY: the session is valid.
        check("VTCompressionSessionCompleteFrames", unsafe { self.session.complete_frames(kCMTimeInvalid) })?;
        self.check_error()?;
        Ok(self.take_samples())
    }

    /// Payload of the avcC / hvcC box, available after the first frame is encoded.
    pub fn config(&self) -> Option<Vec<u8>> {
        self.out.lock().unwrap().config.clone()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: stops callbacks before `out` is freed.
        unsafe {
            self.session.complete_frames(kCMTimeInvalid);
            self.session.invalidate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_keyframe;

    #[test]
    fn detects_idr_and_irap() {
        let nal = |header: u8| [0, 0, 0, 2, header, 0];
        assert!(is_keyframe(&nal(0x65), false)); // H.264 IDR
        assert!(!is_keyframe(&nal(0x41), false)); // H.264 non-IDR slice
        assert!(!is_keyframe(&nal(0x21), false)); // H.264 P slice, nal_ref_idc 1
        assert!(is_keyframe(&nal(19 << 1), true)); // HEVC IDR_W_RADL
        assert!(!is_keyframe(&nal(1 << 1), true)); // HEVC TRAIL_R
    }
}
