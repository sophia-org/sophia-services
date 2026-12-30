//! Core Audio's devices, through its property interface alone. Nothing here
//! opens a stream, so macOS shows no microphone indicator.
use super::{ActionOutcome, Change, Direction, Found, Side, Sound};
use std::{
    ffi::{c_char, c_void},
    io::{self, Read},
    mem::size_of,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::net::UnixStream,
    },
    ptr,
};

pub enum Absent {
    /// The sound service or its devices are away, and may come back.
    Waiting,
}

type Object = u32;
type Ref = *const c_void;
type Listener = extern "C" fn(Object, u32, *const Address, *mut c_void) -> i32;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectHasProperty(object: Object, address: *const Address) -> u8;
    fn AudioObjectIsPropertySettable(object: Object, address: *const Address, out: *mut u8) -> i32;
    fn AudioObjectGetPropertyDataSize(
        object: Object,
        address: *const Address,
        qualifier_size: u32,
        qualifier: Ref,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        object: Object,
        address: *const Address,
        qualifier_size: u32,
        qualifier: Ref,
        size: *mut u32,
        out: *mut c_void,
    ) -> i32;
    fn AudioObjectSetPropertyData(
        object: Object,
        address: *const Address,
        qualifier_size: u32,
        qualifier: Ref,
        size: u32,
        value: Ref,
    ) -> i32;
    fn AudioObjectAddPropertyListener(
        object: Object,
        address: *const Address,
        listener: Listener,
        data: *mut c_void,
    ) -> i32;
    fn AudioObjectRemovePropertyListener(
        object: Object,
        address: *const Address,
        listener: Listener,
        data: *mut c_void,
    ) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: Ref);
    fn CFStringGetCString(text: Ref, out: *mut c_char, size: isize, encoding: u32) -> u8;
}

const fn code(text: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*text)
}

const SYSTEM: Object = 1;
const GLOBAL: u32 = code(b"glob");
/// The level that the volume keys and the menu bar change.
const LEVEL: u32 = code(b"vmvc");
const MUTE: u32 = code(b"mute");
const NAME: u32 = code(b"lnam");
const IDENTITY: u32 = code(b"uid ");
const STREAMS: u32 = code(b"stm#");
const MAY_BE_DEFAULT: u32 = code(b"dflt");
const DEVICES: Address = system(b"dev#");
const UTF8: u32 = 0x0800_0100;

const fn system(selector: &[u8; 4]) -> Address {
    Address {
        selector: code(selector),
        scope: GLOBAL,
        element: 0,
    }
}

const fn default(direction: Direction) -> Address {
    match direction {
        Direction::Output => system(b"dOut"),
        Direction::Input => system(b"dIn "),
    }
}

const fn of_device(selector: u32, direction: Direction) -> Address {
    let scope = match direction {
        Direction::Output => code(b"outp"),
        Direction::Input => code(b"inpt"),
    };
    Address {
        selector,
        scope,
        element: 0,
    }
}

const fn global(selector: u32) -> Address {
    Address {
        selector,
        scope: GLOBAL,
        element: 0,
    }
}

/// A plain value whose every bit pattern is valid, so that the host may fill it.
trait Plain: Copy + Default {}
impl Plain for u32 {}
impl Plain for f32 {}

fn has(object: Object, address: &Address) -> bool {
    // SAFETY: the address outlives the call, which only reads it.
    unsafe { AudioObjectHasProperty(object, address) != 0 }
}

fn get<T: Plain>(object: Object, address: &Address) -> Option<T> {
    let (mut value, mut size) = (T::default(), size_of::<T>() as u32);
    // SAFETY: `value` has room for `size` bytes and any bytes are a valid T.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            address,
            0,
            ptr::null(),
            &mut size,
            (&raw mut value).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<T>()).then_some(value)
}

fn set<T: Plain>(object: Object, address: &Address, value: T) -> bool {
    // SAFETY: the host reads one T, which outlives the call.
    unsafe {
        AudioObjectSetPropertyData(
            object,
            address,
            0,
            ptr::null(),
            size_of::<T>() as u32,
            (&raw const value).cast(),
        ) == 0
    }
}

fn settable(object: Object, address: &Address) -> bool {
    let mut can = 0;
    // SAFETY: `can` is one writable Boolean.
    has(object, address)
        && unsafe { AudioObjectIsPropertySettable(object, address, &mut can) } == 0
        && can != 0
}

fn size(object: Object, address: &Address) -> Option<u32> {
    let mut size = 0;
    // SAFETY: `size` is one writable u32.
    let status =
        unsafe { AudioObjectGetPropertyDataSize(object, address, 0, ptr::null(), &mut size) };
    (status == 0).then_some(size)
}

fn text(object: Object, address: &Address) -> Option<String> {
    let (mut value, mut size): (Ref, u32) = (ptr::null(), size_of::<Ref>() as u32);
    // SAFETY: the host stores one retained CFString reference, released below.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            address,
            0,
            ptr::null(),
            &mut size,
            (&raw mut value).cast(),
        )
    };
    if status != 0 || value.is_null() {
        return None;
    }
    let mut bytes = [0u8; 1024];
    // SAFETY: `value` is a live CFString and the buffer has the stated size.
    let read = unsafe {
        let read = CFStringGetCString(value, bytes.as_mut_ptr().cast(), 1024, UTF8);
        CFRelease(value);
        read
    };
    let end = bytes.iter().position(|byte| *byte == 0)?;
    (read != 0).then(|| String::from_utf8_lossy(&bytes[..end]).into_owned())
}

fn devices() -> Option<Vec<Object>> {
    let count = size(SYSTEM, &DEVICES)? as usize / size_of::<Object>();
    let mut devices = vec![0; count];
    let mut size = (count * size_of::<Object>()) as u32;
    // SAFETY: the vector holds `size` writable bytes. The host may use fewer.
    let status = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM,
            &DEVICES,
            0,
            ptr::null(),
            &mut size,
            devices.as_mut_ptr().cast(),
        )
    };
    devices.truncate(size as usize / size_of::<Object>());
    (status == 0).then_some(devices)
}

/// Whether macOS offers this device in its own list for the direction.
fn offered(device: Object, direction: Direction) -> bool {
    size(device, &of_device(STREAMS, direction)).is_some_and(|size| size != 0)
        && get::<u32>(device, &of_device(MAY_BE_DEFAULT, direction)) == Some(1)
}

fn chosen(direction: Direction) -> Option<Object> {
    get(SYSTEM, &default(direction)).filter(|device| *device != 0)
}

fn side(all: &[Object], direction: Direction) -> Side {
    let level = of_device(LEVEL, direction);
    let mute = of_device(MUTE, direction);
    let device = chosen(direction);
    Side {
        devices: all
            .iter()
            .filter(|device| offered(**device, direction))
            .filter_map(|device| {
                Some(Found {
                    key: text(*device, &global(IDENTITY))?,
                    name: text(*device, &global(NAME)).unwrap_or_default(),
                })
            })
            .collect(),
        default: device.and_then(|device| text(device, &global(IDENTITY))),
        level_permille: device
            .and_then(|device| get::<f32>(device, &level))
            .map(|level| (level.clamp(0.0, 1.0) * 1000.0).round() as u16),
        muted: device
            .and_then(|device| get::<u32>(device, &mute))
            .map(|muted| muted != 0),
        can_set_level: device.is_some_and(|device| settable(device, &level)),
        can_set_mute: device.is_some_and(|device| settable(device, &mute)),
        can_set_default: settable(SYSTEM, &default(direction)),
    }
}

/// Runs on a thread of Core Audio's. A full pipe already says enough.
extern "C" fn announce(_: Object, _: u32, _: *const Address, data: *mut c_void) -> i32 {
    // SAFETY: `data` is the pipe's descriptor, which outlives every listener.
    unsafe { libc::write(data as usize as i32, [1u8].as_ptr().cast(), 1) };
    0
}

pub struct Host {
    ours: UnixStream,
    theirs: UnixStream,
    watched: Vec<(Object, Address)>,
}

impl Host {
    pub fn new() -> io::Result<Self> {
        let (ours, theirs) = UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        theirs.set_nonblocking(true)?;
        // Without a run loop of its own, this process needs Core Audio's thread.
        let no_loop: Ref = ptr::null();
        // SAFETY: the host reads one CFRunLoopRef, which may be null.
        unsafe {
            AudioObjectSetPropertyData(
                SYSTEM,
                &system(b"rnlp"),
                0,
                ptr::null(),
                size_of::<Ref>() as u32,
                (&raw const no_loop).cast(),
            );
        }
        Ok(Self {
            ours,
            theirs,
            watched: Vec::new(),
        })
    }

    fn data(&self) -> *mut c_void {
        self.theirs.as_raw_fd() as usize as *mut c_void
    }

    /// Listen to the device list, both defaults and what each default can report.
    fn watch(&mut self) {
        let mut wanted = vec![
            (SYSTEM, DEVICES),
            (SYSTEM, default(Direction::Output)),
            (SYSTEM, default(Direction::Input)),
        ];
        for direction in [Direction::Output, Direction::Input] {
            if let Some(device) = chosen(direction) {
                let facts = [LEVEL, MUTE].map(|fact| (device, of_device(fact, direction)));
                wanted.extend(facts.into_iter().filter(|(device, at)| has(*device, at)));
            }
        }
        let data = self.data();
        self.watched.retain(|(object, address)| {
            let keep = wanted.contains(&(*object, *address));
            if !keep {
                // SAFETY: this listener was added with the same arguments.
                unsafe { AudioObjectRemovePropertyListener(*object, address, announce, data) };
            }
            keep
        });
        for (object, address) in wanted {
            // SAFETY: the callback is `'static` and `data` outlives the listener.
            if !self.watched.contains(&(object, address))
                && unsafe { AudioObjectAddPropertyListener(object, &address, announce, data) } == 0
            {
                self.watched.push((object, address));
            }
        }
    }

    pub fn read(&mut self) -> Result<Sound, Absent> {
        // Listen first: a change during the reading is then announced.
        self.watch();
        let all = devices().ok_or(Absent::Waiting)?;
        Ok(Sound {
            linked: false,
            output: side(&all, Direction::Output),
            input: side(&all, Direction::Input),
        })
    }

    /// Core Audio announces every change.
    pub fn compare_ms(&self) -> Option<u64> {
        None
    }

    pub fn changes(&self) -> Option<BorrowedFd<'_>> {
        Some(self.ours.as_fd())
    }

    pub fn changed(&mut self) {
        while matches!(self.ours.read(&mut [0; 64]), Ok(1..)) {}
    }

    pub fn apply(&mut self, direction: Direction, key: &str, change: Change) -> ActionOutcome {
        let device = devices().into_iter().flatten().find(|device| {
            offered(*device, direction) && text(*device, &global(IDENTITY)).as_deref() == Some(key)
        });
        let Some(device) = device else {
            return ActionOutcome::Refused;
        };
        let (level, mute) = (of_device(LEVEL, direction), of_device(MUTE, direction));
        let done = match change {
            Change::Level(_) if !settable(device, &level) => return ActionOutcome::Refused,
            Change::Mute(_) if !settable(device, &mute) => return ActionOutcome::Refused,
            Change::Level(permille) => set(device, &level, f32::from(permille) / 1000.0),
            Change::Mute(muted) => set(device, &mute, u32::from(muted)),
            Change::Default => set(SYSTEM, &default(direction), device),
        };
        if done {
            ActionOutcome::Done
        } else {
            ActionOutcome::Failed
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let data = self.data();
        for (object, address) in &self.watched {
            // SAFETY: each listener was added with the same arguments.
            unsafe { AudioObjectRemovePropertyListener(*object, address, announce, data) };
        }
    }
}
