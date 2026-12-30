//! Asks the kernel over the socket that Session opened in the host's network. One
//! opened here would see only the sandbox's empty network.
use super::{Host, Kind, Route, netlink};
use std::{
    env, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::{Duration, Instant},
};

const SOCKET: &str = "SOPHIA_SERVICE_HOST_FD";
/// Well inside the three seconds after which the value is withdrawn.
const PATIENCE: Duration = Duration::from_millis(500);

pub struct Source {
    socket: OwnedFd,
    sequence: u32,
    buffer: Vec<u8>,
}

fn option(fd: i32, name: i32) -> io::Result<i32> {
    let (mut value, mut size) = (0i32, size_of::<i32>() as libc::socklen_t);
    // SAFETY: `value` has room for the `size` bytes offered.
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            name,
            (&raw mut value).cast(),
            &raw mut size,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

impl Source {
    pub fn open() -> io::Result<Self> {
        let refused = || io::Error::new(io::ErrorKind::InvalidInput, SOCKET);
        let number = env::var(SOCKET).ok().and_then(|n| n.parse::<i32>().ok());
        Self::over(number.filter(|n| *n >= 3).ok_or_else(refused)?)
    }

    fn over(fd: i32) -> io::Result<Self> {
        let refused = || io::Error::new(io::ErrorKind::InvalidInput, SOCKET);
        // SAFETY: fcntl validates the untrusted number. Only its fresh duplicate
        // is transferred into Rust ownership.
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        if copy < 0 {
            return Err(refused());
        }
        // SAFETY: a successful duplication returns a new, open descriptor.
        let socket = unsafe { OwnedFd::from_raw_fd(copy) };
        let is = |name, value| option(copy, name).is_ok_and(|found| found == value);
        if !is(libc::SO_DOMAIN, libc::AF_NETLINK) || !is(libc::SO_PROTOCOL, libc::NETLINK_ROUTE) {
            return Err(refused());
        }
        Ok(Self {
            socket,
            sequence: 0,
            // The kernel fills at most 32 KiB for one part of an answer.
            buffer: vec![0; 64 * 1024],
        })
    }

    /// For tests that supply their own readings.
    #[cfg(test)]
    pub fn unused() -> Self {
        Self {
            socket: std::fs::File::open("/dev/null").unwrap().into(),
            sequence: 0,
            buffer: Vec::new(),
        }
    }

    fn ask(
        &mut self,
        question: u16,
        wanted: u16,
        family: i32,
        mut each: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        self.sequence = self.sequence.wrapping_add(1);
        let request = netlink::request(question, self.sequence, family as u8);
        let fd = self.socket.as_raw_fd();
        // SAFETY: the pointer and length describe `request`.
        let sent = unsafe {
            libc::send(
                fd,
                request.as_ptr().cast(),
                request.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        let end = Instant::now() + PATIENCE;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let mut ready = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `ready` is one valid entry.
            match unsafe { libc::poll(&raw mut ready, 1, left.as_millis() as i32) } {
                0 => return Err(io::ErrorKind::TimedOut.into()),
                count if count < 0 => return Err(io::Error::last_os_error()),
                _ => {}
            }
            // With MSG_TRUNC the result is the whole length, even if cut short.
            // SAFETY: the pointer and length describe `buffer`.
            let length = unsafe {
                libc::recv(
                    fd,
                    self.buffer.as_mut_ptr().cast(),
                    self.buffer.len(),
                    libc::MSG_DONTWAIT | libc::MSG_TRUNC,
                )
            };
            if length < 0 {
                return Err(io::Error::last_os_error());
            }
            let part = self.buffer.get(..length as usize);
            let part = part.filter(|part| !part.is_empty());
            let part = part.ok_or_else(netlink::invalid)?;
            if netlink::answer(part, self.sequence, wanted, &mut each)? {
                return Ok(());
            }
        }
    }

    /// Tells Wi-Fi from wire. The kernel refuses this older question alike for a
    /// wired device and for Wi-Fi 7, and may not know it at all, so only a refusal
    /// from a device with an ordinary queue means wired.
    fn medium(&self, device: &netlink::Device) -> Kind {
        // SAFETY: an all-zero request is valid.
        let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
        if device.name.len() >= request.ifr_name.len() {
            return Kind::Other;
        }
        for (to, from) in request.ifr_name.iter_mut().zip(device.name.bytes()) {
            *to = from as libc::c_char;
        }
        // SAFETY: the kernel writes a name of at most 16 bytes into the request.
        let result = unsafe {
            libc::ioctl(
                self.socket.as_raw_fd(),
                libc::SIOCGIWNAME as _,
                &raw mut request,
            )
        };
        if result == 0 {
            return Kind::Wifi;
        }
        let refused = io::Error::last_os_error().raw_os_error() == Some(libc::EOPNOTSUPP);
        if refused && !device.queueless {
            Kind::Wired
        } else {
            Kind::Other
        }
    }

    pub fn read(&mut self) -> io::Result<Host> {
        let mut found = Vec::new();
        self.ask(
            netlink::GET_LINK,
            netlink::NEW_LINK,
            libc::AF_UNSPEC,
            |body| {
                found.push(netlink::device(body)?);
                Ok(())
            },
        )?;
        let mut host = Host::default();
        for family in [libc::AF_INET, libc::AF_INET6] {
            let mut routes = Vec::new();
            self.ask(netlink::GET_ROUTE, netlink::NEW_ROUTE, family, |body| {
                routes.extend(netlink::default_route(body)?);
                Ok(())
            })?;
            routes.sort_by_key(|(metric, _)| *metric);
            let routes = routes.iter();
            host.routes
                .extend(routes.map(|&(_, link)| Route { link, main: true }));
        }
        for mut device in found {
            if device.link.kind == Kind::Wired {
                device.link.kind = self.medium(&device);
            }
            host.links.push(device.link);
        }
        Ok(host)
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
