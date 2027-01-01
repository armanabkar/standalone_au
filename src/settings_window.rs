//! The Audio / MIDI Settings window.
//!
//! Reached from the application menu ("Audio / MIDI Settings…").
//! Every control applies immediately: device/rate/buffer changes reopen
//! the HAL and re-prepare the plug-in at the effective rate/buffer,
//! MIDI toggles reconnect the source, and the effective state is
//! persisted right away. The controls are updated in place (never
//! released while their own action is running), and deleting the
//! settings folder resets everything.

use std::cell::RefCell;
use std::collections::HashSet;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSButtonType, NSColorSpace, NSControlStateValue,
    NSControlStateValueOff, NSControlStateValueOn, NSFont, NSPopUpButton, NSScrollView,
    NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

use crate::application::{with_state, AppController};
use crate::audio_engine::{enumerate_devices, AudioDeviceInfo};
use crate::persistence::{format_sample_rate, DeviceState};

const WINDOW_WIDTH: f64 = 560.0;
const WINDOW_HEIGHT: f64 = 588.0;
const MARGIN: f64 = 20.0;
const BUFFER_PRESETS: [u32; 9] = [16, 32, 64, 128, 256, 512, 1024, 2048, 4096];
/// Height of the MIDI scroll view, derived from the layout below.
const MIDI_SCROLL_HEIGHT: f64 = WINDOW_HEIGHT - 446.0;

pub(crate) fn show_settings_window(controller: &AppController, mtm: MainThreadMarker) {
    let existing = with_state(controller, |s| {
        s.settings_window
            .as_ref()
            .map(Retained::as_ptr)
            .map(|p| p as *mut NSWindow)
    })
    .flatten();
    if let Some(window) = existing {
        // SAFETY: window owned by AppState.
        unsafe { &*window }.makeKeyAndOrderFront(None);
        populate_settings(controller, mtm);
        return;
    }

    let ctrl_obj: &AnyObject = unsafe { &*controller.object_pointer() };

    // SAFETY: init family with correct arguments.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(WINDOW_WIDTH, WINDOW_HEIGHT),
            ),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setColorSpace(Some(&NSColorSpace::sRGBColorSpace()));
    // SAFETY: retained by AppState; closing hides instead of releasing.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Audio / MIDI Settings"));
    window.setDelegate(Some(ProtocolObject::from_ref(controller)));

    let content = window.contentView().expect("window content view");
    let width = WINDOW_WIDTH - 2.0 * MARGIN;
    let mut y = WINDOW_HEIGHT;

    content.addSubview(&make_label("Output Device", mtm, MARGIN, y - 34.0, 200.0));
    y -= 34.0;
    let output_popup = make_popup(mtm, ctrl_obj, MARGIN, y - 30.0, width, sel!(deviceChanged:));
    content.addSubview(&output_popup);
    y -= 42.0;

    content.addSubview(&make_label("Input Device", mtm, MARGIN, y - 26.0, 200.0));
    y -= 26.0;
    let input_popup = make_popup(mtm, ctrl_obj, MARGIN, y - 30.0, width, sel!(deviceChanged:));
    content.addSubview(&input_popup);
    y -= 42.0;

    // Which input of the chosen input device feeds the plug-in.
    content.addSubview(&make_label("Inputs", mtm, MARGIN, y - 26.0, 200.0));
    y -= 26.0;
    let inputs_popup = make_popup(
        mtm,
        ctrl_obj,
        MARGIN,
        y - 30.0,
        width,
        sel!(inputIndexChanged:),
    );
    content.addSubview(&inputs_popup);
    y -= 42.0;

    content.addSubview(&make_label("Sample Rate", mtm, MARGIN, y - 26.0, 200.0));
    y -= 26.0;
    let rate_popup = make_popup(
        mtm,
        ctrl_obj,
        MARGIN,
        y - 30.0,
        width,
        sel!(sampleRateChanged:),
    );
    content.addSubview(&rate_popup);
    y -= 42.0;

    content.addSubview(&make_label(
        "Buffer Size (frames)",
        mtm,
        MARGIN,
        y - 26.0,
        220.0,
    ));
    y -= 26.0;
    let buffer_popup = make_popup(
        mtm,
        ctrl_obj,
        MARGIN,
        y - 30.0,
        width,
        sel!(bufferSizeChanged:),
    );
    content.addSubview(&buffer_popup);
    y -= 42.0;

    content.addSubview(&make_label("MIDI Inputs", mtm, MARGIN, y - 26.0, 200.0));
    let scroll: Retained<NSScrollView> = NSScrollView::initWithFrame(
        NSScrollView::alloc(mtm),
        NSRect::new(
            NSPoint::new(MARGIN, 64.0),
            NSSize::new(width, MIDI_SCROLL_HEIGHT),
        ),
    );
    scroll.setHasVerticalScroller(true);
    let doc: Retained<NSView> = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(width, MIDI_SCROLL_HEIGHT),
        ),
    );
    scroll.setDocumentView(Some(&doc));
    content.addSubview(&scroll);

    // SAFETY: buttonWithTitle:target:action: with a live target.
    let close_button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("Close"),
            Some(ctrl_obj),
            Some(sel!(closeSettings:)),
            mtm,
        )
    };
    close_button.setFrame(NSRect::new(
        NSPoint::new(WINDOW_WIDTH - MARGIN - 80.0, 16.0),
        NSSize::new(80.0, 32.0),
    ));
    content.addSubview(&close_button);
    window.center();

    controller
        .ivars()
        .settings_output_popup
        .replace(Some(output_popup));
    controller
        .ivars()
        .settings_input_popup
        .replace(Some(input_popup));
    controller
        .ivars()
        .settings_inputs_popup
        .replace(Some(inputs_popup));
    controller
        .ivars()
        .settings_rate_popup
        .replace(Some(rate_popup));
    controller
        .ivars()
        .settings_buffer_popup
        .replace(Some(buffer_popup));
    controller.ivars().settings_midi_doc.replace(Some(doc));
    controller.ivars().settings_midi_buttons.replace(Vec::new());
    controller.ivars().settings_midi_sources.replace(Vec::new());

    with_state(controller, |s| s.settings_window = Some(window.clone()));
    window.makeKeyAndOrderFront(None);
    populate_settings(controller, mtm);
}

/// Refresh all controls in place from the engine's effective state.
/// Keeps the popup objects alive across their own action callbacks.
pub(crate) fn refresh_settings_window(controller: &AppController, mtm: MainThreadMarker) {
    let visible = with_state(controller, |s| {
        s.settings_window
            .as_ref()
            .map(|w| w.isVisible())
            .unwrap_or(false)
    })
    .unwrap_or(false);
    if visible {
        populate_settings(controller, mtm);
    }
}

/// Repopulate popup items and MIDI checkboxes from the engine state.
fn populate_settings(controller: &AppController, mtm: MainThreadMarker) {
    let devices = enumerate_devices();
    // Keep the same snapshot for popup_config so indices always map to
    // the device list that populated the popups.
    controller.ivars().settings_devices.replace(devices.clone());
    let (
        current_rate,
        current_buffer,
        current_output_id,
        current_input_id,
        current_input_channel,
        sources,
        enabled_ids,
    ) = with_state(controller, |s| {
        let current_output_id = if s.engine.has_open_device() {
            Some(s.engine.output_device_id()).filter(|id| *id != 0)
        } else {
            devices
                .iter()
                .find(|d| Some(&d.uid) == s.device_state.output_device_uid.as_ref())
                .map(|d| d.id)
        };
        let current_input_id = if s.engine.has_open_device() {
            Some(s.engine.input_device_id()).filter(|id| *id != 0)
        } else {
            devices
                .iter()
                .find(|d| Some(&d.uid) == s.device_state.input_device_uid.as_ref())
                .map(|d| d.id)
        };
        let current_input_channel = if s.engine.has_open_device() {
            Some(s.engine.input_channel())
        } else {
            s.device_state.input_channel
        };
        (
            Some(s.engine.sample_rate()),
            Some(s.engine.block_size() as u32),
            current_output_id,
            current_input_id,
            current_input_channel,
            s.engine.midi_sources().to_vec(),
            s.engine.midi_enabled_ids(),
        )
    })
    .unwrap_or_default();

    let output_devices: Vec<&AudioDeviceInfo> =
        devices.iter().filter(|d| d.output_channels > 0).collect();
    let input_devices: Vec<&AudioDeviceInfo> =
        devices.iter().filter(|d| d.input_channels > 0).collect();
    let output_sel = current_output_id
        .and_then(|id| output_devices.iter().position(|d| d.id == id))
        .or(if output_devices.is_empty() {
            None
        } else {
            Some(0)
        });

    let selected_output = output_sel
        .and_then(|i| output_devices.get(i).copied())
        .or_else(|| output_devices.first().copied());

    // Default the input to the selected output device when it is a
    // duplex interface (has inputs too), matching `select_input_device`.
    let input_sel = current_input_id
        .and_then(|id| input_devices.iter().position(|d| d.id == id))
        .or_else(|| {
            selected_output
                .filter(|d| d.input_channels > 0)
                .and_then(|d| input_devices.iter().position(|x| x.id == d.id))
                .or(if input_devices.is_empty() {
                    None
                } else {
                    Some(0)
                })
        });

    let selected_input = input_sel.and_then(|i| input_devices.get(i).copied());
    let input_channels = selected_input.map(|d| d.input_channels.max(1)).unwrap_or(1);
    let inputs_titles: Vec<String> = (1..=input_channels).map(|n| n.to_string()).collect();
    let inputs_sel = Some(
        current_input_channel
            .unwrap_or(1)
            .clamp(1, input_channels)
            .saturating_sub(1) as usize,
    );

    let rates = selected_output
        .map(|d| d.available_sample_rates.clone())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| vec![44100.0, 48000.0, 88200.0, 96000.0]);
    let rate_sel = current_rate
        .and_then(|r| rates.iter().position(|v| (v - r).abs() < 0.01))
        .or(Some(0));

    let mut buffer_options: Vec<u32> = BUFFER_PRESETS.to_vec();
    if let Some(device) = selected_output {
        let (lo, hi) = device.buffer_range;
        buffer_options.retain(|f| *f >= lo && *f <= hi);
        if let Some(current) = current_buffer {
            if !buffer_options.contains(&current) {
                buffer_options.push(current);
                buffer_options.sort_unstable();
            }
        }
    }
    if buffer_options.is_empty() {
        buffer_options = vec![16, 32, 64, 128, 256, 512];
    }
    let buffer_sel = current_buffer
        .and_then(|b| buffer_options.iter().position(|f| *f == b))
        .or(Some(0));

    let output_titles: Vec<String> = output_devices.iter().map(|d| d.name.clone()).collect();
    let input_titles: Vec<String> = input_devices.iter().map(|d| d.name.clone()).collect();
    let rate_titles: Vec<String> = rates
        .iter()
        .map(|r| format!("{} Hz", format_sample_rate(*r)))
        .collect();
    let buffer_titles: Vec<String> = buffer_options.iter().map(u32::to_string).collect();

    if let Some(popup) = controller.ivars().settings_output_popup.borrow().as_ref() {
        set_popup_items(popup, &output_titles, output_sel);
    }
    if let Some(popup) = controller.ivars().settings_input_popup.borrow().as_ref() {
        set_popup_items(popup, &input_titles, input_sel);
    }
    if let Some(popup) = controller.ivars().settings_inputs_popup.borrow().as_ref() {
        set_popup_items(popup, &inputs_titles, inputs_sel);
    }
    if let Some(popup) = controller.ivars().settings_rate_popup.borrow().as_ref() {
        set_popup_items(popup, &rate_titles, rate_sel);
    }
    if let Some(popup) = controller.ivars().settings_buffer_popup.borrow().as_ref() {
        set_popup_items(popup, &buffer_titles, buffer_sel);
    }

    let Some(doc) = controller.ivars().settings_midi_doc.borrow().clone() else {
        return;
    };
    let old_buttons: Vec<Retained<NSButton>> =
        std::mem::take(&mut *controller.ivars().settings_midi_buttons.borrow_mut());
    for button in old_buttons {
        button.removeFromSuperview();
    }

    let width = WINDOW_WIDTH - 2.0 * MARGIN;
    let doc_height = (sources.len() as f64 * 28.0 + 8.0).max(MIDI_SCROLL_HEIGHT);
    doc.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(width, doc_height),
    ));

    let enabled_set: HashSet<i64> = enabled_ids.into_iter().collect();
    let mut buttons = Vec::with_capacity(sources.len());
    let ctrl_obj: &AnyObject = unsafe { &*controller.object_pointer() };
    for (index, source) in sources.iter().enumerate() {
        // SAFETY: buttonWithTitle:target:action: with a live target.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(&source.name),
                Some(ctrl_obj),
                Some(sel!(midiToggled:)),
                mtm,
            )
        };
        button.setButtonType(NSButtonType::Switch);
        button.setState(if enabled_set.contains(&source.unique_id) {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        button.setFrame(NSRect::new(
            NSPoint::new(8.0, doc_height - 30.0 - index as f64 * 28.0),
            NSSize::new(width - 16.0, 24.0),
        ));
        doc.addSubview(&button);
        buttons.push(button);
    }
    controller.ivars().settings_midi_buttons.replace(buttons);
    controller.ivars().settings_midi_sources.replace(sources);
}

pub(crate) fn close_settings_window(controller: &AppController) {
    let (window, save_result) = with_state(controller, |s| {
        let snapshot = s.engine.current_device_state(&s.device_state);
        s.device_state = snapshot.clone();
        (s.settings_window.clone(), snapshot.save(&s.plugin_name))
    })
    .unwrap_or((None, Ok(())));
    // Order out outside the state borrow: this can synchronously make
    // another window key and re-enter windowDidBecomeKey:.
    if let Some(window) = window {
        window.orderOut(None);
    }
    if let Err(error) = save_result {
        eprintln!("standalone_au: {error}");
    }
}

pub(crate) fn midi_toggled(controller: &AppController, sender: Option<&AnyObject>) {
    let Some(sender) = sender else { return };
    let buttons = controller.ivars().settings_midi_buttons.borrow();
    let sources = controller.ivars().settings_midi_sources.borrow();
    let Some(index) = buttons.iter().position(|b| {
        std::ptr::eq(
            Retained::as_ptr(b) as *const AnyObject,
            sender as *const AnyObject,
        )
    }) else {
        return;
    };
    let Some(source) = sources.get(index) else {
        return;
    };
    let unique_id = source.unique_id;
    let enabled: NSControlStateValue = buttons[index].state();
    drop(buttons);
    drop(sources);

    with_state(controller, |s| {
        s.engine
            .set_midi_enabled(unique_id, enabled == NSControlStateValueOn);
        let snapshot = s.engine.current_device_state(&s.device_state);
        s.device_state = snapshot.clone();
        if let Err(error) = snapshot.save(&s.plugin_name) {
            eprintln!("standalone_au: {error}");
        }
    });
}

pub(crate) fn apply_popup_config(controller: &AppController, mtm: MainThreadMarker) {
    let Some(new_state) = popup_config(controller) else {
        return;
    };
    let (old_state, plugin_name) = with_state(controller, |s| {
        (s.device_state.clone(), s.plugin_name.clone())
    })
    .unwrap_or_default();

    let result = with_state(controller, |s| s.open_and_start(&new_state))
        .unwrap_or_else(|| Err("application state unavailable".into()));
    if let Err(error) = result {
        crate::application::show_error(&plugin_name, &error, mtm);
        let _ = with_state(controller, |s| s.open_and_start(&old_state));
    }
    refresh_settings_window(controller, mtm);
}

/// Read the settings popups into a DeviceState to apply.
fn popup_config(controller: &AppController) -> Option<DeviceState> {
    let devices = controller.ivars().settings_devices.borrow().clone();
    let output_devices: Vec<&AudioDeviceInfo> =
        devices.iter().filter(|d| d.output_channels > 0).collect();
    let input_devices: Vec<&AudioDeviceInfo> =
        devices.iter().filter(|d| d.input_channels > 0).collect();
    let selected = |popup: &RefCell<Option<Retained<NSPopUpButton>>>,
                    list: &[&AudioDeviceInfo]|
     -> Option<String> {
        let index = popup.borrow().as_ref()?.indexOfSelectedItem();
        if index < 0 {
            None
        } else {
            list.get(index as usize).map(|d| d.uid.clone())
        }
    };
    let output_device_uid = selected(&controller.ivars().settings_output_popup, &output_devices);
    let input_device_uid = selected(&controller.ivars().settings_input_popup, &input_devices);
    // The Inputs popup lists "1", "2", ... (1-based channels) for the
    // selected input device.
    let input_channel = controller
        .ivars()
        .settings_inputs_popup
        .borrow()
        .as_ref()
        .and_then(|popup| {
            let index = popup.indexOfSelectedItem();
            if index >= 0 {
                Some(index as u32 + 1)
            } else {
                None
            }
        });

    let parse_popup = |popup: &RefCell<Option<Retained<NSPopUpButton>>>| -> Option<String> {
        popup
            .borrow()
            .as_ref()?
            .titleOfSelectedItem()
            .map(|title| title.to_string())
    };
    let sample_rate = parse_popup(&controller.ivars().settings_rate_popup)
        .and_then(|t| t.trim_end_matches(" Hz").trim().parse::<f64>().ok());
    let buffer_frames = parse_popup(&controller.ivars().settings_buffer_popup)
        .and_then(|t| t.trim().parse::<u32>().ok());

    Some(DeviceState {
        output_device_uid,
        input_device_uid,
        input_channel,
        sample_rate,
        buffer_frames,
        midi_enabled: None, // filled from the engine at persist time
        midi_seen: None,
        has_saved_state: true,
    })
}

fn make_label(
    text: &str,
    mtm: MainThreadMarker,
    x: f64,
    y: f64,
    width: f64,
) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(width, 20.0)));
    label.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
    label
}

fn make_popup(
    mtm: MainThreadMarker,
    target: &AnyObject,
    x: f64,
    y: f64,
    width: f64,
    action: objc2::runtime::Sel,
) -> Retained<NSPopUpButton> {
    let popup = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, 26.0)),
        false,
    );
    unsafe {
        popup.setTarget(Some(target));
        popup.setAction(Some(action));
    }
    popup
}

fn set_popup_items(popup: &NSPopUpButton, titles: &[String], selected: Option<usize>) {
    // Only called from populate_settings, never while the popup's menu
    // is tracking; the popup itself stays alive across its own action.
    popup.removeAllItems();
    for title in titles {
        popup.addItemWithTitle(&NSString::from_str(title));
    }
    if let Some(index) = selected.filter(|&i| i < titles.len()) {
        popup.selectItemAtIndex(index as isize);
    }
}
