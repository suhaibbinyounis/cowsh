use crate::FdtBuilder;

const PHANDLE_GIC: u32 = 1;
const PHANDLE_APB_PCLK: u32 = 2;

const GIC_SPI: u32 = 0;
const GIC_PPI: u32 = 1;
const IRQ_TYPE_LEVEL_HIGH: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtioMmioSlot {
    pub base: u64,
    pub size: u64,
    pub spi: u32,
}

#[derive(Debug, Clone)]
pub struct MachineFdtConfig<'a> {
    pub ram_base: u64,
    pub ram_size: u64,
    pub vcpu_count: u32,
    pub gicd_base: u64,
    pub gicd_size: u64,
    pub gicr_base: u64,
    pub gicr_size: u64,
    pub uart0_base: u64,
    pub uart0_spi: u32,
    pub uart1_base: u64,
    pub uart1_spi: u32,
    pub virtio_mmio: &'a [VirtioMmioSlot],
    pub initrd_start: Option<u64>,
    pub initrd_end: Option<u64>,
    pub bootargs: &'a str,
}

pub fn build_machine_fdt(cfg: &MachineFdtConfig<'_>) -> Vec<u8> {
    let mut fdt = FdtBuilder::new();

    fdt.begin_node("");
    fdt.prop_str("compatible", "linux,dummy-virt");
    fdt.prop_u32("#address-cells", 2);
    fdt.prop_u32("#size-cells", 2);
    fdt.prop_u32("interrupt-parent", PHANDLE_GIC);

    // /chosen
    fdt.begin_node("chosen");
    fdt.prop_str("bootargs", cfg.bootargs);
    fdt.prop_str("stdout-path", &format!("/pl011@{:x}", cfg.uart0_base));
    if let (Some(start), Some(end)) = (cfg.initrd_start, cfg.initrd_end) {
        fdt.prop_u64("linux,initrd-start", start);
        fdt.prop_u64("linux,initrd-end", end);
    }
    fdt.end_node();

    // /cpus
    let vcpu_count = cfg.vcpu_count.max(1);
    fdt.begin_node("cpus");
    fdt.prop_u32("#address-cells", 1);
    fdt.prop_u32("#size-cells", 0);
    for cpu_id in 0..vcpu_count {
        fdt.begin_node(&format!("cpu@{cpu_id}"));
        fdt.prop_str("device_type", "cpu");
        fdt.prop_str("compatible", "arm,arm-v8");
        fdt.prop_str("enable-method", "psci");
        fdt.prop_u32("reg", cpu_id);
        fdt.end_node();
    }
    fdt.end_node();

    // /memory
    fdt.begin_node(&format!("memory@{:x}", cfg.ram_base));
    fdt.prop_str("device_type", "memory");
    fdt.prop_u64_array("reg", &[cfg.ram_base, cfg.ram_size]);
    fdt.end_node();

    // /psci
    fdt.begin_node("psci");
    fdt.prop_str_list("compatible", &["arm,psci-1.0", "arm,psci-0.2"]);
    fdt.prop_str("method", "hvc");
    fdt.end_node();

    // /apb-pclk
    fdt.begin_node("apb-pclk");
    fdt.prop_str("compatible", "fixed-clock");
    fdt.prop_u32("#clock-cells", 0);
    fdt.prop_u32("clock-frequency", 24_000_000);
    fdt.prop_str("clock-output-names", "clk24mhz");
    fdt.prop_u32("phandle", PHANDLE_APB_PCLK);
    fdt.end_node();

    // /intc (GICv3)
    fdt.begin_node(&format!("intc@{:x}", cfg.gicd_base));
    fdt.prop_str("compatible", "arm,gic-v3");
    fdt.prop_empty("interrupt-controller");
    fdt.prop_u32("#interrupt-cells", 3);
    fdt.prop_u32("#address-cells", 2);
    fdt.prop_u32("#size-cells", 2);
    fdt.prop_u64_array(
        "reg",
        &[cfg.gicd_base, cfg.gicd_size, cfg.gicr_base, cfg.gicr_size],
    );
    fdt.prop_u32("phandle", PHANDLE_GIC);
    fdt.end_node();

    // /timer (ARMv8 arch timer)
    // PPIs: Sec Phys (INTID 29 -> 13), Non-Sec Phys (30 -> 14), Virt (27 -> 11), Hyp (26 -> 10)
    fdt.begin_node("timer");
    fdt.prop_str("compatible", "arm,armv8-timer");
    fdt.prop_empty("always-on");
    fdt.prop_u32_array(
        "interrupts",
        &[
            GIC_PPI,
            13,
            IRQ_TYPE_LEVEL_HIGH,
            GIC_PPI,
            14,
            IRQ_TYPE_LEVEL_HIGH,
            GIC_PPI,
            11,
            IRQ_TYPE_LEVEL_HIGH,
            GIC_PPI,
            10,
            IRQ_TYPE_LEVEL_HIGH,
        ],
    );
    fdt.end_node();

    // PL011 UART 0 (console / interactive I/O)
    add_pl011_node(&mut fdt, cfg.uart0_base, cfg.uart0_spi);

    // PL011 UART 1 (guest-host control channel)
    add_pl011_node(&mut fdt, cfg.uart1_base, cfg.uart1_spi);

    for &slot in cfg.virtio_mmio {
        add_virtio_mmio_node(&mut fdt, slot);
    }

    fdt.end_node(); // /
    fdt.finish()
}

fn add_virtio_mmio_node(fdt: &mut FdtBuilder, slot: VirtioMmioSlot) {
    fdt.begin_node(&format!("virtio_mmio@{:x}", slot.base));
    fdt.prop_str("compatible", "virtio,mmio");
    fdt.prop_u64_array("reg", &[slot.base, slot.size]);
    fdt.prop_u32_array("interrupts", &[GIC_SPI, slot.spi, IRQ_TYPE_LEVEL_HIGH]);
    fdt.prop_empty("dma-coherent");
    fdt.end_node();
}

fn add_pl011_node(fdt: &mut FdtBuilder, base: u64, spi: u32) {
    fdt.begin_node(&format!("pl011@{base:x}"));
    fdt.prop_str_list("compatible", &["arm,pl011", "arm,primecell"]);
    fdt.prop_u64_array("reg", &[base, 0x1000]);
    fdt.prop_u32_array("interrupts", &[GIC_SPI, spi, IRQ_TYPE_LEVEL_HIGH]);
    fdt.prop_u32_array("clocks", &[PHANDLE_APB_PCLK, PHANDLE_APB_PCLK]);
    fdt.prop_str_list("clock-names", &["uartclk", "apb_pclk"]);
    fdt.end_node();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_machine_fdt() {
        let dtb = build_machine_fdt(&MachineFdtConfig {
            ram_base: 0x4000_0000,
            ram_size: 0x0800_0000,
            vcpu_count: 1,
            gicd_base: 0x0800_0000,
            gicd_size: 0x1_0000,
            gicr_base: 0x080A_0000,
            gicr_size: 0x2_0000,
            uart0_base: 0x0900_0000,
            uart0_spi: 1,
            uart1_base: 0x0901_0000,
            uart1_spi: 2,
            virtio_mmio: &[VirtioMmioSlot {
                base: 0x0A00_0000,
                size: 0x1000,
                spi: 16,
            }],
            initrd_start: Some(0x4600_0000),
            initrd_end: Some(0x4610_0000),
            bootargs: "console=ttyAMA0 rdinit=/init",
        });
        assert!(dtb.len() > 256);
        assert!(dtb.windows(9).any(|w| w == b"arm,pl011"));
        assert!(dtb.windows(10).any(|w| w == b"arm,gic-v3"));
        assert!(dtb.windows(11).any(|w| w == b"virtio,mmio"));

        let smp_dtb = build_machine_fdt(&MachineFdtConfig {
            ram_base: 0x4000_0000,
            ram_size: 0x0800_0000,
            vcpu_count: 4,
            gicd_base: 0x0800_0000,
            gicd_size: 0x1_0000,
            gicr_base: 0x080A_0000,
            gicr_size: 4 * 0x2_0000,
            uart0_base: 0x0900_0000,
            uart0_spi: 1,
            uart1_base: 0x0901_0000,
            uart1_spi: 2,
            virtio_mmio: &[],
            initrd_start: None,
            initrd_end: None,
            bootargs: "console=ttyAMA0",
        });
        assert!(smp_dtb.windows(5).any(|w| w == b"cpu@0"));
        assert!(smp_dtb.windows(5).any(|w| w == b"cpu@3"));
    }
}
