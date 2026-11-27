//! Destination policy for guest traffic leaving through Limen's user-mode NAT.
//!
//! The guest's Internet path is libslirp: every guest socket becomes an
//! ordinary socket of the Limen VMM process on the Mac. Without a filter the
//! guest can therefore reach anything the Mac can: the Mac's own services,
//! other devices on the player's network, routed private networks and VPNs.
//! The guest network policy is:
//!
//! - Internet destinations are allowed; games, Steam and updates need them.
//! - The Mac's loopback and "this host" addresses, cloud metadata addresses
//!   and reserved space are always blocked.
//! - Local-network destinations (private, carrier-grade NAT, link-local,
//!   multicast, broadcast and the Mac's own interface addresses) are blocked
//!   unless the player turns on local-network access.
//! - Inside the NAT's own `10.0.2.0/24`, only the services the guest needs
//!   pass: DNS on `10.0.2.3:53`, DHCP and ICMP echo, and replies of the
//!   developer SSH forward.
//!
//! The filter inspects guest-to-host Ethernet frames before libslirp sees
//! them. It works on binary packet addresses, so textual tricks such as
//! decimal (`2130706433`), octal (`0177.0.0.1`) or short (`127.1`) forms and
//! DNS names that resolve to local addresses all arrive here as the same
//! four bytes and are classified identically. IPv6 destinations are
//! classified with their embedded IPv4 address (IPv4-mapped, compatible,
//! NAT64, 6to4 and Teredo forms) so an IPv4 address cannot be smuggled
//! through an IPv6 encoding.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The NAT's virtual network. libslirp treats every address in it as one of
/// its own aliases; unknown aliases are translated to the Mac's loopback.
/// Keep in step with `crates/limen-vmm/src/slirp_bridge.c`.
pub const NAT_NETWORK: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 0);
/// Prefix length of [`NAT_NETWORK`].
pub const NAT_PREFIX_LEN: u8 = 24;
/// The NAT gateway. Guest replies on the developer SSH forward go here.
pub const NAT_GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
/// The NAT's DNS forwarder, which relays to the Mac's resolver.
pub const NAT_DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
/// The guest's own address.
pub const NAT_GUEST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
/// Guest port the developer SSH forward reaches.
pub const GUEST_SSH_PORT: u16 = 22;

const DNS_PORT: u16 = 53;
const DHCP_SERVER_PORT: u16 = 67;
const ETHERTYPE_IPV4: u16 = 0x0800;
const ETHERTYPE_ARP: u16 = 0x0806;
const ETHERTYPE_IPV6: u16 = 0x86dd;
const ETHERNET_HEADER: usize = 14;
const IPV6_HEADER: usize = 40;
const PROTOCOL_ICMP: u8 = 1;
const PROTOCOL_TCP: u8 = 6;
const PROTOCOL_UDP: u8 = 17;
const ICMP_ECHO_REQUEST: u8 = 8;
const TCP_SYN: u8 = 0x02;
const TCP_ACK: u8 = 0x10;

/// What a destination address is, for the purposes of the guest policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DestinationClass {
    /// A public address. Allowed.
    Internet,
    /// The Mac itself through loopback or "this host" (`127/8`, `0/8`,
    /// `::1`, `::`), or an unknown NAT alias libslirp maps to loopback.
    /// Always blocked.
    HostLoopback,
    /// Cloud and VM metadata services. Always blocked.
    Metadata,
    /// Private, carrier-grade NAT, benchmark, link-local, multicast and
    /// broadcast space, plus the Mac's own interface addresses. Blocked
    /// unless local-network access is on.
    LocalNetwork,
    /// Reserved or unroutable space. Always blocked.
    Reserved,
}

impl DestinationClass {
    /// Short stable name for logs.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Internet => "internet",
            Self::HostLoopback => "mac-loopback",
            Self::Metadata => "metadata",
            Self::LocalNetwork => "local-network",
            Self::Reserved => "reserved",
        }
    }
}

/// The settings that decide what the guest may reach.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GuestNetworkPolicy {
    /// Allow [`DestinationClass::LocalNetwork`] destinations. Off by default.
    pub local_network: bool,
    /// The developer SSH forward is listening, so guest replies from port 22
    /// to the gateway must pass.
    pub ssh_forward: bool,
}

impl GuestNetworkPolicy {
    /// Whether traffic to a destination of `class` may leave the guest.
    #[must_use]
    pub const fn allows(self, class: DestinationClass) -> bool {
        match class {
            DestinationClass::Internet => true,
            DestinationClass::LocalNetwork => self.local_network,
            DestinationClass::HostLoopback
            | DestinationClass::Metadata
            | DestinationClass::Reserved => false,
        }
    }
}

/// Classify an IPv4 destination.
#[must_use]
pub fn classify_ipv4(address: Ipv4Addr) -> DestinationClass {
    let [a, b, c, d] = address.octets();
    // Metadata first: these sit inside link-local and public space.
    if matches!(
        (a, b, c, d),
        // AWS, GCP, Azure, OpenStack and most clouds; AWS ECS task metadata;
        // AWS VPC DNS; Alibaba Cloud; Azure WireServer.
        (169, 254, 169, 253 | 254) | (169, 254, 170, 2) | (100, 100, 100, 200) | (168, 63, 129, 16)
    ) {
        return DestinationClass::Metadata;
    }
    match (a, b) {
        // "This network": connecting to 0.0.0.0 reaches the local host.
        (0 | 127, _) => DestinationClass::HostLoopback,
        (10, _) | (172, 16..=31) | (192, 168) | (100, 64..=127) | (169, 254) | (198, 18..=19) => {
            DestinationClass::LocalNetwork
        }
        (224..=239, _) => DestinationClass::LocalNetwork,
        _ if address.is_broadcast() => DestinationClass::LocalNetwork,
        (240..=255, _) => DestinationClass::Reserved,
        // IETF protocol assignments (DS-Lite, NAT64 discovery and similar).
        (192, 0) if c == 0 => DestinationClass::Reserved,
        _ => DestinationClass::Internet,
    }
}

/// The IPv4 address an IPv6 address carries, when it is one of the forms
/// that a host or translator turns back into IPv4 traffic.
#[must_use]
pub fn embedded_ipv4(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let segments = address.segments();
    let octets = address.octets();
    let tail = Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]);
    match segments {
        // IPv4-mapped ::ffff:a.b.c.d, SIIT IPv4-translated ::ffff:0:a.b.c.d
        // and the well-known NAT64 prefix 64:ff9b::/96.
        [0, 0, 0, 0, 0, 0xffff, _, _]
        | [0, 0, 0, 0, 0xffff, 0, _, _]
        | [0x64, 0xff9b, 0, 0, 0, 0, _, _] => Some(tail),
        // Deprecated IPv4-compatible ::a.b.c.d (but not :: or ::1).
        [0, 0, 0, 0, 0, 0, high, low] if high != 0 || low > 1 => Some(tail),
        // 6to4 2002:a.b.c.d::/48.
        [0x2002, high, low, ..] => {
            let [a, b] = high.to_be_bytes();
            let [c, d] = low.to_be_bytes();
            Some(Ipv4Addr::new(a, b, c, d))
        }
        // Teredo 2001:0::/32: the client address is stored inverted.
        [0x2001, 0, ..] => {
            let [a, b, c, d] = tail.octets();
            Some(Ipv4Addr::new(!a, !b, !c, !d))
        }
        _ => None,
    }
}

/// Classify an IPv6 destination, including any IPv4 address it embeds.
#[must_use]
pub fn classify_ipv6(address: Ipv6Addr) -> DestinationClass {
    if address.is_loopback() || address.is_unspecified() {
        return DestinationClass::HostLoopback;
    }
    // AWS IPv6 instance metadata.
    if address == Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254) {
        return DestinationClass::Metadata;
    }
    if let Some(ipv4) = embedded_ipv4(address) {
        return classify_ipv4(ipv4);
    }
    let first = address.segments()[0];
    match first {
        // Unique local fc00::/7, link-local fe80::/10, deprecated site-local
        // fec0::/10, multicast ff00::/8.
        0xfc00..=0xfdff | 0xfe80..=0xffff => DestinationClass::LocalNetwork,
        // Local-use NAT64 prefix 64:ff9b:1::/48 translates to private IPv4.
        0x64 if address.segments()[1] == 0xff9b => DestinationClass::LocalNetwork,
        // Discard-only 100::/64 and the rest of the reserved ::/8 block.
        0x0000..=0x0100 => DestinationClass::Reserved,
        _ => DestinationClass::Internet,
    }
}

/// Classify any destination.
#[must_use]
pub fn classify_ip(address: IpAddr) -> DestinationClass {
    match address {
        IpAddr::V4(address) => classify_ipv4(address),
        IpAddr::V6(address) => classify_ipv6(address),
    }
}

/// Classify a destination, treating the Mac's own interface addresses as
/// local network even when they are public (a directly connected Mac or a
/// VPN-assigned address). `is_host_address` reports whether an address is
/// currently assigned to one of the Mac's interfaces.
pub fn classify_destination(
    address: IpAddr,
    is_host_address: impl Fn(IpAddr) -> bool,
) -> DestinationClass {
    let class = classify_ip(address);
    if class == DestinationClass::Internet && is_host_address(address) {
        DestinationClass::LocalNetwork
    } else {
        class
    }
}

/// Why a guest frame was not passed to the NAT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockReason {
    /// The destination's class is not allowed by the policy.
    Destination(IpAddr, DestinationClass),
    /// A NAT alias address with a protocol or port the guest has no need for.
    NatService(Ipv4Addr),
    /// A frame type the NAT does not carry.
    EtherType(u16),
    /// A truncated or inconsistent header.
    Malformed,
}

/// The decision for one guest-to-host frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameVerdict {
    Forward,
    Block(BlockReason),
}

/// Decide whether one Ethernet frame from the guest may enter the NAT.
pub fn filter_guest_frame(
    frame: &[u8],
    policy: GuestNetworkPolicy,
    is_host_address: impl Fn(IpAddr) -> bool,
) -> FrameVerdict {
    let Some(ethertype) = frame.get(12..ETHERNET_HEADER) else {
        return FrameVerdict::Block(BlockReason::Malformed);
    };
    let packet = &frame[ETHERNET_HEADER..];
    match u16::from_be_bytes([ethertype[0], ethertype[1]]) {
        // libslirp answers ARP only for its own aliases; it never leaves.
        ETHERTYPE_ARP => FrameVerdict::Forward,
        ETHERTYPE_IPV4 => filter_ipv4(packet, policy, is_host_address),
        ETHERTYPE_IPV6 => filter_ipv6(packet, policy, is_host_address),
        other => FrameVerdict::Block(BlockReason::EtherType(other)),
    }
}

fn filter_ipv6(
    packet: &[u8],
    policy: GuestNetworkPolicy,
    is_host_address: impl Fn(IpAddr) -> bool,
) -> FrameVerdict {
    if packet.len() < IPV6_HEADER || packet[0] >> 4 != 6 {
        return FrameVerdict::Block(BlockReason::Malformed);
    }
    let mut destination = [0; 16];
    destination.copy_from_slice(&packet[24..40]);
    let destination = IpAddr::V6(Ipv6Addr::from(destination));
    // The NAT runs with IPv6 off today, so allowed frames are still dropped
    // by libslirp. Classifying here keeps the policy in force if it is
    // turned on; its fec0::/64 aliases then need rules like the IPv4 ones.
    let class = classify_destination(destination, is_host_address);
    if policy.allows(class) {
        FrameVerdict::Forward
    } else {
        FrameVerdict::Block(BlockReason::Destination(destination, class))
    }
}

struct Ipv4View<'a> {
    destination: Ipv4Addr,
    protocol: u8,
    fragmented: bool,
    payload: &'a [u8],
}

fn parse_ipv4(packet: &[u8]) -> Option<Ipv4View<'_>> {
    let first = *packet.first()?;
    let header = usize::from(first & 0x0f) * 4;
    if first >> 4 != 4 || header < 20 || packet.len() < header {
        return None;
    }
    let total = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    if total < header || total > packet.len() {
        return None;
    }
    let flags_offset = u16::from_be_bytes([packet[6], packet[7]]);
    Some(Ipv4View {
        destination: Ipv4Addr::new(packet[16], packet[17], packet[18], packet[19]),
        protocol: packet[9],
        // More-fragments set or a nonzero offset.
        fragmented: flags_offset & 0x3fff != 0,
        payload: &packet[header..total],
    })
}

fn filter_ipv4(
    packet: &[u8],
    policy: GuestNetworkPolicy,
    is_host_address: impl Fn(IpAddr) -> bool,
) -> FrameVerdict {
    let Some(view) = parse_ipv4(packet) else {
        return FrameVerdict::Block(BlockReason::Malformed);
    };
    let destination = view.destination;
    if in_nat_network(destination) || destination.is_broadcast() {
        if nat_service_allowed(&view, policy) {
            return FrameVerdict::Forward;
        }
        if in_nat_network(destination) {
            return FrameVerdict::Block(BlockReason::NatService(destination));
        }
    }
    let class = classify_destination(IpAddr::V4(destination), is_host_address);
    if policy.allows(class) {
        FrameVerdict::Forward
    } else {
        FrameVerdict::Block(BlockReason::Destination(IpAddr::V4(destination), class))
    }
}

fn in_nat_network(address: Ipv4Addr) -> bool {
    let mask = u32::MAX << (32 - u32::from(NAT_PREFIX_LEN));
    u32::from(address) & mask == u32::from(NAT_NETWORK)
}

fn ports(payload: &[u8]) -> Option<(u16, u16)> {
    let bytes = payload.get(..4)?;
    Some((
        u16::from_be_bytes([bytes[0], bytes[1]]),
        u16::from_be_bytes([bytes[2], bytes[3]]),
    ))
}

/// The NAT's own services the guest may use. Everything else addressed to
/// the NAT network is refused: libslirp turns unknown aliases into the Mac's
/// loopback, so these rules do not rely on its loopback switch alone.
fn nat_service_allowed(view: &Ipv4View<'_>, policy: GuestNetworkPolicy) -> bool {
    // Fragments hide ports from all but the first piece. The guest has no
    // need to fragment traffic to the NAT itself.
    if view.fragmented {
        return false;
    }
    let destination = view.destination;
    let directed_broadcast = in_nat_network(destination) && destination.octets()[3] == 255;
    match view.protocol {
        PROTOCOL_UDP => {
            let Some((_, port)) = ports(view.payload) else {
                return false;
            };
            (destination == NAT_DNS && port == DNS_PORT)
                || (port == DHCP_SERVER_PORT
                    && (destination == NAT_GATEWAY
                        || destination.is_broadcast()
                        || directed_broadcast))
        }
        PROTOCOL_TCP => {
            let Some((source, port)) = ports(view.payload) else {
                return false;
            };
            if destination == NAT_DNS {
                return port == DNS_PORT;
            }
            // Replies from the guest's SSH server to a forwarded connection.
            // A bare SYN would open a new connection, so it never passes.
            let Some(&flags) = view.payload.get(13) else {
                return false;
            };
            destination == NAT_GATEWAY
                && policy.ssh_forward
                && source == GUEST_SSH_PORT
                && flags & (TCP_SYN | TCP_ACK) != TCP_SYN
        }
        // libslirp answers echo to its aliases itself.
        PROTOCOL_ICMP => {
            (destination == NAT_GATEWAY || destination == NAT_DNS)
                && view.payload.first() == Some(&ICMP_ECHO_REQUEST)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCKED: GuestNetworkPolicy = GuestNetworkPolicy {
        local_network: false,
        ssh_forward: false,
    };
    const LOCAL: GuestNetworkPolicy = GuestNetworkPolicy {
        local_network: true,
        ssh_forward: false,
    };
    const SSH: GuestNetworkPolicy = GuestNetworkPolicy {
        local_network: false,
        ssh_forward: true,
    };

    fn no_host(_: IpAddr) -> bool {
        false
    }

    fn v4(text: &str) -> DestinationClass {
        classify_ipv4(text.parse().unwrap())
    }

    fn v6(text: &str) -> DestinationClass {
        classify_ipv6(text.parse().unwrap())
    }

    #[test]
    fn ipv4_classes_cover_loopback_lan_link_local_and_metadata() {
        use DestinationClass::*;
        for (address, class) in [
            ("1.1.1.1", Internet),
            ("8.8.8.8", Internet),
            ("172.32.0.1", Internet),
            ("100.128.0.1", Internet),
            ("127.0.0.1", HostLoopback),
            ("127.255.255.254", HostLoopback),
            ("0.0.0.0", HostLoopback),
            ("0.1.2.3", HostLoopback),
            ("10.1.2.3", LocalNetwork),
            ("172.16.0.1", LocalNetwork),
            ("172.31.255.255", LocalNetwork),
            ("192.168.1.10", LocalNetwork),
            ("100.64.0.1", LocalNetwork),
            ("100.127.255.255", LocalNetwork),
            ("169.254.1.1", LocalNetwork),
            ("198.18.0.1", LocalNetwork),
            ("224.0.0.251", LocalNetwork),
            ("239.255.255.250", LocalNetwork),
            ("255.255.255.255", LocalNetwork),
            ("169.254.169.254", Metadata),
            ("169.254.170.2", Metadata),
            ("100.100.100.200", Metadata),
            ("168.63.129.16", Metadata),
            ("240.0.0.1", Reserved),
            ("192.0.0.1", Reserved),
        ] {
            assert_eq!(v4(address), class, "{address}");
        }
    }

    #[test]
    fn ipv6_embedded_ipv4_cannot_bypass_the_ipv4_rules() {
        use DestinationClass::*;
        for (address, class) in [
            ("::1", HostLoopback),
            ("::", HostLoopback),
            ("::ffff:127.0.0.1", HostLoopback),
            ("::ffff:7f00:1", HostLoopback),
            ("::ffff:0:127.0.0.1", HostLoopback),
            ("::127.0.0.1", HostLoopback),
            ("::ffff:192.168.1.1", LocalNetwork),
            ("::ffff:169.254.169.254", Metadata),
            ("::ffff:8.8.8.8", Internet),
            ("64:ff9b::10.0.0.1", LocalNetwork),
            ("64:ff9b::127.0.0.1", HostLoopback),
            ("64:ff9b::8.8.8.8", Internet),
            ("64:ff9b:1::1", LocalNetwork),
            ("2002:7f00:1::", HostLoopback),
            ("2002:c0a8:101::1", LocalNetwork),
            ("2002:0808:0808::1", Internet),
            // Teredo client 192.168.1.1 is stored as its bitwise inverse.
            ("2001:0:4136:e378:8000:63bf:3f57:fefe", LocalNetwork),
            ("fe80::1", LocalNetwork),
            ("fec0::3", LocalNetwork),
            ("fd12:3456::1", LocalNetwork),
            ("fc00::1", LocalNetwork),
            ("ff02::fb", LocalNetwork),
            ("fd00:ec2::254", Metadata),
            ("100::1", Reserved),
            ("2606:4700:4700::1111", Internet),
        ] {
            assert_eq!(v6(address), class, "{address}");
        }
    }

    #[test]
    fn alternate_textual_ipv4_forms_reach_the_filter_as_the_same_address() {
        // Resolvers and inet_aton accept these; on the wire they are all the
        // four bytes 127.0.0.1, which is all the filter ever sees.
        for bytes in [
            2_130_706_433_u32.to_be_bytes(), // "2130706433"
            [0o177, 0, 0, 1],                // "0177.0.0.1"
            [0x7f, 0, 0, 1],                 // "0x7f.1"
            [127, 0, 0, 1],                  // "127.1"
        ] {
            assert_eq!(
                classify_ipv4(Ipv4Addr::from(bytes)),
                DestinationClass::HostLoopback
            );
        }
    }

    #[test]
    fn the_macs_own_public_addresses_count_as_local() {
        let mac: IpAddr = "203.0.113.7".parse().unwrap();
        assert_eq!(
            classify_destination(mac, |address| address == mac),
            DestinationClass::LocalNetwork
        );
        assert_eq!(
            classify_destination("203.0.113.8".parse().unwrap(), |address| address == mac),
            DestinationClass::Internet
        );
        // Loopback stays loopback even if reported as a host address.
        assert_eq!(
            classify_destination("127.0.0.1".parse().unwrap(), |_| true),
            DestinationClass::HostLoopback
        );
    }

    #[test]
    fn policy_only_opens_the_local_network() {
        for class in [
            DestinationClass::HostLoopback,
            DestinationClass::Metadata,
            DestinationClass::Reserved,
        ] {
            assert!(!BLOCKED.allows(class));
            assert!(!LOCAL.allows(class));
        }
        assert!(BLOCKED.allows(DestinationClass::Internet));
        assert!(!BLOCKED.allows(DestinationClass::LocalNetwork));
        assert!(LOCAL.allows(DestinationClass::LocalNetwork));
        assert!(!GuestNetworkPolicy::default().local_network);
    }

    fn ipv4_frame(destination: [u8; 4], protocol: u8, transport: &[u8]) -> Vec<u8> {
        let mut frame = vec![0; ETHERNET_HEADER];
        frame[12..14].copy_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        let total = u16::try_from(20 + transport.len()).unwrap();
        let mut header = [0_u8; 20];
        header[0] = 0x45;
        header[2..4].copy_from_slice(&total.to_be_bytes());
        header[6] = 0x40; // Don't fragment.
        header[8] = 64;
        header[9] = protocol;
        header[12..16].copy_from_slice(&NAT_GUEST.octets());
        header[16..20].copy_from_slice(&destination);
        frame.extend_from_slice(&header);
        frame.extend_from_slice(transport);
        // Ethernet padding beyond the IP total length is ignored.
        frame.extend_from_slice(&[0; 6]);
        frame
    }

    fn tcp(source: u16, destination: u16, flags: u8) -> Vec<u8> {
        let mut segment = vec![0; 20];
        segment[0..2].copy_from_slice(&source.to_be_bytes());
        segment[2..4].copy_from_slice(&destination.to_be_bytes());
        segment[12] = 0x50;
        segment[13] = flags;
        segment
    }

    fn udp(source: u16, destination: u16) -> Vec<u8> {
        let mut datagram = vec![0; 8];
        datagram[0..2].copy_from_slice(&source.to_be_bytes());
        datagram[2..4].copy_from_slice(&destination.to_be_bytes());
        datagram
    }

    fn verdict(frame: &[u8], policy: GuestNetworkPolicy) -> FrameVerdict {
        filter_guest_frame(frame, policy, no_host)
    }

    #[test]
    fn internet_traffic_passes_and_local_traffic_needs_the_setting() {
        let web = ipv4_frame([93, 184, 215, 14], PROTOCOL_TCP, &tcp(40000, 443, TCP_SYN));
        assert_eq!(verdict(&web, BLOCKED), FrameVerdict::Forward);

        let lan = ipv4_frame([192, 168, 1, 20], PROTOCOL_UDP, &udp(40000, 27015));
        assert_eq!(
            verdict(&lan, BLOCKED),
            FrameVerdict::Block(BlockReason::Destination(
                "192.168.1.20".parse().unwrap(),
                DestinationClass::LocalNetwork
            ))
        );
        assert_eq!(verdict(&lan, LOCAL), FrameVerdict::Forward);

        for destination in [[127, 0, 0, 1], [169, 254, 169, 254], [0, 0, 0, 0]] {
            let frame = ipv4_frame(destination, PROTOCOL_TCP, &tcp(40000, 80, TCP_SYN));
            assert!(matches!(
                verdict(&frame, LOCAL),
                FrameVerdict::Block(BlockReason::Destination(..))
            ));
        }
    }

    #[test]
    fn the_nat_network_only_offers_dns_dhcp_echo_and_ssh_replies() {
        let dns_udp = ipv4_frame(NAT_DNS.octets(), PROTOCOL_UDP, &udp(40000, 53));
        let dns_tcp = ipv4_frame(NAT_DNS.octets(), PROTOCOL_TCP, &tcp(40000, 53, TCP_SYN));
        let dhcp = ipv4_frame([255; 4], PROTOCOL_UDP, &udp(68, 67));
        let ping = ipv4_frame(NAT_GATEWAY.octets(), PROTOCOL_ICMP, &[8, 0, 0, 0]);
        for frame in [&dns_udp, &dns_tcp, &dhcp, &ping] {
            assert_eq!(verdict(frame, BLOCKED), FrameVerdict::Forward);
        }

        // libslirp would carry these to the Mac's loopback.
        for frame in [
            ipv4_frame(NAT_DNS.octets(), PROTOCOL_TCP, &tcp(40000, 22, TCP_SYN)),
            ipv4_frame(
                NAT_GATEWAY.octets(),
                PROTOCOL_TCP,
                &tcp(40000, 5432, TCP_SYN),
            ),
            ipv4_frame(NAT_GATEWAY.octets(), PROTOCOL_UDP, &udp(40000, 53)),
            ipv4_frame([10, 0, 2, 4], PROTOCOL_TCP, &tcp(40000, 80, TCP_SYN)),
            ipv4_frame([10, 0, 2, 4], PROTOCOL_UDP, &udp(68, 67)),
        ] {
            assert!(matches!(
                verdict(&frame, LOCAL),
                FrameVerdict::Block(BlockReason::NatService(_))
            ));
        }

        // Other broadcasts are local-network traffic, not a NAT service.
        let discovery = ipv4_frame([255; 4], PROTOCOL_UDP, &udp(27036, 27036));
        assert!(matches!(
            verdict(&discovery, BLOCKED),
            FrameVerdict::Block(BlockReason::Destination(_, DestinationClass::LocalNetwork))
        ));
        assert_eq!(verdict(&discovery, LOCAL), FrameVerdict::Forward);
    }

    #[test]
    fn ssh_replies_pass_only_with_the_forward_and_never_open_a_connection() {
        let gateway = NAT_GATEWAY.octets();
        let syn_ack = ipv4_frame(gateway, PROTOCOL_TCP, &tcp(22, 51000, TCP_SYN | TCP_ACK));
        let data = ipv4_frame(gateway, PROTOCOL_TCP, &tcp(22, 51000, TCP_ACK));
        let new_connection = ipv4_frame(gateway, PROTOCOL_TCP, &tcp(22, 8080, TCP_SYN));
        assert_eq!(verdict(&syn_ack, SSH), FrameVerdict::Forward);
        assert_eq!(verdict(&data, SSH), FrameVerdict::Forward);
        assert!(matches!(
            verdict(&new_connection, SSH),
            FrameVerdict::Block(_)
        ));
        assert!(matches!(verdict(&syn_ack, BLOCKED), FrameVerdict::Block(_)));
    }

    #[test]
    fn fragments_and_malformed_headers_do_not_slip_through() {
        let mut fragment = ipv4_frame(NAT_DNS.octets(), PROTOCOL_UDP, &udp(40000, 53));
        fragment[ETHERNET_HEADER + 6] = 0x20; // More fragments.
        assert!(matches!(
            verdict(&fragment, BLOCKED),
            FrameVerdict::Block(_)
        ));

        let mut truncated = ipv4_frame([8, 8, 8, 8], PROTOCOL_UDP, &udp(40000, 53));
        truncated[ETHERNET_HEADER + 2..ETHERNET_HEADER + 4].copy_from_slice(&900_u16.to_be_bytes());
        assert_eq!(
            verdict(&truncated, LOCAL),
            FrameVerdict::Block(BlockReason::Malformed)
        );
        assert_eq!(
            verdict(&[0; 10], LOCAL),
            FrameVerdict::Block(BlockReason::Malformed)
        );
        let mut vlan = vec![0; 60];
        vlan[12..14].copy_from_slice(&0x8100_u16.to_be_bytes());
        assert_eq!(
            verdict(&vlan, LOCAL),
            FrameVerdict::Block(BlockReason::EtherType(0x8100))
        );

        let mut arp = vec![0; 42];
        arp[12..14].copy_from_slice(&ETHERTYPE_ARP.to_be_bytes());
        assert_eq!(verdict(&arp, BLOCKED), FrameVerdict::Forward);
    }

    #[test]
    fn ipv6_frames_use_the_same_classes() {
        fn frame(destination: &str) -> Vec<u8> {
            let mut frame = vec![0; ETHERNET_HEADER + IPV6_HEADER];
            frame[12..14].copy_from_slice(&ETHERTYPE_IPV6.to_be_bytes());
            frame[ETHERNET_HEADER] = 0x60;
            let address: Ipv6Addr = destination.parse().unwrap();
            frame[ETHERNET_HEADER + 24..].copy_from_slice(&address.octets());
            frame
        }
        assert_eq!(
            verdict(&frame("2606:4700:4700::1111"), BLOCKED),
            FrameVerdict::Forward
        );
        assert!(matches!(
            verdict(&frame("::ffff:127.0.0.1"), LOCAL),
            FrameVerdict::Block(BlockReason::Destination(_, DestinationClass::HostLoopback))
        ));
        assert!(matches!(
            verdict(&frame("fe80::1"), BLOCKED),
            FrameVerdict::Block(_)
        ));
        assert_eq!(verdict(&frame("fe80::1"), LOCAL), FrameVerdict::Forward);
    }
}
