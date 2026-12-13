use std::fmt;

pub type HvReturn = i32;

pub const HV_SUCCESS: HvReturn = 0;
pub const HV_ERROR: HvReturn = 0xfae9_4001_u32 as i32;
pub const HV_BUSY: HvReturn = 0xfae9_4002_u32 as i32;
pub const HV_BAD_ARGUMENT: HvReturn = 0xfae9_4003_u32 as i32;
pub const HV_ILLEGAL_GUEST_STATE: HvReturn = 0xfae9_4004_u32 as i32;
pub const HV_NO_RESOURCES: HvReturn = 0xfae9_4005_u32 as i32;
pub const HV_NO_DEVICE: HvReturn = 0xfae9_4006_u32 as i32;
pub const HV_DENIED: HvReturn = 0xfae9_4007_u32 as i32;
pub const HV_EXISTS: HvReturn = 0xfae9_4008_u32 as i32;
pub const HV_UNSUPPORTED: HvReturn = 0xfae9_400f_u32 as i32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HvError {
    Code { op: &'static str, code: HvReturn },
    NullObject { op: &'static str },
}

impl HvError {
    pub fn check(op: &'static str, code: HvReturn) -> Result<(), Self> {
        if code == HV_SUCCESS {
            Ok(())
        } else {
            Err(Self::Code { op, code })
        }
    }

    pub fn is_denied(&self) -> bool {
        matches!(
            self,
            Self::Code {
                code: HV_DENIED,
                ..
            }
        )
    }

    pub fn code(&self) -> Option<HvReturn> {
        match self {
            Self::Code { code, .. } => Some(*code),
            Self::NullObject { .. } => None,
        }
    }

    pub fn code_name(code: HvReturn) -> &'static str {
        match code {
            HV_SUCCESS => "HV_SUCCESS",
            HV_ERROR => "HV_ERROR",
            HV_BUSY => "HV_BUSY",
            HV_BAD_ARGUMENT => "HV_BAD_ARGUMENT",
            HV_ILLEGAL_GUEST_STATE => "HV_ILLEGAL_GUEST_STATE",
            HV_NO_RESOURCES => "HV_NO_RESOURCES",
            HV_NO_DEVICE => "HV_NO_DEVICE",
            HV_DENIED => "HV_DENIED",
            HV_EXISTS => "HV_EXISTS",
            HV_UNSUPPORTED => "HV_UNSUPPORTED",
            _ => "HV_UNKNOWN",
        }
    }
}

impl fmt::Display for HvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code { op, code } => {
                let name = Self::code_name(*code);
                if *code == HV_DENIED {
                    write!(
                        f,
                        "{op} failed with {name} (0x{:08x}): missing com.apple.security.hypervisor entitlement; run `codesign --force --sign - --entitlements entitlements.plist <binary>`",
                        *code as u32
                    )
                } else {
                    write!(f, "{op} failed with {name} (0x{:08x})", *code as u32)
                }
            }
            Self::NullObject { op } => write!(f, "{op} returned null"),
        }
    }
}

impl std::error::Error for HvError {}
