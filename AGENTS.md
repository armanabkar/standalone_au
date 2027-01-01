# standalone_au — notes for future agents

A macOS app that hosts the single AUv2 `.component` in `assets/` as a
standalone amp app. Rust (`objc2` AppKit bindings + direct FFI to
CoreAudio/AudioToolbox/CoreMIDI/IOKit), minimum macOS 12.
Start with `README.md` for the user-facing story; this file records
the invariants that are easy to break by "simplifying".

## Build / verify

```sh
./build_macos.sh                # Release build + bundle assembly + sign + open
./build_macos.sh --no-open      # same, without launching (CI-safe)
cargo test                      # headless tests (fixture bundles only)
cargo build --release           # binary only, no .app assembly
plutil -p "dist/<Plug-in Name>.app/Contents/Info.plist"
codesign --verify --deep --strict "dist/<Plug-in Name>.app"
```

- `assets/*.component` is the source of truth for app name, icon,
  version and the hosted plug-in. Swapping it needs a rebuild;
  `build.rs` regenerates the app name/version and `build_macos.sh`
  re-derives them, purges stale apps from `dist/`, and re-embeds.
  `scripts/prune-icns.py` drops byte-identical duplicate chunks from
  a copied `.icns` (with a plain-copy fallback); it changes no image.
- Never launch casually just to "test": the build embeds a ~250 MB
  plug-in and `build_macos.sh` opens the app at the end (use
  `--no-open`).

## Do not break

1. **Bundle ID `com.standalone_au.app`** and the local signing
   identity `standalone_au Local Signing`
   (`scripts/ensure-signing-identity.sh`, `scripts/sign-app-bundle.sh`)
   — together they form the designated requirement macOS keys the
   microphone grant to. Changing either makes macOS re-ask for mic
   permission. Signing is the **last** build step, after the
   `.component` is copied into the bundle.
2. **The retained CFBundle** in `bundled_audio_unit.rs` is
   process-lifetime by design; releasing it early can unload the AU
   executable. One bundle may be registered per process (enforced).
   `bundled_component()` must return exactly that registered
   component — never a global `AudioComponentFindNext` lookup, which
   could instantiate a separately installed copy of the plug-in.
3. **Mono before initialize**: forcing the first plugin input bus to
   mono (`plugin_host.rs::load`) must stay before `prepare()` /
   `AudioUnitInitialize`; bus reconfiguration is illegal afterwards.
   State restore also happens before `prepare()`.
4. **Threading / ordering contracts** (also commented in code):
   - Everything except the CoreAudio render callbacks and the
     CoreMIDI read/notify procs is main-thread only.
   - The HAL render callback and the plug-in input callback share
     `RenderState`; it is only reconfigured while the HAL is stopped.
     `AudioOutputUnitStop` is the quiescence point (our callback-lock
     equivalent) — state save/restore and reconfiguration happen
     after stop, never during rendering.
   - Render scratch is allocated at attach time (`MAX_FRAMES` per
     channel in `audio_engine.rs`); the callback must never allocate.
     When the plug-in's single output bus has the same channel count as
     the HAL output, `hal_render` renders straight into the HAL buffers
     (no scratch copy); keep the scratch fallback for other layouts.
   - The `kAudioUnitProperty_RequestViewController` block is a static
     `_NSConcreteGlobalBlock` (`ffi/objc_runtime.rs`) targeting the
     process-global `AppController` pointer. Keep it global: stack/heap
     blocks would need `Block_copy`/`Block_release` ownership handling
     and would leak or dangle.
   - Editor lookup tries RequestViewController first, then CocoaUI,
     then AUGenericView. The reference host effectively picks the
     AUViewController path whenever the plug-in accepts it; reversing
     the order selects a different view (and its rendering surfaces).
   - Both app windows set the sRGB `NSColorSpace`. Do not remove this:
     without it WindowServer uses 16-bit `RGhA` drawables (~2x the
     IOSurface memory and GPU bandwidth) and colors shift relative to
     the reference host.
   - The Settings window is owned by `AppState` for the process lifetime
     and updated in place. Reopening it must call `populate_settings`
     (popups/MIDI list may be stale); never release a popup from its own
     action callback.
   - `AudioEngine::midi_seen` records every MIDI source ID ever seen so
     `refresh_midi_sources` only auto-enables genuinely new devices and
     does not undo a user's disable choice.
   - Teardown order in `AppState::shutdown`: stop engine → save
     device/plugin state → detach → drop editor → dispose plug-in →
     close device. `AppState` field order mirrors this for drops.
   - Input and output devices are chosen independently. When they are
     different physical devices (built-in mic + speakers), `open_device`
     creates a process-private aggregate with `AudioHardwareCreateAggregateDevice`
     (main/clock = output) and binds the HAL unit to it. `enumerate_devices`
     hides aggregates by UID prefix; `close_device`/`dispose_hardware` always
     destroys the aggregate (`AudioHardwareDestroyAggregateDevice`) after the
     HAL unit is disposed.
   - AUHAL property scopes are easy to swap: EnableIO is input scope/el 1
     and output scope/el 0; client stream formats and the render callback
     use **input scope/el 0** (playback) and **output scope/el 1** (capture).
5. **Generated config**: `app_config.rs` includes a file generated by
   `build.rs` into `OUT_DIR`. Never edit the generated output; change
   the `.component` in `assets/` instead. At runtime the display name
   is re-derived from the embedded bundle's Info.plist.

## Layout

| File | Role |
| --- | --- |
| `src/main.rs` | Binary entry point (thin wrapper over the library) |
| `src/lib.rs` | Crate root, module map, naming conventions |
| `src/application.rs` | AppController, main window, menu, startup/teardown |
| `src/settings_window.rs` | Audio / MIDI Settings window (applies immediately) |
| `src/audio_engine.rs` | HAL device (private aggregate for separate input/output), render graph, MIDI forwarding, power assertion |
| `src/plugin_host.rs` | Creates the one AU instance; forces mono guitar input; state |
| `src/bundled_audio_unit.rs` | Registers the in-bundle AU factory with Core Audio |
| `src/editor_view.rs` | AUViewController → CocoaUI → AUGenericView editor creation |
| `src/mac_native_title_bar.rs` | Dark native title bar + centred title |
| `src/persistence.rs` | `~/Library/<plug-in name>/` state files |
| `src/app_config.rs` | Generated plug-in name/version |
| `src/ffi/` | C declarations per framework (`audio_toolbox`, `core_audio`, `core_foundation`, `core_midi`, `io_kit`, `objc_runtime`) + shared types in `mod.rs` |
| `build.rs` | Links frameworks; generates `app_config.rs` from `assets/` |
| `build_macos.sh` | Release build, `.app` assembly, signing, launch |
| `assets/*.component` | Plug-in bundle — source of truth (gitignored, proprietary) |

Runtime state lives in `~/Library/<plug-in name>/`
(`audio-device.toml` with `output_device_uid` / `input_device_uid` /
`input_channel`, `plugin-state.bin`). Swapping plug-ins = replace the
`.component` in `assets/`, rebuild.
