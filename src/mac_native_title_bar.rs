//! Dark native title bar with a centred title.
//!
//! There is no public API for the native title field, and its text
//! is the only reliable identifier (AppKit sets it from
//! `window.title`), so the theme frame's subtree is searched
//! depth-first for a text field with that text. AppKit lays the
//! title out with autoresizing-mask constraints pinning it next to
//! the traffic lights; replacing those with centring constraints
//! lets AppKit's own layout keep the native title centred.
//!
//! The app calls this again from `windowDidBecomeKey:` (the
//! titlebar is populated by then, even if it was not when the
//! window was first shown), which needs no async retry because
//! centring is idempotent.

use std::ffi::c_void;

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameDarkAqua, NSLayoutAttribute, NSLayoutConstraint, NSTextField,
    NSView, NSWindow,
};
use objc2_foundation::{NSArray, NSString};

use crate::ffi::objc_retain;

/// Apply dark appearance and centre the native title.
/// Call on the main thread, after the window is visible.
pub fn apply_mac_native_title_bar_style(window: &NSWindow) {
    // SAFETY: NSAppearanceNameDarkAqua is a valid static name.
    let dark_name = unsafe { NSAppearanceNameDarkAqua };
    if let Some(dark) = NSAppearance::appearanceNamed(dark_name) {
        // SAFETY: setAppearance: is the NSAppearanceCustomizing
        // setter present on both NSWindow and NSView.
        unsafe {
            let _: () = msg_send![window, setAppearance: Some(&*dark)];
            if let Some(content) = window.contentView() {
                let _: () = msg_send![&*content, setAppearance: Some(&*dark)];
            }
        }
    }

    let Some(theme_frame) = window
        .contentView()
        .and_then(|content| unsafe { content.superview() })
    else {
        return;
    };
    let title = window.title();
    let Some(text_field_class) = AnyClass::get(c"NSTextField") else {
        return;
    };
    if let Some(field) = find_title_field(&theme_frame, &title, text_field_class) {
        centre_title_field(&field);
    }
    // No dispatch_async retry (see module docs): the caller
    // re-invokes this on windowDidBecomeKey:.
}

fn find_title_field(
    view: &NSView,
    title: &NSString,
    text_field_class: &'static AnyClass,
) -> Option<Retained<NSTextField>> {
    if is_title_text_field(view, title, text_field_class) {
        // SAFETY: isKindOfClass NSTextField checked just above;
        // retain the same object as the subclass type.
        // SAFETY: view is a live NSView.
        let raw = unsafe { objc_retain(view as *const NSView as *mut c_void) };
        return Some(
            unsafe { Retained::from_raw(raw as *mut NSTextField) }.expect("retained title field"),
        );
    }
    let subviews = view.subviews();
    for i in 0..subviews.count() {
        let subview = subviews.objectAtIndex(i);
        if let Some(found) = find_title_field(&subview, title, text_field_class) {
            return Some(found);
        }
    }
    None
}

fn is_title_text_field(
    view: &NSView,
    title: &NSString,
    text_field_class: &'static AnyClass,
) -> bool {
    // SAFETY: isKindOfClass: with a Class argument.
    let is_text_field: bool = unsafe { msg_send![view, isKindOfClass: text_field_class] };
    if !is_text_field {
        return false;
    }
    // SAFETY: stringValue on an NSTextField returns an (autoreleased)
    // NSString. Keep it raw — we only compare, never own it.
    let value: *mut AnyObject = unsafe { msg_send![view, stringValue] };
    if value.is_null() {
        return false;
    }
    // SAFETY: isEqualToString: with an NSString argument.
    unsafe { msg_send![value, isEqualToString: title] }
}

fn centre_title_field(title_field: &NSTextField) {
    let Some(titlebar_view) = (unsafe { title_field.superview() }) else {
        return;
    };

    let constraints = titlebar_view.constraints();

    // Idempotence: if already centred by an earlier call, activating
    // the constraints again would add conflicting duplicates.
    for constraint in constraints.iter() {
        // SAFETY: firstItem/secondItem are plain getters here.
        let first_is_field = unsafe { constraint.firstItem() }
            .map(|item| same_object(&item, title_field))
            .unwrap_or(false);
        let second_is_titlebar = unsafe { constraint.secondItem() }
            .map(|item| same_object(&item, &titlebar_view))
            .unwrap_or(false);
        if first_is_field
            && constraint.firstAttribute() == NSLayoutAttribute::CenterX
            && second_is_titlebar
        {
            return;
        }
    }

    // Deactivate every constraint touching the title field (AppKit's
    // autoresizing-mask constraints pin it beside the traffic lights).
    let mut old: Vec<Retained<NSLayoutConstraint>> = Vec::new();
    for constraint in constraints.iter() {
        let touches = unsafe { constraint.firstItem() }
            .map(|item| same_object(&item, title_field))
            .unwrap_or(false)
            || unsafe { constraint.secondItem() }
                .map(|item| same_object(&item, title_field))
                .unwrap_or(false);
        if touches {
            old.push(constraint.clone());
        }
    }
    if !old.is_empty() {
        let old_array = NSArray::from_retained_slice(&old);
        NSLayoutConstraint::deactivateConstraints(&old_array);
    }

    title_field.setTranslatesAutoresizingMaskIntoConstraints(false);

    // The -140 width cap keeps the centred title clear of the
    // traffic lights on the left and the window buttons on the right.
    let new_constraints = vec![
        title_field
            .centerXAnchor()
            .constraintEqualToAnchor(&titlebar_view.centerXAnchor()),
        title_field
            .centerYAnchor()
            .constraintEqualToAnchor(&titlebar_view.centerYAnchor()),
        title_field
            .widthAnchor()
            .constraintLessThanOrEqualToAnchor_constant(
                titlebar_view.widthAnchor().as_ref(),
                -140.0,
            ),
    ];
    let new_array = NSArray::from_retained_slice(&new_constraints);
    NSLayoutConstraint::activateConstraints(&new_array);
}

/// Pointer identity for constraint endpoint comparison.
fn same_object(item: &AnyObject, other: &AnyObject) -> bool {
    std::ptr::eq(item as *const AnyObject, other as *const AnyObject)
}
