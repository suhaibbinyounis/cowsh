use std::io;

use crate::layout::{FDT_MAX_SIZE, HOST_PAGE_SIZE, fdt_offset_for_ram, initrd_offset_for_ram};
use crate::memory::GuestMemory;

const ARM64_IMAGE_MAGIC: u32 = 0x644d_5241; // "ARM\x64"

#[derive(Debug, Clone, Copy)]
pub struct Arm64ImageHeader {
    pub text_offset: u64,
    pub image_size: u64,
    pub flags: u64,
}

impl Arm64ImageHeader {
    pub fn parse(image: &[u8]) -> io::Result<Self> {
        if image.len() < 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ARM64 kernel Image shorter than 64-byte header",
            ));
        }
        let magic = u32::from_le_bytes(image[0x38..0x3c].try_into().unwrap());
        if magic != ARM64_IMAGE_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "invalid ARM64 Image magic 0x{magic:08x} (expected 0x{ARM64_IMAGE_MAGIC:08x}; decompress gzip/zboot Image first)"
                ),
            ));
        }
        let raw_text_offset = u64::from_le_bytes(image[0x08..0x10].try_into().unwrap());
        let image_size = u64::from_le_bytes(image[0x10..0x18].try_into().unwrap());
        let flags = u64::from_le_bytes(image[0x18..0x20].try_into().unwrap());
        if flags & 1 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "big-endian ARM64 kernel Images are unsupported",
            ));
        }
        let text_offset = if image_size == 0 {
            0x8_0000
        } else {
            raw_text_offset
        };
        Ok(Self {
            text_offset,
            image_size,
            flags,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LoadedImage {
    pub entry_pc: u64,
    pub fdt_ipa: u64,
    pub initrd_range: Option<(u64, u64)>,
}

/// Computes placement for initrd and FDT, validates against kernel footprint, and copies all
/// boot artifacts into `mem`.
pub fn load_linux_and_fdt<F>(
    mem: &mut GuestMemory,
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    build_fdt: F,
) -> io::Result<LoadedImage>
where
    F: FnOnce(Option<(u64, u64)>, u64) -> Vec<u8>,
{
    let hdr = Arm64ImageHeader::parse(kernel_image)?;
    let ram_base = mem.base_ipa();
    let ram_size = mem.size();
    if ram_size < FDT_MAX_SIZE + HOST_PAGE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "guest RAM must be at least {} bytes to hold the FDT window",
                FDT_MAX_SIZE + HOST_PAGE_SIZE
            ),
        ));
    }
    let text_off = usize::try_from(hdr.text_offset)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "kernel text_offset overflow"))?;
    let effective_image_size = usize::try_from(hdr.image_size)
        .unwrap_or(usize::MAX)
        .max(kernel_image.len());
    let kernel_end_off = text_off
        .checked_add(effective_image_size)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "kernel size overflow"))?;

    let fdt_off = fdt_offset_for_ram(ram_size);
    let initrd_range = if let Some(rd) = initrd {
        if rd.len() > fdt_off {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "initramfs is too large for guest RAM; increase RAM with -m",
            ));
        }
        let rd_off = initrd_offset_for_ram(ram_size, rd.len());
        if kernel_end_off > rd_off {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "kernel image footprint (end +0x{kernel_end_off:x}) overlaps initrd (+0x{rd_off:x}); increase RAM with -m"
                ),
            ));
        }
        if rd_off.checked_add(rd.len()).is_none_or(|end| end > fdt_off) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "initramfs exceeds space before FDT window; increase RAM with -m",
            ));
        }
        let start = ram_base + rd_off as u64;
        let end = start + rd.len() as u64;
        mem.write_at_ipa(start, rd)?;
        Some((start, end))
    } else {
        if kernel_end_off > fdt_off {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "kernel image footprint overlaps FDT window; increase RAM with -m",
            ));
        }
        None
    };

    let fdt_ipa = ram_base
        .checked_add(fdt_off as u64)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "FDT IPA overflow"))?;
    let fdt_bytes = build_fdt(initrd_range, fdt_ipa);
    if fdt_bytes.len() > FDT_MAX_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("FDT size {} exceeds {FDT_MAX_SIZE} bytes", fdt_bytes.len()),
        ));
    }

    let entry_pc = ram_base
        .checked_add(hdr.text_offset)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "kernel entry IPA overflow"))?;
    mem.write_at_ipa(entry_pc, kernel_image)?;
    mem.write_at_ipa(fdt_ipa, &fdt_bytes)?;

    Ok(LoadedImage {
        entry_pc,
        fdt_ipa,
        initrd_range,
    })
}
