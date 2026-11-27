use std::sync::atomic::{Ordering, fence};

use anyhow::{Context, Result, bail};

const DESCRIPTOR_SIZE: u64 = 16;
const DESCRIPTOR_F_NEXT: u16 = 1;
const DESCRIPTOR_F_WRITE: u16 = 2;
const DESCRIPTOR_F_INDIRECT: u16 = 4;
const AVAILABLE_F_NO_INTERRUPT: u16 = 1;

pub(crate) trait GuestAddressSpace {
    fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()>;
    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()>;

    /// Return the host pages fully inside a range of guest RAM the guest has
    /// reported free; returns the bytes released. Contents of the range are
    /// undefined afterwards, which the free-page reporting contract allows.
    fn discard_free_range(&mut self, _address: u64, _length: u64) -> Result<u64> {
        bail!("guest address space does not support discarding free pages")
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn host_address(&self, _address: u64, _length: usize) -> Result<usize> {
        bail!("guest address space does not expose stable host addresses")
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn map_external(&mut self, _address: u64, _host_address: usize, _length: usize) -> Result<()> {
        bail!("guest address space does not support external mappings")
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn unmap_external(&mut self, _address: u64, _length: usize) -> Result<()> {
        bail!("guest address space does not support external mappings")
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn protect_external(&mut self, _address: u64, _length: usize, _flags: u64) -> Result<()> {
        bail!("guest address space does not support external mapping protection changes")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Descriptor {
    pub(crate) address: u64,
    pub(crate) length: u32,
    pub(crate) writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DescriptorChain {
    pub(crate) head: u16,
    pub(crate) descriptors: Vec<Descriptor>,
}

#[derive(Debug)]
pub(crate) struct SplitQueue {
    maximum_size: u16,
    size: u16,
    ready: bool,
    descriptor_address: u64,
    driver_address: u64,
    device_address: u64,
    next_available: u16,
    next_used: u16,
}

impl SplitQueue {
    pub(crate) fn new(maximum_size: u16) -> Self {
        assert!(maximum_size.is_power_of_two());
        Self {
            maximum_size,
            size: 0,
            ready: false,
            descriptor_address: 0,
            driver_address: 0,
            device_address: 0,
            next_available: 0,
            next_used: 0,
        }
    }

    pub(crate) fn maximum_size(&self) -> u32 {
        u32::from(self.maximum_size)
    }

    pub(crate) fn ready(&self) -> bool {
        self.ready
    }

    pub(crate) fn set_size(&mut self, size: u32) -> Result<()> {
        self.require_not_ready()?;
        let size: u16 = size
            .try_into()
            .map_err(|_| anyhow::anyhow!("virtqueue size {size} does not fit u16"))?;
        if size == 0 || size > self.maximum_size || !size.is_power_of_two() {
            bail!(
                "virtqueue size {size} must be a non-zero power of two no larger than {}",
                self.maximum_size
            );
        }
        self.size = size;
        Ok(())
    }

    pub(crate) fn set_ready(&mut self, value: u32) -> Result<()> {
        match value {
            0 => self.ready = false,
            1 => {
                if self.size == 0 {
                    bail!("cannot enable a virtqueue with size zero");
                }
                if self.descriptor_address == 0
                    || !self.descriptor_address.is_multiple_of(16)
                    || self.driver_address == 0
                    || !self.driver_address.is_multiple_of(2)
                    || self.device_address == 0
                    || !self.device_address.is_multiple_of(4)
                {
                    bail!("virtqueue addresses are missing or misaligned");
                }
                self.next_available = 0;
                self.next_used = 0;
                self.ready = true;
            }
            _ => bail!("QueueReady only accepts zero or one, got {value}"),
        }
        Ok(())
    }

    pub(crate) fn set_descriptor_low(&mut self, value: u32) -> Result<()> {
        self.require_not_ready()?;
        set_low(&mut self.descriptor_address, value);
        Ok(())
    }

    pub(crate) fn set_descriptor_high(&mut self, value: u32) -> Result<()> {
        self.require_not_ready()?;
        set_high(&mut self.descriptor_address, value);
        Ok(())
    }

    pub(crate) fn set_driver_low(&mut self, value: u32) -> Result<()> {
        self.require_not_ready()?;
        set_low(&mut self.driver_address, value);
        Ok(())
    }

    pub(crate) fn set_driver_high(&mut self, value: u32) -> Result<()> {
        self.require_not_ready()?;
        set_high(&mut self.driver_address, value);
        Ok(())
    }

    pub(crate) fn set_device_low(&mut self, value: u32) -> Result<()> {
        self.require_not_ready()?;
        set_low(&mut self.device_address, value);
        Ok(())
    }

    pub(crate) fn set_device_high(&mut self, value: u32) -> Result<()> {
        self.require_not_ready()?;
        set_high(&mut self.device_address, value);
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.size = 0;
        self.ready = false;
        self.descriptor_address = 0;
        self.driver_address = 0;
        self.device_address = 0;
        self.next_available = 0;
        self.next_used = 0;
    }

    pub(crate) fn pop_available(
        &mut self,
        memory: &impl GuestAddressSpace,
    ) -> Result<Option<DescriptorChain>> {
        let chain = self.peek_available(memory, 0)?;
        if chain.is_some() {
            self.consume_peeked(1)?;
        }
        Ok(chain)
    }

    /// Inspect a chain without consuming it, so a device can reserve all the
    /// buffers for one packet before publishing any of them to the driver.
    pub(crate) fn peek_available(
        &self,
        memory: &impl GuestAddressSpace,
        offset: u16,
    ) -> Result<Option<DescriptorChain>> {
        if !self.ready {
            bail!("cannot consume an unready virtqueue");
        }
        let available_index = read_u16(memory, self.driver_address + 2)?;
        // Pair the driver's publication of avail.idx with descriptor/ring
        // reads. The barrier must follow the index load on weakly ordered CPUs.
        fence(Ordering::Acquire);
        let pending = available_index.wrapping_sub(self.next_available);
        if pending > self.size {
            bail!(
                "virtqueue exposes {pending} buffers, exceeding queue size {}",
                self.size
            );
        }
        if offset >= pending {
            return Ok(None);
        }
        let ring_index = self.next_available.wrapping_add(offset) % self.size;
        let head = read_u16(memory, self.driver_address + 4 + u64::from(ring_index) * 2)?;
        self.read_chain(memory, head).map(Some)
    }

    /// Advance over chains already validated by `peek_available`. The device
    /// must have reserved each chain; no other consumer may share this queue.
    pub(crate) fn consume_peeked(&mut self, count: u16) -> Result<()> {
        if !self.ready || count == 0 || count > self.size {
            bail!("invalid virtqueue reservation length");
        }
        self.next_available = self.next_available.wrapping_add(count);
        Ok(())
    }

    pub(crate) fn add_used(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        head: u16,
        written: u32,
    ) -> Result<bool> {
        self.add_used_batch(memory, &[(head, written)])
    }

    /// Publish one index update after all elements, including all buffers of a
    /// mergeable network packet, have been written.
    pub(crate) fn add_used_batch(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        entries: &[(u16, u32)],
    ) -> Result<bool> {
        if !self.ready {
            bail!("cannot complete a buffer on an unready virtqueue");
        }
        if entries.is_empty() || entries.len() > usize::from(self.size) {
            bail!("invalid virtqueue completion batch length");
        }
        for (offset, &(head, written)) in entries.iter().enumerate() {
            let slot = self.next_used.wrapping_add(u16::try_from(offset)?) % self.size;
            let element = self.device_address + 4 + u64::from(slot) * 8;
            write_u32(memory, element, u32::from(head))?;
            write_u32(memory, element + 4, written)?;
        }
        fence(Ordering::Release);
        self.next_used = self.next_used.wrapping_add(u16::try_from(entries.len())?);
        write_u16(memory, self.device_address + 2, self.next_used)?;
        fence(Ordering::SeqCst);
        let available_flags = read_u16(memory, self.driver_address)?;
        Ok(available_flags & AVAILABLE_F_NO_INTERRUPT == 0)
    }

    fn read_chain(&self, memory: &impl GuestAddressSpace, head: u16) -> Result<DescriptorChain> {
        if head >= self.size {
            bail!(
                "virtqueue descriptor head {head} exceeds queue size {}",
                self.size
            );
        }
        let mut descriptors = Vec::new();
        let mut visited = vec![false; usize::from(self.size)];
        let mut index = head;
        let mut saw_writable = false;
        loop {
            let visited_entry = &mut visited[usize::from(index)];
            if *visited_entry {
                bail!("virtqueue descriptor chain contains a loop at index {index}");
            }
            *visited_entry = true;

            let descriptor = self.read_descriptor(memory, index)?;
            if descriptor.flags & DESCRIPTOR_F_INDIRECT != 0 {
                bail!("indirect virtqueue descriptors were not negotiated");
            }
            let writable = descriptor.flags & DESCRIPTOR_F_WRITE != 0;
            if !writable && saw_writable {
                bail!("device-readable descriptor follows a device-writable descriptor");
            }
            saw_writable |= writable;
            descriptors.push(Descriptor {
                address: descriptor.address,
                length: descriptor.length,
                writable,
            });

            if descriptor.flags & DESCRIPTOR_F_NEXT == 0 {
                break;
            }
            if descriptor.next >= self.size {
                bail!(
                    "virtqueue descriptor {} points outside queue to {}",
                    index,
                    descriptor.next
                );
            }
            index = descriptor.next;
        }
        Ok(DescriptorChain { head, descriptors })
    }

    fn read_descriptor(
        &self,
        memory: &impl GuestAddressSpace,
        index: u16,
    ) -> Result<RawDescriptor> {
        let address = self
            .descriptor_address
            .checked_add(u64::from(index) * DESCRIPTOR_SIZE)
            .context("virtqueue descriptor address overflows")?;
        let mut bytes = [0_u8; 16];
        memory.read(address, &mut bytes)?;
        Ok(RawDescriptor {
            address: u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            length: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            flags: u16::from_le_bytes(bytes[12..14].try_into().unwrap()),
            next: u16::from_le_bytes(bytes[14..16].try_into().unwrap()),
        })
    }

    fn require_not_ready(&self) -> Result<()> {
        if self.ready {
            bail!("virtqueue configuration cannot change while QueueReady is set");
        }
        Ok(())
    }
}

struct RawDescriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

fn set_low(address: &mut u64, value: u32) {
    *address = (*address & 0xffff_ffff_0000_0000) | u64::from(value);
}

fn set_high(address: &mut u64, value: u32) {
    *address = (*address & 0x0000_0000_ffff_ffff) | (u64::from(value) << 32);
}

fn read_u16(memory: &impl GuestAddressSpace, address: u64) -> Result<u16> {
    let mut bytes = [0_u8; 2];
    memory.read(address, &mut bytes)?;
    Ok(u16::from_le_bytes(bytes))
}

fn write_u16(memory: &mut impl GuestAddressSpace, address: u64, value: u16) -> Result<()> {
    memory.write(address, &value.to_le_bytes())
}

fn write_u32(memory: &mut impl GuestAddressSpace, address: u64, value: u32) -> Result<()> {
    memory.write(address, &value.to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x1000;
    const DESC: u64 = 0x2000;
    const AVAIL: u64 = 0x3000;
    const USED: u64 = 0x4000;

    struct TestMemory {
        bytes: Vec<u8>,
        used_publications: Vec<u16>,
    }

    impl TestMemory {
        fn new() -> Self {
            Self {
                bytes: vec![0; 0x5000],
                used_publications: Vec::new(),
            }
        }

        fn range(&self, address: u64, length: usize) -> Result<std::ops::Range<usize>> {
            let start: usize = address
                .checked_sub(BASE)
                .context("address below test memory")?
                .try_into()?;
            let end = start.checked_add(length).context("range overflow")?;
            if end > self.bytes.len() {
                bail!("address outside test memory");
            }
            Ok(start..end)
        }
    }

    impl GuestAddressSpace for TestMemory {
        fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()> {
            bytes.copy_from_slice(&self.bytes[self.range(address, bytes.len())?]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
            if address == USED + 2 {
                self.used_publications
                    .push(u16::from_le_bytes(bytes.try_into()?));
            }
            let range = self.range(address, bytes.len())?;
            self.bytes[range].copy_from_slice(bytes);
            Ok(())
        }
    }

    fn queue() -> SplitQueue {
        let mut queue = SplitQueue::new(8);
        queue.set_size(8).unwrap();
        queue.set_descriptor_low(DESC.try_into().unwrap()).unwrap();
        queue.set_driver_low(AVAIL.try_into().unwrap()).unwrap();
        queue.set_device_low(USED.try_into().unwrap()).unwrap();
        queue.set_ready(1).unwrap();
        queue
    }

    fn descriptor(memory: &mut TestMemory, index: u16, address: u64, flags: u16, next: u16) {
        let mut bytes = [0_u8; 16];
        bytes[0..8].copy_from_slice(&address.to_le_bytes());
        bytes[8..12].copy_from_slice(&512_u32.to_le_bytes());
        bytes[12..14].copy_from_slice(&flags.to_le_bytes());
        bytes[14..16].copy_from_slice(&next.to_le_bytes());
        memory.write(DESC + u64::from(index) * 16, &bytes).unwrap();
    }

    #[test]
    fn consumes_chain_and_publishes_used_element() {
        let mut memory = TestMemory::new();
        descriptor(&mut memory, 2, 0x5000, DESCRIPTOR_F_NEXT, 3);
        descriptor(&mut memory, 3, 0x5200, DESCRIPTOR_F_WRITE, 0);
        memory.write(AVAIL + 2, &1_u16.to_le_bytes()).unwrap();
        memory.write(AVAIL + 4, &2_u16.to_le_bytes()).unwrap();

        let mut queue = queue();
        let chain = queue.pop_available(&memory).unwrap().unwrap();
        assert_eq!(chain.head, 2);
        assert_eq!(chain.descriptors.len(), 2);
        assert!(!chain.descriptors[0].writable);
        assert!(chain.descriptors[1].writable);
        assert!(queue.add_used(&mut memory, chain.head, 513).unwrap());

        assert_eq!(read_u16(&memory, USED + 2).unwrap(), 1);
        let mut element = [0_u8; 8];
        memory.read(USED + 4, &mut element).unwrap();
        assert_eq!(u32::from_le_bytes(element[0..4].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(element[4..8].try_into().unwrap()), 513);
    }

    #[test]
    fn rejects_descriptor_loops() {
        let mut memory = TestMemory::new();
        descriptor(&mut memory, 0, 0x5000, DESCRIPTOR_F_NEXT, 1);
        descriptor(&mut memory, 1, 0x5200, DESCRIPTOR_F_NEXT, 0);
        memory.write(AVAIL + 2, &1_u16.to_le_bytes()).unwrap();
        memory.write(AVAIL + 4, &0_u16.to_le_bytes()).unwrap();
        assert!(queue().pop_available(&memory).is_err());
    }

    #[test]
    fn honors_interrupt_suppression_flag() {
        let mut memory = TestMemory::new();
        memory
            .write(AVAIL, &AVAILABLE_F_NO_INTERRUPT.to_le_bytes())
            .unwrap();
        assert!(!queue().add_used(&mut memory, 0, 0).unwrap());
    }

    #[test]
    fn reserves_across_available_wrap_and_publishes_used_batch_once() {
        let mut memory = TestMemory::new();
        descriptor(&mut memory, 2, 0x5000, DESCRIPTOR_F_WRITE, 0);
        descriptor(&mut memory, 3, 0x5200, DESCRIPTOR_F_WRITE, 0);
        memory.write(AVAIL + 2, &1_u16.to_le_bytes()).unwrap();
        memory
            .write(AVAIL + 4 + 7 * 2, &2_u16.to_le_bytes())
            .unwrap();
        memory.write(AVAIL + 4, &3_u16.to_le_bytes()).unwrap();
        let mut queue = queue();
        queue.next_available = u16::MAX;
        queue.next_used = u16::MAX;
        assert_eq!(queue.peek_available(&memory, 0).unwrap().unwrap().head, 2);
        assert_eq!(queue.peek_available(&memory, 1).unwrap().unwrap().head, 3);
        assert!(queue.peek_available(&memory, 2).unwrap().is_none());
        assert_eq!(queue.next_available, u16::MAX);
        queue.consume_peeked(2).unwrap();
        assert!(queue.pop_available(&memory).unwrap().is_none());
        assert!(
            queue
                .add_used_batch(&mut memory, &[(2, 512), (3, 32)])
                .unwrap()
        );
        assert_eq!(memory.used_publications, [1]);
        assert_eq!(read_u16(&memory, USED + 4 + 7 * 8).unwrap(), 2);
        assert_eq!(read_u16(&memory, USED + 4).unwrap(), 3);
    }
}
