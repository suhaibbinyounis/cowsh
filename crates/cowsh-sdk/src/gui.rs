//! Native macOS GUI window host for `cowsh --gui`.
//!
//! Strictly gated behind `--gui`: non-GUI runs never touch AppKit, never initialize
//! Cocoa, and never create a Dock icon. When `--gui` is active, `GuiHost::run_event_loop`
//! runs on the macOS main thread, creating native `NSWindow`s, blitting BGRA8888 frames
//! via CoreGraphics + CoreAnimation (`CALayer.contents`), forwarding mouse/keyboard/scroll/
//! resize/close events back to the guest Wayland compositor over `virtio-vsock`, and syncing
//! UTF-8 text with `NSPasteboard`.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_void};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use cowsh_vmm::GuiVmmBridge;
use cowsh_vmm::gui_proto::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, GuiC2h, GuiH2c};

/// Maximum supported window dimension (width or height in pixels).
pub(crate) const MAX_WINDOW_DIM: u32 = 8192;
/// Maximum concurrent native windows hosted for a single VM.
pub(crate) const MAX_WINDOWS: usize = 32;
/// Maximum aggregate BGRA pixel buffer memory across all windows (1 GiB).
pub(crate) const MAX_TOTAL_PIXEL_BYTES: usize = 1024 * 1024 * 1024;
/// Minimum interval between guest-initiated host pasteboard writes.
const GUEST_CLIPBOARD_MIN_INTERVAL: Duration = Duration::from_millis(200);
/// Window after the last user input event during which a guest clipboard write is allowed
/// even if macOS temporarily cleared key-window status.
const GUEST_CLIPBOARD_INTERACTION_GRACE: Duration = Duration::from_secs(5);

/// Host-side GUI session paired with a [`GuiVmmBridge`] passed to `cowsh-vmm`.
pub struct GuiHost {
    c2h_rx: mpsc::Receiver<Vec<u8>>,
    h2c_tx: mpsc::Sender<Vec<u8>>,
    _notify_rd: Arc<OwnedFd>,
    notify_wr: OwnedFd,
}

impl GuiHost {
    /// Creates a connected `(GuiHost, GuiVmmBridge)` pair without touching AppKit.
    pub fn new() -> io::Result<(Self, GuiVmmBridge)> {
        let mut fds = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in fds {
            unsafe {
                let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
        }
        let notify_rd = Arc::new(unsafe { OwnedFd::from_raw_fd(fds[0]) });
        let notify_wr = unsafe { OwnedFd::from_raw_fd(fds[1]) };

        let (c2h_tx, c2h_rx) = mpsc::channel();
        let (h2c_tx, h2c_rx) = mpsc::channel();

        let bridge = GuiVmmBridge {
            c2h_tx,
            h2c_rx,
            h2c_notify_fd: Arc::clone(&notify_rd),
        };
        let host = Self {
            c2h_rx,
            h2c_tx,
            _notify_rd: notify_rd,
            notify_wr,
        };
        Ok((host, bridge))
    }

    fn send_h2c(&self, msg: &GuiH2c) {
        if self.h2c_tx.send(msg.encode()).is_ok() {
            let b = [1u8];
            unsafe {
                let _ = libc::write(self.notify_wr.as_raw_fd(), b.as_ptr().cast(), 1);
            }
        }
    }

    /// Runs the native macOS AppKit event loop on the **main thread** until `vmm_done` fires.
    #[cfg(target_os = "macos")]
    pub fn run_event_loop(self, vmm_done: mpsc::Receiver<()>) -> io::Result<()> {
        macos::run_loop(self, vmm_done)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn run_event_loop(self, vmm_done: mpsc::Receiver<()>) -> io::Result<()> {
        let _ = vmm_done.recv();
        Ok(())
    }
}

/// Translates a macOS virtual keycode (`NSEvent.keyCode`) to a Linux evdev keycode
/// (`<linux/input-event-codes.h>`). Returns `None` for unmapped keys.
pub fn macos_keycode_to_evdev(mac_kc: u16) -> Option<u32> {
    let ev = match mac_kc {
        // Letters (ANSI layout)
        0x00 => 30, // A -> KEY_A
        0x01 => 31, // S -> KEY_S
        0x02 => 32, // D -> KEY_D
        0x03 => 33, // F -> KEY_F
        0x04 => 35, // H -> KEY_H
        0x05 => 34, // G -> KEY_G
        0x06 => 44, // Z -> KEY_Z
        0x07 => 45, // X -> KEY_X
        0x08 => 46, // C -> KEY_C
        0x09 => 47, // V -> KEY_V
        0x0B => 48, // B -> KEY_B
        0x0C => 16, // Q -> KEY_Q
        0x0D => 17, // W -> KEY_W
        0x0E => 18, // E -> KEY_E
        0x0F => 19, // R -> KEY_R
        0x10 => 21, // Y -> KEY_Y
        0x11 => 20, // T -> KEY_T
        // Numbers & symbols
        0x12 => 2,  // 1 -> KEY_1
        0x13 => 3,  // 2 -> KEY_2
        0x14 => 4,  // 3 -> KEY_3
        0x15 => 5,  // 4 -> KEY_4
        0x16 => 7,  // 6 -> KEY_6
        0x17 => 6,  // 5 -> KEY_5
        0x18 => 13, // = -> KEY_EQUAL
        0x19 => 10, // 9 -> KEY_9
        0x1A => 8,  // 7 -> KEY_7
        0x1B => 12, // - -> KEY_MINUS
        0x1C => 9,  // 8 -> KEY_8
        0x1D => 11, // 0 -> KEY_0
        0x1E => 27, // ] -> KEY_RIGHTBRACE
        0x1F => 24, // O -> KEY_O
        0x20 => 22, // U -> KEY_U
        0x21 => 26, // [ -> KEY_LEFTBRACE
        0x22 => 23, // I -> KEY_I
        0x23 => 25, // P -> KEY_P
        0x24 => 28, // Return -> KEY_ENTER
        0x25 => 38, // L -> KEY_L
        0x26 => 36, // J -> KEY_J
        0x27 => 40, // ' -> KEY_APOSTROPHE
        0x28 => 37, // K -> KEY_K
        0x29 => 39, // ; -> KEY_SEMICOLON
        0x2A => 43, // \ -> KEY_BACKSLASH
        0x2B => 51, // , -> KEY_COMMA
        0x2C => 53, // / -> KEY_SLASH
        0x2D => 49, // N -> KEY_N
        0x2E => 50, // M -> KEY_M
        0x2F => 52, // . -> KEY_DOT
        0x30 => 15, // Tab -> KEY_TAB
        0x31 => 57, // Space -> KEY_SPACE
        0x32 => 41, // ` -> KEY_GRAVE
        0x33 => 14, // Delete/Backspace -> KEY_BACKSPACE
        0x35 => 1,  // Escape -> KEY_ESC
        // Modifiers
        0x37 => 125, // Left Command -> KEY_LEFTMETA
        0x36 => 126, // Right Command -> KEY_RIGHTMETA
        0x38 => 42,  // Left Shift -> KEY_LEFTSHIFT
        0x39 => 58,  // Caps Lock -> KEY_CAPSLOCK
        0x3A => 56,  // Left Option -> KEY_LEFTALT
        0x3B => 29,  // Left Control -> KEY_LEFTCTRL
        0x3C => 54,  // Right Shift -> KEY_RIGHTSHIFT
        0x3D => 100, // Right Option -> KEY_RIGHTALT
        0x3E => 97,  // Right Control -> KEY_RIGHTCTRL
        // Function keys
        0x7A => 59, // F1
        0x78 => 60, // F2
        0x63 => 61, // F3
        0x76 => 62, // F4
        0x60 => 63, // F5
        0x61 => 64, // F6
        0x62 => 65, // F7
        0x64 => 66, // F8
        0x65 => 67, // F9
        0x6D => 68, // F10
        0x67 => 87, // F11
        0x6F => 88, // F12
        // Navigation
        0x72 => 110, // Help/Insert -> KEY_INSERT
        0x73 => 102, // Home -> KEY_HOME
        0x74 => 104, // PageUp -> KEY_PAGEUP
        0x75 => 111, // Forward Delete -> KEY_DELETE
        0x77 => 107, // End -> KEY_END
        0x79 => 109, // PageDown -> KEY_PAGEDOWN
        0x7B => 105, // Left -> KEY_LEFT
        0x7C => 106, // Right -> KEY_RIGHT
        0x7D => 108, // Down -> KEY_DOWN
        0x7E => 103, // Up -> KEY_UP
        // ISO & JIS keys
        0x0A => 86,  // ISO Section -> KEY_102ND
        0x5D => 124, // JIS Yen -> KEY_YEN
        0x5E => 89,  // JIS Underscore (Ro) -> KEY_RO
        0x5F => 95,  // JIS Keypad Comma -> KEY_KPJPCOMMA
        0x66 => 123, // JIS Eisu -> KEY_MUHENKAN
        0x68 => 122, // JIS Kana -> KEY_HENKAN
        // Numpad
        0x41 => 83,  // Keypad . -> KEY_KPDOT
        0x43 => 55,  // Keypad * -> KEY_KPASTERISK
        0x45 => 78,  // Keypad + -> KEY_KPPLUS
        0x47 => 69,  // Keypad Clear/NumLock -> KEY_NUMLOCK
        0x4B => 98,  // Keypad / -> KEY_KPSLASH
        0x4C => 96,  // Keypad Enter -> KEY_KPENTER
        0x4E => 74,  // Keypad - -> KEY_KPMINUS
        0x51 => 117, // Keypad = -> KEY_KPEQUAL
        0x52 => 82,  // Keypad 0 -> KEY_KP0
        0x53 => 79,  // Keypad 1 -> KEY_KP1
        0x54 => 80,  // Keypad 2 -> KEY_KP2
        0x55 => 81,  // Keypad 3 -> KEY_KP3
        0x56 => 75,  // Keypad 4 -> KEY_KP4
        0x57 => 76,  // Keypad 5 -> KEY_KP5
        0x58 => 77,  // Keypad 6 -> KEY_KP6
        0x59 => 71,  // Keypad 7 -> KEY_KP7
        0x5B => 72,  // Keypad 8 -> KEY_KP8
        0x5C => 73,  // Keypad 9 -> KEY_KP9
        _ => return None,
    };
    Some(ev)
}

/// Converts macOS `NSEventModifierFlags` into XKB `(depressed, locked)` bitmasks.
pub fn macos_modifiers_to_xkb(flags: u64) -> (u32, u32) {
    const NS_CAPS_LOCK: u64 = 1 << 16;
    const NS_SHIFT: u64 = 1 << 17;
    const NS_CONTROL: u64 = 1 << 18;
    const NS_OPTION: u64 = 1 << 19;
    const NS_COMMAND: u64 = 1 << 20;

    let mut depressed = 0u32;
    let mut locked = 0u32;
    if (flags & NS_SHIFT) != 0 {
        depressed |= 1 << 0; // Shift
    }
    if (flags & NS_CAPS_LOCK) != 0 {
        locked |= 1 << 1; // Lock
    }
    if (flags & NS_CONTROL) != 0 {
        depressed |= 1 << 2; // Control
    }
    if (flags & NS_OPTION) != 0 {
        depressed |= 1 << 3; // Mod1 (Alt)
    }
    if (flags & NS_COMMAND) != 0 {
        depressed |= 1 << 6; // Mod4 (Super)
    }
    (depressed, locked)
}

/// Maps a top-left content-view point `(view_x, view_y)` in `bounds_w x bounds_h`
/// into the guest surface's displayed buffer dimensions `(frame_w, frame_h)`.
/// Because `CALayer.contents` stretches the guest `CGImage` to fill `contentView.bounds`,
/// scaling pointer coordinates by `(frame_w / bounds_w, frame_h / bounds_h)` keeps
/// clicks aligned even if macOS clamps the window or the guest commits a different size.
pub(crate) fn scale_pointer_to_frame(
    view_x: f64,
    view_y: f64,
    bounds_w: f64,
    bounds_h: f64,
    frame_w: u32,
    frame_h: u32,
) -> (i32, i32, bool) {
    let inside = view_x >= 0.0 && view_y >= 0.0 && view_x < bounds_w && view_y < bounds_h;
    let (fw, fh) = if frame_w > 0 && frame_h > 0 {
        (f64::from(frame_w), f64::from(frame_h))
    } else {
        (bounds_w, bounds_h)
    };
    let sx = if bounds_w > 0.0 { fw / bounds_w } else { 1.0 };
    let sy = if bounds_h > 0.0 { fh / bounds_h } else { 1.0 };
    let x = (view_x * sx).round() as i32;
    let y = (view_y * sy).round() as i32;
    (x, y, inside)
}

/// Validates BGRA8888 frame dimensions against `MAX_WINDOW_DIM` and checks for overflow.
/// Returns `Some((row_bytes, expected_total_bytes))`.
pub(crate) fn validate_frame_dims(width: u32, height: u32) -> Option<(usize, usize)> {
    if width == 0 || height == 0 || width > MAX_WINDOW_DIM || height > MAX_WINDOW_DIM {
        return None;
    }
    let row_bytes = (width as usize).checked_mul(4)?;
    let expected = row_bytes.checked_mul(height as usize)?;
    Some((row_bytes, expected))
}

/// Validates a `FrameStrip` update against bounds, arithmetic overflow, and row alignment.
/// Returns `Some((expected_frame_bytes, dst_start, copy_len))`.
pub(crate) fn validate_frame_strip(
    width: u32,
    height: u32,
    y: u32,
    strip_h: u32,
    bgra_len: usize,
) -> Option<(usize, usize, usize)> {
    let (row_bytes, expected) = validate_frame_dims(width, height)?;
    if strip_h == 0 || y.checked_add(strip_h)? > height {
        return None;
    }
    let dst_start = (y as usize).checked_mul(row_bytes)?;
    let copy_len = (strip_h as usize).checked_mul(row_bytes)?;
    if bgra_len < copy_len || !bgra_len.is_multiple_of(row_bytes) {
        return None;
    }
    if dst_start.checked_add(copy_len)? > expected {
        return None;
    }
    Some((expected, dst_start, copy_len))
}

/// Checks whether replacing `old_len` bytes with `new_len` bytes stays within `budget`.
pub(crate) fn check_pixel_budget(
    current_total: usize,
    old_len: usize,
    new_len: usize,
    budget: usize,
) -> Option<usize> {
    let base = current_total.checked_sub(old_len)?;
    let updated = base.checked_add(new_len)?;
    (updated <= budget).then_some(updated)
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    type Id = *mut c_void;
    type Sel = *mut c_void;
    type Class = *mut c_void;
    type CGFloat = f64;
    type NSUInteger = usize;
    type NSInteger = isize;

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct NSPoint {
        x: CGFloat,
        y: CGFloat,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct NSSize {
        width: CGFloat,
        height: CGFloat,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct NSRect {
        origin: NSPoint,
        size: NSSize,
    }

    unsafe extern "C" {
        fn pthread_main_np() -> libc::c_int;
    }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Class;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "QuartzCore", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(cs: *mut c_void);
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> *mut c_void;
        fn CFRelease(cf: *mut c_void);
        fn CGDataProviderCreateWithCFData(data: *mut c_void) -> *mut c_void;
        fn CGDataProviderRelease(provider: *mut c_void);
        fn CGImageCreate(
            width: usize,
            height: usize,
            bits_per_component: usize,
            bits_per_pixel: usize,
            bytes_per_row: usize,
            space: *mut c_void,
            bitmap_info: u32,
            provider: *mut c_void,
            decode: *const CGFloat,
            should_interpolate: bool,
            intent: u32,
        ) -> *mut c_void;
        fn CGImageRelease(image: *mut c_void);
    }

    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST: u32 = 2;
    const K_CG_BITMAP_BYTE_ORDER_32_LITTLE: u32 = 2 << 12;
    const K_CG_RENDERING_INTENT_DEFAULT: u32 = 0;

    // NSEventType constants
    const NS_EVENT_LEFT_MOUSE_DOWN: NSUInteger = 1;
    const NS_EVENT_LEFT_MOUSE_UP: NSUInteger = 2;
    const NS_EVENT_RIGHT_MOUSE_DOWN: NSUInteger = 3;
    const NS_EVENT_RIGHT_MOUSE_UP: NSUInteger = 4;
    const NS_EVENT_MOUSE_MOVED: NSUInteger = 5;
    const NS_EVENT_LEFT_MOUSE_DRAGGED: NSUInteger = 6;
    const NS_EVENT_RIGHT_MOUSE_DRAGGED: NSUInteger = 7;
    const NS_EVENT_KEY_DOWN: NSUInteger = 10;
    const NS_EVENT_KEY_UP: NSUInteger = 11;
    const NS_EVENT_FLAGS_CHANGED: NSUInteger = 12;
    const NS_EVENT_SCROLL_WHEEL: NSUInteger = 22;
    const NS_EVENT_OTHER_MOUSE_DOWN: NSUInteger = 25;
    const NS_EVENT_OTHER_MOUSE_UP: NSUInteger = 26;
    const NS_EVENT_OTHER_MOUSE_DRAGGED: NSUInteger = 27;

    // NSWindowStyleMask constants
    const NS_WINDOW_STYLE_BORDERLESS: NSUInteger = 0;
    const NS_WINDOW_STYLE_TITLED: NSUInteger = 1 << 0;
    const NS_WINDOW_STYLE_CLOSABLE: NSUInteger = 1 << 1;
    const NS_WINDOW_STYLE_MINIATURIZABLE: NSUInteger = 1 << 2;
    const NS_WINDOW_STYLE_RESIZABLE: NSUInteger = 1 << 3;
    const NS_WINDOW_STYLE_FULL_SCREEN: NSUInteger = 1 << 14;

    // NSWindowCollectionBehavior constants
    const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_PRIMARY: NSUInteger = 1 << 7;

    // NSWindowOrderingMode constants
    const NS_WINDOW_ABOVE: NSInteger = 1;

    const NS_BACKING_STORE_BUFFERED: NSUInteger = 2;
    const NS_EVENT_MASK_ANY: u64 = u64::MAX;

    unsafe fn cls(name: &CStr) -> Class {
        unsafe { objc_getClass(name.as_ptr()) }
    }

    unsafe fn sel(name: &CStr) -> Sel {
        unsafe { sel_registerName(name.as_ptr()) }
    }

    unsafe fn msg0_id(obj: Id, s: Sel) -> Id {
        let f: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) }
    }

    unsafe fn msg0_void(obj: Id, s: Sel) {
        let f: unsafe extern "C" fn(Id, Sel) =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) };
    }

    unsafe fn msg0_bool(obj: Id, s: Sel) -> bool {
        let f: unsafe extern "C" fn(Id, Sel) -> i8 =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) != 0 }
    }

    unsafe fn msg0_usize(obj: Id, s: Sel) -> NSUInteger {
        let f: unsafe extern "C" fn(Id, Sel) -> NSUInteger =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) }
    }

    unsafe fn msg0_isize(obj: Id, s: Sel) -> NSInteger {
        let f: unsafe extern "C" fn(Id, Sel) -> NSInteger =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) }
    }

    unsafe fn msg0_u16(obj: Id, s: Sel) -> u16 {
        let f: unsafe extern "C" fn(Id, Sel) -> u16 =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) }
    }

    unsafe fn msg0_f64(obj: Id, s: Sel) -> CGFloat {
        let f: unsafe extern "C" fn(Id, Sel) -> CGFloat =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) }
    }

    unsafe fn msg0_point(obj: Id, s: Sel) -> NSPoint {
        let f: unsafe extern "C" fn(Id, Sel) -> NSPoint =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) }
    }

    unsafe fn msg0_rect(obj: Id, s: Sel) -> NSRect {
        let f: unsafe extern "C" fn(Id, Sel) -> NSRect =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) }
    }

    unsafe fn msg1_void_id(obj: Id, s: Sel, a1: Id) {
        let f: unsafe extern "C" fn(Id, Sel, Id) =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) };
    }

    unsafe fn msg2_void_id_isize(obj: Id, s: Sel, a1: Id, a2: NSInteger) {
        let f: unsafe extern "C" fn(Id, Sel, Id, NSInteger) =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1, a2) };
    }

    unsafe fn msg1_void_bool(obj: Id, s: Sel, a1: bool) {
        let f: unsafe extern "C" fn(Id, Sel, i8) =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, i8::from(a1)) };
    }

    unsafe fn msg1_void_usize(obj: Id, s: Sel, a1: NSUInteger) {
        let f: unsafe extern "C" fn(Id, Sel, NSUInteger) =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) };
    }

    unsafe fn msg1_void_f64(obj: Id, s: Sel, a1: CGFloat) {
        let f: unsafe extern "C" fn(Id, Sel, CGFloat) =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) };
    }

    unsafe fn msg1_point_point(obj: Id, s: Sel, a1: NSPoint) -> NSPoint {
        let f: unsafe extern "C" fn(Id, Sel, NSPoint) -> NSPoint =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) }
    }

    unsafe fn msg2_point_point_id(obj: Id, s: Sel, a1: NSPoint, a2: Id) -> NSPoint {
        let f: unsafe extern "C" fn(Id, Sel, NSPoint, Id) -> NSPoint =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1, a2) }
    }

    unsafe fn msg2_isize_point_isize(obj: Id, s: Sel, a1: NSPoint, a2: NSInteger) -> NSInteger {
        let f: unsafe extern "C" fn(Id, Sel, NSPoint, NSInteger) -> NSInteger =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1, a2) }
    }

    unsafe fn msg1_rect_rect(obj: Id, s: Sel, a1: NSRect) -> NSRect {
        let f: unsafe extern "C" fn(Id, Sel, NSRect) -> NSRect =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) }
    }

    unsafe fn msg1_bool_isize(obj: Id, s: Sel, a1: NSInteger) -> bool {
        let f: unsafe extern "C" fn(Id, Sel, NSInteger) -> i8 =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) != 0 }
    }

    unsafe fn msg1_id_f64(obj: Id, s: Sel, a1: CGFloat) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, CGFloat) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) }
    }

    unsafe fn msg1_id_cstr(obj: Id, s: Sel, a1: *const c_char) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) }
    }

    unsafe fn msg1_id_id(obj: Id, s: Sel, a1: Id) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) }
    }

    unsafe fn msg2_bool_id_id(obj: Id, s: Sel, a1: Id, a2: Id) -> bool {
        let f: unsafe extern "C" fn(Id, Sel, Id, Id) -> i8 =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1, a2) != 0 }
    }

    unsafe fn ns_string(s: &str) -> Id {
        let c = CString::new(s.replace('\0', "")).unwrap_or_else(|_| CString::new("").unwrap());
        unsafe { msg1_id_cstr(cls(c"NSString"), sel(c"stringWithUTF8String:"), c.as_ptr()) }
    }

    unsafe fn ns_string_to_rust(ns: Id) -> Option<String> {
        if ns.is_null() {
            return None;
        }
        let f: unsafe extern "C" fn(Id, Sel) -> *const c_char =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        let ptr = unsafe { f(ns, sel(c"UTF8String")) };
        if ptr.is_null() {
            return None;
        }
        Some(
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }

    struct NativeWindow {
        ns_window: Id,
        content_view: Id,
        is_popup: bool,
        parent_id: Option<u32>,
        width: u32,
        height: u32,
        frame_width: u32,
        frame_height: u32,
        strip_width: u32,
        strip_height: u32,
        frame_scale: u8,
        pixels: Vec<u8>,
        pending_present: Option<(u32, u32, u8)>,
        focused: bool,
        fullscreen: bool,
        pressed_buttons: u8,
        pressed_keys: HashSet<u32>,
    }

    unsafe fn active_cowsh_key_window(app: Id, ptr_to_wid: &HashMap<usize, u32>) -> Option<u32> {
        if !unsafe { msg0_bool(app, sel(c"isActive")) } {
            return None;
        }
        let key_win = unsafe { msg0_id(app, sel(c"keyWindow")) };
        if key_win.is_null() {
            return None;
        }
        ptr_to_wid.get(&(key_win as usize)).copied()
    }

    fn release_window_inputs(host: &GuiHost, id: u32, win: &mut NativeWindow, time_ms: u32) {
        for &(bit, btn) in &[
            (1u8 << 0, BTN_LEFT),
            (1u8 << 1, BTN_RIGHT),
            (1u8 << 2, BTN_MIDDLE),
        ] {
            if (win.pressed_buttons & bit) != 0 {
                win.pressed_buttons &= !bit;
                host.send_h2c(&GuiH2c::PointerButton {
                    id,
                    button: btn,
                    pressed: false,
                    time_ms,
                });
            }
        }
        let keys: Vec<u32> = win.pressed_keys.drain().collect();
        for keycode in keys {
            host.send_h2c(&GuiH2c::Key {
                id,
                keycode,
                pressed: false,
                time_ms,
            });
        }
        host.send_h2c(&GuiH2c::Modifiers {
            id,
            depressed: 0,
            latched: 0,
            locked: 0,
            group: 0,
        });
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn destroy_window_tree(
        id: u32,
        windows: &mut HashMap<u32, NativeWindow>,
        ptr_to_wid: &mut HashMap<usize, u32>,
        total_pixel_bytes: &mut usize,
        entered_wid: &mut Option<u32>,
        drag_wid: &mut Option<u32>,
        call_close: bool,
        notify_guest: bool,
        host: &GuiHost,
        time_ms: u32,
    ) {
        let mut to_remove = vec![id];
        let mut idx = 0usize;
        while idx < to_remove.len() {
            let parent = to_remove[idx];
            idx += 1;
            for (&cid, cwin) in windows.iter() {
                if cwin.parent_id == Some(parent) && !to_remove.contains(&cid) {
                    to_remove.push(cid);
                }
            }
        }
        // Destroy child popups before their parents.
        for wid in to_remove.into_iter().rev() {
            if *entered_wid == Some(wid) {
                *entered_wid = None;
            }
            if *drag_wid == Some(wid) {
                *drag_wid = None;
            }
            if let Some(mut win) = windows.remove(&wid) {
                release_window_inputs(host, wid, &mut win, time_ms);
                *total_pixel_bytes = total_pixel_bytes.saturating_sub(win.pixels.len());
                ptr_to_wid.remove(&(win.ns_window as usize));
                if let Some(parent_id) = win.parent_id
                    && let Some(parent) = windows.get(&parent_id)
                {
                    unsafe {
                        msg1_void_id(parent.ns_window, sel(c"removeChildWindow:"), win.ns_window);
                    }
                }
                unsafe {
                    if call_close {
                        msg0_void(win.ns_window, sel(c"close"));
                    }
                    msg0_void(win.ns_window, sel(c"release"));
                }
                if notify_guest {
                    host.send_h2c(&GuiH2c::CloseWindow { id: wid });
                }
            }
        }
    }

    pub fn run_loop(host: GuiHost, vmm_done: mpsc::Receiver<()>) -> io::Result<()> {
        if unsafe { pthread_main_np() } != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "GuiHost::run_event_loop must run on the macOS main thread",
            ));
        }
        let started_at = Instant::now();
        unsafe {
            let init_pool = objc_autoreleasePoolPush();
            let app = msg0_id(cls(c"NSApplication"), sel(c"sharedApplication"));
            if app.is_null() {
                objc_autoreleasePoolPop(init_pool);
                return Err(io::Error::other("failed to initialize NSApplication"));
            }
            // NSApplicationActivationPolicyRegular = 0
            let _ = msg1_bool_isize(app, sel(c"setActivationPolicy:"), 0);
            msg0_void(app, sel(c"finishLaunching"));
            msg1_void_bool(app, sel(c"activateIgnoringOtherApps:"), true);

            let color_space = CGColorSpaceCreateDeviceRGB();
            let run_loop_mode = ns_string("kCFRunLoopDefaultMode");
            let pb_type_string = ns_string("public.utf8-plain-text");

            // Query main screen dimensions and notify guest.
            let main_screen = msg0_id(cls(c"NSScreen"), sel(c"mainScreen"));
            if !main_screen.is_null() {
                let frame = msg0_rect(main_screen, sel(c"frame"));
                let backing_scale = msg0_f64(main_screen, sel(c"backingScaleFactor"));
                let scale = (backing_scale.round() as u32).clamp(1, 2);
                host.send_h2c(&GuiH2c::DisplayInfo {
                    width: (frame.size.width as u32).max(640),
                    height: (frame.size.height as u32).max(480),
                    scale,
                });
            }

            let pasteboard = msg0_id(cls(c"NSPasteboard"), sel(c"generalPasteboard"));
            let mut last_pb_count: NSInteger = if !pasteboard.is_null() {
                msg0_isize(pasteboard, sel(c"changeCount"))
            } else {
                0
            };
            let mut last_pb_poll = Instant::now();
            let mut last_guest_pb_write: Option<Instant> = None;
            let mut last_user_interaction: Option<Instant> = None;
            let mut idle_ticks: u32 = 0;

            let mut windows: HashMap<u32, NativeWindow> = HashMap::new();
            let mut ptr_to_wid: HashMap<usize, u32> = HashMap::new();
            let mut total_pixel_bytes: usize = 0;
            let mut entered_wid: Option<u32> = None;
            let mut drag_wid: Option<u32> = None;
            let mut suppressed_key_ups: HashSet<u16> = HashSet::new();
            let mut next_cascade_offset = 0.0f64;

            let sel_next_event = sel(c"nextEventMatchingMask:untilDate:inMode:dequeue:");
            let f_next_event: unsafe extern "C" fn(Id, Sel, u64, Id, Id, i8) -> Id =
                std::mem::transmute(objc_msgSend as *const ());

            loop {
                if !matches!(vmm_done.try_recv(), Err(TryRecvError::Empty)) {
                    break;
                }

                let pool = objc_autoreleasePoolPush();

                // 1. Drain a bounded batch of guest -> host GUI commands so
                // AppKit NSEvent pumping is never starved under heavy frame bursts.
                const MAX_C2H_PER_TICK: usize = 256;
                let mut c2h_count = 0usize;
                while c2h_count < MAX_C2H_PER_TICK
                    && let Ok(raw) = host.c2h_rx.try_recv()
                {
                    c2h_count += 1;
                    let Ok(msg) = GuiC2h::decode(&raw) else {
                        continue;
                    };
                    match msg {
                        GuiC2h::CreateWindow {
                            id,
                            width,
                            height,
                            is_popup,
                            parent_id,
                            x,
                            y,
                            title,
                            ..
                        } => {
                            let Some((_, initial_bytes)) = validate_frame_dims(width, height)
                            else {
                                continue;
                            };
                            let replacing = windows.contains_key(&id);
                            if !replacing && windows.len() >= MAX_WINDOWS {
                                continue;
                            }
                            let old_bytes = windows.get(&id).map_or(0, |w| w.pixels.len());
                            if check_pixel_budget(
                                total_pixel_bytes,
                                old_bytes,
                                initial_bytes,
                                MAX_TOTAL_PIXEL_BYTES,
                            )
                            .is_none()
                            {
                                continue;
                            }
                            if replacing {
                                let time_ms = started_at.elapsed().as_millis() as u32;
                                destroy_window_tree(
                                    id,
                                    &mut windows,
                                    &mut ptr_to_wid,
                                    &mut total_pixel_bytes,
                                    &mut entered_wid,
                                    &mut drag_wid,
                                    true,
                                    false,
                                    &host,
                                    time_ms,
                                );
                            }
                            let w = width;
                            let h = height;
                            let style = if is_popup {
                                NS_WINDOW_STYLE_BORDERLESS
                            } else {
                                NS_WINDOW_STYLE_TITLED
                                    | NS_WINDOW_STYLE_CLOSABLE
                                    | NS_WINDOW_STYLE_MINIATURIZABLE
                                    | NS_WINDOW_STYLE_RESIZABLE
                            };
                            let attached_parent = if is_popup && windows.contains_key(&parent_id) {
                                Some(parent_id)
                            } else {
                                None
                            };
                            let (origin_x, origin_y) = if let Some(pid) = attached_parent
                                && let Some(parent) = windows.get(&pid)
                            {
                                let pf = msg0_rect(parent.ns_window, sel(c"frame"));
                                let pcr = msg1_rect_rect(
                                    parent.ns_window,
                                    sel(c"contentRectForFrameRect:"),
                                    pf,
                                );
                                (
                                    pcr.origin.x + f64::from(x),
                                    pcr.origin.y + pcr.size.height - f64::from(y) - f64::from(h),
                                )
                            } else {
                                let off = next_cascade_offset;
                                next_cascade_offset = (next_cascade_offset + 28.0) % 224.0;
                                (160.0 + off, 160.0 + off)
                            };
                            let rect = NSRect {
                                origin: NSPoint {
                                    x: origin_x,
                                    y: origin_y,
                                },
                                size: NSSize {
                                    width: f64::from(w),
                                    height: f64::from(h),
                                },
                            };
                            let alloc_win = msg0_id(cls(c"NSWindow"), sel(c"alloc"));
                            let init_sel = sel(c"initWithContentRect:styleMask:backing:defer:");
                            let f_init: unsafe extern "C" fn(
                                Id,
                                Sel,
                                NSRect,
                                NSUInteger,
                                NSUInteger,
                                i8,
                            ) -> Id = std::mem::transmute(objc_msgSend as *const ());
                            let ns_win = f_init(
                                alloc_win,
                                init_sel,
                                rect,
                                style,
                                NS_BACKING_STORE_BUFFERED,
                                0,
                            );
                            if !ns_win.is_null() {
                                // Re-check total pixel budget after potential popup cascade removal.
                                let Some(updated_total) = check_pixel_budget(
                                    total_pixel_bytes,
                                    0,
                                    initial_bytes,
                                    MAX_TOTAL_PIXEL_BYTES,
                                ) else {
                                    msg0_void(ns_win, sel(c"close"));
                                    msg0_void(ns_win, sel(c"release"));
                                    continue;
                                };
                                msg1_void_bool(ns_win, sel(c"setReleasedWhenClosed:"), false);
                                msg1_void_bool(ns_win, sel(c"setAcceptsMouseMovedEvents:"), true);
                                if !is_popup {
                                    msg1_void_usize(
                                        ns_win,
                                        sel(c"setCollectionBehavior:"),
                                        NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_PRIMARY,
                                    );
                                }
                                let ns_title =
                                    ns_string(if title.is_empty() { "cowsh" } else { &title });
                                msg1_void_id(ns_win, sel(c"setTitle:"), ns_title);
                                let content_view = msg0_id(ns_win, sel(c"contentView"));
                                if !content_view.is_null() {
                                    msg1_void_bool(content_view, sel(c"setWantsLayer:"), true);
                                }
                                if let Some(pid) = attached_parent
                                    && let Some(parent) = windows.get(&pid)
                                {
                                    msg2_void_id_isize(
                                        parent.ns_window,
                                        sel(c"addChildWindow:ordered:"),
                                        ns_win,
                                        NS_WINDOW_ABOVE,
                                    );
                                } else if is_popup {
                                    msg1_void_id(ns_win, sel(c"orderFront:"), std::ptr::null_mut());
                                } else {
                                    msg1_void_id(
                                        ns_win,
                                        sel(c"makeKeyAndOrderFront:"),
                                        std::ptr::null_mut(),
                                    );
                                    msg1_void_bool(app, sel(c"activateIgnoringOtherApps:"), true);
                                }
                                let (init_w, init_h) = if !content_view.is_null() {
                                    let bounds = msg0_rect(content_view, sel(c"bounds"));
                                    (
                                        (bounds.size.width.round() as u32).max(1),
                                        (bounds.size.height.round() as u32).max(1),
                                    )
                                } else {
                                    (w, h)
                                };

                                total_pixel_bytes = updated_total;
                                ptr_to_wid.insert(ns_win as usize, id);
                                windows.insert(
                                    id,
                                    NativeWindow {
                                        ns_window: ns_win,
                                        content_view,
                                        is_popup,
                                        parent_id: attached_parent,
                                        width: init_w,
                                        height: init_h,
                                        frame_width: w,
                                        frame_height: h,
                                        strip_width: w,
                                        strip_height: h,
                                        frame_scale: 1,
                                        pixels: vec![0u8; initial_bytes],
                                        pending_present: None,
                                        focused: !is_popup,
                                        fullscreen: false,
                                        pressed_buttons: 0,
                                        pressed_keys: HashSet::new(),
                                    },
                                );
                                if !is_popup {
                                    host.send_h2c(&GuiH2c::Focus { id, focused: true });
                                    if init_w != w || init_h != h {
                                        host.send_h2c(&GuiH2c::Configure {
                                            id,
                                            width: init_w,
                                            height: init_h,
                                            focused: true,
                                            fullscreen: false,
                                        });
                                    }
                                }
                            }
                        }
                        GuiC2h::SetTitle { id, title } => {
                            if let Some(win) = windows.get(&id) {
                                let ns_title = ns_string(&title);
                                msg1_void_id(win.ns_window, sel(c"setTitle:"), ns_title);
                            }
                        }
                        GuiC2h::FrameStrip {
                            id,
                            width,
                            height,
                            y,
                            strip_h,
                            bgra,
                        } => {
                            if let Some(win) = windows.get_mut(&id)
                                && let Some((expected, dst_start, copy_len)) =
                                    validate_frame_strip(width, height, y, strip_h, bgra.len())
                            {
                                if win.pixels.len() != expected {
                                    let Some(next_total) = check_pixel_budget(
                                        total_pixel_bytes,
                                        win.pixels.len(),
                                        expected,
                                        MAX_TOTAL_PIXEL_BYTES,
                                    ) else {
                                        continue;
                                    };
                                    win.pixels.resize(expected, 0);
                                    total_pixel_bytes = next_total;
                                    win.pending_present = None;
                                } else if win.strip_width != width || win.strip_height != height {
                                    win.pixels.fill(0);
                                    win.pending_present = None;
                                }
                                win.strip_width = width;
                                win.strip_height = height;
                                win.pixels[dst_start..dst_start + copy_len]
                                    .copy_from_slice(&bgra[..copy_len]);
                            }
                        }
                        GuiC2h::FrameCommit {
                            id,
                            width,
                            height,
                            scale,
                        } => {
                            if let Some(win) = windows.get_mut(&id)
                                && let Some((_, expected)) = validate_frame_dims(width, height)
                                && win.strip_width == width
                                && win.strip_height == height
                                && win.pixels.len() == expected
                            {
                                win.pending_present = Some((width, height, scale.max(1)));
                            }
                        }
                        GuiC2h::DestroyWindow { id } => {
                            let time_ms = started_at.elapsed().as_millis() as u32;
                            destroy_window_tree(
                                id,
                                &mut windows,
                                &mut ptr_to_wid,
                                &mut total_pixel_bytes,
                                &mut entered_wid,
                                &mut drag_wid,
                                true,
                                false,
                                &host,
                                time_ms,
                            );
                        }
                        GuiC2h::ClipboardSet { text } => {
                            let has_key_focus = active_cowsh_key_window(app, &ptr_to_wid).is_some();
                            let recently_interacted = last_user_interaction
                                .is_some_and(|t| t.elapsed() <= GUEST_CLIPBOARD_INTERACTION_GRACE);
                            let rate_ok = last_guest_pb_write
                                .is_none_or(|t| t.elapsed() >= GUEST_CLIPBOARD_MIN_INTERVAL);
                            if !pasteboard.is_null()
                                && (has_key_focus || recently_interacted)
                                && rate_ok
                            {
                                last_guest_pb_write = Some(Instant::now());
                                msg0_isize(pasteboard, sel(c"clearContents"));
                                let ns_text = ns_string(&text);
                                let _ = msg2_bool_id_id(
                                    pasteboard,
                                    sel(c"setString:forType:"),
                                    ns_text,
                                    pb_type_string,
                                );
                                last_pb_count = msg0_isize(pasteboard, sel(c"changeCount"));
                            }
                        }
                        GuiC2h::SetFullscreen { id, fullscreen } => {
                            if let Some(win) = windows.get(&id)
                                && !win.is_popup
                            {
                                let is_fs = (msg0_usize(win.ns_window, sel(c"styleMask"))
                                    & NS_WINDOW_STYLE_FULL_SCREEN)
                                    != 0;
                                if is_fs != fullscreen {
                                    msg1_void_id(
                                        win.ns_window,
                                        sel(c"toggleFullScreen:"),
                                        std::ptr::null_mut(),
                                    );
                                } else {
                                    // Already in the requested macOS fullscreen state (for example,
                                    // the user fullscreened the macOS window first and then clicked
                                    // YouTube's fullscreen button). Send an explicit configure reply
                                    // so the Wayland client completes its xdg_toplevel transition.
                                    host.send_h2c(&GuiH2c::Configure {
                                        id,
                                        width: win.width,
                                        height: win.height,
                                        focused: win.focused,
                                        fullscreen: is_fs,
                                    });
                                }
                            }
                        }
                    }
                }

                // Present at most one coalesced CGImage per dirty window per tick.
                for win in windows.values_mut() {
                    let Some((width, height, scale)) = win.pending_present.take() else {
                        continue;
                    };
                    if win.content_view.is_null() {
                        continue;
                    }
                    let expected = (width as usize) * (height as usize) * 4;
                    if win.pixels.len() != expected {
                        continue;
                    }
                    win.frame_width = width;
                    win.frame_height = height;
                    win.frame_scale = scale;
                    let cf_data = CFDataCreate(
                        std::ptr::null(),
                        win.pixels.as_ptr(),
                        win.pixels.len() as isize,
                    );
                    if !cf_data.is_null() {
                        let provider = CGDataProviderCreateWithCFData(cf_data);
                        if !provider.is_null() {
                            let img = CGImageCreate(
                                width as usize,
                                height as usize,
                                8,
                                32,
                                (width as usize) * 4,
                                color_space,
                                K_CG_BITMAP_BYTE_ORDER_32_LITTLE
                                    | K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST,
                                provider,
                                std::ptr::null(),
                                true,
                                K_CG_RENDERING_INTENT_DEFAULT,
                            );
                            if !img.is_null() {
                                let layer = msg0_id(win.content_view, sel(c"layer"));
                                if !layer.is_null() {
                                    let cat = cls(c"CATransaction");
                                    if !cat.is_null() {
                                        msg0_void(cat, sel(c"begin"));
                                        msg1_void_bool(cat, sel(c"setDisableActions:"), true);
                                    }
                                    msg1_void_f64(
                                        layer,
                                        sel(c"setContentsScale:"),
                                        f64::from(scale),
                                    );
                                    msg1_void_id(layer, sel(c"setContents:"), img);
                                    if !cat.is_null() {
                                        msg0_void(cat, sel(c"commit"));
                                    }
                                }
                                CGImageRelease(img);
                            }
                            CGDataProviderRelease(provider);
                        }
                        CFRelease(cf_data);
                    }
                }

                // 2. Poll macOS pasteboard every ~250ms for host -> guest clipboard sync,
                // only while a cowsh GUI window is actively focused (key window).
                if !pasteboard.is_null()
                    && last_pb_poll.elapsed() >= Duration::from_millis(250)
                    && active_cowsh_key_window(app, &ptr_to_wid).is_some()
                {
                    last_pb_poll = Instant::now();
                    let count = msg0_isize(pasteboard, sel(c"changeCount"));
                    if count != last_pb_count {
                        last_pb_count = count;
                        let ns_str = msg1_id_id(pasteboard, sel(c"stringForType:"), pb_type_string);
                        let text = ns_string_to_rust(ns_str).unwrap_or_default();
                        host.send_h2c(&GuiH2c::ClipboardSet { text });
                    }
                }

                // 3. Pump macOS NSEvents with adaptive idle backoff (0ms saturated, 2ms active,
                // ramping 8ms -> 20ms -> 50ms when idle; real NSEvents always wake immediately).
                if c2h_count > 0 {
                    idle_ticks = 0;
                }
                let wait_secs = if c2h_count >= MAX_C2H_PER_TICK {
                    0.0
                } else if c2h_count > 0 {
                    0.002
                } else if idle_ticks < 8 {
                    0.008
                } else if idle_ticks < 24 {
                    0.020
                } else {
                    0.050
                };
                let mut pending_motion: Option<(u32, i32, i32, u32)> = None;
                let mut saw_event = false;
                let mut first = true;
                loop {
                    let until_date = if first {
                        first = false;
                        msg1_id_f64(
                            cls(c"NSDate"),
                            sel(c"dateWithTimeIntervalSinceNow:"),
                            wait_secs,
                        )
                    } else {
                        msg0_id(cls(c"NSDate"), sel(c"distantPast"))
                    };
                    let event = f_next_event(
                        app,
                        sel_next_event,
                        NS_EVENT_MASK_ANY,
                        until_date,
                        run_loop_mode,
                        1,
                    );
                    if event.is_null() {
                        break;
                    }
                    saw_event = true;
                    let ev_type = msg0_usize(event, sel(c"type"));
                    let ev_win = msg0_id(event, sel(c"window"));
                    let time_ms = started_at.elapsed().as_millis() as u32;
                    let is_key_event = matches!(
                        ev_type,
                        NS_EVENT_KEY_DOWN | NS_EVENT_KEY_UP | NS_EVENT_FLAGS_CHANGED
                    );
                    let is_pointer_event = matches!(
                        ev_type,
                        NS_EVENT_MOUSE_MOVED
                            | NS_EVENT_LEFT_MOUSE_DRAGGED
                            | NS_EVENT_RIGHT_MOUSE_DRAGGED
                            | NS_EVENT_OTHER_MOUSE_DRAGGED
                            | NS_EVENT_LEFT_MOUSE_DOWN
                            | NS_EVENT_LEFT_MOUSE_UP
                            | NS_EVENT_RIGHT_MOUSE_DOWN
                            | NS_EVENT_RIGHT_MOUSE_UP
                            | NS_EVENT_OTHER_MOUSE_DOWN
                            | NS_EVENT_OTHER_MOUSE_UP
                            | NS_EVENT_SCROLL_WHEEL
                    );
                    let is_drag_event = matches!(
                        ev_type,
                        NS_EVENT_LEFT_MOUSE_DRAGGED
                            | NS_EVENT_RIGHT_MOUSE_DRAGGED
                            | NS_EVENT_OTHER_MOUSE_DRAGGED
                    );
                    let is_button_up_event = matches!(
                        ev_type,
                        NS_EVENT_LEFT_MOUSE_UP | NS_EVENT_RIGHT_MOUSE_UP | NS_EVENT_OTHER_MOUSE_UP
                    );
                    let mut wid_opt = if (is_drag_event || is_button_up_event)
                        && let Some(dw) = drag_wid
                        && windows.contains_key(&dw)
                    {
                        Some(dw)
                    } else {
                        ptr_to_wid.get(&(ev_win as usize)).copied()
                    };
                    let mut used_screen_hit_test = false;
                    if is_key_event && wid_opt.is_none() {
                        wid_opt = active_cowsh_key_window(app, &ptr_to_wid).or_else(|| {
                            windows
                                .iter()
                                .find(|(_, w)| !w.is_popup && w.focused)
                                .map(|(&id, _)| id)
                        });
                    } else if is_pointer_event
                        && !(is_drag_event || is_button_up_event)
                        && (wid_opt.is_none()
                            || matches!(ev_type, NS_EVENT_MOUSE_MOVED | NS_EVENT_SCROLL_WHEEL))
                    {
                        let screen_pt = msg0_point(cls(c"NSEvent"), sel(c"mouseLocation"));
                        let win_num = msg2_isize_point_isize(
                            cls(c"NSWindow"),
                            sel(c"windowNumberAtPoint:belowWindowWithWindowNumber:"),
                            screen_pt,
                            0,
                        );
                        if win_num > 0 {
                            if let Some((&hit_wid, _)) = windows.iter().find(|(_, w)| {
                                msg0_isize(w.ns_window, sel(c"windowNumber")) == win_num
                            }) {
                                if wid_opt != Some(hit_wid) {
                                    wid_opt = Some(hit_wid);
                                    used_screen_hit_test = true;
                                }
                            } else if matches!(
                                ev_type,
                                NS_EVENT_MOUSE_MOVED | NS_EVENT_SCROLL_WHEEL
                            ) {
                                // Occluded by a non-cowsh window on top; do not deliver hover/scroll.
                                wid_opt = None;
                            }
                        }
                    }

                    let mut swallow = false;
                    if let Some(wid) = wid_opt
                        && let Some(win) = windows.get_mut(&wid)
                    {
                        let pointer_coords = |event: Id, win: &NativeWindow, from_screen: bool| {
                            if win.content_view.is_null() {
                                return (0, 0, false);
                            }
                            let win_pt = if from_screen || ev_win != win.ns_window {
                                let screen_pt = msg0_point(cls(c"NSEvent"), sel(c"mouseLocation"));
                                msg1_point_point(
                                    win.ns_window,
                                    sel(c"convertPointFromScreen:"),
                                    screen_pt,
                                )
                            } else {
                                msg0_point(event, sel(c"locationInWindow"))
                            };
                            let view_pt = msg2_point_point_id(
                                win.content_view,
                                sel(c"convertPoint:fromView:"),
                                win_pt,
                                std::ptr::null_mut(),
                            );
                            let bounds = msg0_rect(win.content_view, sel(c"bounds"));
                            let view_x = view_pt.x - bounds.origin.x;
                            let view_y = bounds.origin.y + bounds.size.height - view_pt.y;
                            let scale = u32::from(win.frame_scale.max(1));
                            scale_pointer_to_frame(
                                view_x,
                                view_y,
                                bounds.size.width,
                                bounds.size.height,
                                (win.frame_width / scale).max(1),
                                (win.frame_height / scale).max(1),
                            )
                        };

                        match ev_type {
                            NS_EVENT_MOUSE_MOVED
                            | NS_EVENT_LEFT_MOUSE_DRAGGED
                            | NS_EVENT_RIGHT_MOUSE_DRAGGED
                            | NS_EVENT_OTHER_MOUSE_DRAGGED => {
                                let is_dragging = is_drag_event && drag_wid == Some(wid);
                                if is_dragging {
                                    last_user_interaction = Some(Instant::now());
                                }
                                let (x, y, inside) =
                                    pointer_coords(event, win, used_screen_hit_test || is_dragging);
                                if (inside || is_dragging) && entered_wid != Some(wid) {
                                    if let Some((mid, mx, my, mt)) = pending_motion.take() {
                                        host.send_h2c(&GuiH2c::PointerMotion {
                                            id: mid,
                                            x: mx,
                                            y: my,
                                            time_ms: mt,
                                        });
                                    }
                                    if let Some(old_wid) = entered_wid {
                                        host.send_h2c(&GuiH2c::PointerLeave { id: old_wid });
                                    }
                                    entered_wid = Some(wid);
                                    host.send_h2c(&GuiH2c::PointerEnter { id: wid, x, y });
                                } else if !inside && !is_dragging && entered_wid == Some(wid) {
                                    pending_motion = None;
                                    entered_wid = None;
                                    host.send_h2c(&GuiH2c::PointerLeave { id: wid });
                                }
                                if inside || is_dragging {
                                    if let Some((mid, mx, my, mt)) = pending_motion
                                        && mid != wid
                                    {
                                        host.send_h2c(&GuiH2c::PointerMotion {
                                            id: mid,
                                            x: mx,
                                            y: my,
                                            time_ms: mt,
                                        });
                                    }
                                    pending_motion = Some((wid, x, y, time_ms));
                                }
                            }
                            NS_EVENT_LEFT_MOUSE_DOWN
                            | NS_EVENT_LEFT_MOUSE_UP
                            | NS_EVENT_RIGHT_MOUSE_DOWN
                            | NS_EVENT_RIGHT_MOUSE_UP
                            | NS_EVENT_OTHER_MOUSE_DOWN
                            | NS_EVENT_OTHER_MOUSE_UP => {
                                pending_motion = None;
                                let (x, y, inside) = pointer_coords(
                                    event,
                                    win,
                                    used_screen_hit_test || drag_wid == Some(wid),
                                );
                                let (button, pressed, btn_bit) = match ev_type {
                                    NS_EVENT_LEFT_MOUSE_DOWN => (BTN_LEFT, true, 1u8 << 0),
                                    NS_EVENT_LEFT_MOUSE_UP => (BTN_LEFT, false, 1u8 << 0),
                                    NS_EVENT_RIGHT_MOUSE_DOWN => (BTN_RIGHT, true, 1u8 << 1),
                                    NS_EVENT_RIGHT_MOUSE_UP => (BTN_RIGHT, false, 1u8 << 1),
                                    NS_EVENT_OTHER_MOUSE_DOWN => (BTN_MIDDLE, true, 1u8 << 2),
                                    _ => (BTN_MIDDLE, false, 1u8 << 2),
                                };
                                let should_send = if pressed {
                                    if inside {
                                        win.pressed_buttons |= btn_bit;
                                        drag_wid = Some(wid);
                                        last_user_interaction = Some(Instant::now());
                                        true
                                    } else {
                                        false
                                    }
                                } else if (win.pressed_buttons & btn_bit) != 0 {
                                    win.pressed_buttons &= !btn_bit;
                                    if win.pressed_buttons == 0 && drag_wid == Some(wid) {
                                        drag_wid = None;
                                    }
                                    true
                                } else {
                                    false
                                };
                                if should_send {
                                    if inside || !pressed {
                                        if inside && entered_wid != Some(wid) {
                                            if let Some(old_wid) = entered_wid {
                                                host.send_h2c(&GuiH2c::PointerLeave {
                                                    id: old_wid,
                                                });
                                            }
                                            entered_wid = Some(wid);
                                            host.send_h2c(&GuiH2c::PointerEnter { id: wid, x, y });
                                        }
                                        if inside {
                                            host.send_h2c(&GuiH2c::PointerMotion {
                                                id: wid,
                                                x,
                                                y,
                                                time_ms,
                                            });
                                        }
                                    }
                                    host.send_h2c(&GuiH2c::PointerButton {
                                        id: wid,
                                        button,
                                        pressed,
                                        time_ms,
                                    });
                                }
                            }
                            NS_EVENT_SCROLL_WHEEL => {
                                let (x, y, inside) =
                                    pointer_coords(event, win, used_screen_hit_test);
                                if inside && entered_wid != Some(wid) {
                                    if let Some(old_wid) = entered_wid {
                                        host.send_h2c(&GuiH2c::PointerLeave { id: old_wid });
                                    }
                                    entered_wid = Some(wid);
                                    host.send_h2c(&GuiH2c::PointerEnter { id: wid, x, y });
                                }
                                let dx = msg0_f64(event, sel(c"scrollingDeltaX"));
                                let dy = msg0_f64(event, sel(c"scrollingDeltaY"));
                                let precise = msg0_bool(event, sel(c"hasPreciseScrollingDeltas"));
                                let scale = if precise { 10.0 } else { 150.0 };
                                let dx_tenths = (-dx * scale).round() as i32;
                                let dy_tenths = (-dy * scale).round() as i32;
                                if dx_tenths != 0 || dy_tenths != 0 {
                                    host.send_h2c(&GuiH2c::PointerScroll {
                                        id: wid,
                                        dx_tenths,
                                        dy_tenths,
                                        time_ms,
                                    });
                                }
                            }
                            NS_EVENT_KEY_DOWN | NS_EVENT_KEY_UP => {
                                const NS_SHIFT: u64 = 1 << 17;
                                const NS_CTRL: u64 = 1 << 18;
                                const NS_OPT: u64 = 1 << 19;
                                const NS_CMD: u64 = 1 << 20;
                                const RELEVANT_MODS: u64 = NS_SHIFT | NS_CTRL | NS_OPT | NS_CMD;

                                let pressed = ev_type == NS_EVENT_KEY_DOWN;
                                let mac_kc = msg0_u16(event, sel(c"keyCode"));
                                let flags = msg0_usize(event, sel(c"modifierFlags")) as u64;
                                let mods = flags & RELEVANT_MODS;
                                if pressed {
                                    last_user_interaction = Some(Instant::now());
                                }
                                if !pressed && suppressed_key_ups.remove(&mac_kc) {
                                    // Swallow matching keyUp for Cmd+Q / Ctrl+Cmd+F.
                                } else if pressed && mods == NS_CMD && mac_kc == 0x0C {
                                    // Cmd+Q asks all guest windows to close cleanly.
                                    suppressed_key_ups.insert(mac_kc);
                                    for &all_wid in windows.keys() {
                                        host.send_h2c(&GuiH2c::CloseWindow { id: all_wid });
                                    }
                                } else if pressed && mods == (NS_CMD | NS_CTRL) && mac_kc == 0x03 {
                                    // Ctrl+Cmd+F toggles native macOS Full Screen.
                                    suppressed_key_ups.insert(mac_kc);
                                    if !win.is_popup {
                                        msg1_void_id(
                                            win.ns_window,
                                            sel(c"toggleFullScreen:"),
                                            std::ptr::null_mut(),
                                        );
                                    }
                                } else if let Some(evdev_kc) = macos_keycode_to_evdev(mac_kc) {
                                    if pressed {
                                        win.pressed_keys.insert(evdev_kc);
                                    } else {
                                        win.pressed_keys.remove(&evdev_kc);
                                    }
                                    let (depressed, locked) = macos_modifiers_to_xkb(flags);
                                    host.send_h2c(&GuiH2c::Modifiers {
                                        id: wid,
                                        depressed,
                                        latched: 0,
                                        locked,
                                        group: 0,
                                    });
                                    host.send_h2c(&GuiH2c::Key {
                                        id: wid,
                                        keycode: evdev_kc,
                                        pressed,
                                        time_ms,
                                    });
                                }
                                swallow = true;
                            }
                            NS_EVENT_FLAGS_CHANGED => {
                                let flags = msg0_usize(event, sel(c"modifierFlags")) as u64;
                                let (depressed, locked) = macos_modifiers_to_xkb(flags);
                                host.send_h2c(&GuiH2c::Modifiers {
                                    id: wid,
                                    depressed,
                                    latched: 0,
                                    locked,
                                    group: 0,
                                });
                            }
                            _ => {}
                        }
                    }

                    if !swallow {
                        msg1_void_id(app, sel(c"sendEvent:"), event);
                    }
                }
                if saw_event || c2h_count > 0 {
                    idle_ticks = 0;
                } else {
                    idle_ticks = idle_ticks.saturating_add(1);
                }
                if let Some((mid, mx, my, mt)) = pending_motion.take() {
                    host.send_h2c(&GuiH2c::PointerMotion {
                        id: mid,
                        x: mx,
                        y: my,
                        time_ms: mt,
                    });
                }

                // 4. Sync window close, resize, and focus state back to guest.
                let app_hidden = msg0_bool(app, sel(c"isHidden"));
                let tick_time_ms = started_at.elapsed().as_millis() as u32;
                let mut closed_wids = Vec::new();
                for (&wid, win) in &mut windows {
                    let visible = msg0_bool(win.ns_window, sel(c"isVisible"));
                    let miniaturized = msg0_bool(win.ns_window, sel(c"isMiniaturized"));
                    if !visible && !app_hidden && !miniaturized {
                        closed_wids.push(wid);
                        continue;
                    }
                    if !win.is_popup {
                        let is_key = !app_hidden && msg0_bool(win.ns_window, sel(c"isKeyWindow"));
                        if is_key != win.focused {
                            win.focused = is_key;
                            if !is_key {
                                if drag_wid == Some(wid) {
                                    drag_wid = None;
                                }
                                release_window_inputs(&host, wid, win, tick_time_ms);
                            }
                            host.send_h2c(&GuiH2c::Focus {
                                id: wid,
                                focused: is_key,
                            });
                        }
                        if !win.content_view.is_null() {
                            let bounds = msg0_rect(win.content_view, sel(c"bounds"));
                            let cur_w = (bounds.size.width.round() as u32).max(1);
                            let cur_h = (bounds.size.height.round() as u32).max(1);
                            let is_fs = (msg0_usize(win.ns_window, sel(c"styleMask"))
                                & NS_WINDOW_STYLE_FULL_SCREEN)
                                != 0;
                            if cur_w != win.width || cur_h != win.height || is_fs != win.fullscreen
                            {
                                win.width = cur_w;
                                win.height = cur_h;
                                win.fullscreen = is_fs;
                                host.send_h2c(&GuiH2c::Configure {
                                    id: wid,
                                    width: cur_w,
                                    height: cur_h,
                                    focused: win.focused,
                                    fullscreen: is_fs,
                                });
                            }
                        }
                    }
                }
                for wid in closed_wids {
                    destroy_window_tree(
                        wid,
                        &mut windows,
                        &mut ptr_to_wid,
                        &mut total_pixel_bytes,
                        &mut entered_wid,
                        &mut drag_wid,
                        false,
                        true,
                        &host,
                        tick_time_ms,
                    );
                }

                objc_autoreleasePoolPop(pool);
            }

            // Clean up any remaining windows on VMM exit.
            let cleanup_pool = objc_autoreleasePoolPush();
            let remaining: Vec<u32> = windows.keys().copied().collect();
            let time_ms = started_at.elapsed().as_millis() as u32;
            for wid in remaining {
                destroy_window_tree(
                    wid,
                    &mut windows,
                    &mut ptr_to_wid,
                    &mut total_pixel_bytes,
                    &mut entered_wid,
                    &mut drag_wid,
                    true,
                    false,
                    &host,
                    time_ms,
                );
            }
            if !color_space.is_null() {
                CGColorSpaceRelease(color_space);
            }
            objc_autoreleasePoolPop(cleanup_pool);
            objc_autoreleasePoolPop(init_pool);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_keycodes_map_to_expected_linux_evdev() {
        assert_eq!(macos_keycode_to_evdev(0x00), Some(30)); // A
        assert_eq!(macos_keycode_to_evdev(0x24), Some(28)); // Return
        assert_eq!(macos_keycode_to_evdev(0x31), Some(57)); // Space
        assert_eq!(macos_keycode_to_evdev(0x35), Some(1)); // Escape
        assert_eq!(macos_keycode_to_evdev(0x7E), Some(103)); // Up arrow
        assert_eq!(macos_keycode_to_evdev(0xFFFF), None);
    }

    #[test]
    fn macos_modifier_flags_map_to_xkb_masks() {
        let (dep, loc) = macos_modifiers_to_xkb((1 << 17) | (1 << 18) | (1 << 16));
        assert_eq!(dep, (1 << 0) | (1 << 2)); // Shift + Ctrl
        assert_eq!(loc, 1 << 1); // CapsLock
    }

    #[test]
    fn gui_host_bridge_signals_notify_pipe_on_h2c() {
        let (host, bridge) = GuiHost::new().unwrap();
        let msg = GuiH2c::CloseWindow { id: 7 };
        host.send_h2c(&msg);

        let raw = bridge.h2c_rx.try_recv().unwrap();
        assert_eq!(GuiH2c::decode(&raw).unwrap(), msg);

        let mut byte = [0u8; 1];
        let rc = unsafe {
            libc::read(
                bridge.h2c_notify_fd.as_raw_fd(),
                byte.as_mut_ptr().cast(),
                1,
            )
        };
        assert_eq!(rc, 1);
    }

    #[test]
    fn pointer_scaling_maps_stretched_view_coords_to_guest_frame() {
        // 1:1 case
        assert_eq!(
            scale_pointer_to_frame(400.0, 300.0, 1280.0, 800.0, 1280, 800),
            (400, 300, true)
        );
        // Guest buffer (1280x1000) squashed into macOS content view (1200x800)
        assert_eq!(
            scale_pointer_to_frame(600.0, 400.0, 1200.0, 800.0, 1280, 1000),
            (640, 500, true)
        );
        // Out of bounds stays outside
        assert!(!scale_pointer_to_frame(-5.0, 10.0, 1200.0, 800.0, 1280, 1000).2);
    }

    #[test]
    fn frame_strip_validation_rejects_overflow_oob_and_unaligned_buffers() {
        assert_eq!(validate_frame_dims(0, 100), None);
        assert_eq!(validate_frame_dims(100, 0), None);
        assert_eq!(validate_frame_dims(MAX_WINDOW_DIM + 1, 100), None);
        assert_eq!(validate_frame_dims(100, MAX_WINDOW_DIM + 1), None);
        assert_eq!(validate_frame_dims(10, 20), Some((40, 800)));

        // Valid strip covering rows 2..5 of a 10x20 image (3 * 40 = 120 bytes)
        assert_eq!(
            validate_frame_strip(10, 20, 2, 3, 120),
            Some((800, 80, 120))
        );
        // Overflow in y + strip_h
        assert_eq!(validate_frame_strip(10, 20, u32::MAX, 2, 80), None);
        // Out of bounds y + strip_h > height
        assert_eq!(validate_frame_strip(10, 20, 18, 3, 120), None);
        // Zero strip height
        assert_eq!(validate_frame_strip(10, 20, 0, 0, 0), None);
        // Truncated buffer (< copy_len)
        assert_eq!(validate_frame_strip(10, 20, 0, 2, 79), None);
        // Misaligned buffer (not a multiple of row_bytes)
        assert_eq!(validate_frame_strip(10, 20, 0, 2, 81), None);

        // Total pixel buffer budget check
        assert_eq!(check_pixel_budget(100, 40, 60, 120), Some(120));
        assert_eq!(check_pixel_budget(100, 40, 61, 120), None);
        assert_eq!(check_pixel_budget(10, 40, 10, 120), None);

        // ISO/JIS/numpad mappings
        assert_eq!(macos_keycode_to_evdev(0x0A), Some(86));
        assert_eq!(macos_keycode_to_evdev(0x4C), Some(96));
        assert_eq!(macos_keycode_to_evdev(0x5D), Some(124));
    }
}
