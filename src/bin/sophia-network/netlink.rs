//! Reads the kernel's answers to the two questions `linux.rs` asks.
use super::{Kind, Link};
use std::io;

pub const NEW_LINK: u16 = 16;
pub const GET_LINK: u16 = 18;
pub const NEW_ROUTE: u16 = 24;
pub const GET_ROUTE: u16 = 26;
const ERROR: u16 = 2;
const DONE: u16 = 3;
/// The kernel's tables changed while it answered.
const INTERRUPTED: u16 = 0x10;

const UP_AND_RUNNING: u32 = 0x1 | 0x40;
const POINT_TO_POINT: u32 = 0x10;
const ETHERNET: u16 = 1;
const MAIN_TABLE: u32 = 254;
const UNICAST: u8 = 1;

pub fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected kernel reply")
}

fn bytes<const N: usize>(from: &[u8], at: usize) -> io::Result<[u8; N]> {
    let part = from.get(at..).and_then(|rest| rest.first_chunk());
    part.copied().ok_or_else(invalid)
}

fn u16_at(from: &[u8], at: usize) -> io::Result<u16> {
    bytes(from, at).map(u16::from_ne_bytes)
}

fn u32_at(from: &[u8], at: usize) -> io::Result<u32> {
    bytes(from, at).map(u32::from_ne_bytes)
}

fn u64_at(from: &[u8], at: usize) -> io::Result<u64> {
    bytes(from, at).map(u64::from_ne_bytes)
}

/// Splits off one item whose header holds its own length.
fn take<'a>(rest: &mut &'a [u8], length: usize, header: usize) -> io::Result<&'a [u8]> {
    if length < header {
        return Err(invalid());
    }
    let item = rest.get(..length).ok_or_else(invalid)?;
    *rest = rest.get(length.next_multiple_of(4)..).unwrap_or(&[]);
    Ok(item)
}

/// Every attribute as its type and value.
fn attributes(mut rest: &[u8]) -> io::Result<Vec<(u16, &[u8])>> {
    let mut all = Vec::new();
    while !rest.is_empty() {
        let length = u16_at(rest, 0)?.into();
        let item = take(&mut rest, length, 4)?;
        all.push((u16_at(item, 2)? & 0x3fff, &item[4..]));
    }
    Ok(all)
}

/// A request for everything of one kind, for one address family.
pub fn request(kind: u16, sequence: u32, family: u8) -> Vec<u8> {
    // `ifinfomsg` or `rtmsg` follows the 16-byte header.
    let length = if kind == GET_LINK { 32 } else { 28 };
    let mut out = vec![0; length];
    out[..4].copy_from_slice(&(length as u32).to_ne_bytes());
    out[4..6].copy_from_slice(&kind.to_ne_bytes());
    out[6..8].copy_from_slice(&0x301u16.to_ne_bytes()); // Request, and dump.
    out[8..12].copy_from_slice(&sequence.to_ne_bytes());
    out[16] = family;
    out
}

/// Passes on each wanted message. True once the answer is complete.
pub fn answer(
    mut rest: &[u8],
    sequence: u32,
    wanted: u16,
    mut each: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<bool> {
    while !rest.is_empty() {
        let length = u32_at(rest, 0)? as usize;
        let message = take(&mut rest, length, 16)?;
        // Left over from an answer that was given up.
        if u32_at(message, 8)? != sequence {
            continue;
        }
        if u16_at(message, 6)? & INTERRUPTED != 0 {
            return Err(invalid());
        }
        match u16_at(message, 4)? {
            DONE => return Ok(true),
            ERROR => return Err(invalid()),
            kind if kind == wanted => each(&message[16..])?,
            _ => {}
        }
    }
    Ok(false)
}

/// An interface, with what the wireless question needs. A plain Ethernet device
/// reads as wired until that question is asked.
pub struct Device {
    pub link: Link,
    pub name: String,
    /// Wi-Fi drivers do their own queueing. Wired ones leave it to the kernel.
    pub queueless: bool,
}

pub fn device(body: &[u8]) -> io::Result<Device> {
    let (hardware, index, flags) = (u16_at(body, 2)?, u32_at(body, 4)?, u32_at(body, 8)?);
    let (mut name, mut virtual_kind, mut counters) = (String::new(), None, None);
    let mut queueless = false;
    for (kind, value) in attributes(body.get(16..).ok_or_else(invalid)?)? {
        match kind {
            3 => name = text(value),
            6 => queueless = text(value) == "noqueue",
            18 => {
                let details = attributes(value)?;
                virtual_kind = details
                    .iter()
                    .find(|(kind, _)| *kind == 1)
                    .map(|d| text(d.1));
            }
            23 => counters = Some((u64_at(value, 16)?, u64_at(value, 24)?)),
            _ => {}
        }
    }
    let kind = if flags & POINT_TO_POINT != 0 || virtual_kind.as_deref() == Some("tun") {
        Kind::Tunnel
    } else if hardware == ETHERNET && virtual_kind.is_none() {
        Kind::Wired
    } else {
        Kind::Other
    };
    let (received, sent) = counters.ok_or_else(invalid)?;
    let running = flags & UP_AND_RUNNING == UP_AND_RUNNING;
    let link = Link {
        index,
        kind,
        running,
        received,
        sent,
    };
    Ok(Device {
        link,
        name,
        queueless,
    })
}

fn text(value: &[u8]) -> String {
    let end = value.iter().position(|b| *b == 0).unwrap_or(value.len());
    String::from_utf8_lossy(&value[..end]).into_owned()
}

/// The metric and interface of a default route in the main table.
pub fn default_route(body: &[u8]) -> io::Result<Option<(u32, u32)>> {
    let [_, prefix, source, _, table, _, _, kind] = bytes(body, 0)?;
    let (mut table, mut metric, mut link) = (u32::from(table), 0, None);
    for (attribute, value) in attributes(body.get(12..).ok_or_else(invalid)?)? {
        match attribute {
            4 => link = Some(u32_at(value, 0)?),
            6 => metric = u32_at(value, 0)?,
            // Several gateways share the route. The first stands for it.
            9 if link.is_none() => link = Some(u32_at(value, 4)?),
            15 => table = u32_at(value, 0)?,
            _ => {}
        }
    }
    let wanted = prefix == 0 && source == 0 && table == MAIN_TABLE && kind == UNICAST;
    Ok(link.filter(|_| wanted).map(|link| (metric, link)))
}
