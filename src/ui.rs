//! A standalone Date Format row in the title's Settings UI tab.
//!
//! The row is a single choice slider appended to the title's own
//! *Units of Measurement* section (the last section of the UI tab,
//! below Clock Format) when the settings page is filled. It writes the
//! same `date_format` key the date hook reads, so the menu and the
//! conversion agree.
//!
//! The title's settings page is filled by whichever menu provider the
//! runner loaded (the stock filler, Native Settings, or the VISE host
//! under Tequila), and every one of them finishes by sorting the page
//! through the title's sort function. This module hooks that sort and
//! the text lookup instead of the row filler itself, so it coexists
//! with any filler: at sort time the page's sections are complete, and
//! the row is appended before the sort so the page's own totals
//! include it.
//!
//! Providers usually hook the sort and lookup before this module runs
//! (Native Settings refuses to load over somebody else's hooks, so it
//! must win that race), so after a grace period this module *chains*
//! onto an existing hook when one is there: redirecting its entry jump
//! through this module, which appends the row and then calls the
//! previous hook unchanged. Where a site is still untouched it hooks
//! directly, as usual.

use std::ffi::{CString, c_char, c_void};
use std::mem::transmute;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use crate::date_format::{self, DateTime, Order, YearForm};
use crate::detour;
use crate::notify::say;

/// The UI settings tab category.
const UI_CATEGORY: u32 = 0xE1FA_E40B;
/// Page sort `(page, visible_out) -> total`.
const SORT_RVA: usize = 0x239_E0A0;
/// push r14; push rsi; push rdi; push rbx; sub rsp, 28h.
const SORT_ENTRY: [u8; 9] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28];
/// Header token of Units of Measurement, and the label token of its
/// last row (Clock Format). Both are the title's string IDs for those
/// texts, read back from the running game under Tequila/VISE;
/// the section is matched by either.
const UNITS_HEADER: u32 = 0x3290_C5DE;
const CLOCK_LABEL: u32 = 0x0688_DCD1;
/// Combined date+time string builder `(datetime, out, unused) -> ()`.
/// Its output buffer is large enough for the full-year form, unlike
/// the formatter's own nine-byte buffers, so the year expansion for
/// wrapper-built strings happens here.
const WRAPPER_RVA: usize = 0x289_5270;
/// push rsi; push rdi; push rbx; sub rsp, 40h.
const WRAPPER_ENTRY: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40];
/// Save-slot item builder `(item, slot, mode) -> ()`. After it runs,
/// the item's date string (at +0x40) is expanded to the full year.
const BUILDER_RVA: usize = 0x239_80E0;
/// push r14; push rsi; push rdi; push rbp; push rbx; sub rsp, 440h.
const BUILDER_ENTRY: [u8; 13] = [
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x40, 0x04, 0x00, 0x00,
];
/// The title's string-assign function the builder itself uses.
const STRING_ASSIGN_RVA: usize = 0xC1B970;
/// Menu update `(menu) -> ()`, called while the settings page is
/// open. Used to refresh the row's label after an edit so it
/// refreshes immediately even under a filler that caches it.
const UPDATE_RVA: usize = 0x23A_5BF0;
/// push rsi; sub rsp, 20h; mov byte [rcx+1b8ch], 1; mov rsi, rcx.
const UPDATE_ENTRY: [u8; 15] = [
    0x56, 0x48, 0x83, 0xec, 0x20, 0x80, 0xb9, 0x8c, 0x1b, 0x00, 0x00, 0x01, 0x48, 0x89, 0xce,
];
/// Text lookup `(context, hash, flag) -> *const c_char`.
const TEXT_RVA: usize = 0x375_D280;
/// push rsi; push rdi; push rbx; sub rsp, 40h; xor r9d, r9d; xor esi, esi.
const TEXT_ENTRY: [u8; 12] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x45, 0x31, 0xc9, 0x31, 0xf6,
];

/// Text tokens for the row's label and description. Bit 15 is the
/// generation toggle the binding sync flips (see `sync_slider`).
/// Native Settings owns the 0xBF1C/0xBF1D token space for its rows, so
/// ours live in 0xBF1E to avoid colliding with its slots when both
/// providers are chained onto the same hooks.
const LABEL_TOKEN: u32 = 0xBF1E_0000;
const DESCRIPTION_TOKEN: u32 = LABEL_TOKEN + 1;
const GENERATION_BIT: u32 = 0x8000;
/// Choice-slider widget id the title uses for stock choice rows.
const CHOICE_WIDGET: u32 = 0xE870_16BD;
/// Row labels per choice index (month/day/year first).
const CHOICE_LABELS: [&str; 3] = [
    "Date Format: Month/Day/Year",
    "Date Format: Day/Month/Year",
    "Date Format: Year/Month/Day",
];
/// The label text actually served. One stable buffer, rewritten on
/// every edit: a filler that caches the returned pointer (VISE's does
/// not re-run the sync callback, so the token flip alone may never be
/// seen) then still displays the new choice.
static mut LABEL_BUF: [u8; 32] = *b"Date Format: Day/Month/Year\0\0\0\0\0";

fn label_slot(index: i32) -> usize {
    usize::try_from(index).ok().filter(|&slot| slot < CHOICE_LABELS.len()).unwrap_or(1)
}

fn set_label_buffer(index: i32) {
    let label = CHOICE_LABELS[label_slot(index)];
    // SAFETY: LABEL_BUF is this module's own static buffer; callers run
    // on the title's UI thread like every other menu callback here.
    unsafe {
        let buf = ptr::addr_of_mut!(LABEL_BUF).cast::<u8>();
        ptr::write_bytes(buf, 0, 32);
        ptr::copy_nonoverlapping(label.as_ptr(), buf, label.len().min(31));
    }
}

fn label_buffer_ptr() -> *const c_char {
    // The buffer outlives the process and is always terminated.
    ptr::addr_of!(LABEL_BUF).cast()
}

/// Text tokens for the year row's label and description.
const YEAR_LABEL_TOKEN: u32 = LABEL_TOKEN + 2;
const YEAR_DESCRIPTION_TOKEN: u32 = LABEL_TOKEN + 3;
/// Year row labels per choice index (two-digit first, full second).
const YEAR_CHOICE_LABELS: [&str; 2] = [
    "Year Format: Two-digit year",
    "Year Format: Full year",
];
static mut YEAR_LABEL_BUF: [u8; 32] = *b"Year Format: Full year\0\0\0\0\0\0\0\0\0\0";
/// The year row's default choice: full year.
const YEAR_DEFAULT_INDEX: i32 = YearForm::Full.index();
const YEAR_CHOICE_COUNT: i32 = 2;
/// The choice the year row shows. Seeded from the configured form.
static YEAR_INDEX: AtomicI32 = AtomicI32::new(YEAR_DEFAULT_INDEX);

fn year_current_index() -> i32 {
    let index = YEAR_INDEX.load(Ordering::Acquire);
    if YearForm::from_index(index).is_some() {
        index
    } else {
        YEAR_DEFAULT_INDEX
    }
}

fn set_year_label_buffer(index: i32) {
    let slot = usize::try_from(index)
        .ok()
        .filter(|&slot| slot < YEAR_CHOICE_LABELS.len())
        .unwrap_or(1);
    let label = YEAR_CHOICE_LABELS[slot];
    // SAFETY: YEAR_LABEL_BUF is this module's own static buffer.
    unsafe {
        let buf = ptr::addr_of_mut!(YEAR_LABEL_BUF).cast::<u8>();
        ptr::write_bytes(buf, 0, 32);
        ptr::copy_nonoverlapping(label.as_ptr(), buf, label.len().min(31));
    }
}

fn year_label_buffer_ptr() -> *const c_char {
    ptr::addr_of!(YEAR_LABEL_BUF).cast()
}

/// Which of the two rows a slider belongs to, by its label token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SliderKind {
    Date,
    Year,
}

fn slider_kind(slider: *mut Slider) -> SliderKind {
    // SAFETY: slider is one of this module's own row widgets.
    let label = unsafe { (*slider).label } & !GENERATION_BIT;
    if label == YEAR_LABEL_TOKEN {
        SliderKind::Year
    } else {
        SliderKind::Date
    }
}

/// `(current, default, choice count)` for a row kind.
fn kind_state(kind: SliderKind) -> (i32, i32, i32) {
    match kind {
        SliderKind::Date => (current_index(), DEFAULT_INDEX, CHOICE_COUNT),
        SliderKind::Year => (year_current_index(), YEAR_DEFAULT_INDEX, YEAR_CHOICE_COUNT),
    }
}
/// The slider's default choice: the title's month/day/year order.
const DEFAULT_INDEX: i32 = Order::MonthDayYear.index();
const CHOICE_COUNT: i32 = 3;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_SORT: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_TEXT: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_UPDATE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_WRAPPER: AtomicUsize = AtomicUsize::new(0);
static PREV_WRAPPER: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_BUILDER: AtomicUsize = AtomicUsize::new(0);
static PREV_BUILDER: AtomicUsize = AtomicUsize::new(0);
/// Set by slider_apply; consumed by the update hook to refresh once.
static UPDATE_DIRTY: AtomicBool = AtomicBool::new(false);

/// Previous hook targets when chaining onto another provider's hook.
static PREV_SORT: AtomicUsize = AtomicUsize::new(0);
static PREV_TEXT: AtomicUsize = AtomicUsize::new(0);
static PREV_UPDATE: AtomicUsize = AtomicUsize::new(0);
/// The slider most recently appended, for the post-hook survival check.
static APPENDED_ITEM: AtomicUsize = AtomicUsize::new(0);
/// Row fills/syncs since start; bumped when the choice changes so the
/// label text is pushed again.
static GENERATION: AtomicUsize = AtomicUsize::new(0);
/// The choice the row shows. Seeded from the configured order.
static CURRENT_INDEX: AtomicI32 = AtomicI32::new(DEFAULT_INDEX);
static VTABLES: OnceLock<Vtables> = OnceLock::new();

fn current_index() -> i32 {
    CURRENT_INDEX.load(Ordering::Acquire)
}

/// Waits out a grace period so another menu provider (Native
/// Settings, the VISE host) can hook the sort and text lookup first —
/// Native Settings refuses to load over hooks that are already in
/// place — then installs, chaining onto any hook that is there by
/// then. Runs on its own thread: the date detour must not wait on it.
pub fn install_deferred(base: usize) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(15));
        install(base);
    });
}

/// How a hook site is currently occupied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Site {
    /// Stock bytes: hook directly with a detour.
    Direct,
    /// A jump (E9 rel32 or FF25 indirect) to another provider's hook:
    /// chain onto it. The payload is that hook's address.
    Chain(usize),
    /// Something else: leave the site alone.
    Unsupported,
}

fn site_kind(base: usize, rva: usize, entry: &[u8]) -> Site {
    // SAFETY: base is the verified title image; both spans are inside it.
    unsafe {
        let at = base + rva;
        let head = slice::from_raw_parts(at as *const u8, 16);
        if head.starts_with(entry) {
            return Site::Direct;
        }
        if head[0] == 0xe9 {
            let disp = i32::from_le_bytes(head[1..5].try_into().unwrap()) as i64;
            return Site::Chain((at as i64 + 5 + disp) as usize);
        }
        if head.starts_with(&[0xff, 0x25, 0, 0, 0, 0]) {
            let prev = usize::from_le_bytes(head[6..14].try_into().unwrap());
            if prev != 0 {
                return Site::Chain(prev);
            }
        }
        Site::Unsupported
    }
}

/// The loaded module containing `address`, if it can be named.
fn module_path_of(address: usize) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, buffer: *mut u16, size: u32) -> u32;
    }
    const FROM_ADDRESS: u32 = 4;
    const UNCHANGED_REFCOUNT: u32 = 2;
    let mut module = ptr::null_mut();
    // SAFETY: address is a code pointer whose module we only read.
    let found = unsafe {
        GetModuleHandleExW(FROM_ADDRESS | UNCHANGED_REFCOUNT, address as *const c_void, &mut module)
    } != 0
        && !module.is_null();
    if !found {
        return None;
    }
    let mut wide = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(module, wide.as_mut_ptr(), wide.len() as u32) } as usize;
    if len == 0 || len >= wide.len() {
        return None;
    }
    Some(std::path::PathBuf::from(std::ffi::OsString::from_wide(&wide[..len])))
}

/// The module a chained hook ultimately lives in. Providers relay
/// through private `jmp [rip+0]` pages that belong to no module, so
/// follow the relay payload to the real hook when present.
fn hook_owner_module(previous: usize) -> Option<std::path::PathBuf> {
    // SAFETY: previous is a hook or relay address in mapped memory.
    unsafe {
        let head = slice::from_raw_parts(previous as *const u8, 14);
        if head.starts_with(&[0xff, 0x25, 0, 0, 0, 0]) {
            let target = usize::from_le_bytes(head[6..14].try_into().unwrap());
            if target != 0 {
                if let Some(module) = module_path_of(target) {
                    return Some(module);
                }
            }
        }
    }
    module_path_of(previous)
}

/// True when `previous` (an existing hook's address) lives in the
/// Native Settings plugin, which owns the text lookup where it loads.
fn is_native_settings_hook(previous: usize) -> bool {
    hook_owner_module(previous)
        .and_then(|path| path.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase()))
        .is_some_and(|name| name.contains("native") && name.contains("setting"))
}

#[allow(unused_assignments)] // undo_sort is assigned on every non-returning path below
fn install(base: usize) {
    BASE.store(base, Ordering::Relaxed);
    let _ = VTABLES.set(Vtables::new(base));
    CURRENT_INDEX.store(
        date_format::current_order().map_or(DEFAULT_INDEX, Order::index),
        Ordering::Release,
    );
    set_label_buffer(current_index());
    YEAR_INDEX.store(date_format::current_year_form().index(), Ordering::Release);
    set_year_label_buffer(year_current_index());
    // Decide both sites before touching anything: direct detour where
    // the stock bytes stand, chain onto the existing jump where
    // another provider already hooked the site, else give up.
    let sort_site = site_kind(base, SORT_RVA, &SORT_ENTRY);
    let text_site = site_kind(base, TEXT_RVA, &TEXT_ENTRY);
    if matches!(sort_site, Site::Unsupported) || matches!(text_site, Site::Unsupported) {
        return;
    }
    // Native Settings owns the menu where it loads: its XML row is the
    // way to reach this setting there, and a second standalone row
    // would duplicate it. Stand down (the date conversion still runs).
    let native_settings_owns = [sort_site, text_site]
        .iter()
        .any(|site| matches!(site, Site::Chain(previous) if is_native_settings_hook(*previous)));
    if native_settings_owns {
        return;
    }

    // Sort first. `undo_sort` restores whatever it did if text fails.
    let mut undo_sort: Option<Undo> = None;
    match sort_site {
        Site::Direct => {
            // SAFETY: the stock entry was just verified at this address.
            let prepared = unsafe {
                detour::prepare(base + SORT_RVA, &SORT_ENTRY, sort_hook as *const () as usize)
            };
            match prepared {
                Ok(prepared) => match prepared.commit(&ORIGINAL_SORT) {
                    Ok(()) => undo_sort = Some(Undo::Detour(prepared)),
                    Err(_error) => {
                        return;
                    }
                },
                Err(_error) => {
                    return;
                }
            }
        }
        Site::Chain(prev) => {
            PREV_SORT.store(prev, Ordering::Release);
            match chain_onto(base + SORT_RVA, sort_hook_chain as *const () as usize) {
                Some(undo) => undo_sort = Some(undo),
                None => {
                    return;
                }
            }
        }
        Site::Unsupported => unreachable!(),
    }

    let text_ok = match text_site {
        Site::Direct => {
            // SAFETY: the stock entry was just verified at this address.
            let prepared = unsafe {
                detour::prepare(base + TEXT_RVA, &TEXT_ENTRY, lookup as *const () as usize)
            };
            match prepared {
                Ok(prepared) => match prepared.commit(&ORIGINAL_TEXT) {
                    Ok(()) => true,
                    Err(_error) => {
                        false
                    }
                },
                Err(_error) => {
                    false
                }
            }
        }
        Site::Chain(prev) => {
            PREV_TEXT.store(prev, Ordering::Release);
            match chain_onto(base + TEXT_RVA, lookup_chain as *const () as usize) {
                Some(_undo) => true,
                None => {
                    false
                }
            }
        }
        Site::Unsupported => unreachable!(),
    };
    if !text_ok {
        if let Some(undo) = undo_sort {
            undo.apply();
        }
        return;
    }
    // Best effort: the menu update hook refreshes the row after an edit
    // so the label refreshes live. The row works without it (the label
    // then updates on the next page fill), so failures here only log.
    match site_kind(base, UPDATE_RVA, &UPDATE_ENTRY) {
        Site::Direct => {
            // SAFETY: the stock entry was just verified at this address.
            let prepared = unsafe {
                detour::prepare(base + UPDATE_RVA, &UPDATE_ENTRY, update_hook as *const () as usize)
            };
            match prepared {
                Ok(prepared) => match prepared.commit(&ORIGINAL_UPDATE) {
                    Ok(()) => {},
                    Err(_error) => {},
                },
                Err(_error) => {},
            }
        }
        Site::Chain(prev) => {
            PREV_UPDATE.store(prev, Ordering::Release);
            match chain_onto(base + UPDATE_RVA, update_hook_chain as *const () as usize) {
                Some(_undo) => {},
                None => {},
            }
        }
        Site::Unsupported => {},
    }
    say("Date format: settings row installed below Clock Format.");
}

/// How to put a changed hook site back as it was.
enum Undo {
    Detour(detour::Prepared),
    /// The entry's original bytes at its address.
    Patched { at: usize, bytes: Vec<u8> },
}

impl Undo {
    fn apply(self) {
        match self {
            Undo::Detour(prepared) => {
                let _ = prepared.rollback(&ORIGINAL_SORT);
            }
            Undo::Patched { at, bytes } => {
                patch_bytes(at, &bytes);
            }
        }
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn VirtualAlloc(
        address: *mut c_void,
        size: usize,
        allocation_type: u32,
        protect: u32,
    ) -> *mut c_void;
    fn VirtualProtect(address: *const c_void, size: usize, new_protect: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(process: *mut c_void, address: *const c_void, size: usize) -> i32;
}

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_READWRITE: u32 = 0x04;
const PAGE: usize = 0x1000;
const GRANULARITY: usize = 0x10000;

/// Writes `bytes` at `at`, preserving its protection afterwards.
fn patch_bytes(at: usize, bytes: &[u8]) -> bool {
    // SAFETY: at is a verified hook entry in mapped code.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(at as *const c_void, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return false;
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        let mut current = 0u32;
        let restored = VirtualProtect(at as *const c_void, bytes.len(), old, &mut current);
        let flushed = FlushInstructionCache(GetCurrentProcess(), at as *const c_void, bytes.len());
        restored != 0 && flushed != 0
    }
}

/// Chains onto an existing jump at `entry` (E9 rel32 or FF25 indirect)
/// so calls reach `hook` first; `hook` calls the previous target
/// itself. Returns how to undo. `None` when the entry is neither.
fn chain_onto(entry: usize, hook: usize) -> Option<Undo> {
    // SAFETY: entry is a verified hook site in the mapped image.
    unsafe {
        let head = slice::from_raw_parts(entry as *const u8, 14);
        if head[0] == 0xe9 {
            let relay = alloc_relay_near(entry, hook)?;
            let disp = i32::try_from(relay as i64 - entry as i64 - 5).ok()?;
            let mut jump = [0u8; 5];
            jump[0] = 0xe9;
            jump[1..].copy_from_slice(&disp.to_le_bytes());
            let saved = head[..5].to_vec();
            patch_bytes(entry, &jump).then_some(Undo::Patched { at: entry, bytes: saved })
        } else if head.starts_with(&[0xff, 0x25, 0, 0, 0, 0]) {
            let saved = head[6..14].to_vec();
            patch_bytes(entry + 6, &(hook as u64).to_le_bytes())
                .then_some(Undo::Patched { at: entry + 6, bytes: saved })
        } else {
            None
        }
    }
}

/// A `jmp [rip+0]; <hook>` relay page within rel32 reach of `entry`.
fn alloc_relay_near(entry: usize, hook: usize) -> Option<usize> {
    let mut code = [0u8; 14];
    code[..6].copy_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
    code[6..].copy_from_slice(&(hook as u64).to_le_bytes());
    let around = entry & !(GRANULARITY - 1);
    for step in 1..=0x7fff {
        let distance = step * GRANULARITY;
        for candidate in [around.checked_add(distance), around.checked_sub(distance)] {
            let Some(address) = candidate else { continue };
            // SAFETY: reserving free address space; failure returns null.
            let page = unsafe {
                VirtualAlloc(address as *mut c_void, PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
            };
            if page.is_null() {
                continue;
            }
            let page = page as usize;
            // SAFETY: our fresh private page, writable now.
            unsafe {
                ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
                let mut old = 0u32;
                if VirtualProtect(
                    page as *const c_void,
                    PAGE,
                    PAGE_EXECUTE_READ,
                    &mut old,
                ) == 0
                {
                    return None;
                }
                FlushInstructionCache(GetCurrentProcess(), page as *const c_void, code.len());
            }
            return Some(page);
        }
    }
    None
}

// --- the row widget ---------------------------------------------------

/// One settings section of the page, as the filler builds them.
#[repr(C)]
struct Section {
    capacity: u32,
    count: u32,
    items: *mut *mut c_void,
    header: u32,
    order: u32,
    _tail: [u8; 8],
}

/// A choice slider row. The layout (and the stock widget it mimics) is
/// the title's own: four vtable pointers into derived subobjects, the
/// binding fields, then the plugin's value fields at the end.
#[repr(C)]
struct Slider {
    vtable0: *const [usize; 10],
    vtable1: *const [usize; 5],
    vtable2: *const [usize; 9],
    order: u32,
    label: u32,
    description: u32,
    _other_hashes: [u32; 4],
    widget: u32,
    visibility: u8,
    enabled: u8,
    modified: u8,
    _reserved: [u8; 0x1d],
    slider_style: u32,
    _reserved_style: u32,
    iface: *const [usize; 2],
    value: i32,
    min: i32,
    max: i32,
    step: i32,
    value_from_min: i32,
    range: i32,
    _row: usize,
    generation: u32,
}

const _: () = {
    assert!(size_of::<Section>() == 0x20);
    assert!(std::mem::offset_of!(Section, items) == 8);
    assert!(std::mem::offset_of!(Slider, label) == 0x1c);
    assert!(std::mem::offset_of!(Slider, widget) == 0x34);
    assert!(std::mem::offset_of!(Slider, visibility) == 0x38);
    assert!(std::mem::offset_of!(Slider, slider_style) == 0x58);
    assert!(std::mem::offset_of!(Slider, iface) == 0x60);
    assert!(std::mem::offset_of!(Slider, value) == 0x68);
    assert!(std::mem::offset_of!(Slider, _row) == 0x80);
};

struct Vtables {
    main: [usize; 10],
    name: [usize; 5],
    help: [usize; 9],
    iface: [usize; 2],
}

impl Vtables {
    fn new(base: usize) -> Self {
        Self {
            main: [
                destroy::<0> as *const () as usize,
                base + 0x23A_34A0,
                base + 0x238_1C20,
                base + 0x23A_34D0,
                base + 0x23A_3510,
                base + 0x23A_3530,
                base + 0x22F_BBA0,
                init_slider as *const () as usize,
                slider_visibility as *const () as usize,
                sync_slider as *const () as usize,
            ],
            name: [
                destroy::<8> as *const () as usize,
                base + 0x239_ECA0,
                base + 0x42_6320,
                base + 0x1_CEF0,
                base + 0x239_ECB0,
            ],
            help: [
                destroy::<16> as *const () as usize,
                base + 0x239_EB80,
                base + 0x222_1120,
                base + 0x239_EB90,
                base + 0x222_1120,
                base + 0x4810,
                base + 0x4380,
                base + 0x4810,
                base + 0x4380,
            ],
            iface: [destroy::<0x60> as *const () as usize, slider_apply as *const () as usize],
        }
    }
}

/// The title destroys derived subobjects through each vtable's first
/// slot; only the complete-object destroy frees the allocation.
unsafe extern "system" fn destroy<const OFFSET: usize>(
    subobject: *mut u8,
    flags: u32,
) -> *mut c_void {
    if subobject.is_null() {
        return ptr::null_mut();
    }
    let slider = unsafe { subobject.sub(OFFSET).cast::<Slider>() };
    if flags & 1 != 0 {
        unsafe { drop(Box::from_raw(slider)) };
    }
    slider.cast()
}

unsafe extern "system" fn init_slider(slider: *mut Slider) {
    let (current, default, _) = kind_state(slider_kind(slider));
    unsafe {
        (*slider).value = current;
        (*slider).value_from_min = current;
        (*slider).enabled = 1;
        (*slider).modified = u8::from(current != default);
    }
}

unsafe extern "system" fn slider_visibility(slider: *mut Slider) -> u8 {
    unsafe {
        (*slider).visibility = 0;
    }
    1
}

unsafe extern "system" fn slider_apply(iface: *mut u8) {
    if iface.is_null() {
        return;
    }
    let slider = unsafe { iface.sub(0x60).cast::<Slider>() };
    let index = unsafe { (*slider).value };
    let kind = slider_kind(slider);
    // Do not flip the label token here: sync_slider owns the flip
    // and the push that makes the binding manager re-resolve the
    // label (marking the generation done here would suppress that
    // push and leave the cached label stale). Where sync never
    // runs (VISE's filler), the update-hook describe refreshes it.
    match kind {
        SliderKind::Date => {
            if let Some(order) = Order::from_index(index) {
                CURRENT_INDEX.store(index, Ordering::Release);
                GENERATION.fetch_add(1, Ordering::AcqRel);
                set_label_buffer(index);
                unsafe {
                    (*slider).value_from_min = index;
                    (*slider).modified = u8::from(index != DEFAULT_INDEX);
                }
                write_setting_key("date_format", order.word());
                UPDATE_DIRTY.store(true, Ordering::Release);
            }
        }
        SliderKind::Year => {
            if let Some(form) = YearForm::from_index(index) {
                YEAR_INDEX.store(index, Ordering::Release);
                GENERATION.fetch_add(1, Ordering::AcqRel);
                set_year_label_buffer(index);
                unsafe {
                    (*slider).value_from_min = index;
                    (*slider).modified = u8::from(index != YEAR_DEFAULT_INDEX);
                }
                write_setting_key("date_year", form.word());
                UPDATE_DIRTY.store(true, Ordering::Release);
            }
        }
    }
}

type PushNumber = unsafe extern "system" fn(*mut i32, i32, *mut c_void, u32);
type PushHash = unsafe extern "system" fn(*mut u32, u32, *mut c_void, u32);
type PushBool = unsafe extern "system" fn(*mut u8, u8, *mut c_void, u32);

unsafe extern "system" fn sync_slider(slider: *mut Slider, binding: *mut c_void) {
    let (current, default, count) = kind_state(slider_kind(slider));
    let base = BASE.load(Ordering::Relaxed);
    let generation = GENERATION.load(Ordering::Acquire) as u32;
    // SAFETY: these are the title's binding push functions at fixed RVAs
    // in the verified image; the field pointers are into our slider.
    let push_number: PushNumber = unsafe { transmute(base + 0x23A_38E0) };
    let push_hash: PushHash = unsafe { transmute(base + 0x23A_38E0) };
    let push_bool: PushBool = unsafe { transmute(base + 0x239_EEE0) };

    unsafe {
        let changed = (*slider).generation != generation;
        if changed {
            (*slider).generation = generation;
            let label = (*slider).label ^ GENERATION_BIT;
            let description = (*slider).description ^ GENERATION_BIT;
            if !binding.is_null() {
                push_hash(ptr::addr_of_mut!((*slider).label), label, binding, 0xACEC_22BE);
                push_hash(
                    ptr::addr_of_mut!((*slider).description),
                    description,
                    binding,
                    0x2A6B_6DFE,
                );
            }
            (*slider).label = label;
            (*slider).description = description;
        }
        push_bool(ptr::addr_of_mut!((*slider).enabled), 1, binding, 0x769B_5CD3);
        push_bool(
            ptr::addr_of_mut!((*slider).modified),
            u8::from(current != default),
            binding,
            0x654F_7DF1,
        );
        push_number(ptr::addr_of_mut!((*slider).max), count - 1, binding, 0x2463_6400);
        // The choice is pushed as a change so the binding manager
        // notices the edit the player just made.
        for (field, key) in [
            (ptr::addr_of_mut!((*slider).value), 0xF4E5_3011),
            (ptr::addr_of_mut!((*slider).value_from_min), 0x3DBC_F2F4),
        ] {
            if changed && *field == current {
                *field = current.wrapping_sub(1);
            }
            push_number(field, current, binding, key);
            *field = current;
        }
        push_number(ptr::addr_of_mut!((*slider).range), count - 1, binding, 0x3790_F4F2);
    }
}

fn make_slider(vtables: &'static Vtables, order: u32, kind: SliderKind) -> Box<Slider> {
    let (current, default, count) = kind_state(kind);
    let (label, description) = match kind {
        SliderKind::Date => (LABEL_TOKEN, DESCRIPTION_TOKEN),
        SliderKind::Year => (YEAR_LABEL_TOKEN, YEAR_DESCRIPTION_TOKEN),
    };
    Box::new(Slider {
        vtable0: &vtables.main,
        vtable1: &vtables.name,
        vtable2: &vtables.help,
        order,
        label,
        description,
        _other_hashes: [0; 4],
        widget: CHOICE_WIDGET,
        visibility: 0,
        enabled: 1,
        modified: u8::from(current != default),
        _reserved: [0; 0x1d],
        slider_style: 0,
        _reserved_style: 0,
        iface: &vtables.iface,
        value: current,
        min: 0,
        max: count - 1,
        step: 1,
        value_from_min: current,
        range: count - 1,
        _row: 0,
        generation: GENERATION.load(Ordering::Acquire) as u32,
    })
}

// --- the hooks --------------------------------------------------------

type SortPage = unsafe extern "system" fn(*mut u8, *mut u32) -> u32;
type MenuUpdate = unsafe extern "system" fn(*mut u8);

/// The menu's describe-selected-row function, called after a dirty
/// update exactly as Native Settings does: it re-resolves the
/// selected row's label and description in place, so the edited row
/// refreshes live with no page refill (and no jump back to the top).
const DESCRIBE_RVA: usize = 0x239_B480;

/// Consumes the edit flag, marking the page and menu dirty for the
/// stock update that follows. Returns whether an edit was pending.
fn dirty_flags_if_dirty(menu: *mut u8) -> bool {
    if menu.is_null() || !UPDATE_DIRTY.swap(false, Ordering::AcqRel) {
        return false;
    }
    // SAFETY: menu is the settings menu object the update hook
    // received; page and flag offsets are the stock ones.
    unsafe {
        menu.add(0x1008).add(0x230).write(1u8);
        menu.add(0x1B8C).write(1u8);
    }
    true
}

fn describe_selected(menu: *mut u8) {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 || menu.is_null() {
        return;
    }
    // SAFETY: the describe function in the verified image takes the
    // menu object, as Native Settings calls it.
    let describe: MenuUpdate = unsafe { transmute(base + DESCRIBE_RVA) };
    unsafe { describe(menu) };
}

unsafe extern "system" fn update_hook(menu: *mut u8) {
    let dirty = dirty_flags_if_dirty(menu);
    // SAFETY: commit publishes the original before the hook is reachable.
    let original: MenuUpdate = unsafe { transmute(ORIGINAL_UPDATE.load(Ordering::Acquire)) };
    unsafe { original(menu) };
    if dirty {
        describe_selected(menu);
    }
}

unsafe extern "system" fn update_hook_chain(menu: *mut u8) {
    let dirty = dirty_flags_if_dirty(menu);
    // SAFETY: PREV_UPDATE was published before the chain was patched in.
    let previous: MenuUpdate = unsafe { transmute(PREV_UPDATE.load(Ordering::Acquire)) };
    unsafe { previous(menu) };
    if dirty {
        describe_selected(menu);
    }
}

type WrapperFn =
    unsafe extern "system" fn(*const DateTime, *mut c_char, *mut c_char, bool);

/// Expands the year in a wrapper-built combined string in place.
fn expand_wrapper_year(datetime: *const DateTime, out: *mut c_char) {
    if datetime.is_null() || out.is_null() {
        return;
    }
    if date_format::current_year_form() != YearForm::Full {
        return;
    }
    let Some(order) = date_format::current_order() else { return };
    let year = unsafe { (*datetime).year };
    // The wrapper writes with a thirty-byte cap; never read past it.
    let mut bytes = Vec::new();
    // SAFETY: out holds the wrapper's NUL-terminated string.
    unsafe {
        let mut at = out.cast::<u8>();
        for _ in 0..30 {
            let byte = at.read();
            if byte == 0 {
                break;
            }
            bytes.push(byte);
            at = at.add(1);
        }
    }
    if let Some(expanded) = date_format::expand_combined(&bytes, year, order) {
        // SAFETY: expanded is at most the capped length plus two,
        // within the caller's buffer the thirty-byte cap watches.
        unsafe {
            ptr::copy_nonoverlapping(expanded.as_ptr(), out.cast::<u8>(), expanded.len());
            *out.cast::<u8>().add(expanded.len()) = 0;
        }
    }
}

unsafe extern "system" fn format_wrapper(
    datetime: *const DateTime,
    out: *mut c_char,
    other: *mut c_char,
    with_seconds: bool,
) {
    // SAFETY: commit publishes the original before the hook is reachable.
    let original: WrapperFn = unsafe { transmute(ORIGINAL_WRAPPER.load(Ordering::Acquire)) };
    unsafe { original(datetime, out, other, with_seconds) };
    expand_wrapper_year(datetime, out);
}

unsafe extern "system" fn format_wrapper_chain(
    datetime: *const DateTime,
    out: *mut c_char,
    other: *mut c_char,
    with_seconds: bool,
) {
    // SAFETY: PREV_WRAPPER was published before the chain was patched in.
    let previous: WrapperFn = unsafe { transmute(PREV_WRAPPER.load(Ordering::Acquire)) };
    unsafe { previous(datetime, out, other, with_seconds) };
    expand_wrapper_year(datetime, out);
}

/// Installs the wrapper hook (direct detour, or chained onto an
/// existing hook), best effort: without it, wrapper-built strings
/// keep the two-digit year while builder-built ones show the full year.
pub(crate) fn install_wrapper(base: usize) {
    match site_kind(base, WRAPPER_RVA, &WRAPPER_ENTRY) {
        Site::Direct => {
            // SAFETY: the stock entry was just verified at this address.
            let prepared = unsafe {
                detour::prepare(base + WRAPPER_RVA, &WRAPPER_ENTRY, format_wrapper as *const () as usize)
            };
            match prepared {
                Ok(prepared) => match prepared.commit(&ORIGINAL_WRAPPER) {
                    Ok(()) => {},
                    Err(_error) => {},
                },
                Err(_error) => {},
            }
        }
        Site::Chain(previous) => {
            PREV_WRAPPER.store(previous, Ordering::Release);
            match chain_onto(base + WRAPPER_RVA, format_wrapper_chain as *const () as usize) {
                Some(_undo) => {},
                None => {},
            }
        }
        Site::Unsupported => {
        }
    }
}

type BuilderFn = unsafe extern "system" fn(*mut u8, u32, u32);
type StringAssign = unsafe extern "system" fn(*mut u8, *const c_char);

/// Reads a NUL-terminated string at `ptr` (up to `cap` bytes).
fn read_c_string(ptr: *const u8, cap: usize) -> Vec<u8> {
    if ptr.is_null() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    // SAFETY: the builder just filled this string.
    unsafe {
        let mut at = ptr;
        for _ in 0..cap {
            let byte = at.read();
            if byte == 0 {
                break;
            }
            bytes.push(byte);
            at = at.add(1);
        }
    }
    bytes
}

/// Expands the year in a freshly built save-slot item's date string.
/// The item's name/date/time fields at +0x38/+0x40/+0x48 are `char*`
/// pointers (the title's assign function allocates a copy and frees
/// the old pointer), so the date is read and rewritten through them.
fn expand_builder_date(item: *mut u8) {
    if item.is_null() || date_format::current_year_form() != YearForm::Full {
        return;
    }
    let Some(order) = date_format::current_order() else { return };
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: the builder just assigned the date string pointer at +0x40.
    let object = unsafe { item.add(0x40) };
    let date_ptr = unsafe { object.cast::<*const u8>().read_unaligned() };
    let current = read_c_string(date_ptr, 32);
    let Some(expanded) = date_format::expand_date_string(&current, order) else { return };
    let mut terminated = expanded;
    terminated.push(0);
    // SAFETY: the assign function is the title's own string assign,
    // with the same arguments the builder calls it with.
    let assign: StringAssign = unsafe { transmute(base + STRING_ASSIGN_RVA) };
    unsafe { assign(object, terminated.as_ptr().cast()) };
}

unsafe extern "system" fn format_builder(item: *mut u8, slot: u32, mode: u32) {
    // SAFETY: commit publishes the original before the hook is reachable.
    let original: BuilderFn = unsafe { transmute(ORIGINAL_BUILDER.load(Ordering::Acquire)) };
    unsafe { original(item, slot, mode) };
    expand_builder_date(item);
}

unsafe extern "system" fn format_builder_chain(item: *mut u8, slot: u32, mode: u32) {
    // SAFETY: PREV_BUILDER was published before the chain was patched in.
    let previous: BuilderFn = unsafe { transmute(PREV_BUILDER.load(Ordering::Acquire)) };
    unsafe { previous(item, slot, mode) };
    expand_builder_date(item);
}

/// Installs the builder hook (direct detour, or chained), best effort:
/// without it, builder-built items keep the two-digit year.
pub(crate) fn install_builder(base: usize) {
    // expand_builder_date needs the base for the string assign; the
    // deferred UI install stores it too, but this hook runs before it.
    BASE.store(base, Ordering::Relaxed);
    match site_kind(base, BUILDER_RVA, &BUILDER_ENTRY) {
        Site::Direct => {
            // SAFETY: the stock entry was just verified at this address.
            let prepared = unsafe {
                detour::prepare(base + BUILDER_RVA, &BUILDER_ENTRY, format_builder as *const () as usize)
            };
            match prepared {
                Ok(prepared) => {
                    let _ = prepared.commit(&ORIGINAL_BUILDER);
                }
                Err(_error) => {}
            }
        }
        Site::Chain(previous) => {
            PREV_BUILDER.store(previous, Ordering::Release);
            let _ = chain_onto(base + BUILDER_RVA, format_builder_chain as *const () as usize);
        }
        Site::Unsupported => {}
    }
}

unsafe extern "system" fn sort_hook(page: *mut u8, visible: *mut u32) -> u32 {
    append_if_ui(page);
    // SAFETY: commit publishes the original before the hook is reachable.
    let original: SortPage = unsafe { transmute(ORIGINAL_SORT.load(Ordering::Acquire)) };
    unsafe { original(page, visible) }
}

/// Sort hook reached by chaining onto another provider's hook: append
/// the row, then hand over to that provider unchanged.
unsafe extern "system" fn sort_hook_chain(page: *mut u8, visible: *mut u32) -> u32 {
    append_if_ui(page);
    // SAFETY: PREV_SORT was published before the chain was patched in.
    let previous: SortPage = unsafe { transmute(PREV_SORT.load(Ordering::Acquire)) };
    let result = unsafe { previous(page, visible) };
    // Did the previous hook keep our row? Some providers rebuild the
    // page from their own list and would drop it; then append again
    // (it lands at the end of its section's items, which is where its
    // order key puts it anyway).
    let item = APPENDED_ITEM.load(Ordering::Acquire);
    if item != 0 && unsafe { !item_present(page, item) } {
        append_if_ui(page);
    }
    result
}

/// Whether `item` is in any section of the (UI) page.
unsafe fn item_present(page: *mut u8, item: usize) -> bool {
    if page.is_null() || item == 0 {
        return false;
    }
    unsafe {
        if page.add(0x22C).cast::<u32>().read() != UI_CATEGORY {
            return true; // not our page; nothing to check
        }
        let count = page.add(0x21C).cast::<u32>().read();
        let sections = page.add(0x220).cast::<*mut Section>().read();
        if count == 0 || count > 128 || sections.is_null() {
            return false;
        }
        (0..count).any(|index| {
            let section = &*sections.add(index as usize);
            !section.items.is_null()
                && section.count <= 128
                && (0..section.count).any(|slot| *section.items.add(slot as usize) as usize == item)
        })
    }
}

/// Appends the row to the UI tab's Units of Measurement section if
/// this sort belongs to that tab and the row is not there yet. Runs
/// before the original sort so the caller's totals include the row.
/// The sort can fire several times per fill (the stock filler sorts
/// mid-fill too), hence the already-present guard.
fn append_if_ui(page: *mut u8) {
    if page.is_null() {
        return;
    }
    let Some(vtables) = VTABLES.get() else { return };

    unsafe {
        let base = BASE.load(Ordering::Relaxed);
        let category = page.add(0x22C).cast::<u32>().read();
        if category != UI_CATEGORY {
            return;
        }
        let count = page.add(0x21C).cast::<u32>().read();
        let sections = page.add(0x220).cast::<*mut Section>().read();
        if count == 0 || count > 128 || sections.is_null() {
            return;
        }
        // Units of Measurement: the section headed by UNITS_HEADER, or
        // the one holding the Clock Format row. Fallback: a four-row
        // section of nothing but choice sliders (Distance, Weight,
        // Temperature, Clock Format are all choices).
        let has_clock = |section: &Section| {
            !section.items.is_null()
                && section.count <= 128
                && (0..section.count).any(|slot| {
                    let item = *section.items.add(slot as usize);
                    !item.is_null()
                        && item.cast::<u8>().add(0x1C).cast::<u32>().read() & !GENERATION_BIT
                            == CLOCK_LABEL
                })
        };
        let target = (0..count).find(|&index| {
            let section = &*sections.add(index as usize);
            section.header == UNITS_HEADER || has_clock(section)
        });
        let target = match target {
            Some(target) => target,
            None => {
                let fallback = (0..count).find(|&index| {
                    let section = &*sections.add(index as usize);
                    section.count == 4
                        && !section.items.is_null()
                        && (0..section.count).all(|slot| {
                            let item = *section.items.add(slot as usize);
                            !item.is_null()
                                && item.cast::<u8>().add(0x34).cast::<u32>().read()
                                    == CHOICE_WIDGET
                        })
                });
                match fallback {
                    Some(target) => {
                        target
                    }
                    None => {
                        return;
                    }
                }
            }
        };
        let section = sections.add(target as usize);
        let section_ref = &mut *section;
        if section_ref.items.is_null() || section_ref.count == 0 || section_ref.count > 128 {
            return;
        }
        // Already appended on an earlier sort of this same fill?
        let ours = vtables.main.as_ptr() as usize;
        let own_kind = |item: *mut c_void| -> SliderKind {
            let label = item.cast::<u8>().add(0x1C).cast::<u32>().read() & !GENERATION_BIT;
            if label == YEAR_LABEL_TOKEN {
                SliderKind::Year
            } else {
                SliderKind::Date
            }
        };
        let is_ours = |item: *mut c_void| {
            !item.is_null() && item.cast::<usize>().read() == ours
        };
        let mut present_date = false;
        let mut present_year = false;
        for slot in 0..section_ref.count {
            let item = *section_ref.items.add(slot as usize);
            if is_ours(item) {
                match own_kind(item) {
                    SliderKind::Date => present_date = true,
                    SliderKind::Year => present_year = true,
                }
            }
        }
        if present_date && present_year {
            return;
        }
        let missing = (!present_date as u32) + (!present_year as u32);
        let grow: unsafe extern "system" fn(*mut Section, u32) =
            transmute(base + 0x22B_E480);
        let required = section_ref.count + missing;
        if section_ref.capacity < required {
            grow(section, required.max(8));
            if section_ref.capacity < required || section_ref.items.is_null() {
                return;
            }
        }
        // Rows sort by descending order key: Date Format takes the key
        // just below the smallest in use, Year Format one below that,
        // so they land after Clock Format in that order (bumping every
        // key up when there is no room below).
        let mut min_key = u32::MAX;
        for slot in 0..section_ref.count {
            let item = *section_ref.items.add(slot as usize);
            if !item.is_null() && !is_ours(item) {
                min_key = min_key.min(item.cast::<u8>().add(0x18).cast::<u32>().read());
            }
        }
        if min_key == u32::MAX {
            return;
        }
        let shift = 2u32.saturating_sub(min_key);
        if shift > 0 {
            for slot in 0..section_ref.count {
                let item = *section_ref.items.add(slot as usize);
                if !item.is_null() {
                    let key = item.cast::<u8>().add(0x18).cast::<u32>();
                    key.write(key.read().wrapping_add(shift));
                }
            }
        }
        let date_order = min_key + shift - 1;
        let year_order = min_key + shift - 2;
        if !present_date {
            let item = Box::into_raw(make_slider(vtables, date_order, SliderKind::Date))
                .cast::<c_void>();
            section_ref.items.add(section_ref.count as usize).write(item);
            section_ref.count += 1;
            APPENDED_ITEM.store(item as usize, Ordering::Release);
        }
        if !present_year {
            let item = Box::into_raw(make_slider(vtables, year_order, SliderKind::Year))
                .cast::<c_void>();
            section_ref.items.add(section_ref.count as usize).write(item);
            section_ref.count += 1;
        }

    }
}

type LookupText = unsafe extern "system" fn(*mut c_void, u32, u32) -> *const c_char;

/// This row's text for a lookup hash, if the hash is ours.
fn our_text(hash: u32) -> Option<*const c_char> {
    match hash & !GENERATION_BIT {
        LABEL_TOKEN => {
            set_label_buffer(current_index());
            Some(label_buffer_ptr())
        }
        DESCRIPTION_TOKEN => Some(description_text().as_ptr()),
        YEAR_LABEL_TOKEN => {
            set_year_label_buffer(year_current_index());
            Some(year_label_buffer_ptr())
        }
        YEAR_DESCRIPTION_TOKEN => Some(year_description_text().as_ptr()),
        _ => None,
    }
}

unsafe extern "system" fn lookup(ctx: *mut c_void, hash: u32, flag: u32) -> *const c_char {
    if let Some(text) = our_text(hash) {
        return text;
    }
    // SAFETY: commit publishes the original before the hook is reachable.
    let original: LookupText = unsafe { transmute(ORIGINAL_TEXT.load(Ordering::Acquire)) };
    unsafe { original(ctx, hash, flag) }
}

/// Text lookup reached by chaining onto another provider's hook.
unsafe extern "system" fn lookup_chain(ctx: *mut c_void, hash: u32, flag: u32) -> *const c_char {
    if let Some(text) = our_text(hash) {
        return text;
    }
    // SAFETY: PREV_TEXT was published before the chain was patched in.
    let previous: LookupText = unsafe { transmute(PREV_TEXT.load(Ordering::Acquire)) };
    unsafe { previous(ctx, hash, flag) }
}

#[cfg(test)]
fn label_text(index: i32) -> &'static CString {
    static TEXTS: OnceLock<[CString; 3]> = OnceLock::new();
    let texts = TEXTS.get_or_init(|| {
        CHOICE_LABELS.map(|label| CString::new(label).expect("label has no NUL"))
    });
    &texts[label_slot(index)]
}

fn description_text() -> &'static CString {
    static TEXT: OnceLock<CString> = OnceLock::new();
    TEXT.get_or_init(|| {
        CString::new(concat!(
            "Order of the numeric date the title shows, for example on save slots. ",
            "The locale's separator is kept. See Year Format below for the year itself. ",
            "Default: Month/Day/Year."
        ))
        .expect("description has no NUL")
    })
}

fn year_description_text() -> &'static CString {
    static TEXT: OnceLock<CString> = OnceLock::new();
    TEXT.get_or_init(|| {
        CString::new(concat!(
            "How the year is shown in dates, for example on save slots. ",
            "Full year shows all four digits (2026); Two-digit year shows the last two (26). ",
            "Default: Full year."
        ))
        .expect("description has no NUL")
    })
}

// --- writing the choice ----------------------------------------------

/// Writes `<key> = <value>` into the title settings file,
/// replacing the last such line (keeping any trailing comment) or
/// appending one. Best effort: the in-memory choice still applies.
fn write_setting_key(key: &str, value: &str) {
    let Some(path) = date_format::write_settings_ini_path() else {
        return;
    };
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    let newline = if before.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = before.lines().map(str::to_owned).collect();
    let entry = format!("{key} = {value}");
    let existing = lines.iter().rposition(|line| {
        let pair = line.split([';', '#']).next().unwrap_or_default();
        pair.split_once('=').is_some_and(|(name, _)| name.trim() == key)
    });
    match existing {
        Some(at) => {
            let tail = lines[at]
                .find([';', '#'])
                .map(|pos| format!(" {}", &lines[at][pos..]))
                .unwrap_or_default();
            lines[at] = format!("{entry}{tail}");
        }
        None => lines.push(entry.clone()),
    }
    let mut contents = lines.join(newline);
    contents.push_str(newline);
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(_error) = std::fs::create_dir_all(parent) {
        return;
    }
    // Write directly first: a runner that keeps its settings file open
    // (Tequila does) refuses the temp-file rename over it (os error 87),
    // while a truncating write through a second handle succeeds when
    // the file was opened shareable. Fall back to temp+rename where the
    // direct write is refused (e.g. the file is not open anywhere).
    use std::io::Write;
    let direct = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&path)
        .and_then(|mut file| file.write_all(contents.as_bytes()).and_then(|_| file.flush()));
    match direct {
        Ok(()) => {
            return;
        }
        Err(_direct_error) => {
        }
    }
    static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
    let temporary = parent.join(format!(
        ".date-format-{}-{}.tmp",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(_error) = std::fs::write(&temporary, &contents) {
        return;
    }
    match std::fs::rename(&temporary, &path) {
        Ok(()) => {},
        Err(_error) => {
            let _ = std::fs::remove_file(&temporary);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_layout_matches_the_stock_widget() {
        assert_eq!(size_of::<Slider>() >= 0x8c, true);
        assert_eq!(std::mem::offset_of!(Slider, label), 0x1c);
        assert_eq!(std::mem::offset_of!(Slider, _row), 0x80);
    }

    #[test]
    fn row_tokens_stay_out_of_native_settings_namespace() {
        // Native Settings resolves 0xBF1C/0xBF1D tokens to its own rows;
        // ours must never collide with its slots.
        for token in [LABEL_TOKEN, DESCRIPTION_TOKEN, YEAR_LABEL_TOKEN, YEAR_DESCRIPTION_TOKEN] {
            assert!(!matches!(token >> 16, 0xBF1C | 0xBF1D), "token {token:#x} collides with NS");
        }
    }

    #[test]
    fn labels_cover_every_choice() {
        for index in 0..3 {
            assert!(label_text(index).to_str().unwrap().starts_with("Date Format: "));
        }
        assert!(description_text().to_str().unwrap().contains("Default: Month/Day/Year."));
    }
}
