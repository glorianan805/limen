use std::{
    fs::{File, OpenOptions},
    os::unix::fs::FileExt,
    path::Path,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use super::{Descriptor, DescriptorChain, GuestAddressSpace, MmioAction, MmioTransport};

const DEVICE_ID: u32 = 2;
const QUEUE_SIZE: u16 = 256;
// Without SEG_MAX Linux sends one segment per request, which cuts every read
// or write of scattered pages into 4 KiB requests. A chain also carries the
// header and the status byte.
const VIRTIO_BLK_F_SEG_MAX: u64 = 1 << 2;
const SEGMENT_LIMIT: u32 = QUEUE_SIZE as u32 - 2;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const VIRTIO_BLK_F_DISCARD: u64 = 1 << 13;
const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;
const VIRTIO_BLK_T_DISCARD: u32 = 11;
const VIRTIO_BLK_S_OK: u8 = 0;
const VIRTIO_BLK_S_IOERR: u8 = 1;
const VIRTIO_BLK_S_UNSUPP: u8 = 2;
const SECTOR_SIZE: u64 = 512;
const SECTOR_SIZE_USIZE: usize = 512;
const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
const QUEUE_SERVICE_BUDGET: usize = 16;
const QUEUE_SERVICE_TIME: Duration = Duration::from_millis(1);
// Discard frees whole APFS blocks in the disk file; Linux trims in these
// units and ranges, and the device punches holes only for whole blocks.
const DISCARD_ALIGNMENT_SECTORS: u32 = 8;
const MAX_DISCARD_SECTORS: u32 = 1 << 22;
const MAX_DISCARD_SEGMENTS: u32 = 16;
const DISCARD_SEGMENT_BYTES: usize = 16;

pub(crate) struct BlockDevice {
    file: File,
    capacity_bytes: u64,
    transport: MmioTransport,
    // Keep the descriptor and a snapshot of the payload. Never publish a used
    // entry or status byte until a storage-full operation has actually finished.
    pending: Option<PendingRequest>,
    // A flush running on the worker. The queue waits for it, as it did when
    // the flush ran inline; the other devices no longer do.
    flushing: Option<PendingRequest>,
    flush_worker: Option<FlushWorker>,
    queue_service_pending: bool,
    last_space_check: Option<Instant>,
    last_report: Option<limen_core::DiskSpaceReport>,
    // Bytes Linux may still write before the Mac's free space reaches
    // `DISK_SPACE_RESERVE_BYTES`, sampled at most once a second and spent by
    // each write in between, so a burst can't overshoot the reserve.
    write_budget: Option<(Instant, u64)>,
    #[cfg(test)]
    io_faults: std::collections::VecDeque<i32>,
    #[cfg(test)]
    available_override: Option<u64>,
}

struct PendingRequest {
    chain: DescriptorChain,
    request: Vec<u8>,
    first_writable: usize,
}

impl PendingRequest {
    fn request_type(&self) -> u32 {
        u32::from_le_bytes(self.request[0..4].try_into().unwrap())
    }

    fn sector(&self) -> u64 {
        u64::from_le_bytes(self.request[8..16].try_into().unwrap())
    }
}

/// Runs `F_FULLFSYNC` off the device loop. A guest flush takes about 8 ms on
/// an Apple SSD, and while it ran inline no device made progress: graphics,
/// input and audio all waited behind every journal commit.
struct FlushWorker {
    requests: Option<Sender<()>>,
    results: Receiver<std::io::Result<()>>,
    thread: Option<JoinHandle<()>>,
}

impl FlushWorker {
    fn spawn(file: File, wake: Box<dyn Fn() + Send>) -> Result<Self> {
        let (requests, jobs) = mpsc::channel::<()>();
        let (finished, results) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("limen-disk-flush".into())
            .spawn(move || {
                while jobs.recv().is_ok() {
                    if finished.send(file.sync_data()).is_err() {
                        break;
                    }
                    wake();
                }
            })
            .context("could not start the disk flush worker")?;
        Ok(Self {
            requests: Some(requests),
            results,
            thread: Some(thread),
        })
    }

    fn start(&self) -> Result<()> {
        self.requests
            .as_ref()
            .expect("worker accepts requests until it is dropped")
            .send(())
            .map_err(|_| anyhow::anyhow!("the disk flush worker stopped"))
    }

    fn poll(&self) -> Result<Option<std::io::Result<()>>> {
        match self.results.try_recv() {
            Ok(result) => Ok(Some(result)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => bail!("the disk flush worker stopped"),
        }
    }

    fn wait(&self) -> Result<std::io::Result<()>> {
        self.results
            .recv()
            .map_err(|_| anyhow::anyhow!("the disk flush worker stopped"))
    }
}

impl Drop for FlushWorker {
    fn drop(&mut self) {
        self.requests = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl BlockDevice {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("could not open virtio block image {}", path.display()))?;
        let capacity_bytes = file.metadata()?.len();
        if capacity_bytes == 0 || !capacity_bytes.is_multiple_of(SECTOR_SIZE) {
            bail!("virtio block image must be a non-empty multiple of 512 bytes");
        }
        Ok(Self {
            file,
            capacity_bytes,
            pending: None,
            flushing: None,
            flush_worker: None,
            queue_service_pending: false,
            last_space_check: None,
            last_report: None,
            write_budget: None,
            #[cfg(test)]
            io_faults: std::collections::VecDeque::new(),
            #[cfg(test)]
            available_override: None,
            transport: MmioTransport::new(
                DEVICE_ID,
                VIRTIO_BLK_F_SEG_MAX | VIRTIO_BLK_F_FLUSH | VIRTIO_BLK_F_DISCARD,
                &[QUEUE_SIZE],
            ),
        })
    }

    /// Run guest flushes on a worker thread. `wake` is called from that
    /// thread when one finishes, so the device loop can publish it.
    pub(crate) fn flush_in_background(&mut self, wake: Box<dyn Fn() + Send>) -> Result<()> {
        let file = self
            .file
            .try_clone()
            .context("could not share the disk image with the flush worker")?;
        self.flush_worker = Some(FlushWorker::spawn(file, wake)?);
        Ok(())
    }

    pub(crate) fn read(&self, offset: u64, size: usize) -> Result<u64> {
        if offset < 0x100 {
            return Ok(u64::from(self.transport.read(offset, size)?));
        }
        read_config(&self.config(), offset - 0x100, size)
    }

    /// `struct virtio_blk_config` up to the discard fields; the fields
    /// between them belong to features this device doesn't offer.
    fn config(&self) -> [u8; 48] {
        let mut config = [0_u8; 48];
        config[0..8].copy_from_slice(&self.capacity_sectors().to_le_bytes());
        config[12..16].copy_from_slice(&SEGMENT_LIMIT.to_le_bytes());
        config[36..40].copy_from_slice(&MAX_DISCARD_SECTORS.to_le_bytes());
        config[40..44].copy_from_slice(&MAX_DISCARD_SEGMENTS.to_le_bytes());
        config[44..48].copy_from_slice(&DISCARD_ALIGNMENT_SECTORS.to_le_bytes());
        config
    }

    pub(crate) fn write(
        &mut self,
        offset: u64,
        size: usize,
        value: u64,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if offset >= 0x100 {
            bail!("virtio block configuration is read-only");
        }
        let value: u32 = value
            .try_into()
            .map_err(|_| anyhow::anyhow!("virtio-mmio control write does not fit u32"))?;
        match self.transport.write(offset, size, value)? {
            MmioAction::None => {}
            // A driver reset explicitly cancels its outstanding descriptors.
            // Ordinary storage-full recovery never resets the device.
            MmioAction::Reset => {
                // Let a running flush finish so it cannot outlive the reset.
                if self.flushing.take().is_some()
                    && let Some(worker) = &self.flush_worker
                {
                    let _ = worker.wait()?;
                }
                self.pending = None;
                self.queue_service_pending = false;
            }
            MmioAction::Notify(queue_index) => self.process_queue(queue_index, memory)?,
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

    pub(crate) fn storage_paused(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn has_pending_work(&self) -> bool {
        self.queue_service_pending && self.pending.is_none() && self.flushing.is_none()
    }

    pub(crate) fn service_pending_work(
        &mut self,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        self.finish_flush(memory)?;
        if self.has_pending_work() {
            self.process_queue(0, memory)?;
        }
        Ok(())
    }

    /// Publish a flush the worker has finished, then take up the queue again.
    fn finish_flush(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        if self.flushing.is_none() {
            return Ok(());
        }
        let worker = self
            .flush_worker
            .as_ref()
            .expect("a flush is only handed to an existing worker");
        let Some(result) = worker.poll()? else {
            return Ok(());
        };
        let pending = self.flushing.take().expect("checked running flush");
        let result = result
            .context("could not flush virtio block image")
            .map(|()| 0);
        let outcome = self.finish_request(memory, &pending, result)?;
        if self.publish_or_hold(memory, pending, outcome, 0)? {
            self.process_queue(0, memory)?;
        }
        Ok(())
    }

    fn capacity_sectors(&self) -> u64 {
        self.capacity_bytes / SECTOR_SIZE
    }

    fn process_queue(
        &mut self,
        queue_index: u16,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if self.flushing.is_some() {
            // Descriptors that arrive during a flush are taken up when it ends.
            self.queue_service_pending = true;
            return Ok(());
        }
        self.queue_service_pending = false;
        if self.pending.is_some() {
            return Ok(());
        }
        let started = Instant::now();
        for _ in 0..QUEUE_SERVICE_BUDGET {
            let chain = self
                .transport
                .queue_mut(queue_index)?
                .pop_available(memory)?;
            let Some(chain) = chain else {
                return Ok(());
            };
            let pending = prepare_request(memory, chain)?;
            if pending.request_type() == VIRTIO_BLK_T_FLUSH
                && let Some(worker) = &self.flush_worker
            {
                worker.start()?;
                self.flushing = Some(pending);
                self.queue_service_pending = true;
                return Ok(());
            }
            if !self.execute_or_hold(memory, pending, queue_index)? {
                return Ok(());
            }
            if started.elapsed() >= QUEUE_SERVICE_TIME {
                break;
            }
        }
        // No new guest notification is needed for the remaining descriptors.
        self.queue_service_pending = true;
        Ok(())
    }

    fn execute_or_hold(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        pending: PendingRequest,
        queue_index: u16,
    ) -> Result<bool> {
        let outcome = self.process_request(memory, &pending)?;
        self.publish_or_hold(memory, pending, outcome, queue_index)
    }

    /// Publish a finished request, or keep one the Mac had no space for.
    fn publish_or_hold(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        pending: PendingRequest,
        outcome: Option<u32>,
        queue_index: u16,
    ) -> Result<bool> {
        if let Some(written) = outcome {
            let notify = self.transport.queue_mut(queue_index)?.add_used(
                memory,
                pending.chain.head,
                written,
            )?;
            if notify {
                self.transport.raise_used_interrupt();
            }
            Ok(true)
        } else {
            self.pending = Some(pending);
            self.report_space(true);
            Ok(false)
        }
    }

    /// Sample the *open disk's volume*, including headless runs. Retry the held
    /// request before consuming any newer request, preserving flush ordering.
    pub(crate) fn service_storage(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        resume: bool,
    ) -> Result<()> {
        let now = Instant::now();
        if !resume
            && self
                .last_space_check
                .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return Ok(());
        }
        self.last_space_check = Some(now);
        let available = self.host_available_bytes();
        if self.pending.is_some()
            && (resume
                || available.is_some_and(|bytes| bytes >= limen_core::DISK_SPACE_RETRY_BYTES))
        {
            let pending = self.pending.take().expect("checked held request");
            if self.execute_or_hold(memory, pending, 0)? {
                eprintln!("virtio block storage resumed; held request completed");
                self.process_queue(0, memory)?;
            }
        }
        self.report_space(false);
        Ok(())
    }

    fn report_space(&mut self, force: bool) {
        let report = limen_core::DiskSpaceReport {
            available_bytes: self.host_available_bytes(),
            paused: self.pending.is_some(),
        };
        // Report transitions immediately, plus changes in free MiB below the
        // warning threshold. Avoid flooding logs when the Mac has ample space.
        let changed = self.last_report.is_none_or(|last| {
            last.paused != report.paused
                || last.notice().is_some() != report.notice().is_some()
                || (report.notice().is_some()
                    && last.available_bytes.map(|b| b >> 20)
                        != report.available_bytes.map(|b| b >> 20))
        });
        if changed || (force && self.last_report.is_none_or(|last| !last.paused)) {
            eprintln!(
                "{}{}",
                limen_core::DISK_SPACE_PREFIX,
                serde_json::to_string(&report).expect("disk space report serializes")
            );
            if let Some(notice) = report.notice() {
                eprintln!("{notice}");
            }
            self.last_report = Some(report);
        }
    }

    fn process_request(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        pending: &PendingRequest,
    ) -> Result<Option<u32>> {
        let writable = &pending.chain.descriptors[pending.first_writable..];
        let request = &pending.request;
        let request_type = pending.request_type();
        let sector = pending.sector();
        let writable_bytes = descriptor_bytes(writable)?;
        if writable_bytes == 0 {
            bail!("virtio block request has no writable status byte");
        }

        #[cfg(test)]
        let fault = self.io_faults.pop_front().filter(|errno| *errno != 0);
        #[cfg(not(test))]
        let fault: Option<i32> = None;
        let result = if let Some(errno) = fault {
            Err(std::io::Error::from_raw_os_error(errno).into())
        } else {
            match request_type {
                VIRTIO_BLK_T_IN => {
                    let data_bytes = writable_bytes - 1;
                    self.read_request(memory, writable, sector, data_bytes)
                }
                VIRTIO_BLK_T_OUT => self.write_request(sector, &request[16..]),
                VIRTIO_BLK_T_FLUSH => self
                    .file
                    .sync_data()
                    .context("could not flush virtio block image")
                    .map(|()| 0),
                VIRTIO_BLK_T_DISCARD => self.discard_request(&request[16..]),
                _ => {
                    write_status(memory, writable, VIRTIO_BLK_S_UNSUPP)?;
                    return Ok(Some(1));
                }
            }
        };
        self.finish_request(memory, pending, result)
    }

    /// Write the status byte for `result`. `None` means the Mac is out of
    /// space and the request must be held without any guest-visible result.
    fn finish_request(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        pending: &PendingRequest,
        result: Result<usize>,
    ) -> Result<Option<u32>> {
        let writable = &pending.chain.descriptors[pending.first_writable..];
        let (request_type, sector) = (pending.request_type(), pending.sector());
        match result {
            Ok(data_written) => {
                write_status(memory, writable, VIRTIO_BLK_S_OK)?;
                Ok(Some(
                    u32::try_from(data_written + 1)
                        .context("virtio block used length exceeds u32")?,
                ))
            }
            Err(error) if storage_full(&error) => {
                if self.last_report.is_none_or(|report| !report.paused) {
                    eprintln!(
                        "virtio block holding request type {request_type}, sector {sector}: {error:#}"
                    );
                }
                Ok(None)
            }
            Err(error) => {
                eprintln!("virtio block request failed: {error:#}");
                write_status(memory, writable, VIRTIO_BLK_S_IOERR)?;
                Ok(Some(1))
            }
        }
    }

    fn read_request(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        writable: &[Descriptor],
        sector: u64,
        data_bytes: usize,
    ) -> Result<usize> {
        validate_data_length(data_bytes)?;
        let offset = self.disk_offset(sector, data_bytes)?;
        let mut data = vec![0_u8; data_bytes];
        self.file.read_exact_at(&mut data, offset)?;
        write_descriptor_prefix(memory, writable, &data)?;
        Ok(data_bytes)
    }

    fn write_request(&mut self, sector: u64, data: &[u8]) -> Result<usize> {
        validate_data_length(data.len())?;
        let offset = self.disk_offset(sector, data.len())?;
        if !self.spend_write_budget(data.len() as u64) {
            // Held like a host ENOSPC, before the Mac itself runs out.
            return Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
                .context("keeping the Mac's free-space reserve");
        }
        self.file.write_all_at(data, offset)?;
        Ok(0)
    }

    /// Whether a write of `bytes` leaves the Mac at least
    /// `DISK_SPACE_RESERVE_BYTES` free. Overwrites of allocated blocks are
    /// counted too: the check is conservative and costs no extra syscall.
    fn spend_write_budget(&mut self, bytes: u64) -> bool {
        let now = Instant::now();
        let (sampled, left) = match self.write_budget {
            Some((sampled, left))
                if left >= bytes && now.duration_since(sampled) < Duration::from_secs(1) =>
            {
                (sampled, left)
            }
            _ => match self.host_available_bytes() {
                Some(available) => (
                    now,
                    available.saturating_sub(limen_core::DISK_SPACE_RESERVE_BYTES),
                ),
                None => return true,
            },
        };
        self.write_budget = left
            .checked_sub(bytes)
            .map(|remaining| (sampled, remaining));
        self.write_budget.is_some()
    }

    fn host_available_bytes(&self) -> Option<u64> {
        #[cfg(test)]
        if let Some(bytes) = self.available_override {
            return Some(bytes);
        }
        volume_available_bytes(&self.file)
    }

    /// Return the space of discarded ranges to the Mac by punching holes in
    /// the sparse disk file. Reads of a hole return zeros.
    fn discard_request(&mut self, segments: &[u8]) -> Result<usize> {
        for (start, length) in discard_ranges(segments, self.capacity_bytes)? {
            punch_hole(&self.file, start, length)?;
        }
        Ok(0)
    }

    fn disk_offset(&self, sector: u64, bytes: usize) -> Result<u64> {
        let offset = sector
            .checked_mul(SECTOR_SIZE)
            .context("virtio block sector offset overflows")?;
        let end = offset
            .checked_add(bytes as u64)
            .context("virtio block request range overflows")?;
        if end > self.capacity_bytes {
            bail!(
                "virtio block request ends at {end}, beyond capacity {}",
                self.capacity_bytes
            );
        }
        Ok(offset)
    }
}

fn prepare_request(
    memory: &impl GuestAddressSpace,
    chain: DescriptorChain,
) -> Result<PendingRequest> {
    let first_writable = chain
        .descriptors
        .iter()
        .position(|d| d.writable)
        .context("virtio block request has no writable status byte")?;
    let request = read_descriptors(memory, &chain.descriptors[..first_writable])?;
    if request.len() < 16 {
        bail!("virtio block request header is shorter than 16 bytes");
    }
    Ok(PendingRequest {
        chain,
        request,
        first_writable,
    })
}

fn storage_full(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|e| e.downcast_ref::<std::io::Error>())
        .any(|e| {
            matches!(
                e.kind(),
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
            )
        })
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn volume_available_bytes(file: &File) -> Option<u64> {
    use std::os::fd::AsRawFd;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: fstatvfs initializes the supplied structure on success. The
    // open file pins the volume, so renamed paths cannot select another disk.
    if unsafe { libc::fstatvfs(file.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: successful fstatvfs initialized stats.
    let stats = unsafe { stats.assume_init() };
    u64::from(stats.f_bavail).checked_mul(stats.f_frsize)
}

#[cfg(not(target_os = "macos"))]
fn volume_available_bytes(_file: &File) -> Option<u64> {
    None
}

/// Byte ranges to free for a discard request: each segment is
/// `{le64 sector; le32 num_sectors; le32 flags}`, trimmed inward to whole
/// 4 KiB blocks. Rejects out-of-range segments and unknown flags.
fn discard_ranges(segments: &[u8], capacity_bytes: u64) -> Result<Vec<(u64, u64)>> {
    if segments.is_empty()
        || !segments.len().is_multiple_of(DISCARD_SEGMENT_BYTES)
        || segments.len() / DISCARD_SEGMENT_BYTES > MAX_DISCARD_SEGMENTS as usize
    {
        bail!(
            "virtio block discard has {} bytes of segments",
            segments.len()
        );
    }
    let block = u64::from(DISCARD_ALIGNMENT_SECTORS) * SECTOR_SIZE;
    let mut ranges = Vec::new();
    for segment in segments.as_chunks::<DISCARD_SEGMENT_BYTES>().0 {
        let sector = u64::from_le_bytes(segment[0..8].try_into().unwrap());
        let sectors = u32::from_le_bytes(segment[8..12].try_into().unwrap());
        let flags = u32::from_le_bytes(segment[12..16].try_into().unwrap());
        if flags != 0 || sectors > MAX_DISCARD_SECTORS {
            bail!("virtio block discard segment has flags {flags:#x}, {sectors} sectors");
        }
        let start = sector
            .checked_mul(SECTOR_SIZE)
            .context("virtio block discard offset overflows")?;
        let end = start
            .checked_add(u64::from(sectors) * SECTOR_SIZE)
            .context("virtio block discard range overflows")?;
        if end > capacity_bytes {
            bail!("virtio block discard ends at {end}, beyond capacity {capacity_bytes}");
        }
        let (start, end) = (start.next_multiple_of(block), end / block * block);
        if end > start {
            ranges.push((start, end - start));
        }
    }
    Ok(ranges)
}

// macOS exposes hole punching only through fcntl(F_PUNCHHOLE).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn punch_hole(file: &File, offset: u64, length: u64) -> Result<()> {
    use std::os::fd::AsRawFd;
    let argument = libc::fpunchhole_t {
        fp_flags: 0,
        reserved: 0,
        fp_offset: libc::off_t::try_from(offset)?,
        fp_length: libc::off_t::try_from(length)?,
    };
    // SAFETY: the descriptor is open for writing and `argument` outlives the
    // call; F_PUNCHHOLE only reads it.
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &argument) };
    if result == -1 {
        return Err(std::io::Error::last_os_error())
            .context("could not free discarded virtio block space");
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn punch_hole(_file: &File, _offset: u64, _length: u64) -> Result<()> {
    Ok(())
}

fn read_config(config: &[u8], offset: u64, size: usize) -> Result<u64> {
    if !matches!(size, 1 | 2 | 4) || !offset.is_multiple_of(size as u64) {
        bail!("invalid virtio block config access: offset={offset:#x}, size={size}");
    }
    let start: usize = offset
        .try_into()
        .context("config offset does not fit usize")?;
    let end = start.checked_add(size).context("config range overflows")?;
    if end > config.len() {
        bail!("virtio block config read exceeds the device configuration");
    }
    let mut value = [0_u8; 8];
    value[..size].copy_from_slice(&config[start..end]);
    Ok(u64::from_le_bytes(value))
}

fn descriptor_bytes(descriptors: &[Descriptor]) -> Result<usize> {
    descriptors.iter().try_fold(0_usize, |total, descriptor| {
        let length: usize = descriptor.length.try_into()?;
        let total = total
            .checked_add(length)
            .context("descriptor length overflow")?;
        if total > MAX_REQUEST_BYTES {
            bail!("virtio block request exceeds {MAX_REQUEST_BYTES} bytes");
        }
        Ok(total)
    })
}

fn read_descriptors(
    memory: &impl GuestAddressSpace,
    descriptors: &[Descriptor],
) -> Result<Vec<u8>> {
    let total = descriptor_bytes(descriptors)?;
    let mut result = Vec::with_capacity(total);
    for descriptor in descriptors {
        let length: usize = descriptor.length.try_into()?;
        let start = result.len();
        result.resize(start + length, 0);
        memory.read(descriptor.address, &mut result[start..])?;
    }
    Ok(result)
}

fn write_descriptor_prefix(
    memory: &mut impl GuestAddressSpace,
    descriptors: &[Descriptor],
    bytes: &[u8],
) -> Result<()> {
    let mut consumed = 0;
    for descriptor in descriptors {
        if consumed == bytes.len() {
            break;
        }
        let length: usize = descriptor.length.try_into()?;
        let count = length.min(bytes.len() - consumed);
        memory.write(descriptor.address, &bytes[consumed..consumed + count])?;
        consumed += count;
    }
    if consumed != bytes.len() {
        bail!("virtio descriptor chain is too short for block response");
    }
    Ok(())
}

fn write_status(
    memory: &mut impl GuestAddressSpace,
    writable: &[Descriptor],
    status: u8,
) -> Result<()> {
    let last = writable
        .last()
        .context("virtio block request has no status descriptor")?;
    if last.length == 0 {
        bail!("virtio block status descriptor is empty");
    }
    let address = last
        .address
        .checked_add(u64::from(last.length) - 1)
        .context("virtio block status address overflows")?;
    memory.write(address, &[status])
}

fn validate_data_length(bytes: usize) -> Result<()> {
    if bytes > MAX_REQUEST_BYTES || !bytes.is_multiple_of(SECTOR_SIZE_USIZE) {
        bail!("virtio block data length {bytes} is not a supported sector multiple");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom, Write};

    use super::*;

    struct Memory(Vec<u8>);

    impl GuestAddressSpace for Memory {
        fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()> {
            let start = usize::try_from(address)?;
            bytes.copy_from_slice(&self.0[start..start + bytes.len()]);
            Ok(())
        }
        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
            let start = usize::try_from(address)?;
            self.0[start..start + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
    }

    fn fixture(path: &Path, kind: u32) -> (BlockDevice, Memory) {
        File::create(path).unwrap().set_len(32 << 20).unwrap();
        let mut device = BlockDevice::open(path).unwrap();
        let queue = device.transport.queue_mut(0).unwrap();
        queue.set_size(8).unwrap();
        queue.set_descriptor_low(0x1000).unwrap();
        queue.set_driver_low(0x2000).unwrap();
        queue.set_device_low(0x3000).unwrap();
        queue.set_ready(1).unwrap();
        let mut memory = Memory(vec![0; 0x10000]);
        for (index, address, length, flags, next) in [
            (
                0_u64,
                0x4000_u64,
                if kind == VIRTIO_BLK_T_OUT {
                    528_u32
                } else {
                    16
                },
                1_u16,
                1_u16,
            ),
            (1, 0x5000, 1, 2, 0),
        ] {
            let mut descriptor = address.to_le_bytes().to_vec();
            descriptor.extend(length.to_le_bytes());
            descriptor.extend(flags.to_le_bytes());
            descriptor.extend(next.to_le_bytes());
            memory.write(0x1000 + index * 16, &descriptor).unwrap();
        }
        memory.write(0x4000, &kind.to_le_bytes()).unwrap();
        memory.write(0x4010, &[0xa5; 512]).unwrap();
        memory.write(0x5000, &[0xff]).unwrap();
        memory.write(0x2002, &1_u16.to_le_bytes()).unwrap();
        (device, memory)
    }

    #[test]
    fn storage_batches_yield_and_resume_without_another_notification() {
        let dir = tempfile::tempdir().unwrap();
        let (mut device, mut memory) = fixture(&dir.path().join("disk"), 99);
        let count = QUEUE_SERVICE_BUDGET + 3;
        let queue = device.transport.queue_mut(0).unwrap();
        queue.set_ready(0).unwrap();
        queue.set_size(64).unwrap();
        queue.set_ready(1).unwrap();
        for i in 0..count {
            let request = 0x4000 + u64::try_from(i).unwrap() * 32;
            for (part, address, length, flags, next) in [
                (0, request, 16_u32, 1_u16, u16::try_from(2 * i + 1).unwrap()),
                (1, request + 16, 1_u32, 2_u16, 0_u16),
            ] {
                let mut descriptor = address.to_le_bytes().to_vec();
                descriptor.extend(length.to_le_bytes());
                descriptor.extend(flags.to_le_bytes());
                descriptor.extend(next.to_le_bytes());
                memory
                    .write(
                        0x1000 + u64::try_from(2 * i + part).unwrap() * 16,
                        &descriptor,
                    )
                    .unwrap();
            }
            memory.write(request, &99_u32.to_le_bytes()).unwrap();
            memory.write(request + 16, &[0xff]).unwrap();
            memory
                .write(
                    0x2004 + u64::try_from(i).unwrap() * 2,
                    &u16::try_from(2 * i).unwrap().to_le_bytes(),
                )
                .unwrap();
        }
        memory
            .write(0x2002, &u16::try_from(count).unwrap().to_le_bytes())
            .unwrap();
        device.process_queue(0, &mut memory).unwrap();
        let used = usize::from(u16::from_le_bytes(
            memory.0[0x3002..0x3004].try_into().unwrap(),
        ));
        assert!((1..=QUEUE_SERVICE_BUDGET).contains(&used));
        assert!(used < count);
        assert!(device.has_pending_work());
        for _ in 0..=count {
            device.service_pending_work(&mut memory).unwrap();
            if !device.has_pending_work() {
                break;
            }
        }
        assert!(!device.has_pending_work());
        assert_eq!(
            usize::from(u16::from_le_bytes(
                memory.0[0x3002..0x3004].try_into().unwrap()
            )),
            count
        );
        for i in 0..count {
            assert_eq!(memory.0[0x4000 + i * 32 + 16], VIRTIO_BLK_S_UNSUPP);
            assert_eq!(
                u32::from_le_bytes(memory.0[0x3004 + i * 8..0x3008 + i * 8].try_into().unwrap()),
                u32::try_from(i * 2).unwrap()
            );
        }
    }

    #[test]
    fn writes_and_flushes_hold_status_and_used_ring_until_resume() {
        for kind in [VIRTIO_BLK_T_OUT, VIRTIO_BLK_T_FLUSH, VIRTIO_BLK_T_IN] {
            for errno in [libc::ENOSPC, libc::EDQUOT] {
                let dir = tempfile::tempdir().unwrap();
                let (mut device, mut memory) = fixture(&dir.path().join("disk"), kind);
                device.io_faults.extend([errno, errno]);
                device.process_queue(0, &mut memory).unwrap();
                assert!(device.pending.is_some());
                assert!(!device.has_pending_work());
                assert_eq!(memory.0[0x5000], 0xff);
                assert_eq!(&memory.0[0x3002..0x3004], &[0, 0]);
                assert!(!device.interrupt_asserted());
                // Notifications while stalled must neither consume another
                // descriptor nor overwrite the saved payload.
                memory.write(0x4010, &[0xbb; 512]).unwrap();
                device.process_queue(0, &mut memory).unwrap();
                device.service_storage(&mut memory, true).unwrap();
                assert!(device.pending.is_some());
                assert!(!device.has_pending_work());
                assert_eq!(memory.0[0x5000], 0xff);
                device.service_storage(&mut memory, true).unwrap();
                assert!(device.pending.is_none());
                assert_eq!(memory.0[0x5000], VIRTIO_BLK_S_OK);
                assert_eq!(&memory.0[0x3002..0x3004], &[1, 0]);
                assert!(device.interrupt_asserted());
                // A redundant Resume cannot complete it twice.
                device.service_storage(&mut memory, true).unwrap();
                assert_eq!(&memory.0[0x3002..0x3004], &[1, 0]);
                if kind == VIRTIO_BLK_T_OUT {
                    device.file.seek(SeekFrom::Start(0)).unwrap();
                    let mut data = [0; 512];
                    device.file.read_exact(&mut data).unwrap();
                    assert_eq!(data, [0xa5; 512]);
                }
            }
        }
    }

    #[test]
    fn unrelated_errors_are_still_reported_and_nested_full_errors_are_recognized() {
        let error =
            anyhow::Error::new(std::io::Error::from_raw_os_error(libc::EDQUOT)).context("flush");
        assert!(storage_full(&error));
        let dir = tempfile::tempdir().unwrap();
        let (mut device, mut memory) = fixture(&dir.path().join("disk"), VIRTIO_BLK_T_OUT);
        device.io_faults.push_back(libc::EIO);
        device.process_queue(0, &mut memory).unwrap();
        assert!(device.pending.is_none());
        assert_eq!(memory.0[0x5000], VIRTIO_BLK_S_IOERR);
        assert_eq!(&memory.0[0x3002..0x3004], &[1, 0]);
    }

    #[test]
    fn held_partial_write_is_replayed_before_the_next_flush() {
        let dir = tempfile::tempdir().unwrap();
        let (mut device, mut memory) = fixture(&dir.path().join("disk"), VIRTIO_BLK_T_OUT);
        // Emulate the prefix left by a short host write followed by ENOSPC.
        device.file.write_all(&[0xa5; 256]).unwrap();
        // Publish a second, flush request behind the write.
        for (index, address, length, flags, next) in [
            (2_u64, 0x6000_u64, 16_u32, 1_u16, 3_u16),
            (3, 0x7000, 1, 2, 0),
        ] {
            let mut descriptor = address.to_le_bytes().to_vec();
            descriptor.extend(length.to_le_bytes());
            descriptor.extend(flags.to_le_bytes());
            descriptor.extend(next.to_le_bytes());
            memory.write(0x1000 + index * 16, &descriptor).unwrap();
        }
        memory
            .write(0x6000, &VIRTIO_BLK_T_FLUSH.to_le_bytes())
            .unwrap();
        memory.write(0x7000, &[0xff]).unwrap();
        memory.write(0x2006, &2_u16.to_le_bytes()).unwrap();
        memory.write(0x2002, &2_u16.to_le_bytes()).unwrap();
        device.io_faults.push_back(libc::ENOSPC);
        device.process_queue(0, &mut memory).unwrap();
        assert_eq!(memory.0[0x7000], 0xff);
        assert_eq!(&memory.0[0x3002..0x3004], &[0, 0]);
        // Retry succeeds, then the flush stalls. Only the write is completed.
        device.io_faults.extend([0, libc::ENOSPC]);
        // Zero is a test sentinel for an actual successful host operation.
        device.service_storage(&mut memory, true).unwrap();
        assert_eq!(memory.0[0x5000], VIRTIO_BLK_S_OK);
        assert_eq!(memory.0[0x7000], 0xff);
        assert_eq!(&memory.0[0x3002..0x3004], &[1, 0]);
        device.service_storage(&mut memory, true).unwrap();
        assert_eq!(memory.0[0x7000], VIRTIO_BLK_S_OK);
        assert_eq!(&memory.0[0x3002..0x3004], &[2, 0]);
        device.file.seek(SeekFrom::Start(0)).unwrap();
        let mut data = [0; 512];
        device.file.read_exact(&mut data).unwrap();
        assert_eq!(data, [0xa5; 512]);
    }

    #[test]
    fn returning_host_space_automatically_retries_a_held_request() {
        let dir = tempfile::tempdir().unwrap();
        let (mut device, mut memory) = fixture(&dir.path().join("disk"), VIRTIO_BLK_T_OUT);
        assert!(
            volume_available_bytes(&device.file).unwrap() >= limen_core::DISK_SPACE_RETRY_BYTES
        );
        device.io_faults.push_back(libc::ENOSPC);
        device.process_queue(0, &mut memory).unwrap();
        device.service_storage(&mut memory, false).unwrap();
        assert!(device.pending.is_none());
        assert_eq!(memory.0[0x5000], VIRTIO_BLK_S_OK);
        assert_eq!(&memory.0[0x3002..0x3004], &[1, 0]);
    }

    #[test]
    fn writes_pause_before_the_mac_reaches_its_free_space_reserve() {
        let dir = tempfile::tempdir().unwrap();
        let (mut device, mut memory) = fixture(&dir.path().join("disk"), VIRTIO_BLK_T_OUT);
        // Room for less than the 512-byte write above the reserve.
        device.available_override = Some(limen_core::DISK_SPACE_RESERVE_BYTES + 100);
        device.process_queue(0, &mut memory).unwrap();
        assert!(device.storage_paused());
        assert_eq!(&memory.0[0x3002..0x3004], &[0, 0]);
        // Resume alone can't write into the reserve.
        device.service_storage(&mut memory, true).unwrap();
        assert!(device.storage_paused());
        // Freed space continues the write without Resume.
        device.available_override = Some(limen_core::DISK_SPACE_RETRY_BYTES);
        device.last_space_check = None; // skip the once-a-second sampling wait
        device.service_storage(&mut memory, false).unwrap();
        assert!(!device.storage_paused());
        assert_eq!(memory.0[0x5000], VIRTIO_BLK_S_OK);
        assert_eq!(&memory.0[0x3002..0x3004], &[1, 0]);
    }

    #[test]
    fn reads_capacity_as_little_endian_config_words() {
        let capacity = 0x0102_0304_0506_0708_u64.to_le_bytes();
        assert_eq!(read_config(&capacity, 0, 4).unwrap(), 0x0506_0708);
        assert_eq!(read_config(&capacity, 4, 4).unwrap(), 0x0102_0304);
    }

    #[test]
    fn rejects_non_sector_sized_data() {
        assert!(validate_data_length(513).is_err());
        assert!(validate_data_length(4096).is_ok());
    }

    fn segment(sector: u64, sectors: u32, flags: u32) -> Vec<u8> {
        let mut bytes = sector.to_le_bytes().to_vec();
        bytes.extend(sectors.to_le_bytes());
        bytes.extend(flags.to_le_bytes());
        bytes
    }

    #[test]
    fn discard_frees_only_whole_blocks_inside_the_disk() {
        let capacity = 1024 * 1024;
        // Sectors 1..17 cover bytes 512..8704: only block 4096..8192 is whole.
        assert_eq!(
            discard_ranges(&segment(1, 16, 0), capacity).unwrap(),
            [(4096, 4096)]
        );
        let mut two = segment(0, 8, 0);
        two.extend(segment(8, 3, 0));
        assert_eq!(discard_ranges(&two, capacity).unwrap(), [(0, 4096)]);
        assert!(discard_ranges(&segment(2040, 16, 0), capacity).is_err());
        assert!(discard_ranges(&segment(0, 8, 1), capacity).is_err());
        assert!(discard_ranges(&[], capacity).is_err());
        assert!(discard_ranges(&[0; 15], capacity).is_err());
        assert!(discard_ranges(&segment(0, 8, 0).repeat(17), capacity).is_err());
    }

    #[test]
    fn config_offers_discard_limits_after_the_capacity() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("disk");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(1 << 20)
            .unwrap();
        let device = BlockDevice::open(&path).unwrap();
        assert_eq!(device.read(0x100, 4).unwrap(), 2048);
        assert_eq!(
            device.read(0x100 + 36, 4).unwrap(),
            u64::from(MAX_DISCARD_SECTORS)
        );
        assert_eq!(device.read(0x100 + 40, 4).unwrap(), 16);
        assert_eq!(device.read(0x100 + 44, 4).unwrap(), 8);
    }

    #[test]
    fn config_offers_the_segment_limit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("disk");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(1 << 20)
            .unwrap();
        let device = BlockDevice::open(&path).unwrap();
        assert_ne!(device.read(0x010, 4).unwrap() & VIRTIO_BLK_F_SEG_MAX, 0);
        assert_eq!(device.read(0x100 + 12, 4).unwrap(), 254);
    }

    fn describe(memory: &mut Memory, index: u64, address: u64, length: u32, flags: u16, next: u16) {
        let mut descriptor = address.to_le_bytes().to_vec();
        descriptor.extend(length.to_le_bytes());
        descriptor.extend(flags.to_le_bytes());
        descriptor.extend(next.to_le_bytes());
        memory.write(0x1000 + index * 16, &descriptor).unwrap();
    }

    fn used_count(memory: &Memory) -> u16 {
        u16::from_le_bytes(memory.0[0x3002..0x3004].try_into().unwrap())
    }

    #[test]
    fn requests_may_span_several_data_segments() {
        let dir = tempfile::tempdir().unwrap();
        let (mut device, mut memory) = fixture(&dir.path().join("disk"), VIRTIO_BLK_T_OUT);
        // Write sector 3 from two separate 512-byte segments...
        memory.write(0x4008, &3_u64.to_le_bytes()).unwrap();
        memory.write(0x6000, &[0x11; 512]).unwrap();
        memory.write(0x7000, &[0x22; 512]).unwrap();
        describe(&mut memory, 0, 0x4000, 16, 1, 1);
        describe(&mut memory, 1, 0x6000, 512, 1, 2);
        describe(&mut memory, 2, 0x7000, 512, 1, 3);
        describe(&mut memory, 3, 0x5000, 1, 2, 0);
        // ...and read it back into two others.
        memory
            .write(0x4100, &VIRTIO_BLK_T_IN.to_le_bytes())
            .unwrap();
        memory.write(0x4108, &3_u64.to_le_bytes()).unwrap();
        describe(&mut memory, 4, 0x4100, 16, 1, 5);
        describe(&mut memory, 5, 0x8000, 512, 3, 6);
        describe(&mut memory, 6, 0x9000, 512, 3, 7);
        describe(&mut memory, 7, 0x5001, 1, 2, 0);
        memory.write(0x5001, &[0xff]).unwrap();
        memory.write(0x2006, &4_u16.to_le_bytes()).unwrap();
        memory.write(0x2002, &2_u16.to_le_bytes()).unwrap();

        device.process_queue(0, &mut memory).unwrap();
        // A slow first request may use up the batch's time budget.
        while device.has_pending_work() {
            device.service_pending_work(&mut memory).unwrap();
        }

        assert_eq!(used_count(&memory), 2);
        assert_eq!(&memory.0[0x5000..0x5002], &[VIRTIO_BLK_S_OK; 2]);
        assert_eq!(&memory.0[0x8000..0x8200], &[0x11; 512]);
        assert_eq!(&memory.0[0x9000..0x9200], &[0x22; 512]);
    }

    #[test]
    fn a_background_flush_holds_the_queue_but_not_the_caller() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let (mut device, mut memory) = fixture(&dir.path().join("disk"), VIRTIO_BLK_T_FLUSH);
        // A second, unsupported request queued behind the flush.
        memory.write(0x4100, &99_u32.to_le_bytes()).unwrap();
        memory.write(0x5001, &[0xff]).unwrap();
        describe(&mut memory, 2, 0x4100, 16, 1, 3);
        describe(&mut memory, 3, 0x5001, 1, 2, 0);
        memory.write(0x2006, &2_u16.to_le_bytes()).unwrap();
        memory.write(0x2002, &2_u16.to_le_bytes()).unwrap();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        device
            .flush_in_background(Box::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }))
            .unwrap();

        device.process_queue(0, &mut memory).unwrap();

        // Nothing is published by the call that started the flush, and the
        // request behind it has not run.
        assert_eq!(used_count(&memory), 0);
        assert_eq!(&memory.0[0x5000..0x5002], &[0xff; 2]);
        assert!(device.flushing.is_some());
        assert!(!device.has_pending_work());
        assert!(!device.storage_paused());
        // A notification during the flush changes nothing either.
        device.process_queue(0, &mut memory).unwrap();
        assert_eq!(used_count(&memory), 0);

        let deadline = Instant::now() + Duration::from_secs(10);
        while used_count(&memory) < 2 {
            assert!(Instant::now() < deadline, "the flush never completed");
            device.service_pending_work(&mut memory).unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(memory.0[0x5000], VIRTIO_BLK_S_OK);
        assert_eq!(memory.0[0x5001], VIRTIO_BLK_S_UNSUPP);
        // Used-ring order is submission order: the flush, then its follower.
        assert_eq!(&memory.0[0x3004..0x3008], &0_u32.to_le_bytes());
        assert_eq!(&memory.0[0x300c..0x3010], &2_u32.to_le_bytes());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(device.interrupt_asserted());
        assert!(!device.has_pending_work());
    }

    #[test]
    fn a_reset_waits_for_a_running_flush() {
        let dir = tempfile::tempdir().unwrap();
        let (mut device, mut memory) = fixture(&dir.path().join("disk"), VIRTIO_BLK_T_FLUSH);
        device.flush_in_background(Box::new(|| {})).unwrap();
        device.process_queue(0, &mut memory).unwrap();
        assert!(device.flushing.is_some());

        device.write(0x070, 4, 0, &mut memory).unwrap();

        assert!(device.flushing.is_none());
        // The cancelled request is never published, and a later flush starts
        // from a clean worker.
        device.service_pending_work(&mut memory).unwrap();
        assert_eq!(used_count(&memory), 0);
        assert_eq!(memory.0[0x5000], 0xff);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn punched_hole_reads_zeros_and_releases_space() {
        use std::os::unix::fs::MetadataExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("disk");
        std::fs::write(&path, vec![0xa5_u8; 4 << 20]).unwrap();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.sync_all().unwrap();
        let before = file.metadata().unwrap().blocks();
        punch_hole(&file, 1 << 20, 2 << 20).unwrap();
        file.sync_all().unwrap();
        assert!(file.metadata().unwrap().blocks() < before);
        let mut data = vec![0_u8; 4 << 20];
        file.seek(SeekFrom::Start(0)).unwrap();
        file.read_exact(&mut data).unwrap();
        assert!(data[..1 << 20].iter().all(|byte| *byte == 0xa5));
        assert!(data[1 << 20..3 << 20].iter().all(|byte| *byte == 0));
        assert!(data[3 << 20..].iter().all(|byte| *byte == 0xa5));
    }
}
