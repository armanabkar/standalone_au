# standalone_au

> One AUv2 plug-in. One standalone macOS app.

A macOS app that runs one bundled AUv2 amp-sim plug-in (Neural DSP,
STL Tones, Mesa Boogie, …) as a standalone app — no DAW needed.
Written in Rust (`objc2` AppKit bindings plus direct FFI to
CoreAudio/AudioToolbox/CoreMIDI). Requires macOS 12+ and the Xcode
command-line tools (for the linker/SDK).

## Build and run

1. Put the plug-in's `.component` bundle in `assets/`
   (`assets/*.component` is gitignored; the plug-in is proprietary
   and is not part of this repository).
2. Run `./build_macos.sh` (Release build, assembles
   `dist/<Plug-in Name>.app`, signs it, and opens it).
   `./build_macos.sh --no-open` builds without launching.

For a build without the real plug-in (e.g. CI smoke checks), run
`scripts/make-stub-component.sh` to generate a placeholder bundle;
the resulting app builds and bundles correctly but cannot load an
Audio Unit.

Output device, input device and input channel, sample rate, buffer
size and MIDI inputs (e.g. a footswitch) are set under **Audio / MIDI
Settings…** in the application menu (⌘,). Choices are restored on
every launch; deleting `~/Library/<Plug-in Name>/` resets them (it
holds `audio-device.toml` and `plugin-state.bin`). When the chosen input and
output are different physical devices (built-in microphone + speakers
on modern Macs), the app combines them into a process-private aggregate
device automatically, so the same path works for hardware interfaces
and the built-in pair alike.

**Swapping plug-ins:** replace the `.component` in `assets/` and
rebuild. The build derives the app name, icon and version from the
bundle's `Info.plist`, purges the previous plug-in's app from
`dist/`, and embeds the new bundle.

## How it works

- `bundled_audio_unit` registers the in-bundle AU factory with Core
  Audio (`AudioComponentRegister`) and retains the component for
  the process lifetime. `plugin_host` instantiates exactly that
  component — never a separately installed copy of the same
  plug-in found by global lookup.
- `plugin_host` forces the first input bus to mono before
  `AudioUnitInitialize` (amp sims expect a guitar input), restores
  the saved plug-in state (ClassInfo) before preparing, and
  requires an output bus.
- `audio_engine` drives a single CoreAudio HAL unit whose render
  callback pulls the guitar input, forwards queued MIDI
  (`MusicDeviceMIDIEvent`/`SysEx`), renders the plug-in, and writes
  the device output. If the selected input and output are separate
  devices, it creates a process-private aggregate device to carry
  both. It holds an IOKit idle-sleep assertion while a plug-in is
  attached to a live device, so the Mac does not sleep mid-session
  (the display may still turn off).
- `editor_view` creates the plug-in editor: the AUViewController
  block path first (the panel modern plug-ins prefer and the one the
  C++ host effectively uses), then the classic CocoaUI factory path,
  then CoreAudioKit's generic view as a fallback. The window is
  non-resizable and takes the editor's exact size.
- `mac_native_title_bar` forces the dark native title bar and
  centres its title (there is no public AppKit API for the native
  title field, so it is located by its text).
- Plug-in state is saved on quit and restored on launch. Quit
  (⌘Q or closing the window) stops the HAL first, then saves
  device and plug-in state, then disposes the plug-in.

## Microphone permission

macOS ties the mic grant to the app's code signature. To keep it
stable across rebuilds, the build creates a local self-signed
identity once (`scripts/ensure-signing-identity.sh`, stored in
your login keychain) and seals every build with it
(`scripts/sign-app-bundle.sh`). The identity and bundle ID
(`com.standalone_au.app`) are fixed, so expect **one** mic
prompt after the first build; after that the grant sticks. If the
identity can't be created, builds fall back to ad-hoc signing and
macOS re-asks after each rebuild.

## Performance notes

- Always build Release (`build_macos.sh` does).
- The render callback never allocates: scratch buffers are sized
  at attach time (8192 frames per channel), MIDI packets are
  swapped out of a fixed-capacity queue under a short lock, and no
  logging or formatting happens on the audio thread. When the plug-in
  output matches the HAL output layout, it renders directly into the
  device buffers to avoid an extra copy.
- Windows explicitly use the sRGB color space. Without it,
  WindowServer backs the window with wide-gamut 16-bit `RGhA`
  surfaces (~26 MB per drawable instead of ~13 MB) and colors differ
  from the C++ host.
- Release builds use `opt-level = "z"`, fat LTO, one codegen unit,
  `panic = "abort"` and symbol stripping. Only the `objc2` AppKit /
  Foundation classes actually used are compiled (6 dependencies).
  When bundling a plug-in `.icns`, byte-identical duplicate ICNS
  chunks are dropped without changing any image representation.

## Tests

Headless tests cover the plug-in validation and AU-registration
error paths with fixture bundles (no real plug-in, audio device or
AU instance needed):

```sh
cargo test
```

## Project layout

| Path | Purpose |
| --- | --- |
| `src/main.rs` | Binary entry point (thin wrapper over the library) |
| `src/lib.rs` | Crate root, module map and naming conventions |
| `src/application.rs` | AppController (delegates, menus, lifecycle), main window, startup/teardown |
| `src/settings_window.rs` | Audio / MIDI Settings window |
| `src/audio_engine.rs` | HAL device (private aggregate when input/output differ), render graph, MIDI forwarding, power assertion |
| `src/plugin_host.rs` | The single bundled AU instance (mono input, state) |
| `src/bundled_audio_unit.rs` | Registers the in-bundle AU factory; supplies the retained component |
| `src/editor_view.rs` | AUViewController / CocoaUI / generic editor creation |
| `src/mac_native_title_bar.rs` | Dark native title bar + centred title |
| `src/persistence.rs` | `~/Library/<plug-in name>/` state files |
| `src/app_config.rs` | Generated plug-in name/version (from `build.rs`) |
| `src/ffi/` | Framework-by-framework C declarations (`mod.rs` + per-framework files) |
| `build.rs` | Links frameworks; generates `app_config.rs` from `assets/` |
| `build_macos.sh` | Release build, `.app` assembly, signing, launch |
| `scripts/` | Signing identity, bundle sealing, CI stub generator, duplicate-free ICNS copy |
| `tests/` | Headless tests (`cargo test`) |
| `assets/` | The plug-in `.component` — the single source of truth for what gets hosted |

## License

This project is licensed under the **GNU General Public License
v3.0**. The
bundled amp-sim plug-in (`.component`) is proprietary, is **not**
part of this repository, and remains subject to its own vendor
license.
