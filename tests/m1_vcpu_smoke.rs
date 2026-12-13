use cowsh_hv::{MemoryFlags, Reg, SimdFpReg, Vcpu, VcpuExit, Vm, VmConfig, gic_icc_reg, sys_reg};
use cowsh_vmm::memory::GuestMemory;

#[test]
fn m1_vcpu_executes_mov_and_hvc() {
    let params = cowsh_hv::Gic::parameters().unwrap();
    eprintln!("GIC params on host: {params:?}");
    let mem = GuestMemory::allocate_anonymous(0x4000_0000, 0x4000).expect("alloc guest RAM");
    // mov x0, #42  (0xd2800540)
    // hvc #0       (0xd4000002)
    let code: [u32; 2] = [0xd280_0540, 0xd400_0002];
    let mut mem = mem;
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&code[0].to_le_bytes());
    bytes[4..8].copy_from_slice(&code[1].to_le_bytes());
    mem.write_at_ipa(0x4000_0000, &bytes).unwrap();

    let cfg = VmConfig::new().unwrap();
    let vm = Vm::new(Some(&cfg)).unwrap();
    let gic = vm.create_gic(0x0800_0000, 0x080A_0000).unwrap();
    unsafe {
        vm.map(mem.host_ptr(), mem.base_ipa(), mem.size(), MemoryFlags::RWX)
            .unwrap();
    }

    let mut vcpu = Vcpu::new().unwrap();
    vcpu.set_sys_reg(sys_reg::MPIDR_EL1, 0x8000_0000).unwrap();
    vcpu.set_reg(Reg::Pc, 0x4000_0000).unwrap();
    vcpu.set_reg(Reg::Cpsr, 0x3c5).unwrap();

    let exit = vcpu.run().unwrap();
    match exit {
        VcpuExit::Exception { syndrome, .. } => {
            let ec = (syndrome >> 26) & 0x3f;
            assert_eq!(ec, 0x16, "expected HVC64 (0x16), got 0x{ec:x}");
            assert_eq!(vcpu.get_reg(Reg::X0).unwrap(), 42);
            assert_eq!(vcpu.get_reg(Reg::Pc).unwrap(), 0x4000_0008);
        }
        other => panic!("unexpected exit: {other:?}"),
    }

    // Verify SIMD register ABI round-trip via shim.c
    let pattern: u128 = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210;
    vcpu.set_simd_fp_reg(SimdFpReg::Q17, pattern).unwrap();
    assert_eq!(vcpu.get_simd_fp_reg(SimdFpReg::Q17).unwrap(), pattern);

    // Verify GIC ICC register + GIC state snapshot/restore round-trip
    gic.set_icc_reg(&vcpu, gic_icc_reg::SRE_EL1, 1).unwrap();
    gic.set_icc_reg(&vcpu, gic_icc_reg::PMR_EL1, 0xf0).unwrap();
    gic.set_icc_reg(&vcpu, gic_icc_reg::IGRPEN1_EL1, 1).unwrap();
    assert_eq!(gic.get_icc_reg(&vcpu, gic_icc_reg::PMR_EL1).unwrap(), 0xf0);

    let gic_blob = gic.save_state().unwrap();
    assert!(!gic_blob.is_empty());
    gic.restore_state(&gic_blob).unwrap();

    drop(vcpu);
    drop(vm);
}
