use std::net::IpAddr;

use axum::http::{HeaderMap, HeaderValue};

use super::{
    FORWARDED_FOR, MAX_HOPS, MAX_TRUSTED, Net, ProxyCounts, ProxyStats, Source, TrustedProxies,
};

fn ip(text: &str) -> IpAddr {
    text.parse().expect("a test address")
}

fn headers(lines: &[&str]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for line in lines {
        h.append(
            FORWARDED_FOR,
            HeaderValue::from_str(line).expect("a header value"),
        );
    }
    h
}

fn proxies(list: &str) -> TrustedProxies {
    TrustedProxies::parse(list).expect("a trusted list")
}

#[test]
fn networks_are_read_and_matched() {
    let n = Net::parse("10.0.0.0/8").expect("a network");
    assert!(n.contains(ip("10.255.1.2")));
    assert!(!n.contains(ip("11.0.0.1")));
    assert!(
        n.contains(ip("::ffff:10.1.2.3")),
        "a mapped address counts as IPv4"
    );
    assert!(
        !n.contains(ip("::a00:1")),
        "IPv6 is never in an IPv4 network"
    );
    let one = Net::parse("192.0.2.7").expect("an address");
    assert!(one.contains(ip("192.0.2.7")) && !one.contains(ip("192.0.2.8")));
    let v6 = Net::parse("2001:db8::/32").expect("a v6 network");
    assert!(v6.contains(ip("2001:db8:1::5")) && !v6.contains(ip("2001:db9::1")));
    let host = Net::parse("2001:db8::1").expect("a v6 address");
    assert!(host.contains(ip("2001:db8::1")) && !host.contains(ip("2001:db8::2")));
    assert_eq!(
        Net::parse("::ffff:10.0.0.0/8").expect("mapped"),
        Net::parse("10.0.0.0/8").expect("plain")
    );
}

#[test]
fn bad_networks_are_refused() {
    for (text, why) in [
        ("0.0.0.0/0", "wider than a /8"),
        ("::/0", "wider than a /16"),
        ("0.0.0.0/1", "wider than a /8"),
        ("128.0.0.0/7", "wider than a /8"),
        ("::ffff:0.0.0.0/1", "wider than a /8"),
        ("2000::/3", "wider than a /16"),
        ("10.0.0.5/8", "bits set past its prefix"),
        ("10.0.0.0/33", "prefix must be"),
        ("2001:db8::/129", "prefix must be"),
        ("10.0.0.0/x", "prefix must be"),
        ("proxy.internal", "not an address"),
        ("10.0.0/8", "not an address"),
    ] {
        let err = Net::parse(text).expect_err(text);
        assert!(err.contains(why), "{text}: {err}");
    }
}

#[test]
fn the_list_is_parsed_blanks_skipped_and_bounded() {
    assert!(proxies("").is_empty());
    assert!(proxies(" , ").is_empty());
    let p = proxies(" 10.0.0.0/8 , 2001:db8::/32,");
    assert!(p.trusts(ip("10.1.1.1")) && p.trusts(ip("2001:db8::9")) && !p.trusts(ip("192.0.2.1")));
    let at = vec!["192.0.2.1"; MAX_TRUSTED].join(",");
    assert!(
        TrustedProxies::parse(&at).is_ok(),
        "the limit itself is accepted"
    );
    let over = format!("{at},192.0.2.1");
    let err = TrustedProxies::parse(&over).expect_err("past the limit");
    assert!(err.contains("at most 1024"), "{err}");
    let err = TrustedProxies::parse("10.0.0.0/8,0.0.0.0/1,128.0.0.0/1").expect_err("every address");
    assert!(err.contains("wider than a /8"), "{err}");
    assert!(
        TrustedProxies::parse("10.0.0.0/8,2001::/16").is_ok(),
        "the widest allowed"
    );
}

#[test]
fn an_untrusted_peer_is_the_client_whatever_it_sends() {
    let p = proxies("10.0.0.0/8");
    assert_eq!(
        p.client(ip("192.0.2.50"), &headers(&["203.0.113.9"])),
        (ip("192.0.2.50"), Source::Socket)
    );
    // No proxy trusted at all: the default.
    assert_eq!(
        TrustedProxies::default().client(ip("10.0.0.5"), &headers(&["203.0.113.9"])),
        (ip("10.0.0.5"), Source::Socket)
    );
}

#[test]
fn the_rightmost_untrusted_entry_is_the_client() {
    let p = proxies("10.0.0.0/8");
    let peer = ip("10.0.0.5");
    assert_eq!(
        p.client(peer, &headers(&["198.51.100.7"])),
        (ip("198.51.100.7"), Source::Forwarded)
    );
    // Whatever the client wrote on the left is never read.
    assert_eq!(
        p.client(peer, &headers(&["1.2.3.4, 198.51.100.7"])),
        (ip("198.51.100.7"), Source::Forwarded)
    );
    // Trusted hops on the right are skipped.
    assert_eq!(
        p.client(
            peer,
            &headers(&["1.2.3.4, 198.51.100.7, 10.9.9.9 ,10.1.1.1"])
        ),
        (ip("198.51.100.7"), Source::Forwarded)
    );
    // Several lines: the last line holds the nearest hops.
    assert_eq!(
        p.client(peer, &headers(&["1.2.3.4", "198.51.100.7", "10.1.1.1"])),
        (ip("198.51.100.7"), Source::Forwarded)
    );
}

#[test]
fn ports_brackets_and_mapped_entries_are_read() {
    let p = proxies("10.0.0.0/8");
    let peer = ip("10.0.0.5");
    for (entry, want) in [
        ("198.51.100.7:4711", "198.51.100.7"),
        ("[2001:db8::7]", "2001:db8::7"),
        ("[2001:db8::7]:443", "2001:db8::7"),
        ("2001:db8::7", "2001:db8::7"),
        ("::ffff:198.51.100.7", "198.51.100.7"),
    ] {
        assert_eq!(
            p.client(peer, &headers(&[entry])),
            (ip(want), Source::Forwarded),
            "{entry}"
        );
    }
    // A mapped peer is trusted like its IPv4 form.
    assert_eq!(
        p.client(ip("::ffff:10.0.0.5"), &headers(&["198.51.100.7"])),
        (ip("198.51.100.7"), Source::Forwarded)
    );
}

#[test]
fn a_broken_entry_stops_at_the_last_trusted_hop() {
    let p = proxies("10.0.0.0/8");
    let peer = ip("10.0.0.5");
    for line in [
        "unknown",
        "198.51.100.7, _hidden",
        "198.51.100.7:99999",
        "[2001:db8::7]x",
        "198.51.100.7, garbage, 10.2.2.2",
    ] {
        let want = if line.ends_with("10.2.2.2") {
            "10.2.2.2"
        } else {
            "10.0.0.5"
        };
        assert_eq!(
            p.client(peer, &headers(&[line])),
            (ip(want), Source::Malformed),
            "{line}"
        );
    }
    let mut h = HeaderMap::new();
    h.append(
        FORWARDED_FOR,
        HeaderValue::from_bytes(b"198.51.100.\xff").expect("opaque bytes"),
    );
    assert_eq!(p.client(peer, &h), (peer, Source::Malformed));
}

#[test]
fn a_trusted_peer_without_a_client_or_with_only_trusted_hops() {
    let p = proxies("10.0.0.0/8");
    let peer = ip("10.0.0.5");
    assert_eq!(p.client(peer, &HeaderMap::new()), (peer, Source::Socket));
    assert_eq!(p.client(peer, &headers(&[" , "])), (peer, Source::Socket));
    assert_eq!(
        p.client(peer, &headers(&["10.3.3.3, 10.1.1.1"])),
        (ip("10.3.3.3"), Source::Forwarded),
        "a request from inside: the leftmost hop"
    );
}

#[test]
fn counts_follow_the_source() {
    let c = ProxyCounts::default();
    for s in [
        Source::Socket,
        Source::Forwarded,
        Source::Forwarded,
        Source::Malformed,
        Source::TooLong,
        Source::TooLong,
    ] {
        c.count(s);
    }
    assert_eq!(
        c.snapshot(),
        ProxyStats {
            forwarded: 2,
            malformed: 1,
            too_long: 2,
        }
    );
}

#[test]
fn the_walk_stops_after_the_most_trusted_hops() {
    let p = proxies("10.0.0.0/8");
    let peer = ip("10.0.0.5");
    // The client right before the cap is still read.
    let mut hops: Vec<String> = (0..MAX_HOPS - 1)
        .map(|i| format!("10.0.{}.{}", i / 250, i % 250 + 1))
        .collect();
    let within = format!("198.51.100.7, {}", hops.join(", "));
    assert_eq!(
        p.client(peer, &headers(&[&within])),
        (ip("198.51.100.7"), Source::Forwarded)
    );
    // One trusted hop more and the walk stops at the last hop it read, never past it.
    hops.push("10.9.9.9".to_owned());
    let past = format!("198.51.100.7, {}", hops.join(", "));
    let (client, source) = p.client(peer, &headers(&[&past]));
    assert_eq!(source, Source::TooLong, "a long chain, not a broken entry");
    assert_eq!(
        client,
        ip(hops.first().expect("a hop")),
        "the last hop read, leftmost of the cap"
    );
    // A header of 100,000 trusted entries costs the same walk.
    let flood = vec!["10.1.1.1"; 100_000].join(",");
    assert_eq!(
        p.client(peer, &headers(&[&flood])),
        (ip("10.1.1.1"), Source::TooLong)
    );
}

#[test]
fn odd_entries_are_pinned() {
    let p = proxies("10.0.0.0/8");
    let peer = ip("10.0.0.5");
    // Zone ids, leading zeros and inner blanks are not addresses.
    for entry in [
        "fe80::1%eth0",
        "[fe80::1%eth0]:80",
        "010.0.0.1",
        "198.51.100.7 1",
        "198.51.100.7\t1",
    ] {
        assert_eq!(
            p.client(peer, &headers(&[entry])),
            (peer, Source::Malformed),
            "{entry:?}"
        );
    }
    // Blanks and tabs around an entry are trimmed.
    assert_eq!(
        p.client(peer, &headers(&["\t198.51.100.7\t, 10.1.1.1 "])),
        (ip("198.51.100.7"), Source::Forwarded)
    );
}
