//! Hand-written C FFI for the macOS frameworks the host talks to
//! directly: CoreFoundation, AudioToolbox (AudioComponent/AudioUnit),
//! CoreAudio (AudioObject), CoreMIDI and IOKit power management.
//!
//! AppKit/Foundation object messaging goes through the `objc2` crates;
//! the few runtime calls needed around plug-in views (`objc_retain`
//! etc.) are declared at the bottom of this module. Keeping the C side
//! here means the rest of the crate never touches raw C types beyond
//! the small structs below.
//!
//! All constants were taken from the macOS 15 SDK headers
//! (AudioUnitProperties.h, AudioHardwareBase.h, CoreAudioBaseTypes.h).

#![allow(non_camel_case_types)]
// The wrappers in this module take raw pointers by design; callers
// uphold the pointer validity contracts documented at each call site.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub mod audio_toolbox;
pub mod core_audio;
pub mod core_foundation;
pub mod core_midi;
pub mod io_kit;
pub mod objc_runtime;

pub use audio_toolbox::*;
pub use core_audio::*;
pub use core_foundation::*;
pub use core_midi::*;
pub use io_kit::*;
pub use objc_runtime::*;

use std::ffi::{c_char, c_void, CString};

pub type OSStatus = i32;
pub type OSType = u32;
pub type AudioComponentRef = *const c_void;
pub type AudioUnitRef = *mut c_void;
/// CFTypeRef and friends: toll-free-bridged opaque pointers.
pub type CFStringRef = *const c_void;
pub type CFURLRef = *const c_void;
pub type CFBundleRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type CFMutableDictionaryRef = *mut c_void;
pub type CFArrayRef = *const c_void;
pub type CFMutableArrayRef = *mut c_void;
pub type CFBooleanRef = *const c_void;
pub type CFDataRef = *const c_void;
pub type CFPropertyListRef = *const c_void;
pub type AudioDeviceID = u32;
pub type AudioObjectID = u32;
pub type MIDIClientRef = *mut c_void;
pub type MIDIPortRef = *mut c_void;
pub type MIDIEndpointRef = *const c_void;

pub const NO_ERR: OSStatus = 0;
pub const K_CF_ALLOCATOR_DEFAULT: *const c_void = std::ptr::null();
pub const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
pub const K_CF_PROPERTY_LIST_XML_V1: u32 = 100;
pub const K_CF_NUMBER_S_INT64: i64 = 4;

// ---------------------------------------------------------------------
// FourCC helpers
// ---------------------------------------------------------------------

/// Pack four ASCII bytes big-endian into an OSType (`make_ostype`). Anything that is not exactly
/// four bytes is invalid and yields 0.
pub fn make_ostype(value: &str) -> OSType {
    let bytes = value.as_bytes();
    if bytes.len() != 4 || !value.is_ascii() {
        return 0;
    }
    ((bytes[0] as u32) << 24)
        | ((bytes[1] as u32) << 16)
        | ((bytes[2] as u32) << 8)
        | bytes[3] as u32
}

pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> OSType {
    ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | d as u32
}

// ---------------------------------------------------------------------
// AudioComponent / AudioUnit
// ---------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioComponentDescription {
    pub component_type: OSType,
    pub component_sub_type: OSType,
    pub component_manufacturer: OSType,
    pub component_flags: u32,
    pub component_flags_mask: u32,
}

// AudioUnitPropertyID (AudioUnitProperties.h)
pub const K_AUDIO_UNIT_PROPERTY_CLASS_INFO: u32 = 0;
pub const K_AUDIO_UNIT_PROPERTY_SAMPLE_RATE: u32 = 2;
pub const K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT: u32 = 8;
pub const K_AUDIO_UNIT_PROPERTY_ELEMENT_COUNT: u32 = 11;
pub const K_AUDIO_UNIT_PROPERTY_MAXIMUM_FRAMES_PER_SLICE: u32 = 14;
pub const K_AUDIO_UNIT_PROPERTY_AUDIO_CHANNEL_LAYOUT: u32 = 19;
pub const K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK: u32 = 23;
pub const K_AUDIO_UNIT_PROPERTY_COCOA_UI: u32 = 31;
pub const K_AUDIO_UNIT_PROPERTY_REQUEST_VIEW_CONTROLLER: u32 = 56;

// AudioUnitScope
pub const K_AUDIO_UNIT_SCOPE_GLOBAL: u32 = 0;
pub const K_AUDIO_UNIT_SCOPE_INPUT: u32 = 1;
pub const K_AUDIO_UNIT_SCOPE_OUTPUT: u32 = 2;

// AudioComponent types/subtypes
pub const K_AUDIO_UNIT_TYPE_OUTPUT: OSType = fourcc(b'a', b'u', b'o', b'u');
pub const K_AUDIO_UNIT_SUB_TYPE_HAL_OUTPUT: OSType = fourcc(b'a', b'h', b'a', b'l');
pub const K_AUDIO_UNIT_MANUFACTURER_APPLE: OSType = fourcc(b'a', b'p', b'p', b'l');

// AudioOutputUnit properties
pub const K_AUDIO_OUTPUT_UNIT_PROPERTY_CURRENT_DEVICE: u32 = 2000;
pub const K_AUDIO_OUTPUT_UNIT_PROPERTY_ENABLE_IO: u32 = 2003;

// kAudioFormatLinearPCM + flags
pub const K_AUDIO_FORMAT_LINEAR_PCM: OSType = fourcc(b'l', b'p', b'c', b'm');
/// kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked
pub const K_AUDIO_FORMAT_FLAG_FLOAT_PACKED: u32 = (1 << 0) | (1 << 3);
/// kAudioFormatFlagIsNonInterleaved
pub const K_AUDIO_FORMAT_FLAG_NON_INTERLEAVED: u32 = 1 << 5;
pub const K_AUDIO_FORMAT_FLAGS_NATIVE_FLOAT_PACKED_NON_INTERLEAVED: u32 =
    K_AUDIO_FORMAT_FLAG_FLOAT_PACKED | K_AUDIO_FORMAT_FLAG_NON_INTERLEAVED;

/// kAudioChannelLayoutTag_Mono = (100 << 16) | 1
pub const K_AUDIO_CHANNEL_LAYOUT_TAG_MONO: u32 = (100 << 16) | 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioStreamBasicDescription {
    pub m_sample_rate: f64,
    pub m_format_id: OSType,
    pub m_format_flags: u32,
    pub m_bytes_per_packet: u32,
    pub m_frames_per_packet: u32,
    pub m_bytes_per_frame: u32,
    pub m_channels_per_frame: u32,
    pub m_bits_per_channel: u32,
    pub m_reserved: u32,
}

impl AudioStreamBasicDescription {
    /// Float32, non-interleaved, native endian — the format used when reconfiguring plug-in buses.
    pub fn float32_non_interleaved(sample_rate: f64, channels: u32) -> Self {
        Self {
            m_sample_rate: sample_rate,
            m_format_id: K_AUDIO_FORMAT_LINEAR_PCM,
            m_format_flags: K_AUDIO_FORMAT_FLAGS_NATIVE_FLOAT_PACKED_NON_INTERLEAVED,
            m_bytes_per_packet: 4,
            m_frames_per_packet: 1,
            m_bytes_per_frame: 4,
            m_channels_per_frame: channels,
            m_bits_per_channel: 32,
            m_reserved: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AudioChannelLayout {
    pub m_channel_layout_tag: u32,
    pub m_channel_bitmap: u32,
    pub m_number_channel_descriptions: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SMPTETime {
    pub m_subframes: i16,
    pub m_subframe_divisor: i16,
    pub m_counter: u32,
    pub m_type: u32,
    pub m_flags: u32,
    pub m_hours: i16,
    pub m_minutes: i16,
    pub m_seconds: i16,
    pub m_frames: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AudioTimeStamp {
    pub m_sample_time: f64,
    pub m_host_time: u64,
    pub m_rate_scalar: f64,
    pub m_word_clock_time: u64,
    pub m_smpte_time: SMPTETime,
    pub m_flags: u32,
    pub m_reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AudioBuffer {
    pub m_number_channels: u32,
    pub m_data_byte_size: u32,
    pub m_data: *mut c_void,
}

#[repr(C)]
pub struct AudioBufferList {
    pub m_number_buffers: u32,
    pub m_buffers: [AudioBuffer; 1],
}

/// Preallocated `AudioBufferList` for realtime use: owns one flat
/// allocation holding the list header plus one float buffer per
/// channel. Never resized after creation, so the audio callback can
/// use it without allocating. Each buffer's `mData` points into the
/// same allocation, right after the buffer descriptors.
pub struct BufferList {
    /// Keeps the flat backing allocation alive for `ptr`.
    _storage: Vec<u8>,
    ptr: *mut AudioBufferList,
    pub channels: usize,
}

impl BufferList {
    pub fn new(channels: usize, capacity_frames: usize) -> Self {
        // offsetof(AudioBufferList, m_buffers[0]) includes the alignment
        // padding after m_number_buffers.
        let header = std::mem::size_of::<AudioBufferList>() - std::mem::size_of::<AudioBuffer>();
        let descriptors = channels * std::mem::size_of::<AudioBuffer>();
        let data_offset = align_up(header + descriptors, 16);
        let data_size = channels * capacity_frames * std::mem::size_of::<f32>();
        let mut storage = vec![0u8; data_offset + data_size];
        let ptr = storage.as_mut_ptr() as *mut AudioBufferList;
        // SAFETY: storage is sized to hold header + descriptors + data,
        // and outlives ptr for as long as BufferList lives.
        unsafe {
            (*ptr).m_number_buffers = channels as u32;
            for ch in 0..channels {
                let buf = buffer_at(ptr, ch);
                (*buf).m_number_channels = 1;
                (*buf).m_data_byte_size = (capacity_frames * 4) as u32;
                (*buf).m_data = storage
                    .as_mut_ptr()
                    .add(data_offset + ch * capacity_frames * 4)
                    as *mut c_void;
            }
        }
        Self {
            _storage: storage,
            ptr,
            channels,
        }
    }

    /// Shared-reference accessor (the audio thread only reads the
    /// header pointer value; descriptors are updated in place).
    pub fn ptr_value(&self) -> *mut AudioBufferList {
        self.ptr
    }

    pub fn channel_ptr(&self, channel: usize) -> *mut f32 {
        // SAFETY: channel < channels by construction of callers; the
        // pointer is valid for capacity_frames floats.
        unsafe { (*buffer_at(self.ptr, channel)).m_data as *mut f32 }
    }
}

fn align_up(value: usize, alignment: usize) -> usize {
    (value + alignment - 1) & !(alignment - 1)
}

/// Pointer to the `index`-th AudioBuffer inside a BufferList.
/// AudioBufferList is a C99 flexible-array struct, so this is the
/// standard offsetof computation.
fn buffer_at(list: *mut AudioBufferList, index: usize) -> *mut AudioBuffer {
    // SAFETY: caller guarantees index < m_number_buffers.
    unsafe {
        let first = std::ptr::addr_of_mut!((*list).m_buffers[0]);
        first.add(index)
    }
}

pub type AURenderCallback = unsafe extern "C" fn(
    ref_con: *mut c_void,
    flags: *mut u32,
    timestamp: *const AudioTimeStamp,
    bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> OSStatus;

#[repr(C)]
pub struct AURenderCallbackStruct {
    pub input_proc: Option<AURenderCallback>,
    pub input_proc_ref_con: *mut c_void,
}

// ---------------------------------------------------------------------
// CoreAudio AudioObject
// ---------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioObjectPropertyAddress {
    pub m_selector: u32,
    pub m_scope: OSType,
    pub m_element: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AudioValueRange {
    pub m_minimum: f64,
    pub m_maximum: f64,
}

pub const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectID = 1;
pub const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: OSType = fourcc(b'g', b'l', b'o', b'b');
pub const K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT: OSType = fourcc(b'i', b'n', b'p', b't');
pub const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: OSType = fourcc(b'o', b'u', b't', b'p');

// AudioHardware / AudioDevice selectors
pub const K_AUDIO_HARDWARE_PROPERTY_DEVICES: u32 = fourcc(b'd', b'e', b'v', b'#');
pub const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE: u32 = fourcc(b'd', b'I', b'n', b' ');
pub const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 = fourcc(b'd', b'O', b'u', b't');
pub const K_AUDIO_OBJECT_PROPERTY_NAME: u32 = fourcc(b'l', b'n', b'a', b'm');
pub const K_AUDIO_DEVICE_PROPERTY_DEVICE_UID: u32 = fourcc(b'u', b'i', b'd', b' ');
pub const K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE: u32 = fourcc(b'n', b's', b'r', b't');
pub const K_AUDIO_DEVICE_PROPERTY_AVAILABLE_NOMINAL_SAMPLE_RATES: u32 =
    fourcc(b'n', b's', b'r', b'#');
pub const K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE: u32 = fourcc(b'f', b's', b'i', b'z');
pub const K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE_RANGE: u32 = fourcc(b'f', b's', b'z', b'#');
pub const K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION: u32 = fourcc(b's', b'l', b'a', b'y');

// Aggregate device description keys (AudioHardware.h) and the UID
// prefix of the process-private aggregate this app creates when the
// chosen input and output are different physical devices.
pub const AGGREGATE_KEY_UID: &str = "uid";
pub const AGGREGATE_KEY_NAME: &str = "name";
pub const AGGREGATE_KEY_SUBDEVICE_LIST: &str = "subdevices";
pub const AGGREGATE_KEY_MAIN_SUBDEVICE: &str = "master";
pub const AGGREGATE_KEY_CLOCK_DEVICE: &str = "clock";
pub const AGGREGATE_KEY_IS_PRIVATE: &str = "private";
pub const SUBDEVICE_KEY_UID: &str = "uid";
pub const PRIVATE_AGGREGATE_UID_PREFIX: &str = "com.standalone_au.aggregate";

// ---------------------------------------------------------------------
// CoreMIDI packets
// ---------------------------------------------------------------------

#[repr(C)]
pub struct MIDIPacket {
    pub time_stamp: u64,
    pub length: u16,
    pub data: [u8; 256],
}

#[repr(C)]
pub struct MIDIPacketList {
    pub num_packets: u32,
    pub packet: [MIDIPacket; 1],
}

pub type MIDIReadProc = unsafe extern "C" fn(
    pktlist: *const MIDIPacketList,
    read_proc_ref_con: *mut c_void,
    src_conn_ref_con: *mut c_void,
);

pub type MIDINotifyProc =
    unsafe extern "C" fn(message: *const MIDINotification, ref_con: *mut c_void);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MIDINotification {
    pub message_id: i32,
    pub message_size: i32,
}

/// kMIDIPropertyName / kMIDIPropertyUniqueID are CFString keys.
pub const K_MIDI_PROPERTY_NAME: &str = "name";
pub const K_MIDI_PROPERTY_UNIQUE_ID: &str = "uniqueID";

// ---------------------------------------------------------------------
// Extern functions
// ---------------------------------------------------------------------

// IOKit constants (IOPMLib.h)
pub const K_IOPM_NULL_ASSERTION_ID: u32 = 0;
pub const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;
pub const K_IO_RETURN_SUCCESS: i32 = 0;

// ---------------------------------------------------------------------
// Small safe-ish wrappers
// ---------------------------------------------------------------------

/// Create a CFString from a Rust string. Caller releases.
pub fn cf_string_from_str(value: &str) -> CFStringRef {
    // SAFETY: CString is NUL-terminated and outlives the call; encoding
    // is UTF-8, which CFStringCreateWithCString accepts.
    let c = CString::new(value).unwrap_or_default();
    unsafe {
        CFStringCreateWithCString(
            K_CF_ALLOCATOR_DEFAULT,
            c.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        )
    }
}

/// Convert a CFString to a Rust String (empty on any failure).
pub fn string_from_cf(cf: CFStringRef) -> String {
    if cf.is_null() {
        return String::new();
    }
    // SAFETY: cf is a CFString (callers check the type ID first where
    // the value came from an untyped dictionary).
    unsafe {
        let len = CFStringGetLength(cf);
        if len <= 0 {
            return String::new();
        }
        // Worst case is 4 bytes per character (UTF-8) plus NUL.
        let mut buf = vec![0u8; (len as usize) * 4 + 1];
        let ok = CFStringGetCString(
            cf,
            buf.as_mut_ptr() as *mut c_char,
            buf.len() as i64,
            K_CF_STRING_ENCODING_UTF8,
        );
        if !ok {
            return String::new();
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        buf.truncate(nul);
        String::from_utf8_lossy(&buf).into_owned()
    }
}

/// True when `value` really is a CFString. Plist values are untyped;
/// messaging a non-string as NSString would crash (the exact hazard
/// a type check here guards against).
pub fn cf_is_string(value: *const c_void) -> bool {
    !value.is_null() && unsafe { CFGetTypeID(value) == CFStringGetTypeID() }
}

/// True when `value` really is a CFNumber (plist integers arrive as NSNumber).
pub fn cf_is_number(value: *const c_void) -> bool {
    !value.is_null() && unsafe { CFGetTypeID(value) == CFNumberGetTypeID() }
}

/// Read a string value out of a CFDictionary, but only when the stored
/// value genuinely is a string; otherwise None.
pub fn string_from_dictionary(dict: CFDictionaryRef, key: &str) -> Option<String> {
    if dict.is_null() {
        return None;
    }
    let key_cf = cf_string_from_str(key);
    if key_cf.is_null() {
        return None;
    }
    // SAFETY: dict/key are valid CF objects owned by the caller.
    let value = unsafe { CFDictionaryGetValue(dict, key_cf) };
    unsafe { CFRelease(key_cf) };
    if !cf_is_string(value) {
        return None;
    }
    Some(string_from_cf(value))
}

/// Read an integer out of a CFDictionary (NSNumber), with fallback.
/// Mirrors `-[NSNumber unsignedIntValue]` for the values we care
/// about (flags/version fit comfortably in i64).
pub fn number_from_dictionary(dict: CFDictionaryRef, key: &str, fallback: u32) -> u32 {
    if dict.is_null() {
        return fallback;
    }
    let key_cf = cf_string_from_str(key);
    if key_cf.is_null() {
        return fallback;
    }
    let value = unsafe { CFDictionaryGetValue(dict, key_cf) };
    unsafe { CFRelease(key_cf) };
    if value.is_null() || !cf_is_number(value) {
        return fallback;
    }
    let mut out: i64 = 0;
    // SAFETY: cf_is_number verified value is a CFNumber.
    let ok = unsafe {
        CFNumberGetValue(
            value,
            K_CF_NUMBER_S_INT64,
            &mut out as *mut i64 as *mut c_void,
        )
    };
    if ok {
        out as u32
    } else {
        fallback
    }
}

pub fn status_is_ok(status: OSStatus) -> bool {
    status == NO_ERR
}

/// Human-readable OSStatus for error strings, e.g. `!aut` (1852793420).
pub fn format_osstatus(status: OSStatus) -> String {
    let bytes = status.to_be_bytes();
    if bytes.iter().all(|b| (0x20..=0x7e).contains(b)) {
        format!("'{}' ({status})", String::from_utf8_lossy(&bytes))
    } else {
        format!("{status}")
    }
}

/// Query a property that returns a fixed-size value.
pub fn get_property<T: Copy>(
    unit: AudioUnitRef,
    property: u32,
    scope: u32,
    element: u32,
) -> Option<T> {
    let mut value = std::mem::MaybeUninit::<T>::uninit();
    let mut size = std::mem::size_of::<T>() as u32;
    // SAFETY: unit valid; buffer sized for T; property read into it.
    let status = unsafe {
        AudioUnitGetProperty(
            unit,
            property,
            scope,
            element,
            value.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    if status_is_ok(status) && size as usize == std::mem::size_of::<T>() {
        // SAFETY: fully initialized by the successful call.
        Some(unsafe { value.assume_init() })
    } else {
        None
    }
}

pub fn set_property(
    unit: AudioUnitRef,
    property: u32,
    scope: u32,
    element: u32,
    data: *const c_void,
    size: u32,
) -> OSStatus {
    // SAFETY: data/size describe a valid readable buffer for the call.
    unsafe { AudioUnitSetProperty(unit, property, scope, element, data, size) }
}

pub fn set_property_value<T>(
    unit: AudioUnitRef,
    property: u32,
    scope: u32,
    element: u32,
    value: &T,
) -> OSStatus {
    set_property(
        unit,
        property,
        scope,
        element,
        value as *const T as *const c_void,
        std::mem::size_of::<T>() as u32,
    )
}

/// Fetch a variable-size property's bytes into a Vec.
pub fn get_property_data(
    unit: AudioUnitRef,
    property: u32,
    scope: u32,
    element: u32,
) -> Option<Vec<u8>> {
    let mut size: u32 = 0;
    let mut writable = false;
    // SAFETY: size query only.
    let status = unsafe {
        AudioUnitGetPropertyInfo(unit, property, scope, element, &mut size, &mut writable)
    };
    if !status_is_ok(status) || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let mut actual = size;
    let status = unsafe {
        AudioUnitGetProperty(
            unit,
            property,
            scope,
            element,
            buf.as_mut_ptr() as *mut c_void,
            &mut actual,
        )
    };
    if status_is_ok(status) {
        buf.truncate(actual as usize);
        Some(buf)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_list_allocates_distinct_channel_buffers() {
        let list = BufferList::new(3, 16);
        assert_eq!(list.channels, 3);
        // SAFETY: list owns its storage and initialized the header above.
        unsafe {
            let ptr = list.ptr_value();
            assert_eq!((*ptr).m_number_buffers, 3);
            for ch in 0..3 {
                let buf = buffer_at(ptr, ch);
                assert_eq!((*buf).m_number_channels, 1);
                assert_eq!((*buf).m_data_byte_size, 16 * 4);
                assert!(!(*buf).m_data.is_null());
            }
        }
        let p0 = list.channel_ptr(0);
        let p1 = list.channel_ptr(1);
        let p2 = list.channel_ptr(2);
        assert_ne!(p0, p1);
        assert_ne!(p1, p2);
        // SAFETY: each channel buffer has capacity for 16 floats.
        unsafe {
            *p0 = 1.0;
            assert_eq!(*p0, 1.0);
            assert_eq!(*p1, 0.0);
        }
    }
}
