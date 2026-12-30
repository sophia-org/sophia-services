//! FreeBSD's mixers. One default unit serves both directions, and the system
//! announces no change, so this is read again several times a second.
use super::{ActionOutcome, Change, Direction, Found, Side, Sound};
use std::{
    ffi::{CStr, CString, c_int, c_ulong, c_void},
    fs::{File, OpenOptions},
    io,
    mem::size_of,
    os::fd::{AsRawFd, BorrowedFd},
    ptr,
};

/// The contract asks for four comparisons a second.
const COMPARE_MS: u64 = 250;
const UNITS: c_int = 32;

const PLAY: c_int = 0x02;
const RECORD: c_int = 0x04;

// Mixer controls, from sys/soundcard.h.
const CONTROLS: u8 = 25;
const VOL: u8 = 0;
const PCM: u8 = 4;
const REC: u8 = 11;
const IGAIN: u8 = 12;
const MUTE: u8 = 28;
const RECSRC: u8 = 0xff;
const DEVMASK: u8 = 0xfe;

/// `oss_card_info`
#[repr(C)]
struct CardInfo {
    card: c_int,
    short_name: [u8; 16],
    long_name: [u8; 128],
    flags: c_int,
    hardware: [u8; 400],
    counts: [c_int; 2],
    filler: [c_int; 154],
}

const fn request(direction: c_ulong, group: u8, number: u8, size: usize) -> c_ulong {
    direction | ((size as c_ulong) << 16) | ((group as c_ulong) << 8) | number as c_ulong
}
const OUT: c_ulong = 0x4000_0000;
const IN_OUT: c_ulong = 0xc000_0000;
const CARD_INFO: c_ulong = request(IN_OUT, b'X', 11, size_of::<CardInfo>());

pub enum Absent {
    /// The devices are away, and may come back.
    #[allow(dead_code)] // No device at all already reads as waiting.
    Waiting,
}

fn number(name: &CStr) -> io::Result<c_int> {
    let (mut value, mut size): (c_int, _) = (0, size_of::<c_int>());
    // SAFETY: `value` has room for the `size` bytes offered.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &mut size,
            ptr::null(),
            0,
        )
    };
    match (result, size == size_of::<c_int>()) {
        (0, true) => Ok(value),
        (0, false) => Err(io::ErrorKind::InvalidData.into()),
        _ => Err(io::Error::last_os_error()),
    }
}

const DEFAULT_UNIT: &CStr = c"hw.snd.default_unit";

fn set_default(unit: c_int) -> io::Result<()> {
    // SAFETY: the new value is one readable integer of the size given.
    let result = unsafe {
        libc::sysctlbyname(
            DEFAULT_UNIT.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            (&raw const unit).cast::<c_void>(),
            size_of::<c_int>(),
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

struct Mixer {
    file: File,
    unit: c_int,
    mode: c_int,
}

impl Mixer {
    fn open(unit: c_int) -> io::Result<Self> {
        let mode = CString::new(format!("dev.pcm.{unit}.mode"))?;
        Ok(Self {
            mode: number(&mode)?,
            file: OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!("/dev/mixer{unit}"))?,
            unit,
        })
    }

    fn all() -> Vec<Self> {
        (0..UNITS)
            .filter_map(|unit| Self::open(unit).ok())
            .collect()
    }

    fn serves(&self, direction: Direction) -> bool {
        let wanted = match direction {
            Direction::Output => PLAY,
            Direction::Input => RECORD,
        };
        self.mode & wanted != 0
    }

    fn get(&self, control: u8) -> io::Result<c_int> {
        let mut value: c_int = 0;
        let request = request(OUT, b'M', control, size_of::<c_int>());
        // SAFETY: the request writes one integer.
        match unsafe { libc::ioctl(self.file.as_raw_fd(), request, &raw mut value) } {
            0.. => Ok(value),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn set(&self, control: u8, mut value: c_int) -> io::Result<()> {
        let request = request(IN_OUT, b'M', control, size_of::<c_int>());
        // SAFETY: the request reads and writes one integer.
        match unsafe { libc::ioctl(self.file.as_raw_fd(), request, &raw mut value) } {
            0.. => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn name(&self) -> String {
        // SAFETY: every field is an integer or bytes, for which zero is valid.
        let mut info: CardInfo = unsafe { std::mem::zeroed() };
        info.card = self.unit;
        // SAFETY: the request reads and writes one `oss_card_info`.
        let result = unsafe { libc::ioctl(self.file.as_raw_fd(), CARD_INFO, &raw mut info) };
        if result < 0 {
            return String::new();
        }
        let length = info.long_name.iter().position(|byte| *byte == 0);
        let name = &info.long_name[..length.unwrap_or(info.long_name.len())];
        String::from_utf8_lossy(name).into_owned()
    }

    /// The master control, or for recording its level or else its source.
    fn control(&self, direction: Direction) -> io::Result<Option<u8>> {
        let present = self.get(DEVMASK)?;
        let has = |mask: c_int, control: u8| mask & (1 << control) != 0;
        let wanted = match direction {
            Direction::Output => [VOL, PCM],
            Direction::Input => [REC, IGAIN],
        };
        if let Some(control) = wanted.into_iter().find(|control| has(present, *control)) {
            return Ok(Some(control));
        }
        if direction == Direction::Output {
            return Ok(None);
        }
        let sources = self.get(RECSRC)?;
        Ok((0..CONTROLS).find(|control| has(sources, *control) && has(present, *control)))
    }

    fn change(&self, direction: Direction, change: Change) -> io::Result<ActionOutcome> {
        if change == Change::Default {
            set_default(self.unit)?;
            return Ok(ActionOutcome::Done);
        }
        let Some(control) = self.control(direction)? else {
            return Ok(ActionOutcome::Refused);
        };
        match change {
            Change::Level(permille) => self.set(control, scaled(self.get(control)?, permille))?,
            Change::Mute(mute) => {
                let (muted, bit) = (self.get(MUTE)?, 1 << control);
                self.set(MUTE, if mute { muted | bit } else { muted & !bit })?;
            }
            Change::Default => {}
        }
        Ok(ActionOutcome::Done)
    }
}

/// Left and right, each in hundredths.
fn sides(volume: c_int) -> [c_int; 2] {
    [volume & 0xff, volume >> 8 & 0xff]
}

fn permille(volume: c_int) -> u16 {
    let [left, right] = sides(volume);
    left.max(right).min(100) as u16 * 10
}

/// The louder side takes the new level, and the other keeps its share.
fn scaled(volume: c_int, permille: u16) -> c_int {
    let level = (c_int::from(permille) + 5) / 10;
    let [left, right] = sides(volume);
    let loudest = left.max(right);
    let share = |side: c_int| {
        (side * level + loudest / 2)
            .checked_div(loudest)
            .unwrap_or(level)
    };
    share(left) | share(right) << 8
}

fn side(mixers: &[Mixer], default: Option<c_int>, direction: Direction) -> Side {
    let served = || mixers.iter().filter(|mixer| mixer.serves(direction));
    let chosen = served().find(|mixer| Some(mixer.unit) == default);
    let control = chosen.and_then(|mixer| Some((mixer, mixer.control(direction).ok().flatten()?)));
    Side {
        default: chosen.map(|mixer| mixer.unit.to_string()),
        level_permille: control.and_then(|(mixer, at)| mixer.get(at).ok().map(permille)),
        muted: control.and_then(|(mixer, at)| Some(mixer.get(MUTE).ok()? & (1 << at) != 0)),
        can_set_level: true,
        can_set_mute: true,
        can_set_default: true,
        devices: served()
            .map(|mixer| Found {
                key: mixer.unit.to_string(),
                name: mixer.name(),
            })
            .collect(),
    }
}

pub struct Host;

impl Host {
    pub fn new() -> io::Result<Self> {
        Ok(Self)
    }

    pub fn read(&mut self) -> Result<Sound, Absent> {
        let mixers = Mixer::all();
        let default = number(DEFAULT_UNIT).ok();
        Ok(Sound {
            linked: true,
            output: side(&mixers, default, Direction::Output),
            input: side(&mixers, default, Direction::Input),
        })
    }

    pub fn compare_ms(&self) -> Option<u64> {
        Some(COMPARE_MS)
    }

    pub fn changes(&self) -> Option<BorrowedFd<'_>> {
        None
    }

    pub fn changed(&mut self) {}

    pub fn apply(&mut self, direction: Direction, key: &str, change: Change) -> ActionOutcome {
        let Some(mixer) = key.parse().ok().and_then(|unit| Mixer::open(unit).ok()) else {
            return ActionOutcome::Refused;
        };
        if !mixer.serves(direction) {
            return ActionOutcome::Refused;
        }
        mixer
            .change(direction, change)
            .unwrap_or(ActionOutcome::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_level_keeps_the_balance() {
        let before = 50 | 25 << 8;
        assert_eq!(permille(before), 500);
        assert_eq!(scaled(before, 1000), 100 | 50 << 8);
        assert_eq!(scaled(before, 0), 0);
        assert_eq!(scaled(0, 500), 50 | 50 << 8);
        for level in (0..=1000).step_by(10) {
            assert_eq!(permille(scaled(100 | 30 << 8, level)), level);
        }
    }
}
