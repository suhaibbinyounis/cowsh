//! Built-in pure-Rust Wayland compositor for `cowsh --gui`.
//!
//! Runs inside `cowsh-init` only when `wake.gui` is true. Listens on
//! `/run/cowsh/wayland-0`, handles Wayland SHM buffers (`SCM_RIGHTS` + `mmap`)
//! locally inside the guest, and exchanges compact window/frame/input messages
//! with the macOS host over `virtio-vsock` (`VS_FRAME_GUI_C2H` / `VS_FRAME_GUI_H2C`).

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::protocol::{VS_FRAME_GUI_C2H, write_vsock_frame_fd};

pub const WAYLAND_RUNTIME_DIR: &str = "/run/cowsh";
pub const WAYLAND_SOCKET_NAME: &str = "wayland-0";
pub const WAYLAND_SOCKET_PATH: &str = "/run/cowsh/wayland-0";

const GUI_MAX_STRIP_BYTES: usize = 256 * 1024;
const GUI_MAX_DIMENSION: u32 = 16_384;
const GUI_MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;
const MAX_TITLE_BYTES: usize = 4096;
const MAX_APP_ID_BYTES: usize = 1024;
const MAX_MIME_BYTES: usize = 256;
const MAX_MIMES_PER_SOURCE: usize = 64;
const MAX_SHM_POOL_BYTES: usize = 512 * 1024 * 1024;
const MAX_CLIENTS: usize = 64;
const MAX_IN_FDS: usize = 64;
const MAX_IN_BUF_BYTES: usize = 1024 * 1024;
const MAX_OUT_QUEUE: usize = 4096;
const MAX_CLIENT_OBJECTS: usize = 8192;
const MAX_PENDING_FRAME_CBS: usize = 256;
const MAX_CLIPBOARD_OPS: usize = 16;
const MAX_DISPATCH_PER_POLL: usize = 256;
const CLIP_WRITE_TAG: usize = 1usize << (usize::BITS - 1);
const WAYLAND_XAUTH_PATH: &str = "/run/cowsh/Xauthority";
const FRAME_CALLBACK_INTERVAL: Duration = Duration::from_millis(16);
const DIRTY_STRIP_ROWS: u32 = 32;

// Guest -> Host opcodes (must match crates/cowsh-vmm/src/gui_proto.rs)
const C2H_CREATE_WINDOW: u8 = 1;
const C2H_SET_TITLE: u8 = 2;
const C2H_FRAME_STRIP: u8 = 3;
const C2H_FRAME_COMMIT: u8 = 4;
const C2H_DESTROY_WINDOW: u8 = 5;
const C2H_CLIPBOARD_SET: u8 = 6;
const C2H_SET_FULLSCREEN: u8 = 7;

// Host -> Guest opcodes (must match crates/cowsh-vmm/src/gui_proto.rs)
const H2C_CONFIGURE: u8 = 1;
const H2C_CLOSE_WINDOW: u8 = 2;
const H2C_POINTER_MOTION: u8 = 3;
const H2C_POINTER_BUTTON: u8 = 4;
const H2C_POINTER_SCROLL: u8 = 5;
const H2C_POINTER_ENTER: u8 = 6;
const H2C_POINTER_LEAVE: u8 = 7;
const H2C_KEY: u8 = 8;
const H2C_MODIFIERS: u8 = 9;
const H2C_FOCUS: u8 = 10;
const H2C_CLIPBOARD_SET: u8 = 11;
const H2C_DISPLAY_INFO: u8 = 12;

// Wayland global names
const GLOBAL_COMPOSITOR: u32 = 1;
const GLOBAL_SHM: u32 = 2;
const GLOBAL_XDG_WM_BASE: u32 = 3;
const GLOBAL_SEAT: u32 = 4;
const GLOBAL_OUTPUT: u32 = 5;
const GLOBAL_DATA_DEVICE_MANAGER: u32 = 6;
const GLOBAL_SUBCOMPOSITOR: u32 = 7;
const GLOBAL_XDG_DECORATION_MANAGER: u32 = 8;
const GLOBAL_VIEWPORTER: u32 = 9;

// zxdg_toplevel_decoration_v1 mode
const ZXDG_DECORATION_MODE_SERVER_SIDE: u32 = 2;

// Wayland SHM formats
const WL_SHM_FORMAT_ARGB8888: u32 = 0;
const WL_SHM_FORMAT_XRGB8888: u32 = 1;

// Wayland seat capabilities
const WL_SEAT_CAP_POINTER: u32 = 1;
const WL_SEAT_CAP_KEYBOARD: u32 = 2;

// Server-allocated object IDs start at 0xff00_0000 per Wayland spec.
const SERVER_ID_START: u32 = 0xff00_0000;

/// Minimal valid US QWERTY XKB keymap (evdev keycodes + 8 = XKB keycodes).
/// Covers printable ASCII, Enter, Escape, Backspace, Tab, Arrows, Home/End/PgUp/PgDn,
/// Delete, Function keys F1-F12, and Shift/Ctrl/Alt/Meta/CapsLock modifiers.
const MINIMAL_US_XKB_KEYMAP: &[u8] = br#"xkb_keymap {
xkb_keycodes "evdev" {
    minimum = 8;
    maximum = 255;
    <ESC> = 9;
    <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14;
    <AE06> = 15; <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19;
    <AE11> = 20; <AE12> = 21; <BKSP> = 22; <TAB> = 23;
    <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28;
    <AD06> = 29; <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33;
    <AD11> = 34; <AD12> = 35; <RTRN> = 36; <LCTL> = 37;
    <AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42;
    <AC06> = 43; <AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47;
    <AC11> = 48; <TLDE> = 49; <LFSH> = 50; <BKSL> = 51;
    <AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56;
    <AB06> = 57; <AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61;
    <RTSH> = 62; <LALT> = 64; <SPCE> = 65; <CAPS> = 66;
    <FK01> = 67; <FK02> = 68; <FK03> = 69; <FK04> = 70; <FK05> = 71;
    <FK06> = 72; <FK07> = 73; <FK08> = 74; <FK09> = 75; <FK10> = 76;
    <FK11> = 95; <FK12> = 96; <RCTL> = 105; <RALT> = 108;
    <HOME> = 110; <UP> = 111; <PGUP> = 112; <LEFT> = 113; <RGHT> = 114;
    <END> = 115; <DOWN> = 116; <PGDN> = 117; <INS> = 118; <DELE> = 119;
    <LWIN> = 133; <RWIN> = 134;
};
xkb_types "complete" {
    virtual_modifiers NumLock,Alt,LevelThree,Super;
    type "ONE_LEVEL" {
        modifiers = none;
        level_name[Level1] = "Any";
    };
    type "TWO_LEVEL" {
        modifiers = Shift;
        map[Shift] = Level2;
        level_name[Level1] = "Base";
        level_name[Level2] = "Shift";
    };
    type "ALPHABETIC" {
        modifiers = Shift+Lock;
        map[Shift] = Level2;
        map[Lock] = Level2;
        level_name[Level1] = "Base";
        level_name[Level2] = "Caps";
    };
};
xkb_compatibility "complete" {
    interpret Any+AnyOf(all) { action = SetMods(modifiers=modMapMods,clearLocks); };
};
xkb_symbols "pc+us" {
    key <ESC>  { [ Escape ] };
    key <AE01> { [ 1, exclam ] };
    key <AE02> { [ 2, at ] };
    key <AE03> { [ 3, numbersign ] };
    key <AE04> { [ 4, dollar ] };
    key <AE05> { [ 5, percent ] };
    key <AE06> { [ 6, asciicircum ] };
    key <AE07> { [ 7, ampersand ] };
    key <AE08> { [ 8, asterisk ] };
    key <AE09> { [ 9, parenleft ] };
    key <AE10> { [ 0, parenright ] };
    key <AE11> { [ minus, underscore ] };
    key <AE12> { [ equal, plus ] };
    key <BKSP> { [ BackSpace ] };
    key <TAB>  { [ Tab, ISO_Left_Tab ] };
    key <AD01> { [ q, Q ] };
    key <AD02> { [ w, W ] };
    key <AD03> { [ e, E ] };
    key <AD04> { [ r, R ] };
    key <AD05> { [ t, T ] };
    key <AD06> { [ y, Y ] };
    key <AD07> { [ u, U ] };
    key <AD08> { [ i, I ] };
    key <AD09> { [ o, O ] };
    key <AD10> { [ p, P ] };
    key <AD11> { [ bracketleft, braceleft ] };
    key <AD12> { [ bracketright, braceright ] };
    key <RTRN> { [ Return ] };
    key <LCTL> { [ Control_L ] };
    key <AC01> { [ a, A ] };
    key <AC02> { [ s, S ] };
    key <AC03> { [ d, D ] };
    key <AC04> { [ f, F ] };
    key <AC05> { [ g, G ] };
    key <AC06> { [ h, H ] };
    key <AC07> { [ j, J ] };
    key <AC08> { [ k, K ] };
    key <AC09> { [ l, L ] };
    key <AC10> { [ semicolon, colon ] };
    key <AC11> { [ apostrophe, quotedbl ] };
    key <TLDE> { [ grave, asciitilde ] };
    key <LFSH> { [ Shift_L ] };
    key <BKSL> { [ backslash, bar ] };
    key <AB01> { [ z, Z ] };
    key <AB02> { [ x, X ] };
    key <AB03> { [ c, C ] };
    key <AB04> { [ v, V ] };
    key <AB05> { [ b, B ] };
    key <AB06> { [ n, N ] };
    key <AB07> { [ m, M ] };
    key <AB08> { [ comma, less ] };
    key <AB09> { [ period, greater ] };
    key <AB10> { [ slash, question ] };
    key <RTSH> { [ Shift_R ] };
    key <LALT> { [ Alt_L ] };
    key <SPCE> { [ space ] };
    key <CAPS> { [ Caps_Lock ] };
    key <FK01> { [ F1 ] };
    key <FK02> { [ F2 ] };
    key <FK03> { [ F3 ] };
    key <FK04> { [ F4 ] };
    key <FK05> { [ F5 ] };
    key <FK06> { [ F6 ] };
    key <FK07> { [ F7 ] };
    key <FK08> { [ F8 ] };
    key <FK09> { [ F9 ] };
    key <FK10> { [ F10 ] };
    key <FK11> { [ F11 ] };
    key <FK12> { [ F12 ] };
    key <RCTL> { [ Control_R ] };
    key <RALT> { [ Alt_R ] };
    key <HOME> { [ Home ] };
    key <UP>   { [ Up ] };
    key <PGUP> { [ Prior ] };
    key <LEFT> { [ Left ] };
    key <RGHT> { [ Right ] };
    key <END>  { [ End ] };
    key <DOWN> { [ Down ] };
    key <PGDN> { [ Next ] };
    key <INS>  { [ Insert ] };
    key <DELE> { [ Delete ] };
    key <LWIN> { [ Super_L ] };
    key <RWIN> { [ Super_R ] };
    modifier_map Shift { <LFSH>, <RTSH> };
    modifier_map Lock { <CAPS> };
    modifier_map Control { <LCTL>, <RCTL> };
    modifier_map Mod1 { <LALT>, <RALT> };
    modifier_map Mod4 { <LWIN>, <RWIN> };
};
};
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ObjectKind {
    Display,
    Registry,
    Compositor,
    Subcompositor,
    Subsurface,
    Region,
    Shm,
    ShmPool,
    Buffer,
    Surface,
    XdgWmBase,
    XdgPositioner,
    XdgSurface,
    XdgToplevel,
    XdgPopup,
    XdgDecorationManager,
    XdgToplevelDecoration,
    Seat,
    Pointer,
    Keyboard,
    Touch,
    Output,
    DataDeviceManager,
    DataDevice,
    DataSource,
    DataOffer,
    Viewporter,
    Viewport,
    Callback,
}

struct ShmPool {
    fd: Option<OwnedFd>,
    ptr: *mut u8,
    size: usize,
    shrink_sealed: bool,
}

impl ShmPool {
    fn new(fd: OwnedFd, size: usize) -> io::Result<Self> {
        if size == 0 || size > MAX_SHM_POOL_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "shm pool size out of bounds",
            ));
        }
        verify_shm_fd(&fd, size)?;
        let shrink_sealed = try_seal_shm_shrink(&fd);
        // Re-verify size after sealing (or deciding not to seal) to prevent TOCTOU truncation.
        verify_shm_fd(&fd, size)?;

        let ptr = if shrink_sealed {
            let mapped = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    size,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    fd.as_raw_fd(),
                    0,
                )
            };
            if mapped == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            mapped.cast::<u8>()
        } else {
            // Unsealed backing files can be truncated by the client at any time; avoid mmap
            // so a malicious shrink cannot deliver SIGBUS to PID 1. Read safely via pread().
            std::ptr::null_mut()
        };
        Ok(Self {
            fd: Some(fd),
            ptr,
            size,
            shrink_sealed,
        })
    }

    fn close_fd(&mut self) {
        // For shrink-sealed memfds mapped into memory, release the FD immediately.
        // For unsealed pools read via pread(), retain the FD until all referencing buffers drop.
        if self.shrink_sealed {
            self.fd = None;
        }
    }

    fn resize(&mut self, new_size: usize) -> io::Result<()> {
        if new_size <= self.size {
            return Ok(());
        }
        if new_size > MAX_SHM_POOL_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "shm pool resize exceeds limit",
            ));
        }
        let Some(fd) = self.fd.as_ref() else {
            return Ok(());
        };
        verify_shm_fd(fd, new_size)?;
        if self.shrink_sealed {
            let mapped = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    new_size,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    fd.as_raw_fd(),
                    0,
                )
            };
            if mapped == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            if !self.ptr.is_null() {
                unsafe {
                    let _ = libc::munmap(self.ptr.cast(), self.size);
                }
            }
            self.ptr = mapped.cast::<u8>();
        }
        self.size = new_size;
        Ok(())
    }

    fn copy_to_bgra(&self, buf: &BufferLayout) -> Option<Vec<u8>> {
        if buf.width == 0
            || buf.height == 0
            || buf.width > GUI_MAX_DIMENSION
            || buf.height > GUI_MAX_DIMENSION
        {
            return None;
        }
        if !matches!(buf.format, WL_SHM_FORMAT_ARGB8888 | WL_SHM_FORMAT_XRGB8888) {
            return None;
        }
        let row_bytes = (buf.width as usize).checked_mul(4)?;
        let total_src = buf
            .offset
            .checked_add(buf.stride.checked_mul(buf.height as usize)?)?;
        if total_src > self.size || buf.stride < row_bytes {
            return None;
        }
        let mut out = vec![0u8; row_bytes.checked_mul(buf.height as usize)?];
        let force_opaque = buf.format == WL_SHM_FORMAT_XRGB8888;
        for y in 0..(buf.height as usize) {
            let src_start = buf.offset + y * buf.stride;
            let dst_start = y * row_bytes;
            let dst_row = &mut out[dst_start..dst_start + row_bytes];
            if !self.ptr.is_null() {
                unsafe {
                    volatile_copy_bytes(self.ptr.add(src_start), dst_row.as_mut_ptr(), row_bytes);
                }
            } else {
                let fd = self.fd.as_ref()?.as_raw_fd();
                if !pread_exact(fd, dst_row, src_start as i64) {
                    return None;
                }
            }
            if force_opaque {
                for px in dst_row.as_chunks_mut::<4>().0 {
                    px[3] = 0xff;
                }
            }
        }
        Some(out)
    }
}

impl Drop for ShmPool {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                let _ = libc::munmap(self.ptr.cast(), self.size.max(1));
            }
        }
    }
}

fn verify_shm_fd(fd: &OwnedFd, required_size: usize) -> io::Result<()> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shm pool fd is not a regular file or memfd",
        ));
    }
    if st.st_size < 0 || (st.st_size as u64) < (required_size as u64) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shm pool backing file is smaller than requested size",
        ));
    }
    Ok(())
}

fn try_seal_shm_shrink(fd: &OwnedFd) -> bool {
    #[cfg(target_os = "linux")]
    {
        let raw = fd.as_raw_fd();
        let seals = unsafe { libc::fcntl(raw, libc::F_GET_SEALS) };
        if seals < 0 {
            return false;
        }
        if (seals & libc::F_SEAL_SHRINK) != 0 {
            return true;
        }
        if unsafe { libc::fcntl(raw, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK) } == 0 {
            let after = unsafe { libc::fcntl(raw, libc::F_GET_SEALS) };
            return after >= 0 && (after & libc::F_SEAL_SHRINK) != 0;
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = fd;
        false
    }
}

unsafe fn volatile_copy_bytes(src: *const u8, dst: *mut u8, len: usize) {
    let mut i = 0usize;
    while i < len && !(src as usize + i).is_multiple_of(8) {
        unsafe {
            std::ptr::write(dst.add(i), std::ptr::read_volatile(src.add(i)));
        }
        i += 1;
    }
    while i + 8 <= len {
        unsafe {
            let word = std::ptr::read_volatile(src.add(i).cast::<u64>());
            std::ptr::write_unaligned(dst.add(i).cast::<u64>(), word);
        }
        i += 8;
    }
    while i < len {
        unsafe {
            std::ptr::write(dst.add(i), std::ptr::read_volatile(src.add(i)));
        }
        i += 1;
    }
}

fn pread_exact(fd: RawFd, mut dst: &mut [u8], mut offset: i64) -> bool {
    while !dst.is_empty() {
        let rc = unsafe {
            libc::pread(
                fd,
                dst.as_mut_ptr().cast(),
                dst.len(),
                offset as libc::off_t,
            )
        };
        if rc > 0 {
            let n = rc as usize;
            dst = &mut dst[n..];
            offset = match offset.checked_add(n as i64) {
                Some(v) => v,
                None => return false,
            };
        } else if rc == 0 {
            return false;
        } else {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Copy)]
struct BufferLayout {
    offset: usize,
    width: u32,
    height: u32,
    stride: usize,
    format: u32,
}

#[derive(Clone)]
struct BufferState {
    pool: Rc<RefCell<ShmPool>>,
    layout: BufferLayout,
}

#[derive(Debug)]
struct SurfaceState {
    pending_buffer: Option<u32>,
    pending_buffer_set: bool,
    pending_frame_cbs: Vec<u32>,
    xdg_surface_id: Option<u32>,
    host_window_id: Option<u32>,
    subsurface_id: Option<u32>,
    children: Vec<u32>,
    buffer_scale: u32,
    dst_size: Option<(u32, u32)>,
    pending_dst_size: Option<Option<(u32, u32)>>,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Default for SurfaceState {
    fn default() -> Self {
        Self {
            pending_buffer: None,
            pending_buffer_set: false,
            pending_frame_cbs: Vec::new(),
            xdg_surface_id: None,
            host_window_id: None,
            subsurface_id: None,
            children: Vec::new(),
            buffer_scale: 1,
            dst_size: None,
            pending_dst_size: None,
            width: 0,
            height: 0,
            pixels: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct SubsurfaceState {
    surface_id: u32,
    parent_id: u32,
    x: i32,
    y: i32,
    sync: bool,
}

#[derive(Debug, Default, Clone)]
struct PositionerState {
    width: i32,
    height: i32,
    anchor_x: i32,
    anchor_y: i32,
    offset_x: i32,
    offset_y: i32,
}

#[derive(Debug)]
struct XdgSurfaceState {
    surface_id: u32,
    toplevel_id: Option<u32>,
    popup_id: Option<u32>,
    initial_configure_sent: bool,
}

#[derive(Debug)]
struct XdgToplevelState {
    surface_id: u32,
    title: String,
    app_id: String,
}

#[derive(Debug)]
struct XdgPopupState {
    surface_id: u32,
    parent_xdg_surface_id: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

struct OutboundChunk {
    bytes: Vec<u8>,
    fds: Vec<OwnedFd>,
}

struct WaylandClient {
    fd: OwnedFd,
    in_buf: Vec<u8>,
    in_fds: VecDeque<OwnedFd>,
    out_queue: VecDeque<OutboundChunk>,
    objects: HashMap<u32, ObjectKind>,
    object_versions: HashMap<u32, u32>,
    pools: HashMap<u32, Rc<RefCell<ShmPool>>>,
    buffers: HashMap<u32, BufferState>,
    surfaces: HashMap<u32, SurfaceState>,
    subsurfaces: HashMap<u32, SubsurfaceState>,
    positioners: HashMap<u32, PositionerState>,
    xdg_surfaces: HashMap<u32, XdgSurfaceState>,
    toplevels: HashMap<u32, XdgToplevelState>,
    popups: HashMap<u32, XdgPopupState>,
    decorations: HashMap<u32, u32>,
    pointers: Vec<u32>,
    keyboards: Vec<u32>,
    outputs: Vec<u32>,
    data_devices: Vec<u32>,
    data_sources: HashMap<u32, Vec<String>>,
    viewports: HashMap<u32, u32>,
    non_window_surfaces: HashSet<u32>,
    next_server_id: u32,
    overflowed: bool,
}

impl WaylandClient {
    fn new(fd: OwnedFd) -> Self {
        let mut objects = HashMap::new();
        objects.insert(1, ObjectKind::Display);
        Self {
            fd,
            in_buf: Vec::new(),
            in_fds: VecDeque::new(),
            out_queue: VecDeque::new(),
            objects,
            object_versions: HashMap::new(),
            pools: HashMap::new(),
            buffers: HashMap::new(),
            surfaces: HashMap::new(),
            subsurfaces: HashMap::new(),
            positioners: HashMap::new(),
            xdg_surfaces: HashMap::new(),
            toplevels: HashMap::new(),
            popups: HashMap::new(),
            decorations: HashMap::new(),
            pointers: Vec::new(),
            keyboards: Vec::new(),
            outputs: Vec::new(),
            data_devices: Vec::new(),
            data_sources: HashMap::new(),
            viewports: HashMap::new(),
            non_window_surfaces: HashSet::new(),
            next_server_id: SERVER_ID_START,
            overflowed: false,
        }
    }

    fn has_complete_message(&self) -> bool {
        if self.in_buf.len() < 8 {
            return false;
        }
        let size_op = u32::from_ne_bytes(self.in_buf[4..8].try_into().unwrap());
        let size = (size_op >> 16) as usize;
        size >= 8 && size.is_multiple_of(4) && self.in_buf.len() >= size
    }

    fn alloc_client_object(&mut self, obj_id: u32, kind: ObjectKind) -> bool {
        if obj_id == 0
            || obj_id >= SERVER_ID_START
            || self.objects.contains_key(&obj_id)
            || self.objects.len() >= MAX_CLIENT_OBJECTS
        {
            return false;
        }
        self.objects.insert(obj_id, kind);
        true
    }

    fn object_version(&self, obj_id: u32) -> u32 {
        self.object_versions.get(&obj_id).copied().unwrap_or(1)
    }

    fn delete_client_object(&mut self, obj_id: u32) {
        self.objects.remove(&obj_id);
        self.object_versions.remove(&obj_id);
        if obj_id < SERVER_ID_START {
            self.push_event(1, 1, &obj_id.to_ne_bytes()); // wl_display.delete_id
        }
    }

    fn alloc_server_id(&mut self) -> Option<u32> {
        if self.objects.len() >= MAX_CLIENT_OBJECTS {
            return None;
        }
        let start = self.next_server_id;
        loop {
            let id = self.next_server_id;
            self.next_server_id = self.next_server_id.wrapping_add(1).max(SERVER_ID_START);
            if !self.objects.contains_key(&id) {
                return Some(id);
            }
            if self.next_server_id == start {
                return None;
            }
        }
    }

    fn push_event(&mut self, object_id: u32, opcode: u16, body: &[u8]) {
        self.push_event_with_fds(object_id, opcode, body, Vec::new());
    }

    fn push_event_with_fds(&mut self, object_id: u32, opcode: u16, body: &[u8], fds: Vec<OwnedFd>) {
        let total = 8 + body.len();
        if !total.is_multiple_of(4) || total > 0xffff {
            return;
        }
        if self.out_queue.len() >= MAX_OUT_QUEUE {
            self.overflowed = true;
            return;
        }
        let mut msg = Vec::with_capacity(total);
        msg.extend_from_slice(&object_id.to_ne_bytes());
        let size_op = ((total as u32) << 16) | u32::from(opcode);
        msg.extend_from_slice(&size_op.to_ne_bytes());
        msg.extend_from_slice(body);
        self.out_queue.push_back(OutboundChunk { bytes: msg, fds });
    }

    fn flush(&mut self) -> io::Result<bool> {
        while let Some(front) = self.out_queue.front_mut() {
            if front.bytes.is_empty() {
                self.out_queue.pop_front();
                continue;
            }
            let sent = send_unix_chunk(self.fd.as_raw_fd(), &front.bytes, &front.fds)?;
            if sent == 0 {
                return Ok(true); // WouldBlock
            }
            // Control data (SCM_RIGHTS) is delivered on the first byte written.
            front.fds.clear();
            if sent >= front.bytes.len() {
                self.out_queue.pop_front();
            } else {
                front.bytes.drain(..sent);
            }
        }
        Ok(true)
    }

    fn has_pending_write(&self) -> bool {
        !self.out_queue.is_empty()
    }
}

struct WindowOwner {
    client_id: u32,
    surface_id: u32,
    xdg_surface_id: u32,
    toplevel_id: Option<u32>,
    popup_id: Option<u32>,
    last_w: u32,
    last_h: u32,
    last_pixels: Vec<u8>,
}

struct ClipboardRead {
    id: usize,
    client_id: u32,
    fd: OwnedFd,
    buf: Vec<u8>,
}

struct ClipboardWrite {
    id: usize,
    client_id: u32,
    fd: OwnedFd,
    data: Vec<u8>,
    off: usize,
}

pub struct WaylandServer {
    listener: OwnedFd,
    clients: HashMap<u32, WaylandClient>,
    next_client_id: u32,
    next_window_id: u32,
    next_serial: u32,
    next_clip_id: usize,
    windows: HashMap<u32, WindowOwner>,
    pending_presents: Vec<(u32, u32)>,
    pending_frame_callbacks: Vec<(u32, u32)>,
    last_frame_cb_at: Instant,
    display_width: u32,
    display_height: u32,
    display_scale: u32,
    clipboard_text: String,
    clipboard_reads: Vec<ClipboardRead>,
    clipboard_writes: Vec<ClipboardWrite>,
    xwayland: Option<Child>,
    x11_display: Option<String>,
    x11_auth: Option<String>,
    started_at: Instant,
}

impl WaylandServer {
    pub fn start(chroot_rootfs: bool) -> io::Result<Self> {
        fs::create_dir_all(WAYLAND_RUNTIME_DIR)?;
        ensure_private_runtime_dir(WAYLAND_RUNTIME_DIR)?;
        let _ = fs::remove_file(WAYLAND_SOCKET_PATH);

        let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let listener = unsafe { OwnedFd::from_raw_fd(raw) };
        set_cloexec(listener.as_raw_fd())?;
        set_nonblock(listener.as_raw_fd())?;

        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let path_bytes = WAYLAND_SOCKET_PATH.as_bytes();
        for (dst, &b) in addr.sun_path.iter_mut().zip(path_bytes.iter()) {
            *dst = b as libc::c_char;
        }
        let addr_len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
        if unsafe { libc::bind(listener.as_raw_fd(), (&raw const addr).cast(), addr_len) } != 0 {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            let sock_c = CString::new(WAYLAND_SOCKET_PATH).unwrap();
            let _ = libc::chmod(sock_c.as_ptr(), 0o600);
        }
        if unsafe { libc::listen(listener.as_raw_fd(), 16) } != 0 {
            return Err(io::Error::last_os_error());
        }

        let (xwayland, x11_display, x11_auth) = try_start_xwayland(chroot_rootfs);

        let now = Instant::now();
        Ok(Self {
            listener,
            clients: HashMap::new(),
            next_client_id: 1,
            next_window_id: 1,
            next_serial: 1,
            next_clip_id: 1,
            windows: HashMap::new(),
            pending_presents: Vec::new(),
            pending_frame_callbacks: Vec::new(),
            last_frame_cb_at: now.checked_sub(FRAME_CALLBACK_INTERVAL).unwrap_or(now),
            display_width: 1440,
            display_height: 900,
            display_scale: 1,
            clipboard_text: String::new(),
            clipboard_reads: Vec::new(),
            clipboard_writes: Vec::new(),
            xwayland,
            x11_display,
            x11_auth,
            started_at: now,
        })
    }

    pub fn x11_display(&self) -> Option<&str> {
        self.x11_display.as_deref()
    }

    pub fn x11_auth(&self) -> Option<&str> {
        self.x11_auth.as_deref()
    }

    pub fn next_poll_timeout_ms(&self) -> Option<i32> {
        if !self.pending_presents.is_empty()
            || self
                .clients
                .values()
                .any(WaylandClient::has_complete_message)
        {
            return Some(0);
        }
        if self.pending_frame_callbacks.is_empty() {
            return None;
        }
        let elapsed = self.last_frame_cb_at.elapsed();
        if elapsed >= FRAME_CALLBACK_INTERVAL {
            Some(0)
        } else {
            let rem = FRAME_CALLBACK_INTERVAL - elapsed;
            Some(rem.as_millis().clamp(1, 16) as i32)
        }
    }

    /// Appends the Wayland listener, connected client sockets, and active clipboard pipes
    /// to `pfds`. Returns `(listener_idx, client_entries, clip_entries)`.
    #[allow(clippy::type_complexity)]
    pub fn register_pollfds(
        &self,
        pfds: &mut Vec<libc::pollfd>,
    ) -> (usize, Vec<(u32, usize)>, Vec<(usize, usize)>) {
        let listener_idx = pfds.len();
        pfds.push(libc::pollfd {
            fd: self.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });

        let mut client_entries = Vec::with_capacity(self.clients.len());
        for (&cid, client) in &self.clients {
            let idx = pfds.len();
            let mut events = libc::POLLIN;
            if client.has_pending_write() {
                events |= libc::POLLOUT;
            }
            pfds.push(libc::pollfd {
                fd: client.fd.as_raw_fd(),
                events,
                revents: 0,
            });
            client_entries.push((cid, idx));
        }

        let mut clip_entries =
            Vec::with_capacity(self.clipboard_reads.len() + self.clipboard_writes.len());
        for cr in &self.clipboard_reads {
            let idx = pfds.len();
            pfds.push(libc::pollfd {
                fd: cr.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            clip_entries.push((cr.id, idx));
        }
        for cw in &self.clipboard_writes {
            let idx = pfds.len();
            pfds.push(libc::pollfd {
                fd: cw.fd.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            });
            clip_entries.push((cw.id | CLIP_WRITE_TAG, idx));
        }

        (listener_idx, client_entries, clip_entries)
    }

    pub fn service_poll_events(
        &mut self,
        pfds: &[libc::pollfd],
        listener_idx: usize,
        client_entries: &[(u32, usize)],
        clip_entries: &[(usize, usize)],
        vsock_fd: RawFd,
    ) -> io::Result<()> {
        self.check_xwayland_status();

        if pfds[listener_idx].revents & libc::POLLIN != 0 {
            self.accept_pending_clients();
        }

        let mut dead_clients = Vec::new();
        for &(cid, idx) in client_entries {
            let revents = pfds[idx].revents;
            if revents == 0 {
                if self
                    .clients
                    .get(&cid)
                    .is_some_and(WaylandClient::has_complete_message)
                {
                    let alive = self.dispatch_client_messages(cid, vsock_fd)?;
                    if !alive {
                        dead_clients.push(cid);
                    }
                }
                continue;
            }
            if revents & libc::POLLOUT != 0
                && let Some(client) = self.clients.get_mut(&cid)
                && client.flush().is_err()
            {
                dead_clients.push(cid);
                continue;
            }
            if revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                let alive = self.read_and_dispatch_client(cid, vsock_fd)?;
                if !alive {
                    dead_clients.push(cid);
                }
            }
            if self.clients.get(&cid).is_some_and(|c| c.overflowed) {
                dead_clients.push(cid);
            }
        }

        dead_clients.sort_unstable();
        dead_clients.dedup();
        for cid in dead_clients {
            self.remove_client(cid, vsock_fd);
        }

        // Present coalesced dirty frames (delta strips) and pace 60 Hz frame callbacks.
        self.flush_pending_presents(vsock_fd)?;
        self.flush_due_frame_callbacks();

        // Flush any newly queued outbound Wayland events.
        let mut flush_dead = Vec::new();
        for (&cid, client) in &mut self.clients {
            if client.overflowed || (client.has_pending_write() && client.flush().is_err()) {
                flush_dead.push(cid);
            }
        }
        for cid in flush_dead {
            self.remove_client(cid, vsock_fd);
        }

        // Drain clipboard selection read pipes and flush queued clipboard write pipes.
        let mut done_read_ids = Vec::new();
        let mut done_write_ids = Vec::new();
        for &(clip_tag, idx) in clip_entries {
            let revents = pfds[idx].revents;
            if clip_tag & CLIP_WRITE_TAG != 0 {
                if revents & (libc::POLLOUT | libc::POLLHUP | libc::POLLERR) == 0 {
                    continue;
                }
                let write_id = clip_tag & !CLIP_WRITE_TAG;
                if let Some(cw) = self.clipboard_writes.iter_mut().find(|w| w.id == write_id) {
                    let mut finished = false;
                    while cw.off < cw.data.len() {
                        let rc = unsafe {
                            libc::write(
                                cw.fd.as_raw_fd(),
                                cw.data[cw.off..].as_ptr().cast(),
                                cw.data.len() - cw.off,
                            )
                        };
                        if rc > 0 {
                            cw.off += rc as usize;
                        } else if rc == 0 {
                            finished = true;
                            break;
                        } else {
                            let err = io::Error::last_os_error();
                            if err.kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            if err.kind() != io::ErrorKind::WouldBlock {
                                finished = true;
                            }
                            break;
                        }
                    }
                    if finished || cw.off >= cw.data.len() {
                        done_write_ids.push(write_id);
                    }
                }
                continue;
            }
            if revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
                continue;
            }
            let read_id = clip_tag;
            if let Some(cr) = self.clipboard_reads.iter_mut().find(|r| r.id == read_id) {
                let mut tmp = [0u8; 4096];
                loop {
                    let rc = unsafe {
                        libc::read(cr.fd.as_raw_fd(), tmp.as_mut_ptr().cast(), tmp.len())
                    };
                    if rc > 0 {
                        let avail = GUI_MAX_CLIPBOARD_BYTES.saturating_sub(cr.buf.len());
                        let take = (rc as usize).min(avail);
                        cr.buf.extend_from_slice(&tmp[..take]);
                        if cr.buf.len() >= GUI_MAX_CLIPBOARD_BYTES {
                            done_read_ids.push(read_id);
                            break;
                        }
                    } else if rc == 0 {
                        done_read_ids.push(read_id);
                        break;
                    } else {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        if err.kind() != io::ErrorKind::WouldBlock {
                            done_read_ids.push(read_id);
                        }
                        break;
                    }
                }
            }
        }
        if !done_write_ids.is_empty() {
            self.clipboard_writes
                .retain(|cw| !done_write_ids.contains(&cw.id));
        }
        for read_id in done_read_ids {
            if let Some(pos) = self.clipboard_reads.iter().position(|r| r.id == read_id) {
                let cr = self.clipboard_reads.swap_remove(pos);
                if let Ok(text) = String::from_utf8(cr.buf)
                    && !text.is_empty()
                {
                    self.clipboard_text = text.clone();
                    let payload = encode_c2h_clipboard_set(&text);
                    let _ = write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload);
                }
            }
        }

        Ok(())
    }

    fn check_xwayland_status(&mut self) {
        let exited = match self.xwayland.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(_)) => true,
                Ok(None) => false,
                Err(err) => err.raw_os_error() == Some(libc::ECHILD),
            },
            None => false,
        };
        if exited {
            self.xwayland = None;
            self.x11_display = None;
            self.x11_auth = None;
            let _ = fs::remove_file(WAYLAND_XAUTH_PATH);
        }
    }

    pub fn handle_h2c_frame(&mut self, payload: &[u8]) {
        let Some(&op) = payload.first() else {
            return;
        };
        let mut r = RpcReader::new(&payload[1..]);
        match op {
            H2C_CONFIGURE => {
                let (Some(id), Some(w), Some(h), Some(focused)) =
                    (r.u32(), r.u32(), r.u32(), r.u8())
                else {
                    return;
                };
                let fullscreen = r.u8().unwrap_or(0) != 0;
                self.send_toplevel_configure(id, w, h, focused != 0, fullscreen);
            }
            H2C_CLOSE_WINDOW => {
                let Some(id) = r.u32() else { return };
                self.send_toplevel_close(id);
            }
            H2C_POINTER_MOTION => {
                let (Some(id), Some(x), Some(y), Some(time_ms)) =
                    (r.u32(), r.i32(), r.i32(), r.u32())
                else {
                    return;
                };
                self.dispatch_pointer_motion(id, x, y, time_ms);
            }
            H2C_POINTER_BUTTON => {
                let (Some(id), Some(button), Some(pressed), Some(time_ms)) =
                    (r.u32(), r.u32(), r.u8(), r.u32())
                else {
                    return;
                };
                self.dispatch_pointer_button(id, button, pressed != 0, time_ms);
            }
            H2C_POINTER_SCROLL => {
                let (Some(id), Some(dx_tenths), Some(dy_tenths), Some(time_ms)) =
                    (r.u32(), r.i32(), r.i32(), r.u32())
                else {
                    return;
                };
                self.dispatch_pointer_scroll(id, dx_tenths, dy_tenths, time_ms);
            }
            H2C_POINTER_ENTER => {
                let (Some(id), Some(x), Some(y)) = (r.u32(), r.i32(), r.i32()) else {
                    return;
                };
                self.dispatch_pointer_enter(id, x, y);
            }
            H2C_POINTER_LEAVE => {
                let Some(id) = r.u32() else { return };
                self.dispatch_pointer_leave(id);
            }
            H2C_KEY => {
                let (Some(id), Some(keycode), Some(pressed), Some(time_ms)) =
                    (r.u32(), r.u32(), r.u8(), r.u32())
                else {
                    return;
                };
                self.dispatch_key(id, keycode, pressed != 0, time_ms);
            }
            H2C_MODIFIERS => {
                let (Some(id), Some(dep), Some(lat), Some(loc), Some(grp)) =
                    (r.u32(), r.u32(), r.u32(), r.u32(), r.u32())
                else {
                    return;
                };
                self.dispatch_modifiers(id, dep, lat, loc, grp);
            }
            H2C_FOCUS => {
                let (Some(id), Some(focused)) = (r.u32(), r.u8()) else {
                    return;
                };
                self.dispatch_focus(id, focused != 0);
            }
            H2C_CLIPBOARD_SET => {
                let Some(text) = r.string() else { return };
                self.clipboard_text = text;
                self.broadcast_clipboard_offer();
            }
            H2C_DISPLAY_INFO => {
                let (Some(w), Some(h), Some(scale)) = (r.u32(), r.u32(), r.u32()) else {
                    return;
                };
                self.display_width = w.clamp(320, GUI_MAX_DIMENSION);
                self.display_height = h.clamp(240, GUI_MAX_DIMENSION);
                self.display_scale = scale.clamp(1, 4);
                let disp_w = self.display_width;
                let disp_h = self.display_height;
                let disp_scale = self.display_scale;
                for client in self.clients.values_mut() {
                    let outs = client.outputs.clone();
                    for out_id in outs {
                        let out_ver = client.object_version(out_id);
                        let mut mode = WlWriter::new();
                        mode.u32(3); // current | preferred
                        mode.i32((disp_w.saturating_mul(disp_scale)) as i32);
                        mode.i32((disp_h.saturating_mul(disp_scale)) as i32);
                        mode.i32(60_000);
                        client.push_event(out_id, 1, &mode.buf);
                        if out_ver >= 2 {
                            client.push_event(out_id, 3, &(disp_scale as i32).to_ne_bytes());
                            client.push_event(out_id, 2, &[]);
                        }
                    }
                }
            }
            _ => {}
        }
        // Flush any events queued by H2C dispatch.
        for client in self.clients.values_mut() {
            if client.has_pending_write() {
                let _ = client.flush();
            }
        }
    }

    fn next_serial(&mut self) -> u32 {
        let s = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        s
    }

    fn now_ms(&self) -> u32 {
        self.started_at.elapsed().as_millis() as u32
    }

    fn accept_pending_clients(&mut self) {
        loop {
            let raw = unsafe {
                libc::accept(
                    self.listener.as_raw_fd(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if raw < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            if set_cloexec(fd.as_raw_fd()).is_err() || set_nonblock(fd.as_raw_fd()).is_err() {
                continue;
            }
            if self.clients.len() >= MAX_CLIENTS {
                drop(fd);
                continue;
            }
            let cid = self.next_client_id;
            self.next_client_id = self.next_client_id.wrapping_add(1).max(1);
            self.clients.insert(cid, WaylandClient::new(fd));
        }
    }

    fn next_clip_id(&mut self) -> usize {
        let id = self.next_clip_id & !CLIP_WRITE_TAG;
        self.next_clip_id = (self.next_clip_id.wrapping_add(1) & !CLIP_WRITE_TAG).max(1);
        id.max(1)
    }

    fn remove_client(&mut self, cid: u32, vsock_fd: RawFd) {
        self.clients.remove(&cid);
        self.pending_presents.retain(|&(c, _)| c != cid);
        self.pending_frame_callbacks.retain(|&(c, _)| c != cid);
        self.clipboard_reads.retain(|cr| cr.client_id != cid);
        self.clipboard_writes.retain(|cw| cw.client_id != cid);
        let owned_wins: Vec<u32> = self
            .windows
            .iter()
            .filter(|(_, owner)| owner.client_id == cid)
            .map(|(&wid, _)| wid)
            .collect();
        for wid in owned_wins {
            self.windows.remove(&wid);
            let payload = encode_c2h_destroy_window(wid);
            let _ = write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload);
        }
    }

    fn read_and_dispatch_client(&mut self, cid: u32, vsock_fd: RawFd) -> io::Result<bool> {
        let mut buf = [0u8; 16 * 1024];
        for _ in 0..MAX_DISPATCH_PER_POLL {
            let Some(client) = self.clients.get_mut(&cid) else {
                return Ok(false);
            };
            let mut new_fds = Vec::new();
            let n = match recv_unix_chunk(client.fd.as_raw_fd(), &mut buf, &mut new_fds) {
                Ok(status) => status,
                Err(_) => return Ok(false),
            };
            if client.in_fds.len().saturating_add(new_fds.len()) > MAX_IN_FDS {
                return Ok(false);
            }
            for fd in new_fds {
                client.in_fds.push_back(fd);
            }
            match n {
                RecvStatus::Data(len) => {
                    if client.in_buf.len().saturating_add(len) > MAX_IN_BUF_BYTES {
                        return Ok(false);
                    }
                    client.in_buf.extend_from_slice(&buf[..len]);
                }
                RecvStatus::WouldBlock => break,
                RecvStatus::Eof => return Ok(false),
            }
        }
        self.dispatch_client_messages(cid, vsock_fd)
    }

    fn dispatch_client_messages(&mut self, cid: u32, vsock_fd: RawFd) -> io::Result<bool> {
        for _ in 0..MAX_DISPATCH_PER_POLL {
            let msg = {
                let Some(client) = self.clients.get_mut(&cid) else {
                    return Ok(false);
                };
                if client.overflowed {
                    return Ok(false);
                }
                if client.in_buf.len() < 8 {
                    break;
                }
                let obj_id = u32::from_ne_bytes(client.in_buf[0..4].try_into().unwrap());
                let size_op = u32::from_ne_bytes(client.in_buf[4..8].try_into().unwrap());
                let opcode = (size_op & 0xffff) as u16;
                let size = (size_op >> 16) as usize;
                if size < 8 || !size.is_multiple_of(4) {
                    return Ok(false);
                }
                if client.in_buf.len() < size {
                    break;
                }
                let body = client.in_buf[8..size].to_vec();
                client.in_buf.drain(..size);
                (obj_id, opcode, body)
            };
            self.handle_wl_request(cid, msg.0, msg.1, &msg.2, vsock_fd)?;
        }
        Ok(self.clients.get(&cid).is_some_and(|c| !c.overflowed))
    }

    fn handle_wl_request(
        &mut self,
        cid: u32,
        obj_id: u32,
        opcode: u16,
        body: &[u8],
        vsock_fd: RawFd,
    ) -> io::Result<()> {
        let kind = match self.clients.get(&cid).and_then(|c| c.objects.get(&obj_id)) {
            Some(k) => k.clone(),
            None => return Ok(()),
        };
        let mut r = WlReader::new(body);
        match kind {
            ObjectKind::Display => match opcode {
                0 => {
                    // wl_display.sync(callback: new_id)
                    let Some(cb_id) = r.u32() else { return Ok(()) };
                    if cb_id == 0 || cb_id >= SERVER_ID_START {
                        return Ok(());
                    }
                    let serial = self.next_serial();
                    if let Some(c) = self.clients.get_mut(&cid)
                        && !c.objects.contains_key(&cb_id)
                    {
                        c.push_event(cb_id, 0, &serial.to_ne_bytes()); // wl_callback.done
                        c.push_event(1, 1, &cb_id.to_ne_bytes()); // wl_display.delete_id
                    }
                }
                1 => {
                    // wl_display.get_registry(registry: new_id)
                    let Some(reg_id) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.alloc_client_object(reg_id, ObjectKind::Registry)
                    {
                        for &(name, iface, ver) in &[
                            (GLOBAL_COMPOSITOR, "wl_compositor", 4u32),
                            (GLOBAL_SUBCOMPOSITOR, "wl_subcompositor", 1u32),
                            (GLOBAL_SHM, "wl_shm", 1u32),
                            (GLOBAL_XDG_WM_BASE, "xdg_wm_base", 2u32),
                            (
                                GLOBAL_XDG_DECORATION_MANAGER,
                                "zxdg_decoration_manager_v1",
                                1u32,
                            ),
                            (GLOBAL_SEAT, "wl_seat", 5u32),
                            (GLOBAL_OUTPUT, "wl_output", 3u32),
                            (GLOBAL_DATA_DEVICE_MANAGER, "wl_data_device_manager", 3u32),
                            (GLOBAL_VIEWPORTER, "wp_viewporter", 1u32),
                        ] {
                            let mut ev = WlWriter::new();
                            ev.u32(name);
                            ev.string(iface);
                            ev.u32(ver);
                            c.push_event(reg_id, 0, &ev.buf); // wl_registry.global
                        }
                    }
                }
                _ => {}
            },
            ObjectKind::Registry => {
                if opcode == 0 {
                    // wl_registry.bind(name: u32, interface: string, version: u32, id: new_id)
                    let (Some(name), Some(iface), Some(ver), Some(new_id)) =
                        (r.u32(), r.string(), r.u32(), r.u32())
                    else {
                        return Ok(());
                    };
                    let expected_iface = match name {
                        GLOBAL_COMPOSITOR => "wl_compositor",
                        GLOBAL_SUBCOMPOSITOR => "wl_subcompositor",
                        GLOBAL_SHM => "wl_shm",
                        GLOBAL_XDG_WM_BASE => "xdg_wm_base",
                        GLOBAL_XDG_DECORATION_MANAGER => "zxdg_decoration_manager_v1",
                        GLOBAL_SEAT => "wl_seat",
                        GLOBAL_OUTPUT => "wl_output",
                        GLOBAL_DATA_DEVICE_MANAGER => "wl_data_device_manager",
                        GLOBAL_VIEWPORTER => "wp_viewporter",
                        _ => return Ok(()),
                    };
                    if iface != expected_iface {
                        return Ok(());
                    }
                    let disp_w = self.display_width;
                    let disp_h = self.display_height;
                    let disp_scale = self.display_scale;
                    if let Some(c) = self.clients.get_mut(&cid) {
                        match name {
                            GLOBAL_COMPOSITOR => {
                                if c.alloc_client_object(new_id, ObjectKind::Compositor) {
                                    c.object_versions.insert(new_id, ver.clamp(1, 4));
                                }
                            }
                            GLOBAL_SHM => {
                                if c.alloc_client_object(new_id, ObjectKind::Shm) {
                                    c.object_versions.insert(new_id, 1);
                                    c.push_event(new_id, 0, &WL_SHM_FORMAT_ARGB8888.to_ne_bytes());
                                    c.push_event(new_id, 0, &WL_SHM_FORMAT_XRGB8888.to_ne_bytes());
                                }
                            }
                            GLOBAL_XDG_WM_BASE => {
                                if c.alloc_client_object(new_id, ObjectKind::XdgWmBase) {
                                    c.object_versions.insert(new_id, ver.clamp(1, 2));
                                }
                            }
                            GLOBAL_SEAT => {
                                if c.alloc_client_object(new_id, ObjectKind::Seat) {
                                    let bound_ver = ver.clamp(1, 5);
                                    c.object_versions.insert(new_id, bound_ver);
                                    let caps = WL_SEAT_CAP_POINTER | WL_SEAT_CAP_KEYBOARD;
                                    c.push_event(new_id, 0, &caps.to_ne_bytes()); // capabilities (v1+)
                                    if bound_ver >= 2 {
                                        let mut name_ev = WlWriter::new();
                                        name_ev.string("seat0");
                                        c.push_event(new_id, 1, &name_ev.buf); // name (v2+)
                                    }
                                }
                            }
                            GLOBAL_OUTPUT => {
                                if c.alloc_client_object(new_id, ObjectKind::Output) {
                                    let bound_ver = ver.clamp(1, 3);
                                    c.object_versions.insert(new_id, bound_ver);
                                    c.outputs.push(new_id);
                                    // wl_output.geometry(x, y, phys_w, phys_h, subpixel, make, model, transform)
                                    let mut geo = WlWriter::new();
                                    geo.i32(0);
                                    geo.i32(0);
                                    geo.i32((disp_w / 4) as i32);
                                    geo.i32((disp_h / 4) as i32);
                                    geo.i32(0); // unknown subpixel
                                    geo.string("cowsh");
                                    geo.string("macOS Display");
                                    geo.i32(0); // normal transform
                                    c.push_event(new_id, 0, &geo.buf);
                                    // wl_output.mode(flags, width, height, refresh) in physical pixels
                                    let mut mode = WlWriter::new();
                                    mode.u32(3); // current | preferred
                                    mode.i32((disp_w.saturating_mul(disp_scale)) as i32);
                                    mode.i32((disp_h.saturating_mul(disp_scale)) as i32);
                                    mode.i32(60_000);
                                    c.push_event(new_id, 1, &mode.buf);
                                    if bound_ver >= 2 {
                                        // wl_output.scale(factor) (v2+)
                                        c.push_event(new_id, 3, &(disp_scale as i32).to_ne_bytes());
                                        // wl_output.done() (v2+)
                                        c.push_event(new_id, 2, &[]);
                                    }
                                    // Notify any already-created surfaces that they are on this output
                                    // so GTK/Firefox/Qt adopt the HiDPI scale factor.
                                    let existing_surfaces: Vec<u32> =
                                        c.surfaces.keys().copied().collect();
                                    for sid in existing_surfaces {
                                        c.push_event(sid, 0, &new_id.to_ne_bytes()); // wl_surface.enter
                                    }
                                }
                            }
                            GLOBAL_DATA_DEVICE_MANAGER => {
                                if c.alloc_client_object(new_id, ObjectKind::DataDeviceManager) {
                                    c.object_versions.insert(new_id, ver.clamp(1, 3));
                                }
                            }
                            GLOBAL_SUBCOMPOSITOR => {
                                if c.alloc_client_object(new_id, ObjectKind::Subcompositor) {
                                    c.object_versions.insert(new_id, 1);
                                }
                            }
                            GLOBAL_XDG_DECORATION_MANAGER => {
                                if c.alloc_client_object(new_id, ObjectKind::XdgDecorationManager) {
                                    c.object_versions.insert(new_id, 1);
                                }
                            }
                            GLOBAL_VIEWPORTER
                                if c.alloc_client_object(new_id, ObjectKind::Viewporter) =>
                            {
                                c.object_versions.insert(new_id, 1);
                            }
                            _ => {}
                        }
                    }
                }
            }
            ObjectKind::Compositor => match opcode {
                0 => {
                    // create_surface(id)
                    let Some(sid) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.alloc_client_object(sid, ObjectKind::Surface)
                    {
                        c.surfaces.insert(sid, SurfaceState::default());
                        let outs = c.outputs.clone();
                        for out_id in outs {
                            c.push_event(sid, 0, &out_id.to_ne_bytes()); // wl_surface.enter
                        }
                    }
                }
                1 => {
                    // create_region(id)
                    let Some(rid) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.alloc_client_object(rid, ObjectKind::Region);
                    }
                }
                _ => {}
            },
            ObjectKind::Subcompositor => match opcode {
                0 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.delete_client_object(obj_id);
                    }
                }
                1 => {
                    // get_subsurface(id, surface, parent)
                    let (Some(sub_id), Some(surf_id), Some(parent_id)) =
                        (r.u32(), r.u32(), r.u32())
                    else {
                        return Ok(());
                    };
                    if surf_id == parent_id {
                        return Ok(());
                    }
                    if let Some(c) = self.clients.get_mut(&cid) {
                        if !c.surfaces.contains_key(&surf_id)
                            || !c.surfaces.contains_key(&parent_id)
                        {
                            return Ok(());
                        }
                        if c.surfaces
                            .get(&surf_id)
                            .is_some_and(|s| s.subsurface_id.is_some())
                        {
                            return Ok(());
                        }
                        // Reject cycles: walk parent ancestors to ensure surf_id is not above parent_id.
                        let mut cur = parent_id;
                        let mut seen = HashSet::new();
                        let mut depth = 0usize;
                        while depth < 64 && seen.insert(cur) {
                            let Some(psub_id) = c.surfaces.get(&cur).and_then(|s| s.subsurface_id)
                            else {
                                break;
                            };
                            let Some(psub) = c.subsurfaces.get(&psub_id) else {
                                break;
                            };
                            if psub.parent_id == surf_id {
                                return Ok(());
                            }
                            cur = psub.parent_id;
                            depth += 1;
                        }
                        if depth >= 64 {
                            return Ok(());
                        }
                        if !c.alloc_client_object(sub_id, ObjectKind::Subsurface) {
                            return Ok(());
                        }
                        c.subsurfaces.insert(
                            sub_id,
                            SubsurfaceState {
                                surface_id: surf_id,
                                parent_id,
                                x: 0,
                                y: 0,
                                sync: true,
                            },
                        );
                        if let Some(surf) = c.surfaces.get_mut(&surf_id) {
                            surf.subsurface_id = Some(sub_id);
                        }
                        if let Some(parent) = c.surfaces.get_mut(&parent_id)
                            && !parent.children.contains(&sub_id)
                        {
                            parent.children.push(sub_id);
                        }
                    }
                }
                _ => {}
            },
            ObjectKind::Subsurface => match opcode {
                0 => {
                    // destroy
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.delete_client_object(obj_id);
                        if let Some(sub) = c.subsurfaces.remove(&obj_id) {
                            if let Some(surf) = c.surfaces.get_mut(&sub.surface_id) {
                                surf.subsurface_id = None;
                            }
                            if let Some(parent) = c.surfaces.get_mut(&sub.parent_id) {
                                parent.children.retain(|&id| id != obj_id);
                            }
                        }
                    }
                }
                1 => {
                    // set_position(x, y)
                    if let (Some(x), Some(y)) = (r.i32(), r.i32())
                        && let Some(c) = self.clients.get_mut(&cid)
                        && let Some(sub) = c.subsurfaces.get_mut(&obj_id)
                    {
                        sub.x = x;
                        sub.y = y;
                    }
                }
                2 => {
                    // place_above(sibling)
                    if let Some(sibling_surf_id) = r.u32()
                        && let Some(c) = self.clients.get_mut(&cid)
                        && let Some(parent_id) = c.subsurfaces.get(&obj_id).map(|s| s.parent_id)
                    {
                        let sibling_sub_id = c
                            .surfaces
                            .get(&sibling_surf_id)
                            .and_then(|s| s.subsurface_id);
                        if let Some(parent) = c.surfaces.get_mut(&parent_id) {
                            parent.children.retain(|&id| id != obj_id);
                            if sibling_surf_id == parent_id {
                                parent.children.insert(0, obj_id);
                            } else if let Some(sib_sub) = sibling_sub_id
                                && let Some(pos) =
                                    parent.children.iter().position(|&id| id == sib_sub)
                            {
                                parent.children.insert(pos + 1, obj_id);
                            } else {
                                parent.children.push(obj_id);
                            }
                        }
                    }
                }
                3 => {
                    // place_below(sibling)
                    if let Some(sibling_surf_id) = r.u32()
                        && let Some(c) = self.clients.get_mut(&cid)
                        && let Some(parent_id) = c.subsurfaces.get(&obj_id).map(|s| s.parent_id)
                    {
                        let sibling_sub_id = c
                            .surfaces
                            .get(&sibling_surf_id)
                            .and_then(|s| s.subsurface_id);
                        if let Some(parent) = c.surfaces.get_mut(&parent_id) {
                            parent.children.retain(|&id| id != obj_id);
                            if let Some(sib_sub) = sibling_sub_id
                                && let Some(pos) =
                                    parent.children.iter().position(|&id| id == sib_sub)
                            {
                                parent.children.insert(pos, obj_id);
                            } else {
                                parent.children.insert(0, obj_id);
                            }
                        }
                    }
                }
                4 => {
                    // set_sync()
                    if let Some(c) = self.clients.get_mut(&cid)
                        && let Some(sub) = c.subsurfaces.get_mut(&obj_id)
                    {
                        sub.sync = true;
                    }
                }
                5 => {
                    // set_desync()
                    if let Some(c) = self.clients.get_mut(&cid)
                        && let Some(sub) = c.subsurfaces.get_mut(&obj_id)
                    {
                        sub.sync = false;
                    }
                }
                _ => {}
            },
            ObjectKind::Region => {
                if opcode == 0
                    && let Some(c) = self.clients.get_mut(&cid)
                {
                    c.delete_client_object(obj_id);
                }
            }
            ObjectKind::Shm => {
                if opcode == 0 {
                    // Always pop and drop any accompanying FD even if arguments are malformed.
                    let popped_fd = self
                        .clients
                        .get_mut(&cid)
                        .and_then(|c| c.in_fds.pop_front());
                    // create_pool(id: new_id, fd: fd, size: i32)
                    let (Some(pool_id), Some(size)) = (r.u32(), r.i32()) else {
                        return Ok(());
                    };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && let Some(fd) = popped_fd
                        && size > 0
                        && let Ok(pool) = ShmPool::new(fd, size as usize)
                        && c.alloc_client_object(pool_id, ObjectKind::ShmPool)
                    {
                        c.pools.insert(pool_id, Rc::new(RefCell::new(pool)));
                    }
                }
            }
            ObjectKind::ShmPool => match opcode {
                0 => {
                    // create_buffer(id, offset, width, height, stride, format)
                    let (
                        Some(buf_id),
                        Some(offset),
                        Some(width),
                        Some(height),
                        Some(stride),
                        Some(format),
                    ) = (r.u32(), r.i32(), r.i32(), r.i32(), r.i32(), r.u32())
                    else {
                        return Ok(());
                    };
                    let min_stride = i64::from(width).checked_mul(4);
                    if offset >= 0
                        && width > 0
                        && height > 0
                        && (width as u32) <= GUI_MAX_DIMENSION
                        && (height as u32) <= GUI_MAX_DIMENSION
                        && min_stride.is_some_and(|ms| i64::from(stride) >= ms)
                        && matches!(format, WL_SHM_FORMAT_ARGB8888 | WL_SHM_FORMAT_XRGB8888)
                        && let Some(c) = self.clients.get_mut(&cid)
                        && let Some(pool) = c.pools.get(&obj_id).cloned()
                        && c.alloc_client_object(buf_id, ObjectKind::Buffer)
                    {
                        c.buffers.insert(
                            buf_id,
                            BufferState {
                                pool,
                                layout: BufferLayout {
                                    offset: offset as usize,
                                    width: width as u32,
                                    height: height as u32,
                                    stride: stride as usize,
                                    format,
                                },
                            },
                        );
                    }
                }
                1 => {
                    // destroy (existing wl_buffers keep the pool alive via Rc; drop FD if sealed)
                    if let Some(c) = self.clients.get_mut(&cid) {
                        if let Some(pool) = c.pools.remove(&obj_id) {
                            pool.borrow_mut().close_fd();
                        }
                        c.delete_client_object(obj_id);
                    }
                }
                2 => {
                    // resize(size)
                    let Some(new_size) = r.i32() else {
                        return Ok(());
                    };
                    if new_size > 0
                        && let Some(c) = self.clients.get_mut(&cid)
                        && let Some(pool) = c.pools.get(&obj_id)
                    {
                        let _ = pool.borrow_mut().resize(new_size as usize);
                    }
                }
                _ => {}
            },
            ObjectKind::Buffer => {
                if opcode == 0
                    && let Some(c) = self.clients.get_mut(&cid)
                {
                    c.buffers.remove(&obj_id);
                    c.delete_client_object(obj_id);
                }
            }
            ObjectKind::Surface => match opcode {
                0 => {
                    // destroy
                    let host_wid = self.clients.get_mut(&cid).and_then(|c| {
                        c.delete_client_object(obj_id);
                        c.non_window_surfaces.remove(&obj_id);
                        c.viewports.retain(|_, &mut sid| sid != obj_id);
                        let xdg_ids: Vec<u32> = c
                            .xdg_surfaces
                            .iter()
                            .filter(|(_, xs)| xs.surface_id == obj_id)
                            .map(|(&id, _)| id)
                            .collect();
                        for xid in xdg_ids {
                            if let Some(xs) = c.xdg_surfaces.remove(&xid) {
                                if let Some(tl_id) = xs.toplevel_id {
                                    c.toplevels.remove(&tl_id);
                                    c.decorations.retain(|_, &mut t| t != tl_id);
                                }
                                if let Some(pop_id) = xs.popup_id {
                                    c.popups.remove(&pop_id);
                                }
                            }
                        }
                        let removed = c.surfaces.remove(&obj_id)?;
                        if let Some(sub_id) = removed.subsurface_id
                            && let Some(sub) = c.subsurfaces.remove(&sub_id)
                            && let Some(parent) = c.surfaces.get_mut(&sub.parent_id)
                        {
                            parent.children.retain(|&id| id != sub_id);
                        }
                        for child_sub in removed.children {
                            if let Some(sub) = c.subsurfaces.remove(&child_sub)
                                && let Some(cs) = c.surfaces.get_mut(&sub.surface_id)
                            {
                                cs.subsurface_id = None;
                            }
                        }
                        removed.host_window_id
                    });
                    if let Some(wid) = host_wid {
                        self.windows.remove(&wid);
                        let payload = encode_c2h_destroy_window(wid);
                        let _ = write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload);
                    }
                }
                1 => {
                    // attach(buffer: object, x: i32, y: i32)
                    let Some(buf_id) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && let Some(surf) = c.surfaces.get_mut(&obj_id)
                    {
                        surf.pending_buffer = if buf_id == 0 { None } else { Some(buf_id) };
                        surf.pending_buffer_set = true;
                    }
                }
                3 => {
                    // frame(callback: new_id)
                    let Some(cb_id) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && let Some(surf) = c.surfaces.get(&obj_id)
                        && surf.pending_frame_cbs.len() < MAX_PENDING_FRAME_CBS
                        && c.alloc_client_object(cb_id, ObjectKind::Callback)
                        && let Some(surf) = c.surfaces.get_mut(&obj_id)
                    {
                        surf.pending_frame_cbs.push(cb_id);
                    }
                }
                6 => {
                    // commit()
                    self.handle_surface_commit(cid, obj_id, vsock_fd)?;
                }
                8 => {
                    // set_buffer_scale(scale: i32)
                    if let Some(scale) = r.i32()
                        && scale > 0
                        && let Some(c) = self.clients.get_mut(&cid)
                        && let Some(surf) = c.surfaces.get_mut(&obj_id)
                    {
                        surf.buffer_scale = (scale as u32).clamp(1, 4);
                    }
                }
                _ => {}
            },
            ObjectKind::XdgWmBase => match opcode {
                0 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.delete_client_object(obj_id);
                    }
                }
                1 => {
                    // create_positioner(id)
                    let Some(pid) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.alloc_client_object(pid, ObjectKind::XdgPositioner)
                    {
                        c.positioners.insert(pid, PositionerState::default());
                    }
                }
                2 => {
                    // get_xdg_surface(id, surface)
                    let (Some(xdg_id), Some(surf_id)) = (r.u32(), r.u32()) else {
                        return Ok(());
                    };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.surfaces.contains_key(&surf_id)
                        && c.alloc_client_object(xdg_id, ObjectKind::XdgSurface)
                    {
                        c.xdg_surfaces.insert(
                            xdg_id,
                            XdgSurfaceState {
                                surface_id: surf_id,
                                toplevel_id: None,
                                popup_id: None,
                                initial_configure_sent: false,
                            },
                        );
                        if let Some(s) = c.surfaces.get_mut(&surf_id) {
                            s.xdg_surface_id = Some(xdg_id);
                        }
                    }
                }
                _ => {}
            },
            ObjectKind::XdgPositioner => match opcode {
                0 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.positioners.remove(&obj_id);
                        c.delete_client_object(obj_id);
                    }
                }
                1 => {
                    // set_size(width, height)
                    if let (Some(w), Some(h)) = (r.i32(), r.i32())
                        && let Some(p) = self
                            .clients
                            .get_mut(&cid)
                            .and_then(|c| c.positioners.get_mut(&obj_id))
                    {
                        p.width = w;
                        p.height = h;
                    }
                }
                2 => {
                    // set_anchor_rect(x, y, width, height)
                    if let (Some(x), Some(y)) = (r.i32(), r.i32())
                        && let Some(p) = self
                            .clients
                            .get_mut(&cid)
                            .and_then(|c| c.positioners.get_mut(&obj_id))
                    {
                        p.anchor_x = x;
                        p.anchor_y = y;
                    }
                }
                6 => {
                    // set_offset(x, y)
                    if let (Some(x), Some(y)) = (r.i32(), r.i32())
                        && let Some(p) = self
                            .clients
                            .get_mut(&cid)
                            .and_then(|c| c.positioners.get_mut(&obj_id))
                    {
                        p.offset_x = x;
                        p.offset_y = y;
                    }
                }
                _ => {}
            },
            ObjectKind::XdgSurface => match opcode {
                0 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        if let Some(xs) = c.xdg_surfaces.remove(&obj_id) {
                            if let Some(surf) = c.surfaces.get_mut(&xs.surface_id)
                                && surf.xdg_surface_id == Some(obj_id)
                            {
                                surf.xdg_surface_id = None;
                            }
                            if let Some(tl_id) = xs.toplevel_id {
                                c.toplevels.remove(&tl_id);
                                c.decorations.retain(|_, &mut t| t != tl_id);
                            }
                            if let Some(pop_id) = xs.popup_id {
                                c.popups.remove(&pop_id);
                            }
                        }
                        c.delete_client_object(obj_id);
                    }
                }
                1 => {
                    // get_toplevel(id)
                    let Some(tl_id) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && let Some(surf_id) = c.xdg_surfaces.get(&obj_id).map(|xs| xs.surface_id)
                        && c.alloc_client_object(tl_id, ObjectKind::XdgToplevel)
                    {
                        if let Some(xs) = c.xdg_surfaces.get_mut(&obj_id) {
                            xs.toplevel_id = Some(tl_id);
                        }
                        c.toplevels.insert(
                            tl_id,
                            XdgToplevelState {
                                surface_id: surf_id,
                                title: String::new(),
                                app_id: String::new(),
                            },
                        );
                    }
                }
                2 => {
                    // get_popup(id, parent, positioner)
                    let (Some(pop_id), Some(parent_id), Some(pos_id)) = (r.u32(), r.u32(), r.u32())
                    else {
                        return Ok(());
                    };
                    if let Some(c) = self.clients.get_mut(&cid) {
                        let pos = c.positioners.get(&pos_id).cloned().unwrap_or_default();
                        if let Some(surf_id) = c.xdg_surfaces.get(&obj_id).map(|xs| xs.surface_id)
                            && c.alloc_client_object(pop_id, ObjectKind::XdgPopup)
                        {
                            if let Some(xs) = c.xdg_surfaces.get_mut(&obj_id) {
                                xs.popup_id = Some(pop_id);
                            }
                            c.popups.insert(
                                pop_id,
                                XdgPopupState {
                                    surface_id: surf_id,
                                    parent_xdg_surface_id: parent_id,
                                    x: pos.anchor_x.saturating_add(pos.offset_x),
                                    y: pos.anchor_y.saturating_add(pos.offset_y),
                                    width: (pos.width.max(1) as u32).min(GUI_MAX_DIMENSION),
                                    height: (pos.height.max(1) as u32).min(GUI_MAX_DIMENSION),
                                },
                            );
                        }
                    }
                }
                _ => {}
            },
            ObjectKind::XdgToplevel => match opcode {
                0 => {
                    // destroy
                    let host_wid = self.clients.get_mut(&cid).and_then(|c| {
                        c.delete_client_object(obj_id);
                        c.decorations.retain(|_, &mut t| t != obj_id);
                        let tl = c.toplevels.remove(&obj_id)?;
                        for xs in c.xdg_surfaces.values_mut() {
                            if xs.toplevel_id == Some(obj_id) {
                                xs.toplevel_id = None;
                            }
                        }
                        c.surfaces
                            .get_mut(&tl.surface_id)
                            .and_then(|s| s.host_window_id.take())
                    });
                    if let Some(wid) = host_wid {
                        self.windows.remove(&wid);
                        let payload = encode_c2h_destroy_window(wid);
                        let _ = write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload);
                    }
                }
                2 => {
                    // set_title(title)
                    let Some(raw_title) = r.string() else {
                        return Ok(());
                    };
                    let title = truncate_utf8(&raw_title, MAX_TITLE_BYTES).to_owned();
                    let host_wid = self.clients.get_mut(&cid).and_then(|c| {
                        let tl = c.toplevels.get_mut(&obj_id)?;
                        tl.title = title.clone();
                        c.surfaces
                            .get(&tl.surface_id)
                            .and_then(|s| s.host_window_id)
                    });
                    if let Some(wid) = host_wid {
                        let payload = encode_c2h_set_title(wid, &title);
                        let _ = write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload);
                    }
                }
                3 => {
                    // set_app_id(app_id)
                    let Some(raw_app_id) = r.string() else {
                        return Ok(());
                    };
                    let app_id = truncate_utf8(&raw_app_id, MAX_APP_ID_BYTES).to_owned();
                    if let Some(c) = self.clients.get_mut(&cid)
                        && let Some(tl) = c.toplevels.get_mut(&obj_id)
                    {
                        tl.app_id = app_id;
                    }
                }
                11 | 12 => {
                    // set_fullscreen(output) / unset_fullscreen()
                    let fullscreen = opcode == 11;
                    let host_wid = self.clients.get(&cid).and_then(|c| {
                        let tl = c.toplevels.get(&obj_id)?;
                        c.surfaces
                            .get(&tl.surface_id)
                            .and_then(|s| s.host_window_id)
                    });
                    if let Some(wid) = host_wid {
                        let payload = encode_c2h_set_fullscreen(wid, fullscreen);
                        let _ = write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload);
                    }
                }
                _ => {}
            },
            ObjectKind::XdgPopup => {
                if opcode == 0 {
                    let host_wid = self.clients.get_mut(&cid).and_then(|c| {
                        c.delete_client_object(obj_id);
                        let pop = c.popups.remove(&obj_id)?;
                        for xs in c.xdg_surfaces.values_mut() {
                            if xs.popup_id == Some(obj_id) {
                                xs.popup_id = None;
                            }
                        }
                        c.surfaces
                            .get_mut(&pop.surface_id)
                            .and_then(|s| s.host_window_id.take())
                    });
                    if let Some(wid) = host_wid {
                        self.windows.remove(&wid);
                        let payload = encode_c2h_destroy_window(wid);
                        let _ = write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload);
                    }
                }
            }
            ObjectKind::Viewporter => match opcode {
                0 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.delete_client_object(obj_id);
                    }
                }
                1 => {
                    // get_viewport(id: new_id, surface: object)
                    let (Some(vp_id), Some(surf_id)) = (r.u32(), r.u32()) else {
                        return Ok(());
                    };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.surfaces.contains_key(&surf_id)
                        && c.alloc_client_object(vp_id, ObjectKind::Viewport)
                    {
                        c.viewports.insert(vp_id, surf_id);
                    }
                }
                _ => {}
            },
            ObjectKind::Viewport => match opcode {
                0 => {
                    // destroy
                    if let Some(c) = self.clients.get_mut(&cid) {
                        if let Some(surf_id) = c.viewports.remove(&obj_id)
                            && let Some(surf) = c.surfaces.get_mut(&surf_id)
                        {
                            surf.pending_dst_size = Some(None);
                        }
                        c.delete_client_object(obj_id);
                    }
                }
                2 => {
                    // set_destination(width: i32, height: i32)
                    if let (Some(w), Some(h)) = (r.i32(), r.i32())
                        && let Some(c) = self.clients.get_mut(&cid)
                        && let Some(&surf_id) = c.viewports.get(&obj_id)
                        && let Some(surf) = c.surfaces.get_mut(&surf_id)
                    {
                        if w > 0 && h > 0 {
                            let cw = (w as u32).min(GUI_MAX_DIMENSION);
                            let ch = (h as u32).min(GUI_MAX_DIMENSION);
                            surf.pending_dst_size = Some(Some((cw, ch)));
                        } else if w == -1 && h == -1 {
                            surf.pending_dst_size = Some(None);
                        }
                    }
                }
                _ => {}
            },
            ObjectKind::XdgDecorationManager => match opcode {
                0 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.delete_client_object(obj_id);
                    }
                }
                1 => {
                    // get_toplevel_decoration(id, toplevel)
                    let (Some(dec_id), Some(tl_id)) = (r.u32(), r.u32()) else {
                        return Ok(());
                    };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.toplevels.contains_key(&tl_id)
                        && c.alloc_client_object(dec_id, ObjectKind::XdgToplevelDecoration)
                    {
                        c.decorations.insert(dec_id, tl_id);
                        // Tell the client that macOS draws server-side window decorations.
                        c.push_event(dec_id, 0, &ZXDG_DECORATION_MODE_SERVER_SIDE.to_ne_bytes());
                    }
                }
                _ => {}
            },
            ObjectKind::XdgToplevelDecoration => match opcode {
                0 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.decorations.remove(&obj_id);
                        c.delete_client_object(obj_id);
                    }
                }
                1 | 2 => {
                    // set_mode(mode) / unset_mode() -> always configure server-side decorations.
                    let xdg_to_configure = self.clients.get(&cid).and_then(|c| {
                        let &tl_id = c.decorations.get(&obj_id)?;
                        let tl = c.toplevels.get(&tl_id)?;
                        let xdg_id = c.surfaces.get(&tl.surface_id)?.xdg_surface_id?;
                        let xs = c.xdg_surfaces.get(&xdg_id)?;
                        xs.initial_configure_sent.then_some(xdg_id)
                    });
                    let serial = xdg_to_configure.map(|_| self.next_serial());
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.push_event(obj_id, 0, &ZXDG_DECORATION_MODE_SERVER_SIDE.to_ne_bytes());
                        if let (Some(xdg_id), Some(s)) = (xdg_to_configure, serial) {
                            c.push_event(xdg_id, 0, &s.to_ne_bytes());
                        }
                    }
                }
                _ => {}
            },
            ObjectKind::Seat => match opcode {
                0 => {
                    // get_pointer(id)
                    let Some(pid) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.alloc_client_object(pid, ObjectKind::Pointer)
                    {
                        let seat_ver = c.object_version(obj_id);
                        c.object_versions.insert(pid, seat_ver);
                        c.pointers.push(pid);
                    }
                }
                1 => {
                    // get_keyboard(id)
                    let Some(kid) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.alloc_client_object(kid, ObjectKind::Keyboard)
                    {
                        let seat_ver = c.object_version(obj_id);
                        c.object_versions.insert(kid, seat_ver);
                        c.keyboards.push(kid);
                        // Send wl_keyboard.keymap(format=1, fd, size) (v1+)
                        if let Ok(keymap_fd) = create_keymap_fd() {
                            let mut km = WlWriter::new();
                            km.u32(1); // WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1
                            km.u32((MINIMAL_US_XKB_KEYMAP.len() + 1) as u32);
                            c.push_event_with_fds(kid, 0, &km.buf, vec![keymap_fd]);
                        }
                        // wl_keyboard.repeat_info(rate, delay) (v4+)
                        if seat_ver >= 4 {
                            let mut rep = WlWriter::new();
                            rep.i32(25);
                            rep.i32(400);
                            c.push_event(kid, 5, &rep.buf);
                        }
                    }
                }
                2 => {
                    // get_touch(id)
                    let Some(tid) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.alloc_client_object(tid, ObjectKind::Touch)
                    {
                        let seat_ver = c.object_version(obj_id);
                        c.object_versions.insert(tid, seat_ver);
                    }
                }
                3 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.delete_client_object(obj_id);
                    }
                }
                _ => {}
            },
            ObjectKind::Pointer => match opcode {
                0 => {
                    // wl_pointer.set_cursor(serial, surface, hotspot_x, hotspot_y)
                    let _serial = r.u32();
                    if let Some(surf_id) = r.u32()
                        && surf_id != 0
                    {
                        let bare_wid = self.clients.get_mut(&cid).and_then(|c| {
                            c.non_window_surfaces.insert(surf_id);
                            let surf = c.surfaces.get_mut(&surf_id)?;
                            if surf.xdg_surface_id.is_none() {
                                surf.host_window_id.take()
                            } else {
                                None
                            }
                        });
                        if let Some(wid) = bare_wid {
                            self.windows.remove(&wid);
                            let payload = encode_c2h_destroy_window(wid);
                            let _ = write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload);
                        }
                    }
                }
                1 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.pointers.retain(|&id| id != obj_id);
                        c.delete_client_object(obj_id);
                    }
                }
                _ => {}
            },
            ObjectKind::Keyboard => {
                if opcode == 0
                    && let Some(c) = self.clients.get_mut(&cid)
                {
                    c.keyboards.retain(|&id| id != obj_id);
                    c.delete_client_object(obj_id);
                }
            }
            ObjectKind::Touch => {
                if opcode == 0
                    && let Some(c) = self.clients.get_mut(&cid)
                {
                    c.delete_client_object(obj_id);
                }
            }
            ObjectKind::Output => {
                if opcode == 0
                    && let Some(c) = self.clients.get_mut(&cid)
                {
                    c.outputs.retain(|&id| id != obj_id);
                    c.delete_client_object(obj_id);
                }
            }
            ObjectKind::Callback => {}
            ObjectKind::DataDeviceManager => match opcode {
                0 => {
                    // create_data_source(id)
                    let Some(ds_id) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.alloc_client_object(ds_id, ObjectKind::DataSource)
                    {
                        c.data_sources.insert(ds_id, Vec::new());
                    }
                }
                1 => {
                    // get_data_device(id, seat)
                    let Some(dd_id) = r.u32() else { return Ok(()) };
                    if let Some(c) = self.clients.get_mut(&cid)
                        && c.alloc_client_object(dd_id, ObjectKind::DataDevice)
                    {
                        c.data_devices.push(dd_id);
                    }
                    if !self.clipboard_text.is_empty() {
                        self.send_clipboard_offer_to_client(cid);
                    }
                }
                _ => {}
            },
            ObjectKind::DataSource => match opcode {
                0 => {
                    // offer(mime_type)
                    let Some(mime) = r.string() else {
                        return Ok(());
                    };
                    if mime.len() > MAX_MIME_BYTES {
                        return Ok(());
                    }
                    if let Some(c) = self.clients.get_mut(&cid)
                        && let Some(mimes) = c.data_sources.get_mut(&obj_id)
                        && mimes.len() < MAX_MIMES_PER_SOURCE
                    {
                        mimes.push(mime);
                    }
                }
                1 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.data_sources.remove(&obj_id);
                        c.delete_client_object(obj_id);
                    }
                }
                _ => {}
            },
            ObjectKind::DataDevice => {
                if opcode == 0 {
                    // start_drag(source: object, origin: object, icon: object, serial: u32)
                    let (_src, _origin) = (r.u32(), r.u32());
                    if let Some(icon_surf_id) = r.u32()
                        && icon_surf_id != 0
                    {
                        let bare_wid = self.clients.get_mut(&cid).and_then(|c| {
                            c.non_window_surfaces.insert(icon_surf_id);
                            let surf = c.surfaces.get_mut(&icon_surf_id)?;
                            if surf.xdg_surface_id.is_none() {
                                surf.host_window_id.take()
                            } else {
                                None
                            }
                        });
                        if let Some(wid) = bare_wid {
                            self.windows.remove(&wid);
                            let payload = encode_c2h_destroy_window(wid);
                            let _ = write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload);
                        }
                    }
                } else if opcode == 1 {
                    // set_selection(source: object, serial: u32)
                    let Some(source_id) = r.u32() else {
                        return Ok(());
                    };
                    if source_id != 0 && self.clipboard_reads.len() < MAX_CLIPBOARD_OPS {
                        let clip_id = self.next_clip_id();
                        if let Some(c) = self.clients.get_mut(&cid)
                            && let Some(mimes) = c.data_sources.get(&source_id)
                        {
                            let chosen = mimes
                                .iter()
                                .find(|m| m.as_str() == "text/plain;charset=utf-8")
                                .or_else(|| mimes.iter().find(|m| m.as_str() == "text/plain"))
                                .or_else(|| mimes.iter().find(|m| m.as_str() == "UTF8_STRING"))
                                .cloned();
                            if let Some(mime) = chosen
                                && let Ok((rd, wr)) = make_pipe()
                            {
                                let mut ev = WlWriter::new();
                                ev.string(&mime);
                                c.push_event_with_fds(source_id, 1, &ev.buf, vec![wr]); // wl_data_source.send
                                self.clipboard_reads.push(ClipboardRead {
                                    id: clip_id,
                                    client_id: cid,
                                    fd: rd,
                                    buf: Vec::new(),
                                });
                            }
                        }
                    }
                } else if opcode == 2
                    && let Some(c) = self.clients.get_mut(&cid)
                {
                    // release (v2+)
                    c.data_devices.retain(|&id| id != obj_id);
                    c.delete_client_object(obj_id);
                }
            }
            ObjectKind::DataOffer => match opcode {
                1 => {
                    // Always pop and drop any accompanying FD even if arguments are malformed.
                    let popped_fd = self
                        .clients
                        .get_mut(&cid)
                        .and_then(|c| c.in_fds.pop_front());
                    // receive(mime_type: string, fd: fd)
                    let Some(_mime) = r.string() else {
                        return Ok(());
                    };
                    if let Some(fd) = popped_fd
                        && self.clipboard_writes.len() < MAX_CLIPBOARD_OPS
                        && set_nonblock(fd.as_raw_fd()).is_ok()
                    {
                        let clip_id = self.next_clip_id();
                        let data = self.clipboard_text.as_bytes().to_vec();
                        let mut off = 0usize;
                        let mut done = data.is_empty();
                        while off < data.len() {
                            let rc = unsafe {
                                libc::write(
                                    fd.as_raw_fd(),
                                    data[off..].as_ptr().cast(),
                                    data.len() - off,
                                )
                            };
                            if rc > 0 {
                                off += rc as usize;
                            } else if rc == 0 {
                                done = true;
                                break;
                            } else {
                                let err = io::Error::last_os_error();
                                if err.kind() == io::ErrorKind::Interrupted {
                                    continue;
                                }
                                if err.kind() != io::ErrorKind::WouldBlock {
                                    done = true;
                                }
                                break;
                            }
                        }
                        if !done && off < data.len() {
                            self.clipboard_writes.push(ClipboardWrite {
                                id: clip_id,
                                client_id: cid,
                                fd,
                                data,
                                off,
                            });
                        }
                    }
                }
                2 => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.delete_client_object(obj_id);
                    }
                }
                _ => {}
            },
        }
        Ok(())
    }

    fn handle_surface_commit(
        &mut self,
        cid: u32,
        surface_id: u32,
        vsock_fd: RawFd,
    ) -> io::Result<()> {
        // 1. Send initial xdg_surface configure if needed.
        let need_initial_configure = self.clients.get(&cid).and_then(|c| {
            let surf = c.surfaces.get(&surface_id)?;
            let xdg_id = surf.xdg_surface_id?;
            let xs = c.xdg_surfaces.get(&xdg_id)?;
            if !xs.initial_configure_sent {
                Some((xdg_id, xs.toplevel_id, xs.popup_id))
            } else {
                None
            }
        });
        if let Some((xdg_id, tl_id, pop_id)) = need_initial_configure {
            let serial = self.next_serial();
            if let Some(c) = self.clients.get_mut(&cid) {
                if let Some(xs) = c.xdg_surfaces.get_mut(&xdg_id) {
                    xs.initial_configure_sent = true;
                }
                if let Some(tl) = tl_id {
                    // xdg_toplevel.configure(width=0, height=0, states=[activated=4])
                    let mut ev = WlWriter::new();
                    ev.i32(0);
                    ev.i32(0);
                    ev.array(&4u32.to_ne_bytes());
                    c.push_event(tl, 0, &ev.buf);
                } else if let Some(pop) = pop_id
                    && let Some(ps) = c.popups.get(&pop)
                {
                    let mut ev = WlWriter::new();
                    ev.i32(ps.x);
                    ev.i32(ps.y);
                    ev.i32(ps.width as i32);
                    ev.i32(ps.height as i32);
                    c.push_event(pop, 0, &ev.buf);
                }
                c.push_event(xdg_id, 0, &serial.to_ne_bytes()); // xdg_surface.configure
            }
        }

        // 2. Apply pending SHM buffer to this surface's cached pixel buffer.
        let (pending_cbs, released_buf, root_to_present) = {
            let Some(c) = self.clients.get_mut(&cid) else {
                return Ok(());
            };
            let (pending_buf, pending_buf_set, pending_cbs) = {
                let Some(surf) = c.surfaces.get_mut(&surface_id) else {
                    return Ok(());
                };
                if let Some(dst_size) = surf.pending_dst_size.take() {
                    surf.dst_size = dst_size;
                }
                let buf_set = surf.pending_buffer_set;
                surf.pending_buffer_set = false;
                (
                    surf.pending_buffer.take(),
                    buf_set,
                    std::mem::take(&mut surf.pending_frame_cbs),
                )
            };
            let mut released_buf = None;
            if pending_buf_set {
                if let Some(buf_id) = pending_buf {
                    if let Some((w, h, bgra)) = c.buffers.get(&buf_id).cloned().and_then(|buf| {
                        let pool = buf.pool.borrow();
                        let bgra = pool.copy_to_bgra(&buf.layout)?;
                        Some((buf.layout.width, buf.layout.height, bgra))
                    }) && let Some(surf) = c.surfaces.get_mut(&surface_id)
                    {
                        surf.width = w;
                        surf.height = h;
                        surf.pixels = bgra;
                    }
                    released_buf = Some(buf_id);
                } else if let Some(surf) = c.surfaces.get_mut(&surface_id) {
                    surf.width = 0;
                    surf.height = 0;
                    surf.pixels.clear();
                }
            }

            // Walk subsurface parents to find the root window surface.
            let mut root_id = surface_id;
            let mut is_subsurface = false;
            let mut effectively_sync = false;
            let mut seen_parents = HashSet::new();
            for _ in 0..16 {
                if !seen_parents.insert(root_id) {
                    break;
                }
                let Some(sub_id) = c.surfaces.get(&root_id).and_then(|s| s.subsurface_id) else {
                    break;
                };
                let Some(sub) = c.subsurfaces.get(&sub_id) else {
                    break;
                };
                is_subsurface = true;
                if sub.sync {
                    effectively_sync = true;
                }
                root_id = sub.parent_id;
            }

            let present = if !is_subsurface || !effectively_sync {
                c.surfaces.get(&root_id).and_then(|root| {
                    let expected = (root.width as usize)
                        .checked_mul(root.height as usize)?
                        .checked_mul(4)?;
                    if root.width > 0 && root.height > 0 && root.pixels.len() == expected {
                        Some(root_id)
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            (pending_cbs, released_buf, present)
        };

        let _ = vsock_fd;
        if let Some(root_id) = root_to_present
            && !self.pending_presents.contains(&(cid, root_id))
        {
            self.pending_presents.push((cid, root_id));
        }

        // Release buffer back to client immediately (we copied pixels out).
        if let Some(buf_id) = released_buf
            && let Some(c) = self.clients.get_mut(&cid)
        {
            c.push_event(buf_id, 0, &[]); // wl_buffer.release
        }

        // 3. Queue frame callbacks for 60 Hz pacing so multi-tab clients do not spin-flood vsock.
        for cb_id in pending_cbs {
            if self.pending_frame_callbacks.len() >= MAX_PENDING_FRAME_CBS {
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.delete_client_object(cb_id);
                }
                continue;
            }
            self.pending_frame_callbacks.push((cid, cb_id));
        }

        Ok(())
    }

    fn flush_pending_presents(&mut self, vsock_fd: RawFd) -> io::Result<()> {
        if self.pending_presents.is_empty() {
            return Ok(());
        }
        let batch = std::mem::take(&mut self.pending_presents);
        for (cid, root_id) in batch {
            let dims = self.clients.get(&cid).and_then(|c| {
                let root = c.surfaces.get(&root_id)?;
                let expected = (root.width as usize)
                    .checked_mul(root.height as usize)?
                    .checked_mul(4)?;
                if root.width > 0 && root.height > 0 && root.pixels.len() == expected {
                    Some((
                        root.width,
                        root.height,
                        root.buffer_scale.clamp(1, 4) as u8,
                        root.dst_size,
                    ))
                } else {
                    None
                }
            });
            let Some((w, h, scale, dst_size)) = dims else {
                continue;
            };
            let (logical_w, logical_h) = match dst_size {
                Some((dw, dh)) => (dw.max(1), dh.max(1)),
                None => ((w / u32::from(scale)).max(1), (h / u32::from(scale)).max(1)),
            };
            let Some(wid) =
                self.ensure_host_window(cid, root_id, logical_w, logical_h, vsock_fd)?
            else {
                continue;
            };
            let Some(bgra) = self
                .clients
                .get(&cid)
                .and_then(|c| composite_surface_tree(c, root_id))
            else {
                continue;
            };
            let Some(owner) = self.windows.get_mut(&wid) else {
                continue;
            };
            let dim_changed =
                owner.last_w != w || owner.last_h != h || owner.last_pixels.len() != bgra.len();
            let ranges = dirty_strip_ranges(&owner.last_pixels, &bgra, w, h, dim_changed);
            if ranges.is_empty() && !dim_changed {
                continue;
            }
            let row_bytes = (w as usize) * 4;
            if dim_changed {
                owner.last_w = w;
                owner.last_h = h;
                owner.last_pixels.clear();
                owner.last_pixels.extend_from_slice(&bgra);
            }
            for (y, strip_h) in ranges {
                let start = (y as usize) * row_bytes;
                let end = start + (strip_h as usize) * row_bytes;
                if !dim_changed {
                    owner.last_pixels[start..end].copy_from_slice(&bgra[start..end]);
                }
                let strip_payload =
                    encode_c2h_frame_strip(wid, w, h, y, strip_h, &bgra[start..end]);
                write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &strip_payload)?;
            }
            let commit_payload = encode_c2h_frame_commit(wid, w, h, scale);
            write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &commit_payload)?;
        }
        Ok(())
    }

    fn flush_due_frame_callbacks(&mut self) {
        if self.pending_frame_callbacks.is_empty() {
            return;
        }
        if self.last_frame_cb_at.elapsed() < FRAME_CALLBACK_INTERVAL {
            return;
        }
        self.last_frame_cb_at = Instant::now();
        let now = self.now_ms();
        let callbacks = std::mem::take(&mut self.pending_frame_callbacks);
        for (cid, cb_id) in callbacks {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.objects.remove(&cb_id);
                c.push_event(cb_id, 0, &now.to_ne_bytes()); // wl_callback.done
                c.push_event(1, 1, &cb_id.to_ne_bytes()); // wl_display.delete_id
            }
        }
    }

    fn ensure_host_window(
        &mut self,
        cid: u32,
        surface_id: u32,
        w: u32,
        h: u32,
        vsock_fd: RawFd,
    ) -> io::Result<Option<u32>> {
        let existing = self
            .clients
            .get(&cid)
            .and_then(|c| c.surfaces.get(&surface_id))
            .and_then(|s| s.host_window_id);
        if let Some(wid) = existing {
            return Ok(Some(wid));
        }

        // Create a host window for xdg_toplevel / xdg_popup surfaces, and also allow bare
        // root-level wl_surfaces (such as Xwayland -rootless windows) when Xwayland is active.
        let xwayland_active = self.xwayland.is_some();
        let meta = self.clients.get(&cid).and_then(|c| {
            let surf = c.surfaces.get(&surface_id)?;
            if let Some(xdg_id) = surf.xdg_surface_id {
                let xs = c.xdg_surfaces.get(&xdg_id)?;
                if let Some(tl_id) = xs.toplevel_id {
                    let tl = c.toplevels.get(&tl_id)?;
                    Some((
                        xdg_id,
                        Some(tl_id),
                        None,
                        false,
                        0u32,
                        0i32,
                        0i32,
                        tl.title.clone(),
                        tl.app_id.clone(),
                    ))
                } else if let Some(pop_id) = xs.popup_id {
                    let pop = c.popups.get(&pop_id)?;
                    let parent_wid = c
                        .xdg_surfaces
                        .get(&pop.parent_xdg_surface_id)
                        .and_then(|pxs| c.surfaces.get(&pxs.surface_id))
                        .and_then(|ps| ps.host_window_id)
                        .unwrap_or(0);
                    Some((
                        xdg_id,
                        None,
                        Some(pop_id),
                        true,
                        parent_wid,
                        pop.x,
                        pop.y,
                        String::new(),
                        String::new(),
                    ))
                } else {
                    None
                }
            } else if xwayland_active
                && surf.subsurface_id.is_none()
                && !c.non_window_surfaces.contains(&surface_id)
            {
                Some((
                    0u32,
                    None,
                    None,
                    false,
                    0u32,
                    0i32,
                    0i32,
                    "X11".to_owned(),
                    "xwayland".to_owned(),
                ))
            } else {
                None
            }
        });
        let Some((xdg_id, tl_id, pop_id, is_popup, parent_id, x, y, title, app_id)) = meta else {
            return Ok(None);
        };

        let wid = self.next_window_id;
        self.next_window_id = self.next_window_id.wrapping_add(1).max(1);
        if let Some(c) = self.clients.get_mut(&cid)
            && let Some(s) = c.surfaces.get_mut(&surface_id)
        {
            s.host_window_id = Some(wid);
        }
        self.windows.insert(
            wid,
            WindowOwner {
                client_id: cid,
                surface_id,
                xdg_surface_id: xdg_id,
                toplevel_id: tl_id,
                popup_id: pop_id,
                last_w: 0,
                last_h: 0,
                last_pixels: Vec::new(),
            },
        );
        let payload = encode_c2h_create_window(
            wid,
            w,
            h,
            is_popup,
            parent_id,
            x,
            y,
            if title.is_empty() { "cowsh" } else { &title },
            &app_id,
        );
        write_vsock_frame_fd(vsock_fd, VS_FRAME_GUI_C2H, &payload)?;
        Ok(Some(wid))
    }

    fn send_toplevel_configure(
        &mut self,
        wid: u32,
        w: u32,
        h: u32,
        focused: bool,
        fullscreen: bool,
    ) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let (cid, xdg_id, tl_id) = (owner.client_id, owner.xdg_surface_id, owner.toplevel_id);
        let serial = self.next_serial();
        if let Some(c) = self.clients.get_mut(&cid) {
            if let Some(tl) = tl_id {
                let mut ev = WlWriter::new();
                ev.i32(w as i32);
                ev.i32(h as i32);
                let mut states = Vec::with_capacity(8);
                if fullscreen {
                    states.extend_from_slice(&2u32.to_ne_bytes()); // XDG_TOPLEVEL_STATE_FULLSCREEN
                }
                if focused {
                    states.extend_from_slice(&4u32.to_ne_bytes()); // XDG_TOPLEVEL_STATE_ACTIVATED
                }
                ev.array(&states);
                c.push_event(tl, 0, &ev.buf);
            }
            if xdg_id != 0 {
                c.push_event(xdg_id, 0, &serial.to_ne_bytes());
            }
        }
    }

    fn send_toplevel_close(&mut self, wid: u32) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let (cid, tl_id, pop_id) = (owner.client_id, owner.toplevel_id, owner.popup_id);
        if let Some(c) = self.clients.get_mut(&cid) {
            if let Some(tl) = tl_id {
                c.push_event(tl, 1, &[]); // xdg_toplevel.close
            } else if let Some(pop) = pop_id {
                c.push_event(pop, 1, &[]); // xdg_popup.popup_done
            }
        }
    }

    fn dispatch_pointer_enter(&mut self, wid: u32, x: i32, y: i32) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let (cid, surf_id) = (owner.client_id, owner.surface_id);
        let serial = self.next_serial();
        if let Some(c) = self.clients.get_mut(&cid) {
            let ptrs = c.pointers.clone();
            for pid in ptrs {
                let mut ev = WlWriter::new();
                ev.u32(serial);
                ev.u32(surf_id);
                ev.i32(x.saturating_mul(256));
                ev.i32(y.saturating_mul(256));
                c.push_event(pid, 0, &ev.buf); // wl_pointer.enter
                if c.object_version(pid) >= 5 {
                    c.push_event(pid, 5, &[]); // wl_pointer.frame (v5+)
                }
            }
        }
    }

    fn dispatch_pointer_leave(&mut self, wid: u32) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let (cid, surf_id) = (owner.client_id, owner.surface_id);
        let serial = self.next_serial();
        if let Some(c) = self.clients.get_mut(&cid) {
            let ptrs = c.pointers.clone();
            for pid in ptrs {
                let mut ev = WlWriter::new();
                ev.u32(serial);
                ev.u32(surf_id);
                c.push_event(pid, 1, &ev.buf); // wl_pointer.leave
                if c.object_version(pid) >= 5 {
                    c.push_event(pid, 5, &[]); // wl_pointer.frame (v5+)
                }
            }
        }
    }

    fn dispatch_pointer_motion(&mut self, wid: u32, x: i32, y: i32, time_ms: u32) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let cid = owner.client_id;
        if let Some(c) = self.clients.get_mut(&cid) {
            let ptrs = c.pointers.clone();
            for pid in ptrs {
                let mut ev = WlWriter::new();
                ev.u32(time_ms);
                ev.i32(x.saturating_mul(256));
                ev.i32(y.saturating_mul(256));
                c.push_event(pid, 2, &ev.buf); // wl_pointer.motion
                if c.object_version(pid) >= 5 {
                    c.push_event(pid, 5, &[]); // wl_pointer.frame (v5+)
                }
            }
        }
    }

    fn dispatch_pointer_button(&mut self, wid: u32, button: u32, pressed: bool, time_ms: u32) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let cid = owner.client_id;
        let serial = self.next_serial();
        if let Some(c) = self.clients.get_mut(&cid) {
            let ptrs = c.pointers.clone();
            for pid in ptrs {
                let mut ev = WlWriter::new();
                ev.u32(serial);
                ev.u32(time_ms);
                ev.u32(button);
                ev.u32(u32::from(pressed));
                c.push_event(pid, 3, &ev.buf); // wl_pointer.button
                if c.object_version(pid) >= 5 {
                    c.push_event(pid, 5, &[]); // wl_pointer.frame (v5+)
                }
            }
        }
    }

    fn dispatch_pointer_scroll(&mut self, wid: u32, dx_tenths: i32, dy_tenths: i32, time_ms: u32) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let cid = owner.client_id;
        if let Some(c) = self.clients.get_mut(&cid) {
            let ptrs = c.pointers.clone();
            for pid in ptrs {
                if dy_tenths != 0 {
                    let mut ev = WlWriter::new();
                    ev.u32(time_ms);
                    ev.u32(0); // vertical scroll
                    let val = ((i64::from(dy_tenths) * 256) / 10)
                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                        as i32;
                    ev.i32(val);
                    c.push_event(pid, 4, &ev.buf); // wl_pointer.axis
                }
                if dx_tenths != 0 {
                    let mut ev = WlWriter::new();
                    ev.u32(time_ms);
                    ev.u32(1); // horizontal scroll
                    let val = ((i64::from(dx_tenths) * 256) / 10)
                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                        as i32;
                    ev.i32(val);
                    c.push_event(pid, 4, &ev.buf);
                }
                if c.object_version(pid) >= 5 {
                    c.push_event(pid, 5, &[]); // wl_pointer.frame (v5+)
                }
            }
        }
    }

    fn dispatch_key(&mut self, wid: u32, keycode: u32, pressed: bool, time_ms: u32) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let cid = owner.client_id;
        let serial = self.next_serial();
        if let Some(c) = self.clients.get_mut(&cid) {
            let kbds = c.keyboards.clone();
            for kid in kbds {
                let mut ev = WlWriter::new();
                ev.u32(serial);
                ev.u32(time_ms);
                ev.u32(keycode);
                ev.u32(u32::from(pressed));
                c.push_event(kid, 3, &ev.buf); // wl_keyboard.key
            }
        }
    }

    fn dispatch_modifiers(
        &mut self,
        wid: u32,
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    ) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let cid = owner.client_id;
        let serial = self.next_serial();
        if let Some(c) = self.clients.get_mut(&cid) {
            let kbds = c.keyboards.clone();
            for kid in kbds {
                let mut ev = WlWriter::new();
                ev.u32(serial);
                ev.u32(depressed);
                ev.u32(latched);
                ev.u32(locked);
                ev.u32(group);
                c.push_event(kid, 4, &ev.buf); // wl_keyboard.modifiers
            }
        }
    }

    fn dispatch_focus(&mut self, wid: u32, focused: bool) {
        let Some(owner) = self.windows.get(&wid) else {
            return;
        };
        let (cid, surf_id) = (owner.client_id, owner.surface_id);
        let serial = self.next_serial();
        if let Some(c) = self.clients.get_mut(&cid) {
            let kbds = c.keyboards.clone();
            for kid in kbds {
                if focused {
                    let mut ev = WlWriter::new();
                    ev.u32(serial);
                    ev.u32(surf_id);
                    ev.array(&[]); // pressed keys
                    c.push_event(kid, 1, &ev.buf); // wl_keyboard.enter
                } else {
                    let mut ev = WlWriter::new();
                    ev.u32(serial);
                    ev.u32(surf_id);
                    c.push_event(kid, 2, &ev.buf); // wl_keyboard.leave
                }
            }
        }
        if focused && !self.clipboard_text.is_empty() {
            self.send_clipboard_offer_to_client(cid);
        }
    }

    fn broadcast_clipboard_offer(&mut self) {
        let cids: Vec<u32> = self.clients.keys().copied().collect();
        for cid in cids {
            self.send_clipboard_offer_to_client(cid);
        }
    }

    fn send_clipboard_offer_to_client(&mut self, cid: u32) {
        if let Some(c) = self.clients.get_mut(&cid) {
            let dds = c.data_devices.clone();
            for dd_id in dds {
                let Some(offer_id) = c.alloc_server_id() else {
                    break;
                };
                c.objects.insert(offer_id, ObjectKind::DataOffer);
                // wl_data_device.data_offer(offer_id)
                c.push_event(dd_id, 0, &offer_id.to_ne_bytes());
                // wl_data_offer.offer(mime)
                for mime in ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"] {
                    let mut ev = WlWriter::new();
                    ev.string(mime);
                    c.push_event(offer_id, 0, &ev.buf);
                }
                // wl_data_device.selection(offer_id)
                c.push_event(dd_id, 5, &offer_id.to_ne_bytes());
            }
        }
    }
}

impl Drop for WaylandServer {
    fn drop(&mut self) {
        if let Some(mut xw) = self.xwayland.take() {
            let pgid = xw.id() as libc::pid_t;
            let exited = matches!(xw.try_wait(), Ok(Some(_)) | Err(_));
            if !exited && pgid > 1 {
                unsafe {
                    let _ = libc::kill(-pgid, libc::SIGKILL);
                }
                let _ = xw.wait();
            }
        }
        let _ = fs::remove_file(WAYLAND_XAUTH_PATH);
        let _ = fs::remove_file(WAYLAND_SOCKET_PATH);
        let _ = fs::remove_dir(WAYLAND_RUNTIME_DIR);
    }
}

fn ensure_private_runtime_dir(path: &str) -> io::Result<()> {
    let c_path = CString::new(path).unwrap();
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let guard = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::fchmod(guard.as_raw_fd(), 0o700) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn write_xauthority_cookie(path: &str) -> io::Result<()> {
    let mut cookie = [0u8; 16];
    let mut filled = 0usize;
    while filled < cookie.len() {
        let rc = unsafe {
            libc::getrandom(
                cookie[filled..].as_mut_ptr().cast(),
                cookie.len() - filled,
                0,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        filled += rc as usize;
    }
    // RFC Xauthority binary entry: FamilyWild (0xffff), empty addr, empty display num,
    // name = "MIT-MAGIC-COOKIE-1", data = 16 random bytes.
    let name = b"MIT-MAGIC-COOKIE-1";
    let mut buf = Vec::with_capacity(2 + 2 + 2 + 2 + name.len() + 2 + cookie.len());
    buf.extend_from_slice(&0xffffu16.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
    buf.extend_from_slice(name);
    buf.extend_from_slice(&(cookie.len() as u16).to_be_bytes());
    buf.extend_from_slice(&cookie);

    let c_path = CString::new(path).unwrap();
    let raw = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { fs::File::from_raw_fd(raw) };
    use std::io::Write as _;
    file.write_all(&buf)?;
    let _ = unsafe { libc::fchmod(file.as_raw_fd(), 0o600) };
    Ok(())
}

fn try_start_xwayland(chroot_rootfs: bool) -> (Option<Child>, Option<String>, Option<String>) {
    let candidate = if chroot_rootfs {
        if Path::new("/mnt/usr/bin/Xwayland").is_file() {
            Some("/usr/bin/Xwayland")
        } else {
            None
        }
    } else if Path::new("/usr/bin/Xwayland").is_file() {
        Some("/usr/bin/Xwayland")
    } else {
        None
    };
    let Some(bin) = candidate else {
        return (None, None, None);
    };
    if write_xauthority_cookie(WAYLAND_XAUTH_PATH).is_err() {
        return (None, None, None);
    }
    let Ok((disp_rd, disp_wr)) = make_pipe() else {
        let _ = fs::remove_file(WAYLAND_XAUTH_PATH);
        return (None, None, None);
    };
    let wr_raw = disp_wr.as_raw_fd();
    if wr_raw <= 2 {
        let _ = fs::remove_file(WAYLAND_XAUTH_PATH);
        return (None, None, None);
    }
    let mut cmd = Command::new(bin);
    cmd.args([
        "-rootless",
        "-noreset",
        "-nolisten",
        "tcp",
        "-displayfd",
        &wr_raw.to_string(),
        "-auth",
        WAYLAND_XAUTH_PATH,
    ])
    .env_clear()
    .env("XDG_RUNTIME_DIR", WAYLAND_RUNTIME_DIR)
    .env("WAYLAND_DISPLAY", WAYLAND_SOCKET_NAME)
    .env("PATH", "/usr/bin:/bin")
    .env("HOME", "/root")
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(move || {
            let _ = libc::setpgid(0, 0);
            if libc::fcntl(wr_raw, libc::F_SETFD, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            if chroot_rootfs {
                if libc::chroot(c"/mnt".as_ptr()) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::chdir(c"/".as_ptr()) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    match cmd.spawn() {
        Ok(mut child) => {
            drop(disp_wr);
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut acc = Vec::with_capacity(16);
            let mut tmp = [0u8; 16];
            let mut display_num: Option<u32> = None;
            while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
                let mut pfd = libc::pollfd {
                    fd: disp_rd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let timeout_ms = rem.as_millis().clamp(1, 500) as libc::c_int;
                let prc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
                if prc < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if prc == 0 {
                    if let Ok(Some(_)) = child.try_wait() {
                        break;
                    }
                    continue;
                }
                let rc =
                    unsafe { libc::read(disp_rd.as_raw_fd(), tmp.as_mut_ptr().cast(), tmp.len()) };
                if rc > 0 {
                    let take = (rc as usize).min(16usize.saturating_sub(acc.len()));
                    acc.extend_from_slice(&tmp[..take]);
                    if acc.contains(&b'\n') {
                        if let Ok(s) = std::str::from_utf8(&acc)
                            && let Ok(n) = s.trim().parse::<u32>()
                        {
                            display_num = Some(n);
                        }
                        break;
                    }
                } else if rc == 0 {
                    if let Ok(s) = std::str::from_utf8(&acc)
                        && let Ok(n) = s.trim().parse::<u32>()
                    {
                        display_num = Some(n);
                    }
                    break;
                } else {
                    let err = io::Error::last_os_error();
                    if err.kind() != io::ErrorKind::Interrupted
                        && err.kind() != io::ErrorKind::WouldBlock
                    {
                        break;
                    }
                }
            }
            if let Some(num) = display_num {
                (
                    Some(child),
                    Some(format!(":{num}")),
                    Some(WAYLAND_XAUTH_PATH.to_owned()),
                )
            } else {
                let pgid = child.id() as libc::pid_t;
                if pgid > 1 {
                    unsafe {
                        let _ = libc::kill(-pgid, libc::SIGKILL);
                    }
                }
                let _ = child.wait();
                let _ = fs::remove_file(WAYLAND_XAUTH_PATH);
                (None, None, None)
            }
        }
        Err(_) => {
            let _ = fs::remove_file(WAYLAND_XAUTH_PATH);
            (None, None, None)
        }
    }
}

fn dirty_strip_ranges(
    prev: &[u8],
    curr: &[u8],
    w: u32,
    h: u32,
    full_redraw: bool,
) -> Vec<(u32, u32)> {
    let Some(row_bytes) = (w as usize).checked_mul(4) else {
        return Vec::new();
    };
    let Some(max_by_bytes) = GUI_MAX_STRIP_BYTES.checked_div(row_bytes) else {
        return Vec::new();
    };
    let strip_rows = if full_redraw {
        max_by_bytes.max(1) as u32
    } else {
        (max_by_bytes.max(1) as u32).min(DIRTY_STRIP_ROWS)
    };
    let mut ranges = Vec::new();
    let mut y = 0u32;
    while y < h {
        let strip_h = (h - y).min(strip_rows);
        let start = (y as usize) * row_bytes;
        let end = start + (strip_h as usize) * row_bytes;
        if end > curr.len() {
            break;
        }
        let dirty = full_redraw || prev.len() != curr.len() || prev[start..end] != curr[start..end];
        if dirty {
            ranges.push((y, strip_h));
        }
        y += strip_h;
    }
    ranges
}

#[cfg(test)]
fn copy_shm_to_bgra(pool: &[u8], buf: &BufferLayout) -> Option<Vec<u8>> {
    if buf.width == 0
        || buf.height == 0
        || buf.width > GUI_MAX_DIMENSION
        || buf.height > GUI_MAX_DIMENSION
    {
        return None;
    }
    let row_bytes = (buf.width as usize).checked_mul(4)?;
    let total_src = buf
        .offset
        .checked_add(buf.stride.checked_mul(buf.height as usize)?)?;
    if total_src > pool.len() || buf.stride < row_bytes {
        return None;
    }
    let mut out = vec![0u8; row_bytes.checked_mul(buf.height as usize)?];
    let force_opaque = buf.format == WL_SHM_FORMAT_XRGB8888;
    for y in 0..(buf.height as usize) {
        let src_start = buf.offset + y * buf.stride;
        let dst_start = y * row_bytes;
        out[dst_start..dst_start + row_bytes]
            .copy_from_slice(&pool[src_start..src_start + row_bytes]);
        if force_opaque {
            for px in out[dst_start..dst_start + row_bytes].as_chunks_mut::<4>().0 {
                px[3] = 0xff;
            }
        }
    }
    Some(out)
}

struct CompositeTarget<'a> {
    pixels: &'a mut [u8],
    width: u32,
    height: u32,
    scale: u32,
}

fn composite_surface_tree(client: &WaylandClient, root_surface_id: u32) -> Option<Cow<'_, [u8]>> {
    let root = client.surfaces.get(&root_surface_id)?;
    let expected = (root.width as usize)
        .checked_mul(root.height as usize)?
        .checked_mul(4)?;
    if root.width == 0 || root.height == 0 || root.pixels.len() != expected {
        return None;
    }
    if root.children.is_empty() {
        return Some(Cow::Borrowed(&root.pixels));
    }
    let mut out = root.pixels.clone();
    let mut target = CompositeTarget {
        pixels: &mut out,
        width: root.width,
        height: root.height,
        scale: root.buffer_scale.max(1),
    };
    let mut visited = HashSet::new();
    blit_subsurfaces(client, root_surface_id, 0, 0, &mut target, 0, &mut visited);
    Some(Cow::Owned(out))
}

fn blit_subsurfaces(
    client: &WaylandClient,
    parent_id: u32,
    origin_x: i32,
    origin_y: i32,
    target: &mut CompositeTarget<'_>,
    depth: usize,
    visited: &mut HashSet<u32>,
) {
    if depth >= 16 || !visited.insert(parent_id) {
        return;
    }
    let Some(parent) = client.surfaces.get(&parent_id) else {
        visited.remove(&parent_id);
        return;
    };
    for &sub_id in &parent.children {
        let Some(sub) = client.subsurfaces.get(&sub_id) else {
            continue;
        };
        if visited.contains(&sub.surface_id) {
            continue;
        }
        let Some(child) = client.surfaces.get(&sub.surface_id) else {
            continue;
        };
        let cx = origin_x.saturating_add(sub.x.saturating_mul(target.scale as i32));
        let cy = origin_y.saturating_add(sub.y.saturating_mul(target.scale as i32));
        let expected = (child.width as usize)
            .saturating_mul(child.height as usize)
            .saturating_mul(4);
        if child.width > 0 && child.height > 0 && child.pixels.len() == expected {
            blit_bgra_over(
                target,
                &child.pixels,
                child.width,
                child.height,
                child.buffer_scale.max(1),
                child.dst_size,
                cx,
                cy,
            );
        }
        blit_subsurfaces(client, sub.surface_id, cx, cy, target, depth + 1, visited);
    }
    visited.remove(&parent_id);
}

#[inline]
fn blend_premultiplied_bgra(src: &[u8], dst: &mut [u8]) {
    let sa = src[3];
    if sa == 0xff {
        dst.copy_from_slice(src);
    } else if sa != 0 {
        let inv = 255u16 - u16::from(sa);
        for i in 0..4 {
            let blended = ((u16::from(dst[i]) * inv + 127) / 255) as u8;
            dst[i] = src[i].saturating_add(blended);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_bgra_over(
    target: &mut CompositeTarget<'_>,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    src_scale: u32,
    dst_size: Option<(u32, u32)>,
    dst_x: i32,
    dst_y: i32,
) {
    let dst_w = target.width as i32;
    let dst_h = target.height as i32;
    let dst_stride = (target.width as usize) * 4;
    let src_stride = (src_w as usize) * 4;

    let (scaled_w, scaled_h) = if let Some((dw, dh)) = dst_size {
        (
            u64::from(dw).saturating_mul(u64::from(target.scale)),
            u64::from(dh).saturating_mul(u64::from(target.scale)),
        )
    } else {
        let raw_w = (u64::from(src_w) * u64::from(target.scale)) / u64::from(src_scale);
        let raw_h = (u64::from(src_h) * u64::from(target.scale)) / u64::from(src_scale);
        // Fallback for clients (e.g. Firefox moz_container_wayland) that attach a HiDPI
        // physical-pixel subsurface without calling wl_surface.set_buffer_scale(target.scale):
        // if upscaling overflows the root surface while 1:1 physical pixels fit inside it,
        // treat the subsurface buffer as already rendered at target.scale.
        if src_scale == 1
            && target.scale > 1
            && (i64::from(dst_x) + raw_w as i64 > i64::from(target.width)
                || i64::from(dst_y) + raw_h as i64 > i64::from(target.height))
            && i64::from(dst_x) + i64::from(src_w) <= i64::from(target.width)
            && i64::from(dst_y) + i64::from(src_h) <= i64::from(target.height)
        {
            (u64::from(src_w), u64::from(src_h))
        } else {
            (raw_w, raw_h)
        }
    };

    if scaled_w == 0 || scaled_h == 0 {
        return;
    }

    if scaled_w == u64::from(src_w) && scaled_h == u64::from(src_h) {
        let x0 = dst_x.max(0);
        let y0 = dst_y.max(0);
        let x1 = dst_x.saturating_add(src_w as i32).min(dst_w);
        let y1 = dst_y.saturating_add(src_h as i32).min(dst_h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let sx0 = (x0 - dst_x) as usize;
        let sy0 = (y0 - dst_y) as usize;
        let copy_w = (x1 - x0) as usize;
        for dy in y0..y1 {
            let sy = sy0 + (dy - y0) as usize;
            let s_start = sy * src_stride + sx0 * 4;
            let d_start = (dy as usize) * dst_stride + (x0 as usize) * 4;
            let s_row = &src[s_start..s_start + copy_w * 4];
            let d_row = &mut target.pixels[d_start..d_start + copy_w * 4];
            for (sp, dp) in s_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(d_row.as_chunks_mut::<4>().0.iter_mut())
            {
                blend_premultiplied_bgra(sp, dp);
            }
        }
        return;
    }

    let scaled_w_i = scaled_w.min(i32::MAX as u64) as i32;
    let scaled_h_i = scaled_h.min(i32::MAX as u64) as i32;
    let x0 = dst_x.max(0);
    let y0 = dst_y.max(0);
    let x1 = dst_x.saturating_add(scaled_w_i).min(dst_w);
    let y1 = dst_y.saturating_add(scaled_h_i).min(dst_h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for dy in y0..y1 {
        let sy = (((dy - dst_y) as u64 * u64::from(src_h)) / scaled_h).min(u64::from(src_h - 1))
            as usize;
        for dx in x0..x1 {
            let sx = (((dx - dst_x) as u64 * u64::from(src_w)) / scaled_w).min(u64::from(src_w - 1))
                as usize;
            let s_off = sy * src_stride + sx * 4;
            let d_off = (dy as usize) * dst_stride + (dx as usize) * 4;
            blend_premultiplied_bgra(&src[s_off..s_off + 4], &mut target.pixels[d_off..d_off + 4]);
        }
    }
}

#[cfg(target_os = "linux")]
fn create_keymap_fd() -> io::Result<OwnedFd> {
    let raw = unsafe {
        libc::memfd_create(
            c"cowsh-xkb-keymap".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut data = Vec::with_capacity(MINIMAL_US_XKB_KEYMAP.len() + 1);
    data.extend_from_slice(MINIMAL_US_XKB_KEYMAP);
    data.push(0);
    let mut off = 0usize;
    while off < data.len() {
        let rc = unsafe {
            libc::write(
                fd.as_raw_fd(),
                data[off..].as_ptr().cast(),
                data.len() - off,
            )
        };
        if rc > 0 {
            off += rc as usize;
        } else if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        } else {
            return Err(io::Error::last_os_error());
        }
    }
    if unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

#[cfg(not(target_os = "linux"))]
fn create_keymap_fd() -> io::Result<OwnedFd> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "memfd_create is only supported on Linux",
    ))
}

fn make_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let rd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let wr = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    set_cloexec(rd.as_raw_fd())?;
    set_cloexec(wr.as_raw_fd())?;
    set_nonblock(rd.as_raw_fd())?;
    Ok((rd, wr))
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_nonblock(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

enum RecvStatus {
    Data(usize),
    WouldBlock,
    Eof,
}

#[repr(C, align(8))]
struct CmsgBuf([u8; 1024]);

fn recv_unix_chunk(
    fd: RawFd,
    buf: &mut [u8],
    fds_out: &mut Vec<OwnedFd>,
) -> io::Result<RecvStatus> {
    let mut iov = [libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    }];
    let mut cmsg_buf = CmsgBuf([0u8; 1024]);
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr();
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.0.as_mut_ptr().cast();
    msg.msg_controllen = cmsg_buf.0.len() as _;

    #[cfg(target_os = "linux")]
    let flags = libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = libc::MSG_DONTWAIT;

    loop {
        let rc = unsafe { libc::recvmsg(fd, &mut msg, flags) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock {
                return Ok(RecvStatus::WouldBlock);
            }
            return Err(err);
        }
        extract_fds(&msg, fds_out);
        if (msg.msg_flags & libc::MSG_CTRUNC) != 0 {
            fds_out.clear();
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SCM_RIGHTS control message truncated",
            ));
        }
        if rc == 0 {
            return Ok(RecvStatus::Eof);
        }
        return Ok(RecvStatus::Data(rc as usize));
    }
}

fn extract_fds(msg: &libc::msghdr, out: &mut Vec<OwnedFd>) {
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let hdr_len = libc::CMSG_LEN(0) as usize;
                let total_len = (*cmsg).cmsg_len as usize;
                if total_len > hdr_len {
                    let data_len = total_len - hdr_len;
                    let count = data_len / std::mem::size_of::<RawFd>();
                    let data_ptr = libc::CMSG_DATA(cmsg);
                    for i in 0..count {
                        let mut fd: RawFd = -1;
                        std::ptr::copy_nonoverlapping(
                            data_ptr.add(i * std::mem::size_of::<RawFd>()),
                            (&mut fd as *mut RawFd).cast::<u8>(),
                            std::mem::size_of::<RawFd>(),
                        );
                        if fd >= 0 {
                            let _ = set_cloexec(fd);
                            out.push(OwnedFd::from_raw_fd(fd));
                        }
                    }
                }
            }
            cmsg = libc::CMSG_NXTHDR(msg, cmsg);
        }
    }
}

fn send_unix_chunk(fd: RawFd, bytes: &[u8], fds: &[OwnedFd]) -> io::Result<usize> {
    let mut iov = [libc::iovec {
        iov_base: bytes.as_ptr() as *mut libc::c_void,
        iov_len: bytes.len(),
    }];
    let mut cmsg_buf = CmsgBuf([0u8; 1024]);
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr();
    msg.msg_iovlen = 1;

    if !fds.is_empty() {
        let raw_fds: Vec<RawFd> = fds.iter().map(AsRawFd::as_raw_fd).collect();
        let data_len = std::mem::size_of_val(raw_fds.as_slice()) as libc::c_uint;
        let space = unsafe { libc::CMSG_SPACE(data_len) } as usize;
        if space > cmsg_buf.0.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "too many FDs for SCM_RIGHTS control buffer",
            ));
        }
        msg.msg_control = cmsg_buf.0.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            if !cmsg.is_null() {
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(data_len) as _;
                std::ptr::copy_nonoverlapping(
                    raw_fds.as_ptr().cast::<u8>(),
                    libc::CMSG_DATA(cmsg),
                    data_len as usize,
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
    #[cfg(not(target_os = "linux"))]
    let flags = libc::MSG_DONTWAIT;

    loop {
        let rc = unsafe { libc::sendmsg(fd, &msg, flags) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock {
                return Ok(0);
            }
            return Err(err);
        }
        return Ok(rc as usize);
    }
}

// ---------------------------------------------------------------------------
// Wayland Wire Helpers
// ---------------------------------------------------------------------------

struct WlReader<'a> {
    bytes: &'a [u8],
    off: usize,
}

impl<'a> WlReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, off: 0 }
    }
    fn u32(&mut self) -> Option<u32> {
        let end = self.off.checked_add(4)?;
        if end > self.bytes.len() {
            return None;
        }
        let v = u32::from_ne_bytes(self.bytes[self.off..end].try_into().ok()?);
        self.off = end;
        Some(v)
    }
    fn i32(&mut self) -> Option<i32> {
        Some(self.u32()? as i32)
    }
    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        let padded = (len + 3) & !3;
        let end = self.off.checked_add(padded)?;
        if end > self.bytes.len() {
            return None;
        }
        let slice = &self.bytes[self.off..self.off + len];
        self.off = end;
        let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
        String::from_utf8(trimmed.to_vec()).ok()
    }
}

struct WlWriter {
    buf: Vec<u8>,
}

impl WlWriter {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_ne_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_ne_bytes());
    }
    fn string(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let len = (bytes.len() + 1) as u32;
        self.u32(len);
        self.buf.extend_from_slice(bytes);
        self.buf.push(0);
        while !self.buf.len().is_multiple_of(4) {
            self.buf.push(0);
        }
    }
    fn array(&mut self, data: &[u8]) {
        self.u32(data.len() as u32);
        self.buf.extend_from_slice(data);
        while !self.buf.len().is_multiple_of(4) {
            self.buf.push(0);
        }
    }
}

// ---------------------------------------------------------------------------
// GUI RPC Binary Codec (mirrors crates/cowsh-vmm/src/gui_proto.rs)
// ---------------------------------------------------------------------------

struct RpcReader<'a> {
    bytes: &'a [u8],
    off: usize,
}

impl<'a> RpcReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, off: 0 }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.off.checked_add(n)?;
        if end > self.bytes.len() {
            return None;
        }
        let s = &self.bytes[self.off..end];
        self.off = end;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        if len > GUI_MAX_CLIPBOARD_BYTES {
            return None;
        }
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn push_rpc_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

#[allow(clippy::too_many_arguments)]
fn encode_c2h_create_window(
    id: u32,
    width: u32,
    height: u32,
    is_popup: bool,
    parent_id: u32,
    x: i32,
    y: i32,
    title: &str,
    app_id: &str,
) -> Vec<u8> {
    let title = truncate_utf8(title, MAX_TITLE_BYTES);
    let app_id = truncate_utf8(app_id, MAX_APP_ID_BYTES);
    let mut out = Vec::with_capacity(32 + title.len() + app_id.len());
    out.push(C2H_CREATE_WINDOW);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(u8::from(is_popup));
    out.extend_from_slice(&parent_id.to_le_bytes());
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    push_rpc_str(&mut out, title);
    push_rpc_str(&mut out, app_id);
    out
}

fn encode_c2h_set_title(id: u32, title: &str) -> Vec<u8> {
    let title = truncate_utf8(title, MAX_TITLE_BYTES);
    let mut out = Vec::with_capacity(9 + title.len());
    out.push(C2H_SET_TITLE);
    out.extend_from_slice(&id.to_le_bytes());
    push_rpc_str(&mut out, title);
    out
}

fn encode_c2h_frame_strip(
    id: u32,
    width: u32,
    height: u32,
    y: u32,
    strip_h: u32,
    bgra: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(25 + bgra.len());
    out.push(C2H_FRAME_STRIP);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    out.extend_from_slice(&strip_h.to_le_bytes());
    out.extend_from_slice(&(bgra.len() as u32).to_le_bytes());
    out.extend_from_slice(bgra);
    out
}

fn encode_c2h_frame_commit(id: u32, width: u32, height: u32, scale: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(14);
    out.push(C2H_FRAME_COMMIT);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(scale.max(1));
    out
}

fn encode_c2h_destroy_window(id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    out.push(C2H_DESTROY_WINDOW);
    out.extend_from_slice(&id.to_le_bytes());
    out
}

fn encode_c2h_clipboard_set(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + text.len());
    out.push(C2H_CLIPBOARD_SET);
    push_rpc_str(&mut out, text);
    out
}

fn encode_c2h_set_fullscreen(id: u32, fullscreen: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(6);
    out.push(C2H_SET_FULLSCREEN);
    out.extend_from_slice(&id.to_le_bytes());
    out.push(u8::from(fullscreen));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wl_wire_writer_and_reader_roundtrip() {
        let mut w = WlWriter::new();
        w.u32(42);
        w.i32(-7);
        w.string("wl_compositor");
        w.array(&[1, 2, 3, 4]);
        assert_eq!(w.buf.len() % 4, 0);

        let mut r = WlReader::new(&w.buf);
        assert_eq!(r.u32(), Some(42));
        assert_eq!(r.i32(), Some(-7));
        assert_eq!(r.string().as_deref(), Some("wl_compositor"));
        assert_eq!(r.u32(), Some(4));
    }

    #[test]
    fn copy_shm_to_bgra_forces_opaque_alpha_for_xrgb8888() {
        let pool = [0x11u8, 0x22, 0x33, 0x00, 0x44, 0x55, 0x66, 0x00];
        let buf = BufferLayout {
            offset: 0,
            width: 2,
            height: 1,
            stride: 8,
            format: WL_SHM_FORMAT_XRGB8888,
        };
        let bgra = copy_shm_to_bgra(&pool, &buf).unwrap();
        assert_eq!(bgra, vec![0x11, 0x22, 0x33, 0xff, 0x44, 0x55, 0x66, 0xff]);
    }

    #[test]
    fn dirty_strip_ranges_skips_unchanged_strips() {
        let w = 4u32;
        let h = 64u32;
        let row_bytes = (w as usize) * 4;
        let prev = vec![0x10u8; row_bytes * (h as usize)];
        let mut curr = prev.clone();
        assert!(dirty_strip_ranges(&prev, &curr, w, h, false).is_empty());

        // Mutate a pixel in the second 32-row strip only.
        curr[40 * row_bytes] = 0xff;
        assert_eq!(
            dirty_strip_ranges(&prev, &curr, w, h, false),
            vec![(32, 32)]
        );
        assert_eq!(dirty_strip_ranges(&prev, &curr, w, h, true), vec![(0, 64)]);
    }

    #[test]
    fn blit_bgra_over_composites_opaque_and_transparent_pixels_with_clipping() {
        let mut dst = vec![
            10, 20, 30, 255, 10, 20, 30, 255, 10, 20, 30, 255, 10, 20, 30, 255,
        ];
        let mut target = CompositeTarget {
            pixels: &mut dst,
            width: 2,
            height: 2,
            scale: 1,
        };
        // 2x1 subsurface: first pixel transparent, second pixel opaque red (BGRA)
        let src = [0, 0, 0, 0, 0, 0, 255, 255];
        blit_bgra_over(&mut target, &src, 2, 1, 1, None, 0, 1);
        assert_eq!(&dst[0..8], &[10, 20, 30, 255, 10, 20, 30, 255]);
        assert_eq!(&dst[8..12], &[10, 20, 30, 255]);
        assert_eq!(&dst[12..16], &[0, 0, 255, 255]);
    }

    #[test]
    fn blit_bgra_over_honors_viewporter_dst_size_at_2x_retina() {
        // 4x4 physical target at scale=2 (2x2 logical). Subsurface is 4x2 physical with
        // wp_viewport.set_destination(2, 1) -> 4x2 physical -> 1:1 blit without upscaling.
        let mut dst = vec![0u8; 4 * 4 * 4];
        let mut target = CompositeTarget {
            pixels: &mut dst,
            width: 4,
            height: 4,
            scale: 2,
        };
        let mut src = vec![0u8; 4 * 2 * 4];
        // Mark the right-most pixel of row 0 as opaque green.
        src[3 * 4..4 * 4].copy_from_slice(&[0, 255, 0, 255]);
        blit_bgra_over(&mut target, &src, 4, 2, 1, Some((2, 1)), 0, 0);
        assert_eq!(&dst[3 * 4..4 * 4], &[0, 255, 0, 255]);
    }

    #[test]
    fn blit_bgra_over_uses_1to1_fallback_for_unscaled_hidpi_subsurface() {
        // 6x6 physical target at scale=2. Subsurface at physical (1, 1) is 4x4 with src_scale=1.
        // Scaling 2x would produce 8x8 (overflowing 6x6), while 1:1 fits inside (1+4<=6).
        let mut dst = vec![0u8; 6 * 6 * 4];
        let mut target = CompositeTarget {
            pixels: &mut dst,
            width: 6,
            height: 6,
            scale: 2,
        };
        let mut src = vec![0u8; 4 * 4 * 4];
        // Mark bottom-right pixel (3, 3) as opaque blue.
        let br = (3 * 4 + 3) * 4;
        src[br..br + 4].copy_from_slice(&[255, 0, 0, 255]);
        blit_bgra_over(&mut target, &src, 4, 4, 1, None, 1, 1);
        // Should land at physical (4, 4) in target, NOT be clipped off.
        let dst_br = (4 * 6 + 4) * 4;
        assert_eq!(&dst[dst_br..dst_br + 4], &[255, 0, 0, 255]);
    }

    #[test]
    fn blit_bgra_over_still_upscales_small_1x_subsurface_on_2x_root() {
        // 6x6 physical target at scale=2. Small 1x1 subsurface at (0, 0) with src_scale=1
        // fits easily when scaled 2x to 2x2, so it must upscale 2x.
        let mut dst = vec![0u8; 6 * 6 * 4];
        let mut target = CompositeTarget {
            pixels: &mut dst,
            width: 6,
            height: 6,
            scale: 2,
        };
        let src = [0, 0, 255, 255];
        blit_bgra_over(&mut target, &src, 1, 1, 1, None, 0, 0);
        for y in 0..2 {
            for x in 0..2 {
                let off = (y * 6 + x) * 4;
                assert_eq!(&dst[off..off + 4], &[0, 0, 255, 255]);
            }
        }
        // Pixel (2, 0) remains untouched.
        assert_eq!(&dst[2 * 4..3 * 4], &[0, 0, 0, 0]);
    }

    fn make_test_server_with_client() -> (WaylandServer, u32) {
        let mut sv = [-1 as libc::c_int; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sv.as_mut_ptr()) },
            0
        );
        let listener = unsafe { OwnedFd::from_raw_fd(sv[0]) };
        let client_fd = unsafe { OwnedFd::from_raw_fd(sv[1]) };
        let now = Instant::now();
        let mut clients = HashMap::new();
        let mut client = WaylandClient::new(client_fd);
        client.objects.insert(2, ObjectKind::Registry);
        clients.insert(1, client);
        let server = WaylandServer {
            listener,
            clients,
            next_client_id: 2,
            next_window_id: 1,
            next_serial: 1,
            next_clip_id: 1,
            windows: HashMap::new(),
            pending_presents: Vec::new(),
            pending_frame_callbacks: Vec::new(),
            last_frame_cb_at: now,
            display_width: 1440,
            display_height: 900,
            display_scale: 2,
            clipboard_text: String::new(),
            clipboard_reads: Vec::new(),
            clipboard_writes: Vec::new(),
            xwayland: None,
            x11_display: None,
            x11_auth: None,
            started_at: now,
        };
        (server, 1)
    }

    fn queued_opcodes(server: &WaylandServer, cid: u32, target_obj: u32) -> Vec<u16> {
        let client = server.clients.get(&cid).unwrap();
        let mut ops = Vec::new();
        for chunk in &client.out_queue {
            if chunk.bytes.len() >= 8 {
                let obj = u32::from_ne_bytes(chunk.bytes[0..4].try_into().unwrap());
                let size_op = u32::from_ne_bytes(chunk.bytes[4..8].try_into().unwrap());
                if obj == target_obj {
                    ops.push((size_op & 0xffff) as u16);
                }
            }
        }
        ops
    }

    #[test]
    fn wl_seat_v1_omits_name_event_and_v2_sends_it() {
        let (mut server, cid) = make_test_server_with_client();

        // Bind wl_seat as v1 (like mpv) -> only opcode 0 (capabilities), no opcode 1 (name).
        let mut bind_v1 = WlWriter::new();
        bind_v1.u32(GLOBAL_SEAT);
        bind_v1.string("wl_seat");
        bind_v1.u32(1);
        bind_v1.u32(10);
        server
            .handle_wl_request(cid, 2, 0, &bind_v1.buf, -1)
            .unwrap();
        assert_eq!(queued_opcodes(&server, cid, 10), vec![0]);

        // Bind wl_seat as v2 -> opcode 0 (capabilities) and opcode 1 (name).
        let mut bind_v2 = WlWriter::new();
        bind_v2.u32(GLOBAL_SEAT);
        bind_v2.string("wl_seat");
        bind_v2.u32(2);
        bind_v2.u32(11);
        server
            .handle_wl_request(cid, 2, 0, &bind_v2.buf, -1)
            .unwrap();
        assert_eq!(queued_opcodes(&server, cid, 11), vec![0, 1]);
    }

    #[test]
    fn wl_output_v1_omits_scale_and_done_while_v2_sends_them() {
        let (mut server, cid) = make_test_server_with_client();

        let mut bind_v1 = WlWriter::new();
        bind_v1.u32(GLOBAL_OUTPUT);
        bind_v1.string("wl_output");
        bind_v1.u32(1);
        bind_v1.u32(20);
        server
            .handle_wl_request(cid, 2, 0, &bind_v1.buf, -1)
            .unwrap();
        assert_eq!(queued_opcodes(&server, cid, 20), vec![0, 1]);

        let mut bind_v2 = WlWriter::new();
        bind_v2.u32(GLOBAL_OUTPUT);
        bind_v2.string("wl_output");
        bind_v2.u32(2);
        bind_v2.u32(21);
        server
            .handle_wl_request(cid, 2, 0, &bind_v2.buf, -1)
            .unwrap();
        assert_eq!(queued_opcodes(&server, cid, 21), vec![0, 1, 3, 2]);
    }

    #[test]
    fn alloc_client_object_rejects_reserved_duplicate_and_zero_ids() {
        let (mut server, cid) = make_test_server_with_client();
        let c = server.clients.get_mut(&cid).unwrap();
        assert!(!c.alloc_client_object(0, ObjectKind::Region));
        assert!(!c.alloc_client_object(1, ObjectKind::Region)); // wl_display
        assert!(!c.alloc_client_object(SERVER_ID_START, ObjectKind::Region));
        assert!(c.alloc_client_object(50, ObjectKind::Region));
        assert!(!c.alloc_client_object(50, ObjectKind::Surface));
        assert_eq!(c.objects.get(&1), Some(&ObjectKind::Display));
    }

    #[test]
    fn get_subsurface_rejects_self_parenting_and_cycles() {
        let (mut server, cid) = make_test_server_with_client();
        {
            let c = server.clients.get_mut(&cid).unwrap();
            c.objects.insert(3, ObjectKind::Subcompositor);
            c.objects.insert(10, ObjectKind::Surface);
            c.objects.insert(11, ObjectKind::Surface);
            c.surfaces.insert(10, SurfaceState::default());
            c.surfaces.insert(11, SurfaceState::default());
        }
        // Self-parenting (10 -> 10) must be rejected.
        let mut self_req = WlWriter::new();
        self_req.u32(20);
        self_req.u32(10);
        self_req.u32(10);
        server
            .handle_wl_request(cid, 3, 1, &self_req.buf, -1)
            .unwrap();
        assert!(
            !server
                .clients
                .get(&cid)
                .unwrap()
                .subsurfaces
                .contains_key(&20)
        );

        // 11 child of 10 allowed.
        let mut ok_req = WlWriter::new();
        ok_req.u32(21);
        ok_req.u32(11);
        ok_req.u32(10);
        server
            .handle_wl_request(cid, 3, 1, &ok_req.buf, -1)
            .unwrap();
        assert!(
            server
                .clients
                .get(&cid)
                .unwrap()
                .subsurfaces
                .contains_key(&21)
        );

        // 10 child of 11 (cycle) must be rejected.
        let mut cyc_req = WlWriter::new();
        cyc_req.u32(22);
        cyc_req.u32(10);
        cyc_req.u32(11);
        server
            .handle_wl_request(cid, 3, 1, &cyc_req.buf, -1)
            .unwrap();
        assert!(
            !server
                .clients
                .get(&cid)
                .unwrap()
                .subsurfaces
                .contains_key(&22)
        );
    }

    #[test]
    fn truncate_utf8_respects_char_boundaries() {
        let s = "héllo";
        assert_eq!(truncate_utf8(s, 2), "h");
        assert_eq!(truncate_utf8(s, 3), "hé");
        assert_eq!(truncate_utf8(s, 10), "héllo");
    }
}
