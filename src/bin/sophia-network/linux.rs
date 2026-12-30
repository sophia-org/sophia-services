//! Asks the kernel over the socket that Session opened in the host's network. One
//! opened here would see only the sandbox's empty network.
use super::{Host, Kind, Route, netlink};
use std::{
    env, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SOCKET: &str = "SOPHIA_SERVICE_HOST_FD";
/// For everything in one reading, well inside the three seconds after which the
/// value is withdrawn.
const PATIENCE: Duration = Duration::from_millis(500);

/// Room for `ethtool_drvinfo`, the longer of the two structures asked for. The first
/// number of each is the command.
type Answer = [u32; 49];
const GET_DRIVER: u32 = 3;
const GET_LINK_SETTINGS: u32 = 0x4c;
/// Mobile modems and phones that look like Ethernet. The last three also drive some
/// real USB adapters, and nothing here tells those apart.
const NOT_SURELY_WIRED: [&[u8]; 10] = [
    b"cdc_mbim",
    b"qmi_wwan",
    b"huawei_cdc_ncm",
    b"sierra_net",
    b"kalmia",
    b"lg-vl600",
    b"ipheth",
    b"cdc_ncm",
    b"cdc_ether",
    b"rndis_host",
];

fn may_be_modem(answer: &Answer) -> bool {
    let name: Vec<u8> = answer[1..9].iter().flat_map(|n| n.to_ne_bytes()).collect();
    let name = name.split(|byte| *byte == 0).next();
    name.is_none_or(|name| name.is_empty() || NOT_SURELY_WIRED.contains(&name))
}

pub struct Source {
    socket: OwnedFd,
    sequence: u32,
    /// The kernel may still have more of the last answer.
    unfinished: bool,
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
            // Not where an earlier provider on the same socket began.
            sequence: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |time| time.subsec_nanos()),
            unfinished: false,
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
            unfinished: false,
            buffer: Vec::new(),
        }
    }

    fn send(&mut self, question: u16, family: i32) -> io::Result<()> {
        self.sequence = self.sequence.wrapping_add(1);
        let request = netlink::request(question, self.sequence, family as u8);
        // SAFETY: the pointer and length describe `request`.
        let sent = unsafe {
            libc::send(
                self.socket.as_raw_fd(),
                request.as_ptr().cast(),
                request.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        self.unfinished = true;
        Ok(())
    }

    /// The length of the next part of an answer in the buffer.
    fn receive(&mut self, end: Instant) -> io::Result<usize> {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut ready = libc::pollfd {
            fd: self.socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `ready` is one valid entry.
        match unsafe { libc::poll(&raw mut ready, 1, left.as_millis() as i32) } {
            0 => {
                // Nothing is queued, so nothing is left to clear away either.
                self.unfinished = false;
                return Err(io::ErrorKind::TimedOut.into());
            }
            count if count < 0 => return Err(io::Error::last_os_error()),
            _ => {}
        }
        // With MSG_TRUNC the result is the whole length, even if cut short.
        // SAFETY: the pointer and length describe `buffer`.
        let length = unsafe {
            libc::recv(
                self.socket.as_raw_fd(),
                self.buffer.as_mut_ptr().cast(),
                self.buffer.len(),
                libc::MSG_DONTWAIT | libc::MSG_TRUNC,
            )
        };
        if length < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(length as usize)
    }

    /// Reads to the end of an answer, even after a fault in it.
    fn collect(
        &mut self,
        wanted: u16,
        end: Instant,
        mut each: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut fault = Ok(());
        while self.unfinished {
            let length = self.receive(end)?;
            let Some(part) = self.buffer.get(..length).filter(|part| !part.is_empty()) else {
                fault = Err(netlink::invalid());
                continue;
            };
            self.unfinished = !netlink::answer(part, self.sequence, wanted, &mut fault, &mut each);
        }
        fault
    }

    fn ask(
        &mut self,
        (question, wanted): (u16, u16),
        family: i32,
        end: Instant,
        each: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        // What an earlier reading left behind. Whether it was sound does not matter.
        let cleared = self.collect(wanted, end, |_| Ok(()));
        if self.unfinished {
            return cleared;
        }
        self.send(question, family)?;
        self.collect(wanted, end, each)
    }

    /// Asks a device something that takes a name and fills in an answer.
    fn asks(&self, name: &str, question: libc::c_ulong, answer: &mut Answer) -> bool {
        // SAFETY: an all-zero request is valid.
        let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
        if name.len() >= request.ifr_name.len() {
            return false;
        }
        for (to, from) in request.ifr_name.iter_mut().zip(name.bytes()) {
            *to = from as libc::c_char;
        }
        request.ifr_ifru.ifru_data = answer.as_mut_ptr().cast();
        // SAFETY: the wireless question writes at most 16 bytes into the request. The
        // other writes one `ethtool_drvinfo` or one shorter `ethtool_link_settings`
        // to `answer`. The latter's count of zero words asks for nothing after it.
        unsafe { libc::ioctl(self.socket.as_raw_fd(), question as _, &raw mut request) == 0 }
    }

    /// Tells Wi-Fi from wire. The kernel refuses the older wireless question for
    /// Wi-Fi 7 as it does for a wired device, but only a wired one has link settings.
    fn medium(&self, name: &str) -> Kind {
        let ask = |question, command| {
            let mut answer: Answer = [0; 49];
            answer[0] = command;
            self.asks(name, question, &mut answer).then_some(answer)
        };
        if ask(libc::SIOCGIWNAME, 0).is_some() {
            return Kind::Wifi;
        }
        if ask(libc::SIOCETHTOOL, GET_LINK_SETTINGS).is_none() {
            return Kind::Other;
        }
        match ask(libc::SIOCETHTOOL, GET_DRIVER) {
            Some(answer) if !may_be_modem(&answer) => Kind::Wired,
            _ => Kind::Other,
        }
    }

    pub fn read(&mut self) -> io::Result<Host> {
        let end = Instant::now() + PATIENCE;
        let mut found = Vec::new();
        let links = (netlink::GET_LINK, netlink::NEW_LINK);
        self.ask(links, libc::AF_UNSPEC, end, |body| {
            found.push(netlink::device(body)?);
            Ok(())
        })?;
        let mut host = Host {
            links: Vec::new(),
            at: Instant::now(),
            routes: Vec::new(),
        };
        for family in [libc::AF_INET, libc::AF_INET6] {
            let mut routes = Vec::new();
            let question = (netlink::GET_ROUTE, netlink::NEW_ROUTE);
            self.ask(question, family, end, |body| {
                routes.extend(netlink::default_route(body)?);
                Ok(())
            })?;
            routes.sort_by_key(|(metric, _)| *metric);
            let routes = routes.iter();
            host.routes
                .extend(routes.map(|&(_, link)| Route { link, main: true }));
        }
        for (mut link, name) in found {
            // Asking wakes a sleeping device, so leave alone those that do not matter.
            let routed = host.routes.iter().any(|route| route.link == link.index);
            if link.kind == Kind::Wired && link.running && routed {
                link.kind = self.medium(&name);
            }
            host.links.push(link);
        }
        Ok(host)
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
