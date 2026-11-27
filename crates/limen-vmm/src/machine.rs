use anyhow::{Context, Result};
use vm_fdt::FdtWriter;

pub(super) const RAM_START: u64 = 0x4000_0000;
pub(super) const INITRD_START: u64 = 0x4800_0000;
pub(super) const DTB_START: u64 = 0x4f00_0000;
pub(super) const GICD_START: u64 = 0x0800_0000;
pub(super) const GICR_START: u64 = 0x080a_0000;
pub(super) const UART_START: u64 = 0x0b00_0000;
pub(super) const UART_SIZE: u64 = 0x1000;
pub(super) const VIRTIO_BLOCK_START: u64 = 0x0c00_0000;
pub(super) const VIRTIO_BLOCK_SIZE: u64 = 0x1000;
pub(super) const VIRTIO_BLOCK_SPI_OFFSET: u32 = 32;
pub(super) const VIRTIO_CONSOLE_START: u64 = 0x0c00_1000;
pub(super) const VIRTIO_CONSOLE_SIZE: u64 = 0x1000;
pub(super) const VIRTIO_CONSOLE_SPI_OFFSET: u32 = 33;
pub(super) const VIRTIO_GPU_START: u64 = 0x0c00_2000;
pub(super) const VIRTIO_GPU_SIZE: u64 = 0x1000;
pub(super) const VIRTIO_GPU_SPI_OFFSET: u32 = 34;
// Append the absolute desktop pointer without renumbering existing devices,
// network, sound, or their interrupts.
pub(super) const VIRTIO_INPUT_STARTS: [u64; 4] =
    [0x0c00_3000, 0x0c00_4000, 0x0c00_5000, 0x0c00_8000];
pub(super) const VIRTIO_INPUT_SIZE: u64 = 0x1000;
pub(super) const VIRTIO_INPUT_SPI_OFFSETS: [u32; 4] = [35, 36, 37, 40];
pub(super) const VIRTIO_NET_START: u64 = 0x0c00_6000;
pub(super) const VIRTIO_NET_SIZE: u64 = 0x1000;
pub(super) const VIRTIO_NET_SPI_OFFSET: u32 = 38;
pub(super) const VIRTIO_SOUND_START: u64 = 0x0c00_7000;
pub(super) const VIRTIO_SOUND_SIZE: u64 = 0x1000;
pub(super) const VIRTIO_SOUND_SPI_OFFSET: u32 = 39;
// The one virtio-fs device that carries every shared folder, after the
// absolute pointer at 0x0c00_8000/SPI 40.
pub(super) const VIRTIO_FS_START: u64 = 0x0c00_9000;
pub(super) const VIRTIO_FS_SIZE: u64 = 0x1000;
pub(super) const VIRTIO_FS_SPI_OFFSET: u32 = 41;
// Free-page reporting balloon, after the shared folders device.
pub(super) const VIRTIO_BALLOON_START: u64 = 0x0c00_a000;
pub(super) const VIRTIO_BALLOON_SIZE: u64 = 0x1000;
pub(super) const VIRTIO_BALLOON_SPI_OFFSET: u32 = 42;

const GIC_PHANDLE: u32 = 1;
const CLOCK_PHANDLE: u32 = 2;
const UART_SPI_OFFSET: u32 = 1;

#[allow(clippy::struct_excessive_bools)]
pub(super) struct DeviceTree<'a> {
    pub(super) cpu_count: usize,
    pub(super) memory_size: u64,
    pub(super) command_line: &'a str,
    pub(super) always_on_tso: bool,
    pub(super) initrd: Option<(u64, u64)>,
    pub(super) gicd_size: u64,
    pub(super) gicr_size: u64,
    pub(super) has_block_device: bool,
    pub(super) has_console_device: bool,
    pub(super) has_gpu_device: bool,
    pub(super) has_input_devices: bool,
    pub(super) has_gamepad_device: bool,
    pub(super) has_network_device: bool,
    pub(super) has_sound_device: bool,
    pub(super) has_shared_folders_device: bool,
    pub(super) has_balloon_device: bool,
}

#[allow(clippy::too_many_lines)]
pub(super) fn build_device_tree(config: &DeviceTree<'_>) -> Result<Vec<u8>> {
    let mut fdt = FdtWriter::new().context("could not create FDT writer")?;
    fdt.set_boot_cpuid_phys(0);

    let root = fdt.begin_node("")?;
    fdt.property_string("compatible", "limen,virt")?;
    fdt.property_u32("#address-cells", 2)?;
    fdt.property_u32("#size-cells", 2)?;
    fdt.property_u32("interrupt-parent", GIC_PHANDLE)?;

    let aliases = fdt.begin_node("aliases")?;
    fdt.property_string("serial0", "/serial@b000000")?;
    fdt.end_node(aliases)?;

    let chosen = fdt.begin_node("chosen")?;
    fdt.property_string("bootargs", config.command_line)?;
    if config.always_on_tso {
        fdt.property_null("limen,always-on-tso-v1")?;
    }
    fdt.property_string("stdout-path", "serial0:115200n8")?;
    if let Some((start, end)) = config.initrd {
        fdt.property_u64("linux,initrd-start", start)?;
        fdt.property_u64("linux,initrd-end", end)?;
    }
    fdt.end_node(chosen)?;

    let psci = fdt.begin_node("psci")?;
    fdt.property_string("compatible", "arm,psci-0.2")?;
    fdt.property_string("method", "hvc")?;
    fdt.end_node(psci)?;

    let cpus = fdt.begin_node("cpus")?;
    fdt.property_u32("#address-cells", 1)?;
    fdt.property_u32("#size-cells", 0)?;
    for cpu_index in 0..config.cpu_count {
        let cpu = fdt.begin_node(&format!("cpu@{cpu_index:x}"))?;
        fdt.property_string("device_type", "cpu")?;
        fdt.property_string("compatible", "arm,armv8")?;
        fdt.property_u32(
            "reg",
            u32::try_from(cpu_index).context("CPU index does not fit FDT reg cell")?,
        )?;
        fdt.property_string("enable-method", "psci")?;
        fdt.end_node(cpu)?;
    }
    fdt.end_node(cpus)?;

    let gic = fdt.begin_node(&format!("interrupt-controller@{GICD_START:x}"))?;
    fdt.property_string("compatible", "arm,gic-v3")?;
    fdt.property_null("interrupt-controller")?;
    fdt.property_u32("#interrupt-cells", 3)?;
    fdt.property_array_u64(
        "reg",
        &[GICD_START, config.gicd_size, GICR_START, config.gicr_size],
    )?;
    fdt.property_phandle(GIC_PHANDLE)?;
    fdt.end_node(gic)?;

    let timer = fdt.begin_node("timer")?;
    fdt.property_string("compatible", "arm,armv8-timer")?;
    fdt.property_array_u32(
        "interrupts",
        &[1, 13, 0xf08, 1, 14, 0xf08, 1, 11, 0xf08, 1, 10, 0xf08],
    )?;
    fdt.end_node(timer)?;

    let memory = fdt.begin_node(&format!("memory@{RAM_START:x}"))?;
    fdt.property_string("device_type", "memory")?;
    fdt.property_array_u64("reg", &[RAM_START, config.memory_size])?;
    fdt.end_node(memory)?;

    let clock = fdt.begin_node("clk24m")?;
    fdt.property_string("compatible", "fixed-clock")?;
    fdt.property_u32("#clock-cells", 0)?;
    fdt.property_u32("clock-frequency", 24_000_000)?;
    fdt.property_phandle(CLOCK_PHANDLE)?;
    fdt.end_node(clock)?;

    let uart = fdt.begin_node(&format!("serial@{UART_START:x}"))?;
    fdt.property_string_list(
        "compatible",
        vec!["arm,pl011".to_owned(), "arm,primecell".to_owned()],
    )?;
    fdt.property_u32("arm,primecell-periphid", 0x0034_1011)?;
    fdt.property_array_u64("reg", &[UART_START, UART_SIZE])?;
    fdt.property_array_u32("interrupts", &[0, UART_SPI_OFFSET, 4])?;
    fdt.property_array_u32("clocks", &[CLOCK_PHANDLE, CLOCK_PHANDLE])?;
    fdt.property_string_list(
        "clock-names",
        vec!["uartclk".to_owned(), "apb_pclk".to_owned()],
    )?;
    fdt.property_string("status", "okay")?;
    fdt.end_node(uart)?;

    if config.has_block_device {
        let block = fdt.begin_node(&format!("virtio_mmio@{VIRTIO_BLOCK_START:x}"))?;
        fdt.property_string("compatible", "virtio,mmio")?;
        fdt.property_array_u64("reg", &[VIRTIO_BLOCK_START, VIRTIO_BLOCK_SIZE])?;
        fdt.property_array_u32("interrupts", &[0, VIRTIO_BLOCK_SPI_OFFSET, 4])?;
        fdt.end_node(block)?;
    }

    if config.has_console_device {
        let console = fdt.begin_node(&format!("virtio_mmio@{VIRTIO_CONSOLE_START:x}"))?;
        fdt.property_string("compatible", "virtio,mmio")?;
        fdt.property_array_u64("reg", &[VIRTIO_CONSOLE_START, VIRTIO_CONSOLE_SIZE])?;
        fdt.property_array_u32("interrupts", &[0, VIRTIO_CONSOLE_SPI_OFFSET, 4])?;
        fdt.end_node(console)?;
    }

    if config.has_gpu_device {
        let gpu = fdt.begin_node(&format!("virtio_mmio@{VIRTIO_GPU_START:x}"))?;
        fdt.property_string("compatible", "virtio,mmio")?;
        fdt.property_array_u64("reg", &[VIRTIO_GPU_START, VIRTIO_GPU_SIZE])?;
        fdt.property_array_u32("interrupts", &[0, VIRTIO_GPU_SPI_OFFSET, 4])?;
        fdt.end_node(gpu)?;
    }

    if config.has_input_devices {
        for (index, (start, interrupt)) in VIRTIO_INPUT_STARTS
            .into_iter()
            .zip(VIRTIO_INPUT_SPI_OFFSETS)
            .enumerate()
        {
            if index == 2 && !config.has_gamepad_device {
                continue;
            }
            let input = fdt.begin_node(&format!("virtio_mmio@{start:x}"))?;
            fdt.property_string("compatible", "virtio,mmio")?;
            fdt.property_array_u64("reg", &[start, VIRTIO_INPUT_SIZE])?;
            fdt.property_array_u32("interrupts", &[0, interrupt, 4])?;
            fdt.end_node(input)?;
        }
    }

    if config.has_network_device {
        let network = fdt.begin_node(&format!("virtio_mmio@{VIRTIO_NET_START:x}"))?;
        fdt.property_string("compatible", "virtio,mmio")?;
        fdt.property_array_u64("reg", &[VIRTIO_NET_START, VIRTIO_NET_SIZE])?;
        fdt.property_array_u32("interrupts", &[0, VIRTIO_NET_SPI_OFFSET, 4])?;
        fdt.end_node(network)?;
    }

    if config.has_sound_device {
        let sound = fdt.begin_node(&format!("virtio_mmio@{VIRTIO_SOUND_START:x}"))?;
        fdt.property_string("compatible", "virtio,mmio")?;
        fdt.property_array_u64("reg", &[VIRTIO_SOUND_START, VIRTIO_SOUND_SIZE])?;
        fdt.property_array_u32("interrupts", &[0, VIRTIO_SOUND_SPI_OFFSET, 4])?;
        fdt.end_node(sound)?;
    }

    if config.has_shared_folders_device {
        let share = fdt.begin_node(&format!("virtio_mmio@{VIRTIO_FS_START:x}"))?;
        fdt.property_string("compatible", "virtio,mmio")?;
        fdt.property_array_u64("reg", &[VIRTIO_FS_START, VIRTIO_FS_SIZE])?;
        fdt.property_array_u32("interrupts", &[0, VIRTIO_FS_SPI_OFFSET, 4])?;
        fdt.end_node(share)?;
    }

    if config.has_balloon_device {
        let balloon = fdt.begin_node(&format!("virtio_mmio@{VIRTIO_BALLOON_START:x}"))?;
        fdt.property_string("compatible", "virtio,mmio")?;
        fdt.property_array_u64("reg", &[VIRTIO_BALLOON_START, VIRTIO_BALLOON_SIZE])?;
        fdt.property_array_u32("interrupts", &[0, VIRTIO_BALLOON_SPI_OFFSET, 4])?;
        fdt.end_node(balloon)?;
    }

    fdt.end_node(root)?;
    fdt.finish().context("could not finish FDT")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configuration() -> DeviceTree<'static> {
        DeviceTree {
            cpu_count: 4,
            memory_size: 256 * 1024 * 1024,
            command_line: "console=ttyAMA0",
            always_on_tso: false,
            initrd: Some((INITRD_START, INITRD_START + 4096)),
            gicd_size: 64 * 1024,
            gicr_size: 128 * 1024,
            has_block_device: true,
            has_console_device: true,
            has_gpu_device: true,
            has_input_devices: true,
            has_gamepad_device: false,
            has_network_device: true,
            has_sound_device: true,
            has_shared_folders_device: true,
            has_balloon_device: true,
        }
    }

    #[test]
    fn creates_flattened_device_tree() {
        let tree = build_device_tree(&configuration()).expect("device tree should build");

        assert_eq!(&tree[..4], &0xd00d_feed_u32.to_be_bytes());
        assert!(tree.len() > 512);
    }

    #[test]
    fn ordinary_guest_omits_gamepad_without_moving_other_input_slots() {
        for scripted in [false, true] {
            let mut config = configuration();
            config.has_gamepad_device = scripted;
            let tree = build_device_tree(&config).unwrap();
            for (node, present) in [
                (b"virtio_mmio@c003000\0".as_slice(), true),
                (b"virtio_mmio@c004000\0".as_slice(), true),
                (b"virtio_mmio@c005000\0".as_slice(), scripted),
                (b"virtio_mmio@c008000\0".as_slice(), true),
            ] {
                assert_eq!(tree.windows(node.len()).any(|part| part == node), present);
            }
        }
    }

    #[test]
    fn balloon_node_is_optional_and_keeps_other_devices_in_place() {
        for present in [false, true] {
            let mut config = configuration();
            config.has_balloon_device = present;
            let tree = build_device_tree(&config).unwrap();
            for (node, expected) in [
                (b"virtio_mmio@c009000\0".as_slice(), true),
                (b"virtio_mmio@c00a000\0".as_slice(), present),
            ] {
                assert_eq!(tree.windows(node.len()).any(|part| part == node), expected);
            }
        }
    }

    #[test]
    fn omits_fixed_tso_signal_without_explicit_guarantee() {
        let tree = build_device_tree(&configuration()).unwrap();
        let signal = b"limen,always-on-tso-v1";
        assert!(!tree.windows(signal.len()).any(|part| part == signal));
    }

    #[test]
    fn includes_versioned_fixed_tso_signal_when_guaranteed() {
        let mut config = configuration();
        config.always_on_tso = true;
        let tree = build_device_tree(&config).unwrap();
        let signal = b"limen,always-on-tso-v1";
        assert!(tree.windows(signal.len()).any(|part| part == signal));
    }
}
