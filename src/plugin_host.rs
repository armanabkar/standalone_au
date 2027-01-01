//! Creation and ownership of the single bundled AU instance.
//!
//! Lifetime contract: the instance must outlive both the editor
//! shown in the window and any attachment to the audio engine.
//! `AppState` orders teardown accordingly (editor dropped, engine
//! detached/stopped, then the host) and all calls happen on the
//! main thread. The only exception is the render path, which
//! happens inside CoreAudio callbacks driven by the engine.
//!
//! Configuration that is illegal after `AudioUnitInitialize` —
//! above all forcing the first input bus to mono — happens in
//! [`PluginHost::load`], before the instance is prepared or
//! attached to the engine.

use std::ffi::c_void;
use std::path::Path;

use crate::bundled_audio_unit::{bundled_component, register_bundled_audio_unit};
use crate::ffi::*;

pub struct PluginHost {
    unit: AudioUnitRef,
    sample_rate: f64,
    prepared: bool,
    /// Set once load() succeeded; guards double-load.
    loaded: bool,
    input_channels: u32,
    output_channels: u32,
}

impl Default for PluginHost {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginHost {
    pub fn new() -> Self {
        Self {
            unit: std::ptr::null_mut(),
            sample_rate: 0.0,
            prepared: false,
            loaded: false,
            input_channels: 0,
            output_channels: 0,
        }
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn is_prepared(&self) -> bool {
        self.prepared
    }

    /// Raw AudioUnit handle (for the engine and editor creation).
    pub fn unit(&self) -> AudioUnitRef {
        self.unit
    }

    pub fn output_channels(&self) -> u32 {
        self.output_channels
    }

    /// Register, instantiate and configure (but do not yet prepare)
    /// the bundled plug-in. `plugin_name` is used in error strings,
    /// (the resolved plug-in name).
    pub fn load(
        &mut self,
        plugin_bundle: &Path,
        sample_rate: f64,
        block_size: i32,
        plugin_name: &str,
    ) -> Result<(), String> {
        if self.loaded {
            return Err(format!(
                "{plugin_name} Audio Unit instance is already loaded."
            ));
        }
        if sample_rate <= 0.0 || block_size <= 0 {
            return Err(
                "Cannot create the Audio Unit instance with an invalid sample rate or block size."
                    .to_string(),
            );
        }
        let is_component_dir = plugin_bundle.is_dir()
            && plugin_bundle
                .extension()
                .map(|e| e == "component")
                .unwrap_or(false);
        if !is_component_dir {
            return Err(format!(
                "The bundled {plugin_name} Audio Unit is not a valid .component bundle."
            ));
        }

        // Registration failures propagate unchanged to the caller.
        register_bundled_audio_unit(plugin_bundle)?;

        // Instantiate the exact component registered from the
        // app-bundled copy — never a global lookup.
        let description = crate::bundled_audio_unit::bundled_description().ok_or_else(|| {
            format!("Could not create the {plugin_name} Audio Unit instance: no bundled component is registered")
        })?;
        let component = bundled_component(&description).ok_or_else(|| {
            format!("Could not create the {plugin_name} Audio Unit instance: no bundled component is registered")
        })?;

        let mut unit: AudioUnitRef = std::ptr::null_mut();
        // SAFETY: component is the retained registration; out param
        // is a valid slot.
        let status = unsafe { AudioComponentInstanceNew(component, &mut unit) };
        if !status_is_ok(status) || unit.is_null() {
            return Err(format!(
                "Could not create the {plugin_name} Audio Unit instance: {}",
                format_osstatus(status)
            ));
        }
        self.unit = unit;
        self.sample_rate = sample_rate;

        self.force_first_input_bus_mono();

        self.input_channels = bus_channels(unit, K_AUDIO_UNIT_SCOPE_INPUT, 0);
        self.output_channels = primary_output_channels(unit);

        // An output bus is required to produce sound. An output-only
        // plug-in is still valid: the engine feeds silence to any
        // missing inputs.
        if self.output_channels < 1 {
            self.dispose_instance();
            return Err(format!("{plugin_name} did not expose an audio output bus."));
        }

        self.loaded = true;
        Ok(())
    }

    /// Amp sims take a mono guitar in. Force the first input bus to
    /// mono so a stereo-input plug-in does not end up with a silent
    /// second channel, but skip the reconfiguration entirely when it
    /// is already mono (the normal case).
    ///
    /// WARNING: this must stay here, before prepare()/attach.
    /// `AudioUnitInitialize` (called by prepare) makes bus
    /// reconfiguration illegal afterwards.
    fn force_first_input_bus_mono(&mut self) {
        let unit = self.unit;
        if unit.is_null() {
            return;
        }
        let Some(format_desc) = get_property::<AudioStreamBasicDescription>(
            unit,
            K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
            K_AUDIO_UNIT_SCOPE_INPUT,
            0,
        ) else {
            return; // no (readable) input bus: nothing to force
        };
        if format_desc.m_channels_per_frame == 1 {
            return;
        }
        let rate = if format_desc.m_sample_rate > 0.0 {
            format_desc.m_sample_rate
        } else {
            self.sample_rate
        };
        let mono = AudioStreamBasicDescription::float32_non_interleaved(rate, 1);
        // SAFETY: unit valid and not yet initialized.
        let status = unsafe {
            AudioUnitSetProperty(
                unit,
                K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
                K_AUDIO_UNIT_SCOPE_INPUT,
                0,
                &mono as *const _ as *const c_void,
                std::mem::size_of::<AudioStreamBasicDescription>() as u32,
            )
        };
        if !status_is_ok(status) {
            eprintln!(
                "standalone_au: could not reconfigure the first input bus to mono ({})",
                format_osstatus(status)
            );
            return;
        }
        // Best effort: tell the unit the layout really is mono.
        let layout = AudioChannelLayout {
            m_channel_layout_tag: K_AUDIO_CHANNEL_LAYOUT_TAG_MONO,
            m_channel_bitmap: 0,
            m_number_channel_descriptions: 0,
        };
        let _ = set_property_value(
            unit,
            K_AUDIO_UNIT_PROPERTY_AUDIO_CHANNEL_LAYOUT,
            K_AUDIO_UNIT_SCOPE_INPUT,
            0,
            &layout,
        );
    }

    /// Current plug-in state as persisted bytes (the ClassInfo
    /// property list, XML format). Empty when unavailable.
    /// Callers must stop the audio callbacks first (the engine's
    /// stop is the synchronization point).
    pub fn get_state(&self) -> Vec<u8> {
        if self.unit.is_null() {
            return Vec::new();
        }
        // SAFETY: read-only property fetch on a live instance.
        let mut size: u32 = 0;
        let mut writable = false;
        let status = unsafe {
            AudioUnitGetPropertyInfo(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_CLASS_INFO,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                &mut size,
                &mut writable,
            )
        };
        if !status_is_ok(status) || size == 0 {
            return Vec::new();
        }
        let mut plist_ref: CFPropertyListRef = std::ptr::null();
        let mut actual = std::mem::size_of::<CFPropertyListRef>() as u32;
        let status = unsafe {
            AudioUnitGetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_CLASS_INFO,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                &mut plist_ref as *mut _ as *mut c_void,
                &mut actual,
            )
        };
        if !status_is_ok(status) || plist_ref.is_null() {
            return Vec::new();
        }
        let data = unsafe {
            CFPropertyListCreateData(
                K_CF_ALLOCATOR_DEFAULT,
                plist_ref,
                K_CF_PROPERTY_LIST_XML_V1,
                0,
                std::ptr::null_mut(),
            )
        };
        unsafe { CFRelease(plist_ref) };
        if data.is_null() {
            return Vec::new();
        }
        let bytes = unsafe {
            let len = CFDataGetLength(data) as usize;
            let ptr = CFDataGetBytePtr(data);
            if ptr.is_null() || len == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(ptr, len).to_vec()
            }
        };
        unsafe { CFRelease(data) };
        bytes
    }

    /// Restore plug-in state. No lock needed before prepare(): the
    /// instance is not attached to the engine yet, so the audio
    /// thread cannot be processing. Do not call this while running.
    pub fn set_state(&self, bytes: &[u8]) {
        if self.unit.is_null() || bytes.is_empty() {
            return;
        }
        if bytes.len() > i32::MAX as usize {
            return;
        }
        // SAFETY: bytes live for the whole call; CF objects released
        // on every path.
        unsafe {
            let data = CFDataCreate(K_CF_ALLOCATOR_DEFAULT, bytes.as_ptr(), bytes.len() as i64);
            if data.is_null() {
                return;
            }
            let plist = CFPropertyListCreateWithData(
                K_CF_ALLOCATOR_DEFAULT,
                data,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            CFRelease(data);
            if plist.is_null() {
                return;
            }
            let size = std::mem::size_of::<CFPropertyListRef>() as u32;
            let _ = AudioUnitSetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_CLASS_INFO,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                &plist as *const _ as *const c_void,
                size,
            );
            CFRelease(plist);
        }
    }

    /// Prepare the unit for rendering at `sample_rate`/`block_size`:
    /// set per-bus sample rates and formats, install the engine's
    /// input render callback, set MaximumFramesPerSlice, initialize.
    /// `input_ref_con` is handed to the input callback verbatim.
    pub fn prepare(
        &mut self,
        sample_rate: f64,
        block_size: i32,
        input_callback: AURenderCallback,
        input_ref_con: *mut c_void,
    ) -> Result<(), String> {
        if self.unit.is_null() {
            return Err("Audio Unit instance is not loaded.".to_string());
        }
        if self.prepared {
            self.unprepare();
        }
        let unit = self.unit;

        let input_buses = bus_count(unit, K_AUDIO_UNIT_SCOPE_INPUT);
        let output_buses = bus_count(unit, K_AUDIO_UNIT_SCOPE_OUTPUT);

        for bus in 0..input_buses {
            // Sample rate first (legal before initialize on AUv2).
            let _ = set_property_value::<f64>(
                unit,
                K_AUDIO_UNIT_PROPERTY_SAMPLE_RATE,
                K_AUDIO_UNIT_SCOPE_INPUT,
                bus,
                &sample_rate,
            );
            let channels = if bus == 0 {
                // First input bus was forced mono in load(); keep it
                // mono even if the unit's default disagrees.
                let current = get_property::<AudioStreamBasicDescription>(
                    unit,
                    K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
                    K_AUDIO_UNIT_SCOPE_INPUT,
                    bus,
                )
                .map(|f| f.m_channels_per_frame)
                .unwrap_or(self.input_channels);
                if current == 0 {
                    1
                } else {
                    current
                }
            } else {
                bus_channels(unit, K_AUDIO_UNIT_SCOPE_INPUT, bus)
            };
            let format =
                AudioStreamBasicDescription::float32_non_interleaved(sample_rate, channels.max(1));
            let _ = set_property_value(
                unit,
                K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
                K_AUDIO_UNIT_SCOPE_INPUT,
                bus,
                &format,
            );
            // Input callback: the engine copies captured input here.
            let callback = AURenderCallbackStruct {
                input_proc: Some(input_callback),
                input_proc_ref_con: input_ref_con,
            };
            let _ = set_property_value(
                unit,
                K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK,
                K_AUDIO_UNIT_SCOPE_INPUT,
                bus,
                &callback,
            );
        }

        for bus in 0..output_buses {
            let _ = set_property_value::<f64>(
                unit,
                K_AUDIO_UNIT_PROPERTY_SAMPLE_RATE,
                K_AUDIO_UNIT_SCOPE_OUTPUT,
                bus,
                &sample_rate,
            );
            let channels = bus_channels(unit, K_AUDIO_UNIT_SCOPE_OUTPUT, bus).max(1);
            let format =
                AudioStreamBasicDescription::float32_non_interleaved(sample_rate, channels);
            let _ = set_property_value(
                unit,
                K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
                K_AUDIO_UNIT_SCOPE_OUTPUT,
                bus,
                &format,
            );
        }

        // Re-read totals after reconfiguration.
        self.input_channels = total_channels(unit, K_AUDIO_UNIT_SCOPE_INPUT);
        self.output_channels = primary_output_channels(unit);
        if self.output_channels < 1 {
            return Err("plug-in did not expose an audio output bus after reconfiguration".into());
        }

        let frames = block_size.max(1) as u32;
        let _ = set_property_value::<u32>(
            unit,
            K_AUDIO_UNIT_PROPERTY_MAXIMUM_FRAMES_PER_SLICE,
            K_AUDIO_UNIT_SCOPE_GLOBAL,
            0,
            &frames,
        );

        // SAFETY: unit fully configured above, not yet initialized.
        let status = unsafe { AudioUnitInitialize(unit) };
        if !status_is_ok(status) {
            return Err(format!(
                "AudioUnitInitialize failed: {}",
                format_osstatus(status)
            ));
        }
        self.prepared = true;
        self.sample_rate = sample_rate;
        Ok(())
    }

    pub fn unprepare(&mut self) {
        if self.prepared && !self.unit.is_null() {
            // SAFETY: prepared unit; reset then uninitialize mirrors
            // (releaseResources).
            unsafe {
                let _ = AudioUnitReset(self.unit, K_AUDIO_UNIT_SCOPE_GLOBAL, 0);
                let _ = AudioUnitUninitialize(self.unit);
            }
            self.prepared = false;
        }
    }

    /// Unprepare and dispose the instance (shutdown path).
    pub fn dispose(&mut self) {
        self.dispose_instance();
    }

    fn dispose_instance(&mut self) {
        self.unprepare();
        if !self.unit.is_null() {
            // SAFETY: live instance, disposed exactly once here.
            unsafe {
                let _ = AudioComponentInstanceDispose(self.unit);
            }
            self.unit = std::ptr::null_mut();
        }
        self.loaded = false;
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.dispose_instance();
    }
}

pub fn bus_count(unit: AudioUnitRef, scope: u32) -> u32 {
    get_property::<u32>(unit, K_AUDIO_UNIT_PROPERTY_ELEMENT_COUNT, scope, 0).unwrap_or(0)
}

pub fn bus_channels(unit: AudioUnitRef, scope: u32, bus: u32) -> u32 {
    get_property::<AudioStreamBasicDescription>(
        unit,
        K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
        scope,
        bus,
    )
    .map(|f| f.m_channels_per_frame)
    .unwrap_or(0)
}

fn total_channels(unit: AudioUnitRef, scope: u32) -> u32 {
    (0..bus_count(unit, scope))
        .map(|bus| bus_channels(unit, scope, bus))
        .sum()
}

/// Channel count of the primary (bus 0) output bus. The engine renders
/// only output bus 0; summing across buses would size the render buffer
/// list larger than bus 0 expects for multi-output plug-ins.
fn primary_output_channels(unit: AudioUnitRef) -> u32 {
    bus_channels(unit, K_AUDIO_UNIT_SCOPE_OUTPUT, 0)
}
