//! Virtio balloon device used only for free-page reporting.
//!
//! Linux reports blocks of free guest RAM (2 MiB with 4 KiB pages, the
//! pageblock order) on the reporting queue and reuses them only after the
//! device acknowledges the buffer. The device returns the host pages fully
//! covered by each block to macOS, so freed guest memory stops counting
//! against the Mac and is never compressed or swapped. Inflation is never
//! requested (`num_pages` stays 0): configured guest RAM does not change.

use anyhow::{Result, bail};

use super::{DescriptorChain, GuestAddressSpace, MmioAction, MmioTransport};

const DEVICE_ID: u32 = 5;
/// Linux refuses reporting with fewer than `PAGE_REPORTING_CAPACITY` (32)
/// descriptors; 64 leaves room for a full report plus one in flight.
const QUEUE_SIZE: u16 = 64;
const VIRTIO_BALLOON_F_REPORTING: u64 = 1 << 5;
const INFLATE_QUEUE: u16 = 0;
const DEFLATE_QUEUE: u16 = 1;
/// Transports number only the queues a driver enables. Without the stats and
/// free-page-hint features the reporting queue follows inflate and deflate.
const REPORTING_QUEUE: u16 = 2;
/// `num_pages`, `actual`, `free_page_hint_cmd_id`, `poison_val`.
const CONFIG_BYTES: usize = 16;
const CONFIG_ACTUAL: u64 = 4;
const CONFIG_POISON: u64 = 12;

/// Byte counters for the session log and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReportingTotals {
    pub(crate) reports: u64,
    /// Bytes the guest reported free.
    pub(crate) reported: u64,
    /// Bytes returned to macOS: whole host pages inside reported ranges.
    pub(crate) discarded: u64,
    /// Reported ranges that could not be discarded (rejected or failed).
    pub(crate) refused: u64,
}

#[derive(Debug)]
pub(crate) struct BalloonDevice {
    transport: MmioTransport,
    actual: u32,
    poison: u32,
    totals: ReportingTotals,
    /// Next `discarded` total at which the progress line is printed.
    next_log: u64,
    warned: bool,
}

const LOG_STEP: u64 = 1 << 30;

impl BalloonDevice {
    pub(crate) fn free_page_reporting() -> Self {
        Self {
            transport: MmioTransport::new(DEVICE_ID, VIRTIO_BALLOON_F_REPORTING, &[QUEUE_SIZE; 3]),
            actual: 0,
            poison: 0,
            totals: ReportingTotals::default(),
            next_log: 0,
            warned: false,
        }
    }

    pub(crate) fn interrupt_line(&self) -> std::sync::Arc<super::InterruptLine> {
        std::sync::Arc::clone(self.transport.interrupt_line())
    }

    #[cfg(test)]
    pub(crate) fn totals(&self) -> ReportingTotals {
        self.totals
    }

    pub(crate) fn read(&self, offset: u64, size: usize) -> Result<u64> {
        if offset < 0x100 {
            return Ok(u64::from(self.transport.read(offset, size)?));
        }
        let mut config = [0_u8; CONFIG_BYTES];
        config[4..8].copy_from_slice(&self.actual.to_le_bytes());
        config[12..16].copy_from_slice(&self.poison.to_le_bytes());
        let start = usize::try_from(offset - 0x100)?;
        let end = start.checked_add(size).filter(|end| *end <= CONFIG_BYTES);
        let (Some(end), 1 | 2 | 4) = (end, size) else {
            bail!(
                "virtio balloon config read outside its 16 bytes: offset={offset:#x}, size={size}"
            );
        };
        let mut value = [0_u8; 8];
        value[..size].copy_from_slice(&config[start..end]);
        Ok(u64::from_le_bytes(value))
    }

    pub(crate) fn write(
        &mut self,
        offset: u64,
        size: usize,
        value: u64,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if offset >= 0x100 {
            // The driver may write `actual` (balloon size) and `poison_val`.
            let field = offset - 0x100;
            let value = u32::try_from(value)?;
            match (field, size) {
                (CONFIG_ACTUAL, 4) => self.actual = value,
                (CONFIG_POISON, 4) => self.poison = value,
                _ => bail!(
                    "virtio balloon config write is not supported: offset={offset:#x}, size={size}"
                ),
            }
            return Ok(());
        }
        let value: u32 = value
            .try_into()
            .map_err(|_| anyhow::anyhow!("virtio-mmio control write does not fit u32"))?;
        match self.transport.write(offset, size, value)? {
            MmioAction::None => {}
            MmioAction::Reset => self.actual = 0,
            MmioAction::Notify(queue) => self.process_queue(queue, memory)?,
        }
        Ok(())
    }

    fn process_queue(&mut self, queue: u16, memory: &mut impl GuestAddressSpace) -> Result<()> {
        let reporting = queue == REPORTING_QUEUE
            && self
                .transport
                .feature_negotiated(VIRTIO_BALLOON_F_REPORTING);
        if !reporting && !matches!(queue, INFLATE_QUEUE | DEFLATE_QUEUE) {
            bail!("virtio balloon queue {queue} is not offered");
        }
        let mut interrupt = false;
        while let Some(chain) = self.transport.queue_mut(queue)?.pop_available(memory)? {
            if reporting {
                self.report(&chain, memory);
            }
            // Inflate/deflate carry page numbers. Inflation is never
            // requested, so nothing is discarded for them; acknowledging
            // keeps a driver that tries from waiting forever.
            interrupt |= self
                .transport
                .queue_mut(queue)?
                .add_used(memory, chain.head, 0)?;
        }
        if interrupt {
            self.transport.raise_used_interrupt();
        }
        Ok(())
    }

    /// Discard each reported range before the buffer is acknowledged: Linux
    /// returns the pages to its allocator only after the acknowledgement.
    /// A range that is refused stays backed, which is always safe, so a bad
    /// report never stops the machine.
    fn report(&mut self, chain: &DescriptorChain, memory: &mut impl GuestAddressSpace) {
        self.totals.reports += 1;
        for descriptor in &chain.descriptors {
            let length = u64::from(descriptor.length);
            self.totals.reported += length;
            let result = if descriptor.writable {
                memory.discard_free_range(descriptor.address, length)
            } else {
                Err(anyhow::anyhow!("free-page report buffer is read-only"))
            };
            match result {
                Ok(discarded) => self.totals.discarded += discarded,
                Err(error) => {
                    self.totals.refused += length;
                    if !self.warned {
                        self.warned = true;
                        eprintln!("LIMEN_FREE_PAGE_REPORTING:refused:{error:#}");
                    }
                }
            }
        }
        if self.totals.discarded >= self.next_log {
            let ReportingTotals {
                reports,
                reported,
                discarded,
                refused,
            } = self.totals;
            eprintln!(
                "LIMEN_FREE_PAGE_REPORTING:reports={reports}:reported_bytes={reported}:returned_bytes={discarded}:refused_bytes={refused}"
            );
            self.next_log = discarded.saturating_add(LOG_STEP);
        }
    }
}

/// Whole host pages of `page` bytes inside `start..start + length`, as an
/// offset range relative to `start`; `None` when no page is fully covered.
/// Partial edge pages hold live neighbours and are never touched.
pub(crate) fn covered_host_pages(
    start: usize,
    length: usize,
    page: usize,
) -> Option<(usize, usize)> {
    debug_assert!(page.is_power_of_two());
    let end = start.checked_add(length)?;
    let first = start.checked_add(page - 1)? & !(page - 1);
    let last = end & !(page - 1);
    (last > first).then(|| (first - start, last - first))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    const BASE: u64 = 0x4000_0000;
    const RAM: usize = 0x80_0000;
    const DESC: u64 = BASE + 0x1000;
    const AVAIL: u64 = BASE + 0x2000;
    const USED: u64 = BASE + 0x3000;

    struct FakeMemory {
        bytes: Vec<u8>,
        discards: Vec<(u64, u64)>,
        fail: bool,
    }

    impl FakeMemory {
        fn new() -> Self {
            Self {
                bytes: vec![0; RAM],
                discards: Vec::new(),
                fail: false,
            }
        }

        fn range(&self, address: u64, length: usize) -> Result<std::ops::Range<usize>> {
            let start = usize::try_from(address.checked_sub(BASE).context("below RAM")?)?;
            let end = start.checked_add(length).context("overflow")?;
            anyhow::ensure!(end <= self.bytes.len(), "outside RAM");
            Ok(start..end)
        }
    }

    impl GuestAddressSpace for FakeMemory {
        fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()> {
            bytes.copy_from_slice(&self.bytes[self.range(address, bytes.len())?]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
            let range = self.range(address, bytes.len())?;
            self.bytes[range].copy_from_slice(bytes);
            Ok(())
        }

        fn discard_free_range(&mut self, address: u64, length: u64) -> Result<u64> {
            self.range(address, usize::try_from(length)?)?;
            anyhow::ensure!(!self.fail, "madvise failed");
            self.discards.push((address, length));
            Ok(length)
        }
    }

    fn negotiate(device: &mut BalloonDevice, memory: &mut FakeMemory, features: u64) {
        device.write(0x070, 4, 1 | 2, memory).unwrap();
        device.write(0x024, 4, 0, memory).unwrap();
        device
            .write(0x020, 4, features & 0xffff_ffff, memory)
            .unwrap();
        device.write(0x024, 4, 1, memory).unwrap();
        device.write(0x020, 4, features >> 32, memory).unwrap();
        device.write(0x070, 4, 1 | 2 | 8, memory).unwrap();
        for queue in 0..3_u64 {
            let offset = queue * 0x400;
            device.write(0x030, 4, queue, memory).unwrap();
            device.write(0x038, 4, 64, memory).unwrap();
            device
                .write(0x080, 4, (DESC + offset) & 0xffff_ffff, memory)
                .unwrap();
            device
                .write(0x090, 4, (AVAIL + offset) & 0xffff_ffff, memory)
                .unwrap();
            device
                .write(0x0a0, 4, (USED + offset) & 0xffff_ffff, memory)
                .unwrap();
            device.write(0x044, 4, 1, memory).unwrap();
        }
        device.write(0x070, 4, 1 | 2 | 8 | 4, memory).unwrap();
    }

    /// Publish one chain of `(address, length, writable)` buffers on `queue`.
    fn submit(memory: &mut FakeMemory, queue: u64, buffers: &[(u64, u32, bool)]) {
        let offset = queue * 0x400;
        for (index, &(address, length, writable)) in buffers.iter().enumerate() {
            let mut flags = if writable { 2_u16 } else { 0 };
            if index + 1 < buffers.len() {
                flags |= 1;
            }
            let mut raw = [0_u8; 16];
            raw[0..8].copy_from_slice(&address.to_le_bytes());
            raw[8..12].copy_from_slice(&length.to_le_bytes());
            raw[12..14].copy_from_slice(&flags.to_le_bytes());
            raw[14..16].copy_from_slice(&(u16::try_from(index).unwrap() + 1).to_le_bytes());
            memory
                .write(DESC + offset + 16 * index as u64, &raw)
                .unwrap();
        }
        let mut index = [0_u8; 2];
        memory.read(AVAIL + offset + 2, &mut index).unwrap();
        let next = u16::from_le_bytes(index);
        memory
            .write(
                AVAIL + offset + 4 + u64::from(next % 64) * 2,
                &0_u16.to_le_bytes(),
            )
            .unwrap();
        memory
            .write(AVAIL + offset + 2, &(next + 1).to_le_bytes())
            .unwrap();
    }

    fn used_index(memory: &FakeMemory, queue: u64) -> u16 {
        let mut index = [0_u8; 2];
        memory.read(USED + queue * 0x400 + 2, &mut index).unwrap();
        u16::from_le_bytes(index)
    }

    #[test]
    fn offers_only_reporting_and_a_zero_balloon() {
        let device = BalloonDevice::free_page_reporting();
        assert_eq!(device.read(0x008, 4).unwrap(), 5);
        assert_eq!(device.read(0x010, 4).unwrap(), 1 << 5);
        assert_eq!(device.read(0x100, 4).unwrap(), 0, "num_pages stays zero");
        assert!(device.read(0x110, 4).is_err());
    }

    #[test]
    fn discards_reported_ranges_then_acknowledges() {
        let mut memory = FakeMemory::new();
        let mut device = BalloonDevice::free_page_reporting();
        negotiate(
            &mut device,
            &mut memory,
            (1 << 32) | VIRTIO_BALLOON_F_REPORTING,
        );
        let first = BASE + 0x20_0000;
        let second = BASE + 0x40_0000;
        submit(
            &mut memory,
            2,
            &[(first, 0x20_0000, true), (second, 0x20_0000, true)],
        );
        device.write(0x050, 4, 2, &mut memory).unwrap();
        assert_eq!(memory.discards, [(first, 0x20_0000), (second, 0x20_0000)]);
        assert_eq!(used_index(&memory, 2), 1);
        assert_eq!(device.totals().discarded, 0x40_0000);
        assert!(device.transport.interrupt_asserted());
    }

    #[test]
    fn a_refused_range_is_acknowledged_without_discarding() {
        for (buffers, fail) in [
            (vec![(BASE + 0x20_0000, 0x20_0000, false)], false),
            (vec![(BASE + RAM as u64, 0x20_0000, true)], false),
            (vec![(BASE + 0x20_0000, 0x20_0000, true)], true),
        ] {
            let mut memory = FakeMemory::new();
            memory.fail = fail;
            let mut device = BalloonDevice::free_page_reporting();
            negotiate(
                &mut device,
                &mut memory,
                (1 << 32) | VIRTIO_BALLOON_F_REPORTING,
            );
            submit(&mut memory, 2, &buffers);
            device.write(0x050, 4, 2, &mut memory).unwrap();
            assert!(memory.discards.is_empty());
            assert_eq!(used_index(&memory, 2), 1);
            assert_eq!(device.totals().refused, 0x20_0000);
        }
    }

    #[test]
    fn reporting_queue_needs_the_feature() {
        let mut memory = FakeMemory::new();
        let mut device = BalloonDevice::free_page_reporting();
        negotiate(&mut device, &mut memory, 1 << 32);
        submit(&mut memory, 2, &[(BASE + 0x20_0000, 0x20_0000, true)]);
        assert!(device.write(0x050, 4, 2, &mut memory).is_err());
        assert!(memory.discards.is_empty());
    }

    #[test]
    fn inflate_buffers_are_acknowledged_and_never_discarded() {
        let mut memory = FakeMemory::new();
        let mut device = BalloonDevice::free_page_reporting();
        negotiate(
            &mut device,
            &mut memory,
            (1 << 32) | VIRTIO_BALLOON_F_REPORTING,
        );
        submit(&mut memory, 0, &[(BASE + 0x10_0000, 256, false)]);
        device.write(0x050, 4, 0, &mut memory).unwrap();
        assert!(memory.discards.is_empty());
        assert_eq!(used_index(&memory, 0), 1);
    }

    #[test]
    fn config_accepts_actual_and_poison_only() {
        let mut memory = FakeMemory::new();
        let mut device = BalloonDevice::free_page_reporting();
        device.write(0x104, 4, 7, &mut memory).unwrap();
        device.write(0x10c, 4, 0xaa, &mut memory).unwrap();
        assert_eq!(device.read(0x104, 4).unwrap(), 7);
        assert_eq!(device.read(0x10c, 4).unwrap(), 0xaa);
        assert!(device.write(0x100, 4, 1, &mut memory).is_err());
        device.write(0x070, 4, 0, &mut memory).unwrap();
        assert_eq!(device.read(0x104, 4).unwrap(), 0);
    }

    #[test]
    fn only_whole_host_pages_are_covered() {
        let page = 16 * 1024;
        assert_eq!(covered_host_pages(0, 0x20_0000, page), Some((0, 0x20_0000)));
        // 4 KiB-aligned start: the first partial host page is skipped.
        assert_eq!(
            covered_host_pages(0x1000, 0x20_0000, page),
            Some((0x3000, 0x20_0000 - page))
        );
        assert_eq!(covered_host_pages(0x1000, 0x2000, page), None);
        assert_eq!(covered_host_pages(page, page, page), Some((0, page)));
        assert_eq!(covered_host_pages(usize::MAX - 1, 4, page), None);
    }
}
