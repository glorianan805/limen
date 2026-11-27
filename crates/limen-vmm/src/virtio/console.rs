use std::collections::VecDeque;

use anyhow::{Context, Result, bail};

use super::{Descriptor, DescriptorChain, GuestAddressSpace, MmioAction, MmioTransport};

const DEVICE_ID: u32 = 3;
const QUEUE_SIZE: u16 = 64;
const PORT_COUNT: usize = 3;
const QUEUE_COUNT: usize = (PORT_COUNT + 1) * 2;
const VIRTIO_CONSOLE_F_MULTIPORT: u64 = 1 << 1;
const MAX_PORT_BYTES: usize = 1024 * 1024;

const DEVICE_READY: u16 = 0;
const DEVICE_ADD: u16 = 1;
const PORT_READY: u16 = 3;
const CONSOLE_PORT: u16 = 4;
const PORT_OPEN: u16 = 6;
const PORT_NAME: u16 = 7;

#[derive(Debug)]
pub(crate) struct ConsoleDevice {
    recovery: Option<crate::developer_console::ConsoleSocket>,
    transport: MmioTransport,
    receive_buffers: [VecDeque<DescriptorChain>; PORT_COUNT],
    pending_input: [VecDeque<u8>; PORT_COUNT],
    output: [Vec<u8>; PORT_COUNT],
    control_receive_buffers: VecDeque<DescriptorChain>,
    pending_control: VecDeque<Vec<u8>>,
    ports_added: [bool; PORT_COUNT],
    ports_ready: [bool; PORT_COUNT],
    guest_open: [bool; PORT_COUNT],
}

impl ConsoleDevice {
    pub(crate) fn new() -> Self {
        Self {
            recovery: None,
            transport: MmioTransport::new(
                DEVICE_ID,
                VIRTIO_CONSOLE_F_MULTIPORT,
                &[QUEUE_SIZE; QUEUE_COUNT],
            ),
            receive_buffers: std::array::from_fn(|_| VecDeque::new()),
            pending_input: std::array::from_fn(|_| VecDeque::new()),
            output: std::array::from_fn(|_| Vec::new()),
            control_receive_buffers: VecDeque::new(),
            pending_control: VecDeque::new(),
            ports_added: [false; PORT_COUNT],
            ports_ready: [false; PORT_COUNT],
            guest_open: [false; PORT_COUNT],
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn with_recovery(path: &std::path::Path) -> Result<Self> {
        let mut device = Self::new();
        device.recovery = Some(crate::developer_console::ConsoleSocket::bind(path)?);
        Ok(device)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn poll_recovery(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        if self.recovery.is_some() {
            let output = self.take_output(2)?;
            let input = self
                .recovery
                .as_mut()
                .expect("checked recovery")
                .poll(&output)?;
            if !input.is_empty() {
                self.queue_input(2, &input, memory)?;
            }
        }
        Ok(())
    }

    pub(crate) fn read(&self, offset: u64, size: usize) -> Result<u64> {
        if offset < 0x100 {
            return Ok(u64::from(self.transport.read(offset, size)?));
        }
        let config = console_config(if self.recovery.is_some() { 3 } else { 2 });
        read_config(&config, offset - 0x100, size)
    }

    pub(crate) fn write(
        &mut self,
        offset: u64,
        size: usize,
        value: u64,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if offset >= 0x100 {
            if offset == 0x108 && matches!(size, 1 | 2 | 4) {
                eprint!("{}", char::from(value.to_le_bytes()[0]));
                return Ok(());
            }
            bail!("virtio console configuration is read-only except for emerg_wr");
        }
        let value: u32 = value
            .try_into()
            .map_err(|_| anyhow::anyhow!("virtio-mmio control write does not fit u32"))?;
        match self.transport.write(offset, size, value)? {
            MmioAction::None => {}
            MmioAction::Reset => self.reset(),
            MmioAction::Notify(queue_index) => self.process_queue(queue_index, memory)?,
        }
        self.service_receive_queues(memory)
    }

    pub(crate) fn queue_input(
        &mut self,
        port: usize,
        bytes: &[u8],
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        let pending = self
            .pending_input
            .get_mut(port)
            .with_context(|| format!("virtio console port {port} does not exist"))?;
        if pending.len().saturating_add(bytes.len()) > MAX_PORT_BYTES {
            bail!("virtio console port {port} input exceeds {MAX_PORT_BYTES} buffered bytes");
        }
        pending.extend(bytes);
        self.service_receive_queues(memory)
    }

    pub(crate) fn take_output(&mut self, port: usize) -> Result<Vec<u8>> {
        let output = self
            .output
            .get_mut(port)
            .with_context(|| format!("virtio console port {port} does not exist"))?;
        Ok(std::mem::take(output))
    }

    pub(crate) fn guest_open(&self, port: usize) -> bool {
        self.guest_open.get(port).copied().unwrap_or(false)
    }

    pub(crate) fn interrupt_line(&self) -> std::sync::Arc<super::InterruptLine> {
        std::sync::Arc::clone(self.transport.interrupt_line())
    }

    fn process_queue(
        &mut self,
        queue_index: u16,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        match queue_index {
            0 => self.collect_receive_buffers(0, memory),
            1 => self.consume_port_output(0, memory),
            2 => self.collect_control_buffers(memory),
            3 => self.consume_control_output(memory),
            4 => self.collect_receive_buffers(1, memory),
            5 => self.consume_port_output(1, memory),
            6 if self.recovery.is_some() => self.collect_receive_buffers(2, memory),
            7 if self.recovery.is_some() => self.consume_port_output(2, memory),
            _ => bail!("virtio console queue {queue_index} does not exist"),
        }
    }

    fn collect_receive_buffers(
        &mut self,
        port: usize,
        memory: &impl GuestAddressSpace,
    ) -> Result<()> {
        let queue_index = port_queue(port, false)?;
        while let Some(chain) = self
            .transport
            .queue_mut(queue_index)?
            .pop_available(memory)?
        {
            validate_direction(&chain, true)?;
            self.receive_buffers[port].push_back(chain);
        }
        Ok(())
    }

    fn collect_control_buffers(&mut self, memory: &impl GuestAddressSpace) -> Result<()> {
        while let Some(chain) = self.transport.queue_mut(2)?.pop_available(memory)? {
            validate_direction(&chain, true)?;
            self.control_receive_buffers.push_back(chain);
        }
        Ok(())
    }

    fn consume_port_output(
        &mut self,
        port: usize,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        let queue_index = port_queue(port, true)?;
        while let Some(chain) = self
            .transport
            .queue_mut(queue_index)?
            .pop_available(memory)?
        {
            validate_direction(&chain, false)?;
            append_descriptors(memory, &chain.descriptors, &mut self.output[port])?;
            let notify = self
                .transport
                .queue_mut(queue_index)?
                .add_used(memory, chain.head, 0)?;
            if notify {
                self.transport.raise_used_interrupt();
            }
        }
        Ok(())
    }

    fn consume_control_output(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        while let Some(chain) = self.transport.queue_mut(3)?.pop_available(memory)? {
            validate_direction(&chain, false)?;
            let mut bytes = Vec::new();
            append_descriptors(memory, &chain.descriptors, &mut bytes)?;
            if bytes.len() != 8 {
                bail!(
                    "virtio console control transmit packet has {} bytes, expected 8",
                    bytes.len()
                );
            }
            let event = ControlEvent::decode(&bytes)?;
            self.handle_control_event(event)?;
            let notify = self
                .transport
                .queue_mut(3)?
                .add_used(memory, chain.head, 0)?;
            if notify {
                self.transport.raise_used_interrupt();
            }
        }
        Ok(())
    }

    fn handle_control_event(&mut self, event: ControlEvent) -> Result<()> {
        match event.event {
            DEVICE_READY if event.value == 1 => {
                for port in 0..if self.recovery.is_some() { 3 } else { 2 } {
                    if !self.ports_added[port] {
                        self.queue_control(
                            u32::try_from(port).expect("port count fits u32"),
                            DEVICE_ADD,
                            0,
                            &[],
                        );
                        self.ports_added[port] = true;
                    }
                }
            }
            PORT_READY if event.value == 1 => {
                let port = port_index(event.id)?;
                if !self.ports_added[port] {
                    bail!("guest reported unannounced virtio console port {port} ready");
                }
                if !self.ports_ready[port] {
                    let name = match port {
                        0 => b"org.limen.console".as_slice(),
                        1 => b"org.limen.control".as_slice(),
                        _ => b"org.limen.recovery".as_slice(),
                    };
                    self.queue_control(event.id, PORT_NAME, 0, name);
                    self.queue_control(event.id, CONSOLE_PORT, 1, &[]);
                    self.queue_control(event.id, PORT_OPEN, 1, &[]);
                    self.ports_ready[port] = true;
                }
            }
            PORT_OPEN => {
                let port = port_index(event.id)?;
                self.guest_open[port] = event.value != 0;
            }
            DEVICE_READY | PORT_READY => {
                bail!(
                    "guest rejected virtio console event {} for port {}",
                    event.event,
                    event.id
                );
            }
            other => bail!("unsupported guest virtio console control event {other}"),
        }
        Ok(())
    }

    fn queue_control(&mut self, id: u32, event: u16, value: u16, trailing: &[u8]) {
        let mut bytes = ControlEvent { id, event, value }.encode().to_vec();
        bytes.extend_from_slice(trailing);
        self.pending_control.push_back(bytes);
    }

    fn service_receive_queues(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        while !self.control_receive_buffers.is_empty() && !self.pending_control.is_empty() {
            let chain = self
                .control_receive_buffers
                .pop_front()
                .expect("checked non-empty control receive buffers");
            let packet = self
                .pending_control
                .pop_front()
                .expect("checked non-empty pending control packets");
            let written = write_chain(memory, &chain, &packet)?;
            let notify = self
                .transport
                .queue_mut(2)?
                .add_used(memory, chain.head, written)?;
            if notify {
                self.transport.raise_used_interrupt();
            }
        }

        for port in 0..PORT_COUNT {
            while !self.pending_input[port].is_empty() {
                let Some(chain) = self.receive_buffers[port].pop_front() else {
                    break;
                };
                let capacity = descriptor_capacity(&chain.descriptors)?;
                if capacity == 0 {
                    bail!("virtio console receive buffer is empty");
                }
                let count = capacity.min(self.pending_input[port].len());
                let bytes: Vec<u8> = self.pending_input[port].drain(..count).collect();
                let written = write_chain(memory, &chain, &bytes)?;
                let queue_index = port_queue(port, false)?;
                let notify = self
                    .transport
                    .queue_mut(queue_index)?
                    .add_used(memory, chain.head, written)?;
                if notify {
                    self.transport.raise_used_interrupt();
                }
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        for buffers in &mut self.receive_buffers {
            buffers.clear();
        }
        for pending in &mut self.pending_input {
            pending.clear();
        }
        for output in &mut self.output {
            output.clear();
        }
        self.control_receive_buffers.clear();
        self.pending_control.clear();
        self.ports_added = [false; PORT_COUNT];
        self.ports_ready = [false; PORT_COUNT];
        self.guest_open = [false; PORT_COUNT];
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlEvent {
    id: u32,
    event: u16,
    value: u16,
}

impl ControlEvent {
    fn encode(self) -> [u8; 8] {
        let mut bytes = [0_u8; 8];
        bytes[0..4].copy_from_slice(&self.id.to_le_bytes());
        bytes[4..6].copy_from_slice(&self.event.to_le_bytes());
        bytes[6..8].copy_from_slice(&self.value.to_le_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 8 {
            bail!("virtio console control packet is shorter than 8 bytes");
        }
        Ok(Self {
            id: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            event: u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
            value: u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
        })
    }
}

fn console_config(port_count: u32) -> [u8; 12] {
    let mut config = [0_u8; 12];
    config[4..8].copy_from_slice(&port_count.to_le_bytes());
    config
}

fn read_config(config: &[u8], offset: u64, size: usize) -> Result<u64> {
    if !matches!(size, 1 | 2 | 4) || !offset.is_multiple_of(size as u64) {
        bail!("invalid virtio console config access: offset={offset:#x}, size={size}");
    }
    let start: usize = offset
        .try_into()
        .context("config offset does not fit usize")?;
    let end = start.checked_add(size).context("config range overflows")?;
    if end > config.len() {
        bail!("virtio console config read exceeds device configuration");
    }
    let mut value = [0_u8; 8];
    value[..size].copy_from_slice(&config[start..end]);
    Ok(u64::from_le_bytes(value))
}

fn port_queue(port: usize, transmit: bool) -> Result<u16> {
    if port >= PORT_COUNT {
        bail!("virtio console port {port} does not exist");
    }
    let base = if port == 0 { 0 } else { 4 + (port - 1) * 2 };
    u16::try_from(base + usize::from(transmit)).context("console queue index does not fit u16")
}

fn port_index(id: u32) -> Result<usize> {
    let port: usize = id
        .try_into()
        .context("console port ID does not fit usize")?;
    if port >= PORT_COUNT {
        bail!("virtio console control event names unknown port {id}");
    }
    Ok(port)
}

fn validate_direction(chain: &DescriptorChain, writable: bool) -> Result<()> {
    if chain.descriptors.is_empty() {
        bail!("virtio console descriptor chain is empty");
    }
    if chain
        .descriptors
        .iter()
        .any(|descriptor| descriptor.writable != writable)
    {
        bail!(
            "virtio console {} queue has a descriptor with the wrong direction",
            if writable { "receive" } else { "transmit" }
        );
    }
    Ok(())
}

fn descriptor_capacity(descriptors: &[Descriptor]) -> Result<usize> {
    descriptors.iter().try_fold(0_usize, |total, descriptor| {
        let length: usize = descriptor.length.try_into()?;
        let total = total
            .checked_add(length)
            .context("descriptor length overflow")?;
        if total > MAX_PORT_BYTES {
            bail!("virtio console chain exceeds {MAX_PORT_BYTES} bytes");
        }
        Ok(total)
    })
}

fn append_descriptors(
    memory: &impl GuestAddressSpace,
    descriptors: &[Descriptor],
    output: &mut Vec<u8>,
) -> Result<()> {
    let bytes = descriptor_capacity(descriptors)?;
    if output.len().saturating_add(bytes) > MAX_PORT_BYTES {
        bail!("virtio console output exceeds {MAX_PORT_BYTES} buffered bytes");
    }
    let start = output.len();
    output.resize(start + bytes, 0);
    let mut offset = start;
    for descriptor in descriptors {
        let length: usize = descriptor.length.try_into()?;
        memory.read(descriptor.address, &mut output[offset..offset + length])?;
        offset += length;
    }
    Ok(())
}

fn write_chain(
    memory: &mut impl GuestAddressSpace,
    chain: &DescriptorChain,
    bytes: &[u8],
) -> Result<u32> {
    if descriptor_capacity(&chain.descriptors)? < bytes.len() {
        bail!("virtio console receive chain is too short for queued data");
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
    u32::try_from(consumed).context("virtio console used length exceeds u32")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_event_uses_little_endian_wire_format() {
        let event = ControlEvent {
            id: 0x0102_0304,
            event: 0x0506,
            value: 0x0708,
        };
        assert_eq!(
            event.encode(),
            [0x04, 0x03, 0x02, 0x01, 0x06, 0x05, 0x08, 0x07]
        );
        assert_eq!(ControlEvent::decode(&event.encode()).unwrap(), event);
    }

    #[test]
    fn exposes_two_ports_in_device_configuration() {
        let device = ConsoleDevice::new();
        assert_eq!(device.read(0x104, 4).unwrap(), 2);
    }

    #[test]
    fn maps_the_agent_and_optional_recovery_queues() {
        assert_eq!(port_queue(0, false).unwrap(), 0);
        assert_eq!(port_queue(0, true).unwrap(), 1);
        assert_eq!(port_queue(1, false).unwrap(), 4);
        assert_eq!(port_queue(1, true).unwrap(), 5);
        assert_eq!(port_queue(2, false).unwrap(), 6);
        assert_eq!(port_queue(2, true).unwrap(), 7);
        assert!(port_queue(3, false).is_err());
    }
}
