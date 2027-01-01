//! CoreAudio AudioObject C functions (device enumeration and
//! properties). Declarations only.

#![allow(non_camel_case_types)]

use super::*;
use std::ffi::c_void;

extern "C" {
    // CoreAudio AudioObject
    pub fn AudioObjectGetPropertyDataSize(
        object_id: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        out_data_size: *mut u32,
    ) -> OSStatus;
    pub fn AudioObjectGetPropertyData(
        object_id: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        in_out_data_size: *mut u32,
        out_data: *mut c_void,
    ) -> OSStatus;
    pub fn AudioObjectSetPropertyData(
        object_id: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        data_size: u32,
        data: *const c_void,
    ) -> OSStatus;
    pub fn AudioHardwareCreateAggregateDevice(
        in_description: CFDictionaryRef,
        out_device: *mut AudioDeviceID,
    ) -> OSStatus;
    pub fn AudioHardwareDestroyAggregateDevice(in_device: AudioDeviceID) -> OSStatus;
}
