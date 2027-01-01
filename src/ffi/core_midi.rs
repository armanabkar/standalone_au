//! CoreMIDI C functions (client, input port, sources, packets).
//! Declarations only.

#![allow(non_camel_case_types)]

use super::*;
use std::ffi::c_void;

extern "C" {
    // CoreMIDI
    pub fn MIDIClientCreate(
        name: CFStringRef,
        notify_proc: Option<MIDINotifyProc>,
        notify_ref_con: *mut c_void,
        out_client: *mut MIDIClientRef,
    ) -> OSStatus;
    pub fn MIDIClientDispose(client: MIDIClientRef) -> OSStatus;
    pub fn MIDIInputPortCreate(
        client: MIDIClientRef,
        name: CFStringRef,
        read_proc: MIDIReadProc,
        ref_con: *mut c_void,
        out_port: *mut MIDIPortRef,
    ) -> OSStatus;
    pub fn MIDIPortDispose(port: MIDIPortRef) -> OSStatus;
    pub fn MIDIPortConnectSource(
        port: MIDIPortRef,
        endpoint: MIDIEndpointRef,
        conn_ref_con: *mut c_void,
    ) -> OSStatus;
    pub fn MIDIPortDisconnectSource(port: MIDIPortRef, endpoint: MIDIEndpointRef) -> OSStatus;
    pub fn MIDIGetNumberOfSources() -> i64;
    pub fn MIDIGetSource(index: i64) -> MIDIEndpointRef;
    pub fn MIDIObjectGetStringProperty(
        object: *const c_void,
        property_id: CFStringRef,
        out_string: *mut CFStringRef,
    ) -> OSStatus;
    pub fn MIDIObjectGetIntegerProperty(
        object: *const c_void,
        property_id: CFStringRef,
        out_value: *mut i64,
    ) -> OSStatus;
}

/// Mirrors the CoreMIDI `MIDIPacketNext` inline macro: advance to the
/// next packet in a `MIDIPacketList`, 4-byte aligned on ARM.
///
/// # Safety
///
/// `packet` must point into a valid `MIDIPacketList` with remaining
/// entries and a sane `length`.
pub unsafe fn midi_packet_next(packet: *const MIDIPacket) -> *mut MIDIPacket {
    let data_ptr = std::ptr::addr_of!((*packet).data) as usize;
    let next = data_ptr + (*packet).length as usize;
    let aligned = if cfg!(target_arch = "aarch64") || cfg!(target_arch = "arm") {
        (next + 3) & !3
    } else {
        next
    };
    aligned as *mut MIDIPacket
}
