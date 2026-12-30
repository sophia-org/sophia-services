use super::*;

fn link(index: u32, kind: Kind) -> Link {
    Link {
        index,
        kind,
        running: true,
        received: 0,
        sent: 0,
    }
}

fn host(links: &[Link], routes: &[(u32, bool)]) -> Host {
    Host {
        links: links.to_vec(),
        at: Instant::now(),
        routes: routes
            .iter()
            .map(|&(link, main)| Route { link, main })
            .collect(),
    }
}

#[test]
fn the_main_connection_is_the_first_running_route_but_not_the_tunnel_over_it() {
    let (wired, wifi, vpn) = (
        link(1, Kind::Wired),
        link(2, Kind::Wifi),
        link(3, Kind::Tunnel),
    );
    let index = |host: Host| host.connection().map(|link| link.index);
    let all = [wired, wifi, vpn];
    assert_eq!(index(host(&all, &[(2, true), (1, true)])), Some(2));
    // The route behind a VPN may be one that only the VPN itself uses.
    assert_eq!(index(host(&all, &[(3, true), (1, false)])), Some(1));
    assert_eq!(index(host(&all, &[(3, true)])), Some(3));
    // Nothing says which of two is behind it, so the tunnel stands for itself.
    assert_eq!(
        index(host(&all, &[(3, true), (1, false), (2, false)])),
        Some(3)
    );
    assert_eq!(
        index(host(&all, &[(3, true), (1, false), (1, false)])),
        Some(1)
    );
    assert_eq!(
        index(host(&all, &[(3, true), (2, true), (1, true)])),
        Some(2)
    );
    // macOS lists tunnels that no ordinary program would use.
    assert_eq!(index(host(&all, &[(3, false)])), None);
    assert_eq!(index(host(&all, &[])), None);
    // An interface that is down, or that left between two readings.
    let down = Link {
        running: false,
        ..wired
    };
    assert_eq!(
        index(host(&[down, wifi], &[(9, true), (1, true), (2, true)])),
        Some(2)
    );
    assert_eq!(index(host(&[down], &[(1, true)])), None);
}

/// A provider that is fed made-up readings, one second apart.
struct Trial(Network, Instant);

impl Trial {
    fn new() -> Self {
        #[cfg(target_os = "linux")]
        let source = super::host::Source::unused();
        #[cfg(not(target_os = "linux"))]
        let source = super::host::Source::open().unwrap();
        Self(Network::new(source), Instant::now())
    }

    fn after(&mut self, received: u64, index: u32) -> (Connection, Option<u64>) {
        self.1 += Duration::from_secs(1);
        let link = Link {
            received,
            ..link(index, Kind::Wired)
        };
        let facts = self.0.facts(&Host {
            at: self.1,
            ..host(&[link], &[(index, true)])
        });
        (facts.connection, facts.received_bytes_per_second)
    }
}

#[test]
fn a_speed_needs_two_readings_of_the_same_connection() {
    use Connection::{Disconnected, Wired};
    let mut trial = Trial::new();
    assert_eq!(trial.after(1_000_000, 1), (Wired, None));
    assert_eq!(trial.after(1_000_500, 1), (Wired, Some(500)));
    // The counter started again, then another interface took over.
    assert_eq!(trial.after(100, 1), (Wired, None));
    assert_eq!(trial.after(300, 1), (Wired, Some(200)));
    assert_eq!(trial.after(9_000_000, 2), (Wired, None));
    // Losing the connection and getting it back gives no false peak.
    let facts = trial.0.facts(&host(&[], &[]));
    assert_eq!(facts.connection, Disconnected);
    assert_eq!(facts.received_bytes_per_second, None);
    assert_eq!(trial.after(9_900_000, 2), (Wired, None));
}

#[test]
fn a_new_demand_starts_from_nothing() {
    let mut trial = Trial::new();
    let demand = |generation, active| Some(Demand { generation, active });
    trial.0.demand(demand(1, true));
    trial.after(0, 1);
    trial.0.demand(demand(1, true));
    assert!(trial.0.previous.is_some());
    trial.0.demand(demand(3, true));
    assert_eq!(trial.after(1000, 1).1, None);
    trial.0.demand(demand(4, false));
    assert!(trial.0.previous.is_none() && trial.0.generation.is_none());
}

#[test]
fn speeds_do_not_overflow_or_divide_by_zero() {
    let second = Duration::from_secs(1);
    assert_eq!(speed(0, 1500, Duration::from_millis(1500)), Some(1000));
    assert_eq!(speed(0, u64::MAX, second), Some(u64::MAX));
    assert_eq!(speed(0, u64::MAX, Duration::from_millis(1)), None);
    assert_eq!(speed(0, 5, Duration::ZERO), None);
}

/// Prints this host's facts to compare with its own tools, without names.
#[test]
#[ignore = "takes five seconds and prints"]
fn show_this_host() {
    let mut network = Network::new(super::host::Source::open().unwrap());
    for _ in 0..5 {
        let host = network.host.read().unwrap();
        let total = host.connection().map(|link| (link.received, link.sent));
        let facts = network.facts(&host);
        println!("{facts:?} total={total:?}");
        std::thread::sleep(Duration::from_secs(1));
    }
}

mod answers {
    use super::super::{Kind, netlink::*};

    fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
        let mut out = (value.len() as u16 + 4).to_ne_bytes().to_vec();
        out.extend(kind.to_ne_bytes());
        out.extend(value);
        out.resize(out.len().next_multiple_of(4), 0);
        out
    }

    fn message(kind: u16, sequence: u32, body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32 + 16).to_ne_bytes().to_vec();
        out.extend(kind.to_ne_bytes());
        out.extend([2, 0]);
        out.extend(sequence.to_ne_bytes());
        out.extend([0; 4]);
        out.extend(body);
        out
    }

    fn interface(hardware: u16, flags: u32, kind: Option<&str>) -> Vec<u8> {
        let mut out = vec![0; 16];
        out[2..4].copy_from_slice(&hardware.to_ne_bytes());
        out[4] = 5;
        out[8..12].copy_from_slice(&flags.to_ne_bytes());
        out.extend(attribute(3, b"eth0\0"));
        let mut counters = [0; 64];
        counters[16] = 10;
        counters[24] = 20;
        out.extend(attribute(23, &counters));
        if let Some(kind) = kind {
            out.extend(attribute(18, &attribute(1, kind.as_bytes())));
        }
        out
    }

    fn route(prefix: u8, table: u8, kind: u8, more: &[u8]) -> Vec<u8> {
        let mut out = vec![2, prefix, 0, 0, table, 0, 0, kind, 0, 0, 0, 0];
        out.extend(more);
        out
    }

    #[test]
    fn an_interface_has_its_kind_state_and_counters() {
        let kind = |hardware, flags, kind| {
            let (link, name) = device(&interface(hardware, flags, kind)).unwrap();
            assert_eq!((name.as_str(), link.index), ("eth0", 5));
            assert_eq!((link.received, link.sent), (10, 20));
            (link.kind, link.running)
        };
        assert_eq!(kind(1, 0x41, None), (Kind::Wired, true));
        assert_eq!(kind(1, 0x01, None), (Kind::Wired, false));
        assert_eq!(kind(1, 0x41, Some("bridge")), (Kind::Other, true));
        assert_eq!(kind(1, 0x41, Some("tun")), (Kind::Tunnel, true));
        assert_eq!(kind(0xfffe, 0x51, Some("wireguard")), (Kind::Tunnel, true));
        assert_eq!(kind(772, 0x49, None), (Kind::Other, true));
        // Modems have one far end too, but carry their own traffic.
        assert_eq!(kind(512, 0x51, Some("ppp")), (Kind::Other, true));
        assert_eq!(kind(0xfffe, 0x51, None), (Kind::Other, true));
    }

    #[test]
    fn only_a_unicast_default_in_the_main_table_counts() {
        let over = [
            attribute(4, &5u32.to_ne_bytes()),
            attribute(6, &100u32.to_ne_bytes()),
        ]
        .concat();
        let found = |body: Vec<u8>| default_route(&body).unwrap();
        assert_eq!(found(route(0, 254, 1, &over)), [(100, 5)]);
        assert_eq!(found(route(1, 254, 1, &over)), []);
        assert_eq!(found(route(0, 255, 1, &over)), []);
        assert_eq!(found(route(0, 254, 7, &over)), []);
        let table = [over.clone(), attribute(15, &1000u32.to_ne_bytes())].concat();
        assert_eq!(found(route(0, 254, 1, &table)), []);
        let hop = |link: u8| [8, 0, 0, 0, link, 0, 0, 0];
        let hops = attribute(9, &[hop(6), hop(7)].concat());
        assert_eq!(found(route(0, 254, 1, &hops)), [(0, 6), (0, 7)]);
        // Only a gateway object. Saying "no route" would be wrong.
        let object = attribute(30, &1u32.to_ne_bytes());
        assert!(default_route(&route(0, 254, 1, &object)).is_err());
        assert_eq!(found(route(8, 254, 1, &object)), []);
    }

    #[test]
    fn a_reply_must_be_whole_ours_and_undisturbed() {
        let body = interface(1, 0x41, None);
        let one = message(NEW_LINK, 4, &body);
        let whole = [one.clone(), message(3, 4, &[0; 4])].concat();
        let read = |bytes: &[u8]| {
            let mut count = 0;
            let mut fault = Ok(());
            let done = answer(bytes, 4, NEW_LINK, &mut fault, |body| {
                device(body)?;
                count += 1;
                Ok(())
            });
            (done, count, fault.is_ok())
        };
        assert_eq!(read(&whole), (true, 1, true));
        assert_eq!(read(&one), (false, 1, true));
        // What an abandoned question left behind is skipped.
        let late = [message(NEW_LINK, 3, &body), message(3, 3, &[0; 4])].concat();
        assert_eq!(read(&[late, whole.clone()].concat()), (true, 1, true));
        for end in 1..whole.len() {
            assert_eq!(read(&whole[..end]).2, end == one.len(), "{end}");
        }
        assert_eq!(read(&message(2, 4, &[0; 20])), (true, 0, false));
        // An error that cut the answer short arrives with its end.
        let cut = message(3, 4, &(-90i32).to_ne_bytes());
        assert_eq!(read(&[one.clone(), cut].concat()), (true, 1, false));
        // After a fault the rest is still read, to its end.
        let mut disturbed = whole;
        disturbed[6] |= 0x10;
        assert_eq!(read(&disturbed), (true, 1, false));
        // An attribute that claims to be longer than its message, or empty.
        for length in [0, 3, 0xffff_u16] {
            let mut wrong = body.clone();
            wrong[16..18].copy_from_slice(&length.to_ne_bytes());
            assert!(device(&wrong).is_err());
        }
    }
}
