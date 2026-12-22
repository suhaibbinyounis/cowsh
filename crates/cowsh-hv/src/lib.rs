pub mod error;
pub mod ffi;
pub mod regs;

use std::ffi::c_void;
use std::ptr;

pub use error::{HV_DENIED, HV_SUCCESS, HvError, HvReturn};
pub use regs::{GP_REGS_ALL, Reg, SimdFpReg, gic_icc_reg, sys_reg};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryFlags(pub u64);

impl MemoryFlags {
    pub const READ: Self = Self(ffi::HV_MEMORY_READ);
    pub const WRITE: Self = Self(ffi::HV_MEMORY_WRITE);
    pub const EXEC: Self = Self(ffi::HV_MEMORY_EXEC);
    pub const RWX: Self = Self(ffi::HV_MEMORY_READ | ffi::HV_MEMORY_WRITE | ffi::HV_MEMORY_EXEC);
}

pub struct VmConfig {
    raw: ffi::hv_vm_config_t,
}

impl VmConfig {
    pub fn new() -> Result<Self, HvError> {
        let raw = unsafe { ffi::hv_vm_config_create() };
        if raw.is_null() {
            return Err(HvError::NullObject {
                op: "hv_vm_config_create",
            });
        }
        Ok(Self { raw })
    }

    pub fn max_ipa_size() -> Result<u32, HvError> {
        let mut bits = 0u32;
        let ret = unsafe { ffi::hv_vm_config_get_max_ipa_size(&mut bits) };
        HvError::check("hv_vm_config_get_max_ipa_size", ret)?;
        Ok(bits)
    }

    pub fn default_ipa_size() -> Result<u32, HvError> {
        let mut bits = 0u32;
        let ret = unsafe { ffi::hv_vm_config_get_default_ipa_size(&mut bits) };
        HvError::check("hv_vm_config_get_default_ipa_size", ret)?;
        Ok(bits)
    }

    pub fn set_ipa_size(&mut self, bits: u32) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_vm_config_set_ipa_size(self.raw, bits) };
        HvError::check("hv_vm_config_set_ipa_size", ret)
    }
}

impl Drop for VmConfig {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { ffi::os_release(self.raw) };
        }
    }
}

/// Owns the process-global Hypervisor.framework VM instance.
///
/// All `Vcpu` instances created inside this VM must be dropped before `Vm` is dropped.
pub struct Vm {
    _private: (),
}

impl Vm {
    pub fn new(config: Option<&VmConfig>) -> Result<Self, HvError> {
        let cfg_ptr = config.map_or(ptr::null_mut(), |c| c.raw);
        let ret = unsafe { ffi::hv_vm_create(cfg_ptr) };
        HvError::check("hv_vm_create", ret)?;
        Ok(Self { _private: () })
    }

    pub fn max_vcpu_count() -> Result<u32, HvError> {
        let mut count = 0u32;
        let ret = unsafe { ffi::hv_vm_get_max_vcpu_count(&mut count) };
        HvError::check("hv_vm_get_max_vcpu_count", ret)?;
        Ok(count)
    }

    /// Maps host memory into guest physical address space (`ipa` and `size` must be 16 KB aligned).
    ///
    /// # Safety
    /// `host_addr` must point to a valid memory region of at least `size` bytes that remains
    /// mapped for as long as the guest mapping is active.
    pub unsafe fn map(
        &self,
        host_addr: *mut c_void,
        ipa: u64,
        size: usize,
        flags: MemoryFlags,
    ) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_vm_map(host_addr, ipa, size, flags.0) };
        HvError::check("hv_vm_map", ret)
    }

    pub fn unmap(&self, ipa: u64, size: usize) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_vm_unmap(ipa, size) };
        HvError::check("hv_vm_unmap", ret)
    }

    pub fn protect(&self, ipa: u64, size: usize, flags: MemoryFlags) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_vm_protect(ipa, size, flags.0) };
        HvError::check("hv_vm_protect", ret)
    }

    /// Creates the virtual GICv3 device. Must be called after `Vm::new` and before `Vcpu::new`.
    pub fn create_gic(
        &self,
        distributor_base: u64,
        redistributor_base: u64,
    ) -> Result<Gic, HvError> {
        let config = unsafe { ffi::hv_gic_config_create() };
        if config.is_null() {
            return Err(HvError::NullObject {
                op: "hv_gic_config_create",
            });
        }
        let res = (|| {
            let ret = unsafe { ffi::hv_gic_config_set_distributor_base(config, distributor_base) };
            HvError::check("hv_gic_config_set_distributor_base", ret)?;
            let ret =
                unsafe { ffi::hv_gic_config_set_redistributor_base(config, redistributor_base) };
            HvError::check("hv_gic_config_set_redistributor_base", ret)?;
            let ret = unsafe { ffi::hv_gic_create(config) };
            HvError::check("hv_gic_create", ret)?;
            Ok(Gic { _private: () })
        })();
        unsafe { ffi::os_release(config) };
        res
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        let ret = unsafe { ffi::hv_vm_destroy() };
        if ret != HV_SUCCESS {
            eprintln!(
                "cowsh-hv: warning: hv_vm_destroy failed with {} (0x{:08x})",
                HvError::code_name(ret),
                ret as u32
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GicParams {
    pub distributor_size: usize,
    pub distributor_alignment: usize,
    pub redistributor_region_size: usize,
    pub redistributor_size: usize,
    pub redistributor_alignment: usize,
    pub spi_intid_base: u32,
    pub spi_intid_count: u32,
    pub vtimer_intid: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Gic {
    _private: (),
}

impl Gic {
    pub fn parameters() -> Result<GicParams, HvError> {
        let mut distributor_size = 0usize;
        let mut distributor_alignment = 0usize;
        let mut redistributor_region_size = 0usize;
        let mut redistributor_size = 0usize;
        let mut redistributor_alignment = 0usize;
        let mut spi_intid_base = 0u32;
        let mut spi_intid_count = 0u32;
        let mut vtimer_intid = 0u32;

        HvError::check("hv_gic_get_distributor_size", unsafe {
            ffi::hv_gic_get_distributor_size(&mut distributor_size)
        })?;
        HvError::check("hv_gic_get_distributor_base_alignment", unsafe {
            ffi::hv_gic_get_distributor_base_alignment(&mut distributor_alignment)
        })?;
        HvError::check("hv_gic_get_redistributor_region_size", unsafe {
            ffi::hv_gic_get_redistributor_region_size(&mut redistributor_region_size)
        })?;
        HvError::check("hv_gic_get_redistributor_size", unsafe {
            ffi::hv_gic_get_redistributor_size(&mut redistributor_size)
        })?;
        HvError::check("hv_gic_get_redistributor_base_alignment", unsafe {
            ffi::hv_gic_get_redistributor_base_alignment(&mut redistributor_alignment)
        })?;
        HvError::check("hv_gic_get_spi_interrupt_range", unsafe {
            ffi::hv_gic_get_spi_interrupt_range(&mut spi_intid_base, &mut spi_intid_count)
        })?;
        HvError::check("hv_gic_get_intid", unsafe {
            ffi::hv_gic_get_intid(ffi::HV_GIC_INT_EL1_VIRTUAL_TIMER, &mut vtimer_intid)
        })?;

        Ok(GicParams {
            distributor_size,
            distributor_alignment,
            redistributor_region_size,
            redistributor_size,
            redistributor_alignment,
            spi_intid_base,
            spi_intid_count,
            vtimer_intid,
        })
    }

    pub fn set_spi(&self, intid: u32, level: bool) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_gic_set_spi(intid, level) };
        HvError::check("hv_gic_set_spi", ret)
    }

    pub fn get_icc_reg(&self, vcpu: &Vcpu, reg: u16) -> Result<u64, HvError> {
        let mut value = 0u64;
        let ret = unsafe { ffi::hv_gic_get_icc_reg(vcpu.id, reg, &mut value) };
        HvError::check("hv_gic_get_icc_reg", ret)?;
        Ok(value)
    }

    pub fn set_icc_reg(&self, vcpu: &Vcpu, reg: u16, value: u64) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_gic_set_icc_reg(vcpu.id, reg, value) };
        HvError::check("hv_gic_set_icc_reg", ret)
    }

    pub fn get_redistributor_reg(&self, vcpu: &Vcpu, reg: u32) -> Result<u64, HvError> {
        let mut value = 0u64;
        let ret = unsafe { ffi::hv_gic_get_redistributor_reg(vcpu.id, reg, &mut value) };
        HvError::check("hv_gic_get_redistributor_reg", ret)?;
        Ok(value)
    }

    pub fn set_redistributor_reg(&self, vcpu: &Vcpu, reg: u32, value: u64) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_gic_set_redistributor_reg(vcpu.id, reg, value) };
        HvError::check("hv_gic_set_redistributor_reg", ret)
    }

    pub fn save_state(&self) -> Result<Vec<u8>, HvError> {
        let state = unsafe { ffi::hv_gic_state_create() };
        if state.is_null() {
            return Err(HvError::NullObject {
                op: "hv_gic_state_create",
            });
        }
        let res = (|| {
            let mut size = 0usize;
            let ret = unsafe { ffi::hv_gic_state_get_size(state, &mut size) };
            HvError::check("hv_gic_state_get_size", ret)?;
            let mut buf = vec![0u8; size];
            let ret = unsafe { ffi::hv_gic_state_get_data(state, buf.as_mut_ptr().cast()) };
            HvError::check("hv_gic_state_get_data", ret)?;
            Ok(buf)
        })();
        unsafe { ffi::os_release(state) };
        res
    }

    pub fn restore_state(&self, data: &[u8]) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_gic_set_state(data.as_ptr().cast(), data.len()) };
        HvError::check("hv_gic_set_state", ret)
    }

    pub fn reset(&self) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_gic_reset() };
        HvError::check("hv_gic_reset", ret)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcpuExit {
    Canceled,
    Exception {
        syndrome: u64,
        virtual_address: u64,
        physical_address: u64,
    },
    VtimerActivated,
    Unknown(u32),
}

#[derive(Debug, Clone, Copy)]
pub struct VcpuHandle {
    id: ffi::hv_vcpu_t,
}

impl VcpuHandle {
    /// Forces the running vCPU to exit `hv_vcpu_run` with `VcpuExit::Canceled`.
    pub fn request_exit(self) -> Result<(), HvError> {
        let mut id = self.id;
        let ret = unsafe { ffi::hv_vcpus_exit(&mut id, 1) };
        HvError::check("hv_vcpus_exit", ret)
    }

    /// Forces a set of vCPUs to exit `hv_vcpu_run` with `VcpuExit::Canceled`.
    pub fn request_exit_many(handles: &[VcpuHandle]) -> Result<(), HvError> {
        if handles.is_empty() {
            return Ok(());
        }
        let mut stack_ids = [0 as ffi::hv_vcpu_t; 16];
        if handles.len() <= stack_ids.len() {
            for (dst, src) in stack_ids.iter_mut().zip(handles.iter()) {
                *dst = src.id;
            }
            let ret = unsafe { ffi::hv_vcpus_exit(stack_ids.as_mut_ptr(), handles.len() as u32) };
            HvError::check("hv_vcpus_exit", ret)
        } else {
            let mut ids: Vec<ffi::hv_vcpu_t> = handles.iter().map(|h| h.id).collect();
            let ret = unsafe { ffi::hv_vcpus_exit(ids.as_mut_ptr(), ids.len() as u32) };
            HvError::check("hv_vcpus_exit", ret)
        }
    }
}

pub struct Vcpu {
    id: ffi::hv_vcpu_t,
    exit_ptr: *const ffi::hv_vcpu_exit_t,
}

impl Vcpu {
    pub fn new() -> Result<Self, HvError> {
        let config = unsafe { ffi::hv_vcpu_config_create() };
        if config.is_null() {
            return Err(HvError::NullObject {
                op: "hv_vcpu_config_create",
            });
        }
        let mut id: ffi::hv_vcpu_t = 0;
        let mut exit_ptr: *const ffi::hv_vcpu_exit_t = ptr::null();
        let ret = unsafe { ffi::hv_vcpu_create(&mut id, &mut exit_ptr, config) };
        unsafe { ffi::os_release(config) };
        HvError::check("hv_vcpu_create", ret)?;
        if exit_ptr.is_null() {
            unsafe {
                let _ = ffi::hv_vcpu_destroy(id);
            }
            return Err(HvError::NullObject {
                op: "hv_vcpu_create(exit_ptr)",
            });
        }
        Ok(Self { id, exit_ptr })
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn handle(&self) -> VcpuHandle {
        VcpuHandle { id: self.id }
    }

    pub fn run(&mut self) -> Result<VcpuExit, HvError> {
        let ret = unsafe { ffi::hv_vcpu_run(self.id) };
        HvError::check("hv_vcpu_run", ret)?;
        let exit = unsafe { *self.exit_ptr };
        Ok(match exit.reason {
            ffi::HV_EXIT_REASON_CANCELED => VcpuExit::Canceled,
            ffi::HV_EXIT_REASON_EXCEPTION => VcpuExit::Exception {
                syndrome: exit.exception.syndrome,
                virtual_address: exit.exception.virtual_address,
                physical_address: exit.exception.physical_address,
            },
            ffi::HV_EXIT_REASON_VTIMER_ACTIVATED => VcpuExit::VtimerActivated,
            other => VcpuExit::Unknown(other),
        })
    }

    pub fn get_reg(&self, reg: Reg) -> Result<u64, HvError> {
        let mut val = 0u64;
        let ret = unsafe { ffi::hv_vcpu_get_reg(self.id, reg.raw(), &mut val) };
        HvError::check("hv_vcpu_get_reg", ret)?;
        Ok(val)
    }

    pub fn set_reg(&self, reg: Reg, val: u64) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_vcpu_set_reg(self.id, reg.raw(), val) };
        HvError::check("hv_vcpu_set_reg", ret)
    }

    pub fn get_simd_fp_reg(&self, reg: SimdFpReg) -> Result<u128, HvError> {
        let mut bytes = [0u8; 16];
        let ret = unsafe { ffi::cowsh_hv_get_simd_fp_reg(self.id, reg.raw(), bytes.as_mut_ptr()) };
        HvError::check("hv_vcpu_get_simd_fp_reg", ret)?;
        Ok(u128::from_le_bytes(bytes))
    }

    pub fn set_simd_fp_reg(&self, reg: SimdFpReg, val: u128) -> Result<(), HvError> {
        let bytes = val.to_le_bytes();
        let ret = unsafe { ffi::cowsh_hv_set_simd_fp_reg(self.id, reg.raw(), bytes.as_ptr()) };
        HvError::check("hv_vcpu_set_simd_fp_reg", ret)
    }

    pub fn get_sys_reg(&self, reg: u16) -> Result<u64, HvError> {
        let mut val = 0u64;
        let ret = unsafe { ffi::hv_vcpu_get_sys_reg(self.id, reg, &mut val) };
        HvError::check("hv_vcpu_get_sys_reg", ret)?;
        Ok(val)
    }

    pub fn set_sys_reg(&self, reg: u16, val: u64) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_vcpu_set_sys_reg(self.id, reg, val) };
        HvError::check("hv_vcpu_set_sys_reg", ret)
    }

    pub fn get_vtimer_mask(&self) -> Result<bool, HvError> {
        let mut masked = false;
        let ret = unsafe { ffi::hv_vcpu_get_vtimer_mask(self.id, &mut masked) };
        HvError::check("hv_vcpu_get_vtimer_mask", ret)?;
        Ok(masked)
    }

    pub fn set_vtimer_mask(&self, masked: bool) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_vcpu_set_vtimer_mask(self.id, masked) };
        HvError::check("hv_vcpu_set_vtimer_mask", ret)
    }

    pub fn get_vtimer_offset(&self) -> Result<u64, HvError> {
        let mut offset = 0u64;
        let ret = unsafe { ffi::hv_vcpu_get_vtimer_offset(self.id, &mut offset) };
        HvError::check("hv_vcpu_get_vtimer_offset", ret)?;
        Ok(offset)
    }

    pub fn set_vtimer_offset(&self, offset: u64) -> Result<(), HvError> {
        let ret = unsafe { ffi::hv_vcpu_set_vtimer_offset(self.id, offset) };
        HvError::check("hv_vcpu_set_vtimer_offset", ret)
    }
}

impl Drop for Vcpu {
    fn drop(&mut self) {
        let _ = unsafe { ffi::hv_vcpu_destroy(self.id) };
    }
}

/// Checks if the current process has Hypervisor support and entitlement by probing
/// `hv_vm_create` / `hv_vm_destroy` or checking error codes.
pub fn probe_hypervisor() -> Result<(), HvError> {
    let vm = Vm::new(None)?;
    drop(vm);
    Ok(())
}
