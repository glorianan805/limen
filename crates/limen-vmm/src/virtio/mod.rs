#[cfg(target_os = "macos")]
mod audio_queue;
mod balloon;
mod block;
mod console;
mod fs;
mod gpu;
#[cfg(all(target_os = "macos", feature = "venus"))]
pub(crate) use gpu::scanout_check;
#[cfg(all(target_os = "macos", feature = "venus"))]
mod gpu_sync;
mod input;
mod irq;
mod mmio;
mod net;
mod queue;
#[cfg(target_os = "macos")]
mod slirp;
mod sound;

pub(crate) use balloon::BalloonDevice;
#[cfg(target_os = "macos")]
pub(crate) use balloon::covered_host_pages;
pub(crate) use block::BlockDevice;
pub(crate) use console::ConsoleDevice;
pub(crate) use fs::{FsDevice, ShareListWatcher};
pub(crate) use gpu::{
    CpuFrame, CursorFrame, CursorPosition, FrameSink, GpuDevice, HostPresentationEvent, MetalFrame,
    MetalFramePath, PresentationPath, PresentationReceipt, PresentationRectangle,
    SourceReadCompletion,
};
pub(crate) use input::{HostInputEvent, InputDevice};
pub(crate) use irq::InterruptLine;
pub(crate) use mmio::{MmioAction, MmioTransport};
pub(crate) use net::NetDevice;
pub(crate) use queue::{Descriptor, DescriptorChain, GuestAddressSpace};
pub(crate) use sound::SoundDevice;
