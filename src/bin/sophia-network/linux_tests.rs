use super::*;
use crate::{Network, NetworkFacts};
use sophia_service_client::protocol::Connection::{Disconnected, Other};
use std::{net::UdpSocket, process::Command, thread::sleep};

/// As Session would open it, in the network this process is in.
fn network() -> Network {
    // SAFETY: this takes no pointer.
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW, libc::NETLINK_ROUTE) };
    assert!(fd >= 0);
    // SAFETY: a successful call returns a new, open descriptor.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    Network::new(Source::over(socket.as_raw_fd()).unwrap())
}

fn look(network: &mut Network) -> NetworkFacts {
    let host = network.host.read().unwrap();
    network.facts(&host)
}

fn ip(arguments: &str) -> bool {
    let mut command = Command::new("ip");
    command
        .args(arguments.split(' '))
        .status()
        .unwrap()
        .success()
}

#[test]
fn a_socket_of_another_kind_is_refused() {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    assert!(Source::over(socket.as_raw_fd()).is_err());
}

/// Run as `unshare -rn`, so that no real connection is touched.
#[test]
#[ignore = "needs a private network"]
fn a_private_network_can_be_lost_and_found() {
    let mut network = network();
    let links = network.host.read().unwrap().links;
    assert_eq!(links.len(), 1, "this is not a private network");
    assert_eq!(look(&mut network).connection, Disconnected);

    for (name, address, metric) in [("d0", "192.0.2.2/24", 200), ("d1", "198.51.100.2/24", 100)] {
        assert!(ip(&format!("link add {name} type dummy")));
        assert!(ip(&format!("addr add {address} dev {name}")));
        assert!(ip(&format!("link set {name} up")));
        assert!(ip(&format!("route add default dev {name} metric {metric}")));
    }
    let index = |network: &mut Network| {
        let host = network.host.read().unwrap();
        host.connection().map(|link| link.index)
    };
    let name = |index| {
        let path = |name: &str| format!("link show dev {name}");
        let shown = |n| {
            Command::new("ip")
                .args(path(n).split(' '))
                .output()
                .unwrap()
        };
        let of = |n| String::from_utf8(shown(n).stdout).unwrap();
        ["d0", "d1"]
            .into_iter()
            .find(|n| of(n).starts_with(&format!("{index}:")))
    };
    // The lower metric wins, though it was added later.
    assert_eq!(name(index(&mut network).unwrap()), Some("d1"));
    assert!(ip("link set d1 down"));
    assert_eq!(name(index(&mut network).unwrap()), Some("d0"));

    // A dummy device drops what it is given, but counts it.
    let first = look(&mut network);
    assert_eq!(
        (first.connection, first.sent_bytes_per_second),
        (Other, None)
    );
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    for _ in 0..100 {
        socket.send_to(&[0; 1000], "203.0.113.1:9").unwrap();
    }
    sleep(Duration::from_secs(1));
    let sent = look(&mut network).sent_bytes_per_second.unwrap();
    assert!((90_000..120_000).contains(&sent), "{sent}");

    // One route with two gateways, the first of which loses its cable.
    assert!(ip("link set d1 up"));
    assert!(ip(
        "route replace default metric 50 nexthop dev d1 nexthop dev d0"
    ));
    assert!(ip("link set d1 carrier off"));
    assert_eq!(name(index(&mut network).unwrap()), Some("d0"));
    assert!(ip("route del default metric 50"));

    assert!(ip("route del default dev d0"));
    let lost = look(&mut network);
    assert_eq!(
        (lost.connection, lost.sent_bytes_per_second),
        (Disconnected, None)
    );
    // Over IPv6 alone, and without a peak on the way back.
    assert!(ip("-6 addr add 2001:db8::2/64 dev d0 nodad"));
    assert!(ip("-6 route add default via 2001:db8::1 dev d0"));
    let back = look(&mut network);
    assert_eq!((back.connection, back.sent_bytes_per_second), (Other, None));
}

#[test]
fn an_answer_that_was_given_up_does_not_spoil_the_next() {
    let mut network = network();
    network
        .host
        .send(netlink::GET_LINK, libc::AF_UNSPEC)
        .unwrap();
    assert!(!network.host.read().unwrap().links.is_empty());
    // No time at all is an error, and the reading after it still works.
    let question = (netlink::GET_LINK, netlink::NEW_LINK);
    let now = Instant::now();
    assert!(network.host.ask(question, 0, now, |_| Ok(())).is_err());
    assert!(!network.host.read().unwrap().links.is_empty());
}

#[test]
fn a_modem_that_looks_like_ethernet_is_not_called_wired() {
    let answer = |name: &[u8]| {
        let mut answer: Answer = [0; 49];
        for (at, byte) in name.iter().enumerate() {
            let mut word = answer[1 + at / 4].to_ne_bytes();
            word[at % 4] = *byte;
            answer[1 + at / 4] = u32::from_ne_bytes(word);
        }
        answer
    };
    assert!(may_be_modem(&answer(b"cdc_mbim")));
    assert!(may_be_modem(&answer(b"qmi_wwan")));
    assert!(may_be_modem(&answer(b"")));
    assert!(!may_be_modem(&answer(b"r8152")));
    assert!(!may_be_modem(&answer(&[b'x'; 32])));
}
