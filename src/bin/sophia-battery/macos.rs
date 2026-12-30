//! Read one IOKit snapshot. Never mix a time estimate from another snapshot
//! (or from a UPS) into the laptop's battery reading.
use super::{Flow, Pack, Reading, combine, fraction};
use std::{
    ffi::{CStr, c_char, c_void},
    io, ptr,
};

type Ref = *const c_void;
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> Ref;
    fn IOPSCopyPowerSourcesList(blob: Ref) -> Ref;
    fn IOPSGetPowerSourceDescription(blob: Ref, source: Ref) -> Ref;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: Ref);
    fn CFArrayGetCount(array: Ref) -> isize;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
    fn CFGetTypeID(value: Ref) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(number: Ref, kind: isize, value: *mut i64) -> u8;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(value: Ref) -> u8;
    fn CFEqual(a: Ref, b: Ref) -> u8;
}
unsafe extern "C" {
    static bootstrap_port: u32;
    static mach_task_self_: u32;
    fn bootstrap_look_up(port: u32, name: *const c_char, right: *mut u32) -> i32;
    fn mach_port_deallocate(task: u32, right: u32) -> i32;
}

struct Owned(Ref);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: each Owned holds one non-null Copy/Create result.
        unsafe { CFRelease(self.0) }
    }
}

fn required(value: Ref) -> io::Result<Ref> {
    if value.is_null() {
        Err(io::Error::other("power source unavailable"))
    } else {
        Ok(value)
    }
}

fn string(text: &CStr) -> io::Result<Owned> {
    // SAFETY: IOPSKeys.h constants are ASCII, CFString copies the C string.
    unsafe {
        required(CFStringCreateWithCString(
            ptr::null(),
            text.as_ptr(),
            0x0600,
        ))
        .map(Owned)
    }
}

// All descriptions and values are borrowed from the snapshot.
struct Source<'a> {
    dict: Ref,
    _snapshot: &'a Owned,
}
impl Source<'_> {
    fn value(&self, key: &CStr) -> io::Result<Ref> {
        let key = string(key)?;
        // SAFETY: the snapshot and key are live, the result can be null.
        Ok(unsafe { CFDictionaryGetValue(self.dict, key.0) })
    }
    fn matches(&self, key: &CStr, text: &CStr) -> io::Result<bool> {
        let value = required(self.value(key)?)?;
        let text = string(text)?;
        // SAFETY: both references are live and non-null.
        Ok(unsafe { CFEqual(value, text.0) != 0 })
    }
    fn flag(&self, key: &CStr) -> io::Result<Option<bool>> {
        let value = self.value(key)?;
        // SAFETY: check the CF type before accessing its value.
        unsafe {
            Ok(
                (!value.is_null() && CFGetTypeID(value) == CFBooleanGetTypeID())
                    .then(|| CFBooleanGetValue(value) != 0),
            )
        }
    }
    fn number(&self, key: &CStr) -> io::Result<Option<u32>> {
        let value = self.value(key)?;
        let mut n = 0i64;
        // SAFETY: type 4 is kCFNumberSInt64Type. Negative estimates mean unknown.
        unsafe {
            if !value.is_null()
                && CFGetTypeID(value) == CFNumberGetTypeID()
                && CFNumberGetValue(value, 4, &mut n) != 0
            {
                return Ok(u32::try_from(n).ok());
            }
        }
        Ok(None)
    }
}

pub(super) fn read() -> io::Result<Reading> {
    // IOKit may return an empty list on denial. Establish access to powerd
    // before interpreting an empty list as the absence of a host battery.
    let mut port = 0;
    // SAFETY: libSystem initializes both rights. Drop our fresh send right.
    unsafe {
        if bootstrap_look_up(
            bootstrap_port,
            c"com.apple.PowerManagement.control".as_ptr(),
            &mut port,
        ) != 0
        {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        mach_port_deallocate(mach_task_self_, port);
    }
    // SAFETY: both Copy results are retained until the end of this function.
    let snapshot = Owned(required(unsafe { IOPSCopyPowerSourcesInfo() })?);
    let list = Owned(required(unsafe { IOPSCopyPowerSourcesList(snapshot.0) })?);
    // SAFETY: list is the retained array returned for this snapshot.
    let count = unsafe { CFArrayGetCount(list.0) };
    let mut packs = Vec::new();
    let mut external = None;
    for i in 0..count {
        // SAFETY: index is in bounds and the array belongs to this snapshot.
        let dict = unsafe {
            let source = required(CFArrayGetValueAtIndex(list.0, i))?;
            required(IOPSGetPowerSourceDescription(snapshot.0, source))?
        };
        let ps = Source {
            dict,
            _snapshot: &snapshot,
        };
        if !ps.matches(c"Type", c"InternalBattery")? || ps.flag(c"Is Present")? == Some(false) {
            continue;
        }
        let ac = ps.matches(c"Power Source State", c"AC Power")?;
        if !ac && !ps.matches(c"Power Source State", c"Battery Power")? {
            return Err(io::Error::other("unknown power source"));
        }
        external = Some(external.unwrap_or(false) || ac);
        let ratio = ps
            .number(c"Current Capacity")?
            .zip(ps.number(c"Max Capacity")?)
            .and_then(|(n, f)| fraction((n.into(), f.into())));
        let flow = if !ac {
            Some(Flow::Discharging)
        } else if ps.flag(c"Is Charging")? == Some(true) {
            Some(Flow::Charging)
        } else if ps.flag(c"Is Charged")? == Some(true) || ratio == Some(1000) {
            Some(Flow::Full)
        } else if ps.flag(c"Is Charging")? == Some(false) {
            Some(Flow::Holding)
        } else {
            None
        };
        let minutes = match flow {
            Some(Flow::Charging) => ps.number(c"Time to Full Charge")?,
            Some(Flow::Discharging) => ps.number(c"Time to Empty")?,
            _ => None,
        };
        packs.push(Pack {
            energy: None,
            fraction: ratio,
            flow,
            seconds: minutes.and_then(|n| n.checked_mul(60)),
        });
    }
    Ok(combine(&packs, external))
}
