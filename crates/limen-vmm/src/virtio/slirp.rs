#![allow(unsafe_code)]

use std::{
    collections::{HashSet, VecDeque},
    ffi::{CStr, c_char, c_int, c_void},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    ptr::NonNull,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use limen_core::guest_network::{
    BlockReason, DestinationClass, FrameVerdict, GuestNetworkPolicy, NAT_GUEST, filter_guest_frame,
};

use super::net::{MAX_PACKET_SIZE, NetworkBackend};

#[repr(C)]
struct LimenSlirp {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn limen_slirp_new(
        send_packet: Option<unsafe extern "C" fn(*const u8, usize, *mut c_void) -> isize>,
        opaque: *mut c_void,
    ) -> *mut LimenSlirp;
    fn limen_slirp_free(slirp: *mut LimenSlirp);
    fn limen_slirp_input(slirp: *mut LimenSlirp, packet: *const u8, length: usize) -> c_int;
    fn limen_slirp_poll(slirp: *mut LimenSlirp) -> c_int;
    fn limen_slirp_version() -> *const c_char;
    fn limen_slirp_forward_ssh(slirp: *mut LimenSlirp, port: u16) -> c_int;
}

struct CallbackState {
    incoming: VecDeque<Vec<u8>>,
}

/// How long a snapshot of the Mac's interface addresses is trusted. A newly
/// assigned address (network change, VPN) is treated as Internet until the
/// next refresh.
const HOST_ADDRESS_REFRESH: Duration = Duration::from_secs(2);
/// Distinct blocked destinations logged before only the totals are.
const MAX_LOGGED_BLOCKS: usize = 32;

#[derive(Default)]
struct HostAddresses {
    addresses: Vec<IpAddr>,
    refreshed: Option<Instant>,
}

impl HostAddresses {
    fn refresh_if_stale(&mut self) {
        if self
            .refreshed
            .is_some_and(|refreshed| refreshed.elapsed() < HOST_ADDRESS_REFRESH)
        {
            return;
        }
        self.addresses = interface_addresses();
        self.refreshed = Some(Instant::now());
    }
}

/// The addresses currently assigned to the Mac's interfaces. On failure the
/// list is empty: private and loopback ranges are still blocked by class.
fn interface_addresses() -> Vec<IpAddr> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&raw mut list) } != 0 {
        return Vec::new();
    }
    let mut addresses = Vec::new();
    let mut entry = list;
    while let Some(interface) = unsafe { entry.as_ref() } {
        if let Some(address) = unsafe { interface.ifa_addr.as_ref() } {
            match i32::from(address.sa_family) {
                libc::AF_INET => {
                    let address = unsafe { &*interface.ifa_addr.cast::<libc::sockaddr_in>() };
                    addresses.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                        address.sin_addr.s_addr,
                    ))));
                }
                libc::AF_INET6 => {
                    let address = unsafe { &*interface.ifa_addr.cast::<libc::sockaddr_in6>() };
                    addresses.push(IpAddr::V6(Ipv6Addr::from(address.sin6_addr.s6_addr)));
                }
                _ => {}
            }
        }
        entry = interface.ifa_next;
    }
    unsafe { libc::freeifaddrs(list) };
    addresses
}

/// Blocked guest traffic is logged once per distinct reason, so a game that
/// scans the network cannot flood the VM log.
#[derive(Default)]
struct BlockedTraffic {
    logged: HashSet<BlockReason>,
    total: u64,
}

impl BlockedTraffic {
    fn record(&mut self, reason: BlockReason, policy: GuestNetworkPolicy) {
        self.total += 1;
        if self.logged.len() < MAX_LOGGED_BLOCKS && self.logged.insert(reason) {
            let hint = match reason {
                BlockReason::Destination(_, DestinationClass::LocalNetwork)
                    if !policy.local_network =>
                {
                    " (local network access is off)"
                }
                _ => "",
            };
            eprintln!(
                "Guest network blocked {}{hint}; {} blocked so far",
                describe(reason),
                self.total
            );
        } else if self.total.is_power_of_two() {
            eprintln!("Guest network has blocked {} frames", self.total);
        }
    }
}

fn describe(reason: BlockReason) -> String {
    match reason {
        BlockReason::Destination(address, class) => format!("{} {address}", class.label()),
        BlockReason::NatService(address) => format!("unsupported NAT service on {address}"),
        BlockReason::EtherType(ethertype) => format!("Ethernet type {ethertype:#06x}"),
        BlockReason::Malformed => "a malformed frame".to_owned(),
    }
}

pub(super) struct SlirpNetworkBackend {
    slirp: NonNull<LimenSlirp>,
    callbacks: Box<CallbackState>,
    policy: GuestNetworkPolicy,
    host_addresses: HostAddresses,
    blocked: BlockedTraffic,
    /// Rejected or oversized frames and failed socket polls. None may end
    /// the session (2026-11-16 audit): drop the frame or retry next tick.
    input_errors: u64,
    poll_errors: u64,
}

/// Log the first few occurrences, then every power of two.
fn worth_logging(count: u64) -> bool {
    count <= 3 || count.is_power_of_two()
}

impl SlirpNetworkBackend {
    pub(super) fn new(ssh_port: Option<u16>, local_network: bool) -> Result<Self> {
        let mut callbacks = Box::new(CallbackState {
            incoming: VecDeque::new(),
        });
        let opaque = (&raw mut *callbacks).cast::<c_void>();
        let slirp = unsafe { limen_slirp_new(Some(send_packet), opaque) };
        let slirp = NonNull::new(slirp).context("libslirp could not create a NAT stack")?;

        let version = unsafe { limen_slirp_version() };
        if !version.is_null() {
            let version = unsafe { CStr::from_ptr(version) }.to_string_lossy();
            eprintln!(
                "libslirp NAT enabled: version={version}, guest={NAT_GUEST}/24, local network {}",
                if local_network { "allowed" } else { "blocked" }
            );
        }

        let backend = Self {
            slirp,
            callbacks,
            policy: GuestNetworkPolicy {
                local_network,
                ssh_forward: ssh_port.is_some(),
            },
            host_addresses: HostAddresses::default(),
            blocked: BlockedTraffic::default(),
            input_errors: 0,
            poll_errors: 0,
        };
        if let Some(port) = ssh_port {
            let status = unsafe { limen_slirp_forward_ssh(backend.slirp.as_ptr(), port) };
            if status != 0 {
                return Err(std::io::Error::from_raw_os_error(status)).with_context(|| {
                    format!("cannot forward SSH on 127.0.0.1:{port}; close the other listener and restart Linux")
                });
            }
            eprintln!("SSH forwarding: 127.0.0.1:{port} -> {NAT_GUEST}:22 (TCP)");
        }
        Ok(backend)
    }

    fn drain_packets(&mut self, pending_rx: &mut VecDeque<Vec<u8>>) {
        while let Some(frame) = self.callbacks.incoming.pop_front() {
            if frame.len() > MAX_PACKET_SIZE {
                self.input_errors += 1;
                if worth_logging(self.input_errors) {
                    eprintln!(
                        "virtio-net dropped an oversized {}-byte frame from libslirp",
                        frame.len()
                    );
                }
                continue;
            }
            pending_rx.push_back(frame);
        }
    }
}

impl NetworkBackend for SlirpNetworkBackend {
    fn transmit(&mut self, frame: &[u8], pending_rx: &mut VecDeque<Vec<u8>>) -> Result<()> {
        // Guest-to-host destination policy; see limen_core::guest_network.
        self.host_addresses.refresh_if_stale();
        let host = &self.host_addresses.addresses;
        if let FrameVerdict::Block(reason) =
            filter_guest_frame(frame, self.policy, |address| host.contains(&address))
        {
            self.blocked.record(reason, self.policy);
            self.drain_packets(pending_rx);
            return Ok(());
        }
        let status = unsafe { limen_slirp_input(self.slirp.as_ptr(), frame.as_ptr(), frame.len()) };
        if status != 0 {
            self.input_errors += 1;
            if worth_logging(self.input_errors) {
                eprintln!(
                    "virtio-net dropped a guest frame libslirp rejected (errno {status}; {} so far)",
                    self.input_errors
                );
            }
        }
        self.drain_packets(pending_rx);
        Ok(())
    }

    fn poll(&mut self, pending_rx: &mut VecDeque<Vec<u8>>) -> Result<()> {
        let status = unsafe { limen_slirp_poll(self.slirp.as_ptr()) };
        if status != 0 {
            // EAGAIN/ENOMEM under memory pressure, or a socket-count spike;
            // the next tick polls again.
            self.poll_errors += 1;
            if worth_logging(self.poll_errors) {
                eprintln!(
                    "virtio-net socket poll failed: {} ({} so far); retrying",
                    std::io::Error::from_raw_os_error(status),
                    self.poll_errors
                );
            }
        }
        self.drain_packets(pending_rx);
        Ok(())
    }
}

impl Drop for SlirpNetworkBackend {
    fn drop(&mut self) {
        unsafe {
            limen_slirp_free(self.slirp.as_ptr());
        }
    }
}

unsafe extern "C" fn send_packet(data: *const u8, length: usize, opaque: *mut c_void) -> isize {
    if data.is_null() || opaque.is_null() || length > MAX_PACKET_SIZE {
        return -1;
    }
    let state = unsafe { &mut *opaque.cast::<CallbackState>() };
    let bytes = unsafe { std::slice::from_raw_parts(data, length) };
    state.incoming.push_back(bytes.to_vec());
    isize::try_from(length).unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn ssh_is_loopback_only_and_busy_port_is_an_error() {
        let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = reservation.local_addr().unwrap().port();
        assert!(SlirpNetworkBackend::new(Some(port), false).is_err());
        drop(reservation);
        let backend = SlirpNetworkBackend::new(Some(port), false).unwrap();
        assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err());
        // An INADDR_ANY listener would also occupy the Mac's other addresses.
        let route = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        route.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).unwrap();
        let address = route.local_addr().unwrap().ip();
        if !address.is_loopback() && !address.is_unspecified() {
            let other = TcpListener::bind((address, port)).unwrap();
            drop(other);
            assert!(
                std::net::TcpStream::connect_timeout(
                    &std::net::SocketAddr::new(address, port),
                    std::time::Duration::from_millis(200)
                )
                .is_err()
            );
        }
        drop(backend);
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    }
}
