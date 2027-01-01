//! Audio device, HAL render graph, MIDI forwarding and the
//! idle-sleep power assertion.
//!
//! The engine drives CoreAudio directly:
//!
//! * One HAL output unit (`auou`/`ahal`) bound to a single input +
//!   output device. Its render callback pulls the guitar input from
//!   the HAL's input bus, drains the MIDI queue into the plug-in,
//!   renders the plug-in, and copies the result to the device output.
//! * The plug-in's input render callback copies the captured input
//!   (mono guitar, first channel) into the plug-in's input buffers.
//! * CoreMIDI input ports forward enabled sources into a queue the
//!   render callback drains (`MusicDeviceMIDIEvent`/`SysEx`).
//!
//! Threading contract: everything except the render callbacks runs
//! on the main thread. RenderState is fully configured before the
//! HAL is started and only touched by the render thread while
//! running; `AudioOutputUnitStop` quiesces the callback before
//! main-thread code changes it again. The MIDI queue lock is the
//! one deliberate exception — the CoreMIDI read proc pushes to it
//! while the render thread swaps it empty. MIDI traffic in this
//! app is footswitches and controllers, so the lock is never
//! contended on a musical timescale.
//!
//! A single HAL unit drives one device carrying both input and
//! output. When the chosen input and output are separate physical
//! devices (built-in microphone + speakers on modern Macs), the
//! engine creates a process-private aggregate device combining them
//! and opens the HAL unit on that, so a hardware interface and the
//! built-in pair follow the same path.

use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use crate::ffi::*;
use crate::persistence::DeviceState;

/// Scratch capacity in frames. Generous enough for any buffer size a
/// user can pick (16..4096) plus headroom; allocated once at attach
/// time, never in the callback.
pub const MAX_FRAMES: usize = 8192;
/// Fixed-size MIDI packet storage; avoids heap allocation in the
/// CoreMIDI read proc and the render callback.
const MAX_MIDI_PACKET_BYTES: usize = 256;
const MAX_QUEUED_MIDI_PACKETS: usize = 128;

#[derive(Clone, Copy)]
pub(crate) struct MidiPacketBuf {
    len: u16,
    data: [u8; MAX_MIDI_PACKET_BYTES],
}

/// Double-buffered queue: the read proc appends to `incoming`, the
/// render callback swaps and drains `pending` under a short lock.
pub(crate) struct MidiQueue {
    incoming: VecDeque<MidiPacketBuf>,
    pending: VecDeque<MidiPacketBuf>,
}

impl MidiQueue {
    fn new() -> Self {
        // Capacity equals the allowed backlog so neither MIDI proc can
        // ever grow the queue (and allocate) at runtime.
        Self {
            incoming: VecDeque::with_capacity(MAX_QUEUED_MIDI_PACKETS),
            pending: VecDeque::with_capacity(MAX_QUEUED_MIDI_PACKETS),
        }
    }
}

/// Fallbacks before a device is open (used to create the plug-in
/// instance; the engine re-prepares at the real values once a device
/// starts).
pub const FALLBACK_SAMPLE_RATE: f64 = 48000.0;
pub const FALLBACK_BLOCK_SIZE: i32 = 128;

#[derive(Clone, Debug)]
pub struct AudioDeviceInfo {
    pub id: AudioDeviceID,
    pub uid: String,
    pub name: String,
    pub input_channels: u32,
    pub output_channels: u32,
    pub nominal_sample_rate: f64,
    pub available_sample_rates: Vec<f64>,
    pub buffer_range: (u32, u32),
}

/// State shared with the audio render thread. Boxed once; raw
/// pointers to it serve as the refCon for both the HAL render
/// callback and the plug-in input callback.
pub struct RenderState {
    pub hal_unit: AudioUnitRef,
    pub plugin_unit: AudioUnitRef,
    pub running: AtomicBool,
    /// True when the HAL unit's input bus (bus 1) is enabled.
    pub hal_input_enabled: AtomicBool,
    /// HAL input capture (filled by pulling bus 1 of the HAL unit).
    pub input_buffers: [usize; 8],
    pub input_channels: usize,
    /// Zero-based index of the device input channel routed to the
    /// plug-in's first input channel.
    pub input_channel_offset: usize,
    pub input_frames: usize,
    /// Plug-in output scratch.
    pub output_buffers: [usize; 8],
    pub output_channels: usize,
    /// True when the plug-in has one output bus with the same channel
    /// count as the HAL output, so it can render straight into the
    /// device buffers without an intermediate copy.
    direct_output: bool,
    /// Engine-owned AudioBufferList headers (stable heap storage).
    pub input_list_ptr: usize,
    pub output_list_ptr: usize,
    pub(crate) midi_queue: Mutex<MidiQueue>,
    /// Set when a render callback sees more frames than the scratch
    /// holds (should not happen with MAX_FRAMES headroom).
    pub overflow_warned: AtomicBool,
}

impl RenderState {
    fn new() -> Self {
        Self {
            hal_unit: std::ptr::null_mut(),
            plugin_unit: std::ptr::null_mut(),
            running: AtomicBool::new(false),
            hal_input_enabled: AtomicBool::new(false),
            input_buffers: [0; 8],
            input_channels: 0,
            input_channel_offset: 0,
            input_frames: 0,
            output_buffers: [0; 8],
            output_channels: 0,
            direct_output: false,
            input_list_ptr: 0,
            output_list_ptr: 0,
            midi_queue: Mutex::new(MidiQueue::new()),
            overflow_warned: AtomicBool::new(false),
        }
    }
}

pub struct AudioEngine {
    /// HAL output unit, null until a device is opened.
    hal: AudioUnitRef,
    /// Device the HAL unit is bound to (the aggregate when input and
    /// output are separate physical devices).
    device_id: AudioDeviceID,
    /// Process-private aggregate device created for separate input /
    /// output devices; 0 when the selected device is duplex itself.
    aggregate_device_id: AudioDeviceID,
    /// Selected physical output / input devices (0 = none).
    output_device_id: AudioDeviceID,
    input_device_id: AudioDeviceID,
    output_device_uid: Option<String>,
    input_device_uid: Option<String>,
    opened_sample_rate: f64,
    opened_buffer_frames: u32,
    input_channels: usize,
    output_channels: usize,
    /// 1-based selected input channel of the input device.
    input_channel: u32,
    /// Zero-based offset of the chosen input device's first channel
    /// within the HAL device's input channels (nonzero in an aggregate).
    input_channel_base: usize,
    /// Number of input channels on the chosen input device.
    input_channel_count: u32,
    render_state: Option<Box<RenderState>>,
    render_state_ptr: *mut RenderState,
    /// Owned scratch lists (kept alive here; RenderState only holds
    /// raw pointers into them, refreshed on every (re)attach).
    input_list: Option<BufferList>,
    output_list: Option<BufferList>,
    plugin_attached: bool,
    power_assertion_id: u32,
    midi_client: MIDIClientRef,
    midi_port: MIDIPortRef,
    /// endpoint ptr -> connected; mirrors what we've connected.
    midi_connected: HashSet<usize>,
    midi_enabled: HashSet<i64>,
    /// Every source ID seen so far, so newly connected devices can be
    /// enabled by default without re-enabling ones the user turned off.
    midi_seen: HashSet<i64>,
    midi_sources: Vec<MidiSource>,
}

#[derive(Clone, Debug)]
pub struct MidiSource {
    pub endpoint: usize,
    pub unique_id: i64,
    pub name: String,
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioEngine {
    pub fn new() -> Self {
        Self {
            hal: std::ptr::null_mut(),
            device_id: 0,
            aggregate_device_id: 0,
            output_device_id: 0,
            input_device_id: 0,
            output_device_uid: None,
            input_device_uid: None,
            opened_sample_rate: FALLBACK_SAMPLE_RATE,
            opened_buffer_frames: FALLBACK_BLOCK_SIZE as u32,
            input_channels: 0,
            output_channels: 0,
            input_channel: 1,
            input_channel_base: 0,
            input_channel_count: 1,
            render_state: None,
            render_state_ptr: std::ptr::null_mut(),
            input_list: None,
            output_list: None,
            plugin_attached: false,
            power_assertion_id: K_IOPM_NULL_ASSERTION_ID,
            midi_client: std::ptr::null_mut(),
            midi_port: std::ptr::null_mut(),
            midi_connected: HashSet::new(),
            midi_enabled: HashSet::new(),
            midi_seen: HashSet::new(),
            midi_sources: Vec::new(),
        }
    }

    // -----------------------------------------------------------------
    // Device queries
    // -----------------------------------------------------------------

    /// Selected physical output device (0 before a device is opened).
    pub fn output_device_id(&self) -> AudioDeviceID {
        self.output_device_id
    }

    /// Selected physical input device (0 when none / before open).
    pub fn input_device_id(&self) -> AudioDeviceID {
        self.input_device_id
    }

    /// 1-based selected input channel of the input device (1 when
    /// no device is open).
    pub fn input_channel(&self) -> u32 {
        self.input_channel
    }

    /// Clamp a requested 1-based input channel to the selected input
    /// device's actual channel count.
    pub fn clamp_input_channel(&self, channel: u32) -> u32 {
        channel.clamp(1, self.input_channel_count.max(1))
    }

    /// Change the selected input channel while the HAL is stopped.
    /// Updates the render-state channel offset without reopening the
    /// device or re-preparing the plug-in.
    pub fn set_input_channel(&mut self, channel: u32) {
        let effective = self.clamp_input_channel(channel);
        self.input_channel = effective;
        if let Some(state) = self.render_state.as_mut() {
            state.input_channel_offset = self.input_channel_base + (effective - 1) as usize;
        }
    }

    pub fn is_running(&self) -> bool {
        self.render_state
            .as_ref()
            .map(|state| state.running.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    pub fn has_open_device(&self) -> bool {
        !self.hal.is_null() && self.device_id != 0
    }

    pub fn sample_rate(&self) -> f64 {
        if self.has_open_device() {
            self.opened_sample_rate
        } else {
            FALLBACK_SAMPLE_RATE
        }
    }

    pub fn block_size(&self) -> i32 {
        if self.has_open_device() {
            self.opened_buffer_frames as i32
        } else {
            FALLBACK_BLOCK_SIZE
        }
    }

    pub fn render_state_ptr(&self) -> *mut c_void {
        self.render_state_ptr as *mut c_void
    }

    /// The plug-in input render callback (installed by
    /// `PluginHost::prepare` with the render-state pointer).
    pub fn plugin_input_callback() -> AURenderCallback {
        plugin_input_render
    }

    // -----------------------------------------------------------------
    // HAL lifecycle
    // -----------------------------------------------------------------

    /// Open (but do not start) the HAL unit for `config`. Returns the
    /// effective (sample_rate, buffer_frames) actually in force
    /// (the device may quantize). On error no HAL unit is left open.
    pub fn open_device(&mut self, config: &DeviceState) -> Result<(f64, u32), String> {
        self.close_device();

        let devices = enumerate_devices();
        if devices.is_empty() {
            return Err("No CoreAudio devices were found.".to_string());
        }
        let output = select_output_device(&devices, config.output_device_uid.as_deref())
            .ok_or_else(|| {
                "No audio output device was found. Connect speakers or an audio \
                 interface, then reopen Audio / MIDI Settings."
                    .to_string()
            })?;
        let input = select_input_device(&devices, config.input_device_uid.as_deref(), &output);

        // Apply saved rate/buffer before opening the unit. First launch
        // (no saved state) leaves device defaults untouched.
        if config.has_saved_state {
            if let Some(rate) = config.sample_rate {
                ensure_device_nominal_sample_rate(output.id, rate);
                if let Some(inp) = input.as_ref() {
                    if inp.id != output.id {
                        ensure_device_nominal_sample_rate(inp.id, rate);
                    }
                }
            }
            if let Some(frames) = config.buffer_frames {
                ensure_device_buffer_frames(output.id, frames);
                if let Some(inp) = input.as_ref() {
                    if inp.id != output.id {
                        ensure_device_buffer_frames(inp.id, frames);
                    }
                }
            }
        }

        // Built-in microphone and speakers (and any other mismatched
        // pair) are separate devices. Combine them into a process-private
        // aggregate so the HAL unit sees one duplex device, exactly like
        // a hardware audio interface.
        let separate_input = input.as_ref().filter(|inp| inp.id != output.id).cloned();
        let hardware_id = if let Some(inp) = &separate_input {
            let aggregate = create_private_aggregate(&output, inp)?;
            self.aggregate_device_id = aggregate;
            if config.has_saved_state {
                if let Some(rate) = config.sample_rate {
                    ensure_device_nominal_sample_rate(aggregate, rate);
                }
                if let Some(frames) = config.buffer_frames {
                    ensure_device_buffer_frames(aggregate, frames);
                }
            }
            aggregate
        } else {
            output.id
        };

        let hardware = if hardware_id == output.id {
            output.clone()
        } else {
            let Some(info) = current_device_info(hardware_id) else {
                self.destroy_aggregate();
                return Err(format!(
                    "Could not read the audio device \"{}\".",
                    output.name
                ));
            };
            info
        };
        let has_input = input.is_some() && hardware.input_channels > 0;

        // Create the HAL output unit.
        let hal_desc = AudioComponentDescription {
            component_type: K_AUDIO_UNIT_TYPE_OUTPUT,
            component_sub_type: K_AUDIO_UNIT_SUB_TYPE_HAL_OUTPUT,
            component_manufacturer: K_AUDIO_UNIT_MANUFACTURER_APPLE,
            component_flags: 0,
            component_flags_mask: 0,
        };
        // SAFETY: well-formed description constant on the stack.
        let component = unsafe { AudioComponentFindNext(std::ptr::null(), &hal_desc) };
        if component.is_null() {
            self.destroy_aggregate();
            return Err("Could not find the CoreAudio HAL output unit.".to_string());
        }
        let mut hal: AudioUnitRef = std::ptr::null_mut();
        let status = unsafe { AudioComponentInstanceNew(component, &mut hal) };
        if !status_is_ok(status) || hal.is_null() {
            self.destroy_aggregate();
            return Err(format!(
                "Could not create the audio output unit: {}",
                format_osstatus(status)
            ));
        }
        self.hal = hal;

        let fail = |engine: &mut AudioEngine, msg: String| -> Result<(f64, u32), String> {
            engine.dispose_hardware();
            Err(msg)
        };

        // Enable input bus 1 (when an input device exists) + output bus 0.
        let one: u32 = 1;
        if has_input {
            let status = set_property_value::<u32>(
                hal,
                K_AUDIO_OUTPUT_UNIT_PROPERTY_ENABLE_IO,
                K_AUDIO_UNIT_SCOPE_INPUT,
                1,
                &one,
            );
            if !status_is_ok(status) {
                return fail(
                    self,
                    format!("Could not enable audio input: {}", format_osstatus(status)),
                );
            }
        }
        let status = set_property_value::<u32>(
            hal,
            K_AUDIO_OUTPUT_UNIT_PROPERTY_ENABLE_IO,
            K_AUDIO_UNIT_SCOPE_OUTPUT,
            0,
            &one,
        );
        if !status_is_ok(status) {
            return fail(
                self,
                format!("Could not enable audio output: {}", format_osstatus(status)),
            );
        }
        // NOTE: CurrentDevice is an AudioDeviceID property.
        let device_id = hardware_id;
        let status = set_property_value::<AudioDeviceID>(
            hal,
            K_AUDIO_OUTPUT_UNIT_PROPERTY_CURRENT_DEVICE,
            K_AUDIO_UNIT_SCOPE_GLOBAL,
            0,
            &device_id,
        );
        if !status_is_ok(status) {
            return fail(
                self,
                format!(
                    "Could not open audio device \"{}\": {}",
                    output.name,
                    format_osstatus(status)
                ),
            );
        }

        // Refresh device facts after applying saved rate/buffer.
        let rate = device_nominal_sample_rate(hardware_id)
            .filter(|r| *r > 0.0)
            .unwrap_or(hardware.nominal_sample_rate);
        let rate = if rate > 0.0 {
            rate
        } else {
            FALLBACK_SAMPLE_RATE
        };
        let buffer_frames = device_buffer_frames(hardware_id)
            .filter(|n| *n > 0)
            .unwrap_or(FALLBACK_BLOCK_SIZE as u32);
        let in_ch = if has_input {
            hardware.input_channels.max(1)
        } else {
            1
        };
        let out_ch = hardware.output_channels.max(1);
        // Which input channel of the chosen input device feeds the
        // plug-in. In a private aggregate the output device comes first,
        // so its input channels (if any) shift the chosen input device's
        // channels. Clamp to the chosen device's actual channel count
        // (it may have changed since the choice was saved).
        let (input_channel_base, input_channel_count) = match (&separate_input, input.as_ref()) {
            (Some(_), Some(inp)) => (output.input_channels as usize, inp.input_channels.max(1)),
            (None, Some(inp)) => (0, inp.input_channels.max(1)),
            _ => (0, 1),
        };
        let selected_input_channel = if has_input {
            config
                .input_channel
                .unwrap_or(1)
                .clamp(1, input_channel_count)
        } else {
            1
        };

        // Stream formats must match the device before initialize.
        if has_input {
            let in_format = AudioStreamBasicDescription::float32_non_interleaved(rate, in_ch);
            // Client-side format of the capture bus: scope Output, element 1.
            let status = set_property_value(
                hal,
                K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
                K_AUDIO_UNIT_SCOPE_OUTPUT,
                1,
                &in_format,
            );
            if !status_is_ok(status) {
                return fail(
                    self,
                    format!(
                        "Could not set the input format for \"{}\": {}",
                        output.name,
                        format_osstatus(status)
                    ),
                );
            }
        }
        let out_format = AudioStreamBasicDescription::float32_non_interleaved(rate, out_ch);
        // Client-side format of the playback bus: scope Input, element 0.
        let status = set_property_value(
            hal,
            K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
            K_AUDIO_UNIT_SCOPE_INPUT,
            0,
            &out_format,
        );
        if !status_is_ok(status) {
            return fail(
                self,
                format!(
                    "Could not set the output format for \"{}\": {}",
                    output.name,
                    format_osstatus(status)
                ),
            );
        }

        // Render callback (refCon = RenderState, configured at attach).
        self.ensure_render_state();
        if let Some(state) = self.render_state.as_mut() {
            state.hal_input_enabled.store(has_input, Ordering::SeqCst);
            state.input_channel_offset = input_channel_base + (selected_input_channel - 1) as usize;
        }
        let callback = AURenderCallbackStruct {
            input_proc: Some(hal_render),
            input_proc_ref_con: self.render_state_ptr as *mut c_void,
        };
        let status = set_property_value(
            hal,
            K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK,
            K_AUDIO_UNIT_SCOPE_INPUT,
            0,
            &callback,
        );
        if !status_is_ok(status) {
            return fail(
                self,
                format!(
                    "Could not install the audio render callback: {}",
                    format_osstatus(status)
                ),
            );
        }

        // SAFETY: HAL fully configured above.
        let status = unsafe { AudioUnitInitialize(hal) };
        if !status_is_ok(status) {
            return fail(
                self,
                format!(
                    "Could not open audio device \"{}\": {}",
                    output.name,
                    format_osstatus(status)
                ),
            );
        }

        self.device_id = hardware_id;
        self.output_device_id = output.id;
        self.input_device_id = input.as_ref().map(|i| i.id).unwrap_or(0);
        self.output_device_uid = Some(output.uid.clone());
        self.input_device_uid = input.as_ref().map(|i| i.uid.clone());
        self.opened_sample_rate = rate;
        self.opened_buffer_frames = buffer_frames;
        self.input_channels = in_ch as usize;
        self.output_channels = out_ch as usize;
        self.input_channel = selected_input_channel;
        self.input_channel_base = input_channel_base;
        self.input_channel_count = input_channel_count;

        // MIDI: first launch (no saved state) enables every input;
        // later launches restore the saved selection (parity with
        // AudioEngine::initialise), while still enabling sources that
        // have never been seen before.
        self.ensure_midi();
        let sources = enumerate_midi_sources();
        if config.has_saved_state {
            // Seen IDs are persisted so a disabled device that was
            // unplugged at quit stays disabled when it comes back.
            if let Some(saved_seen) = &config.midi_seen {
                self.midi_seen.extend(saved_seen.iter().copied());
            }
            if let Some(saved) = &config.midi_enabled {
                self.midi_enabled = saved.iter().copied().collect();
                self.midi_seen.extend(saved.iter().copied());
            }
            enable_new_midi_sources(&mut self.midi_seen, &mut self.midi_enabled, &sources);
        } else {
            for source in &sources {
                self.midi_enabled.insert(source.unique_id);
                self.midi_seen.insert(source.unique_id);
            }
        }
        self.connect_midi_sources(sources);

        Ok((rate, buffer_frames))
    }

    fn ensure_render_state(&mut self) {
        if self.render_state.is_none() {
            let mut boxed = Box::new(RenderState::new());
            self.render_state_ptr = &mut *boxed;
            self.render_state = Some(boxed);
        }
        if let Some(state) = self.render_state.as_mut() {
            state.hal_unit = self.hal;
        }
    }

    fn dispose_hal(&mut self) {
        if !self.hal.is_null() {
            // SAFETY: callers stop the unit first (stop/close_device/drop),
            // and uninitialize/dispose run once; pointer nulled after.
            unsafe {
                let _ = AudioUnitUninitialize(self.hal);
                let _ = AudioComponentInstanceDispose(self.hal);
            }
            self.hal = std::ptr::null_mut();
        }
        if let Some(state) = self.render_state.as_mut() {
            state.hal_unit = std::ptr::null_mut();
            state.plugin_unit = std::ptr::null_mut();
            state.hal_input_enabled.store(false, Ordering::SeqCst);
            state.running.store(false, Ordering::SeqCst);
            state.direct_output = false;
        }
    }

    fn destroy_aggregate(&mut self) {
        if self.aggregate_device_id != 0 {
            // SAFETY: id came from AudioHardwareCreateAggregateDevice
            // in this process; destroyed at most once.
            unsafe {
                let _ = AudioHardwareDestroyAggregateDevice(self.aggregate_device_id);
            }
            self.aggregate_device_id = 0;
        }
    }

    fn dispose_hardware(&mut self) {
        self.dispose_hal();
        self.destroy_aggregate();
    }

    pub fn close_device(&mut self) {
        self.stop();
        self.dispose_hardware();
        self.device_id = 0;
        self.output_device_id = 0;
        self.input_device_id = 0;
        self.output_device_uid = None;
        self.input_device_uid = None;
        self.input_channel = 1;
        self.input_channel_base = 0;
        self.input_channel_count = 1;
        self.plugin_attached = false;
        self.update_power_assertion();
    }

    /// Attach the prepared plug-in: allocate scratch buffers sized to
    /// the plug-in's buses and (re)point the render state at them.
    pub fn attach_plugin(&mut self, plugin_unit: AudioUnitRef, plugin_out: u32) {
        self.ensure_render_state();
        let out_ch = (plugin_out.max(1) as usize).min(8);
        self.input_list = Some(BufferList::new(self.input_channels.max(1), MAX_FRAMES));
        self.output_list = Some(BufferList::new(out_ch, MAX_FRAMES));
        if let (Some(state), Some(input), Some(output)) = (
            self.render_state.as_mut(),
            self.input_list.as_ref(),
            self.output_list.as_ref(),
        ) {
            state.plugin_unit = plugin_unit;
            state.input_channels = input.channels;
            for ch in 0..state.input_buffers.len() {
                state.input_buffers[ch] = if ch < input.channels {
                    input.channel_ptr(ch) as usize
                } else {
                    0
                };
            }
            state.output_channels = output.channels;
            for ch in 0..state.output_buffers.len() {
                state.output_buffers[ch] = if ch < output.channels {
                    output.channel_ptr(ch) as usize
                } else {
                    0
                };
            }
            state.input_list_ptr = input.ptr_value() as usize;
            state.output_list_ptr = output.ptr_value() as usize;
        }
        if let Some(state) = self.render_state.as_mut() {
            state.direct_output = !plugin_unit.is_null()
                && out_ch == self.output_channels
                && crate::plugin_host::bus_count(plugin_unit, K_AUDIO_UNIT_SCOPE_OUTPUT) == 1;
        }
        self.plugin_attached = !plugin_unit.is_null();
        self.update_power_assertion();
    }

    /// Detach the plug-in (port of `player.setProcessor(nullptr)`).
    /// Safe no-op when nothing is attached — including before any
    /// device was opened, exactly as the tests require.
    pub fn detach_plugin(&mut self) {
        self.plugin_attached = false;
        if let Some(state) = self.render_state.as_mut() {
            state.plugin_unit = std::ptr::null_mut();
            state.direct_output = false;
        }
        self.update_power_assertion();
    }

    pub fn is_plugin_attached(&self) -> bool {
        self.plugin_attached
    }

    /// Start the HAL. The plug-in must be attached and prepared.
    pub fn start(&mut self) -> Result<(), String> {
        if self.hal.is_null() {
            return Err("No audio device is open.".to_string());
        }
        if let Some(state) = self.render_state.as_mut() {
            state.running.store(true, Ordering::SeqCst);
        }
        // SAFETY: initialized HAL unit.
        let status = unsafe { AudioOutputUnitStart(self.hal) };
        if !status_is_ok(status) {
            if let Some(state) = self.render_state.as_mut() {
                state.running.store(false, Ordering::SeqCst);
            }
            return Err(format!(
                "Could not start audio output: {}",
                format_osstatus(status)
            ));
        }
        self.update_power_assertion();
        Ok(())
    }

    /// Stop the HAL. After this returns the render callback is
    /// quiescent, so main-thread code may read plug-in state or
    /// reconfigure (the callback-lock equivalent).
    pub fn stop(&mut self) {
        if !self.hal.is_null() {
            // SAFETY: live HAL unit; Stop on a stopped unit is a no-op.
            unsafe {
                let _ = AudioOutputUnitStop(self.hal);
            }
        }
        if let Some(state) = self.render_state.as_mut() {
            state.running.store(false, Ordering::SeqCst);
            if state.overflow_warned.swap(false, Ordering::Relaxed) {
                eprintln!(
                    "standalone_au: render block larger than scratch capacity; emitted silence"
                );
            }
        }
    }

    // -----------------------------------------------------------------
    // Power assertion (idle sleep) — port of updatePowerAssertion()
    // -----------------------------------------------------------------

    fn update_power_assertion(&mut self) {
        if self.power_assertion_id != K_IOPM_NULL_ASSERTION_ID
            && !(self.plugin_attached && self.has_open_device())
        {
            // SAFETY: held assertion id from IOPMAssertionCreateWithName.
            unsafe {
                let _ = IOPMAssertionRelease(self.power_assertion_id);
            }
            self.power_assertion_id = K_IOPM_NULL_ASSERTION_ID;
        }
    }

    /// Acquire/release the idle-sleep assertion for `plugin_name`.
    /// Called by the app layer when attachment changes (the
    /// assertion reason is the resolved plug-in name).
    pub fn acquire_power_assertion(&mut self, plugin_name: &str) {
        self.update_power_assertion();
        if self.power_assertion_id != K_IOPM_NULL_ASSERTION_ID
            || !(self.plugin_attached && self.has_open_device())
        {
            return;
        }
        let type_str = cf_string_from_str("PreventUserIdleSystemSleep");
        let name_str = cf_string_from_str(plugin_name);
        if type_str.is_null() || name_str.is_null() {
            if !type_str.is_null() {
                unsafe { CFRelease(type_str) };
            }
            if !name_str.is_null() {
                unsafe { CFRelease(name_str) };
            }
            return;
        }
        let mut new_id: u32 = K_IOPM_NULL_ASSERTION_ID;
        // SAFETY: valid CF strings; out id is a valid slot.
        let result = unsafe {
            IOPMAssertionCreateWithName(type_str, K_IOPM_ASSERTION_LEVEL_ON, name_str, &mut new_id)
        };
        unsafe {
            CFRelease(type_str);
            CFRelease(name_str);
        }
        if result == K_IO_RETURN_SUCCESS {
            self.power_assertion_id = new_id;
        }
    }

    pub fn release_power_assertion(&mut self) {
        if self.power_assertion_id != K_IOPM_NULL_ASSERTION_ID {
            unsafe {
                let _ = IOPMAssertionRelease(self.power_assertion_id);
            }
            self.power_assertion_id = K_IOPM_NULL_ASSERTION_ID;
        }
    }

    // -----------------------------------------------------------------
    // MIDI
    // -----------------------------------------------------------------

    fn ensure_midi(&mut self) {
        if !self.midi_port.is_null() {
            return;
        }
        let Some(state_ptr) = self
            .render_state
            .as_ref()
            .map(|s| &**s as *const _ as *mut c_void)
        else {
            return;
        };
        // SAFETY: state_ptr points at the boxed RenderState, which
        // lives as long as the engine. Notification/read procs only
        // ever touch the MIDI queue inside it.
        unsafe {
            let client_name = cf_string_from_str("standalone_au MIDI");
            let mut client: MIDIClientRef = std::ptr::null_mut();
            let mut status =
                MIDIClientCreate(client_name, Some(midi_notify), state_ptr, &mut client);
            if !client_name.is_null() {
                CFRelease(client_name);
            }
            if !status_is_ok(status) || client.is_null() {
                if !client.is_null() {
                    let _ = MIDIClientDispose(client);
                }
                return;
            }

            let port_name = cf_string_from_str("standalone_au Input");
            let mut port: MIDIPortRef = std::ptr::null_mut();
            status = MIDIInputPortCreate(client, port_name, midi_read, state_ptr, &mut port);
            if !port_name.is_null() {
                CFRelease(port_name);
            }
            if !status_is_ok(status) || port.is_null() {
                if !port.is_null() {
                    let _ = MIDIPortDispose(port);
                }
                let _ = MIDIClientDispose(client);
                return;
            }
            self.midi_client = client;
            self.midi_port = port;
        }
    }

    /// Current source list (refreshed on open and on change notices).
    pub fn midi_sources(&self) -> &[MidiSource] {
        &self.midi_sources
    }

    pub fn midi_enabled_ids(&self) -> Vec<i64> {
        sorted_ids(&self.midi_enabled)
    }

    fn midi_seen_ids(&self) -> Vec<i64> {
        sorted_ids(&self.midi_seen)
    }

    pub fn set_midi_enabled(&mut self, unique_id: i64, enabled: bool) {
        if enabled {
            self.midi_enabled.insert(unique_id);
        } else {
            self.midi_enabled.remove(&unique_id);
        }
        // Apply just this source: the source list was refreshed when the
        // settings window was populated, so a full re-enumeration is not needed.
        if self.midi_port.is_null() {
            return;
        }
        let Some(endpoint) = self
            .midi_sources
            .iter()
            .find(|s| s.unique_id == unique_id)
            .map(|s| s.endpoint)
        else {
            return;
        };
        if enabled {
            if !self.midi_connected.contains(&endpoint) {
                // SAFETY: endpoint came from MIDIGetSource in this process.
                let status = unsafe {
                    MIDIPortConnectSource(
                        self.midi_port,
                        endpoint as MIDIEndpointRef,
                        std::ptr::null_mut(),
                    )
                };
                if status_is_ok(status) {
                    self.midi_connected.insert(endpoint);
                }
            }
        } else if self.midi_connected.remove(&endpoint) {
            // SAFETY: endpoint came from MIDIGetSource in this process.
            unsafe {
                let _ = MIDIPortDisconnectSource(self.midi_port, endpoint as MIDIEndpointRef);
            }
        }
    }

    /// Re-scan sources and connect/disconnect to match the enabled
    /// set. Sources never seen before are enabled (newly connected
    /// devices are enabled by default). Called on the main thread.
    pub fn refresh_midi_sources(&mut self) {
        let sources = enumerate_midi_sources();
        enable_new_midi_sources(&mut self.midi_seen, &mut self.midi_enabled, &sources);
        self.connect_midi_sources(sources);
    }

    /// Update the source list and connect/disconnect ports to match
    /// `self.midi_enabled`.
    fn connect_midi_sources(&mut self, sources: Vec<MidiSource>) {
        if !self.midi_port.is_null() {
            let wanted: HashSet<usize> = sources
                .iter()
                .filter(|s| self.midi_enabled.contains(&s.unique_id))
                .map(|s| s.endpoint)
                .collect();

            // Disconnect no-longer-wanted.
            let to_disconnect: Vec<usize> =
                self.midi_connected.difference(&wanted).copied().collect();
            for endpoint in to_disconnect {
                // SAFETY: endpoint came from MIDIGetSource in this process.
                unsafe {
                    let _ = MIDIPortDisconnectSource(self.midi_port, endpoint as MIDIEndpointRef);
                }
                self.midi_connected.remove(&endpoint);
            }
            // Connect newly wanted.
            for source in &sources {
                if wanted.contains(&source.endpoint)
                    && !self.midi_connected.contains(&source.endpoint)
                {
                    // SAFETY: endpoint came from MIDIGetSource.
                    let status = unsafe {
                        MIDIPortConnectSource(
                            self.midi_port,
                            source.endpoint as MIDIEndpointRef,
                            std::ptr::null_mut(),
                        )
                    };
                    if status_is_ok(status) {
                        self.midi_connected.insert(source.endpoint);
                    }
                }
            }
        }
        self.midi_sources = sources;
    }

    /// Snapshot of the current device state for persistence,
    /// preserving fields this engine did not change.
    pub fn current_device_state(&self, previous: &DeviceState) -> DeviceState {
        DeviceState {
            output_device_uid: if self.has_open_device() {
                self.output_device_uid.clone()
            } else {
                previous.output_device_uid.clone()
            },
            input_device_uid: if self.has_open_device() {
                self.input_device_uid.clone()
            } else {
                previous.input_device_uid.clone()
            },
            input_channel: if self.has_open_device() {
                Some(self.input_channel)
            } else {
                previous.input_channel
            },
            sample_rate: if self.has_open_device() {
                Some(self.opened_sample_rate)
            } else {
                previous.sample_rate
            },
            buffer_frames: if self.has_open_device() {
                Some(self.opened_buffer_frames)
            } else {
                previous.buffer_frames
            },
            midi_enabled: Some(self.midi_enabled_ids()),
            midi_seen: if self.has_open_device() {
                Some(self.midi_seen_ids())
            } else {
                previous.midi_seen.clone()
            },
            has_saved_state: true,
        }
    }
}

fn sorted_ids(set: &HashSet<i64>) -> Vec<i64> {
    let mut ids: Vec<i64> = set.iter().copied().collect();
    ids.sort_unstable();
    ids
}

/// Insert previously unseen MIDI source IDs into `seen` and (by default)
/// enable them, without re-enabling sources the user turned off.
fn enable_new_midi_sources(
    seen: &mut HashSet<i64>,
    enabled: &mut HashSet<i64>,
    sources: &[MidiSource],
) {
    for source in sources {
        if seen.insert(source.unique_id) {
            enabled.insert(source.unique_id);
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop();
        self.release_power_assertion();
        for endpoint in std::mem::take(&mut self.midi_connected) {
            if !self.midi_port.is_null() {
                // SAFETY: connected endpoints owned by the port.
                unsafe {
                    let _ = MIDIPortDisconnectSource(self.midi_port, endpoint as MIDIEndpointRef);
                }
            }
        }
        if !self.midi_port.is_null() {
            unsafe {
                let _ = MIDIPortDispose(self.midi_port);
            }
            self.midi_port = std::ptr::null_mut();
        }
        if !self.midi_client.is_null() {
            unsafe {
                let _ = MIDIClientDispose(self.midi_client);
            }
            self.midi_client = std::ptr::null_mut();
        }
        self.dispose_hardware();
        // render_state (and its BufferList pointers) drop with self.
    }
}

// ---------------------------------------------------------------------
// Render callbacks
// ---------------------------------------------------------------------

/// HAL render callback: pull input, forward MIDI, render the
/// plug-in into the device output (directly when layouts match, via
/// scratch otherwise). Runs on the CoreAudio realtime thread.
unsafe extern "C" fn hal_render(
    ref_con: *mut c_void,
    _flags: *mut u32,
    timestamp: *const AudioTimeStamp,
    _bus: u32,
    frames: u32,
    io_data: *mut AudioBufferList,
) -> OSStatus {
    let state = ref_con as *mut RenderState;
    if state.is_null() || io_data.is_null() {
        return NO_ERR;
    }
    let frames_usize = frames as usize;
    let output_channels = {
        let list = &*io_data;
        list.m_number_buffers as usize
    };

    let zero_output = |state: &RenderState| {
        for ch in 0..state.output_channels.min(8) {
            let ptr = state.output_buffers[ch] as *mut f32;
            if !ptr.is_null() {
                zero_f32_samples(ptr, frames_usize.min(MAX_FRAMES));
            }
        }
    };

    // Relaxed is enough: `AudioOutputUnitStop` is the quiescence point
    // that orders main-thread writes against this callback.
    if !(*state).running.load(Ordering::Relaxed) || (*state).plugin_unit.is_null() {
        // Silence.
        for ch in 0..output_channels {
            let buf = buffer_mut(io_data, ch);
            if !(*buf).m_data.is_null() {
                zero_f32_samples((*buf).m_data as *mut f32, frames_usize);
            }
        }
        return NO_ERR;
    }

    if frames_usize > MAX_FRAMES {
        let _ = (*state).overflow_warned.swap(true, Ordering::Relaxed);
        for ch in 0..output_channels {
            let buf = buffer_mut(io_data, ch);
            if !(*buf).m_data.is_null() {
                zero_f32_samples((*buf).m_data as *mut f32, frames_usize);
            }
        }
        return NO_ERR;
    }

    // 1. Pull guitar input from the HAL's input bus (bus 1) into the
    //    engine-owned input list (its header pointer lives in the
    //    render state; the buffers never move while running). With no
    //    input device the scratch stays silent.
    (*state).input_frames = frames_usize;
    let input_list = (*state).input_list_ptr as *mut AudioBufferList;
    let input_enabled = (*state).hal_input_enabled.load(Ordering::Relaxed);
    if input_enabled && !(*state).hal_unit.is_null() && !input_list.is_null() {
        set_list_frame_count(input_list, (*state).input_channels, frames_usize);
        let mut flags: u32 = 0;
        let status = AudioUnitRender(
            (*state).hal_unit,
            &mut flags,
            timestamp,
            1,
            frames,
            input_list,
        );
        if !status_is_ok(status) {
            for ch in 0..(*state).input_channels.min(8) {
                let ptr = (*state).input_buffers[ch] as *mut f32;
                if !ptr.is_null() {
                    zero_f32_samples(ptr, frames_usize);
                }
            }
        }
    } else {
        for ch in 0..(*state).input_channels.min(8) {
            let ptr = (*state).input_buffers[ch] as *mut f32;
            if !ptr.is_null() {
                zero_f32_samples(ptr, frames_usize);
            }
        }
    }

    // 2. Forward queued MIDI into the plug-in before rendering. Swap
    //    the two preallocated queues; try_lock keeps the audio thread
    //    non-blocking (a contended pass is simply drained next time).
    {
        if let Ok(mut guard) = (*state).midi_queue.try_lock() {
            let queue = &mut *guard;
            std::mem::swap(&mut queue.incoming, &mut queue.pending);
            for packet in queue.pending.drain(..) {
                let bytes = &packet.data[..packet.len as usize];
                match bytes.len() {
                    3 => {
                        let _ = MusicDeviceMIDIEvent(
                            (*state).plugin_unit,
                            bytes[0],
                            bytes[1],
                            bytes[2],
                            0,
                        );
                    }
                    4.. => {
                        let _ = MusicDeviceSysEx(
                            (*state).plugin_unit,
                            bytes.as_ptr(),
                            bytes.len() as u32,
                        );
                    }
                    2 => {
                        let _ =
                            MusicDeviceMIDIEvent((*state).plugin_unit, bytes[0], bytes[1], 0, 0);
                    }
                    1 => {
                        let _ = MusicDeviceMIDIEvent((*state).plugin_unit, bytes[0], 0, 0, 0);
                    }
                    _ => {}
                }
            }
        }
    }

    // 3. Render the plug-in. When its single output bus matches the
    //    HAL output, render straight into the device buffers (one pass
    //    instead of zero-scratch + render + copy). Otherwise render to
    //    scratch and copy/adapt below.
    let use_direct = (*state).direct_output && output_channels == (*state).output_channels;
    if use_direct {
        for ch in 0..output_channels {
            let buf = buffer_mut(io_data, ch);
            if !(*buf).m_data.is_null() {
                zero_f32_samples((*buf).m_data as *mut f32, frames_usize);
            }
        }
        set_list_frame_count(io_data, output_channels, frames_usize);
        let mut flags: u32 = 0;
        let status = AudioUnitRender(
            (*state).plugin_unit,
            &mut flags,
            timestamp,
            0,
            frames,
            io_data,
        );
        if !status_is_ok(status) {
            for ch in 0..output_channels {
                let buf = buffer_mut(io_data, ch);
                if !(*buf).m_data.is_null() {
                    zero_f32_samples((*buf).m_data as *mut f32, frames_usize);
                }
            }
        }
        return NO_ERR;
    }

    for ch in 0..(*state).output_channels.min(8) {
        let ptr = (*state).output_buffers[ch] as *mut f32;
        if !ptr.is_null() {
            zero_f32_samples(ptr, frames_usize);
        }
    }
    let output_list = (*state).output_list_ptr as *mut AudioBufferList;
    if output_list.is_null() {
        return NO_ERR;
    }
    set_list_frame_count(output_list, (*state).output_channels, frames_usize);
    {
        let mut flags: u32 = 0;
        let status = AudioUnitRender(
            (*state).plugin_unit,
            &mut flags,
            timestamp,
            0,
            frames,
            output_list,
        );
        if !status_is_ok(status) {
            zero_output(&*state);
        }
    }

    // 4. Copy/adapt plug-in scratch output to the device output buffers.
    let plugin_channels = (*state).output_channels.max(1);
    for ch in 0..output_channels {
        let dst_buf = buffer_mut(io_data, ch);
        if (*dst_buf).m_data.is_null() {
            continue;
        }
        let dst = (*dst_buf).m_data as *mut f32;
        let src_ch = ch.min(plugin_channels - 1).min(7);
        let src = (*state).output_buffers[src_ch] as *const f32;
        if src.is_null() {
            zero_f32_samples(dst, frames_usize);
        } else {
            std::ptr::copy_nonoverlapping(src, dst, frames_usize);
        }
    }
    NO_ERR
}

/// Set mDataByteSize on every descriptor of a BufferList we own.
unsafe fn set_list_frame_count(list: *mut AudioBufferList, channels: usize, frames: usize) {
    let bytes = (frames.min(MAX_FRAMES) * 4) as u32;
    for ch in 0..channels.min(8) {
        let buf = buffer_mut(list, ch);
        (*buf).m_data_byte_size = bytes;
    }
}

fn zero_f32_samples(ptr: *mut f32, count: usize) {
    if !ptr.is_null() && count > 0 {
        // SAFETY: ptr valid for count floats by caller construction.
        unsafe {
            std::slice::from_raw_parts_mut(ptr, count).fill(0.0);
        }
    }
}

unsafe fn buffer_mut(list: *mut AudioBufferList, index: usize) -> *mut AudioBuffer {
    let first = std::ptr::addr_of_mut!((*list).m_buffers[0]);
    first.add(index)
}

/// Plug-in input callback: copy captured
/// device input into the plug-in's input buffers. Runs on the audio
/// thread, synchronously inside the plug-in's render.
unsafe extern "C" fn plugin_input_render(
    ref_con: *mut c_void,
    _flags: *mut u32,
    _timestamp: *const AudioTimeStamp,
    _bus: u32,
    frames: u32,
    io_data: *mut AudioBufferList,
) -> OSStatus {
    let state = ref_con as *mut RenderState;
    if state.is_null() || io_data.is_null() {
        return NO_ERR;
    }
    let frames_usize = (frames as usize).min((*state).input_frames);
    let in_channels = (*state).input_channels;
    let want_channels = (*io_data).m_number_buffers as usize;
    for ch in 0..want_channels.min(8) {
        let dst_buf = buffer_mut(io_data, ch);
        if (*dst_buf).m_data.is_null() {
            continue;
        }
        let dst = (*dst_buf).m_data as *mut f32;
        let src_ch = if in_channels == 0 {
            usize::MAX
        } else {
            ((*state).input_channel_offset + ch)
                .min(in_channels - 1)
                .min(7)
        };
        let src = if src_ch == usize::MAX {
            std::ptr::null()
        } else {
            (*state).input_buffers[src_ch] as *const f32
        };
        if src.is_null() {
            zero_f32_samples(dst, frames_usize);
        } else {
            std::ptr::copy_nonoverlapping(src, dst, frames_usize);
        }
        // Silence any remainder when the device delivered fewer
        // frames than requested (cannot happen with a single HAL,
        // but never leave stale samples behind).
        if frames_usize < frames as usize {
            zero_f32_samples(dst.add(frames_usize), frames as usize - frames_usize);
        }
    }
    NO_ERR
}

/// CoreMIDI read proc: enqueue every packet for the render thread.
unsafe extern "C" fn midi_read(
    pktlist: *const MIDIPacketList,
    ref_con: *mut c_void,
    _src_ref_con: *mut c_void,
) {
    let state = ref_con as *const RenderState;
    if state.is_null() || pktlist.is_null() {
        return;
    }
    let mut queue = match (*state).midi_queue.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let mut packet = std::ptr::addr_of!((*pktlist).packet[0]).cast_mut();
    for _ in 0..(*pktlist).num_packets {
        let len = (*packet).length as usize;
        let copy_len = len.min(MAX_MIDI_PACKET_BYTES);
        let mut buf = MidiPacketBuf {
            len: copy_len as u16,
            data: [0; MAX_MIDI_PACKET_BYTES],
        };
        std::ptr::copy_nonoverlapping((*packet).data.as_ptr(), buf.data.as_mut_ptr(), copy_len);
        // Drop the oldest packet before pushing when full, so the
        // preallocated VecDeque never grows (and allocates) here.
        if queue.incoming.len() >= MAX_QUEUED_MIDI_PACKETS {
            queue.incoming.pop_front();
        }
        queue.incoming.push_back(buf);
        packet = crate::ffi::core_midi::midi_packet_next(packet);
    }
}

/// CoreMIDI client-change notification. Any thread may call this;
/// hop to the main thread, where the app re-enumerates sources.
unsafe extern "C" fn midi_notify(_notification: *const MIDINotification, ref_con: *mut c_void) {
    crate::notify_midi_devices_changed(ref_con);
}

// ---------------------------------------------------------------------
// Device enumeration (AudioObject)
// ---------------------------------------------------------------------

fn object_property(object_id: AudioObjectID, selector: u32, scope: OSType) -> Option<Vec<u8>> {
    let address = AudioObjectPropertyAddress {
        m_selector: selector,
        m_scope: scope,
        m_element: 0,
    };
    let mut size: u32 = 0;
    // SAFETY: address valid; size query first.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(object_id, &address, 0, std::ptr::null(), &mut size)
    };
    if !status_is_ok(status) || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let mut actual = size;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object_id,
            &address,
            0,
            std::ptr::null(),
            &mut actual,
            buf.as_mut_ptr() as *mut c_void,
        )
    };
    if status_is_ok(status) {
        buf.truncate(actual as usize);
        Some(buf)
    } else {
        None
    }
}

fn object_get<T: Copy>(object_id: AudioObjectID, selector: u32, scope: OSType) -> Option<T> {
    let address = AudioObjectPropertyAddress {
        m_selector: selector,
        m_scope: scope,
        m_element: 0,
    };
    let mut value = std::mem::MaybeUninit::<T>::uninit();
    let mut size = std::mem::size_of::<T>() as u32;
    // SAFETY: value is a properly aligned buffer of exactly `size` bytes;
    // CoreAudio writes the scalar property value into it.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object_id,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            value.as_mut_ptr() as *mut c_void,
        )
    };
    if status_is_ok(status) && size as usize == std::mem::size_of::<T>() {
        // SAFETY: fully initialized by the successful call.
        Some(unsafe { value.assume_init() })
    } else {
        None
    }
}

fn object_set<T: Copy>(object_id: AudioObjectID, selector: u32, scope: OSType, value: &T) -> bool {
    let address = AudioObjectPropertyAddress {
        m_selector: selector,
        m_scope: scope,
        m_element: 0,
    };
    // SAFETY: value lives for the call.
    let status = unsafe {
        AudioObjectSetPropertyData(
            object_id,
            &address,
            0,
            std::ptr::null(),
            std::mem::size_of::<T>() as u32,
            value as *const T as *const c_void,
        )
    };
    status_is_ok(status)
}

fn object_cf_string(object_id: AudioObjectID, selector: u32, scope: OSType) -> Option<String> {
    let cf = object_get::<CFStringRef>(object_id, selector, scope)?;
    if cf.is_null() {
        return None;
    }
    let s = string_from_cf(cf);
    // SAFETY: AudioObjectGetPropertyData returns a +1 CFString.
    unsafe { CFRelease(cf) };
    Some(s)
}

pub fn enumerate_devices() -> Vec<AudioDeviceInfo> {
    let Some(bytes) = object_property(
        K_AUDIO_OBJECT_SYSTEM_OBJECT,
        K_AUDIO_HARDWARE_PROPERTY_DEVICES,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    ) else {
        return Vec::new();
    };
    let id_size = std::mem::size_of::<AudioDeviceID>();
    let count = bytes.len() / id_size;
    let mut devices = Vec::with_capacity(count);
    for i in 0..count {
        let mut id: AudioDeviceID = 0;
        // SAFETY: i is within the property buffer, which is an array of
        // AudioDeviceID.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr().add(i * id_size),
                &mut id as *mut AudioDeviceID as *mut u8,
                id_size,
            );
        }
        if let Some(info) = current_device_info(id) {
            // Hide the aggregate this process creates for separate
            // input/output devices from pickers and selection.
            if !info.uid.starts_with(PRIVATE_AGGREGATE_UID_PREFIX) {
                devices.push(info);
            }
        }
    }
    devices
}

pub fn current_device_info(id: AudioDeviceID) -> Option<AudioDeviceInfo> {
    let name = object_cf_string(
        id,
        K_AUDIO_OBJECT_PROPERTY_NAME,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    )
    .unwrap_or_else(|| format!("Device {id}"));
    let uid = object_cf_string(
        id,
        K_AUDIO_DEVICE_PROPERTY_DEVICE_UID,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    )
    .unwrap_or_default();
    let input_channels = stream_channel_count(id, K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT);
    let output_channels = stream_channel_count(id, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT);
    let nominal = device_nominal_sample_rate(id).unwrap_or(0.0);
    let available = available_sample_rates(id);
    let buffer_range = buffer_frame_range(id);
    Some(AudioDeviceInfo {
        id,
        uid,
        name,
        input_channels,
        output_channels,
        nominal_sample_rate: nominal,
        available_sample_rates: available,
        buffer_range,
    })
}

fn stream_channel_count(device_id: AudioDeviceID, scope: OSType) -> u32 {
    let Some(bytes) = object_property(
        device_id,
        K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION,
        scope,
    ) else {
        return 0;
    };
    if bytes.len() < 4 {
        return 0;
    }
    let mut total = 0u32;
    // SAFETY: bytes is an AudioBufferList laid out as
    // (u32 count, buffers...); walk descriptors within bounds.
    unsafe {
        let list = bytes.as_ptr() as *const AudioBufferList;
        let count = (*list).m_number_buffers as usize;
        let first = std::ptr::addr_of!((*list).m_buffers[0]);
        for i in 0..count {
            let offset = i * std::mem::size_of::<AudioBuffer>();
            if offset + std::mem::size_of::<AudioBuffer>() > bytes.len() {
                break;
            }
            let buf = first.add(i);
            total += (*buf).m_number_channels;
        }
    }
    total
}

pub fn device_nominal_sample_rate(id: AudioDeviceID) -> Option<f64> {
    object_get::<f64>(
        id,
        K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    )
}

pub fn set_device_nominal_sample_rate(id: AudioDeviceID, rate: f64) -> bool {
    object_set(
        id,
        K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        &rate,
    )
}

fn ensure_device_nominal_sample_rate(id: AudioDeviceID, rate: f64) {
    if !matches!(device_nominal_sample_rate(id), Some(current) if (current - rate).abs() < 0.01) {
        let _ = set_device_nominal_sample_rate(id, rate);
    }
}

pub fn device_buffer_frames(id: AudioDeviceID) -> Option<u32> {
    object_get::<u32>(
        id,
        K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    )
}

pub fn set_device_buffer_frames(id: AudioDeviceID, frames: u32) -> bool {
    object_set(
        id,
        K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        &frames,
    )
}

fn ensure_device_buffer_frames(id: AudioDeviceID, frames: u32) {
    if device_buffer_frames(id) != Some(frames) {
        let _ = set_device_buffer_frames(id, frames);
    }
}

fn buffer_frame_range(id: AudioDeviceID) -> (u32, u32) {
    object_get::<AudioValueRange>(
        id,
        K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE_RANGE,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    )
    .map(|r| (r.m_minimum as u32, r.m_maximum as u32))
    .unwrap_or((64, 4096))
}

fn available_sample_rates(id: AudioDeviceID) -> Vec<f64> {
    let Some(bytes) = object_property(
        id,
        K_AUDIO_DEVICE_PROPERTY_AVAILABLE_NOMINAL_SAMPLE_RATES,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    ) else {
        return Vec::new();
    };
    let count = bytes.len() / std::mem::size_of::<AudioValueRange>();
    let mut rates = Vec::new();
    for i in 0..count {
        let mut range = AudioValueRange::default();
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes
                    .as_ptr()
                    .add(i * std::mem::size_of::<AudioValueRange>()),
                &mut range as *mut _ as *mut u8,
                std::mem::size_of::<AudioValueRange>(),
            );
        }
        // Contiguous range (min == max) is the common discrete case;
        // expand stepped ranges in whole-Hz steps only when small.
        if (range.m_minimum - range.m_maximum).abs() < 0.01 {
            rates.push(range.m_minimum);
        } else if range.m_maximum > range.m_minimum {
            let mut r = range.m_minimum;
            while r <= range.m_maximum + 0.01 {
                rates.push(r);
                r += 1.0;
                if rates.len() > 64 {
                    break;
                }
            }
        }
    }
    rates.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    rates.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    rates
}

fn default_device_id(selector: u32) -> Option<AudioDeviceID> {
    object_get::<AudioDeviceID>(
        K_AUDIO_OBJECT_SYSTEM_OBJECT,
        selector,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    )
}

fn select_output_device(
    devices: &[AudioDeviceInfo],
    saved_uid: Option<&str>,
) -> Option<AudioDeviceInfo> {
    let usable = |d: &AudioDeviceInfo| d.output_channels > 0;
    if let Some(uid) = saved_uid {
        if let Some(found) = devices.iter().find(|d| usable(d) && d.uid == uid) {
            return Some(found.clone());
        }
    }
    if let Some(id) = default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE) {
        if let Some(found) = devices.iter().find(|d| usable(d) && d.id == id) {
            return Some(found.clone());
        }
    }
    devices.iter().find(|d| usable(d)).cloned()
}

fn select_input_device(
    devices: &[AudioDeviceInfo],
    saved_uid: Option<&str>,
    output: &AudioDeviceInfo,
) -> Option<AudioDeviceInfo> {
    let usable = |d: &AudioDeviceInfo| d.input_channels > 0;
    if let Some(uid) = saved_uid {
        if let Some(found) = devices.iter().find(|d| usable(d) && d.uid == uid) {
            return Some(found.clone());
        }
    }
    // Prefer the output device when it is a duplex interface (e.g. a
    // USB audio interface chosen as output): its inputs follow the
    // selected output instead of the system default microphone.
    if output.input_channels > 0 {
        return Some(output.clone());
    }
    if let Some(id) = default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE) {
        if let Some(found) = devices.iter().find(|d| usable(d) && d.id == id) {
            return Some(found.clone());
        }
    }
    devices.iter().find(|d| usable(d)).cloned()
}

/// Build a process-private aggregate device combining `output` (also
/// the clock/main subdevice so H/W timing follows playback) with
/// `input`. The device disappears when destroyed or if the process dies.
fn create_private_aggregate(
    output: &AudioDeviceInfo,
    input: &AudioDeviceInfo,
) -> Result<AudioDeviceID, String> {
    static AGGREGATE_COUNTER: AtomicU64 = AtomicU64::new(1);
    let aggregate_uid = format!(
        "{PRIVATE_AGGREGATE_UID_PREFIX}.{}.{}",
        std::process::id(),
        AGGREGATE_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let aggregate_name = "standalone_au Aggregate";
    // SAFETY: all CF objects created below are kept alive in `owned`
    // until AudioHardwareCreateAggregateDevice returns (the mutable
    // containers use NULL callbacks and do not retain their members).
    struct CfObjects(Vec<*const c_void>);
    impl Drop for CfObjects {
        fn drop(&mut self) {
            for cf in self.0.drain(..) {
                // SAFETY: each entry was created +1 by this function.
                unsafe { CFRelease(cf) };
            }
        }
    }
    unsafe {
        let mut owned = CfObjects(Vec::new());
        let set_string = |dict: *mut c_void, key: &str, value: &str, owned: &mut CfObjects| {
            let key_cf = cf_string_from_str(key);
            let value_cf = cf_string_from_str(value);
            if !key_cf.is_null() {
                owned.0.push(key_cf);
            }
            if !value_cf.is_null() {
                owned.0.push(value_cf);
            }
            if !key_cf.is_null() && !value_cf.is_null() {
                CFDictionarySetValue(dict as CFMutableDictionaryRef, key_cf, value_cf);
            }
        };

        let desc = CFDictionaryCreateMutable(
            K_CF_ALLOCATOR_DEFAULT,
            0,
            std::ptr::null(),
            std::ptr::null(),
        );
        if desc.is_null() {
            return Err("Could not create the aggregate audio device.".to_string());
        }
        owned.0.push(desc as *const c_void);

        let subdevices = CFArrayCreateMutable(K_CF_ALLOCATOR_DEFAULT, 0, std::ptr::null());
        if subdevices.is_null() {
            return Err("Could not create the aggregate audio device.".to_string());
        }
        owned.0.push(subdevices as *const c_void);

        // Main/output first, input second.
        for device in [output, input] {
            let sub = CFDictionaryCreateMutable(
                K_CF_ALLOCATOR_DEFAULT,
                0,
                std::ptr::null(),
                std::ptr::null(),
            );
            if sub.is_null() {
                return Err("Could not create the aggregate audio device.".to_string());
            }
            owned.0.push(sub as *const c_void);
            set_string(sub, SUBDEVICE_KEY_UID, &device.uid, &mut owned);
            CFArrayAppendValue(subdevices, sub);
        }

        set_string(desc, AGGREGATE_KEY_NAME, aggregate_name, &mut owned);
        set_string(desc, AGGREGATE_KEY_UID, &aggregate_uid, &mut owned);
        let list_key = cf_string_from_str(AGGREGATE_KEY_SUBDEVICE_LIST);
        if !list_key.is_null() {
            owned.0.push(list_key);
            CFDictionarySetValue(desc, list_key, subdevices);
        }
        set_string(desc, AGGREGATE_KEY_MAIN_SUBDEVICE, &output.uid, &mut owned);
        set_string(desc, AGGREGATE_KEY_CLOCK_DEVICE, &output.uid, &mut owned);
        let private_key = cf_string_from_str(AGGREGATE_KEY_IS_PRIVATE);
        if !private_key.is_null() {
            owned.0.push(private_key);
            CFDictionarySetValue(desc, private_key, kCFBooleanTrue);
        }

        let mut aggregate: AudioDeviceID = 0;
        let status = AudioHardwareCreateAggregateDevice(desc as CFDictionaryRef, &mut aggregate);
        drop(owned);
        if status_is_ok(status) && aggregate != 0 {
            Ok(aggregate)
        } else {
            Err(format!(
                "Could not combine input \"{}\" and output \"{}\" into an aggregate audio device: {}",
                input.name,
                output.name,
                format_osstatus(status)
            ))
        }
    }
}

// ---------------------------------------------------------------------
// MIDI source enumeration
// ---------------------------------------------------------------------

pub fn enumerate_midi_sources() -> Vec<MidiSource> {
    let count = unsafe { MIDIGetNumberOfSources() };
    let mut sources = Vec::new();
    for i in 0..count {
        // SAFETY: index in range per MIDIGetNumberOfSources.
        let endpoint = unsafe { MIDIGetSource(i) };
        if endpoint.is_null() {
            continue;
        }
        let name_key = cf_string_from_str(K_MIDI_PROPERTY_NAME);
        let mut name_cf: CFStringRef = std::ptr::null();
        let mut unique_id: i64 = i;
        if !name_key.is_null() {
            // SAFETY: endpoint is a MIDIEndpointRef (CF object).
            unsafe {
                let _ = MIDIObjectGetStringProperty(endpoint, name_key, &mut name_cf);
            }
        }
        let id_key = cf_string_from_str(K_MIDI_PROPERTY_UNIQUE_ID);
        if !id_key.is_null() {
            unsafe {
                let _ = MIDIObjectGetIntegerProperty(endpoint, id_key, &mut unique_id);
            }
            unsafe { CFRelease(id_key) };
        }
        if !name_key.is_null() {
            unsafe { CFRelease(name_key) };
        }
        let name = if name_cf.is_null() {
            format!("MIDI Source {}", i + 1)
        } else {
            let s = string_from_cf(name_cf);
            unsafe { CFRelease(name_cf) };
            if s.is_empty() {
                format!("MIDI Source {}", i + 1)
            } else {
                s
            }
        };
        sources.push(MidiSource {
            endpoint: endpoint as usize,
            unique_id,
            name,
        });
    }
    sources
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(unique_id: i64) -> MidiSource {
        MidiSource {
            endpoint: unique_id as usize,
            unique_id,
            name: format!("Source {unique_id}"),
        }
    }

    #[test]
    fn new_midi_sources_are_enabled_without_reenabling_disabled_ones() {
        let mut seen: HashSet<i64> = [1, 10].into_iter().collect();
        let mut enabled: HashSet<i64> = [10].into_iter().collect();
        // 1 was seen before (and disabled by the user); 20 is brand new.
        enable_new_midi_sources(
            &mut seen,
            &mut enabled,
            &[source(1), source(10), source(20)],
        );
        assert!(seen.contains(&1));
        assert!(seen.contains(&20));
        assert!(!enabled.contains(&1));
        assert!(enabled.contains(&10));
        assert!(enabled.contains(&20));
    }

    #[test]
    fn input_channel_update_adjusts_render_offset_and_clamps() {
        let mut engine = AudioEngine::new();
        engine.input_channel_base = 2;
        engine.input_channel_count = 3;
        engine.ensure_render_state();
        engine.set_input_channel(2);
        assert_eq!(engine.input_channel(), 2);
        assert_eq!(
            engine.render_state.as_ref().unwrap().input_channel_offset,
            3
        );
        engine.set_input_channel(99);
        assert_eq!(engine.input_channel(), 3);
        assert_eq!(
            engine.render_state.as_ref().unwrap().input_channel_offset,
            4
        );
    }
}
