//! Headless tests for the plug-in validation and AU-registration
//! error paths, exercised with throwaway fixture bundles. No real
//! `.component`, audio device or AU instance is needed.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use standalone_au::app_config;
use standalone_au::audio_engine::AudioEngine;
use standalone_au::bundled_audio_unit::register_bundled_audio_unit;
use standalone_au::ffi::make_ostype;
use standalone_au::plugin_host::PluginHost;

fn check(condition: bool, what: &str) {
    assert!(condition, "FAIL: {what}");
}

fn check_error_contains(error: &str, expected: &str, what: &str) {
    check(
        error.contains(expected),
        &format!("{what} (expected substring \"{expected}\", got \"{error}\")"),
    );
}

fn plist_with_audio_component(component_entry_xml: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\
         \x20   <key>CFBundleName</key><string>FixtureAmp</string>\n\
         \x20   <key>CFBundleExecutable</key><string>FixtureAmp</string>\n\
         \x20   <key>AudioComponents</key>\n    <array>\n\
         {component_entry_xml}\n\
         \x20   </array>\n</dict>\n</plist>\n"
    )
}

const VALID_OSTYPES_ENTRY: &str = "        <dict>\n            <key>type</key><string>aufx</string>\n            <key>subtype</key><string>STUB</string>\n            <key>manufacturer</key><string>STUB</string>\n            <key>factoryFunction</key><string>FixtureFactory</string>\n        </dict>";

/// Creates `<root>/<name>/Contents/Info.plist` (unless `info_plist`
/// is empty) and returns the bundle directory.
fn make_component_bundle(root: &Path, name: &str, info_plist: &str) -> PathBuf {
    let bundle = root.join(name);
    fs::create_dir_all(&bundle).unwrap();
    if !info_plist.is_empty() {
        let contents = bundle.join("Contents");
        fs::create_dir_all(&contents).unwrap();
        fs::write(contents.join("Info.plist"), info_plist).unwrap();
    }
    bundle
}

fn err_string(result: Result<(), String>, what: &str) -> String {
    match result {
        Ok(()) => panic!("FAIL: {what} (expected an error, got success)"),
        Err(e) => e,
    }
}

fn temp_root() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "standalone_au_tests-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn app_config_is_generated() {
    check(
        !app_config::PLUGIN_NAME.is_empty(),
        "plug-in name is generated",
    );
    check(!app_config::VERSION.is_empty(), "version is generated");
}

#[test]
fn ostype_packing() {
    assert_eq!(make_ostype("aufx"), 0x6175_6678);
    assert_eq!(make_ostype("au"), 0);
    assert_eq!(make_ostype("aufx!"), 0);
    assert_eq!(make_ostype(""), 0);
}

#[test]
fn registration_error_paths() {
    // Every case here must fail *before* registration succeeds: a
    // process may register only one bundle, so a success would
    // poison the remaining cases. All of these return an error and
    // leave the registry empty.
    let root = temp_root();

    check_error_contains(
        &err_string(
            register_bundled_audio_unit(&root.join("Missing.component")),
            "register nonexistent bundle",
        ),
        "does not exist",
        "register: nonexistent bundle",
    );

    let empty_bundle = make_component_bundle(&root, "Empty.component", "");
    check(
        register_bundled_audio_unit(&empty_bundle).is_err(),
        "register: bundle without Info.plist errors",
    );

    let no_audio_components = make_component_bundle(
        &root,
        "NoAudioComponents.component",
        &plist_with_audio_component(""),
    );
    check_error_contains(
        &err_string(
            register_bundled_audio_unit(&no_audio_components),
            "register empty AudioComponents",
        ),
        "no AudioComponents entry",
        "register: empty AudioComponents array",
    );

    let string_entry = make_component_bundle(
        &root,
        "StringEntry.component",
        &plist_with_audio_component("        <string>oops</string>"),
    );
    check_error_contains(
        &err_string(
            register_bundled_audio_unit(&string_entry),
            "register string entry",
        ),
        "first AudioComponents entry",
        "register: non-dictionary AudioComponents entry",
    );

    let short_ostypes = make_component_bundle(
        &root,
        "ShortOSType.component",
        &plist_with_audio_component(
            "        <dict>\n            <key>type</key><string>au</string>\n            <key>subtype</key><string>STUB</string>\n            <key>manufacturer</key><string>STUB</string>\n        </dict>",
        ),
    );
    check_error_contains(
        &err_string(
            register_bundled_audio_unit(&short_ostypes),
            "register short OSType",
        ),
        "valid Audio Unit type/subtype/manufacturer",
        "register: OSType shorter than four characters",
    );

    let numeric_ostypes = make_component_bundle(
        &root,
        "NumericOSType.component",
        &plist_with_audio_component(
            "        <dict>\n            <key>type</key><integer>1635085520</integer>\n            <key>subtype</key><string>STUB</string>\n            <key>manufacturer</key><string>STUB</string>\n        </dict>",
        ),
    );
    check_error_contains(
        &err_string(
            register_bundled_audio_unit(&numeric_ostypes),
            "register numeric OSType",
        ),
        "valid Audio Unit type/subtype/manufacturer",
        "register: numeric (non-string) OSType",
    );

    let no_executable = make_component_bundle(
        &root,
        "NoExecutable.component",
        &plist_with_audio_component(VALID_OSTYPES_ENTRY),
    );
    check_error_contains(
        &err_string(
            register_bundled_audio_unit(&no_executable),
            "register no executable",
        ),
        "could not load the AU executable",
        "register: valid OSTypes but no executable in bundle",
    );

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn plugin_host_validation() {
    let root = temp_root();
    let mut host = PluginHost::new();
    let valid_looking = make_component_bundle(
        &root,
        "FixtureAmp.component",
        &plist_with_audio_component(VALID_OSTYPES_ENTRY),
    );
    let no_audio_components = make_component_bundle(
        &root,
        "HostNoAudioComponents.component",
        &plist_with_audio_component(""),
    );
    let name = "FixtureAmp";

    for (rate, block) in [(0.0, 128), (-48000.0, 128), (48000.0, 0), (48000.0, -128)] {
        check_error_contains(
            &err_string(
                host.load(&valid_looking, rate, block, name),
                "plugin host invalid rate/block",
            ),
            "invalid sample rate or block size",
            "PluginHost: invalid sample rate/block size",
        );
    }

    check_error_contains(
        &err_string(
            host.load(&root.join("Missing.component"), 48000.0, 128, name),
            "plugin host missing bundle",
        ),
        "is not a valid .component bundle",
        "PluginHost: nonexistent bundle",
    );

    let regular_file = root.join("Regular.component");
    fs::write(&regular_file, "not a bundle").unwrap();
    check_error_contains(
        &err_string(
            host.load(&regular_file, 48000.0, 128, name),
            "plugin host regular file",
        ),
        "is not a valid .component bundle",
        "PluginHost: regular file with .component extension",
    );

    let wrong_extension = make_component_bundle(&root, "FixtureAmp.app", "");
    check_error_contains(
        &err_string(
            host.load(&wrong_extension, 48000.0, 128, name),
            "plugin host wrong extension",
        ),
        "is not a valid .component bundle",
        "PluginHost: directory without .component extension",
    );

    // Registration failures propagate unchanged to the caller.
    check_error_contains(
        &err_string(
            host.load(&no_audio_components, 48000.0, 128, name),
            "plugin host registration no AudioComponents",
        ),
        "no AudioComponents entry",
        "PluginHost: registration error for bundle without AudioComponents",
    );
    check_error_contains(
        &err_string(
            host.load(&valid_looking, 48000.0, 128, name),
            "plugin host registration no executable",
        ),
        "could not load the AU executable",
        "PluginHost: registration error for bundle without executable",
    );

    check(
        !host.is_loaded(),
        "PluginHost: no instance after failed loads",
    );

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn audio_engine_fallbacks() {
    let mut engine = AudioEngine::new();

    // No device has been opened, so the documented fallbacks used
    // before a device starts must apply.
    check(
        !engine.has_open_device(),
        "AudioEngine: no current device before open",
    );
    check(
        engine.sample_rate() == 48000.0,
        "AudioEngine: fallback sample rate is 48000",
    );
    check(
        engine.block_size() == 128,
        "AudioEngine: fallback block size is 128",
    );

    engine.detach_plugin(); // must be a safe no-op
    check(
        !engine.is_plugin_attached(),
        "AudioEngine: detach with nothing attached is a no-op",
    );
}
