//! CoreFoundation C functions used by the host (strings, bundles,
//! dictionaries, property lists). Declarations only; the safe-ish
//! wrappers live in `super` (`ffi/mod.rs`).

#![allow(non_camel_case_types)]

use super::*;
use std::ffi::{c_char, c_void};

extern "C" {
    // CoreFoundation strings / types
    pub fn CFStringCreateWithCString(
        alloc: *const c_void,
        chars: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    pub fn CFStringGetLength(the_string: CFStringRef) -> i64;
    pub fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: i64,
        encoding: u32,
    ) -> bool;
    pub fn CFRelease(cf: *const c_void);
    pub fn CFGetTypeID(cf: *const c_void) -> usize;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    pub fn CFDictionaryCreateMutable(
        allocator: *const c_void,
        capacity: i64,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFMutableDictionaryRef;
    pub fn CFDictionarySetValue(
        the_dict: CFMutableDictionaryRef,
        key: *const c_void,
        value: *const c_void,
    );
    pub fn CFArrayCreateMutable(
        allocator: *const c_void,
        capacity: i64,
        callbacks: *const c_void,
    ) -> CFMutableArrayRef;
    pub fn CFArrayGetTypeID() -> usize;
    pub fn CFDictionaryGetTypeID() -> usize;
    pub fn CFArrayGetCount(the_array: CFArrayRef) -> i64;
    pub fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: i64) -> *const c_void;
    pub fn CFArrayAppendValue(the_array: CFMutableArrayRef, value: *const c_void);
    pub fn CFNumberGetTypeID() -> usize;
    pub fn CFNumberGetValue(number: *const c_void, the_type: i64, out_value: *mut c_void) -> bool;
    pub fn CFDataGetLength(the_data: CFDataRef) -> i64;
    pub fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
    pub fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: i64) -> CFDataRef;
    pub fn CFURLCreateFromFileSystemRepresentation(
        allocator: *const c_void,
        path: *const u8,
        path_length: usize,
        is_directory: bool,
    ) -> CFURLRef;
    pub fn CFURLGetFileSystemRepresentation(
        url: CFURLRef,
        resolve_against_base: bool,
        buffer: *mut u8,
        buffer_length: usize,
    ) -> bool;
    pub fn CFBundleCreate(allocator: *const c_void, bundle_url: CFURLRef) -> CFBundleRef;
    pub fn CFBundleCopyInfoDictionaryInDirectory(bundle_url: CFURLRef) -> CFDictionaryRef;
    pub fn CFBundleLoadExecutable(bundle: CFBundleRef) -> bool;
    pub fn CFBundleGetFunctionPointerForName(
        bundle: CFBundleRef,
        function_name: CFStringRef,
    ) -> *const c_void;
    pub fn CFPropertyListCreateWithData(
        allocator: *const c_void,
        data: CFDataRef,
        options: u64,
        format: *const u32,
        error: *mut *const c_void,
    ) -> CFPropertyListRef;
    pub static kCFBooleanTrue: CFBooleanRef;
    pub fn CFPropertyListCreateData(
        allocator: *const c_void,
        property_list: CFPropertyListRef,
        format: u32,
        options: u64,
        error: *mut *const c_void,
    ) -> CFDataRef;
}
