// NOT COMPILED AND NEVER RUN: drop next to the existing messaging-jni crate (jni = "0.21") and
// register it there. Thin wrappers over the C ABI in `siar_call_platform::ffi`; the JVM class is
// `im.siar.call.NativeBridge` (rename to your package).
use jni::objects::{JByteArray, JClass};
use jni::sys::{jint, jlong};
use jni::JNIEnv;
use siar_call_platform::ffi::*;

#[no_mangle]
pub extern "system" fn Java_im_siar_call_NativeBridge_onEvent(env: JNIEnv, _: JClass, handle: jlong, now: jlong, tag: jint, os: JByteArray, flag: jint, token: jlong) -> jint {
    let mut ev = SiarOsEvent { tag: tag as u32, flag: flag as u8, token: token as u64, ..Default::default() };
    if let Ok(bytes) = env.convert_byte_array(&os) {
        let n = bytes.len().min(16);
        ev.os[..n].copy_from_slice(&bytes[..n]);
    }
    unsafe { siar_bridge_on_event(handle as *mut SiarBridge, now as u64, &ev) }
}

#[no_mangle]
pub extern "system" fn Java_im_siar_call_NativeBridge_poll(_: JNIEnv, _: JClass, handle: jlong, now: jlong) -> jint {
    unsafe { siar_bridge_poll(handle as *mut SiarBridge, now as u64) }
}

#[no_mangle]
pub extern "system" fn Java_im_siar_call_NativeBridge_nextCommand<'a>(env: JNIEnv<'a>, _: JClass, handle: jlong) -> JByteArray<'a> {
    let mut c = SiarOsCommand::default();
    if unsafe { siar_bridge_next_command(handle as *mut SiarBridge, &mut c) } != 1 {
        return JByteArray::default(); // null
    }
    let mut out = vec![c.tag as u8, c.reason, c.flag, c.kind];
    out.extend_from_slice(&c.os);
    env.byte_array_from_slice(&out).unwrap_or_default()
}
