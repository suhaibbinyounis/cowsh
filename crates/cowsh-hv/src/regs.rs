use crate::ffi::{hv_gic_icc_reg_t, hv_reg_t, hv_simd_fp_reg_t, hv_sys_reg_t};

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reg {
    X0 = 0,
    X1 = 1,
    X2 = 2,
    X3 = 3,
    X4 = 4,
    X5 = 5,
    X6 = 6,
    X7 = 7,
    X8 = 8,
    X9 = 9,
    X10 = 10,
    X11 = 11,
    X12 = 12,
    X13 = 13,
    X14 = 14,
    X15 = 15,
    X16 = 16,
    X17 = 17,
    X18 = 18,
    X19 = 19,
    X20 = 20,
    X21 = 21,
    X22 = 22,
    X23 = 23,
    X24 = 24,
    X25 = 25,
    X26 = 26,
    X27 = 27,
    X28 = 28,
    X29 = 29,
    X30 = 30,
    Pc = 31,
    Fpcr = 32,
    Fpsr = 33,
    Cpsr = 34,
}

impl Reg {
    pub const fn raw(self) -> hv_reg_t {
        self as u32
    }

    pub fn from_gpr_index(idx: u8) -> Option<Self> {
        match idx {
            0 => Some(Self::X0),
            1 => Some(Self::X1),
            2 => Some(Self::X2),
            3 => Some(Self::X3),
            4 => Some(Self::X4),
            5 => Some(Self::X5),
            6 => Some(Self::X6),
            7 => Some(Self::X7),
            8 => Some(Self::X8),
            9 => Some(Self::X9),
            10 => Some(Self::X10),
            11 => Some(Self::X11),
            12 => Some(Self::X12),
            13 => Some(Self::X13),
            14 => Some(Self::X14),
            15 => Some(Self::X15),
            16 => Some(Self::X16),
            17 => Some(Self::X17),
            18 => Some(Self::X18),
            19 => Some(Self::X19),
            20 => Some(Self::X20),
            21 => Some(Self::X21),
            22 => Some(Self::X22),
            23 => Some(Self::X23),
            24 => Some(Self::X24),
            25 => Some(Self::X25),
            26 => Some(Self::X26),
            27 => Some(Self::X27),
            28 => Some(Self::X28),
            29 => Some(Self::X29),
            30 => Some(Self::X30),
            _ => None,
        }
    }
}

pub const GP_REGS_ALL: [Reg; 33] = [
    Reg::X0,
    Reg::X1,
    Reg::X2,
    Reg::X3,
    Reg::X4,
    Reg::X5,
    Reg::X6,
    Reg::X7,
    Reg::X8,
    Reg::X9,
    Reg::X10,
    Reg::X11,
    Reg::X12,
    Reg::X13,
    Reg::X14,
    Reg::X15,
    Reg::X16,
    Reg::X17,
    Reg::X18,
    Reg::X19,
    Reg::X20,
    Reg::X21,
    Reg::X22,
    Reg::X23,
    Reg::X24,
    Reg::X25,
    Reg::X26,
    Reg::X27,
    Reg::X28,
    Reg::X29,
    Reg::X30,
    Reg::Pc,
    Reg::Cpsr,
];

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdFpReg {
    Q0 = 0,
    Q1 = 1,
    Q2 = 2,
    Q3 = 3,
    Q4 = 4,
    Q5 = 5,
    Q6 = 6,
    Q7 = 7,
    Q8 = 8,
    Q9 = 9,
    Q10 = 10,
    Q11 = 11,
    Q12 = 12,
    Q13 = 13,
    Q14 = 14,
    Q15 = 15,
    Q16 = 16,
    Q17 = 17,
    Q18 = 18,
    Q19 = 19,
    Q20 = 20,
    Q21 = 21,
    Q22 = 22,
    Q23 = 23,
    Q24 = 24,
    Q25 = 25,
    Q26 = 26,
    Q27 = 27,
    Q28 = 28,
    Q29 = 29,
    Q30 = 30,
    Q31 = 31,
}

impl SimdFpReg {
    pub const fn raw(self) -> hv_simd_fp_reg_t {
        self as u32
    }

    pub const ALL: [Self; 32] = [
        Self::Q0,
        Self::Q1,
        Self::Q2,
        Self::Q3,
        Self::Q4,
        Self::Q5,
        Self::Q6,
        Self::Q7,
        Self::Q8,
        Self::Q9,
        Self::Q10,
        Self::Q11,
        Self::Q12,
        Self::Q13,
        Self::Q14,
        Self::Q15,
        Self::Q16,
        Self::Q17,
        Self::Q18,
        Self::Q19,
        Self::Q20,
        Self::Q21,
        Self::Q22,
        Self::Q23,
        Self::Q24,
        Self::Q25,
        Self::Q26,
        Self::Q27,
        Self::Q28,
        Self::Q29,
        Self::Q30,
        Self::Q31,
    ];
}

pub mod sys_reg {
    use super::hv_sys_reg_t;

    pub const DBGBVR0_EL1: hv_sys_reg_t = 0x8004;
    pub const DBGBCR0_EL1: hv_sys_reg_t = 0x8005;
    pub const DBGWVR0_EL1: hv_sys_reg_t = 0x8006;
    pub const DBGWCR0_EL1: hv_sys_reg_t = 0x8007;
    pub const DBGBVR1_EL1: hv_sys_reg_t = 0x800c;
    pub const DBGBCR1_EL1: hv_sys_reg_t = 0x800d;
    pub const DBGWVR1_EL1: hv_sys_reg_t = 0x800e;
    pub const DBGWCR1_EL1: hv_sys_reg_t = 0x800f;
    pub const MDCCINT_EL1: hv_sys_reg_t = 0x8010;
    pub const MDSCR_EL1: hv_sys_reg_t = 0x8012;
    pub const DBGBVR2_EL1: hv_sys_reg_t = 0x8014;
    pub const DBGBCR2_EL1: hv_sys_reg_t = 0x8015;
    pub const DBGWVR2_EL1: hv_sys_reg_t = 0x8016;
    pub const DBGWCR2_EL1: hv_sys_reg_t = 0x8017;
    pub const DBGBVR3_EL1: hv_sys_reg_t = 0x801c;
    pub const DBGBCR3_EL1: hv_sys_reg_t = 0x801d;
    pub const DBGWVR3_EL1: hv_sys_reg_t = 0x801e;
    pub const DBGWCR3_EL1: hv_sys_reg_t = 0x801f;
    pub const DBGBVR4_EL1: hv_sys_reg_t = 0x8024;
    pub const DBGBCR4_EL1: hv_sys_reg_t = 0x8025;
    pub const DBGWVR4_EL1: hv_sys_reg_t = 0x8026;
    pub const DBGWCR4_EL1: hv_sys_reg_t = 0x8027;
    pub const DBGBVR5_EL1: hv_sys_reg_t = 0x802c;
    pub const DBGBCR5_EL1: hv_sys_reg_t = 0x802d;
    pub const DBGWVR5_EL1: hv_sys_reg_t = 0x802e;
    pub const DBGWCR5_EL1: hv_sys_reg_t = 0x802f;
    pub const DBGBVR6_EL1: hv_sys_reg_t = 0x8034;
    pub const DBGBCR6_EL1: hv_sys_reg_t = 0x8035;
    pub const DBGWVR6_EL1: hv_sys_reg_t = 0x8036;
    pub const DBGWCR6_EL1: hv_sys_reg_t = 0x8037;
    pub const DBGBVR7_EL1: hv_sys_reg_t = 0x803c;
    pub const DBGBCR7_EL1: hv_sys_reg_t = 0x803d;
    pub const DBGWVR7_EL1: hv_sys_reg_t = 0x803e;
    pub const DBGWCR7_EL1: hv_sys_reg_t = 0x803f;
    pub const DBGBVR8_EL1: hv_sys_reg_t = 0x8044;
    pub const DBGBCR8_EL1: hv_sys_reg_t = 0x8045;
    pub const DBGWVR8_EL1: hv_sys_reg_t = 0x8046;
    pub const DBGWCR8_EL1: hv_sys_reg_t = 0x8047;
    pub const DBGBVR9_EL1: hv_sys_reg_t = 0x804c;
    pub const DBGBCR9_EL1: hv_sys_reg_t = 0x804d;
    pub const DBGWVR9_EL1: hv_sys_reg_t = 0x804e;
    pub const DBGWCR9_EL1: hv_sys_reg_t = 0x804f;
    pub const DBGBVR10_EL1: hv_sys_reg_t = 0x8054;
    pub const DBGBCR10_EL1: hv_sys_reg_t = 0x8055;
    pub const DBGWVR10_EL1: hv_sys_reg_t = 0x8056;
    pub const DBGWCR10_EL1: hv_sys_reg_t = 0x8057;
    pub const DBGBVR11_EL1: hv_sys_reg_t = 0x805c;
    pub const DBGBCR11_EL1: hv_sys_reg_t = 0x805d;
    pub const DBGWVR11_EL1: hv_sys_reg_t = 0x805e;
    pub const DBGWCR11_EL1: hv_sys_reg_t = 0x805f;
    pub const DBGBVR12_EL1: hv_sys_reg_t = 0x8064;
    pub const DBGBCR12_EL1: hv_sys_reg_t = 0x8065;
    pub const DBGWVR12_EL1: hv_sys_reg_t = 0x8066;
    pub const DBGWCR12_EL1: hv_sys_reg_t = 0x8067;
    pub const DBGBVR13_EL1: hv_sys_reg_t = 0x806c;
    pub const DBGBCR13_EL1: hv_sys_reg_t = 0x806d;
    pub const DBGWVR13_EL1: hv_sys_reg_t = 0x806e;
    pub const DBGWCR13_EL1: hv_sys_reg_t = 0x806f;
    pub const DBGBVR14_EL1: hv_sys_reg_t = 0x8074;
    pub const DBGBCR14_EL1: hv_sys_reg_t = 0x8075;
    pub const DBGWVR14_EL1: hv_sys_reg_t = 0x8076;
    pub const DBGWCR14_EL1: hv_sys_reg_t = 0x8077;
    pub const DBGBVR15_EL1: hv_sys_reg_t = 0x807c;
    pub const DBGBCR15_EL1: hv_sys_reg_t = 0x807d;
    pub const DBGWVR15_EL1: hv_sys_reg_t = 0x807e;
    pub const DBGWCR15_EL1: hv_sys_reg_t = 0x807f;

    pub const MIDR_EL1: hv_sys_reg_t = 0xc000;
    pub const MPIDR_EL1: hv_sys_reg_t = 0xc005;
    pub const ID_AA64PFR0_EL1: hv_sys_reg_t = 0xc020;
    pub const ID_AA64PFR1_EL1: hv_sys_reg_t = 0xc021;
    pub const ID_AA64PFR2_EL1: hv_sys_reg_t = 0xc022;
    pub const ID_AA64ZFR0_EL1: hv_sys_reg_t = 0xc024;
    pub const ID_AA64SMFR0_EL1: hv_sys_reg_t = 0xc025;
    pub const ID_AA64DFR0_EL1: hv_sys_reg_t = 0xc028;
    pub const ID_AA64DFR1_EL1: hv_sys_reg_t = 0xc029;
    pub const ID_AA64ISAR0_EL1: hv_sys_reg_t = 0xc030;
    pub const ID_AA64ISAR1_EL1: hv_sys_reg_t = 0xc031;
    pub const ID_AA64ISAR2_EL1: hv_sys_reg_t = 0xc032;
    pub const ID_AA64MMFR0_EL1: hv_sys_reg_t = 0xc038;
    pub const ID_AA64MMFR1_EL1: hv_sys_reg_t = 0xc039;
    pub const ID_AA64MMFR2_EL1: hv_sys_reg_t = 0xc03a;
    pub const ID_AA64MMFR3_EL1: hv_sys_reg_t = 0xc03b;
    pub const ID_AA64MMFR4_EL1: hv_sys_reg_t = 0xc03c;

    pub const SCTLR_EL1: hv_sys_reg_t = 0xc080;
    pub const ACTLR_EL1: hv_sys_reg_t = 0xc081;
    pub const CPACR_EL1: hv_sys_reg_t = 0xc082;
    // SME registers (macOS 15.2+, optional on older hosts)
    pub const SMPRI_EL1: hv_sys_reg_t = 0xc094;
    pub const SMCR_EL1: hv_sys_reg_t = 0xc096;
    pub const TTBR0_EL1: hv_sys_reg_t = 0xc100;
    pub const TTBR1_EL1: hv_sys_reg_t = 0xc101;
    pub const TCR_EL1: hv_sys_reg_t = 0xc102;
    pub const APIAKEYLO_EL1: hv_sys_reg_t = 0xc108;
    pub const APIAKEYHI_EL1: hv_sys_reg_t = 0xc109;
    pub const APIBKEYLO_EL1: hv_sys_reg_t = 0xc10a;
    pub const APIBKEYHI_EL1: hv_sys_reg_t = 0xc10b;
    pub const APDAKEYLO_EL1: hv_sys_reg_t = 0xc110;
    pub const APDAKEYHI_EL1: hv_sys_reg_t = 0xc111;
    pub const APDBKEYLO_EL1: hv_sys_reg_t = 0xc112;
    pub const APDBKEYHI_EL1: hv_sys_reg_t = 0xc113;
    pub const APGAKEYLO_EL1: hv_sys_reg_t = 0xc118;
    pub const APGAKEYHI_EL1: hv_sys_reg_t = 0xc119;
    pub const SPSR_EL1: hv_sys_reg_t = 0xc200;
    pub const ELR_EL1: hv_sys_reg_t = 0xc201;
    pub const SP_EL0: hv_sys_reg_t = 0xc208;
    pub const AFSR0_EL1: hv_sys_reg_t = 0xc288;
    pub const AFSR1_EL1: hv_sys_reg_t = 0xc289;
    pub const ESR_EL1: hv_sys_reg_t = 0xc290;
    pub const FAR_EL1: hv_sys_reg_t = 0xc300;
    pub const PAR_EL1: hv_sys_reg_t = 0xc3a0;
    pub const MAIR_EL1: hv_sys_reg_t = 0xc510;
    pub const AMAIR_EL1: hv_sys_reg_t = 0xc518;
    pub const VBAR_EL1: hv_sys_reg_t = 0xc600;
    pub const CONTEXTIDR_EL1: hv_sys_reg_t = 0xc681;
    pub const TPIDR_EL1: hv_sys_reg_t = 0xc684;
    pub const SCXTNUM_EL1: hv_sys_reg_t = 0xc687;
    pub const CNTKCTL_EL1: hv_sys_reg_t = 0xc708;
    pub const CSSELR_EL1: hv_sys_reg_t = 0xd000;
    pub const TPIDR_EL0: hv_sys_reg_t = 0xde82;
    pub const TPIDRRO_EL0: hv_sys_reg_t = 0xde83;
    // TPIDR2_EL0 (macOS 15.2+, optional on older hosts)
    pub const TPIDR2_EL0: hv_sys_reg_t = 0xde85;
    pub const SCXTNUM_EL0: hv_sys_reg_t = 0xde87;
    pub const CNTFRQ_EL0: hv_sys_reg_t = 0xdf00;
    pub const CNTV_CTL_EL0: hv_sys_reg_t = 0xdf19;
    pub const CNTV_CVAL_EL0: hv_sys_reg_t = 0xdf1a;
    pub const SP_EL1: hv_sys_reg_t = 0xe208;

    // Physical timer registers (available when GIC device is created)
    pub const CNTP_TVAL_EL0: hv_sys_reg_t = 0xdf10;
    pub const CNTP_CTL_EL0: hv_sys_reg_t = 0xdf11;
    pub const CNTP_CVAL_EL0: hv_sys_reg_t = 0xdf12;

    /// Writable EL1/EL0/debug/timer system registers that constitute live vCPU state.
    pub const MUTABLE_SYS_REGS: &[hv_sys_reg_t] = &[
        MPIDR_EL1,
        SCTLR_EL1,
        ACTLR_EL1,
        CPACR_EL1,
        SMPRI_EL1,
        SMCR_EL1,
        TTBR0_EL1,
        TTBR1_EL1,
        TCR_EL1,
        APIAKEYLO_EL1,
        APIAKEYHI_EL1,
        APIBKEYLO_EL1,
        APIBKEYHI_EL1,
        APDAKEYLO_EL1,
        APDAKEYHI_EL1,
        APDBKEYLO_EL1,
        APDBKEYHI_EL1,
        APGAKEYLO_EL1,
        APGAKEYHI_EL1,
        SPSR_EL1,
        ELR_EL1,
        SP_EL0,
        AFSR0_EL1,
        AFSR1_EL1,
        ESR_EL1,
        FAR_EL1,
        PAR_EL1,
        MAIR_EL1,
        AMAIR_EL1,
        VBAR_EL1,
        CONTEXTIDR_EL1,
        TPIDR_EL1,
        SCXTNUM_EL1,
        CNTKCTL_EL1,
        CSSELR_EL1,
        TPIDR_EL0,
        TPIDRRO_EL0,
        TPIDR2_EL0,
        SCXTNUM_EL0,
        CNTV_CVAL_EL0,
        CNTV_CTL_EL0,
        SP_EL1,
        CNTP_CVAL_EL0,
        CNTP_CTL_EL0,
        MDCCINT_EL1,
        MDSCR_EL1,
        DBGBVR0_EL1,
        DBGBCR0_EL1,
        DBGWVR0_EL1,
        DBGWCR0_EL1,
        DBGBVR1_EL1,
        DBGBCR1_EL1,
        DBGWVR1_EL1,
        DBGWCR1_EL1,
        DBGBVR2_EL1,
        DBGBCR2_EL1,
        DBGWVR2_EL1,
        DBGWCR2_EL1,
        DBGBVR3_EL1,
        DBGBCR3_EL1,
        DBGWVR3_EL1,
        DBGWCR3_EL1,
        DBGBVR4_EL1,
        DBGBCR4_EL1,
        DBGWVR4_EL1,
        DBGWCR4_EL1,
        DBGBVR5_EL1,
        DBGBCR5_EL1,
        DBGWVR5_EL1,
        DBGWCR5_EL1,
        DBGBVR6_EL1,
        DBGBCR6_EL1,
        DBGWVR6_EL1,
        DBGWCR6_EL1,
        DBGBVR7_EL1,
        DBGBCR7_EL1,
        DBGWVR7_EL1,
        DBGWCR7_EL1,
        DBGBVR8_EL1,
        DBGBCR8_EL1,
        DBGWVR8_EL1,
        DBGWCR8_EL1,
        DBGBVR9_EL1,
        DBGBCR9_EL1,
        DBGWVR9_EL1,
        DBGWCR9_EL1,
        DBGBVR10_EL1,
        DBGBCR10_EL1,
        DBGWVR10_EL1,
        DBGWCR10_EL1,
        DBGBVR11_EL1,
        DBGBCR11_EL1,
        DBGWVR11_EL1,
        DBGWCR11_EL1,
        DBGBVR12_EL1,
        DBGBCR12_EL1,
        DBGWVR12_EL1,
        DBGWCR12_EL1,
        DBGBVR13_EL1,
        DBGBCR13_EL1,
        DBGWVR13_EL1,
        DBGWCR13_EL1,
        DBGBVR14_EL1,
        DBGBCR14_EL1,
        DBGWVR14_EL1,
        DBGWCR14_EL1,
        DBGBVR15_EL1,
        DBGBCR15_EL1,
        DBGWVR15_EL1,
        DBGWCR15_EL1,
    ];
}

pub mod gic_icc_reg {
    use super::hv_gic_icc_reg_t;

    pub const PMR_EL1: hv_gic_icc_reg_t = 0xc230;
    pub const BPR0_EL1: hv_gic_icc_reg_t = 0xc643;
    pub const AP0R0_EL1: hv_gic_icc_reg_t = 0xc644;
    pub const AP1R0_EL1: hv_gic_icc_reg_t = 0xc648;
    pub const RPR_EL1: hv_gic_icc_reg_t = 0xc65b;
    pub const BPR1_EL1: hv_gic_icc_reg_t = 0xc663;
    pub const CTLR_EL1: hv_gic_icc_reg_t = 0xc664;
    pub const SRE_EL1: hv_gic_icc_reg_t = 0xc665;
    pub const IGRPEN0_EL1: hv_gic_icc_reg_t = 0xc666;
    pub const IGRPEN1_EL1: hv_gic_icc_reg_t = 0xc667;

    /// EL1 GIC CPU interface registers saved/restored across snapshots.
    /// Note: RPR_EL1 is excluded from restore if read-only on some implementations,
    /// so we save/restore the writable CPU interface state in architectural order.
    pub const EL1_ICC_REGS: &[hv_gic_icc_reg_t] = &[
        SRE_EL1,
        PMR_EL1,
        BPR0_EL1,
        BPR1_EL1,
        CTLR_EL1,
        AP0R0_EL1,
        AP1R0_EL1,
        IGRPEN0_EL1,
        IGRPEN1_EL1,
    ];
}
