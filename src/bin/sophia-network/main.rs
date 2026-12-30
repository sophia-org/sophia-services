//! The host's main connection and its speed. The access this needs also shows
//! addresses and routes. None of that may be published or logged.
use sophia_service_client::{
    Demand, Error, Session,
    protocol::{Connection, NetworkFacts, Service, State},
};
use sophia_system::provider::{self, Provider};
use std::time::{Duration, Instant};

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
#[path = "bsd.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod host;
// Its parser needs no Linux, so its tests run everywhere.
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod netlink;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Wired,
    Wifi,
    /// Surely carries its traffic over another interface.
    Tunnel,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Link {
    index: u32,
    kind: Kind,
    running: bool,
    received: u64,
    sent: u64,
}

/// A default route over one interface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Route {
    link: u32,
    /// False for one that only programs asking for its interface use. The host
    /// does not say which of several such routes it prefers.
    main: bool,
}

/// Main routes are in order of preference, those of IPv4 first.
struct Host {
    links: Vec<Link>,
    /// When the counters in `links` were read.
    at: Instant,
    routes: Vec<Route>,
}

impl Host {
    fn connection(&self) -> Option<Link> {
        let over = |route: &Route| {
            let mut links = self.links.iter();
            links.find(|link| link.index == route.link && link.running)
        };
        let main = self.routes.iter().filter(|r| r.main).find_map(over)?;
        if main.kind != Kind::Tunnel {
            return Some(*main);
        }
        let physical = |main| {
            let routes = self.routes.iter().filter(move |r| r.main == main);
            let links = routes.filter_map(over);
            links.filter(|link| matches!(link.kind, Kind::Wired | Kind::Wifi))
        };
        let behind = physical(true).next().or_else(|| {
            // The tunnel's own figures are true. A guess between two may not be.
            let only = physical(false).next()?;
            physical(false).all(|link| link == only).then_some(only)
        });
        Some(*behind.unwrap_or(main))
    }
}

/// Bytes per second. A counter that went down gives no speed.
fn speed(before: u64, after: u64, time: Duration) -> Option<u64> {
    let bytes = u128::from(after.checked_sub(before)?);
    u64::try_from((bytes * 1000).checked_div(time.as_millis())?).ok()
}

struct Network {
    host: host::Source,
    generation: Option<u64>,
    previous: Option<(Link, Instant)>,
}

impl Network {
    fn new(host: host::Source) -> Self {
        Self {
            host,
            generation: None,
            previous: None,
        }
    }

    fn facts(&mut self, host: &Host) -> NetworkFacts {
        let link = host.connection();
        let previous = self.previous.take();
        self.previous = link.map(|link| (link, host.at));
        let same = previous
            .zip(link)
            .filter(|((old, _), new)| (old.index, old.kind) == (new.index, new.kind));
        let speeds = same.map(|((old, then), new)| {
            let time = host.at.saturating_duration_since(then);
            (
                speed(old.received, new.received, time),
                speed(old.sent, new.sent, time),
            )
        });
        let (received, sent) = speeds.unwrap_or_default();
        NetworkFacts {
            connection: match link.map(|link| link.kind) {
                None => Connection::Disconnected,
                Some(Kind::Wired) => Connection::Wired,
                Some(Kind::Wifi) => Connection::Wifi,
                Some(Kind::Tunnel | Kind::Other) => Connection::Other,
            },
            received_bytes_per_second: received,
            sent_bytes_per_second: sent,
        }
    }
}

impl Provider for Network {
    const SERVICE: Service = Service::Network;

    fn demand(&mut self, demand: Option<Demand>) {
        let active = demand.filter(|d| d.active).map(|d| d.generation);
        if self.generation != active {
            self.previous = None;
            self.generation = active;
        }
    }

    fn sample(&mut self, session: &mut Session, now: u64) -> Result<(), Error> {
        let Some(generation) = self.generation else {
            return Ok(());
        };
        let state = match self.host.read() {
            Ok(host) => State::Available(self.facts(&host)),
            // Not being able to look is not the same as not being connected.
            Err(_) => {
                self.previous = None;
                State::Waiting
            }
        };
        session.publish_network(generation, state, now)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    provider::run(Network::new(host::Source::open()?))
}

#[cfg(test)]
mod tests;
