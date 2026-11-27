//! Native correctness fixture driving the real device flush scheduler.
use super::{
    BlobResource, CMD_CTX_CREATE, CMD_RESOURCE_FLUSH, CMD_SET_SCANOUT_BLOB, CONTROL_QUEUE,
    ChainCompletion, Context, Descriptor, DescriptorChain, Duration, GpuDevice, GuestAddressSpace,
    Instant, RESP_ERR_UNSPEC, RESP_OK_NODATA, Result, bail, get_u32,
};

struct Memory(Vec<u8>);
impl GuestAddressSpace for Memory {
    fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()> {
        let start = usize::try_from(address)?;
        let range = start
            ..start
                .checked_add(bytes.len())
                .context("fixture bounds overflow")?;
        bytes.copy_from_slice(self.0.get(range).context("fixture read bounds")?);
        Ok(())
    }
    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
        let start = usize::try_from(address)?;
        let range = start
            ..start
                .checked_add(bytes.len())
                .context("fixture bounds overflow")?;
        self.0
            .get_mut(range)
            .context("fixture write bounds")?
            .copy_from_slice(bytes);
        Ok(())
    }
}

fn request(command: u32, length: usize, words: &[(usize, u32)]) -> Vec<u8> {
    let mut bytes = vec![0; length];
    bytes[..4].copy_from_slice(&command.to_le_bytes());
    for &(offset, value) in words {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn submit(gpu: &GpuDevice, context: u32, words: &[u32]) -> Result<()> {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    gpu.graphics
        .as_ref()
        .context("fixture renderer")?
        .renderer
        .submit(context, &bytes)
}

fn probe(gpu: &GpuDevice, operation: u32) -> Result<()> {
    submit(gpu, 9, &[0x4c49_4d50, operation, 12, 12])
}

/// No VM or input. A real Vulkan producer, ring-0 release and Metal sink run
/// through `GpuDevice`'s blob flush and descriptor retirement paths.
#[allow(clippy::too_many_lines)]
pub(crate) fn run() -> Result<()> {
    if std::env::var_os("LIMEN_BACKGROUND_WINDOW").is_none() {
        bail!("scanout correctness fixture requires a background window");
    }
    let sink = crate::presentation::MetalWindowSink::create(&limen_core::DisplayPreferences {
        width: 640,
        height: 480,
        ..Default::default()
    })?;
    let mut gpu = GpuDevice::new_graphics_with_frame_sink(sink)?;
    let mut memory = Memory(vec![0; 65536]);
    for id in [7, 9] {
        let req = request(CMD_CTX_CREATE, 96, &[(16, id), (28, 3)]);
        anyhow::ensure!(
            gpu.create_context(&req) == RESP_OK_NODATA,
            "fixture context"
        );
    }
    let renderer = &gpu.graphics.as_ref().unwrap().renderer;
    renderer.create_blob(11, 7, 2, 1, 0, 1_064_960, &[])?;
    renderer.map_resource(11)?;
    submit(&gpu, 7, &[0x1001, 11])?;
    submit(
        &gpu,
        7,
        &[0xa003, 2, 1, 2 | (1 << 22), 16, 16, 1, 1, 0, 0, 0, 0, 27, 0],
    )?;
    renderer.create_blob(12, 7, 2, 6, 27, 16384, &[])?;
    renderer.attach_resource(9, 12)?;
    gpu.graphics.as_mut().unwrap().resources.insert(
        12,
        BlobResource {
            producer: 9,
            size: 16384,
            flags: 6,
            blob_memory: 2,
            backing: vec![],
            mapping: None,
            renderer_mapped: false,
            allocation: gpu
                .budget
                .resource(16384)
                .context("fixture resource budget")?,
            _backing_budget: gpu.budget.backing(0).context("fixture backing budget")?,
        },
    );
    probe(&gpu, 0)?;
    let scanout = request(
        CMD_SET_SCANOUT_BLOB,
        96,
        &[
            (32, 16),
            (36, 16),
            (44, 12),
            (48, 16),
            (52, 16),
            (56, 2),
            (64, 64),
        ],
    );
    anyhow::ensure!(
        gpu.set_scanout_blob(&scanout) == RESP_OK_NODATA,
        "fixture scanout"
    );
    let queue = gpu.transport.queue_mut(CONTROL_QUEUE)?;
    queue.set_size(8)?;
    queue.set_descriptor_low(0x3000)?;
    queue.set_driver_low(0x4000)?;
    queue.set_device_low(0x5000)?;
    queue.set_ready(1)?;
    let cancel = std::env::var("LIMEN_GFXSTREAM_SCANOUT_CANCEL").ok();
    for frame in 0..2 {
        probe(&gpu, 6)?; // GPU work waits on an intentionally held semaphore.
        let flush = request(CMD_RESOURCE_FLUSH, 48, &[(32, 16), (36, 16), (40, 12)]);
        memory.write(0x1000, &flush)?;
        let chain = DescriptorChain {
            head: frame,
            descriptors: vec![
                Descriptor {
                    address: 0x1000,
                    length: 48,
                    writable: false,
                },
                Descriptor {
                    address: 0x2000,
                    length: 24,
                    writable: true,
                },
            ],
        };
        let ChainCompletion::PendingRenderer(pending) =
            gpu.process_chain_ordered(CONTROL_QUEUE, &mut memory, &chain, true)?
        else {
            bail!("gfxstream flush did not defer GPU readiness");
        };
        gpu.pending_renderer_completions.push_back(*pending);
        gpu.service_renderer_completions(&mut memory)?;
        anyhow::ensure!(
            gpu.flush_count == u64::from(frame),
            "pending GPU work was presented"
        );
        match cancel.as_deref() {
            Some("crash") => submit(&gpu, 9, &[0x4c43_5253, 4])?,
            Some("destroy") => gpu.graphics.as_ref().unwrap().renderer.destroy_context(9),
            _ => probe(&gpu, 7)?, // Diagnostic GPU control, not guest scheduling.
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        while !gpu.pending_renderer_completions.is_empty()
            || !gpu.pending_presenter_completions.is_empty()
        {
            anyhow::ensure!(Instant::now() < deadline, "scanout completion timeout");
            gpu.service_renderer_completions(&mut memory)?;
            if cancel.as_deref() == Some("read") && !gpu.pending_presenter_completions.is_empty() {
                let before = memory.0.clone();
                gpu.shutdown(&mut memory)?;
                while !gpu.cancelled_source_reads.is_empty() {
                    anyhow::ensure!(Instant::now() < deadline, "cancelled source-read timeout");
                    gpu.service_presenter_completion(&mut memory)?;
                    gpu.pump_host_events(&mut std::collections::VecDeque::new())?;
                    std::thread::sleep(Duration::from_millis(5));
                }
                anyhow::ensure!(
                    memory.0 == before,
                    "shutdown returned a stale guest response"
                );
                println!(
                    "gfxstream scanout scheduler: reset during presenter read, retained lease, no stale descriptor"
                );
                break;
            }
            gpu.service_presenter_completion(&mut memory)?;
            gpu.pump_host_events(&mut std::collections::VecDeque::new())?;
            std::thread::sleep(Duration::from_millis(5));
        }
        if cancel.as_deref() == Some("read") {
            break;
        }
        if cancel.is_some() {
            anyhow::ensure!(
                get_u32(&memory.0, 0x2000) == Some(RESP_ERR_UNSPEC),
                "worker loss was acknowledged as success"
            );
            anyhow::ensure!(gpu.flush_count == 0, "failed source was presented");
            gpu.fail_graphics_session()?;
            println!(
                "gfxstream scanout scheduler: typed cancellation, error response, no source read"
            );
            break;
        }
        anyhow::ensure!(
            get_u32(&memory.0, 0x2000) == Some(RESP_OK_NODATA),
            "scanout response failed"
        );
        anyhow::ensure!(
            gpu.flush_count == u64::from(frame) + 1,
            "missing source read"
        );
        probe(&gpu, 8)?; // Producer submission must work after source release.
        println!(
            "gfxstream scanout scheduler frame={frame}: exact GPU release, presenter read, guest response, producer reuse"
        );
    }
    println!("GPU source read complete");
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        gpu.pump_host_events(&mut std::collections::VecDeque::new())?;
        std::thread::sleep(Duration::from_millis(20));
    }
    gpu.shutdown(&mut memory)?;
    println!("gfxstream scanout scheduler: normal teardown");
    Ok(())
}
