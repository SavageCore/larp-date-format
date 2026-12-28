//! Finding the title image among the process's loaded modules.

use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::slice;

use crate::date_format::{FORMAT_CALL_SITE_RVA, FORMAT_ENTRY, FORMAT_RVA};

type Handle = *mut c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn K32EnumProcessModules(
        process: Handle,
        modules: *mut Handle,
        size: u32,
        needed: *mut u32,
    ) -> i32;
}

/// The base of the first loaded module that is the supported title build.
pub fn matching_title_image() -> Option<usize> {
    let mut modules = [ptr::null_mut(); 1024];
    let mut needed = 0u32;
    // SAFETY: the current process's pseudo handle and a local array.
    let listed = unsafe {
        K32EnumProcessModules(
            GetCurrentProcess(),
            modules.as_mut_ptr(),
            mem::size_of_val(&modules) as u32,
            &mut needed,
        )
    };
    if listed == 0 {
        return None;
    }
    let count = (needed as usize / mem::size_of::<Handle>()).min(modules.len());
    modules[..count]
        .iter()
        .map(|&module| module as usize)
        .find(|&base| matches_title(base))
}

/// True when `base` is the supported title image: a PE whose formatter
/// entry is the expected prologue and whose save-slot call site calls
/// that formatter. This is name-agnostic, so it works under any loader
/// that maps the image as a module.
pub fn matches_title(base: usize) -> bool {
    if base == 0 {
        return false;
    }
    // SAFETY: base is a module handle from the loader, so its PE image is
    // mapped and readable; the PE header is checked before anything further.
    unsafe {
        if ptr::read_unaligned(base as *const u16) != 0x5a4d {
            return false; // "MZ"
        }
        let nt = base + ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
        if ptr::read_unaligned(nt as *const u32) != u32::from_le_bytes(*b"PE\0\0") {
            return false;
        }
        let image_size = ptr::read_unaligned((nt + 0x50) as *const u32) as usize;
        if image_size < FORMAT_RVA + FORMAT_ENTRY.len()
            || image_size < FORMAT_CALL_SITE_RVA + 5
        {
            return false;
        }
        let entry = slice::from_raw_parts((base + FORMAT_RVA) as *const u8, FORMAT_ENTRY.len());
        let call = slice::from_raw_parts((base + FORMAT_CALL_SITE_RVA) as *const u8, 5);
        entry == &FORMAT_ENTRY[..] && is_call_to(call, base + FORMAT_CALL_SITE_RVA, base + FORMAT_RVA)
    }
}

/// True when `bytes` is a five-byte relative call at `at` to `target`.
fn is_call_to(bytes: &[u8], at: usize, target: usize) -> bool {
    bytes.first() == Some(&0xe8)
        && bytes
            .get(1..5)
            .is_some_and(|disp| i32::from_le_bytes(disp.try_into().unwrap()) as i64
                == target as i64 - at as i64 - 5)
}
