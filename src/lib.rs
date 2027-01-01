//! standalone_au — a macOS standalone host for one bundled
//! AUv2 amp-sim plug-in. No DAW needed: the plug-in's editor is the
//! app's window, and CoreAudio runs a single HAL device through it.
//!
//! # Naming and layout conventions
//!
//! * One module per file, `snake_case` file names, `UpperCamelCase`
//!   types, `snake_case` functions, `SCREAMING_SNAKE_CASE` constants.
//!   Constants that mirror an SDK name keep a `K_` prefix
//!   (`K_AUDIO_UNIT_PROPERTY_CLASS_INFO` mirrors
//!   `kAudioUnitPropertyClassInfo`); our own constants do not.
//! * `ffi/` holds framework-by-framework C declarations (plus shared
//!   audio types in `ffi/mod.rs`). The `platform`-facing AppKit glue
//!   lives in the modules that own it, not in `ffi/`.
//! * Everything is main-thread except the two CoreAudio render
//!   callbacks and the CoreMIDI read/notify procs; see
//!   `audio_engine` for the exact rules.
//!
//! # Module map
//!
//! | Module | Responsibility |
//! | --- | --- |
//! | [`application`] | AppController (delegates, menus, lifecycle), main window |
//! | [`settings_window`] | Audio / MIDI Settings window |
//! | [`audio_engine`] | HAL device, render graph, MIDI, power assertion |
//! | [`plugin_host`] | The single bundled AU instance |
//! | [`bundled_audio_unit`] | Registering the in-bundle AU factory |
//! | [`editor_view`] | CocoaUI / AUViewController / generic editor views |
//! | [`mac_native_title_bar`] | Dark title bar + centred native title |
//! | [`persistence`] | `~/Library/<plug-in name>/` state files |
//! | [`app_config`] | Build-time plug-in name/version (generated) |
//! | [`ffi`] | Raw C FFI to CoreFoundation/AudioToolbox/CoreAudio/CoreMIDI/IOKit |

pub mod app_config;
pub mod application;
pub mod audio_engine;
pub mod bundled_audio_unit;
pub mod editor_view;
pub mod ffi;
pub mod mac_native_title_bar;
pub mod persistence;
pub mod plugin_host;
pub mod settings_window;

use std::ffi::c_void;

/// Entry point used by `main.rs`.
pub fn run() {
    application::run();
}

/// Called from the CoreMIDI notify proc (any thread) when MIDI
/// sources may have changed. Hops to the main thread, where the
/// application controller re-enumerates sources.
pub(crate) fn notify_midi_devices_changed(_ref_con: *mut c_void) {
    use objc2::{msg_send, sel};
    let Some(target) = application::controller_pointer() else {
        return;
    };
    let target_obj = target as *mut objc2::runtime::AnyObject;
    if target_obj.is_null() {
        return;
    }
    // SAFETY: target is the live AppController for the process
    // lifetime (retained by run()); performSelectorOnMainThread
    // retains its argument (nil here) until delivered.
    unsafe {
        let _: () = msg_send![
            target_obj,
            performSelectorOnMainThread: sel!(midiDevicesChanged:),
            withObject: std::ptr::null_mut::<objc2::runtime::AnyObject>(),
            waitUntilDone: false
        ];
    }
}
