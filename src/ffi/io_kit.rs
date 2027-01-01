//! IOKit power-management assertions (idle-sleep prevention).
//! Declarations only; constants live in `super`.

#![allow(non_camel_case_types)]

use super::CFStringRef;

extern "C" {
    // IOKit power management
    pub fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        assertion_level: u32,
        assertion_name: CFStringRef,
        out_assertion_id: *mut u32,
    ) -> i32;
    pub fn IOPMAssertionRelease(assertion_id: u32) -> i32;
}
