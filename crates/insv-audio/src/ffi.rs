//! The few AudioToolbox / CoreFoundation entry points we use, declared by hand.

#![allow(non_snake_case, non_upper_case_globals)]

use std::ffi::c_void;

pub type OSStatus = i32;
pub type AudioConverterRef = *mut c_void;
pub type ExtAudioFileRef = *mut c_void;
pub type AudioComponent = *mut c_void;
pub type AudioUnit = *mut c_void;

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

pub const kAudioFormatLinearPCM: u32 = fourcc(b"lpcm");
pub const kAudioFormatMPEG4AAC: u32 = fourcc(b"aac ");
pub const kAudioFormatFlagIsFloat: u32 = 1;
pub const kAudioFormatFlagIsPacked: u32 = 8;

pub const kExtAudioFileProperty_ClientDataFormat: u32 = fourcc(b"cfmt");

pub const kAudioConverterDecompressionMagicCookie: u32 = fourcc(b"dmgc");
pub const kAudioConverterCompressionMagicCookie: u32 = fourcc(b"cmgc");
pub const kAudioConverterEncodeBitRate: u32 = fourcc(b"brat");
pub const kAudioConverterPrimeInfo: u32 = fourcc(b"prim");
pub const kAudioConverterPropertyMaximumOutputPacketSize: u32 = fourcc(b"xops");

pub const kAudioUnitType_Output: u32 = fourcc(b"auou");
pub const kAudioUnitSubType_DefaultOutput: u32 = fourcc(b"def ");
pub const kAudioUnitManufacturer_Apple: u32 = fourcc(b"appl");
pub const kAudioUnitProperty_StreamFormat: u32 = 8;
pub const kAudioUnitProperty_SetRenderCallback: u32 = 23;
pub const kAudioUnitScope_Input: u32 = 1;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioStreamBasicDescription {
    pub mSampleRate: f64,
    pub mFormatID: u32,
    pub mFormatFlags: u32,
    pub mBytesPerPacket: u32,
    pub mFramesPerPacket: u32,
    pub mBytesPerFrame: u32,
    pub mChannelsPerFrame: u32,
    pub mBitsPerChannel: u32,
    pub mReserved: u32,
}

impl AudioStreamBasicDescription {
    /// Interleaved 32-bit float PCM.
    pub fn float(rate: f64, channels: u32) -> Self {
        Self {
            mSampleRate: rate,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 4 * channels,
            mFramesPerPacket: 1,
            mBytesPerFrame: 4 * channels,
            mChannelsPerFrame: channels,
            mBitsPerChannel: 32,
            mReserved: 0,
        }
    }

    pub fn aac(rate: f64, channels: u32) -> Self {
        Self { mSampleRate: rate, mFormatID: kAudioFormatMPEG4AAC, mFramesPerPacket: 1024, mChannelsPerFrame: channels, ..Default::default() }
    }
}

#[repr(C)]
pub struct AudioBuffer {
    pub mNumberChannels: u32,
    pub mDataByteSize: u32,
    pub mData: *mut c_void,
}

#[repr(C)]
pub struct AudioBufferList {
    pub mNumberBuffers: u32,
    pub mBuffers: [AudioBuffer; 1],
}

impl AudioBufferList {
    pub fn single(channels: u32, data: *mut c_void, bytes: u32) -> Self {
        Self { mNumberBuffers: 1, mBuffers: [AudioBuffer { mNumberChannels: channels, mDataByteSize: bytes, mData: data }] }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioStreamPacketDescription {
    pub mStartOffset: i64,
    pub mVariableFramesInPacket: u32,
    pub mDataByteSize: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioConverterPrimeInfo {
    pub leadingFrames: u32,
    pub trailingFrames: u32,
}

#[repr(C)]
pub struct AudioComponentDescription {
    pub componentType: u32,
    pub componentSubType: u32,
    pub componentManufacturer: u32,
    pub componentFlags: u32,
    pub componentFlagsMask: u32,
}

pub type AudioConverterComplexInputDataProc = unsafe extern "C" fn(
    converter: AudioConverterRef,
    packets: *mut u32,
    data: *mut AudioBufferList,
    descriptions: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> OSStatus;

pub type AURenderCallback = unsafe extern "C" fn(
    ref_con: *mut c_void,
    flags: *mut u32,
    timestamp: *const c_void,
    bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> OSStatus;

#[repr(C)]
pub struct AURenderCallbackStruct {
    pub inputProc: AURenderCallback,
    pub inputProcRefCon: *mut c_void,
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    pub fn ExtAudioFileOpenURL(url: *const c_void, out: *mut ExtAudioFileRef) -> OSStatus;
    pub fn ExtAudioFileSetProperty(file: ExtAudioFileRef, id: u32, size: u32, data: *const c_void) -> OSStatus;
    pub fn ExtAudioFileRead(file: ExtAudioFileRef, frames: *mut u32, data: *mut AudioBufferList) -> OSStatus;
    pub fn ExtAudioFileDispose(file: ExtAudioFileRef) -> OSStatus;

    pub fn AudioConverterNew(
        from: *const AudioStreamBasicDescription,
        to: *const AudioStreamBasicDescription,
        out: *mut AudioConverterRef,
    ) -> OSStatus;
    pub fn AudioConverterSetProperty(c: AudioConverterRef, id: u32, size: u32, data: *const c_void) -> OSStatus;
    pub fn AudioConverterGetPropertyInfo(c: AudioConverterRef, id: u32, size: *mut u32, writable: *mut u8) -> OSStatus;
    pub fn AudioConverterGetProperty(c: AudioConverterRef, id: u32, size: *mut u32, data: *mut c_void) -> OSStatus;
    pub fn AudioConverterFillComplexBuffer(
        c: AudioConverterRef,
        input: AudioConverterComplexInputDataProc,
        user: *mut c_void,
        packets: *mut u32,
        data: *mut AudioBufferList,
        descriptions: *mut AudioStreamPacketDescription,
    ) -> OSStatus;
    pub fn AudioConverterReset(c: AudioConverterRef) -> OSStatus;
    pub fn AudioConverterDispose(c: AudioConverterRef) -> OSStatus;

    pub fn AudioComponentFindNext(after: AudioComponent, desc: *const AudioComponentDescription) -> AudioComponent;
    pub fn AudioComponentInstanceNew(component: AudioComponent, out: *mut AudioUnit) -> OSStatus;
    pub fn AudioComponentInstanceDispose(unit: AudioUnit) -> OSStatus;
    pub fn AudioUnitSetProperty(unit: AudioUnit, id: u32, scope: u32, element: u32, data: *const c_void, size: u32) -> OSStatus;
    pub fn AudioUnitInitialize(unit: AudioUnit) -> OSStatus;
    pub fn AudioUnitUninitialize(unit: AudioUnit) -> OSStatus;
    pub fn AudioOutputUnitStart(unit: AudioUnit) -> OSStatus;
    pub fn AudioOutputUnitStop(unit: AudioUnit) -> OSStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub fn CFURLCreateFromFileSystemRepresentation(alloc: *const c_void, path: *const u8, len: isize, is_dir: u8) -> *const c_void;
    pub fn CFRelease(cf: *const c_void);
}

pub fn check(what: &str, status: OSStatus) -> anyhow::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        let code = status.to_be_bytes();
        let text = if code.iter().all(|c| c.is_ascii_graphic()) { format!(" '{}'", String::from_utf8_lossy(&code)) } else { String::new() };
        anyhow::bail!("{what} failed with OSStatus {status}{text}")
    }
}
