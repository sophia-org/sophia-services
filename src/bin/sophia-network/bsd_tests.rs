use super::*;

/// One route message with a destination, a gateway and a mask.
fn route(flags: c_int, destination: &[u8], mask: &[u8]) -> Vec<u8> {
    let mut out = vec![0; ROUTE.0];
    out[4] = 7;
    out[8..12].copy_from_slice(&flags.to_ne_bytes());
    out[12..16].copy_from_slice(&7i32.to_ne_bytes());
    for address in [destination, &[16, 2, 0, 0, 10, 0, 0, 1][..], mask] {
        let mut address = address.to_vec();
        if address[0] != 0 {
            address.resize(address[0].into(), 0);
        }
        address.resize(address.len().next_multiple_of(ROUTE.1), 0);
        out.extend(address);
    }
    let length = out.len() as u16;
    out[..2].copy_from_slice(&length.to_ne_bytes());
    out
}

#[test]
fn only_a_usable_route_to_everywhere_is_a_default() {
    let up = libc::RTF_UP | libc::RTF_GATEWAY;
    let any = [16, 2];
    let found = |bytes: Vec<u8>| default_routes(&bytes, libc::AF_INET).unwrap().len();
    assert_eq!(found(route(up, &any, &[0])), 1);
    assert_eq!(found(route(up, &any, &[7, 2, 0, 0, 0, 0, 0])), 1);
    // Half of all addresses, as some VPNs use.
    assert_eq!(found(route(up, &any, &[5, 2, 0, 0, 128])), 0);
    assert_eq!(found(route(up, &[16, 2, 0, 0, 10], &[0])), 0);
    assert_eq!(found(route(up | libc::RTF_REJECT, &any, &[0])), 0);
    assert_eq!(found(route(libc::RTF_GATEWAY, &any, &[0])), 0);
}

#[test]
fn a_table_cut_anywhere_is_refused_or_shorter_but_never_read_past() {
    let one = route(libc::RTF_UP, &[16, 2], &[0]);
    let two = [one.clone(), one.clone()].concat();
    for end in 0..two.len() {
        let result = default_routes(&two[..end], libc::AF_INET);
        assert_eq!(result.is_ok(), end == 0 || end == one.len(), "{end}");
    }
    let mut wrong = one;
    wrong[0] = 0;
    wrong[1] = 0;
    assert!(default_routes(&wrong, libc::AF_INET).is_err());
}

#[test]
fn this_host_can_be_read() {
    let host = Source::open().unwrap().read().unwrap();
    assert!(!host.links.is_empty());
}
