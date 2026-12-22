pub mod machine;

const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_VERSION: u32 = 17;
const FDT_LAST_COMP_VERSION: u32 = 16;

const FDT_BEGIN_NODE: u32 = 0x0000_0001;
const FDT_END_NODE: u32 = 0x0000_0002;
const FDT_PROP: u32 = 0x0000_0003;
const FDT_END: u32 = 0x0000_0009;

/// Spec-compliant Flattened Device Tree (DTB v17) builder.
#[derive(Debug, Default)]
pub struct FdtBuilder {
    struct_buf: Vec<u8>,
    strings_buf: Vec<u8>,
    string_offsets: Vec<(String, u32)>,
    mem_rsvmap: Vec<(u64, u64)>,
    depth: usize,
}

impl FdtBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_mem_reserve(&mut self, addr: u64, size: u64) {
        self.mem_rsvmap.push((addr, size));
    }

    pub fn begin_node(&mut self, name: &str) {
        assert_no_nul(name, "FDT node name");
        self.push_struct_u32(FDT_BEGIN_NODE);
        self.struct_buf.extend_from_slice(name.as_bytes());
        self.struct_buf.push(0);
        self.align_struct(4);
        self.depth = self.depth.checked_add(1).expect("FDT node depth overflow");
    }

    pub fn end_node(&mut self) {
        assert!(self.depth > 0, "end_node called with depth 0");
        self.push_struct_u32(FDT_END_NODE);
        self.depth -= 1;
    }

    pub fn prop_bytes(&mut self, name: &str, data: &[u8]) {
        let len = u32::try_from(data.len()).expect("FDT property length exceeds u32");
        let name_off = self.intern_string(name);
        self.push_struct_u32(FDT_PROP);
        self.push_struct_u32(len);
        self.push_struct_u32(name_off);
        self.struct_buf.extend_from_slice(data);
        self.align_struct(4);
    }

    pub fn prop_empty(&mut self, name: &str) {
        self.prop_bytes(name, &[]);
    }

    pub fn prop_u32(&mut self, name: &str, val: u32) {
        self.prop_bytes(name, &val.to_be_bytes());
    }

    pub fn prop_u64(&mut self, name: &str, val: u64) {
        self.prop_bytes(name, &val.to_be_bytes());
    }

    pub fn prop_u32_array(&mut self, name: &str, vals: &[u32]) {
        let mut buf = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            buf.extend_from_slice(&v.to_be_bytes());
        }
        self.prop_bytes(name, &buf);
    }

    pub fn prop_u64_array(&mut self, name: &str, vals: &[u64]) {
        let mut buf = Vec::with_capacity(vals.len() * 8);
        for &v in vals {
            buf.extend_from_slice(&v.to_be_bytes());
        }
        self.prop_bytes(name, &buf);
    }

    pub fn prop_str(&mut self, name: &str, val: &str) {
        assert_no_nul(val, "FDT string property");
        let mut buf = Vec::with_capacity(val.len() + 1);
        buf.extend_from_slice(val.as_bytes());
        buf.push(0);
        self.prop_bytes(name, &buf);
    }

    pub fn prop_str_list(&mut self, name: &str, vals: &[&str]) {
        let mut buf = Vec::new();
        for s in vals {
            assert_no_nul(s, "FDT string list entry");
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
        self.prop_bytes(name, &buf);
    }

    pub fn finish(mut self) -> Vec<u8> {
        assert_eq!(self.depth, 0, "unclosed FDT nodes remain");
        self.push_struct_u32(FDT_END);

        let header_size = 40u32;
        let off_mem_rsvmap = header_size; // 40 is 8-byte aligned
        let rsv_entries_len = u32::try_from(
            self.mem_rsvmap
                .len()
                .checked_add(1)
                .and_then(|n| n.checked_mul(16))
                .expect("FDT mem_rsvmap overflow"),
        )
        .expect("FDT mem_rsvmap exceeds u32");
        let off_dt_struct = off_mem_rsvmap
            .checked_add(rsv_entries_len)
            .expect("FDT struct offset overflow");
        let size_dt_struct =
            u32::try_from(self.struct_buf.len()).expect("FDT struct section exceeds u32");
        let off_dt_strings = off_dt_struct
            .checked_add(size_dt_struct)
            .expect("FDT strings offset overflow");
        let size_dt_strings =
            u32::try_from(self.strings_buf.len()).expect("FDT strings section exceeds u32");
        let unaligned_total = off_dt_strings
            .checked_add(size_dt_strings)
            .expect("FDT total size overflow");
        let totalsize = unaligned_total
            .checked_add(7)
            .expect("FDT aligned total size overflow")
            & !7;

        let mut out = Vec::with_capacity(totalsize as usize);
        out.extend_from_slice(&FDT_MAGIC.to_be_bytes());
        out.extend_from_slice(&totalsize.to_be_bytes());
        out.extend_from_slice(&off_dt_struct.to_be_bytes());
        out.extend_from_slice(&off_dt_strings.to_be_bytes());
        out.extend_from_slice(&off_mem_rsvmap.to_be_bytes());
        out.extend_from_slice(&FDT_VERSION.to_be_bytes());
        out.extend_from_slice(&FDT_LAST_COMP_VERSION.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes()); // boot_cpuid_phys
        out.extend_from_slice(&size_dt_strings.to_be_bytes());
        out.extend_from_slice(&size_dt_struct.to_be_bytes());

        for (addr, size) in &self.mem_rsvmap {
            out.extend_from_slice(&addr.to_be_bytes());
            out.extend_from_slice(&size.to_be_bytes());
        }
        out.extend_from_slice(&0u64.to_be_bytes());
        out.extend_from_slice(&0u64.to_be_bytes());

        out.extend_from_slice(&self.struct_buf);
        out.extend_from_slice(&self.strings_buf);
        while out.len() < totalsize as usize {
            out.push(0);
        }
        out
    }

    fn push_struct_u32(&mut self, val: u32) {
        self.struct_buf.extend_from_slice(&val.to_be_bytes());
    }

    fn align_struct(&mut self, align: usize) {
        while !self.struct_buf.len().is_multiple_of(align) {
            self.struct_buf.push(0);
        }
    }

    fn intern_string(&mut self, s: &str) -> u32 {
        assert_no_nul(s, "FDT property name");
        for (existing, off) in &self.string_offsets {
            if existing == s {
                return *off;
            }
        }
        let off = u32::try_from(self.strings_buf.len()).expect("FDT strings offset exceeds u32");
        self.strings_buf.extend_from_slice(s.as_bytes());
        self.strings_buf.push(0);
        self.string_offsets.push((s.to_owned(), off));
        off
    }
}

fn assert_no_nul(value: &str, kind: &str) {
    assert!(!value.contains('\0'), "{kind} must not contain NUL bytes");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fdt_header_is_valid() {
        let mut b = FdtBuilder::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_str("compatible", "linux,dummy-virt");
        b.end_node();
        let dtb = b.finish();

        assert_eq!(&dtb[0..4], &0xd00d_feed_u32.to_be_bytes());
        let totalsize = u32::from_be_bytes(dtb[4..8].try_into().unwrap());
        assert_eq!(totalsize as usize, dtb.len());
        assert_eq!(dtb.len() % 8, 0);
        let version = u32::from_be_bytes(dtb[20..24].try_into().unwrap());
        assert_eq!(version, 17);
    }

    #[test]
    #[should_panic(expected = "NUL")]
    fn rejects_interior_nul_in_node_name() {
        let mut b = FdtBuilder::new();
        b.begin_node("bad\0name");
    }

    #[test]
    #[should_panic(expected = "NUL")]
    fn rejects_interior_nul_in_prop_str() {
        let mut b = FdtBuilder::new();
        b.begin_node("");
        b.prop_str("bootargs", "ok\0bad");
    }
}
