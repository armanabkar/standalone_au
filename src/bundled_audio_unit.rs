//! Registration of the bundled AUv2 factory with Core Audio.
//!
//! Registers the factory from the `.component` embedded in the app's
//! `Contents/Resources/assets` folder and retains the returned
//! `AudioComponent` for the process lifetime. The host instantiates
//! exactly that component via [`bundled_component`] — never a global
//! lookup that could find a separately installed copy of the same
//! plug-in.
//!
//! Contract: exactly one bundle can be registered per process.
//! Registering the same bundle again is a no-op success; registering
//! a different bundle is an error. The CFBundle is retained for the
//! process lifetime on purpose — releasing it could unload the AU
//! executable. Do not "fix" that leak.

use std::path::Path;
use std::sync::Mutex;

use crate::ffi::*;

/// Parsed first `AudioComponents` entry of a component's Info.plist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentEntry {
    pub description: AudioComponentDescription,
    pub factory_function: String,
    pub display_name: String,
    pub version: u32,
}

struct Registered {
    description: AudioComponentDescription,
    /// AudioComponentRef as usize (Send for the static registry).
    component: usize,
    /// CFBundleRef as usize. Retained forever, never read directly
    /// (see module docs).
    _bundle: usize,
    path: String,
}

static REGISTRY: Mutex<Option<Registered>> = Mutex::new(None);

fn descriptions_match(a: &AudioComponentDescription, b: &AudioComponentDescription) -> bool {
    // Flags/version deliberately ignored: the host instantiates by
    // the retained component reference, so matching on flags would
    // only reject our own registration.
    a.component_type == b.component_type
        && a.component_sub_type == b.component_sub_type
        && a.component_manufacturer == b.component_manufacturer
}

/// The component registered from the app-bundled `.component`, when
/// `description` matches it (type/subtype/manufacturer). This is the
/// direct lookup of the retained registration: it never returns a
/// globally-looked-up installed copy.
pub fn bundled_component(description: &AudioComponentDescription) -> Option<AudioComponentRef> {
    let registry = REGISTRY.lock().ok()?;
    let registered = registry.as_ref()?;
    if descriptions_match(&registered.description, description) && registered.component != 0 {
        Some(registered.component as AudioComponentRef)
    } else {
        None
    }
}

/// The description of the registered component, if any.
pub fn bundled_description() -> Option<AudioComponentDescription> {
    REGISTRY
        .lock()
        .ok()
        .and_then(|r| r.as_ref().map(|reg| reg.description))
}

/// Build the AudioComponentDescription from a plist entry dictionary.
/// Returns None when type/subtype/manufacturer are not all valid
/// four-character strings (including when they are numbers — plist
/// values are untyped, and treating a number as a string is exactly
/// the crash a type-incorrect message would cause).
pub fn description_from_entry(entry: CFDictionaryRef) -> Option<AudioComponentDescription> {
    let ostype = |key: &str| {
        string_from_dictionary(entry, key)
            .as_deref()
            .map_or(0, crate::ffi::make_ostype)
    };
    let description = AudioComponentDescription {
        component_type: ostype("type"),
        component_sub_type: ostype("subtype"),
        component_manufacturer: ostype("manufacturer"),
        component_flags: number_from_dictionary(entry, "flags", 0),
        component_flags_mask: number_from_dictionary(entry, "flagsMask", 0),
    };
    if description.component_type == 0
        || description.component_sub_type == 0
        || description.component_manufacturer == 0
    {
        None
    } else {
        Some(description)
    }
}

/// Extract the first entry's fields that do not need the bundle
/// loaded. `display_name` falls back to the bundle's CFBundleName,
/// then "Bundled Audio Unit".
fn parse_component_entry(
    info: CFDictionaryRef,
    entry: CFDictionaryRef,
) -> Result<ComponentEntry, String> {
    let description = description_from_entry(entry).ok_or_else(|| {
        "The AU Info.plist does not contain a valid Audio Unit type/subtype/manufacturer description."
            .to_string()
    })?;
    // The factoryFunction presence check happens after the bundle's
    // executable has been loaded, so a missing executable is reported first.
    let factory_function = string_from_dictionary(entry, "factoryFunction").unwrap_or_default();
    let mut display_name = string_from_dictionary(entry, "name").unwrap_or_default();
    if display_name.is_empty() {
        display_name = string_from_dictionary(info, "CFBundleName").unwrap_or_default();
    }
    if display_name.is_empty() {
        display_name = "Bundled Audio Unit".to_string();
    }
    Ok(ComponentEntry {
        description,
        factory_function,
        display_name,
        version: number_from_dictionary(entry, "version", 0),
    })
}

/// Read `<component>/Contents/Info.plist` as a CFDictionary.
/// Returns None when the bundle/plist cannot be opened. The caller
/// owns the returned dictionary and must CFRelease it.
fn info_dictionary_for_bundle(bundle_path: &Path) -> Option<CFDictionaryRef> {
    let path_str = bundle_path.to_str()?;
    // SAFETY: all CF calls below use valid pointers; every created
    // object is released on the paths that abandon it.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            K_CF_ALLOCATOR_DEFAULT,
            path_str.as_ptr(),
            path_str.len(),
            true,
        );
        if url.is_null() {
            return None;
        }
        // CFBundleCopyInfoDictionaryInDirectory returns a retained
        // dictionary independent of the URL, so the URL can be
        // released immediately afterwards.
        let info = CFBundleCopyInfoDictionaryInDirectory(url);
        CFRelease(url);
        if info.is_null() {
            None
        } else {
            Some(info)
        }
    }
}

/// Display name (CFBundleName/CFBundleDisplayName, same precedence as
/// build.rs/build_macos.sh, with control characters flattened to spaces)
/// for a component bundle, if readable. Used at runtime to name the
/// window/settings folder from the embedded plug-in itself rather than
/// trusting build-time generation.
pub fn component_display_name(bundle_path: &Path) -> Option<String> {
    let info = info_dictionary_for_bundle(bundle_path)?;
    let name = string_from_dictionary(info, "CFBundleName")
        .filter(|s| !s.is_empty())
        .or_else(|| string_from_dictionary(info, "CFBundleDisplayName"));
    unsafe { CFRelease(info) };
    name.map(|n| {
        n.chars()
            .map(|c| {
                if matches!(c, '\r' | '\n' | '\t') {
                    ' '
                } else {
                    c
                }
            })
            .collect()
    })
}

/// Register the AU factory from `component_bundle` (a `.component`
/// directory) with Core Audio. On success the bundle and component
/// are retained for the process lifetime. Error strings match the
/// defined by this module — the test suite asserts on them.
pub fn register_bundled_audio_unit(component_bundle: &Path) -> Result<(), String> {
    let path_string = component_bundle
        .to_str()
        .map(|s| s.to_string())
        .unwrap_or_default();

    {
        let registry = REGISTRY
            .lock()
            .map_err(|_| "AU registry lock poisoned".to_string())?;
        if let Some(registered) = registry.as_ref() {
            if registered.path == path_string {
                return Ok(());
            }
            return Err(format!(
                "A different AU component is already registered in this process: {}",
                registered.path
            ));
        }
    }

    if !component_bundle.is_dir() {
        return Err(format!(
            "The AU component folder does not exist: {}",
            component_bundle.display()
        ));
    }
    if component_bundle.to_str().is_none() {
        return Err("Could not convert the AU bundle path to a macOS path.".to_string());
    }

    let Some(info) = info_dictionary_for_bundle(component_bundle) else {
        return Err("macOS could not open the bundled AU component's Info.plist.".to_string());
    };
    // From here to the end, `info` must be released on every path.
    let result = register_with_info(info, component_bundle, &path_string);
    unsafe { CFRelease(info) };
    result
}

fn register_with_info(
    info: CFDictionaryRef,
    component_bundle: &Path,
    path_string: &str,
) -> Result<(), String> {
    // SAFETY: info is a valid CF dictionary owned by the caller for
    // the duration of this call.
    unsafe {
        let components_key = cf_string_from_str("AudioComponents");
        let components = if components_key.is_null() {
            std::ptr::null()
        } else {
            let value = CFDictionaryGetValue(info, components_key);
            CFRelease(components_key);
            value
        };
        // AudioComponents must be a CFArray with at least one entry.
        if components.is_null()
            || CFGetTypeID(components) != CFArrayGetTypeID()
            || CFArrayGetCount(components) == 0
        {
            return Err(
                "The selected component has no AudioComponents entry in its Info.plist."
                    .to_string(),
            );
        }
        let first = CFArrayGetValueAtIndex(components, 0);
        if first.is_null() || CFGetTypeID(first) != CFDictionaryGetTypeID() {
            return Err(
                "The first AudioComponents entry in the AU Info.plist is invalid.".to_string(),
            );
        }

        let entry = parse_component_entry(info, first)?;

        let path_str = component_bundle.to_str().unwrap_or_default();
        let url = CFURLCreateFromFileSystemRepresentation(
            K_CF_ALLOCATOR_DEFAULT,
            path_str.as_ptr(),
            path_str.len(),
            true,
        );
        if url.is_null() {
            return Err("Could not create a URL for the AU bundle path.".to_string());
        }
        let cf_bundle = CFBundleCreate(K_CF_ALLOCATOR_DEFAULT, url);
        CFRelease(url);
        if cf_bundle.is_null() {
            return Err(
                "Core Foundation could not create a bundle reference for the AU.".to_string(),
            );
        }

        // Load the executable so the factory function is callable.
        // The bundle stays loaded for the process lifetime via the
        // retained registration (see module docs).
        if !CFBundleLoadExecutable(cf_bundle) {
            CFRelease(cf_bundle);
            return Err("macOS could not load the AU executable from the bundled component. Check its signature, dependencies and CPU architecture.".to_string());
        }

        if entry.factory_function.is_empty() {
            CFRelease(cf_bundle);
            return Err(
                "The bundled AU does not declare a factoryFunction in its Info.plist.".to_string(),
            );
        }

        let factory_name = cf_string_from_str(&entry.factory_function);
        let factory_pointer = if factory_name.is_null() {
            std::ptr::null()
        } else {
            let ptr = CFBundleGetFunctionPointerForName(cf_bundle, factory_name);
            CFRelease(factory_name);
            ptr
        };
        if factory_pointer.is_null() {
            CFRelease(cf_bundle);
            return Err(
                "The AU factoryFunction could not be found in the bundled executable.".to_string(),
            );
        }

        let display_cf = cf_string_from_str(&entry.display_name);
        let registered = AudioComponentRegister(
            &entry.description,
            display_cf,
            entry.version,
            factory_pointer,
        );
        if !display_cf.is_null() {
            CFRelease(display_cf);
        }
        if registered.is_null() {
            CFRelease(cf_bundle);
            return Err("Core Audio did not return a component reference for the AU bundled inside this app. The embedded AU could not be registered for direct loading.".to_string());
        }

        // Publish under the lock, re-checking: if a
        // same/different bundle won a race while we were loading,
        // keep the winner's globals. There is no API to unregister
        // a component, and the loser's bundle is intentionally not
        // released either (its executable must stay loaded in case
        // anything resolves to the identical description).
        let mut registry = REGISTRY
            .lock()
            .map_err(|_| "AU registry lock poisoned".to_string())?;
        if let Some(existing) = registry.as_ref() {
            let existing_path = existing.path.clone();
            drop(registry);
            if existing_path == path_string {
                return Ok(());
            }
            return Err(format!(
                "A different AU component is already registered in this process: {existing_path}"
            ));
        }
        *registry = Some(Registered {
            description: entry.description,
            component: registered as usize,
            _bundle: cf_bundle as usize,
            path: path_string.to_string(),
        });
        Ok(())
    }
}
