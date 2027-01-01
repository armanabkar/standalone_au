//! Application controller, main window, menu and lifecycle.
//!
//! The main window is non-resizable and sized exactly to the
//! plug-in editor; it is only shown once the editor exists. All
//! app commands live in the native application menu (the menu
//! bearing the app name). State keeps the load-bearing teardown
//! order: engine stopped → device state saved → plug-in state
//! saved → processor detached → editor dropped → plug-in disposed.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSColor, NSColorSpace, NSEventModifierFlags,
    NSMenu, NSMenuItem, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSDate, NSDefaultRunLoopMode, NSNotification, NSObject, NSObjectProtocol,
    NSPoint, NSRect, NSRunLoop, NSSize, NSString,
};

use crate::app_config::PLUGIN_NAME;
use crate::audio_engine::{AudioDeviceInfo, AudioEngine, MidiSource};
use crate::bundled_audio_unit;
use crate::editor_view;
use crate::mac_native_title_bar;
use crate::persistence::{self, DeviceState};
use crate::plugin_host::PluginHost;
use crate::settings_window;

pub(crate) const FALLBACK_WIDTH: f64 = 1100.0;
pub(crate) const FALLBACK_HEIGHT: f64 = 700.0;

static CONTROLLER_POINTER: OnceLock<usize> = OnceLock::new();

pub(crate) fn controller_pointer() -> Option<usize> {
    CONTROLLER_POINTER.get().copied()
}

/// Everything the window/controller owns. Field drop order is
/// deliberate: windows and the editor go first, then the engine
/// (stops its HAL), then the plug-in host. `shutdown()` runs the
/// same sequence explicitly on quit.
pub struct AppState {
    pub plugin_name: String,
    pub device_state: DeviceState,
    pub settings_window: Option<Retained<NSWindow>>,
    pub main_window: Option<Retained<NSWindow>>,
    pub editor_view: Option<Retained<NSView>>,
    pub engine: AudioEngine,
    pub plugin: PluginHost,
    shutdown_done: bool,
}

#[derive(Default)]
pub(crate) struct AppControllerIvars {
    pub state: RefCell<Option<AppState>>,
    pub vc_view_arrived: Cell<bool>,
    pub settings_devices: RefCell<Vec<AudioDeviceInfo>>,
    pub settings_output_popup: RefCell<Option<Retained<objc2_app_kit::NSPopUpButton>>>,
    pub settings_input_popup: RefCell<Option<Retained<objc2_app_kit::NSPopUpButton>>>,
    pub settings_inputs_popup: RefCell<Option<Retained<objc2_app_kit::NSPopUpButton>>>,
    pub settings_rate_popup: RefCell<Option<Retained<objc2_app_kit::NSPopUpButton>>>,
    pub settings_buffer_popup: RefCell<Option<Retained<objc2_app_kit::NSPopUpButton>>>,
    pub settings_midi_doc: RefCell<Option<Retained<NSView>>>,
    pub settings_midi_buttons: RefCell<Vec<Retained<objc2_app_kit::NSButton>>>,
    pub settings_midi_sources: RefCell<Vec<MidiSource>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = AppControllerIvars]
    pub(crate) struct AppController;

    unsafe impl NSObjectProtocol for AppController {}

    unsafe impl NSApplicationDelegate for AppController {
        #[unsafe(method(applicationShouldTerminate:))]
        #[allow(non_snake_case)]
        fn applicationShouldTerminate(
            &self,
            _sender: &NSApplication,
        ) -> NSApplicationTerminateReply {
            do_shutdown(self);
            NSApplicationTerminateReply::TerminateNow
        }
    }

    unsafe impl NSWindowDelegate for AppController {
        #[unsafe(method(windowShouldClose:))]
        #[allow(non_snake_case)]
        fn windowShouldClose(&self, sender: &NSWindow) -> bool {
            let is_main = is_main_window(self, sender);
            if is_main {
                request_quit();
                false
            } else {
                true
            }
        }

        #[unsafe(method(windowDidBecomeKey:))]
        #[allow(non_snake_case)]
        fn windowDidBecomeKey(&self, notification: &NSNotification) {
            // SAFETY: object() returns the notification's object.
            let object = notification.object();
            let window_ptr = match (&object, self.ivars().state.borrow().as_ref()) {
                (Some(obj), Some(state)) => state
                    .main_window
                    .as_ref()
                    .filter(|window| {
                        std::ptr::eq(
                            Retained::as_ptr(obj) as *const std::ffi::c_void,
                            Retained::as_ptr(*window) as *const std::ffi::c_void,
                        )
                    })
                    .map(|window| Retained::as_ptr(window) as *mut NSWindow),
                _ => None,
            };
            if let Some(window) = window_ptr {
                // SAFETY: window is owned by AppState for the call.
                let window_ref = unsafe { &*window };
                mac_native_title_bar::apply_mac_native_title_bar_style(window_ref);
            }
        }
    }

    impl AppController {
        #[unsafe(method(aboutRequested:))]
        fn about_requested(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().expect("aboutRequested on main thread");
            let (name, version) = self
                .ivars()
                .state
                .borrow()
                .as_ref()
                .map(|s| (s.plugin_name.clone(), crate::app_config::VERSION.to_string()))
                .unwrap_or_else(|| (PLUGIN_NAME.to_string(), String::new()));
            let alert = objc2_app_kit::NSAlert::new(mtm);
            alert.setMessageText(&NSString::from_str(&name));
            alert.setInformativeText(&NSString::from_str(&format!(
                "{version}"
            )));
            alert.setAlertStyle(objc2_app_kit::NSAlertStyle::Informational);
            alert.addButtonWithTitle(&NSString::from_str("OK"));
            alert.runModal();
        }

        #[unsafe(method(quitRequested:))]
        fn quit_requested(&self, _sender: Option<&AnyObject>) {
            request_quit();
        }

        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().expect("openSettings on main thread");
            settings_window::show_settings_window(self, mtm);
        }

        #[unsafe(method(deviceChanged:))]
        fn device_changed(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().expect("deviceChanged on main thread");
            settings_window::apply_popup_config(self, mtm);
        }

        #[unsafe(method(sampleRateChanged:))]
        fn sample_rate_changed(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().expect("sampleRateChanged on main thread");
            settings_window::apply_popup_config(self, mtm);
        }

        #[unsafe(method(bufferSizeChanged:))]
        fn buffer_size_changed(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().expect("bufferSizeChanged on main thread");
            settings_window::apply_popup_config(self, mtm);
        }

        #[unsafe(method(inputIndexChanged:))]
        fn input_index_changed(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().expect("inputIndexChanged on main thread");
            settings_window::apply_popup_config(self, mtm);
        }

        #[unsafe(method(midiToggled:))]
        fn midi_toggled(&self, sender: Option<&AnyObject>) {
            settings_window::midi_toggled(self, sender);
        }

        #[unsafe(method(closeSettings:))]
        fn close_settings(&self, _sender: Option<&AnyObject>) {
            settings_window::close_settings_window(self);
        }

        #[unsafe(method(midiDevicesChanged:))]
        fn midi_devices_changed(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().expect("midiDevicesChanged on main thread");
            crate::application::on_midi_devices_changed(self, mtm);
        }

        #[unsafe(method(auViewControllerReady:))]
        fn au_view_controller_ready(&self, sender: Option<&AnyObject>) {
            crate::application::on_au_view_controller_ready(self, sender);
        }
    }
);

impl AppController {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(AppControllerIvars::default());
        // SAFETY: NSObject::init signature is correct.
        unsafe { msg_send![super(this), init] }
    }

    pub(crate) fn object_pointer(&self) -> *mut AnyObject {
        self as *const AppController as *mut AnyObject
    }
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("main must be the main thread");
    // AppKit/Foundation startup and teardown can create autoreleased
    // objects; Rust has no implicit @autoreleasepool, so drain them
    // explicitly around setup and after the run loop exits.
    let (app, controller) = objc2::rc::autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

        let controller = AppController::new(mtm);
        let _ = CONTROLLER_POINTER.set(Retained::as_ptr(&controller) as usize);
        app.setDelegate(Some(ProtocolObject::from_ref(&*controller)));

        startup(&controller, mtm);

        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        (app, controller)
    });

    app.run();

    objc2::rc::autoreleasepool(|_| {
        // Release our AppKit objects after the run loop has exited.
        drop(controller);
        drop(app);
    });
}

// ---------------------------------------------------------------------
// State access helpers
// ---------------------------------------------------------------------

/// Run `f` with the AppState taken out of its RefCell. No RefCell
/// borrow is held while `f` runs, so AppKit delegate callbacks and
/// nested runloops triggered during `f` see an empty slot instead of
/// panicking with "RefCell already mutably borrowed".
pub(crate) fn with_state<R>(
    controller: &AppController,
    f: impl FnOnce(&mut AppState) -> R,
) -> Option<R> {
    struct StateSlot<'a> {
        slot: &'a RefCell<Option<AppState>>,
        state: Option<AppState>,
    }
    impl Drop for StateSlot<'_> {
        fn drop(&mut self) {
            *self.slot.borrow_mut() = self.state.take();
        }
    }
    let mut slot = {
        let mut guard = controller.ivars().state.borrow_mut();
        StateSlot {
            slot: &controller.ivars().state,
            state: guard.take(),
        }
    };
    let state = slot.state.as_mut()?;
    Some(f(state))
}

fn is_main_window(controller: &AppController, window: &NSWindow) -> bool {
    let state = controller.ivars().state.borrow();
    match state.as_ref().and_then(|s| s.main_window.as_ref()) {
        Some(main) => std::ptr::eq(
            Retained::as_ptr(main) as *const NSWindow,
            window as *const NSWindow,
        ),
        None => false,
    }
}

fn on_midi_devices_changed(controller: &AppController, mtm: MainThreadMarker) {
    let settings_open = with_state(controller, |state| {
        state.engine.refresh_midi_sources();
        state
            .settings_window
            .as_ref()
            .map(|w| w.isVisible())
            .unwrap_or(false)
    })
    .unwrap_or(false);
    if settings_open {
        settings_window::refresh_settings_window(controller, mtm);
    }
}

fn on_au_view_controller_ready(controller: &AppController, sender: Option<&AnyObject>) {
    let Some(sender) = sender else { return };
    let raw = sender as *const AnyObject as *mut std::ffi::c_void;
    let Some((view, size)) = editor_view::view_and_size_from_view_controller(raw) else {
        return;
    };
    controller.ivars().vc_view_arrived.set(true);
    with_state(controller, |state| {
        state.editor_view = Some(view.clone());
        if let Some(window) = state.main_window.as_ref() {
            embed_editor_view(window, &view);
            window.setContentSize(size);
        }
    });
}

fn embed_editor_view(window: &NSWindow, view: &NSView) {
    let mtm = MainThreadMarker::new().expect("embedding the editor on the main thread");
    let frame = window
        .contentView()
        .map(|content| content.frame())
        .unwrap_or_else(|| NSRect::new(NSPoint::new(0.0, 0.0), view.frame().size));
    let wrapper = NSView::initWithFrame(NSView::alloc(mtm), frame);
    let mask = objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
        | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable;
    wrapper.setAutoresizingMask(mask);
    view.setFrame(frame);
    view.setAutoresizingMask(mask);
    wrapper.addSubview(view);
    window.setContentView(Some(&wrapper));
}

// ---------------------------------------------------------------------
// Startup
// ---------------------------------------------------------------------

fn startup(controller: &AppController, mtm: MainThreadMarker) {
    let component = find_bundled_component();
    let plugin_name = component
        .as_deref()
        .and_then(bundled_audio_unit::component_display_name)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| PLUGIN_NAME.to_string());

    let device_state = persistence::DeviceState::load(&plugin_name);
    let mut engine = AudioEngine::new();
    let (rate, buffer_frames) = match engine.open_device(&device_state) {
        Ok((rate, frames)) => (rate, frames as i32),
        Err(error) => {
            show_error(
                &plugin_name,
                &format!("Could not open the audio device:\n\n{error}"),
                mtm,
            );
            (engine.sample_rate(), engine.block_size())
        }
    };

    build_main_menu(controller, mtm, &plugin_name);

    let state = AppState {
        plugin_name: plugin_name.clone(),
        device_state,
        settings_window: None,
        main_window: None,
        editor_view: None,
        engine,
        plugin: PluginHost::new(),
        shutdown_done: false,
    };
    controller.ivars().state.replace(Some(state));

    let mut editor: Option<Retained<NSView>> = None;

    match component {
        None => {
            show_error(
                &plugin_name,
                &format!(
                    "{plugin_name} AU was not found.\n\n\
                     The app bundle is missing its bundled plug-in component. \
                     Rebuild or reinstall the app."
                ),
                mtm,
            );
        }
        Some(path) => {
            let load_error = with_state(controller, |s| {
                let name = s.plugin_name.clone();
                s.plugin.load(&path, rate, buffer_frames, &name)
            })
            .unwrap_or_else(|| Err("application state unavailable".into()));
            match load_error {
                Err(error) => show_error(&plugin_name, &error, mtm),
                Ok(()) => {
                    // Restore state before preparing: no callback lock
                    // needed (not attached yet, audio thread silent).
                    let saved = persistence::load_plugin_state(&plugin_name);
                    if !saved.is_empty() && saved.len() <= i32::MAX as usize {
                        with_state(controller, |s| s.plugin.set_state(&saved));
                    }

                    // Prepare before any editor exists, so the amp is
                    // audible even if the plug-in has no view.
                    let prepare_error = with_state(controller, |s| {
                        let callback = AudioEngine::plugin_input_callback();
                        let ref_con = s.engine.render_state_ptr();
                        s.plugin.prepare(rate, buffer_frames, callback, ref_con)
                    })
                    .unwrap_or_else(|| Err("application state unavailable".into()));

                    match prepare_error {
                        Err(error) => show_error(&plugin_name, &error, mtm),
                        Ok(()) => {
                            let start_error = with_state(controller, |s| {
                                if !s.engine.has_open_device() {
                                    return None;
                                }
                                s.engine
                                    .attach_plugin(s.plugin.unit(), s.plugin.output_channels());
                                match s.engine.start() {
                                    Ok(()) => {
                                        let name = s.plugin_name.clone();
                                        s.engine.acquire_power_assertion(&name);
                                        None
                                    }
                                    Err(e) => Some(e),
                                }
                            })
                            .flatten();
                            if let Some(error) = start_error {
                                show_error(&plugin_name, &error, mtm);
                            }

                            editor = create_editor_view(controller);
                            if editor.is_none() {
                                // A view-controller view may have been
                                // stored by the callback meanwhile.
                                editor = with_state(controller, |s| s.editor_view.take()).flatten();
                            }
                            if editor.is_none() {
                                show_error(
                                    &plugin_name,
                                    &format!(
                                        "{plugin_name} loaded, but it did not provide an editor view."
                                    ),
                                    mtm,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    if editor.is_none() {
        editor = with_state(controller, |s| s.editor_view.take()).flatten();
    }
    make_main_window(controller, mtm, &plugin_name, editor);
    with_state(controller, |s| {
        if let Some(window) = s.main_window.as_ref() {
            mac_native_title_bar::apply_mac_native_title_bar_style(window);
        }
    });
}

fn create_editor_view(controller: &AppController) -> Option<Retained<NSView>> {
    let unit = with_state(controller, |s| s.plugin.unit()).filter(|u| !u.is_null())?;

    // Prefer RequestViewController, matching the reference host's
    // effective choice: it returns as soon as the plug-in accepts the
    // block, so the classic CocoaUI view is never installed when both
    // properties are supported. The block hops to the main thread;
    // delivery lands in `on_au_view_controller_ready`.
    let target = controller.object_pointer() as usize;
    if editor_view::request_view_controller(unit, target) {
        // Give synchronous / quick async view controllers a brief
        // chance to arrive on the main runloop before falling back.
        let deadline = Instant::now() + Duration::from_millis(300);
        while !controller.ivars().vc_view_arrived.get() && Instant::now() < deadline {
            let run_loop = NSRunLoop::currentRunLoop();
            let until = NSDate::dateWithTimeIntervalSinceNow(0.01);
            // SAFETY: NSDefaultRunLoopMode is a valid static mode string.
            run_loop.runMode_beforeDate(unsafe { NSDefaultRunLoopMode }, &until);
        }
        if let Some(view) = with_state(controller, |s| s.editor_view.take()).flatten() {
            return Some(view);
        }
    }

    if let Some(view) = editor_view::cocoa_ui_view(unit) {
        return Some(view);
    }

    editor_view::generic_view(unit)
}

fn make_main_window(
    controller: &AppController,
    mtm: MainThreadMarker,
    plugin_name: &str,
    editor: Option<Retained<NSView>>,
) {
    let size = editor
        .as_ref()
        .map(|v| editor_view::view_size(v))
        .unwrap_or_else(|| NSSize::new(FALLBACK_WIDTH, FALLBACK_HEIGHT));

    // SAFETY: alloc/init family with correct arguments.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), size),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // Match the reference host's window backing: an explicit sRGB
    // color space keeps WindowServer on 8-bit BGRA drawables instead
    // of wide-gamut 16-bit surfaces (~25 MB less RAM and less GPU
    // bandwidth), and makes the plug-in editor render in the same
    // colors as the C++ host.
    window.setColorSpace(Some(&NSColorSpace::sRGBColorSpace()));
    // SAFETY: the window is retained by AppState, never released on close.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(plugin_name));
    window.setDelegate(Some(ProtocolObject::from_ref(controller)));

    match &editor {
        Some(view) => embed_editor_view(&window, view),
        None => {
            // Fallback surface (plug-in failed to load or has no
            // editor): a plain dark view at the fallback size.
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), size);
            // SAFETY: NSView initWithFrame signature is correct.
            let plain: Retained<NSView> = NSView::initWithFrame(NSView::alloc(mtm), frame);
            plain.setAutoresizingMask(
                objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                    | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            window.setContentView(Some(&plain));
            let bg = NSColor::colorWithSRGBRed_green_blue_alpha(
                0x11 as f64 / 255.0,
                0x11 as f64 / 255.0,
                0x11 as f64 / 255.0,
                1.0,
            );
            window.setBackgroundColor(Some(&bg));
        }
    }

    window.center();
    with_state(controller, |s| {
        s.main_window = Some(window.clone());
        s.editor_view = editor.clone();
    });
    window.makeKeyAndOrderFront(None);
}

// ---------------------------------------------------------------------
// Menu, errors, quit
// ---------------------------------------------------------------------

fn build_main_menu(controller: &AppController, mtm: MainThreadMarker, plugin_name: &str) {
    let app = NSApplication::sharedApplication(mtm);
    let target = controller.object_pointer();

    let main_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
    let app_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(plugin_name));

    let app_menu_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(plugin_name),
            None,
            &NSString::from_str(""),
        )
    };
    main_menu.setSubmenu_forItem(Some(&app_menu), &app_menu_item);
    main_menu.addItem(&app_menu_item);

    let add_item = |title: String, key: &str, action: objc2::runtime::Sel| {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(&title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        unsafe {
            let _: () = msg_send![&*item, setTarget: target];
        }
        app_menu.addItem(&item);
        item
    };

    add_item(format!("About {plugin_name}"), "", sel!(aboutRequested:));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    // SAFETY: setTarget:/setAction: via the item's own setters is
    // handled inside add_item; the Cyrillic-free ellipsis is in the title.
    let settings_item = add_item(
        "Audio / MIDI Settings…".to_string(),
        ",",
        sel!(openSettings:),
    );
    unsafe {
        let _: () =
            msg_send![&*settings_item, setKeyEquivalentModifierMask: NSEventModifierFlags::Command];
    }
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let quit_item = add_item(format!("Quit {plugin_name}"), "q", sel!(quitRequested:));
    unsafe {
        let _: () =
            msg_send![&*quit_item, setKeyEquivalentModifierMask: NSEventModifierFlags::Command];
    }

    app.setMainMenu(Some(&main_menu));
}

pub(crate) fn show_error(title: &str, message: &str, mtm: MainThreadMarker) {
    eprintln!("standalone_au: {title}: {message}");
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    alert.setAlertStyle(objc2_app_kit::NSAlertStyle::Warning);
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert.runModal();
}

pub(crate) fn request_quit() {
    let mtm = MainThreadMarker::new().expect("request_quit on main thread");
    NSApplication::sharedApplication(mtm).terminate(None);
}

/// Idempotent shutdown: save state and tear down in the safe order.
/// Called from `applicationShouldTerminate:` before replying now.
pub(crate) fn do_shutdown(controller: &AppController) {
    with_state(controller, |state| state.shutdown());
    // Drop the settings controls too: the window is released above, and
    // these ivars are the remaining owning references.
    let ivars = controller.ivars();
    ivars.settings_devices.replace(Vec::new());
    ivars.settings_output_popup.replace(None);
    ivars.settings_input_popup.replace(None);
    ivars.settings_inputs_popup.replace(None);
    ivars.settings_rate_popup.replace(None);
    ivars.settings_buffer_popup.replace(None);
    ivars.settings_midi_doc.replace(None);
    ivars.settings_midi_buttons.replace(Vec::new());
    ivars.settings_midi_sources.replace(Vec::new());
}

impl AppState {
    fn shutdown(&mut self) {
        if self.shutdown_done {
            return;
        }
        self.shutdown_done = true;

        self.settings_window = None;

        // Stop the HAL first: after this returns no render callback
        // can run, so reading plug-in state needs no further lock.
        self.engine.stop();

        let snapshot = self.engine.current_device_state(&self.device_state);
        self.device_state = snapshot;
        if let Err(error) = self.device_state.save(&self.plugin_name) {
            eprintln!("standalone_au: {error}");
        }

        if self.plugin.is_loaded() {
            let bytes = self.plugin.get_state();
            if !bytes.is_empty() {
                if let Err(error) = persistence::save_plugin_state(&self.plugin_name, &bytes) {
                    eprintln!("standalone_au: {error}");
                }
            }
        }

        // detach_plugin() also releases the power assertion.
        self.engine.detach_plugin();

        // Remove the editor from the window before disposing the
        // plug-in instance it belongs to.
        if self.editor_view.is_some() {
            let mtm = MainThreadMarker::new();
            if let (Some(window), Some(mtm)) = (self.main_window.as_ref(), mtm) {
                let frame = window.frame();
                let empty: Retained<NSView> = NSView::initWithFrame(
                    NSView::alloc(mtm),
                    NSRect::new(NSPoint::new(0.0, 0.0), frame.size),
                );
                window.setContentView(Some(&empty));
            }
            self.editor_view = None;
        }
        self.main_window = None;

        self.plugin.dispose();
        self.engine.close_device();
    }

    /// (Re)open the device for `config`, prepare/attach/start the
    /// plug-in, and persist the effective state. Used by the
    /// settings window; on failure the caller restores the old
    /// config.
    pub(crate) fn open_and_start(&mut self, config: &DeviceState) -> Result<(), String> {
        // Fast path: an input-channel-only change does not need a full
        // reopen/unprepare cycle. Stop the HAL, update the channel
        // offset, and restart.
        let current = self.engine.current_device_state(&self.device_state);
        let input_channel_only = self.engine.has_open_device()
            && self.engine.is_running()
            && self.plugin.is_loaded()
            && self.plugin.is_prepared()
            && self.engine.is_plugin_attached()
            && same_audio_device(&current, config);
        if input_channel_only {
            let old_channel = self.engine.input_channel();
            let new_channel = self
                .engine
                .clamp_input_channel(config.input_channel.unwrap_or(1));
            if new_channel != old_channel {
                self.engine.stop();
                self.engine.set_input_channel(new_channel);
                if let Err(error) = self.engine.start() {
                    self.engine.set_input_channel(old_channel);
                    return Err(error);
                }
            }
            let snapshot = self.engine.current_device_state(&self.device_state);
            self.device_state = snapshot.clone();
            if let Err(error) = snapshot.save(&self.plugin_name) {
                eprintln!("standalone_au: {error}");
            }
            return Ok(());
        }

        self.engine.stop();
        if self.plugin.is_prepared() {
            self.plugin.unprepare();
        }
        self.engine.detach_plugin();
        // open_device() closes the previous device first.
        let (rate, frames) = self.engine.open_device(config)?;
        self.device_state = config.clone();
        if self.plugin.is_loaded() {
            let callback = AudioEngine::plugin_input_callback();
            let ref_con = self.engine.render_state_ptr();
            self.plugin
                .prepare(rate, frames as i32, callback, ref_con)?;
            self.engine
                .attach_plugin(self.plugin.unit(), self.plugin.output_channels());
            self.engine.start()?;
            let name = self.plugin_name.clone();
            self.engine.acquire_power_assertion(&name);
        }
        let snapshot = self.engine.current_device_state(&self.device_state);
        self.device_state = snapshot.clone();
        if let Err(error) = snapshot.save(&self.plugin_name) {
            eprintln!("standalone_au: {error}");
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------
// Bundled plug-in lookup
// ---------------------------------------------------------------------

/// True when `config` selects the same devices, sample rate and buffer
/// size as `current`, so only the input channel may differ.
fn same_audio_device(current: &DeviceState, config: &DeviceState) -> bool {
    let rate_matches = match (current.sample_rate, config.sample_rate) {
        (Some(a), Some(b)) => (a - b).abs() < 0.01,
        (None, None) => true,
        _ => false,
    };
    current.output_device_uid == config.output_device_uid
        && current.input_device_uid == config.input_device_uid
        && current.buffer_frames == config.buffer_frames
        && rate_matches
}

/// Locate the bundled `.component`: the copy embedded in the app
/// bundle (`Contents/Resources/assets`), preferring the bundle named
/// after the configured plug-in but accepting any single component
/// so the file name need not match. During development (`cargo run`)
/// the project's own `assets/` folder is also searched.
pub fn find_bundled_component() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os("STANDALONE_AU_COMPONENT") {
        let path = PathBuf::from(override_path);
        if path.is_dir() {
            return Some(path);
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut push = |p: PathBuf| {
        if seen.insert(p.clone()) {
            roots.push(p);
        }
    };

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            push(exe_dir.join("../Resources/assets"));
            push(exe_dir.join("Resources/assets"));
            for ancestor in exe_dir.ancestors() {
                push(ancestor.join("assets"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push(cwd.join("assets"));
        push(cwd.join("Contents/Resources/assets"));
    }

    for root in roots {
        if let Some(found) = component_in(&root) {
            return Some(found);
        }
    }
    None
}

fn component_in(assets_dir: &Path) -> Option<PathBuf> {
    let expected = assets_dir.join(format!("{PLUGIN_NAME}.component"));
    if expected.is_dir() {
        return Some(expected);
    }
    let mut bundles: Vec<PathBuf> = std::fs::read_dir(assets_dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && p.extension().map(|e| e == "component").unwrap_or(false))
        .collect();
    bundles.sort();
    bundles.into_iter().next()
}
