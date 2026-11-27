use std::collections::VecDeque;

use anyhow::{Context, Result, bail};

use super::{Descriptor, DescriptorChain, GuestAddressSpace, MmioAction, MmioTransport};

const DEVICE_ID: u32 = 1;
const RX_QUEUE: u16 = 0;
const TX_QUEUE: u16 = 1;
const QUEUE_SIZE: u16 = 1024;
const FEATURE_CSUM: u64 = 1 << 0;
const FEATURE_GUEST_CSUM: u64 = 1 << 1;
const FEATURE_MAC: u64 = 1 << 5;
const FEATURE_MRG_RXBUF: u64 = 1 << 15;
const FEATURES: u64 = FEATURE_MAC | FEATURE_CSUM | FEATURE_GUEST_CSUM | FEATURE_MRG_RXBUF;
const HEADER_NEEDS_CSUM: u8 = 1;
const HEADER_DATA_VALID: u8 = 2;
// Modern virtio-net uses the 12-byte v1 header whenever VIRTIO_F_VERSION_1 is
// negotiated, even when merged receive buffers are not offered.
const NET_HEADER_SIZE: usize = 12;
pub(super) const MAX_PACKET_SIZE: usize = 65_535;
// A NAT backend can produce frames faster than a busy guest drains its receive
// ring. Real hardware drops the excess rather than growing without bound, so
// the host-side backlog is capped the same way.
const MAX_PENDING_RX_FRAMES: usize = 512;

pub(crate) const GUEST_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 1];
const PEER_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 2];
const PEER_IP: [u8; 4] = [192, 0, 2, 1];

pub(crate) trait NetworkBackend {
    fn transmit(&mut self, frame: &[u8], pending_rx: &mut VecDeque<Vec<u8>>) -> Result<()>;

    fn poll(&mut self, _pending_rx: &mut VecDeque<Vec<u8>>) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct DeterministicNetworkBackend;

impl NetworkBackend for DeterministicNetworkBackend {
    fn transmit(&mut self, frame: &[u8], pending_rx: &mut VecDeque<Vec<u8>>) -> Result<()> {
        if frame.len() < 14 {
            bail!("Ethernet frame is shorter than its header");
        }
        let reply = match u16::from_be_bytes([frame[12], frame[13]]) {
            0x0806 => arp_reply(frame),
            0x0800 => icmp_reply(frame),
            _ => None,
        };
        if let Some(reply) = reply {
            pending_rx.push_back(reply);
        }
        Ok(())
    }
}

pub(crate) struct NetDevice {
    transport: MmioTransport,
    backend: Box<dyn NetworkBackend>,
    pending_rx: VecDeque<Vec<u8>>,
    dropped_rx: u64,
    stats: NetStats,
}

#[derive(Debug, Default)]
struct NetStats {
    rx_frames: u64,
    rx_bytes: u64,
    rx_checksum_valid: u64,
    tx_checksums_completed: u64,
    backend_polls: u64,
    deferred_polls: u64,
    peak_pending_rx: usize,
}

impl NetDevice {
    pub(crate) fn deterministic() -> Self {
        Self::new(Box::<DeterministicNetworkBackend>::default())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn internet(ssh_port: Option<u16>, local_network: bool) -> Result<Self> {
        Ok(Self::new(Box::new(super::slirp::SlirpNetworkBackend::new(
            ssh_port,
            local_network,
        )?)))
    }

    pub(crate) fn new(backend: Box<dyn NetworkBackend>) -> Self {
        Self {
            transport: MmioTransport::new(DEVICE_ID, FEATURES, &[QUEUE_SIZE, QUEUE_SIZE]),
            backend,
            pending_rx: VecDeque::new(),
            dropped_rx: 0,
            stats: NetStats::default(),
        }
    }

    pub(crate) fn read(&self, offset: u64, size: usize) -> Result<u64> {
        if offset < 0x100 {
            return Ok(u64::from(self.transport.read(offset, size)?));
        }
        read_config(&GUEST_MAC, offset - 0x100, size)
    }

    pub(crate) fn write(
        &mut self,
        offset: u64,
        size: usize,
        value: u64,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if offset >= 0x100 {
            bail!("virtio-net configuration is read-only");
        }
        let value: u32 = value
            .try_into()
            .map_err(|_| anyhow::anyhow!("virtio-net MMIO write does not fit u32"))?;
        match self.transport.write(offset, size, value)? {
            MmioAction::None => {}
            MmioAction::Reset => self.pending_rx.clear(),
            MmioAction::Notify(RX_QUEUE) => self.flush_rx(memory)?,
            MmioAction::Notify(TX_QUEUE) => self.process_tx(memory)?,
            MmioAction::Notify(queue) => bail!("unknown virtio-net queue {queue}"),
        }
        if offset == 0x070 && self.transport.driver_ok() {
            eprintln!(
                "virtio-net negotiated: csum={} guest_csum={} mrg_rxbuf={} queue_max={QUEUE_SIZE}",
                self.transport.feature_negotiated(FEATURE_CSUM),
                self.transport.feature_negotiated(FEATURE_GUEST_CSUM),
                self.transport.feature_negotiated(FEATURE_MRG_RXBUF)
            );
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn interrupt_asserted(&self) -> bool {
        self.transport.interrupt_asserted()
    }

    pub(crate) fn interrupt_line(&self) -> std::sync::Arc<super::InterruptLine> {
        std::sync::Arc::clone(self.transport.interrupt_line())
    }

    fn process_tx(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        loop {
            let chain = self.transport.queue_mut(TX_QUEUE)?.pop_available(memory)?;
            let Some(chain) = chain else {
                break;
            };
            let mut packet = read_chain(memory, &chain)?;
            if packet.len() < NET_HEADER_SIZE {
                bail!("virtio-net transmit buffer omits the device header");
            }
            complete_tx_checksum(&mut packet, self.transport.feature_negotiated(FEATURE_CSUM))?;
            self.stats.tx_checksums_completed += u64::from(packet[0] & HEADER_NEEDS_CSUM != 0);
            self.backend
                .transmit(&packet[NET_HEADER_SIZE..], &mut self.pending_rx)?;
            self.stats.peak_pending_rx = self.stats.peak_pending_rx.max(self.pending_rx.len());
            // ACKs can make slirp emit another window of TCP data. Deliver it
            // before consuming the next ACK, rather than accumulating replies
            // across the entire TX queue while this vCPU waits for its kick.
            self.flush_rx(memory)?;
            self.trim_pending_rx();
            let notify = self
                .transport
                .queue_mut(TX_QUEUE)?
                .add_used(memory, chain.head, 0)?;
            if notify {
                self.transport.raise_used_interrupt();
            }
        }
        self.flush_rx(memory)
    }

    pub(crate) fn pump_backend(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        // A guest may refill without kicking (the device never suppresses
        // kicks, but notifications are advisory). Retry the existing backlog
        // first. Do not read more host data while that backlog is blocked.
        self.flush_rx(memory)?;
        if !self.pending_rx.is_empty()
            || !self.transport.driver_ok()
            || !self.transport.queue_ready(RX_QUEUE)?
        {
            self.stats.deferred_polls += 1;
            return Ok(());
        }
        self.backend.poll(&mut self.pending_rx)?;
        self.stats.backend_polls += 1;
        self.stats.peak_pending_rx = self.stats.peak_pending_rx.max(self.pending_rx.len());
        self.flush_rx(memory)?;
        self.trim_pending_rx();
        Ok(())
    }

    fn trim_pending_rx(&mut self) {
        while self.pending_rx.len() > MAX_PENDING_RX_FRAMES {
            self.pending_rx.pop_back();
            self.dropped_rx = self.dropped_rx.saturating_add(1);
            if self.dropped_rx.is_power_of_two() {
                eprintln!(
                    "virtio-net dropped {} received frames: RX backlog full after delivery (host burst or guest RX starvation)",
                    self.dropped_rx
                );
            }
        }
    }

    fn flush_rx(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        if !self.transport.driver_ok() || !self.transport.queue_ready(RX_QUEUE)? {
            return Ok(());
        }
        while let Some(frame) = self.pending_rx.front() {
            if frame.len() > MAX_PACKET_SIZE {
                bail!("network backend returned an oversized packet");
            }
            let merge = self.transport.feature_negotiated(FEATURE_MRG_RXBUF);
            // Do not consume a partial packet or expose a used header until
            // every buffer it names is available and contains its payload.
            let mut chains = Vec::new();
            let mut capacity = 0;
            while capacity < NET_HEADER_SIZE + frame.len() {
                let offset = u16::try_from(chains.len())?;
                let Some(chain) = self
                    .transport
                    .queue_mut(RX_QUEUE)?
                    .peek_available(memory, offset)?
                else {
                    return Ok(());
                };
                let length = receive_capacity(&chain)?;
                if length < NET_HEADER_SIZE {
                    bail!("virtio-net receive buffer is smaller than header");
                }
                capacity += length;
                chains.push(chain);
                if !merge && capacity < NET_HEADER_SIZE + frame.len() {
                    bail!("virtio-net receive buffer is smaller than packet");
                }
            }
            let mut packet = vec![0_u8; NET_HEADER_SIZE];
            packet[10..12].copy_from_slice(&u16::try_from(chains.len())?.to_le_bytes());
            if self.transport.feature_negotiated(FEATURE_GUEST_CSUM) && rx_checksum_valid(frame) {
                packet[0] = HEADER_DATA_VALID;
                self.stats.rx_checksum_valid += 1;
            }
            self.stats.rx_frames += 1;
            self.stats.rx_bytes += u64::try_from(frame.len())?;
            packet.extend_from_slice(frame);
            let mut consumed = 0;
            let mut completions = Vec::with_capacity(chains.len());
            for chain in chains {
                let count = receive_capacity(&chain)?.min(packet.len() - consumed);
                write_chain(memory, &chain, &packet[consumed..consumed + count])?;
                completions.push((chain.head, u32::try_from(count)?));
                consumed += count;
            }
            self.transport
                .queue_mut(RX_QUEUE)?
                .consume_peeked(u16::try_from(completions.len())?)?;
            self.pending_rx.pop_front();
            if self
                .transport
                .queue_mut(RX_QUEUE)?
                .add_used_batch(memory, &completions)?
            {
                self.transport.raise_used_interrupt();
            }
        }
        Ok(())
    }
}

impl Drop for NetDevice {
    fn drop(&mut self) {
        eprintln!(
            "virtio-net totals: {:?} dropped_rx={} pending_rx={}",
            self.stats,
            self.dropped_rx,
            self.pending_rx.len()
        );
    }
}

fn read_config(config: &[u8], offset: u64, size: usize) -> Result<u64> {
    if !matches!(size, 1 | 2 | 4) || !offset.is_multiple_of(size as u64) {
        bail!("invalid virtio-net config read: offset={offset:#x}, size={size}");
    }
    let start: usize = offset
        .try_into()
        .context("network config offset overflow")?;
    let end = start
        .checked_add(size)
        .context("network config range overflow")?;
    let bytes = config
        .get(start..end)
        .context("virtio-net config read exceeds MAC address")?;
    let mut value = [0_u8; 8];
    value[..size].copy_from_slice(bytes);
    Ok(u64::from_le_bytes(value))
}

fn descriptor_bytes(descriptors: &[Descriptor]) -> Result<usize> {
    descriptors.iter().try_fold(0_usize, |total, descriptor| {
        let length: usize = descriptor.length.try_into()?;
        let total = total.checked_add(length).context("packet size overflow")?;
        if total > MAX_PACKET_SIZE + NET_HEADER_SIZE {
            bail!("virtio-net packet exceeds maximum size");
        }
        Ok(total)
    })
}

fn read_chain(memory: &impl GuestAddressSpace, chain: &DescriptorChain) -> Result<Vec<u8>> {
    if chain
        .descriptors
        .iter()
        .any(|descriptor| descriptor.writable)
    {
        bail!("virtio-net transmit chain contains a writable descriptor");
    }
    let mut bytes = Vec::with_capacity(descriptor_bytes(&chain.descriptors)?);
    for descriptor in &chain.descriptors {
        let length: usize = descriptor.length.try_into()?;
        let start = bytes.len();
        bytes.resize(start + length, 0);
        memory.read(descriptor.address, &mut bytes[start..])?;
    }
    Ok(bytes)
}

fn write_chain(
    memory: &mut impl GuestAddressSpace,
    chain: &DescriptorChain,
    bytes: &[u8],
) -> Result<()> {
    let capacity = receive_capacity(chain)?;
    if capacity < bytes.len() {
        bail!("virtio-net receive buffer is smaller than packet");
    }
    let mut consumed = 0;
    for descriptor in &chain.descriptors {
        if consumed == bytes.len() {
            break;
        }
        let length: usize = descriptor.length.try_into()?;
        let count = length.min(bytes.len() - consumed);
        memory.write(descriptor.address, &bytes[consumed..consumed + count])?;
        consumed += count;
    }
    Ok(())
}

fn receive_capacity(chain: &DescriptorChain) -> Result<usize> {
    if chain
        .descriptors
        .iter()
        .any(|descriptor| !descriptor.writable)
    {
        bail!("virtio-net receive chain contains a readable descriptor");
    }
    chain
        .descriptors
        .iter()
        .try_fold(0_usize, |total, descriptor| {
            total
                .checked_add(usize::try_from(descriptor.length)?)
                .context("RX capacity overflow")
        })
}

fn complete_tx_checksum(packet: &mut [u8], negotiated: bool) -> Result<()> {
    if packet[1] != 0 {
        bail!("virtio-net TX segmentation was not negotiated");
    }
    if packet[0] & !HEADER_NEEDS_CSUM != 0 {
        bail!("virtio-net TX has unsupported header flags");
    }
    if packet[0] & HEADER_NEEDS_CSUM == 0 {
        return Ok(());
    }
    if !negotiated {
        bail!("virtio-net TX checksum offload was not negotiated");
    }
    let start = usize::from(u16::from_le_bytes([packet[6], packet[7]]));
    let offset = usize::from(u16::from_le_bytes([packet[8], packet[9]]));
    let frame = &mut packet[NET_HEADER_SIZE..];
    let field = start + offset;
    if field + 2 > frame.len() {
        bail!("virtio-net TX checksum field exceeds frame");
    }
    // The guest has already put the pseudo-header seed in the checksum field.
    let value = checksum(&frame[start..]);
    frame[field..field + 2]
        .copy_from_slice(&if value == 0 { u16::MAX } else { value }.to_be_bytes());
    Ok(())
}

/// Validate ordinary IPv4 TCP/UDP from the raw Ethernet backend. Leave every
/// other protocol, fragment or malformed packet for the guest to check.
fn rx_checksum_valid(frame: &[u8]) -> bool {
    if frame.len() < 34 || frame[12..14] != [8, 0] || frame[14] >> 4 != 4 {
        return false;
    }
    let ip = &frame[14..];
    let header = usize::from(ip[0] & 15) * 4;
    let total = usize::from(u16::from_be_bytes([ip[2], ip[3]]));
    if header < 20 || total < header || total > ip.len() || ip[6] & 0x3f != 0 || ip[7] != 0 {
        return false;
    }
    if checksum(&ip[..header]) != 0 {
        return false;
    }
    let payload = &ip[header..total];
    match ip[9] {
        6 if payload.len() >= 20 => {
            let tcp_header = usize::from(payload[12] >> 4) * 4;
            if tcp_header < 20 || tcp_header > payload.len() {
                return false;
            }
        }
        17 if payload.len() >= 8 => {
            if usize::from(u16::from_be_bytes([payload[4], payload[5]])) != payload.len()
                || payload[6..8] == [0, 0]
            {
                return false;
            }
        }
        _ => return false,
    }
    let mut pseudo = Vec::with_capacity(12 + payload.len());
    pseudo.extend_from_slice(&ip[12..20]);
    pseudo.extend_from_slice(&[0, ip[9]]);
    pseudo.extend_from_slice(
        &u16::try_from(payload.len())
            .expect("IPv4 length fits")
            .to_be_bytes(),
    );
    pseudo.extend_from_slice(payload);
    checksum(&pseudo) == 0
}

fn arp_reply(frame: &[u8]) -> Option<Vec<u8>> {
    if frame.len() < 42
        || frame[14..20] != [0, 1, 8, 0, 6, 4]
        || frame[20..22] != [0, 1]
        || frame[38..42] != PEER_IP
    {
        return None;
    }
    let sender_mac: [u8; 6] = frame[22..28].try_into().ok()?;
    let sender_ip: [u8; 4] = frame[28..32].try_into().ok()?;
    let mut reply = vec![0_u8; 42];
    reply[0..6].copy_from_slice(&sender_mac);
    reply[6..12].copy_from_slice(&PEER_MAC);
    reply[12..14].copy_from_slice(&0x0806_u16.to_be_bytes());
    reply[14..20].copy_from_slice(&[0, 1, 8, 0, 6, 4]);
    reply[20..22].copy_from_slice(&2_u16.to_be_bytes());
    reply[22..28].copy_from_slice(&PEER_MAC);
    reply[28..32].copy_from_slice(&PEER_IP);
    reply[32..38].copy_from_slice(&sender_mac);
    reply[38..42].copy_from_slice(&sender_ip);
    Some(reply)
}

fn icmp_reply(frame: &[u8]) -> Option<Vec<u8>> {
    if frame.len() < 42 || frame[23] != 1 || frame[30..34] != PEER_IP {
        return None;
    }
    let ihl = usize::from(frame[14] & 0x0f) * 4;
    if ihl < 20 || frame.len() < 14 + ihl + 8 || frame[14 + ihl] != 8 {
        return None;
    }
    let mut reply = frame.to_vec();
    reply[0..6].copy_from_slice(&frame[6..12]);
    reply[6..12].copy_from_slice(&PEER_MAC);
    reply[26..30].copy_from_slice(&PEER_IP);
    reply[30..34].copy_from_slice(&frame[26..30]);
    reply[24..26].fill(0);
    let ip_checksum = checksum(&reply[14..14 + ihl]);
    reply[24..26].copy_from_slice(&ip_checksum.to_be_bytes());
    let icmp = 14 + ihl;
    reply[icmp] = 0;
    reply[icmp + 2..icmp + 4].fill(0);
    let icmp_checksum = checksum(&reply[icmp..]);
    reply[icmp + 2..icmp + 4].copy_from_slice(&icmp_checksum.to_be_bytes());
    Some(reply)
}

fn checksum(bytes: &[u8]) -> u16 {
    let mut sum = 0_u32;
    for pair in bytes.chunks(2) {
        let word = if pair.len() == 2 {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from(pair[0]) << 8
        };
        sum += u32::from(word);
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !u16::try_from((sum & 0xffff) + (sum >> 16)).expect("folded checksum fits u16")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESC: usize = 0x1000;
    const AVAIL: usize = 0x6000;
    const USED: usize = 0x8000;
    const DATA: usize = 0x10000;

    struct Memory(Vec<u8>);

    impl GuestAddressSpace for Memory {
        fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()> {
            let start = usize::try_from(address)?;
            bytes.copy_from_slice(
                self.0
                    .get(start..start + bytes.len())
                    .context("test read")?,
            );
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
            let start = usize::try_from(address)?;
            self.0
                .get_mut(start..start + bytes.len())
                .context("test write")?
                .copy_from_slice(bytes);
            Ok(())
        }
    }

    fn rx_queue(device: &mut NetDevice, size: u16, capacity: u32) -> Memory {
        let mut memory = Memory(vec![0; 4 * 1024 * 1024]);
        negotiate(device, FEATURE_MAC);
        let queue = device.transport.queue_mut(RX_QUEUE).unwrap();
        queue.set_size(u32::from(size)).unwrap();
        queue.set_descriptor_low(DESC.try_into().unwrap()).unwrap();
        queue.set_driver_low(AVAIL.try_into().unwrap()).unwrap();
        queue.set_device_low(USED.try_into().unwrap()).unwrap();
        queue.set_ready(1).unwrap();
        for index in 0..usize::from(size) {
            let descriptor = DESC + index * 16;
            memory.0[descriptor..descriptor + 8]
                .copy_from_slice(&u64::try_from(DATA + index * 2048).unwrap().to_le_bytes());
            memory.0[descriptor + 8..descriptor + 12].copy_from_slice(&capacity.to_le_bytes());
            memory.0[descriptor + 12..descriptor + 14].copy_from_slice(&2_u16.to_le_bytes());
            memory.0[AVAIL + 4 + index * 2..AVAIL + 6 + index * 2]
                .copy_from_slice(&u16::try_from(index).unwrap().to_le_bytes());
        }
        memory.0[AVAIL + 2..AVAIL + 4].copy_from_slice(&size.to_le_bytes());
        memory
    }

    fn negotiate(device: &mut NetDevice, features: u64) {
        device.transport.write(0x024, 4, 0).unwrap();
        device
            .transport
            .write(0x020, 4, u32::try_from(features).unwrap())
            .unwrap();
        device.transport.write(0x024, 4, 1).unwrap();
        device.transport.write(0x020, 4, 1).unwrap();
        device.transport.write(0x070, 4, 15).unwrap();
    }

    struct Burst(usize);

    impl NetworkBackend for Burst {
        fn transmit(&mut self, _: &[u8], _: &mut VecDeque<Vec<u8>>) -> Result<()> {
            Ok(())
        }
        fn poll(&mut self, pending: &mut VecDeque<Vec<u8>>) -> Result<()> {
            pending.extend((0..self.0).map(|i| u32::try_from(i).unwrap().to_le_bytes().to_vec()));
            self.0 = 0;
            Ok(())
        }
    }

    #[test]
    fn delivers_burst_before_capping_backlog_and_retries_refill_without_kick() {
        let mut device = NetDevice::new(Box::new(Burst(600)));
        let mut memory = rx_queue(&mut device, 256, 2048);
        device.pump_backend(&mut memory).unwrap();
        assert_eq!(device.dropped_rx, 0); // Old code discards 88 despite 256 ready buffers.
        assert_eq!(device.pending_rx.len(), 344);
        assert!(device.interrupt_asserted());
        memory.0[AVAIL + 2..AVAIL + 4].copy_from_slice(&512_u16.to_le_bytes());
        device.pump_backend(&mut memory).unwrap();
        assert_eq!(device.pending_rx.len(), 88);
        assert_eq!(
            &memory.0[DATA + NET_HEADER_SIZE..DATA + NET_HEADER_SIZE + 4],
            &256_u32.to_le_bytes()
        );
    }

    #[test]
    fn blocked_backlog_defers_backend_poll_and_preserves_oldest_frames() {
        let mut device = NetDevice::new(Box::new(Burst(600)));
        let mut memory = rx_queue(&mut device, 256, 2048);
        memory.0[AVAIL + 2..AVAIL + 4].fill(0);
        device.pump_backend(&mut memory).unwrap();
        assert_eq!(device.dropped_rx, 88);
        assert_eq!(device.pending_rx.front().unwrap(), &0_u32.to_le_bytes());
        device.backend = Box::new(Burst(100));
        device.pump_backend(&mut memory).unwrap();
        assert_eq!(device.dropped_rx, 88);
        assert_eq!(device.pending_rx.len(), 512);
    }

    #[test]
    fn mergeable_packet_waits_for_all_buffers_and_has_one_header() {
        let mut device = NetDevice::deterministic();
        let mut memory = rx_queue(&mut device, 4, 64);
        negotiate(&mut device, FEATURES);
        memory.0[AVAIL + 2..AVAIL + 4].copy_from_slice(&1_u16.to_le_bytes());
        device.pending_rx.push_back(vec![0xab; 100]);
        device.flush_rx(&mut memory).unwrap();
        assert_eq!(&memory.0[USED + 2..USED + 4], &[0, 0]);
        assert_eq!(memory.0[DATA], 0);
        memory.0[AVAIL + 2..AVAIL + 4].copy_from_slice(&2_u16.to_le_bytes());
        device.flush_rx(&mut memory).unwrap();
        assert!(device.pending_rx.is_empty());
        assert_eq!(&memory.0[DATA + 10..DATA + 12], &2_u16.to_le_bytes());
        assert_eq!(&memory.0[DATA + 12..DATA + 64], &[0xab; 52]);
        assert_eq!(&memory.0[DATA + 2048..DATA + 2048 + 48], &[0xab; 48]);
        assert_eq!(&memory.0[USED + 2..USED + 4], &2_u16.to_le_bytes());
        assert_eq!(&memory.0[USED + 8..USED + 12], &64_u32.to_le_bytes());
        assert_eq!(&memory.0[USED + 16..USED + 20], &48_u32.to_le_bytes());
    }

    #[test]
    fn non_merge_guest_uses_one_chain_and_reset_forgets_features() {
        let mut device = NetDevice::deterministic();
        let mut memory = rx_queue(&mut device, 4, 64);
        device.pending_rx.push_back(vec![0xab; 100]);
        assert!(device.flush_rx(&mut memory).is_err());
        assert_eq!(&memory.0[USED + 2..USED + 4], &[0, 0]);
        negotiate(&mut device, FEATURES);
        device.write(0x070, 4, 0, &mut memory).unwrap();
        assert!(!device.transport.feature_negotiated(FEATURE_CSUM));
        assert!(!device.transport.feature_negotiated(FEATURE_MRG_RXBUF));
        assert!(device.pending_rx.is_empty());
        assert!(!device.transport.queue_ready(RX_QUEUE).unwrap());
    }

    #[test]
    fn larger_queue_delivers_burst_and_interrupt_suppression_is_advisory() {
        let mut device = NetDevice::new(Box::new(Burst(600)));
        let mut memory = rx_queue(&mut device, 1024, 2048);
        memory.0[AVAIL..AVAIL + 2].copy_from_slice(&1_u16.to_le_bytes());
        device.pump_backend(&mut memory).unwrap();
        assert_eq!(device.stats.rx_frames, 600);
        assert_eq!(device.dropped_rx, 0);
        assert!(!device.interrupt_asserted());
        assert_eq!(memory.0[DATA], 0); // Guest declined GUEST_CSUM.
        assert_eq!(&memory.0[DATA + 10..DATA + 12], &[1, 0]);
        memory.0[AVAIL..AVAIL + 2].fill(0);
        device.pending_rx.push_back(vec![42]);
        device.flush_rx(&mut memory).unwrap();
        assert!(device.interrupt_asserted());
    }

    fn partial_packet(udp: bool) -> Vec<u8> {
        let transport_len = if udp { 8 } else { 20 };
        let length = 20 + transport_len + 5;
        let mut packet = vec![0; NET_HEADER_SIZE + 14 + length];
        packet[0] = HEADER_NEEDS_CSUM;
        packet[6..8].copy_from_slice(&34_u16.to_le_bytes());
        packet[8..10].copy_from_slice(&(if udp { 6_u16 } else { 16 }).to_le_bytes());
        let frame = &mut packet[NET_HEADER_SIZE..];
        frame[12..14].copy_from_slice(&[8, 0]);
        let ip = &mut frame[14..];
        ip[0] = 0x45;
        ip[2..4].copy_from_slice(&u16::try_from(length).unwrap().to_be_bytes());
        ip[8] = 64;
        ip[9] = if udp { 17 } else { 6 };
        ip[12..20].copy_from_slice(&[10, 0, 2, 2, 10, 0, 2, 15]);
        let ip_sum = checksum(&ip[..20]);
        ip[10..12].copy_from_slice(&ip_sum.to_be_bytes());
        if udp {
            ip[24..26].copy_from_slice(&u16::try_from(transport_len + 5).unwrap().to_be_bytes());
        } else {
            ip[32] = 0x50;
        }
        let mut pseudo = ip[12..20].to_vec();
        pseudo.extend_from_slice(&[0, ip[9]]);
        pseudo.extend_from_slice(&u16::try_from(transport_len + 5).unwrap().to_be_bytes());
        let field = 20 + if udp { 6 } else { 16 };
        ip[field..field + 2].copy_from_slice(&(!checksum(&pseudo)).to_be_bytes());
        ip[length - 5..].copy_from_slice(&[1, 2, 3, 4, 5]);
        packet
    }

    #[test]
    fn completes_partial_tcp_udp_and_only_marks_verified_rx_when_negotiated() {
        for udp in [false, true] {
            let mut packet = partial_packet(udp);
            assert!(!rx_checksum_valid(&packet[NET_HEADER_SIZE..]));
            complete_tx_checksum(&mut packet, true).unwrap();
            let frame = &packet[NET_HEADER_SIZE..];
            assert!(rx_checksum_valid(frame));
            for features in [FEATURE_MAC, FEATURE_MAC | FEATURE_GUEST_CSUM] {
                let mut device = NetDevice::deterministic();
                let mut memory = rx_queue(&mut device, 4, 2048);
                negotiate(&mut device, features);
                device.pending_rx.push_back(frame.to_vec());
                device.flush_rx(&mut memory).unwrap();
                assert_eq!(
                    memory.0[DATA],
                    if features & FEATURE_GUEST_CSUM != 0 {
                        HEADER_DATA_VALID
                    } else {
                        0
                    }
                );
            }
            let mut corrupt = frame.to_vec();
            *corrupt.last_mut().unwrap() ^= 1;
            assert!(!rx_checksum_valid(&corrupt));
            for end in 0..frame.len() {
                assert!(!rx_checksum_valid(&frame[..end]));
            }
            let mut fragment = frame.to_vec();
            fragment[20] = 0x20;
            assert!(!rx_checksum_valid(&fragment));
        }
    }

    #[test]
    fn rejects_unnegotiated_checksum_segmentation_and_bad_offsets() {
        let mut packet = partial_packet(false);
        assert!(complete_tx_checksum(&mut packet, false).is_err());
        packet[1] = 1;
        assert!(complete_tx_checksum(&mut packet, true).is_err());
        packet[1] = 0;
        packet[6..8].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(complete_tx_checksum(&mut packet, true).is_err());
        packet[0] = 0;
        assert!(complete_tx_checksum(&mut packet, false).is_ok());
    }

    #[test]
    fn captured_linux_syn_reaches_raw_backend_with_same_checksum_on_or_off() {
        use std::{cell::Cell, rc::Rc};

        struct VerifyFrame {
            expected: Vec<u8>,
            calls: Rc<Cell<usize>>,
        }
        impl NetworkBackend for VerifyFrame {
            fn transmit(&mut self, frame: &[u8], _: &mut VecDeque<Vec<u8>>) -> Result<()> {
                assert_eq!(frame, self.expected);
                self.calls.set(self.calls.get() + 1);
                Ok(())
            }
        }

        // Linux 6.18.52 HTTPS SYN captured on the n22 clone, including TCP
        // options. An independent pseudo-header sum and native libslirp replay
        // validate the completed 0x8493 checksum (report 20261029-guest-network-checksum).
        let partial = [
            0x52, 0x55, 0x0a, 0x00, 0x02, 0x02, 0x02, 0x00, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00,
            0x45, 0x00, 0x00, 0x3c, 0x2b, 0x55, 0x40, 0x00, 0x40, 0x06, 0x41, 0xb2, 0x0a, 0x00,
            0x02, 0x0f, 0x17, 0x26, 0xaa, 0x80, 0xe0, 0x54, 0x01, 0xbb, 0xa7, 0x63, 0x97, 0xfb,
            0x00, 0x00, 0x00, 0x00, 0xa0, 0x02, 0xfa, 0xf0, 0xcd, 0xe3, 0x00, 0x00, 0x02, 0x04,
            0x05, 0xb4, 0x04, 0x02, 0x08, 0x0a, 0xa3, 0x56, 0x35, 0xfe, 0x00, 0x00, 0x00, 0x00,
            0x01, 0x03, 0x03, 0x0a,
        ];
        let mut completed = partial.to_vec();
        completed[50..52].copy_from_slice(&[0x84, 0x93]);
        for offload in [false, true] {
            let calls = Rc::new(Cell::new(0));
            let mut device = NetDevice::new(Box::new(VerifyFrame {
                expected: completed.clone(),
                calls: Rc::clone(&calls),
            }));
            negotiate(
                &mut device,
                FEATURE_MAC | if offload { FEATURE_CSUM } else { 0 },
            );
            let mut packet = vec![0; NET_HEADER_SIZE];
            if offload {
                packet[0] = HEADER_NEEDS_CSUM;
                packet[6..8].copy_from_slice(&34_u16.to_le_bytes());
                packet[8..10].copy_from_slice(&16_u16.to_le_bytes());
            }
            packet.extend_from_slice(if offload { &partial } else { &completed });
            let mut memory = Memory(vec![0; 4 * 1024 * 1024]);
            let queue = device.transport.queue_mut(TX_QUEUE).unwrap();
            queue.set_size(4).unwrap();
            queue.set_descriptor_low(0xa000).unwrap();
            queue.set_driver_low(0xb000).unwrap();
            queue.set_device_low(0xc000).unwrap();
            queue.set_ready(1).unwrap();
            // Split both the virtio header and the TCP checksum field across
            // descriptors: the actual TX path must gather before completing.
            for (index, bytes) in [&packet[..7], &packet[7..63], &packet[63..]]
                .into_iter()
                .enumerate()
            {
                let base = 0xa000 + index * 16;
                let address = 0x30_0000 + index * 2048;
                memory.0[address..address + bytes.len()].copy_from_slice(bytes);
                memory.0[base..base + 8]
                    .copy_from_slice(&u64::try_from(address).unwrap().to_le_bytes());
                memory.0[base + 8..base + 12]
                    .copy_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
                if index < 2 {
                    memory.0[base + 12..base + 14].copy_from_slice(&1_u16.to_le_bytes());
                    memory.0[base + 14..base + 16]
                        .copy_from_slice(&u16::try_from(index + 1).unwrap().to_le_bytes());
                }
            }
            memory.0[0xb002..0xb004].copy_from_slice(&1_u16.to_le_bytes());
            device.process_tx(&mut memory).unwrap();
            assert_eq!(calls.get(), 1);
            assert_eq!(device.stats.tx_checksums_completed, u64::from(offload));
            assert_eq!(&memory.0[0xc002..0xc004], &1_u16.to_le_bytes());
        }
    }

    #[test]
    fn captured_slirp_syn_ack_ignores_ethernet_padding_but_checks_tcp_options() {
        let mut frame = vec![
            0x02, 0x00, 0x00, 0x00, 0x00, 0x01, 0x52, 0x55, 0x0a, 0x00, 0x02, 0x02, 0x08, 0x00,
            0x45, 0x00, 0x00, 0x2c, 0x00, 0x18, 0x00, 0x00, 0x40, 0x06, 0xac, 0xff, 0x17, 0x26,
            0xaa, 0x80, 0x0a, 0x00, 0x02, 0x0f, 0x01, 0xbb, 0xa2, 0xca, 0x00, 0x3a, 0x98, 0x01,
            0xd2, 0x55, 0xe2, 0x4b, 0x60, 0x12, 0xff, 0xff, 0xd8, 0xfe, 0x00, 0x00, 0x02, 0x04,
            0x05, 0xb4,
        ];
        assert!(rx_checksum_valid(&frame));
        frame.extend_from_slice(&[0xa5, 0x5a]);
        assert!(rx_checksum_valid(&frame));
        let mut device = NetDevice::deterministic();
        let mut memory = rx_queue(&mut device, 4, 2048);
        negotiate(&mut device, FEATURE_MAC | FEATURE_GUEST_CSUM);
        device.pending_rx.push_back(frame.clone());
        frame[57] ^= 1;
        device.pending_rx.push_back(frame);
        device.flush_rx(&mut memory).unwrap();
        assert_eq!(memory.0[DATA], HEADER_DATA_VALID);
        assert_eq!(memory.0[DATA + 2048], 0);
        assert_eq!(device.stats.rx_checksum_valid, 1);
    }

    struct AckReplies;

    impl NetworkBackend for AckReplies {
        fn transmit(&mut self, _: &[u8], pending: &mut VecDeque<Vec<u8>>) -> Result<()> {
            pending.extend((0..300).map(|_| vec![42]));
            Ok(())
        }
    }

    #[test]
    fn delivers_ack_triggered_replies_between_tx_descriptors() {
        let mut device = NetDevice::new(Box::new(AckReplies));
        let mut memory = rx_queue(&mut device, 1024, 2048);
        let queue = device.transport.queue_mut(TX_QUEUE).unwrap();
        queue.set_size(4).unwrap();
        queue.set_descriptor_low(0xa000).unwrap();
        queue.set_driver_low(0xb000).unwrap();
        queue.set_device_low(0xc000).unwrap();
        queue.set_ready(1).unwrap();
        for index in 0..2 {
            let base = 0xa000 + index * 16;
            memory.0[base..base + 8].copy_from_slice(&0x0030_0000_u64.to_le_bytes());
            memory.0[base + 8..base + 12].copy_from_slice(&12_u32.to_le_bytes());
            memory.0[0xb004 + index * 2..0xb006 + index * 2]
                .copy_from_slice(&u16::try_from(index).unwrap().to_le_bytes());
        }
        memory.0[0xb002..0xb004].copy_from_slice(&2_u16.to_le_bytes());
        device.process_tx(&mut memory).unwrap();
        assert_eq!(device.stats.rx_frames, 600);
        assert_eq!(device.stats.peak_pending_rx, 300);
        assert_eq!(device.dropped_rx, 0);
        assert_eq!(&memory.0[0xc002..0xc004], &2_u16.to_le_bytes());
    }

    #[test]
    fn replies_to_arp_for_peer_address() {
        let mut frame = vec![0_u8; 42];
        frame[6..12].copy_from_slice(&GUEST_MAC);
        frame[12..14].copy_from_slice(&0x0806_u16.to_be_bytes());
        frame[14..20].copy_from_slice(&[0, 1, 8, 0, 6, 4]);
        frame[20..22].copy_from_slice(&1_u16.to_be_bytes());
        frame[22..28].copy_from_slice(&GUEST_MAC);
        frame[28..32].copy_from_slice(&[192, 0, 2, 2]);
        frame[38..42].copy_from_slice(&PEER_IP);
        let reply = arp_reply(&frame).unwrap();
        assert_eq!(&reply[0..6], &GUEST_MAC);
        assert_eq!(&reply[22..28], &PEER_MAC);
        assert_eq!(&reply[20..22], &[0, 2]);
    }

    #[test]
    fn internet_checksum_matches_known_header() {
        let header = [
            0x45, 0, 0, 0x54, 0x12, 0x34, 0, 0, 0x40, 1, 0, 0, 192, 0, 2, 2, 192, 0, 2, 1,
        ];
        assert_eq!(checksum(&header), 0xe471);
    }
}
