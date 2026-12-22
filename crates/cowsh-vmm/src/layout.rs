/// Apple Silicon host page size (16 KB). Every `hv_vm_map` region must be aligned to this.
pub const HOST_PAGE_SIZE: usize = 16 * 1024;

/// GICv3 Distributor IPA base & typical size.
pub const GICD_BASE: u64 = 0x0800_0000;

/// GICv3 Redistributor IPA base.
pub const GICR_BASE: u64 = 0x080A_0000;

/// PL011 UART 0 (ttyAMA0): user interactive I/O and console.
pub const UART0_BASE: u64 = 0x0900_0000;
pub const UART0_SIZE: u64 = 0x4000; // 16 KB host-aligned window; active regs in first 4 KB
pub const UART0_SPI: u32 = 1;
pub const UART0_INTID: u32 = 32 + UART0_SPI; // 33

/// PL011 UART 1 (ttyAMA1): dedicated guest-host control channel (M1).
pub const UART1_BASE: u64 = 0x0901_0000;
pub const UART1_SIZE: u64 = 0x4000;
pub const UART1_SPI: u32 = 2;
pub const UART1_INTID: u32 = 32 + UART1_SPI; // 34

/// VirtIO-MMIO slots for Milestone 002+.
pub const VIRTIO_MMIO_BASE: u64 = 0x0A00_0000;
pub const VIRTIO_MMIO_SLOT_SIZE: u64 = 0x4000;
pub const VIRTIO_MMIO_SLOTS: usize = 8;
pub const VIRTIO_MMIO_SPI_BASE: u32 = 16;

/// VirtIO-vsock device in MMIO slot 0 (SPI 16, INTID 48).
pub const VIRTIO_VSOCK_BASE: u64 = VIRTIO_MMIO_BASE;
pub const VIRTIO_VSOCK_SIZE: u64 = VIRTIO_MMIO_SLOT_SIZE;
pub const VIRTIO_VSOCK_SPI: u32 = VIRTIO_MMIO_SPI_BASE;
pub const VIRTIO_VSOCK_INTID: u32 = 32 + VIRTIO_VSOCK_SPI; // 48
pub const VIRTIO_VSOCK_HOST_CID: u64 = 2;
pub const VIRTIO_VSOCK_GUEST_CID: u64 = 3;
pub const VSOCK_CONTROL_PORT: u32 = 1024;

/// VirtIO-blk device in MMIO slot 1 (SPI 17, INTID 49).
pub const VIRTIO_BLK_BASE: u64 = VIRTIO_MMIO_BASE + VIRTIO_MMIO_SLOT_SIZE;
pub const VIRTIO_BLK_SIZE: u64 = VIRTIO_MMIO_SLOT_SIZE;
pub const VIRTIO_BLK_SPI: u32 = VIRTIO_MMIO_SPI_BASE + 1;
pub const VIRTIO_BLK_INTID: u32 = 32 + VIRTIO_BLK_SPI; // 49

/// VirtIO-net device in MMIO slot 2 (SPI 18, INTID 50).
pub const VIRTIO_NET_BASE: u64 = VIRTIO_MMIO_BASE + 2 * VIRTIO_MMIO_SLOT_SIZE;
pub const VIRTIO_NET_SIZE: u64 = VIRTIO_MMIO_SLOT_SIZE;
pub const VIRTIO_NET_SPI: u32 = VIRTIO_MMIO_SPI_BASE + 2;
pub const VIRTIO_NET_INTID: u32 = 32 + VIRTIO_NET_SPI; // 50

/// VirtIO-fs device in MMIO slot 3 (SPI 19, INTID 51).
pub const VIRTIO_FS_BASE: u64 = VIRTIO_MMIO_BASE + 3 * VIRTIO_MMIO_SLOT_SIZE;
pub const VIRTIO_FS_SIZE: u64 = VIRTIO_MMIO_SLOT_SIZE;
pub const VIRTIO_FS_SPI: u32 = VIRTIO_MMIO_SPI_BASE + 3;
pub const VIRTIO_FS_INTID: u32 = 32 + VIRTIO_FS_SPI; // 51

/// VirtIO-snd device in MMIO slot 4 (SPI 20, INTID 52).
pub const VIRTIO_SND_BASE: u64 = VIRTIO_MMIO_BASE + 4 * VIRTIO_MMIO_SLOT_SIZE;
pub const VIRTIO_SND_SIZE: u64 = VIRTIO_MMIO_SLOT_SIZE;
pub const VIRTIO_SND_SPI: u32 = VIRTIO_MMIO_SPI_BASE + 4;
pub const VIRTIO_SND_INTID: u32 = 32 + VIRTIO_SND_SPI; // 52

/// Guest RAM base IPA and default size (128 MB).
pub const RAM_BASE: u64 = 0x4000_0000;
pub const DEFAULT_RAM_SIZE: usize = 128 * 1024 * 1024;

/// Default offsets inside guest RAM for 128 MB layout.
pub const DEFAULT_INITRD_OFFSET: usize = 0x0600_0000; // 96 MB
pub const FDT_MAX_SIZE: usize = 0x0020_0000; // 2 MB

pub fn fdt_offset_for_ram(ram_size: usize) -> usize {
    ram_size
        .checked_sub(FDT_MAX_SIZE)
        .expect("ram_size must be at least FDT_MAX_SIZE")
}

pub fn initrd_offset_for_ram(ram_size: usize, initrd_len: usize) -> usize {
    let fdt_off = fdt_offset_for_ram(ram_size);
    if ram_size >= DEFAULT_RAM_SIZE
        && DEFAULT_INITRD_OFFSET
            .checked_add(initrd_len)
            .is_some_and(|end| end <= fdt_off)
    {
        DEFAULT_INITRD_OFFSET
    } else {
        // Place immediately before the 2 MB FDT window, aligned down to 16 KB.
        fdt_off
            .checked_sub(initrd_len)
            .expect("initrd exceeds available RAM before FDT window")
            & !(HOST_PAGE_SIZE - 1)
    }
}

pub fn align_up(value: usize, align: usize) -> usize {
    assert!(align.is_power_of_two(), "alignment must be a power of two");
    value
        .checked_add(align - 1)
        .expect("align_up arithmetic overflow")
        & !(align - 1)
}
