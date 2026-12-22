use std::io;

/// Maximum pixel payload per `GuiC2h::FrameStrip` message (256 KiB).
pub const GUI_MAX_STRIP_BYTES: usize = 256 * 1024;
/// Maximum allowed window dimension (width or height in pixels).
pub const GUI_MAX_DIMENSION: u32 = 16_384;
/// Maximum UTF-8 clipboard payload (1 MiB).
pub const GUI_MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

// Linux evdev button codes used in PointerButton.
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

/// Guest -> Host GUI RPC message carried inside `VS_FRAME_GUI_C2H`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuiC2h {
    CreateWindow {
        id: u32,
        width: u32,
        height: u32,
        title: String,
        app_id: String,
        is_popup: bool,
        parent_id: u32,
        x: i32,
        y: i32,
    },
    SetTitle {
        id: u32,
        title: String,
    },
    FrameStrip {
        id: u32,
        width: u32,
        height: u32,
        y: u32,
        strip_h: u32,
        bgra: Vec<u8>,
    },
    FrameCommit {
        id: u32,
        width: u32,
        height: u32,
        scale: u8,
    },
    DestroyWindow {
        id: u32,
    },
    ClipboardSet {
        text: String,
    },
    SetFullscreen {
        id: u32,
        fullscreen: bool,
    },
}

/// Host -> Guest GUI RPC message carried inside `VS_FRAME_GUI_H2C`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuiH2c {
    Configure {
        id: u32,
        width: u32,
        height: u32,
        focused: bool,
        fullscreen: bool,
    },
    CloseWindow {
        id: u32,
    },
    PointerMotion {
        id: u32,
        x: i32,
        y: i32,
        time_ms: u32,
    },
    PointerButton {
        id: u32,
        button: u32,
        pressed: bool,
        time_ms: u32,
    },
    PointerScroll {
        id: u32,
        /// Horizontal scroll delta in tenths of a pixel (positive = right).
        dx_tenths: i32,
        /// Vertical scroll delta in tenths of a pixel (positive = down).
        dy_tenths: i32,
        time_ms: u32,
    },
    PointerEnter {
        id: u32,
        x: i32,
        y: i32,
    },
    PointerLeave {
        id: u32,
    },
    Key {
        id: u32,
        keycode: u32,
        pressed: bool,
        time_ms: u32,
    },
    Modifiers {
        id: u32,
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    Focus {
        id: u32,
        focused: bool,
    },
    ClipboardSet {
        text: String,
    },
    DisplayInfo {
        width: u32,
        height: u32,
        scale: u32,
    },
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    push_u32(out, b.len() as u32);
    out.extend_from_slice(b);
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "gui message overflow"))?;
        if end > self.buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated gui message",
            ));
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn read_u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn read_u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn read_i32(&mut self) -> io::Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn read_str(&mut self, max_len: usize) -> io::Result<String> {
        let len = self.read_u32()? as usize;
        if len > max_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "gui string exceeds maximum length",
            ));
        }
        let bytes = self.take(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn finish(self) -> io::Result<()> {
        if self.pos != self.buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected trailing gui message bytes",
            ));
        }
        Ok(())
    }
}

impl GuiC2h {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::CreateWindow {
                id,
                width,
                height,
                title,
                app_id,
                is_popup,
                parent_id,
                x,
                y,
            } => {
                out.push(1);
                push_u32(&mut out, *id);
                push_u32(&mut out, *width);
                push_u32(&mut out, *height);
                out.push(u8::from(*is_popup));
                push_u32(&mut out, *parent_id);
                push_i32(&mut out, *x);
                push_i32(&mut out, *y);
                push_str(&mut out, title);
                push_str(&mut out, app_id);
            }
            Self::SetTitle { id, title } => {
                out.push(2);
                push_u32(&mut out, *id);
                push_str(&mut out, title);
            }
            Self::FrameStrip {
                id,
                width,
                height,
                y,
                strip_h,
                bgra,
            } => {
                out.reserve(25 + bgra.len());
                out.push(3);
                push_u32(&mut out, *id);
                push_u32(&mut out, *width);
                push_u32(&mut out, *height);
                push_u32(&mut out, *y);
                push_u32(&mut out, *strip_h);
                push_u32(&mut out, bgra.len() as u32);
                out.extend_from_slice(bgra);
            }
            Self::FrameCommit {
                id,
                width,
                height,
                scale,
            } => {
                out.push(4);
                push_u32(&mut out, *id);
                push_u32(&mut out, *width);
                push_u32(&mut out, *height);
                out.push((*scale).max(1));
            }
            Self::DestroyWindow { id } => {
                out.push(5);
                push_u32(&mut out, *id);
            }
            Self::ClipboardSet { text } => {
                out.push(6);
                push_str(&mut out, text);
            }
            Self::SetFullscreen { id, fullscreen } => {
                out.push(7);
                push_u32(&mut out, *id);
                out.push(u8::from(*fullscreen));
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let mut r = Reader::new(bytes);
        match r.read_u8()? {
            1 => {
                let id = r.read_u32()?;
                let width = r.read_u32()?;
                let height = r.read_u32()?;
                if width > GUI_MAX_DIMENSION || height > GUI_MAX_DIMENSION {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "gui window dimensions exceed limit",
                    ));
                }
                let is_popup = r.read_u8()? != 0;
                let parent_id = r.read_u32()?;
                let x = r.read_i32()?;
                let y = r.read_i32()?;
                let title = r.read_str(4096)?;
                let app_id = r.read_str(1024)?;
                r.finish()?;
                Ok(Self::CreateWindow {
                    id,
                    width,
                    height,
                    title,
                    app_id,
                    is_popup,
                    parent_id,
                    x,
                    y,
                })
            }
            2 => {
                let id = r.read_u32()?;
                let title = r.read_str(4096)?;
                r.finish()?;
                Ok(Self::SetTitle { id, title })
            }
            3 => {
                let id = r.read_u32()?;
                let width = r.read_u32()?;
                let height = r.read_u32()?;
                let y = r.read_u32()?;
                let strip_h = r.read_u32()?;
                let byte_len = r.read_u32()? as usize;
                if width == 0
                    || height == 0
                    || strip_h == 0
                    || width > GUI_MAX_DIMENSION
                    || height > GUI_MAX_DIMENSION
                    || y.checked_add(strip_h).is_none_or(|end| end > height)
                    || byte_len > GUI_MAX_STRIP_BYTES
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "gui frame strip exceeds limit",
                    ));
                }
                let expected_bytes = (width as usize)
                    .checked_mul(strip_h as usize)
                    .and_then(|px| px.checked_mul(4));
                if expected_bytes != Some(byte_len) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "gui frame strip byte length does not match dimensions",
                    ));
                }
                let bgra = r.take(byte_len)?.to_vec();
                r.finish()?;
                Ok(Self::FrameStrip {
                    id,
                    width,
                    height,
                    y,
                    strip_h,
                    bgra,
                })
            }
            4 => {
                let id = r.read_u32()?;
                let width = r.read_u32()?;
                let height = r.read_u32()?;
                if width > GUI_MAX_DIMENSION || height > GUI_MAX_DIMENSION {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "gui commit dimensions exceed limit",
                    ));
                }
                let scale = if r.pos < r.buf.len() {
                    let s = r.read_u8()?;
                    if !(1..=8).contains(&s) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "gui commit scale out of range",
                        ));
                    }
                    s
                } else {
                    1
                };
                r.finish()?;
                Ok(Self::FrameCommit {
                    id,
                    width,
                    height,
                    scale,
                })
            }
            5 => {
                let id = r.read_u32()?;
                r.finish()?;
                Ok(Self::DestroyWindow { id })
            }
            6 => {
                let text = r.read_str(GUI_MAX_CLIPBOARD_BYTES)?;
                r.finish()?;
                Ok(Self::ClipboardSet { text })
            }
            7 => {
                let id = r.read_u32()?;
                let fullscreen = r.read_u8()? != 0;
                r.finish()?;
                Ok(Self::SetFullscreen { id, fullscreen })
            }
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown GuiC2h opcode {other}"),
            )),
        }
    }
}

impl GuiH2c {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Configure {
                id,
                width,
                height,
                focused,
                fullscreen,
            } => {
                out.push(1);
                push_u32(&mut out, *id);
                push_u32(&mut out, *width);
                push_u32(&mut out, *height);
                out.push(u8::from(*focused));
                out.push(u8::from(*fullscreen));
            }
            Self::CloseWindow { id } => {
                out.push(2);
                push_u32(&mut out, *id);
            }
            Self::PointerMotion { id, x, y, time_ms } => {
                out.push(3);
                push_u32(&mut out, *id);
                push_i32(&mut out, *x);
                push_i32(&mut out, *y);
                push_u32(&mut out, *time_ms);
            }
            Self::PointerButton {
                id,
                button,
                pressed,
                time_ms,
            } => {
                out.push(4);
                push_u32(&mut out, *id);
                push_u32(&mut out, *button);
                out.push(u8::from(*pressed));
                push_u32(&mut out, *time_ms);
            }
            Self::PointerScroll {
                id,
                dx_tenths,
                dy_tenths,
                time_ms,
            } => {
                out.push(5);
                push_u32(&mut out, *id);
                push_i32(&mut out, *dx_tenths);
                push_i32(&mut out, *dy_tenths);
                push_u32(&mut out, *time_ms);
            }
            Self::PointerEnter { id, x, y } => {
                out.push(6);
                push_u32(&mut out, *id);
                push_i32(&mut out, *x);
                push_i32(&mut out, *y);
            }
            Self::PointerLeave { id } => {
                out.push(7);
                push_u32(&mut out, *id);
            }
            Self::Key {
                id,
                keycode,
                pressed,
                time_ms,
            } => {
                out.push(8);
                push_u32(&mut out, *id);
                push_u32(&mut out, *keycode);
                out.push(u8::from(*pressed));
                push_u32(&mut out, *time_ms);
            }
            Self::Modifiers {
                id,
                depressed,
                latched,
                locked,
                group,
            } => {
                out.push(9);
                push_u32(&mut out, *id);
                push_u32(&mut out, *depressed);
                push_u32(&mut out, *latched);
                push_u32(&mut out, *locked);
                push_u32(&mut out, *group);
            }
            Self::Focus { id, focused } => {
                out.push(10);
                push_u32(&mut out, *id);
                out.push(u8::from(*focused));
            }
            Self::ClipboardSet { text } => {
                out.push(11);
                push_str(&mut out, text);
            }
            Self::DisplayInfo {
                width,
                height,
                scale,
            } => {
                out.push(12);
                push_u32(&mut out, *width);
                push_u32(&mut out, *height);
                push_u32(&mut out, *scale);
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let mut r = Reader::new(bytes);
        match r.read_u8()? {
            1 => {
                let id = r.read_u32()?;
                let width = r.read_u32()?;
                let height = r.read_u32()?;
                if width > GUI_MAX_DIMENSION || height > GUI_MAX_DIMENSION {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "gui configure dimensions exceed limit",
                    ));
                }
                let focused = r.read_u8()? != 0;
                let fullscreen = if r.pos < r.buf.len() {
                    r.read_u8()? != 0
                } else {
                    false
                };
                r.finish()?;
                Ok(Self::Configure {
                    id,
                    width,
                    height,
                    focused,
                    fullscreen,
                })
            }
            2 => {
                let id = r.read_u32()?;
                r.finish()?;
                Ok(Self::CloseWindow { id })
            }
            3 => {
                let msg = Self::PointerMotion {
                    id: r.read_u32()?,
                    x: r.read_i32()?,
                    y: r.read_i32()?,
                    time_ms: r.read_u32()?,
                };
                r.finish()?;
                Ok(msg)
            }
            4 => {
                let msg = Self::PointerButton {
                    id: r.read_u32()?,
                    button: r.read_u32()?,
                    pressed: r.read_u8()? != 0,
                    time_ms: r.read_u32()?,
                };
                r.finish()?;
                Ok(msg)
            }
            5 => {
                let msg = Self::PointerScroll {
                    id: r.read_u32()?,
                    dx_tenths: r.read_i32()?,
                    dy_tenths: r.read_i32()?,
                    time_ms: r.read_u32()?,
                };
                r.finish()?;
                Ok(msg)
            }
            6 => {
                let msg = Self::PointerEnter {
                    id: r.read_u32()?,
                    x: r.read_i32()?,
                    y: r.read_i32()?,
                };
                r.finish()?;
                Ok(msg)
            }
            7 => {
                let id = r.read_u32()?;
                r.finish()?;
                Ok(Self::PointerLeave { id })
            }
            8 => {
                let msg = Self::Key {
                    id: r.read_u32()?,
                    keycode: r.read_u32()?,
                    pressed: r.read_u8()? != 0,
                    time_ms: r.read_u32()?,
                };
                r.finish()?;
                Ok(msg)
            }
            9 => {
                let msg = Self::Modifiers {
                    id: r.read_u32()?,
                    depressed: r.read_u32()?,
                    latched: r.read_u32()?,
                    locked: r.read_u32()?,
                    group: r.read_u32()?,
                };
                r.finish()?;
                Ok(msg)
            }
            10 => {
                let msg = Self::Focus {
                    id: r.read_u32()?,
                    focused: r.read_u8()? != 0,
                };
                r.finish()?;
                Ok(msg)
            }
            11 => {
                let text = r.read_str(GUI_MAX_CLIPBOARD_BYTES)?;
                r.finish()?;
                Ok(Self::ClipboardSet { text })
            }
            12 => {
                let width = r.read_u32()?;
                let height = r.read_u32()?;
                let scale = r.read_u32()?;
                if width > GUI_MAX_DIMENSION || height > GUI_MAX_DIMENSION {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "gui display dimensions exceed limit",
                    ));
                }
                r.finish()?;
                Ok(Self::DisplayInfo {
                    width,
                    height,
                    scale,
                })
            }
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown GuiH2c opcode {other}"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_c2h_roundtrips_all_variants() {
        let cases = vec![
            GuiC2h::CreateWindow {
                id: 7,
                width: 800,
                height: 600,
                title: "Firefox".into(),
                app_id: "org.mozilla.firefox".into(),
                is_popup: false,
                parent_id: 0,
                x: 0,
                y: 0,
            },
            GuiC2h::SetTitle {
                id: 7,
                title: "Updated Title".into(),
            },
            GuiC2h::FrameStrip {
                id: 7,
                width: 4,
                height: 2,
                y: 0,
                strip_h: 2,
                bgra: vec![0x11; 32],
            },
            GuiC2h::FrameCommit {
                id: 7,
                width: 800,
                height: 600,
                scale: 2,
            },
            GuiC2h::DestroyWindow { id: 7 },
            GuiC2h::ClipboardSet {
                text: "hello from linux".into(),
            },
            GuiC2h::SetFullscreen {
                id: 7,
                fullscreen: true,
            },
        ];
        for msg in cases {
            let encoded = msg.encode();
            let decoded = GuiC2h::decode(&encoded).unwrap();
            assert_eq!(msg, decoded);
        }
    }

    #[test]
    fn gui_h2c_roundtrips_all_variants() {
        let cases = vec![
            GuiH2c::Configure {
                id: 1,
                width: 1024,
                height: 768,
                focused: true,
                fullscreen: true,
            },
            GuiH2c::CloseWindow { id: 1 },
            GuiH2c::PointerMotion {
                id: 1,
                x: 120,
                y: 340,
                time_ms: 99,
            },
            GuiH2c::PointerButton {
                id: 1,
                button: BTN_LEFT,
                pressed: true,
                time_ms: 100,
            },
            GuiH2c::PointerScroll {
                id: 1,
                dx_tenths: -15,
                dy_tenths: 30,
                time_ms: 101,
            },
            GuiH2c::PointerEnter {
                id: 1,
                x: 10,
                y: 20,
            },
            GuiH2c::PointerLeave { id: 1 },
            GuiH2c::Key {
                id: 1,
                keycode: 30,
                pressed: true,
                time_ms: 102,
            },
            GuiH2c::Modifiers {
                id: 1,
                depressed: 1,
                latched: 0,
                locked: 0,
                group: 0,
            },
            GuiH2c::Focus {
                id: 1,
                focused: false,
            },
            GuiH2c::ClipboardSet {
                text: "hello from macos".into(),
            },
            GuiH2c::DisplayInfo {
                width: 1920,
                height: 1080,
                scale: 2,
            },
        ];
        for msg in cases {
            let encoded = msg.encode();
            let decoded = GuiH2c::decode(&encoded).unwrap();
            assert_eq!(msg, decoded);
        }
    }

    #[test]
    fn rejects_invalid_gui_dimensions_scales_and_trailing_bytes() {
        let bad_strip = GuiC2h::FrameStrip {
            id: 1,
            width: 4,
            height: 2,
            y: 1,
            strip_h: 2,
            bgra: vec![0; 32],
        }
        .encode();
        assert!(GuiC2h::decode(&bad_strip).is_err());

        let mismatch_strip = GuiC2h::FrameStrip {
            id: 1,
            width: 4,
            height: 2,
            y: 0,
            strip_h: 2,
            bgra: vec![0; 28],
        }
        .encode();
        assert!(GuiC2h::decode(&mismatch_strip).is_err());

        let mut bad_scale = GuiC2h::FrameCommit {
            id: 1,
            width: 10,
            height: 10,
            scale: 2,
        }
        .encode();
        *bad_scale.last_mut().unwrap() = 9;
        assert!(GuiC2h::decode(&bad_scale).is_err());

        let mut trailing = GuiC2h::DestroyWindow { id: 1 }.encode();
        trailing.push(0);
        assert!(GuiC2h::decode(&trailing).is_err());

        let bad_cfg = GuiH2c::Configure {
            id: 1,
            width: GUI_MAX_DIMENSION + 1,
            height: 10,
            focused: true,
            fullscreen: false,
        }
        .encode();
        assert!(GuiH2c::decode(&bad_cfg).is_err());
    }
}
