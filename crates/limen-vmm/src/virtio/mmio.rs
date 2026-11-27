use std::sync::Arc;

use anyhow::{Result, bail};

use super::{irq::InterruptLine, queue::SplitQueue};

const MAGIC_VALUE: u32 = 0x7472_6976;
const VERSION: u32 = 2;
const VENDOR_ID: u32 = 0x4153_5452;
const VIRTIO_F_VERSION_1: u64 = 1 << 32;

const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;
const INTERRUPT_USED_BUFFER: u32 = 1;
const INTERRUPT_CONFIG_CHANGE: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SharedMemoryRegion {
    pub(crate) id: u32,
    pub(crate) base: u64,
    pub(crate) length: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MmioAction {
    None,
    Notify(u16),
    Reset,
}

#[derive(Debug)]
pub(crate) struct MmioTransport {
    device_id: u32,
    device_features: u64,
    driver_features: u64,
    device_features_selector: u32,
    driver_features_selector: u32,
    queue_selector: u32,
    queues: Vec<SplitQueue>,
    interrupt: Arc<InterruptLine>,
    status: u32,
    config_generation: u32,
    shared_memory_region: Option<SharedMemoryRegion>,
    shared_memory_selector: u32,
}

impl MmioTransport {
    pub(crate) fn new(device_id: u32, device_features: u64, queue_sizes: &[u16]) -> Self {
        Self {
            device_id,
            device_features: device_features | VIRTIO_F_VERSION_1,
            driver_features: 0,
            device_features_selector: 0,
            driver_features_selector: 0,
            queue_selector: 0,
            queues: queue_sizes.iter().copied().map(SplitQueue::new).collect(),
            interrupt: Arc::default(),
            status: 0,
            config_generation: 0,
            shared_memory_region: None,
            shared_memory_selector: 0,
        }
    }

    #[cfg(any(test, all(target_os = "macos", feature = "venus")))]
    pub(crate) fn with_shared_memory_region(mut self, region: SharedMemoryRegion) -> Self {
        assert_ne!(region.length, 0);
        self.shared_memory_region = Some(region);
        self
    }

    pub(crate) fn read(&self, offset: u64, size: usize) -> Result<u32> {
        validate_control_access(offset, size)?;
        let value = match offset {
            0x000 => MAGIC_VALUE,
            0x004 => VERSION,
            0x008 => self.device_id,
            0x00c => VENDOR_ID,
            0x010 => feature_word(self.device_features, self.device_features_selector),
            0x034 => self.selected_queue().map_or(0, SplitQueue::maximum_size),
            0x044 => self
                .selected_queue()
                .map_or(0, |queue| u32::from(queue.ready())),
            0x060 => self.interrupt.status(),
            0x070 => self.status,
            0x0b0 => self.shared_memory_word(|region| low_word(region.length)),
            0x0b4 => self.shared_memory_word(|region| (region.length >> 32) as u32),
            0x0b8 => self.shared_memory_word(|region| low_word(region.base)),
            0x0bc => self.shared_memory_word(|region| (region.base >> 32) as u32),
            0x0c0 => 0,
            0x0fc => self.config_generation,
            _ => bail!("unsupported virtio-mmio read at offset {offset:#x}"),
        };
        Ok(value)
    }

    pub(crate) fn write(&mut self, offset: u64, size: usize, value: u32) -> Result<MmioAction> {
        validate_control_access(offset, size)?;
        match offset {
            0x014 => self.device_features_selector = value,
            0x020 => {
                if self.driver_features_selector < 2 {
                    let shift = self.driver_features_selector * 32;
                    let mask = u64::from(u32::MAX) << shift;
                    self.driver_features =
                        (self.driver_features & !mask) | (u64::from(value) << shift);
                }
            }
            0x024 => self.driver_features_selector = value,
            0x030 => self.queue_selector = value,
            0x038 => self.selected_queue_mut()?.set_size(value)?,
            0x044 => self.selected_queue_mut()?.set_ready(value)?,
            0x050 => {
                let queue_index: u16 = value
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("virtio queue index {value} does not fit u16"))?;
                let queue = self
                    .queues
                    .get(usize::from(queue_index))
                    .ok_or_else(|| anyhow::anyhow!("virtio queue {queue_index} does not exist"))?;
                if !queue.ready() {
                    bail!("virtio queue {queue_index} was notified before it was ready");
                }
                if !self.driver_ok() {
                    bail!("virtio queue {queue_index} was notified before DRIVER_OK");
                }
                return Ok(MmioAction::Notify(queue_index));
            }
            0x064 => self.interrupt.acknowledge(value),
            0x070 => {
                if value == 0 {
                    self.reset();
                    return Ok(MmioAction::Reset);
                }
                if value & self.status != self.status {
                    bail!("virtio driver attempted to clear status bits without resetting");
                }
                self.status = value;
                if value & STATUS_FEATURES_OK != 0 && !self.features_are_valid() {
                    self.status &= !STATUS_FEATURES_OK;
                }
            }
            0x080 => self.selected_queue_mut()?.set_descriptor_low(value)?,
            0x084 => self.selected_queue_mut()?.set_descriptor_high(value)?,
            0x090 => self.selected_queue_mut()?.set_driver_low(value)?,
            0x094 => self.selected_queue_mut()?.set_driver_high(value)?,
            0x0a0 => self.selected_queue_mut()?.set_device_low(value)?,
            0x0a4 => self.selected_queue_mut()?.set_device_high(value)?,
            0x0ac => self.shared_memory_selector = value,
            _ => bail!("unsupported virtio-mmio write at offset {offset:#x}"),
        }
        Ok(MmioAction::None)
    }

    pub(crate) fn queue_mut(&mut self, index: u16) -> Result<&mut SplitQueue> {
        self.queues
            .get_mut(usize::from(index))
            .ok_or_else(|| anyhow::anyhow!("virtio queue {index} does not exist"))
    }

    pub(crate) fn queue_ready(&self, index: u16) -> Result<bool> {
        self.queues
            .get(usize::from(index))
            .map(SplitQueue::ready)
            .ok_or_else(|| anyhow::anyhow!("virtio queue {index} does not exist"))
    }

    pub(crate) fn feature_negotiated(&self, feature: u64) -> bool {
        self.status & STATUS_FEATURES_OK != 0 && self.driver_features & feature == feature
    }

    pub(crate) fn raise_used_interrupt(&mut self) {
        self.interrupt.raise(INTERRUPT_USED_BUFFER);
    }

    /// The line shared with the vCPU threads, which serve `InterruptStatus`
    /// and `InterruptACK` without the device loop.
    pub(crate) fn interrupt_line(&self) -> &Arc<InterruptLine> {
        &self.interrupt
    }

    /// Notify the guest that device configuration changed.
    ///
    /// Virtio-mmio exposes configuration changes through interrupt-status bit
    /// 1 and a monotonically changing config generation. Devices update their
    /// own config bytes before calling this method.
    pub(crate) fn raise_config_change_interrupt(&mut self) {
        self.config_generation = self.config_generation.wrapping_add(1);
        self.interrupt.raise(INTERRUPT_CONFIG_CHANGE);
    }

    #[cfg(test)]
    pub(crate) fn interrupt_asserted(&self) -> bool {
        self.interrupt.status() != 0
    }

    fn selected_queue(&self) -> Option<&SplitQueue> {
        usize::try_from(self.queue_selector)
            .ok()
            .and_then(|index| self.queues.get(index))
    }

    fn selected_queue_mut(&mut self) -> Result<&mut SplitQueue> {
        let selected = self.queue_selector;
        usize::try_from(selected)
            .ok()
            .and_then(|index| self.queues.get_mut(index))
            .ok_or_else(|| anyhow::anyhow!("virtio queue {selected} does not exist"))
    }

    fn shared_memory_word(&self, value: impl FnOnce(SharedMemoryRegion) -> u32) -> u32 {
        self.shared_memory_region
            .filter(|region| region.id == self.shared_memory_selector)
            .map_or(u32::MAX, value)
    }

    pub(crate) fn driver_ok(&self) -> bool {
        self.status & STATUS_DRIVER_OK != 0
    }

    fn features_are_valid(&self) -> bool {
        self.driver_features & !self.device_features == 0
            && self.driver_features & VIRTIO_F_VERSION_1 != 0
    }

    fn reset(&mut self) {
        self.driver_features = 0;
        self.device_features_selector = 0;
        self.driver_features_selector = 0;
        self.queue_selector = 0;
        self.interrupt.clear();
        self.status = 0;
        self.config_generation = 0;
        self.shared_memory_selector = 0;
        for queue in &mut self.queues {
            queue.reset();
        }
    }
}

fn feature_word(features: u64, selector: u32) -> u32 {
    if selector < 2 {
        u32::try_from((features >> (selector * 32)) & u64::from(u32::MAX))
            .expect("masked feature word fits u32")
    } else {
        0
    }
}

fn low_word(value: u64) -> u32 {
    u32::try_from(value & u64::from(u32::MAX)).expect("masked low word fits u32")
}

fn validate_control_access(offset: u64, size: usize) -> Result<()> {
    if size != 4 || !offset.is_multiple_of(4) || offset >= 0x100 {
        bail!(
            "virtio-mmio control access must be aligned and 32-bit: offset={offset:#x}, size={size}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transport() -> MmioTransport {
        MmioTransport::new(2, 0, &[256])
    }

    #[test]
    fn reports_modern_mmio_identity_and_version_feature() {
        let mut transport = transport();
        assert_eq!(transport.read(0x000, 4).unwrap(), MAGIC_VALUE);
        assert_eq!(transport.read(0x004, 4).unwrap(), VERSION);
        assert_eq!(transport.read(0x008, 4).unwrap(), 2);
        transport.write(0x014, 4, 1).unwrap();
        assert_eq!(transport.read(0x010, 4).unwrap(), 1);
    }

    #[test]
    fn rejects_unoffered_features() {
        let mut transport = transport();
        transport.write(0x024, 4, 0).unwrap();
        transport.write(0x020, 4, 1).unwrap();
        transport.write(0x070, 4, STATUS_FEATURES_OK).unwrap();
        assert_eq!(transport.read(0x070, 4).unwrap() & STATUS_FEATURES_OK, 0);
    }

    #[test]
    fn resets_transport_and_queue_state() {
        let mut transport = transport();
        transport.write(0x030, 4, 0).unwrap();
        transport.write(0x038, 4, 128).unwrap();
        transport.write(0x080, 4, 0x1000).unwrap();
        transport.write(0x090, 4, 0x2000).unwrap();
        transport.write(0x0a0, 4, 0x3000).unwrap();
        transport.write(0x044, 4, 1).unwrap();
        assert_eq!(transport.read(0x044, 4).unwrap(), 1);
        assert_eq!(transport.write(0x070, 4, 0).unwrap(), MmioAction::Reset);
        assert_eq!(transport.read(0x044, 4).unwrap(), 0);
    }

    #[test]
    fn queue_addresses_are_immutable_while_ready() {
        let mut transport = transport();
        transport.write(0x030, 4, 0).unwrap();
        transport.write(0x038, 4, 128).unwrap();
        transport.write(0x080, 4, 0x1000).unwrap();
        transport.write(0x090, 4, 0x2000).unwrap();
        transport.write(0x0a0, 4, 0x3000).unwrap();
        transport.write(0x044, 4, 1).unwrap();
        assert!(transport.write(0x080, 4, 0x4000).is_err());
    }

    #[test]
    fn requires_aligned_32_bit_control_accesses() {
        let transport = transport();
        assert!(transport.read(0x001, 4).is_err());
        assert!(transport.read(0x000, 2).is_err());
    }

    #[test]
    fn selects_a_shared_memory_region_by_id() {
        let mut transport = transport().with_shared_memory_region(SharedMemoryRegion {
            id: 1,
            base: 0x1234_5678_9000,
            length: 0x2000_0000,
        });
        assert_eq!(transport.read(0x0b0, 4).unwrap(), u32::MAX);
        transport.write(0x0ac, 4, 1).unwrap();
        assert_eq!(transport.read(0x0b0, 4).unwrap(), 0x2000_0000);
        assert_eq!(transport.read(0x0b8, 4).unwrap(), 0x5678_9000);
        assert_eq!(transport.read(0x0bc, 4).unwrap(), 0x1234);
        transport.write(0x0ac, 4, 2).unwrap();
        assert_eq!(transport.read(0x0b8, 4).unwrap(), u32::MAX);
    }

    #[test]
    fn reports_and_acknowledges_configuration_change_interrupts() {
        let mut transport = transport();
        assert_eq!(transport.read(0x0fc, 4).unwrap(), 0);
        transport.raise_config_change_interrupt();
        assert_eq!(transport.read(0x0fc, 4).unwrap(), 1);
        assert_eq!(transport.read(0x060, 4).unwrap(), INTERRUPT_CONFIG_CHANGE);
        transport.write(0x064, 4, INTERRUPT_CONFIG_CHANGE).unwrap();
        assert_eq!(transport.read(0x060, 4).unwrap(), 0);
    }
}
