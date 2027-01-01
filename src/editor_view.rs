//! Creation of the plug-in's editor NSView, in priority order:
//!
//! 1. `kAudioUnitProperty_RequestViewController` — the
//!    AUViewController path: hand the plug-in a block and embed the
//!    view it vends. The block hops to the main thread; delivery is
//!    handled by `AppController::auViewControllerReady:`. This is the
//!    modern panel the plug-in prefers (and what JUCE ends up using,
//!    even though it queries CocoaUI first).
//! 2. `kAudioUnitProperty_CocoaUI` — the classic AUv2 path: the
//!    property names a view-factory class in a bundle; the factory
//!    (conforming to `AUCocoaUIBase`) vends the view through
//!    `uiViewForAudioUnit:withSize:`.
//! 3. `AUGenericView` — CoreAudioKit's generic parameter editor as a
//!    last resort, so an editor-less plug-in still shows controls.
//!
//! Ownership note: plug-in factories return autoreleased views.
//! Every raw view pointer is therefore `objc_retain`ed before being
//! wrapped in a `Retained<NSView>`, so dropping our reference can
//! never double-release the plug-in's return value.

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol};
use objc2::{msg_send, sel};
use objc2_app_kit::NSView;
use objc2_foundation::{NSBundle, NSSize, NSString};

use crate::ffi::*;

/// Wrap a raw (possibly autoreleased) NSView pointer in a Retained,
/// taking our own owning reference.
fn retain_view(raw: *mut c_void) -> Option<Retained<NSView>> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: raw is a live object pointer from the plug-in.
    let retained = unsafe { objc_retain(raw) };
    // SAFETY: retained holds a fresh owning reference (or is the
    // same pointer for immortal objects).
    Some(unsafe { Retained::from_raw(retained as *mut NSView) }.expect("retained non-null view"))
}

/// Path of a CFURL via its file-system representation (already
/// percent-decoded — no separate unescape pass needed, unlike
/// older URL-copy APIs).
fn path_from_cf_url(url: CFURLRef) -> Option<String> {
    if url.is_null() {
        return None;
    }
    let mut buf = vec![0u8; 4096];
    // SAFETY: url valid; buf is writable scratch.
    let ok = unsafe { CFURLGetFileSystemRepresentation(url, false, buf.as_mut_ptr(), buf.len()) };
    if !ok {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..nul]).into_owned())
}

/// Try the CocoaUI path. Returns the editor view sized by the
/// factory from a 100x100 probe, then adopt the returned view's
/// frame as the editor size.
pub fn cocoa_ui_view(unit: AudioUnitRef) -> Option<Retained<NSView>> {
    if unit.is_null() {
        return None;
    }
    let data = get_property_data(
        unit,
        K_AUDIO_UNIT_PROPERTY_COCOA_UI,
        K_AUDIO_UNIT_SCOPE_GLOBAL,
        0,
    )?;
    if data.len() < std::mem::size_of::<usize>() {
        return None;
    }
    // AudioUnitCocoaViewInfo: CFURLRef location followed by one or
    // more CFStringRef class names. The host owns the returned +1
    // references, so release every one of them after copying out the
    // values we need.
    struct ViewInfo {
        url: CFURLRef,
        classes: Vec<CFStringRef>,
    }
    impl Drop for ViewInfo {
        fn drop(&mut self) {
            // SAFETY: each pointer was returned +1 by AudioUnitGetProperty.
            unsafe {
                for class in self.classes.drain(..) {
                    if !class.is_null() {
                        CFRelease(class);
                    }
                }
                if !self.url.is_null() {
                    CFRelease(self.url);
                }
            }
        }
    }
    let ptr_size = std::mem::size_of::<usize>();
    if data.len() < 2 * ptr_size {
        return None;
    }
    let read_ptr = |offset: usize| -> *const c_void {
        let mut ptr: *const c_void = std::ptr::null();
        // SAFETY: offset+ptr_size <= data.len() (checked by callers).
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().add(offset),
                &mut ptr as *mut _ as *mut u8,
                ptr_size,
            );
        }
        ptr
    };
    let class_count = (data.len() - ptr_size) / ptr_size;
    let info = ViewInfo {
        url: read_ptr(0) as CFURLRef,
        classes: (0..class_count)
            .map(|i| read_ptr(ptr_size + i * ptr_size) as CFStringRef)
            .collect(),
    };
    let bundle_path = path_from_cf_url(info.url)?;
    let class_name_cf = info.classes.first().copied()?;
    if class_name_cf.is_null() || !cf_is_string(class_name_cf) {
        return None;
    }
    let class_name = string_from_cf(class_name_cf);
    drop(info);

    let bundle_path_ns = NSString::from_str(&bundle_path);
    let bundle = NSBundle::bundleWithPath(&bundle_path_ns)?;
    let class_name_ns = NSString::from_str(&class_name);
    let view_class: &'static AnyClass = bundle.classNamed(&class_name_ns)?;

    // Must conform to AUCocoaUIBase and respond to both factory
    // selectors.
    let protocol = AnyProtocol::get(c"AUCocoaUIBase")?;
    // SAFETY: conformsToProtocol/instancesRespondToSelector are
    // NSObject/Class methods with these exact signatures.
    let conforms: bool = unsafe { msg_send![view_class, conformsToProtocol: protocol] };
    if !conforms {
        return None;
    }
    let has_interface_version: bool =
        unsafe { msg_send![view_class, instancesRespondToSelector: sel!(interfaceVersion)] };
    let has_ui_view: bool = unsafe {
        msg_send![view_class, instancesRespondToSelector: sel!(uiViewForAudioUnit:withSize:)]
    };
    if !has_interface_version || !has_ui_view {
        return None;
    }

    // factory = [[viewClass alloc] init]
    let allocated: *mut AnyObject = unsafe { msg_send![view_class, alloc] };
    if allocated.is_null() {
        return None;
    }
    // SAFETY: allocated is a live (+1) object.
    let allocated_ref: &AnyObject = unsafe { &*allocated };
    let factory_raw: *mut AnyObject = unsafe { msg_send![allocated_ref, init] };
    if factory_raw.is_null() {
        // SAFETY: allocated is still a live +1 object.
        unsafe { objc_release(allocated as *mut c_void) };
        return None;
    }
    let factory: Retained<AnyObject> =
        unsafe { Retained::from_raw(factory_raw).expect("non-null factory") };

    // pluginView = [factory uiViewForAudioUnit:unit withSize:100x100]
    let raw: *mut c_void = unsafe {
        msg_send![
            &*factory,
            uiViewForAudioUnit: unit as *mut AnyObject,
            withSize: NSSize::new(100.0, 100.0)
        ]
    };
    retain_view(raw)
}

/// Register a view-controller request block with the plug-in.
/// `target` is the AppController object pointer; the block hops to
/// the main thread and calls `auViewControllerReady:` on it when
/// the plug-in vends its controller. Returns true when the plug-in
/// accepted the property.
pub fn request_view_controller(unit: AudioUnitRef, target: usize) -> bool {
    if unit.is_null() {
        return false;
    }
    let block = make_view_controller_block(target);
    // Property data is a pointer to the block object.
    let status = set_property(
        unit,
        K_AUDIO_UNIT_PROPERTY_REQUEST_VIEW_CONTROLLER,
        K_AUDIO_UNIT_SCOPE_GLOBAL,
        0,
        &block as *const *mut c_void as *const c_void,
        std::mem::size_of::<*mut c_void>() as u32,
    );
    status_is_ok(status)
}

/// Extract (view, preferred size) from an AUViewController object
/// pointer delivered to the main thread. Caller runs on the main
/// thread.
pub fn view_and_size_from_view_controller(
    controller: *mut c_void,
) -> Option<(Retained<NSView>, NSSize)> {
    if controller.is_null() {
        return None;
    }
    let controller_obj = controller as *mut AnyObject;
    // SAFETY: controller is an AUViewControllerBase (NSViewController).
    let raw_view: *mut c_void = unsafe { msg_send![controller_obj, view] };
    let view = retain_view(raw_view)?;
    // preferredContentSize may be zero on some controllers; the
    // view frame is the fallback.
    let preferred: NSSize = unsafe { msg_send![controller_obj, preferredContentSize] };
    let size = if preferred.width <= 0.0 || preferred.height <= 0.0 {
        view.frame().size
    } else {
        preferred
    };
    let size = NSSize::new(size.width.max(20.0), size.height.max(20.0));
    Some((view, size))
}

/// `AUGenericView` fallback (CoreAudioKit). Returns None on systems
/// where the class is unavailable.
pub fn generic_view(unit: AudioUnitRef) -> Option<Retained<NSView>> {
    if unit.is_null() {
        return None;
    }
    let class_name = std::ffi::CString::new("AUGenericView").ok()?;
    // SAFETY: NUL-terminated class name.
    let class_ptr = unsafe { objc_getClass(class_name.as_ptr()) };
    if class_ptr.is_null() {
        return None;
    }
    let class = class_ptr as *mut AnyClass;
    // SAFETY: class_ptr is a live Class from objc_getClass.
    let allocated: *mut AnyObject = unsafe { msg_send![class, alloc] };
    if allocated.is_null() {
        return None;
    }
    let raw: *mut c_void =
        unsafe { msg_send![allocated, initWithAudioUnit: unit as *mut AnyObject] };
    if raw.is_null() {
        // SAFETY: allocated is still a live +1 object.
        unsafe { objc_release(allocated as *mut c_void) };
        return None;
    }
    // SAFETY: initWithAudioUnit: is an init method and returns an
    // owned (+1) reference, so wrap it directly without an extra retain.
    Some(unsafe { Retained::from_raw(raw as *mut NSView) }.expect("non-null generic view"))
}

/// Frame size of a view, for adopting the editor's exact size as
/// the window size.
pub fn view_size(view: &NSView) -> NSSize {
    let frame = view.frame();
    NSSize::new(frame.size.width.max(1.0), frame.size.height.max(1.0))
}
