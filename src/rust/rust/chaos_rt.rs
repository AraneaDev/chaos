//! What every switch in a changed file asks. Chaos compiles this for each audit, with the compiler
//! of the project, and it is linked into the tests from outside. See `helper.rs` for what the
//! variables and the files hold.
//!
//! It can run before `main` and inside of an allocator or a signal handler. So it takes no memory,
//! holds no lock, and calls nothing of the program itself. It prints nothing and changes no
//! environment variable.

#![no_std]

use core::ffi::{c_char, c_int, c_void};
use core::ptr::null_mut;
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicU8, AtomicUsize};

/// The file for a process that was not told anything, with a zero at its end.
static LOST: &[u8] = include_bytes!("lost_path");

/// The switch that is on, as `on` gets it. Zero is none.
static ACTIVE: AtomicU64 = AtomicU64::new(0);
/// The build that the switches have to be of. Zero when nobody told.
static TOKEN: AtomicU64 = AtomicU64::new(0);
static REACHED: AtomicPtr<u8> = AtomicPtr::new(null_mut());
static LENGTH: AtomicUsize = AtomicUsize::new(0);
static HAS_STARTED: AtomicBool = AtomicBool::new(false);

const READ_AND_WRITE: c_int = 2;
#[cfg(target_os = "linux")]
const NOT_FOR_CHILDREN: c_int = 0o2000000;
#[cfg(not(target_os = "linux"))]
const NOT_FOR_CHILDREN: c_int = 0x0100_0000;
const FROM_THE_END: c_int = 2;
const READ_WRITE_PAGES: c_int = 3;
const SHARED: c_int = 1;

extern "C" {
    fn getenv(name: *const c_char) -> *const c_char;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn lseek(file: c_int, by: isize, from: c_int) -> isize;
    fn mmap(at: *mut c_void, len: usize, may: c_int, how: c_int, file: c_int, by: isize)
        -> *mut c_void;
    fn close(file: c_int) -> c_int;
}

/// A number as it is written, and nothing else.
unsafe fn number(name: *const c_char) -> Option<u64> {
    let mut at = getenv(name);
    if at.is_null() || *at == 0 {
        return None;
    }
    let mut value = 0u64;
    while *at != 0 {
        let digit = (*at as u8).wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        value = value.wrapping_mul(10).wrapping_add(digit as u64);
        at = at.add(1);
    }
    Some(value)
}

unsafe fn map(path: *const c_char) -> bool {
    if path.is_null() {
        return false;
    }
    let file = open(path, READ_AND_WRITE | NOT_FOR_CHILDREN);
    if file < 0 {
        return false;
    }
    let len = lseek(file, 0, FROM_THE_END);
    let mut at = null_mut();
    if len > 0 {
        at = mmap(null_mut(), len as usize, READ_WRITE_PAGES, SHARED, file, 0);
    }
    close(file);
    // An address of -1 says that it did not work.
    if at.is_null() || at as isize == -1 {
        return false;
    }
    LENGTH.store(len as usize, Relaxed);
    REACHED.store(at as *mut u8, Release);
    true
}

/// Running this twice does no harm, so two threads that both begin here need no lock.
extern "C" fn start() {
    if HAS_STARTED.load(Acquire) {
        return;
    }
    unsafe {
        let active = number(c"CHAOS_ACTIVE".as_ptr());
        let token = number(c"CHAOS_TOKEN".as_ptr());
        let is_told = match (active, token) {
            (Some(active), Some(token)) => {
                let is_mapped = map(getenv(c"CHAOS_REACH".as_ptr()));
                if is_mapped {
                    TOKEN.store(token, Relaxed);
                }
                if is_mapped && active != 0 {
                    ACTIVE.store(token << 32 | active, Relaxed);
                }
                is_mapped
            }
            _ => false,
        };
        if !is_told {
            map(LOST.as_ptr() as *const c_char);
        }
    }
    HAS_STARTED.store(true, Release);
}

#[used]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".init_array")]
#[cfg_attr(target_vendor = "apple", link_section = "__DATA,__mod_init_func")]
static START: extern "C" fn() = start;

/// Whether the file has a byte for this. When it has none, that is noted as another build is.
fn mark(at: usize) -> bool {
    let reached = REACHED.load(Acquire);
    if reached.is_null() {
        return false;
    }
    let has_one = at < LENGTH.load(Relaxed);
    let at = if has_one { at } else { 0 };
    let byte = unsafe { AtomicU8::from_ptr(reached.add(at)) };
    // Reading does not take the byte away from other threads.
    if byte.load(Relaxed) == 0 {
        byte.store(1, Relaxed);
    }
    has_one
}

/// Whether the change with this number is on. The upper half is the build, the lower half the
/// number of the change. It is deprecated so that the compiler names each switch that it compiles.
#[deprecated(note = "chaos")]
#[inline(never)]
pub fn on(n: u64) -> bool {
    // When nothing ran it before `main`.
    if !HAS_STARTED.load(Acquire) {
        start();
    }
    let token = TOKEN.load(Relaxed);
    if token != 0 && token != n >> 32 {
        mark(0);
        return false;
    }
    // A change that cannot say that it was reached stays off.
    mark(n as u32 as usize) && ACTIVE.load(Relaxed) == n
}
