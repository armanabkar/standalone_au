//! AudioToolbox C functions: AudioComponent registration/instantiation,
//! AudioUnit properties/rendering, the HAL output unit lifecycle and
//! MusicDevice MIDI events. Declarations only.

#![allow(non_camel_case_types)]

use super::*;
use std::ffi::c_void;

extern "C" {
    // AudioComponent / AudioUnit
    pub fn AudioComponentRegister(
        desc: *const AudioComponentDescription,
        name: CFStringRef,
        version: u32,
        factory: *const c_void,
    ) -> AudioComponentRef;
    pub fn AudioComponentFindNext(
        component: AudioComponentRef,
        desc: *const AudioComponentDescription,
    ) -> AudioComponentRef;
    pub fn AudioComponentInstanceNew(
        component: AudioComponentRef,
        instance: *mut AudioUnitRef,
    ) -> OSStatus;
    pub fn AudioComponentInstanceDispose(instance: AudioUnitRef) -> OSStatus;
    pub fn AudioUnitGetProperty(
        unit: AudioUnitRef,
        property_id: u32,
        scope: u32,
        element: u32,
        data: *mut c_void,
        out_data_size: *mut u32,
    ) -> OSStatus;
    pub fn AudioUnitSetProperty(
        unit: AudioUnitRef,
        property_id: u32,
        scope: u32,
        element: u32,
        data: *const c_void,
        data_size: u32,
    ) -> OSStatus;
    pub fn AudioUnitGetPropertyInfo(
        unit: AudioUnitRef,
        property_id: u32,
        scope: u32,
        element: u32,
        out_data_size: *mut u32,
        out_writable: *mut bool,
    ) -> OSStatus;
    pub fn AudioUnitInitialize(unit: AudioUnitRef) -> OSStatus;
    pub fn AudioUnitUninitialize(unit: AudioUnitRef) -> OSStatus;
    pub fn AudioUnitReset(unit: AudioUnitRef, scope: u32, element: u32) -> OSStatus;
    pub fn AudioUnitRender(
        unit: AudioUnitRef,
        flags: *mut u32,
        timestamp: *const AudioTimeStamp,
        bus: u32,
        frames: u32,
        data: *mut AudioBufferList,
    ) -> OSStatus;
    pub fn AudioOutputUnitStart(unit: AudioUnitRef) -> OSStatus;
    pub fn AudioOutputUnitStop(unit: AudioUnitRef) -> OSStatus;

    // MusicDevice MIDI (AudioToolbox)
    pub fn MusicDeviceMIDIEvent(
        unit: AudioUnitRef,
        status: u8,
        data1: u8,
        data2: u8,
        offset_frame: u32,
    ) -> OSStatus;
    pub fn MusicDeviceSysEx(unit: AudioUnitRef, data: *const u8, length: u32) -> OSStatus;
}
