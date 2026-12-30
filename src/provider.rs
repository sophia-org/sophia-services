use rustix::event::{PollFd, PollFlags, poll};
use sophia_launch_client::Client;
use sophia_service_client::{Demand, Error};
use sophia_service_client::{
    Session,
    protocol::{INTERVAL_MS, Profile, Service},
};
use std::{
    env, io,
    os::{
        fd::{BorrowedFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    time::{Duration, Instant},
};

fn inherited(key: &str) -> io::Result<UnixStream> {
    let fd = env::var(key)
        .ok()
        .and_then(|n| n.parse::<i32>().ok())
        .filter(|n| *n >= 3)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, key.to_owned()))?;
    // SAFETY: fcntl validates the untrusted number. Only its fresh duplicate
    // is transferred into Rust ownership.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful duplication returns a new, open descriptor.
    let stream = UnixStream::from(unsafe { OwnedFd::from_raw_fd(copy) });
    stream.peer_addr()?;
    Ok(stream)
}

pub trait Provider {
    const SERVICE: Service;
    fn demand(&mut self, demand: Option<Demand>);
    fn sample(&mut self, session: &mut Session, now: u64) -> Result<(), Error>;

    /// When to sample next, if nothing changes before then.
    fn next_sample(&self, now: u64) -> u64 {
        now + INTERVAL_MS
    }

    /// Readable when the host has announced a change.
    fn changes(&self) -> Option<BorrowedFd<'_>> {
        None
    }

    /// Take what `changes` announced. The next sample is then due at once.
    fn changed(&mut self) {}

    /// Perform and answer what Session asks. True when the host may have
    /// changed, so that the next sample is due at once.
    fn act(&mut self, _session: &mut Session, _now: u64) -> Result<bool, Error> {
        Ok(false)
    }
}

pub fn run<P: Provider>(mut provider: P) -> Result<(), Box<dyn std::error::Error>> {
    let origin = Instant::now();
    let now = || origin.elapsed().as_millis() as u64;
    let role = match (
        env::var_os("SOPHIA_SERVICE_9P_FD"),
        env::var_os("SOPHIA_SERVICE_9P_SOCKET"),
    ) {
        (Some(fd), None) => {
            if env::var_os("SOPHIA_LAUNCH_AUTH_FD") == Some(fd) {
                return Err("role and launch streams must be distinct".into());
            }
            inherited("SOPHIA_SERVICE_9P_FD")?
        }
        (None, Some(socket)) if !socket.is_empty() => UnixStream::connect(socket)?,
        _ => return Err("expected exactly one service endpoint".into()),
    };
    let relay = inherited("SOPHIA_LAUNCH_AUTH_FD")?;
    let mut login = Client::over(role, relay, b"service", b"provider")?;
    while !login.ready() {
        login.poll()?;
        login.wait_for_io(Duration::from_millis(10))?;
    }
    let signed = login.into_authenticated()?;
    let mut session = Session::new(
        signed.role,
        signed.root,
        Profile::Provider(P::SERVICE),
        now(),
        10_000,
    )
    .map_err(|e| format!("provider startup failed ({e:?})"))?;
    let mut sample_at = 0;
    let mut generation = None;
    loop {
        session
            .dispatch(now(), 65_536)
            .map_err(|e| format!("service connection ended ({e:?})"))?;
        provider.demand(session.demand());
        let asked = session.demand().map(|demand| demand.generation);
        if generation != asked {
            generation = asked;
            sample_at = 0;
        }
        if provider
            .act(&mut session, now())
            .map_err(|e| format!("action failed ({e:?})"))?
        {
            sample_at = 0;
        }
        let due = session.publish_at().map(|when| when.max(sample_at));
        if due.is_some_and(|at| now() >= at) {
            provider
                .sample(&mut session, now())
                .map_err(|e| format!("publish failed ({e:?})"))?;
            sample_at = provider.next_sample(now());
            continue;
        }
        let interest = session
            .io_interest()
            .map_err(|e| format!("service I/O failed ({e:?})"))?;
        if interest.immediate {
            continue;
        }
        let mut flags = PollFlags::empty();
        if interest.readable {
            flags |= PollFlags::IN;
        }
        if interest.writable {
            flags |= PollFlags::OUT;
        }
        let mut fds = vec![PollFd::from_borrowed_fd(
            session.fd().ok_or("closed service")?,
            flags,
        )];
        // Without demand a change is read later, with everything else.
        let watching = due.is_some();
        if let Some(changes) = provider.changes().filter(|_| watching) {
            fds.push(PollFd::from_borrowed_fd(changes, PollFlags::IN));
        }
        let wake = session.next_wake().into_iter().chain(due).min();
        let timeout = wake
            .map(|at| Duration::from_millis(at.saturating_sub(now())).try_into())
            .transpose()?;
        match poll(&mut fds, timeout.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        if fds.get(1).is_some_and(|fd| !fd.revents().is_empty()) {
            drop(fds);
            provider.changed();
            sample_at = 0;
        }
    }
}
