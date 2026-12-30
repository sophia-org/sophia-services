//! macOS and FreeBSD: routes from a system table, and each interface's medium.
use super::{Host, Kind, Link, Route};
use std::{
    ffi::{c_int, c_ulong},
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr,
    time::Instant,
};

/// The header of one route, and the padding between the addresses after it.
#[cfg(target_os = "macos")]
const ROUTE: (usize, usize) = (size_of::<libc::rt_msghdr>(), 4);
#[cfg(target_os = "freebsd")]
const ROUTE: (usize, usize) = (152, 8);
/// The bit that marks a route as main or not, and its value on a main one. On
/// macOS only programs that ask for the interface use a scoped route.
#[cfg(target_os = "macos")]
const MAIN: (c_int, c_int) = (libc::RTF_IFSCOPE, 0);
#[cfg(target_os = "freebsd")]
const MAIN: (c_int, c_int) = (libc::RTF_UP, libc::RTF_UP);

const ETHERNET: u8 = 6;
/// Interfaces with one far end that are not tunnels over another: modems. FreeBSD
/// gives its VPN devices the first of these types, so there it means nothing.
#[cfg(target_os = "macos")]
const MODEMS: [u8; 2] = [0x17, 0xff];
#[cfg(target_os = "freebsd")]
const MODEMS: [u8; 0] = [];
/// FreeBSD does not mark WireGuard as having one far end.
const WIREGUARD: u8 = 0xf8;
const UP_AND_RUNNING: c_int = libc::IFF_UP | libc::IFF_RUNNING;

/// `ifmediareq`
#[cfg_attr(target_os = "macos", repr(C, packed(4)))]
#[cfg_attr(target_os = "freebsd", repr(C))]
struct Media {
    name: [u8; 16],
    current: c_int,
    mask: c_int,
    status: c_int,
    active: c_int,
    count: c_int,
    list: *mut c_int,
}
const GET_MEDIA: c_ulong =
    0xc000_0000 | ((size_of::<Media>() as c_ulong) << 16) | ((b'i' as c_ulong) << 8) | 56;
const _: () = assert!(size_of::<Media>() == if cfg!(target_os = "macos") { 44 } else { 48 });

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected system table")
}

fn number<const N: usize>(from: &[u8], at: usize) -> io::Result<[u8; N]> {
    let part = from.get(at..).and_then(|rest| rest.first_chunk());
    part.copied().ok_or_else(invalid)
}

/// The messages of a table, each starting with its own length.
fn messages(mut rest: &[u8], header: usize) -> io::Result<Vec<&[u8]>> {
    let mut all = Vec::new();
    while !rest.is_empty() {
        let length = usize::from(u16::from_ne_bytes(number(rest, 0)?));
        if length < header {
            return Err(invalid());
        }
        let message;
        (message, rest) = rest.split_at_checked(length).ok_or_else(invalid)?;
        all.push(message);
    }
    Ok(all)
}

fn table(family: c_int, kind: c_int) -> io::Result<Vec<u8>> {
    let mut name = [libc::CTL_NET, libc::PF_ROUTE, 0, family, kind, 0];
    let mut call = |to: *mut u8, size: &mut usize| {
        // SAFETY: `to` is null or has room for `size` bytes.
        let result = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                name.len() as _,
                to.cast(),
                size,
                ptr::null_mut(),
                0,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    let mut size = 0;
    match call(ptr::null_mut(), &mut size) {
        // A host without IPv6 has no routes for it.
        Err(error) if error.raw_os_error() == Some(libc::EAFNOSUPPORT) => return Ok(Vec::new()),
        result => result?,
    }
    // It may grow before it is read.
    size = size * 2 + 4096;
    let mut bytes = vec![0; size];
    call(bytes.as_mut_ptr(), &mut size)?;
    bytes.truncate(size);
    Ok(bytes)
}

/// Whether both the destination and its mask, the first and third address, are
/// zero. A mask alone tells `0.0.0.0/0` from the `0.0.0.0/1` of some VPNs.
fn is_default(addresses: c_int, mut rest: &[u8], family: c_int) -> bool {
    let start = if family == libc::AF_INET { 4 } else { 8 };
    let length = if family == libc::AF_INET { 4 } else { 16 };
    if addresses & 1 == 0 {
        return false;
    }
    for bit in 0..3 {
        if addresses & (1 << bit) == 0 {
            continue;
        }
        let Some(&size) = rest.first() else {
            return false;
        };
        let size = usize::from(size);
        let Some(address) = rest.get(..size) else {
            return false;
        };
        // An address may end early. What is missing is zero.
        let value = address.get(start..).unwrap_or(&[]);
        if bit != 1 && value.iter().take(length).any(|byte| *byte != 0) {
            return false;
        }
        let step = size.max(1).next_multiple_of(ROUTE.1);
        rest = rest.get(step..).unwrap_or(&[]);
    }
    true
}

fn default_routes(bytes: &[u8], family: c_int) -> io::Result<Vec<Route>> {
    let mut routes = Vec::new();
    for message in messages(bytes, ROUTE.0)? {
        let flags = c_int::from_ne_bytes(number(message, 8)?);
        let addresses = c_int::from_ne_bytes(number(message, 12)?);
        let unusable = libc::RTF_HOST | libc::RTF_REJECT | libc::RTF_BLACKHOLE;
        if flags & libc::RTF_UP != 0
            && flags & unusable == 0
            && is_default(addresses, &message[ROUTE.0..], family)
        {
            routes.push(Route {
                link: u16::from_ne_bytes(number(message, 4)?).into(),
                main: flags & MAIN.0 == MAIN.1,
            });
        }
    }
    Ok(routes)
}

pub struct Source {
    socket: OwnedFd,
}

impl Source {
    pub fn open() -> io::Result<Self> {
        // SAFETY: this takes no pointer. The socket only asks about interfaces.
        let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful call returns a new, open descriptor.
        let socket = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: the descriptor is open.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { socket })
    }

    /// The kind of an Ethernet-like interface, and whether its medium is connected.
    fn medium(&self, name: &[u8]) -> (Kind, bool) {
        let mut media = Media {
            name: [0; 16],
            current: 0,
            mask: 0,
            status: 0,
            active: 0,
            count: 0,
            list: ptr::null_mut(),
        };
        if name.len() >= media.name.len() {
            return (Kind::Other, true);
        }
        media.name[..name.len()].copy_from_slice(name);
        // SAFETY: with a count of zero the kernel writes only to `media`.
        if unsafe { libc::ioctl(self.socket.as_raw_fd(), GET_MEDIA, &raw mut media) } < 0 {
            return (Kind::Other, true);
        }
        let kind = match media.current & 0xe0 {
            0x20 if self.is_virtual(&media.name) => Kind::Other,
            0x20 => Kind::Wired,
            0x80 => Kind::Wifi,
            _ => Kind::Other,
        };
        // Bit 0 says that bit 1, connected, means something.
        (kind, media.status & 3 != 1)
    }

    /// Several virtual devices say that they are Ethernet, even if Wi-Fi is behind
    /// them. FreeBSD puts each in a group beside the one that holds everything.
    #[cfg(target_os = "freebsd")]
    fn is_virtual(&self, name: &[u8; 16]) -> bool {
        /// `ifgroupreq`
        #[repr(C)]
        struct Groups {
            name: [u8; 16],
            length: u32,
            list: *mut u8,
            rest: usize,
        }
        const GET_GROUPS: c_ulong =
            0xc000_0000 | ((size_of::<Groups>() as c_ulong) << 16) | ((b'i' as c_ulong) << 8) | 136;
        const _: () = assert!(size_of::<Groups>() == 40);
        let mut groups = Groups {
            name: *name,
            length: 0,
            list: ptr::null_mut(),
            rest: 0,
        };
        // SAFETY: with a length of zero the kernel writes only the length it needs.
        let result = unsafe { libc::ioctl(self.socket.as_raw_fd(), GET_GROUPS, &raw mut groups) };
        // Each group takes 16 bytes.
        result < 0 || groups.length > 16
    }

    #[cfg(target_os = "macos")]
    fn is_virtual(&self, _: &[u8; 16]) -> bool {
        false
    }

    fn link(&self, index: u32, name: &[u8], flags: c_int, medium: u8, bytes: (u64, u64)) -> Link {
        let one_end = flags & libc::IFF_POINTOPOINT != 0;
        let (kind, connected) = if medium == WIREGUARD || (one_end && !MODEMS.contains(&medium)) {
            (Kind::Tunnel, true)
        } else if medium == ETHERNET && !one_end {
            self.medium(name)
        } else {
            (Kind::Other, true)
        };
        Link {
            index,
            kind,
            running: connected && flags & UP_AND_RUNNING == UP_AND_RUNNING,
            received: bytes.0,
            sent: bytes.1,
        }
    }

    #[cfg(target_os = "macos")]
    fn links(&self) -> io::Result<Vec<Link>> {
        use std::mem::offset_of;
        const DATA: usize = offset_of!(libc::if_msghdr2, ifm_data);
        const ADDRESS: usize = size_of::<libc::if_msghdr2>();
        const INTERFACE: u8 = 0x12;
        let bytes = table(0, libc::NET_RT_IFLIST2)?;
        let mut links = Vec::new();
        for message in messages(&bytes, 4)? {
            if message[3] != INTERFACE {
                continue;
            }
            let count = |at| number(message, DATA + at).map(u64::from_ne_bytes);
            // `sockaddr_dl`: the name's length at 5 and the name at 8.
            let [length] = number(message, ADDRESS + 5)?;
            let name = message.get(ADDRESS + 8..).unwrap_or(&[]);
            let name = name.get(..length.into()).ok_or_else(invalid)?;
            let index = number(message, offset_of!(libc::if_msghdr2, ifm_index))?;
            let flags = number(message, offset_of!(libc::if_msghdr2, ifm_flags))?;
            let [medium] = number(message, DATA)?;
            links.push(self.link(
                u16::from_ne_bytes(index).into(),
                name,
                c_int::from_ne_bytes(flags),
                medium,
                (
                    count(offset_of!(libc::if_data64, ifi_ibytes))?,
                    count(offset_of!(libc::if_data64, ifi_obytes))?,
                ),
            ));
        }
        Ok(links)
    }

    #[cfg(target_os = "freebsd")]
    fn links(&self) -> io::Result<Vec<Link>> {
        let mut first = ptr::null_mut();
        // SAFETY: `first` receives a list that is freed below.
        if unsafe { libc::getifaddrs(&raw mut first) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut links = Vec::new();
        let mut next = first;
        // SAFETY: the list stays valid until it is freed, and ends with null.
        while let Some(entry) = unsafe { next.as_ref() } {
            next = entry.ifa_next;
            if entry.ifa_addr.is_null() || entry.ifa_data.is_null() {
                continue;
            }
            // SAFETY: a non-null address is at least a `sockaddr`.
            if c_int::from(unsafe { (*entry.ifa_addr).sa_family }) != libc::AF_LINK {
                continue;
            }
            // SAFETY: a link entry holds a `sockaddr_dl` and an `if_data`.
            let (address, data) = unsafe {
                (
                    ptr::read_unaligned(entry.ifa_addr.cast::<libc::sockaddr_dl>()),
                    ptr::read_unaligned(entry.ifa_data.cast::<libc::if_data>()),
                )
            };
            // SAFETY: the name is a C string in the same list.
            let name = unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) };
            links.push(self.link(
                address.sdl_index.into(),
                name.to_bytes(),
                entry.ifa_flags as c_int,
                data.ifi_type,
                (data.ifi_ibytes, data.ifi_obytes),
            ));
        }
        // SAFETY: `first` came from getifaddrs and nothing borrows from it now.
        unsafe { libc::freeifaddrs(first) };
        Ok(links)
    }

    pub fn read(&mut self) -> io::Result<Host> {
        let mut routes = Vec::new();
        for family in [libc::AF_INET, libc::AF_INET6] {
            let bytes = table(family, libc::NET_RT_DUMP)?;
            routes.extend(default_routes(&bytes, family)?);
        }
        Ok(Host {
            links: self.links()?,
            at: Instant::now(),
            routes,
        })
    }
}

#[cfg(test)]
#[path = "bsd_tests.rs"]
mod tests;
