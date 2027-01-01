//! Runtime state files in `~/Library/<plug-in name>/`:
//! `audio-device.toml` (device/sample-rate/buffer/MIDI choices) and
//! `plugin-state.bin` (the plug-in's saved ClassInfo). Deleting the
//! folder resets the app to defaults.

use std::fs;
use std::path::{Path, PathBuf};

/// Characters that are not
/// legal in a file name (`\ / : * ? " < > |` and control characters)
/// become underscores.
pub fn create_legal_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// `~/Library/<plug-in name>/` — the settings directory. Deleting it
/// resets the app (device choices and plug-in state).
pub fn settings_directory(plugin_name: &str) -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Library")
        .join(create_legal_file_name(plugin_name))
}

pub fn audio_device_state_file(plugin_name: &str) -> PathBuf {
    settings_directory(plugin_name).join("audio-device.toml")
}

pub fn plugin_state_file(plugin_name: &str) -> PathBuf {
    settings_directory(plugin_name).join("plugin-state.bin")
}

/// Saved audio/MIDI choices. `None` fields mean "no saved value":
/// on first launch the app leaves sample rate / buffer at the device
/// defaults and enables every MIDI input (see the engine's first-launch rule).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceState {
    pub output_device_uid: Option<String>,
    pub input_device_uid: Option<String>,
    /// 1-based input channel of the input device (None = first/1).
    pub input_channel: Option<u32>,
    pub sample_rate: Option<f64>,
    pub buffer_frames: Option<u32>,
    /// Enabled MIDI source unique IDs. `None` = nothing saved yet.
    pub midi_enabled: Option<Vec<i64>>,
    /// Every MIDI source unique ID ever seen, so a disabled device that
    /// was unplugged at quit is not auto-enabled when it comes back.
    pub midi_seen: Option<Vec<i64>>,
    /// True when a state file existed and parsed with a DEVICESETUP
    /// equivalent (i.e. any content at all).
    pub has_saved_state: bool,
}

impl DeviceState {
    pub fn load(plugin_name: &str) -> Self {
        let path = audio_device_state_file(plugin_name);
        let Ok(text) = fs::read_to_string(&path) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub fn save(&self, plugin_name: &str) -> Result<(), String> {
        let dir = settings_directory(plugin_name);
        fs::create_dir_all(&dir).map_err(|e| format!("could not create {dir:?}: {e}"))?;
        let path = audio_device_state_file(plugin_name);
        write_atomic(&path, self.to_toml().as_bytes())
    }

    pub fn to_toml(&self) -> String {
        let mut out = String::from("# standalone_au audio/MIDI settings.\n# Deleting this file (or its folder) resets the app to defaults.\n");
        if let Some(uid) = &self.output_device_uid {
            out.push_str(&format!("output_device_uid = {}\n", toml_string(uid)));
        }
        if let Some(uid) = &self.input_device_uid {
            out.push_str(&format!("input_device_uid = {}\n", toml_string(uid)));
        }
        if let Some(channel) = self.input_channel {
            out.push_str(&format!("input_channel = {channel}\n"));
        }
        if let Some(rate) = self.sample_rate {
            out.push_str(&format!("sample_rate = {}\n", format_sample_rate(rate)));
        }
        if let Some(frames) = self.buffer_frames {
            out.push_str(&format!("buffer_frames = {frames}\n"));
        }
        if let Some(enabled) = &self.midi_enabled {
            let ids: Vec<String> = enabled.iter().map(|id| id.to_string()).collect();
            out.push_str(&format!("midi_enabled = [{}]\n", ids.join(", ")));
        }
        if let Some(seen) = &self.midi_seen {
            let ids: Vec<String> = seen.iter().map(|id| id.to_string()).collect();
            out.push_str(&format!("midi_seen = [{}]\n", ids.join(", ")));
        }
        out
    }

    pub fn parse(text: &str) -> Self {
        let mut state = DeviceState {
            has_saved_state: true,
            ..DeviceState::default()
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            match key {
                "output_device_uid" => {
                    state.output_device_uid = parse_toml_string(value);
                }
                "input_device_uid" => {
                    state.input_device_uid = parse_toml_string(value);
                }
                "input_channel" => {
                    state.input_channel = value.parse::<u32>().ok().filter(|n| *n >= 1);
                }
                // Older state files had a single device; use it for both
                // unless the newer per-direction keys are present.
                "device_uid" => {
                    let uid = parse_toml_string(value);
                    if state.output_device_uid.is_none() {
                        state.output_device_uid = uid.clone();
                    }
                    if state.input_device_uid.is_none() {
                        state.input_device_uid = uid;
                    }
                }
                "sample_rate" => {
                    state.sample_rate = value.parse::<f64>().ok().filter(|r| *r > 0.0);
                }
                "buffer_frames" => {
                    state.buffer_frames = value.parse::<u32>().ok().filter(|n| *n > 0);
                }
                "midi_enabled" => {
                    state.midi_enabled = Some(parse_id_list(value));
                }
                "midi_seen" => {
                    state.midi_seen = Some(parse_id_list(value));
                }
                _ => {}
            }
        }
        state
    }
}

fn parse_id_list(value: &str) -> Vec<i64> {
    let inner = value.trim().trim_start_matches('[').trim_end_matches(']');
    inner
        .split(',')
        .filter_map(|part| part.trim().parse::<i64>().ok())
        .collect()
}

pub(crate) fn format_sample_rate(rate: f64) -> String {
    if rate.fract() == 0.0 {
        format!("{}", rate as i64)
    } else {
        format!("{rate}")
    }
}

fn toml_string(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn parse_toml_string(value: &str) -> Option<String> {
    let value = value.trim();
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// Read the saved plug-in state (empty when absent/unreadable).
pub fn load_plugin_state(plugin_name: &str) -> Vec<u8> {
    fs::read(plugin_state_file(plugin_name)).unwrap_or_default()
}

/// Persist plug-in state bytes. Empty state writes nothing, matching
/// the empty-state guard.
pub fn save_plugin_state(plugin_name: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Ok(());
    }
    let dir = settings_directory(plugin_name);
    fs::create_dir_all(&dir).map_err(|e| format!("could not create {dir:?}: {e}"))?;
    let path = plugin_state_file(plugin_name);
    write_atomic(&path, bytes)
}

/// Write through a temporary sibling file and rename, so a crash mid-write
/// cannot leave a half-written state file behind.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("invalid state file path: {path:?}"))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state");
    let tmp = dir.join(format!(".{file_name}.tmp.{}", std::process::id()));
    if let Err(error) = fs::write(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write {path:?}: {error}"));
    }
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write {path:?}: {error}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legal_file_name_replaces_illegal_characters() {
        assert_eq!(
            create_legal_file_name("Archetype Gojira X"),
            "Archetype Gojira X"
        );
        assert_eq!(create_legal_file_name("a/b:c?d\"e"), "a_b_c_d_e");
        assert_eq!(create_legal_file_name("a\tb"), "a_b");
    }

    #[test]
    fn device_state_round_trips() {
        let state = DeviceState {
            output_device_uid: Some("BuiltInSpeakerDevice".into()),
            input_device_uid: Some("BuiltInMicrophoneDevice".into()),
            input_channel: Some(2),
            sample_rate: Some(48000.0),
            buffer_frames: Some(256),
            midi_enabled: Some(vec![10, 20, -3]),
            midi_seen: Some(vec![10, 20, -3, 99]),
            has_saved_state: true,
        };
        let parsed = DeviceState::parse(&state.to_toml());
        assert_eq!(parsed, state);
    }

    #[test]
    fn empty_text_means_defaults_but_saved() {
        let parsed = DeviceState::parse("");
        assert!(parsed.has_saved_state);
        assert_eq!(parsed.output_device_uid, None);
        assert_eq!(parsed.input_device_uid, None);
    }

    #[test]
    fn legacy_single_device_uid_fills_both_directions() {
        let parsed = DeviceState::parse("device_uid = \"BuiltInSpeakerDevice\"\n");
        assert_eq!(
            parsed.output_device_uid.as_deref(),
            Some("BuiltInSpeakerDevice")
        );
        assert_eq!(
            parsed.input_device_uid.as_deref(),
            Some("BuiltInSpeakerDevice")
        );
    }

    #[test]
    fn garbage_lines_are_ignored() {
        let parsed = DeviceState::parse("nonsense\nsample_rate = banana\nbuffer_frames = 128\n");
        assert_eq!(parsed.sample_rate, None);
        assert_eq!(parsed.buffer_frames, Some(128));
    }

    #[test]
    fn input_channel_zero_is_rejected_and_valid_channel_round_trips() {
        assert_eq!(
            DeviceState::parse("input_channel = 0\n").input_channel,
            None
        );
        let parsed = DeviceState::parse("input_channel = 3\n");
        assert_eq!(parsed.input_channel, Some(3));
        assert!(parsed.to_toml().contains("input_channel = 3\n"));
    }
}
