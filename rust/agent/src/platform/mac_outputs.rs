//! CoreAudio device selection by persistent UID, never by a stale numeric ID.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    ffi::{CStr, c_void},
    ptr,
};

type Address = [u32; 3];
type Ref = *const c_void;
const SYSTEM: u32 = 1;
const GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const OUTPUT: u32 = u32::from_be_bytes(*b"outp");
const DEFAULT: Address = [u32::from_be_bytes(*b"dOut"), GLOBAL, 0];

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(
        id: u32,
        address: *const Address,
        n: u32,
        q: Ref,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        id: u32,
        address: *const Address,
        n: u32,
        q: Ref,
        size: *mut u32,
        out: *mut c_void,
    ) -> i32;
    fn AudioObjectSetPropertyData(
        id: u32,
        address: *const Address,
        n: u32,
        q: Ref,
        size: u32,
        value: Ref,
    ) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringGetCString(value: Ref, out: *mut i8, len: isize, encoding: u32) -> u8;
    fn CFRelease(value: Ref);
}

fn size(id: u32, address: &Address) -> Result<u32> {
    let mut n = 0;
    ensure!(
        unsafe { AudioObjectGetPropertyDataSize(id, address, 0, ptr::null(), &mut n) } == 0,
        "CoreAudio property unavailable"
    );
    Ok(n)
}
fn get<T>(id: u32, address: &Address, out: &mut [T]) -> Result<()> {
    let len = u32::try_from(std::mem::size_of_val(out))?;
    let mut n = len;
    // CoreAudio receives the byte capacity of the caller's typed buffer.
    let result = unsafe {
        AudioObjectGetPropertyData(id, address, 0, ptr::null(), &mut n, out.as_mut_ptr().cast())
    };
    ensure!(result == 0 && n == len, "CoreAudio device changed");
    Ok(())
}
fn string(id: u32, key: [u8; 4]) -> Result<String> {
    let mut value: [Ref; 1] = [ptr::null()];
    get(id, &[u32::from_be_bytes(key), GLOBAL, 0], &mut value)?;
    ensure!(!value[0].is_null(), "missing device property");
    let mut buf = [0i8; 4096];
    // Properties returning CFStringRef transfer a retain to the caller.
    unsafe {
        let ok = CFStringGetCString(value[0], buf.as_mut_ptr(), buf.len() as isize, 0x08000100);
        CFRelease(value[0]);
        ensure!(ok != 0, "invalid device name");
        Ok(CStr::from_ptr(buf.as_ptr()).to_str()?.to_owned())
    }
}
pub fn outputs(select: Option<&str>) -> Result<Value> {
    let devices = [u32::from_be_bytes(*b"dev#"), GLOBAL, 0];
    let len = size(SYSTEM, &devices)?;
    ensure!(len <= 65536 && len.is_multiple_of(4), "invalid device list");
    let mut ids = vec![0u32; (len / 4) as usize];
    if len > 0 {
        get(SYSTEM, &devices, &mut ids)?;
    }
    let mut active = [0u32];
    get(SYSTEM, &DEFAULT, &mut active)?;
    let mut list = Vec::new();
    let mut wanted = None;
    for id in ids {
        if size(id, &[u32::from_be_bytes(*b"stm#"), OUTPUT, 0])? == 0 {
            continue;
        }
        let uid = string(id, *b"uid ")?;
        if select == Some(uid.as_str()) {
            wanted = Some(id);
        }
        list.push(
            json!({"uid":uid,"name":string(id,*b"lnam")?,"device_id":id,"is_active":id==active[0]}),
        );
    }
    if select.is_some() {
        let id = wanted.context("unknown output")?;
        ensure!(
            unsafe {
                AudioObjectSetPropertyData(
                    SYSTEM,
                    &DEFAULT,
                    0,
                    ptr::null(),
                    4,
                    ptr::addr_of!(id).cast(),
                )
            } == 0,
            "output denied"
        );
        get(SYSTEM, &DEFAULT, &mut active)?;
        ensure!(active[0] == id, "output not changed");
        return Ok(json!({"ok":true}));
    }
    Ok(Value::Array(list))
}
