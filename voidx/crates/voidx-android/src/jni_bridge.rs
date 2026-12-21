//! JNI entrypoints for `dev.ide.android.voidx.VoidXJni`.
//!
//! All functions guard against Rust panics unwinding across the `extern "system"` FFI boundary.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Once;

use jni::EnvUnowned;
use jni::objects::{JClass, JObject, JString};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring};

use crate::input::{ImeKindSend, InputRecord, TouchPhaseSend};
use crate::renderer::OwnedNativeWindow;
use crate::session_host::{PointerAction, SessionHost};

static INIT_LOG: Once = Once::new();

fn init_android_logging() {
    INIT_LOG.call_once(|| {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("VoidXNative"),
        );
        log::set_max_level(log::LevelFilter::Info);
        std::panic::set_hook(Box::new(|info| {
            log::error!("VoidX Rust panic: {info}");
        }));
    });
}

unsafe fn host_from_handle<'a>(handle: jlong) -> Option<&'a SessionHost> {
    if handle == 0 {
        return None;
    }
    let ptr = handle as usize as *const SessionHost;
    unsafe { ptr.as_ref() }
}

fn jstring_to_rust<'caller>(env: &mut EnvUnowned<'caller>, s: &JString<'caller>) -> String {
    if s.is_null() {
        return String::new();
    }
    env.with_env(|e| s.try_to_string(e))
        .resolve_with::<jni::errors::LogContextErrorAndDefault, _>(|| "VoidX JNI string read".into())
}

#[derive(Default)]
struct NullableJString(jstring);

fn rust_to_jstring<'caller>(env: &mut EnvUnowned<'caller>, value: &str) -> jstring {
    env.with_env(|e| -> jni::errors::Result<NullableJString> {
        let s = e.new_string(value)?;
        Ok(NullableJString(s.into_raw()))
    })
    .resolve_with::<jni::errors::LogContextErrorAndDefault, _>(|| "VoidX JNI string alloc".into())
    .0
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeInit<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    data_dir: JString<'caller>,
) -> jlong {
    init_android_logging();
    let dir = jstring_to_rust(&mut env, &data_dir);
    log::info!("VoidX nativeInit (dataDir={dir})");
    match catch_unwind(AssertUnwindSafe(|| SessionHost::new())) {
        Ok(Ok(host)) => Box::into_raw(Box::new(host)) as jlong,
        Ok(Err(err)) => {
            log::error!("VoidX nativeInit failed: {err}");
            0
        }
        Err(_) => {
            log::error!("VoidX nativeInit panicked");
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeAttachSurface<'caller>(
    env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    surface: JObject<'caller>,
    width: jint,
    height: jint,
    density: jfloat,
) -> jboolean {
    let Some(host) = (unsafe { host_from_handle(handle) }) else {
        return false;
    };
    if surface.is_null() {
        return false;
    }

    let raw_window = unsafe {
        ndk_sys::ANativeWindow_fromSurface(env.as_raw().cast(), surface.as_raw().cast())
    };
    let Some(owned_window) = (unsafe { OwnedNativeWindow::from_owned_raw(raw_window.cast::<c_void>()) }) else {
        log::error!("ANativeWindow_fromSurface returned null");
        return false;
    };

    let w = width.max(1) as u32;
    let h = height.max(1) as u32;
    match catch_unwind(AssertUnwindSafe(|| {
        host.attach_surface(owned_window, w, h, density)
    })) {
        Ok(Ok(())) => true,
        Ok(Err(err)) => {
            log::error!("VoidX nativeAttachSurface error: {err}");
            false
        }
        Err(_) => {
            log::error!("VoidX nativeAttachSurface panicked");
            false
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeResize<'caller>(
    _env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    width: jint,
    height: jint,
    density: jfloat,
) {
    let Some(host) = (unsafe { host_from_handle(handle) }) else {
        return;
    };
    let w = width.max(1) as u32;
    let h = height.max(1) as u32;
    let _ = catch_unwind(AssertUnwindSafe(|| {
        host.resize(w, h, density);
    }));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeDetachSurface<'caller>(
    _env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
) {
    let Some(host) = (unsafe { host_from_handle(handle) }) else {
        return;
    };
    let _ = catch_unwind(AssertUnwindSafe(|| {
        host.detach_surface();
    }));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeSetPaused<'caller>(
    _env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    paused: jboolean,
) {
    let Some(host) = (unsafe { host_from_handle(handle) }) else {
        return;
    };
    let _ = catch_unwind(AssertUnwindSafe(|| {
        host.set_paused(paused);
    }));
}

/// The Kotlin side reports Android's night mode (`Configuration.uiMode`'s night bits) so a
/// "system" theme in the visual editor follows it. The flag is process-global (the handle only
/// validates the caller, like every other entry); the render thread reads it while a "system"
/// theme resolves.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeSetNightMode<'caller>(
    _env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    night: jboolean,
) {
    if unsafe { host_from_handle(handle) }.is_none() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        crate::voidx_egui_host::set_night_mode(night);
    }));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativePointer<'caller>(
    _env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    action: jint,
    x: jfloat,
    y: jfloat,
    dx: jfloat,
    dy: jfloat,
    scale_factor: jfloat,
) {
    let Some(host) = (unsafe { host_from_handle(handle) }) else {
        return;
    };
    let Some(action) = PointerAction::from_i32(action) else {
        return;
    };
    let _ = catch_unwind(AssertUnwindSafe(|| {
        host.pointer(action, x, y, dx, dy, scale_factor);
    }));
}

/// Phase 4a: one raw Android touch sample → command queue. Primitives only; the render thread
/// converts the record to `egui::Event`s. Mirrors `nativePointer`'s guard pattern (existing
/// `host_from_handle` boundary helper + panic catch); introduces no new unsafe logic.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeInput<'caller>(
    _env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    phase: jint,
    pointer_id: jint,
    x: jfloat,
    y: jfloat,
    pressure: jfloat,
    emulate: jboolean,
) {
    let Some(host) = (unsafe { host_from_handle(handle) }) else {
        return;
    };
    let Some(phase) = TouchPhaseSend::from_i32(phase) else {
        return;
    };
    let record = InputRecord {
        phase,
        pointer_id,
        x_px: x,
        y_px: y,
        pressure,
        emulate_pointer: emulate,
    };
    let _ = catch_unwind(AssertUnwindSafe(|| host.input(record)));
}

/// Phase 4c Bug C: one IME record from the Kotlin `InputConnection` (soft keyboard) → command
/// queue. Primitives + one string; the render thread converts it to `egui::Event::Ime`/`Key`.
/// Same guard pattern as `nativePointer`/`nativeInput` (existing `host_from_handle` boundary
/// helper + panic catch); introduces no new unsafe logic.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeIme<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    kind: jint,
    text: JString<'caller>,
    before: jint,
    after: jint,
) {
    let Some(host) = (unsafe { host_from_handle(handle) }) else {
        return;
    };
    let Some(kind) = ImeKindSend::from_i32(kind) else {
        return;
    };
    let text = jstring_to_rust(&mut env, &text);
    let before = before.max(0) as u32;
    let after = after.max(0) as u32;
    let _ = catch_unwind(AssertUnwindSafe(|| host.ime(kind, text, before, after)));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeExecute<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    command: JString<'caller>,
    params_json: JString<'caller>,
) -> jstring {
    let Some(host) = (unsafe { host_from_handle(handle) }) else {
        return rust_to_jstring(&mut env, r#"{"ok":false,"error":"invalid session handle"}"#);
    };
    let cmd = jstring_to_rust(&mut env, &command);
    let params = jstring_to_rust(&mut env, &params_json);
    let out = match catch_unwind(AssertUnwindSafe(|| host.execute(&cmd, &params))) {
        Ok(res) => res,
        Err(_) => r#"{"ok":false,"error":"nativeExecute panicked"}"#.to_string(),
    };
    rust_to_jstring(&mut env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ide_android_voidx_VoidXJni_nativeDestroy<'caller>(
    _env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    let ptr = handle as usize as *mut SessionHost;
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        drop(Box::from_raw(ptr));
    }));
}
