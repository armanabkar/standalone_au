//! Objective-C runtime functions needed around plug-in views that
//! `objc2` cannot express directly (raw retain/release of plug-in views,
//! runtime class lookup), plus the global block used for
//! `kAudioUnitProperty_RequestViewController`.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

extern "C" {
    // libobjc (for plug-in view interop)
    pub fn objc_retain(obj: *mut c_void) -> *mut c_void;
    pub fn objc_release(obj: *mut c_void);
    pub fn objc_getClass(name: *const c_char) -> *mut c_void;

    /// libclosure's global-block class. See `ViewControllerBlock`.
    static _NSConcreteGlobalBlock: c_void;
}

// ---------------------------------------------------------------------
// Global ObjC block for kAudioUnitProperty_RequestViewController
// ---------------------------------------------------------------------
//
// AUv2 plug-ins that ship an AUViewController-based editor expect the
// host to hand them a block `void (^)(AUViewControllerBase*)` via that
// property. `block2` could express this, but the block is tiny and
// captures nothing (the AppController pointer lives in a process-global
// atomic), so a literal C block layout in static storage is enough and
// keeps the dependency surface small. Using `_NSConcreteGlobalBlock`
// means `_Block_copy` returns the same block and `_Block_release` is a
// no-op: no heap allocation and no leak.

/// `BLOCK_IS_GLOBAL` from libclosure's `Block_private.h`.
const BLOCK_IS_GLOBAL: u32 = 1 << 28;

type ViewControllerInvoke = unsafe extern "C" fn(*const ViewControllerBlock, *mut c_void);

#[repr(C)]
struct BlockDescriptor {
    reserved: u64,
    size: u64,
}

#[repr(C)]
struct ViewControllerBlock {
    isa: usize,
    flags: u32,
    reserved: u32,
    invoke: ViewControllerInvoke,
    descriptor: usize,
}

static VIEW_CONTROLLER_TARGET: AtomicUsize = AtomicUsize::new(0);

static VIEW_CONTROLLER_BLOCK_DESCRIPTOR: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: std::mem::size_of::<ViewControllerBlock>() as u64,
};

static VIEW_CONTROLLER_BLOCK: OnceLock<ViewControllerBlock> = OnceLock::new();

unsafe extern "C" fn view_controller_block_invoke(
    _block: *const ViewControllerBlock,
    controller: *mut c_void,
) {
    if controller.is_null() {
        return;
    }
    let target = VIEW_CONTROLLER_TARGET.load(Ordering::Acquire) as *mut objc2::runtime::AnyObject;
    if target.is_null() {
        return;
    }
    // The plug-in may call us on any thread. Retain the controller and
    // hop to the main thread; `performSelectorOnMainThread:` retains
    // its argument until delivery, so our own retain can be released
    // right after scheduling (no autorelease pool needed on this thread).
    let retained = objc_retain(controller);
    let _: () = objc2::msg_send![
        target,
        performSelectorOnMainThread: objc2::sel!(auViewControllerReady:),
        withObject: retained as *mut objc2::runtime::AnyObject,
        waitUntilDone: false
    ];
    objc_release(retained);
}

/// Return the process-global block targeting `target` (an AppController
/// object pointer). Pass `&ptr` as the property data for
/// `kAudioUnitProperty_RequestViewController`.
pub fn make_view_controller_block(target: usize) -> *mut c_void {
    VIEW_CONTROLLER_TARGET.store(target, Ordering::Release);
    let block = VIEW_CONTROLLER_BLOCK.get_or_init(|| ViewControllerBlock {
        // SAFETY: _NSConcreteGlobalBlock is the canonical global-block isa.
        isa: unsafe { &_NSConcreteGlobalBlock as *const c_void as usize },
        flags: BLOCK_IS_GLOBAL,
        reserved: 0,
        invoke: view_controller_block_invoke,
        descriptor: &VIEW_CONTROLLER_BLOCK_DESCRIPTOR as *const BlockDescriptor as usize,
    });
    block as *const ViewControllerBlock as *mut c_void
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_controller_block_is_a_copyable_global_block() {
        extern "C" {
            fn _Block_copy(block: *const c_void) -> *const c_void;
            fn _Block_release(block: *const c_void);
        }

        let ptr = make_view_controller_block(0);
        assert!(!ptr.is_null());
        // SAFETY: ptr is our static block. libclosure treats a global
        // block as immortal: copy returns the same pointer and release
        // is a no-op.
        unsafe {
            assert_eq!(_Block_copy(ptr), ptr);
            _Block_release(ptr);
            let block = &*(ptr as *const ViewControllerBlock);
            assert_ne!(block.flags & BLOCK_IS_GLOBAL, 0);
            // Null controller must be ignored.
            view_controller_block_invoke(block, std::ptr::null_mut());
        }
    }
}
