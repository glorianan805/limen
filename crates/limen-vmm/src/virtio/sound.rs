use anyhow::{Context, Result, bail};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use super::audio_queue::CoreAudioSink;
use super::{Descriptor, DescriptorChain, GuestAddressSpace, MmioAction, MmioTransport};

/// Read once: these checks run for every PCM control and buffer.
fn audio_trace_enabled() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("LIMEN_AUDIO_TRACE").is_some())
}

const DEVICE_ID: u32 = 25;
const CONTROL_QUEUE: u16 = 0;
const EVENT_QUEUE: u16 = 1;
const TX_QUEUE: u16 = 2;
const RX_QUEUE: u16 = 3;
const QUEUE_SIZE: u16 = 256;

const R_PCM_INFO: u32 = 0x0100;
const R_PCM_SET_PARAMS: u32 = 0x0101;
const R_PCM_PREPARE: u32 = 0x0102;
const R_PCM_RELEASE: u32 = 0x0103;
const R_PCM_START: u32 = 0x0104;
const R_PCM_STOP: u32 = 0x0105;
const R_CHMAP_INFO: u32 = 0x0200;
const S_OK: u32 = 0x8000;
const S_BAD_MSG: u32 = 0x8001;
const S_NOT_SUPP: u32 = 0x8002;

const PCM_FORMAT_S16: u8 = 5;
const PCM_RATE_48000: u8 = 7;
const PCM_INFO_SIZE: u32 = 32;
const CHMAP_INFO_SIZE: u32 = 24;
const MAX_PCM_MESSAGE: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioFormat {
    pub(crate) channels: u8,
    pub(crate) sample_rate: u32,
    pub(crate) bits_per_sample: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioReceipt {
    pub(crate) bytes: u64,
    pub(crate) fnv1a64: u64,
}

pub(crate) trait AudioSink {
    fn completed_bytes(&self) -> u64;
    fn write(&mut self, format: AudioFormat, pcm: &[u8]) -> Result<()>;
    fn flush(&mut self) -> Result<AudioReceipt>;
}

#[cfg(test)]
struct DeterministicAudioSink {
    bytes: u64,
    hash: u64,
}

#[cfg(test)]
impl Default for DeterministicAudioSink {
    fn default() -> Self {
        Self {
            bytes: 0,
            hash: 0xcbf2_9ce4_8422_2325,
        }
    }
}

#[cfg(test)]
impl AudioSink for DeterministicAudioSink {
    fn completed_bytes(&self) -> u64 {
        self.bytes
    }

    fn write(&mut self, _format: AudioFormat, pcm: &[u8]) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(u64::try_from(pcm.len())?)
            .context("audio byte count overflow")?;
        for byte in pcm {
            self.hash ^= u64::from(*byte);
            self.hash = self.hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<AudioReceipt> {
        Ok(AudioReceipt {
            bytes: self.bytes,
            fnv1a64: self.hash,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamState {
    Released,
    ParametersSet,
    Prepared,
    Started,
}

pub(crate) struct SoundDevice {
    transport: MmioTransport,
    sink: Box<dyn AudioSink>,
    state: StreamState,
    format: Option<AudioFormat>,
    reported_bytes: u64,
    queued_bytes: u64,
    pending_pcm: VecDeque<(u16, u64, u64)>,
    next_pcm_completion: Option<Instant>,
    // Largest 16-bit sample magnitude since the last sink report, so the log
    // shows whether the guest sent audible PCM or silence.
    peak_since_report: u16,
}

impl SoundDevice {
    #[cfg(target_os = "macos")]
    pub(crate) fn host_output() -> Self {
        Self::new(Box::<CoreAudioSink>::default())
    }

    pub(crate) fn new(sink: Box<dyn AudioSink>) -> Self {
        Self {
            transport: MmioTransport::new(
                DEVICE_ID,
                0,
                &[QUEUE_SIZE, QUEUE_SIZE, QUEUE_SIZE, QUEUE_SIZE],
            ),
            sink,
            state: StreamState::Released,
            format: None,
            reported_bytes: 0,
            queued_bytes: 0,
            pending_pcm: VecDeque::new(),
            next_pcm_completion: None,
            peak_since_report: 0,
        }
    }

    pub(crate) fn read(&self, offset: u64, size: usize) -> Result<u64> {
        if offset < 0x100 {
            return Ok(u64::from(self.transport.read(offset, size)?));
        }
        let mut config = [0_u8; 16];
        config[4..8].copy_from_slice(&1_u32.to_le_bytes());
        config[8..12].copy_from_slice(&1_u32.to_le_bytes());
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
            bail!("virtio-snd configuration is read-only");
        }
        let value: u32 = value
            .try_into()
            .map_err(|_| anyhow::anyhow!("virtio-snd MMIO write does not fit u32"))?;
        match self.transport.write(offset, size, value)? {
            MmioAction::None | MmioAction::Notify(EVENT_QUEUE | RX_QUEUE) => {}
            MmioAction::Reset => {
                self.state = StreamState::Released;
                self.format = None;
                self.pending_pcm.clear();
                self.next_pcm_completion = None;
            }
            MmioAction::Notify(CONTROL_QUEUE) => {
                self.process_control(memory)?;
                // START makes prebuffered TX periods playable; RELEASE must
                // complete pending periods even without another TX kick.
                self.process_tx(memory)?;
                self.service_pending_work(memory)?;
            }
            MmioAction::Notify(TX_QUEUE) => {
                self.process_tx(memory)?;
                self.service_pending_work(memory)?;
            }
            MmioAction::Notify(queue) => bail!("unknown virtio-snd queue {queue}"),
        }
        Ok(())
    }

    pub(crate) fn interrupt_line(&self) -> std::sync::Arc<super::InterruptLine> {
        std::sync::Arc::clone(self.transport.interrupt_line())
    }

    pub(crate) fn shutdown(&mut self) -> Result<()> {
        self.report_sink()
    }

    fn process_control(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        loop {
            let chain = self
                .transport
                .queue_mut(CONTROL_QUEUE)?
                .pop_available(memory)?;
            let Some(chain) = chain else {
                break;
            };
            let request = read_readable(memory, &chain)?;
            let before = self.state;
            let response = self.control_response(&request)?;
            if request.len() >= 4
                && le_u32(&request, 0)? == R_PCM_RELEASE
                && response == status(S_OK)
            {
                // RELEASE must return every old I/O message before its control
                // acknowledgement becomes visible. Otherwise a coalesced
                // PREPARE can change state before the outer TX drain, leaving
                // Linux's msg_count nonzero and causing -EBADFD on restart.
                self.process_tx(memory)?;
                self.service_pending_work(memory)?;
            }
            if audio_trace_enabled() {
                eprintln!(
                    "LIMEN_AUDIO_CONTROL request={request:02x?} before={before:?} after={:?} response={response:02x?}",
                    self.state
                );
            }
            write_writable(memory, &chain, &response)?;
            let written = u32::try_from(response.len()).context("sound response is too large")?;
            let notify = self
                .transport
                .queue_mut(CONTROL_QUEUE)?
                .add_used(memory, chain.head, written)?;
            if notify {
                self.transport.raise_used_interrupt();
            }
        }
        Ok(())
    }

    fn control_response(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        if request.len() < 4 {
            return Ok(status(S_BAD_MSG));
        }
        let code = le_u32(request, 0)?;
        match code {
            R_PCM_INFO => query_response(request, PCM_INFO_SIZE, &pcm_info()),
            R_CHMAP_INFO => query_response(request, CHMAP_INFO_SIZE, &channel_map()),
            R_PCM_SET_PARAMS => self.set_parameters(request),
            R_PCM_PREPARE => self.change_state(request, StreamState::Prepared),
            R_PCM_START => self.change_state(request, StreamState::Started),
            R_PCM_STOP => {
                let response = self.change_state(request, StreamState::Prepared)?;
                self.report_sink()?;
                Ok(response)
            }
            R_PCM_RELEASE => {
                let response = self.change_state(request, StreamState::Released)?;
                self.next_pcm_completion = None;
                self.report_sink()?;
                Ok(response)
            }
            _ => Ok(status(S_NOT_SUPP)),
        }
    }

    fn set_parameters(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        if request.len() < 24 || le_u32(request, 4)? != 0 {
            return Ok(status(S_BAD_MSG));
        }
        let features = le_u32(request, 16)?;
        let channels = request[20];
        let format = request[21];
        let rate = request[22];
        if features != 0 || channels != 2 || format != PCM_FORMAT_S16 || rate != PCM_RATE_48000 {
            return Ok(status(S_NOT_SUPP));
        }
        self.format = Some(AudioFormat {
            channels,
            sample_rate: 48_000,
            bits_per_sample: 16,
        });
        self.state = StreamState::ParametersSet;
        Ok(status(S_OK))
    }

    fn change_state(&mut self, request: &[u8], target: StreamState) -> Result<Vec<u8>> {
        if request.len() < 8 || le_u32(request, 4)? != 0 {
            return Ok(status(S_BAD_MSG));
        }
        let valid = match target {
            // Virtio's RELEASE retains negotiated parameters and permits
            // PREPARE next. Linux uses this to recover an ALSA underrun.
            StreamState::Prepared => {
                matches!(
                    self.state,
                    StreamState::ParametersSet | StreamState::Prepared | StreamState::Started
                ) || (self.state == StreamState::Released && self.format.is_some())
            }
            StreamState::Started => self.state == StreamState::Prepared,
            StreamState::Released => true,
            StreamState::ParametersSet => false,
        };
        if !valid {
            return Ok(status(S_BAD_MSG));
        }
        self.state = target;
        Ok(status(S_OK))
    }

    fn process_tx(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        if self.state == StreamState::Prepared {
            // A used entry means the period elapsed. Linux hasn't enabled
            // elapsed-period wakeups until START, so completing prebuffered
            // data now can consume its whole ring without waking the player.
            return Ok(());
        }
        loop {
            let chain = self.transport.queue_mut(TX_QUEUE)?.pop_available(memory)?;
            let Some(chain) = chain else {
                break;
            };
            let request = read_readable(memory, &chain)?;
            let accepted = self.state == StreamState::Started
                && self.format.is_some()
                && request.len() >= 4
                && le_u32(&request, 0)? == 0;
            if accepted {
                self.peak_since_report = self.peak_since_report.max(pcm_peak(&request[4..]));
                self.sink.write(
                    self.format.expect("accepted audio has a format"),
                    &request[4..],
                )?;
                write_writable(memory, &chain, &pcm_status(S_OK, 0))?;
                self.queued_bytes = self
                    .queued_bytes
                    .checked_add(u64::try_from(request.len() - 4)?)
                    .context("audio completion byte count overflow")?;
                self.pending_pcm.push_back((
                    chain.head,
                    self.queued_bytes,
                    u64::try_from(request.len() - 4)?,
                ));
                if audio_trace_enabled() {
                    eprintln!(
                        "LIMEN_AUDIO_ENQUEUE head={} bytes={} target={} consumed={}",
                        chain.head,
                        request.len() - 4,
                        self.queued_bytes,
                        self.sink.completed_bytes()
                    );
                }
                continue;
            }
            let response = if self.state == StreamState::Released
                && self.format.is_some()
                && request.len() >= 4
                && le_u32(&request, 0)? == 0
            {
                // RELEASE completes pending messages, but discards their PCM.
                pcm_status(S_OK, 0)
            } else {
                pcm_status(S_BAD_MSG, 0)
            };
            write_writable(memory, &chain, &response)?;
            let notify = self.transport.queue_mut(TX_QUEUE)?.add_used(
                memory,
                chain.head,
                u32::try_from(response.len()).expect("PCM status length fits u32"),
            )?;
            if notify {
                self.transport.raise_used_interrupt();
            }
        }
        Ok(())
    }

    /// Complete elapsed periods from the `AudioQueue` callback, not enqueue.
    /// Publishing an entire prebuffer at once can wrap Linux's hardware
    /// pointer before its elapsed-period work runs, leaving playback stalled.
    pub(crate) fn service_pending_work(
        &mut self,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        self.service_pending_work_at(memory, Instant::now())
    }

    fn service_pending_work_at(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        now: Instant,
    ) -> Result<()> {
        let completed = self.sink.completed_bytes();
        let released = self.state == StreamState::Released;
        if !released && self.next_pcm_completion.is_some_and(|next| now < next) {
            return Ok(());
        }
        while self
            .pending_pcm
            .front()
            .is_some_and(|(_, end, _)| released || *end <= completed)
        {
            let (head, end, bytes) = self.pending_pcm.pop_front().expect("checked pending PCM");
            let notify = self
                .transport
                .queue_mut(TX_QUEUE)?
                .add_used(memory, head, 8)?;
            if audio_trace_enabled() {
                eprintln!(
                    "LIMEN_AUDIO_COMPLETE head={head} target={end} consumed={completed} notify={notify} pending={}",
                    self.pending_pcm.len()
                );
            }
            if notify {
                self.transport.raise_used_interrupt();
            }
            if !released {
                // A delayed host poll can collect a full ALSA ring at once.
                // Linux's deferred period work sees only the modulo pointer;
                // a whole-ring batch loses all progress. Let it observe each
                // period even when control/IRQ MMIO polls us again immediately.
                // Faster periods aren't spaced beyond their own duration.
                let format = self
                    .format
                    .context("pending PCM has no negotiated format")?;
                let bytes_per_second = u64::from(format.sample_rate)
                    * u64::from(format.channels)
                    * u64::from(format.bits_per_sample)
                    / 8;
                let period =
                    Duration::from_nanos(bytes.saturating_mul(1_000_000_000) / bytes_per_second);
                self.next_pcm_completion = Some(now + period.min(Duration::from_millis(8)));
                break;
            }
        }
        Ok(())
    }

    fn report_sink(&mut self) -> Result<()> {
        let receipt = self.sink.flush()?;
        if receipt.bytes > self.reported_bytes {
            eprintln!(
                "LIMEN_AUDIO_SINK_OK bytes={} fnv1a64={:016x} peak={}",
                receipt.bytes, receipt.fnv1a64, self.peak_since_report
            );
            self.peak_since_report = 0;
            self.reported_bytes = receipt.bytes;
        }
        Ok(())
    }
}

fn query_response(request: &[u8], item_size: u32, item: &[u8]) -> Result<Vec<u8>> {
    if request.len() < 16
        || le_u32(request, 4)? != 0
        || le_u32(request, 8)? != 1
        || le_u32(request, 12)? != item_size
    {
        return Ok(status(S_BAD_MSG));
    }
    let mut response = status(S_OK);
    response.extend_from_slice(item);
    Ok(response)
}

fn pcm_info() -> Vec<u8> {
    let mut info = vec![0_u8; PCM_INFO_SIZE as usize];
    info[8..16].copy_from_slice(&(1_u64 << PCM_FORMAT_S16).to_le_bytes());
    info[16..24].copy_from_slice(&(1_u64 << PCM_RATE_48000).to_le_bytes());
    info[24] = 0;
    info[25] = 2;
    info[26] = 2;
    info
}

fn channel_map() -> Vec<u8> {
    let mut info = vec![0_u8; CHMAP_INFO_SIZE as usize];
    info[4] = 0;
    info[5] = 2;
    info[6] = 3;
    info[7] = 4;
    info
}

fn status(code: u32) -> Vec<u8> {
    code.to_le_bytes().to_vec()
}

fn pcm_status(code: u32, latency_bytes: u32) -> Vec<u8> {
    let mut response = Vec::with_capacity(8);
    response.extend_from_slice(&code.to_le_bytes());
    response.extend_from_slice(&latency_bytes.to_le_bytes());
    response
}

fn le_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let value = bytes
        .get(offset..offset + 4)
        .context("sound message is truncated")?;
    Ok(u32::from_le_bytes(
        value.try_into().expect("four-byte slice"),
    ))
}

fn read_config(config: &[u8], offset: u64, size: usize) -> Result<u64> {
    if !matches!(size, 1 | 2 | 4) || !offset.is_multiple_of(size as u64) {
        bail!("invalid virtio-snd config read: offset={offset:#x}, size={size}");
    }
    let start: usize = offset.try_into().context("sound config offset overflow")?;
    let bytes = config
        .get(start..start + size)
        .context("virtio-snd config read exceeds configuration")?;
    let mut value = [0_u8; 8];
    value[..size].copy_from_slice(bytes);
    Ok(u64::from_le_bytes(value))
}

/// Largest magnitude among interleaved signed 16-bit little-endian samples.
fn pcm_peak(pcm: &[u8]) -> u16 {
    pcm.as_chunks::<2>()
        .0
        .iter()
        .map(|sample| i16::from_le_bytes(*sample).unsigned_abs())
        .max()
        .unwrap_or(0)
}

fn read_readable(memory: &impl GuestAddressSpace, chain: &DescriptorChain) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for descriptor in chain.descriptors.iter().filter(|item| !item.writable) {
        let length: usize = descriptor.length.try_into()?;
        let total = bytes
            .len()
            .checked_add(length)
            .context("sound request length overflow")?;
        if total > MAX_PCM_MESSAGE {
            bail!("virtio-snd request exceeds maximum size");
        }
        let start = bytes.len();
        bytes.resize(total, 0);
        memory.read(descriptor.address, &mut bytes[start..])?;
    }
    Ok(bytes)
}

fn write_writable(
    memory: &mut impl GuestAddressSpace,
    chain: &DescriptorChain,
    bytes: &[u8],
) -> Result<()> {
    let descriptors = chain
        .descriptors
        .iter()
        .filter(|item| item.writable)
        .collect::<Vec<&Descriptor>>();
    let capacity = descriptors.iter().try_fold(0_usize, |total, descriptor| {
        total
            .checked_add(usize::try_from(descriptor.length)?)
            .context("sound response length overflow")
    })?;
    if capacity < bytes.len() {
        bail!("virtio-snd response buffer is too small");
    }
    let mut written = 0;
    for descriptor in descriptors {
        if written == bytes.len() {
            break;
        }
        let count = usize::try_from(descriptor.length)?.min(bytes.len() - written);
        memory.write(descriptor.address, &bytes[written..written + count])?;
        written += count;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct PcmMemory(Vec<u8>, Vec<u64>);

    struct DelayedSink {
        completed: std::sync::Arc<std::sync::atomic::AtomicU64>,
        bytes: u64,
    }

    impl AudioSink for DelayedSink {
        fn completed_bytes(&self) -> u64 {
            self.completed.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn write(&mut self, _format: AudioFormat, pcm: &[u8]) -> Result<()> {
            self.bytes += u64::try_from(pcm.len())?;
            Ok(())
        }
        fn flush(&mut self) -> Result<AudioReceipt> {
            Ok(AudioReceipt {
                bytes: self.bytes,
                fnv1a64: 0,
            })
        }
    }

    impl GuestAddressSpace for PcmMemory {
        fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()> {
            let start = usize::try_from(address).unwrap();
            bytes.copy_from_slice(&self.0[start..start + bytes.len()]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
            self.1.push(address);
            let start = usize::try_from(address).unwrap();
            self.0[start..start + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
    }

    fn pending_pcm() -> (SoundDevice, PcmMemory) {
        let mut device = SoundDevice::new(Box::<DeterministicAudioSink>::default());
        device.format = Some(AudioFormat {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
        });
        device.state = StreamState::Prepared;
        let queue = device.transport.queue_mut(TX_QUEUE).unwrap();
        queue.set_size(2).unwrap();
        queue.set_descriptor_low(0x100).unwrap();
        queue.set_driver_low(0x200).unwrap();
        queue.set_device_low(0x300).unwrap();
        queue.set_ready(1).unwrap();
        let mut memory = PcmMemory(vec![0; 0x1000], Vec::new());
        for (index, address, flags, next) in [(0_u64, 0x500_u64, 1_u16, 1_u16), (1, 0x600, 2, 0)] {
            let descriptor = [
                address.to_le_bytes().as_slice(),
                8_u32.to_le_bytes().as_slice(),
                flags.to_le_bytes().as_slice(),
                next.to_le_bytes().as_slice(),
            ]
            .concat();
            memory.write(0x100 + index * 16, &descriptor).unwrap();
        }
        memory.write(0x202, &1_u16.to_le_bytes()).unwrap();
        memory.write(0x504, &[1, 2, 3, 4]).unwrap();
        (device, memory)
    }

    #[test]
    fn release_returns_pending_periods_before_a_following_prepare() {
        let (mut device, mut memory) = pending_pcm();
        device.sink = Box::new(DelayedSink {
            completed: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            bytes: 0,
        });
        device.state = StreamState::Started;
        device.process_tx(&mut memory).unwrap();
        assert_eq!(device.pending_pcm.len(), 1);
        let queue = device.transport.queue_mut(CONTROL_QUEUE).unwrap();
        queue.set_size(4).unwrap();
        queue.set_descriptor_low(0x700).unwrap();
        queue.set_driver_low(0x800).unwrap();
        queue.set_device_low(0x900).unwrap();
        queue.set_ready(1).unwrap();
        for (index, address, length, flags, next) in [
            (0_u64, 0xa00_u64, 8_u32, 1_u16, 1_u16),
            (1, 0xa10, 4, 2, 0),
            (2, 0xa20, 8, 1, 3),
            (3, 0xa30, 4, 2, 0),
        ] {
            let descriptor = [
                address.to_le_bytes().as_slice(),
                length.to_le_bytes().as_slice(),
                flags.to_le_bytes().as_slice(),
                next.to_le_bytes().as_slice(),
            ]
            .concat();
            memory.write(0x700 + index * 16, &descriptor).unwrap();
        }
        memory.write(0xa00, &R_PCM_RELEASE.to_le_bytes()).unwrap();
        memory.write(0xa20, &R_PCM_PREPARE.to_le_bytes()).unwrap();
        memory.write(0x802, &2_u16.to_le_bytes()).unwrap();
        memory.write(0x804, &0_u16.to_le_bytes()).unwrap();
        memory.write(0x806, &2_u16.to_le_bytes()).unwrap();
        memory.1.clear();
        device.process_control(&mut memory).unwrap();
        assert_eq!(device.state, StreamState::Prepared);
        assert!(
            device.pending_pcm.is_empty(),
            "RELEASE left old periods for the next prepare"
        );
        assert_eq!(memory.0[0x302..0x304], 1_u16.to_le_bytes());
        assert_eq!(memory.0[0x902..0x904], 2_u16.to_le_bytes());
        let tx_reply = memory
            .1
            .iter()
            .position(|address| *address == 0x302)
            .unwrap();
        let release_reply = memory
            .1
            .iter()
            .position(|address| *address == 0x902)
            .unwrap();
        assert!(
            tx_reply < release_reply,
            "RELEASE was acknowledged before returning TX"
        );
    }

    #[test]
    fn prebuffered_pcm_waits_for_start_before_completing_a_period() {
        let (mut device, mut memory) = pending_pcm();
        device.process_tx(&mut memory).unwrap();
        assert_eq!(&memory.0[0x302..0x304], &[0, 0]);
        assert_eq!(device.sink.flush().unwrap().bytes, 0);
        device.state = StreamState::Started;
        device.process_tx(&mut memory).unwrap();
        device.service_pending_work(&mut memory).unwrap();
        assert_eq!(&memory.0[0x302..0x304], &[1, 0]);
        assert_eq!(&memory.0[0x600..0x608], pcm_status(S_OK, 0));
        assert_eq!(device.sink.flush().unwrap().bytes, 4);
    }

    #[test]
    fn release_completes_pending_pcm_without_playing_it() {
        let (mut device, mut memory) = pending_pcm();
        device.state = StreamState::Released;
        device.process_tx(&mut memory).unwrap();
        assert_eq!(&memory.0[0x302..0x304], &[1, 0]);
        assert_eq!(&memory.0[0x600..0x608], pcm_status(S_OK, 0));
        assert_eq!(device.sink.flush().unwrap().bytes, 0);
    }

    #[test]
    fn a_host_completion_batch_cannot_publish_a_whole_ring_in_one_wakeup() {
        let (mut device, mut memory) = pending_pcm();
        let queue = device.transport.queue_mut(TX_QUEUE).unwrap();
        queue.set_ready(0).unwrap();
        queue.set_size(4).unwrap();
        queue.set_ready(1).unwrap();
        for (index, address, flags, next) in [(2_u64, 0x700_u64, 1_u16, 3_u16), (3, 0x800, 2, 0)] {
            let descriptor = [
                address.to_le_bytes().as_slice(),
                8_u32.to_le_bytes().as_slice(),
                flags.to_le_bytes().as_slice(),
                next.to_le_bytes().as_slice(),
            ]
            .concat();
            memory.write(0x100 + index * 16, &descriptor).unwrap();
        }
        memory.write(0x202, &2_u16.to_le_bytes()).unwrap();
        memory.write(0x206, &2_u16.to_le_bytes()).unwrap();
        device.state = StreamState::Started;
        device.process_tx(&mut memory).unwrap();
        let now = Instant::now();
        device.service_pending_work_at(&mut memory, now).unwrap();
        assert_eq!(&memory.0[0x302..0x304], &[1, 0]);
        // An IRQ acknowledgement can poll again immediately. It must not
        // publish the rest before Linux's deferred period work observes it.
        device.service_pending_work_at(&mut memory, now).unwrap();
        assert_eq!(&memory.0[0x302..0x304], &[1, 0]);
        device
            .service_pending_work_at(&mut memory, now + Duration::from_millis(8))
            .unwrap();
        assert_eq!(&memory.0[0x302..0x304], &[2, 0]);
    }

    #[test]
    fn enqueued_pcm_waits_for_host_completion_and_release_drains_it() {
        for release in [false, true] {
            let (mut device, mut memory) = pending_pcm();
            let completed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            device.sink = Box::new(DelayedSink {
                completed: completed.clone(),
                bytes: 0,
            });
            device.state = StreamState::Started;
            device.process_tx(&mut memory).unwrap();
            device.service_pending_work(&mut memory).unwrap();
            assert_eq!(&memory.0[0x302..0x304], &[0, 0]);
            assert_eq!(device.sink.flush().unwrap().bytes, 4);
            if release {
                device.state = StreamState::Released;
            } else {
                completed.store(4, std::sync::atomic::Ordering::SeqCst);
            }
            device.service_pending_work(&mut memory).unwrap();
            assert_eq!(&memory.0[0x302..0x304], &[1, 0]);
            assert!(device.pending_pcm.is_empty());
        }
    }

    #[test]
    fn released_stream_can_prepare_again_with_negotiated_parameters() {
        let mut device = SoundDevice::new(Box::<DeterministicAudioSink>::default());
        let control = |code: u32| [code.to_le_bytes(), 0_u32.to_le_bytes()].concat();
        assert_eq!(
            device.control_response(&control(R_PCM_PREPARE)).unwrap(),
            status(S_BAD_MSG)
        );
        let mut params = vec![0_u8; 24];
        params[..4].copy_from_slice(&R_PCM_SET_PARAMS.to_le_bytes());
        params[20..23].copy_from_slice(&[2, PCM_FORMAT_S16, PCM_RATE_48000]);
        assert_eq!(device.control_response(&params).unwrap(), status(S_OK));
        for code in [
            R_PCM_PREPARE,
            R_PCM_START,
            R_PCM_STOP,
            R_PCM_RELEASE,
            R_PCM_PREPARE,
            R_PCM_START,
        ] {
            assert_eq!(
                device.control_response(&control(code)).unwrap(),
                status(S_OK)
            );
        }
    }

    #[test]
    fn advertises_stereo_s16_at_48khz() {
        let info = pcm_info();
        assert_eq!(u64::from_le_bytes(info[8..16].try_into().unwrap()), 1 << 5);
        assert_eq!(u64::from_le_bytes(info[16..24].try_into().unwrap()), 1 << 7);
        assert_eq!(&info[24..27], &[0, 2, 2]);
    }

    #[test]
    fn pcm_peak_reports_largest_signed_sample_magnitude() {
        assert_eq!(pcm_peak(&[]), 0);
        assert_eq!(pcm_peak(&[0, 0, 0, 0]), 0);
        let pcm = [100_i16, -2000, 1500, i16::MIN]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect::<Vec<_>>();
        assert_eq!(pcm_peak(&pcm[..6]), 2000);
        assert_eq!(pcm_peak(&pcm), 32768);
    }

    #[test]
    fn deterministic_sink_receipt_is_stable() {
        let mut sink = DeterministicAudioSink::default();
        let format = AudioFormat {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
        };
        sink.write(format, &[0, 1, 2, 3]).unwrap();
        assert_eq!(
            sink.flush().unwrap(),
            AudioReceipt {
                bytes: 4,
                fnv1a64: 0x4475_327f_98e0_5411,
            }
        );
    }
}
