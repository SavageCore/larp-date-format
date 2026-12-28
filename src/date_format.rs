//! The date-order override: one detour in the supported title build.
//!
//! The title formats a broken-down datetime into a numeric date plus a
//! time (the save-slot list shows e.g. `12/27/26 23:45`). The field order
//! and separator come from the locale, so a player whose locale orders
//! month first gets `MM/DD/YY` with no setting to change it. This mod
//! lets the original formatter run, then rewrites the three two-digit
//! fields of its date output into the order the player picked, keeping
//! the locale's separator. The time output is left alone.

use std::ffi::c_char;
use std::mem::transmute;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use crate::detour;
use crate::notify::say;

/// `(datetime, date_out, time_out, with_seconds) -> ()` in the supported build.
pub const FORMAT_RVA: usize = 0x289_52c0;
/// push r15; push r14; push r13; push r12; push rsi; push rdi; push rbp;
/// push rbx; sub rsp, 78h.
pub const FORMAT_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x78,
];
/// A call to the formatter in the save-slot item builder, used with the
/// prologue above to recognize the supported build.
pub const FORMAT_CALL_SITE_RVA: usize = 0x239_816f;

/// Field order of the numeric date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// Month, day, two-digit year (the title's US-locale order).
    MonthDayYear,
    /// Day, month, two-digit year.
    DayMonthYear,
    /// Two-digit year, month, day.
    YearMonthDay,
}

/// What a configured value means: a fixed order, or leave the title's
/// locale order alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Setting {
    Stock,
    Fixed(Order),
}

fn parse_setting(value: &str) -> Setting {
    match value.trim().to_ascii_lowercase().as_str() {
        "mdy" | "month/day/year" | "month-day-year" => Setting::Fixed(Order::MonthDayYear),
        "dmy" | "day/month/year" | "day-month-year" => Setting::Fixed(Order::DayMonthYear),
        "ymd" | "year/month/day" | "year-month-day" => Setting::Fixed(Order::YearMonthDay),
        // "stock"/"locale"/"off"/"0" and anything unrecognized: the
        // title's own locale order stands.
        _ => Setting::Stock,
    }
}

impl Order {
    /// Index of this order among the menu choices (month/day/year first).
    pub(crate) const fn index(self) -> i32 {
        match self {
            Order::MonthDayYear => 0,
            Order::DayMonthYear => 1,
            Order::YearMonthDay => 2,
        }
    }

    /// The order for a menu choice index, if it is one.
    pub(crate) const fn from_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(Order::MonthDayYear),
            1 => Some(Order::DayMonthYear),
            2 => Some(Order::YearMonthDay),
            _ => None,
        }
    }

    /// The stored setting word for this order.
    pub(crate) const fn word(self) -> &'static str {
        match self {
            Order::MonthDayYear => "mdy",
            Order::DayMonthYear => "dmy",
            Order::YearMonthDay => "ymd",
        }
    }
}

/// The setting for this call: `LARP_DATE_FORMAT` if set, else the
/// `date_format` key in LARP's `settings.ini`, else the title's own
/// month/day/year order.
pub(crate) fn current_setting() -> Setting {
    if let Ok(value) = std::env::var("LARP_DATE_FORMAT")
        && !value.trim().is_empty()
    {
        return parse_setting(&value);
    }
    match ini_setting() {
        Some(value) => parse_setting(&value),
        None => Setting::Fixed(Order::MonthDayYear),
    }
}

/// How the year is shown: in full (`2026`) or two-digit (`26`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum YearForm {
    /// Two-digit year, as the title's formatter emits it.
    Short,
    /// Full year, expanded by this mod. The default.
    Full,
}

impl YearForm {
    /// Index among the menu choices (two-digit first, full second, so
    /// the default sits at the right end like Clock Format's 24 Hour).
    pub(crate) const fn index(self) -> i32 {
        match self {
            YearForm::Short => 0,
            YearForm::Full => 1,
        }
    }

    pub(crate) const fn from_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(YearForm::Short),
            1 => Some(YearForm::Full),
            _ => None,
        }
    }

    pub(crate) const fn word(self) -> &'static str {
        match self {
            YearForm::Short => "yy",
            YearForm::Full => "yyyy",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "yyyy" | "full" | "4" => Some(YearForm::Full),
            "yy" | "short" | "2" | "2-digit" | "two-digit" => Some(YearForm::Short),
            _ => None,
        }
    }
}

/// The year form for this call: `LARP_DATE_YEAR` if set, else the
/// `date_year` key in the title `settings.ini`, else full year.
pub(crate) fn current_year_form() -> YearForm {
    if let Ok(value) = std::env::var("LARP_DATE_YEAR")
        && let Some(form) = YearForm::parse(&value)
    {
        return form;
    }
    ini_value("date_year")
        .and_then(|value| YearForm::parse(&value))
        .unwrap_or(YearForm::Full)
}

/// The configured order, or `None` when the title's locale order stands.
pub(crate) fn current_order() -> Option<Order> {
    match current_setting() {
        Setting::Fixed(order) => Some(order),
        Setting::Stock => None,
    }
}

/// The `date_format` value from a title `settings.ini`, if one of the
/// candidate files has the key. The first file with the key wins. This
/// is the file Native Settings writes its `file="settings"` rows to, so
/// its menu row and this mod agree when both are present.
fn ini_setting() -> Option<String> {
    ini_value("date_format")
}

/// The value of `key` in a title `settings.ini`, if one of the
/// candidate files has it. The first file with the key wins.
fn ini_value(key: &str) -> Option<String> {
    for path in settings_ini_candidates() {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let mut found = None;
        for line in text.lines() {
            // Same reading as Native Settings: text after ; or # is a comment.
            let Some(pair) = line.split([';', '#']).next() else { continue };
            let Some((name, value)) = pair.split_once('=') else { continue };
            if name.trim() == key {
                found = Some(value.trim().to_owned());
            }
        }
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Candidate title `settings.ini` files, best first: under
/// `LARP_DATA_DIR` when set, then LARP's default
/// `%LOCALAPPDATA%\larp\data`, then Tequila's data folder. Each is in
/// the title's `7952987A` subfolder.
pub(crate) fn settings_ini_candidates() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    };
    if let Some(dir) = std::env::var_os("LARP_DATA_DIR").filter(|value| !value.is_empty()) {
        push(PathBuf::from(dir).join("7952987A").join("settings.ini"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
        push(PathBuf::from(local).join("larp").join("data").join("7952987A").join("settings.ini"));
    }
    if let Some(roaming) = std::env::var_os("APPDATA").filter(|value| !value.is_empty()) {
        push(
            PathBuf::from(roaming)
                .join("app.tequila.launcher")
                .join("data")
                .join("7952987A")
                .join("settings.ini"),
        );
    }
    candidates
}

/// The settings file the menu row writes: the first candidate that
/// already exists, else the first candidate overall.
pub(crate) fn write_settings_ini_path() -> Option<PathBuf> {
    let candidates = settings_ini_candidates();
    candidates
        .iter()
        .find(|path| path.is_file())
        .cloned()
        .or_else(|| candidates.into_iter().next())
}

/// The broken-down datetime the formatter reads, in memory order.
#[repr(C)]
pub(crate) struct DateTime {
    pub(crate) year: i32,
    pub(crate) month: i32,
    pub(crate) day: i32,
    #[allow(dead_code)]
    hour: i32,
    #[allow(dead_code)]
    minute: i32,
    #[allow(dead_code)]
    second: i32,
}

type FormatDateTime =
    unsafe extern "system" fn(*const DateTime, *mut c_char, *mut c_char, bool);

static ORIGINAL_FORMAT: AtomicUsize = AtomicUsize::new(0);
/// Base of the title image, for caller identification in the hook.
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
/// 0 = not tried, 1 = installing, 2 = installed, 3 = failed.
static STATE: AtomicU8 = AtomicU8::new(0);

/// The call site that invoked the formatter, found by scanning this
/// frame's stack for a return address in the title image whose call
/// targets the formatter. 0 when not found.
fn caller_call_site_rva() -> usize {
    let base = TITLE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return 0;
    }
    let marker = 0u8;
    let start = &marker as *const u8 as usize;
    for offset in (0..0x400).step_by(8) {
        // SAFETY: within this thread's own stack frame area.
        let candidate = unsafe { ((start + offset) as *const usize).read_unaligned() };
        if candidate <= base + 5 || candidate >= base + 0xB06_D000 {
            continue;
        }
        let callsite = candidate - 5;
        // SAFETY: candidate points into the mapped title image.
        unsafe {
            if (callsite as *const u8).read() != 0xe8 {
                continue;
            }
            let disp = i32::from_le_bytes(
                (callsite as *const u8).add(1).cast::<[u8; 4]>().read(),
            ) as i64;
            if callsite as i64 + 5 + disp == (base + FORMAT_RVA) as i64 {
                return callsite - base;
            }
        }
    }
    0
}

unsafe extern "system" fn format_datetime(
    datetime: *const DateTime,
    date_out: *mut c_char,
    time_out: *mut c_char,
    with_seconds: bool,
) {
    // SAFETY: commit publishes the original before the hook is reachable.
    let original: FormatDateTime =
        unsafe { transmute(ORIGINAL_FORMAT.load(Ordering::Acquire)) };
    // SAFETY: the same arguments and ABI as the title's function.
    unsafe { original(datetime, date_out, time_out, with_seconds) };

    if datetime.is_null() || date_out.is_null() {
        return;
    }
    let setting = current_setting();
    let Setting::Fixed(order) = setting else {
        return;
    };
    let datetime = unsafe { &*datetime };
    // SAFETY: the formatter wrote a NUL-terminated date of at most eight
    // characters into a buffer it sizes at nine bytes.
    let current = unsafe {
        let bytes = ptr::slice_from_raw_parts(date_out.cast::<u8>(), 8).as_ref().unwrap();
        <[u8; 8]>::try_from(&bytes[..]).expect("eight bytes")
    };
    let Some(reordered) =
        reordered_date(&current, datetime.month, datetime.day, datetime.year, order)
    else {
        return;
    };
    // The year is shown in full (four digits). The formatter's own
    // output buffer is only nine bytes as called by most callers, so
    // the wider form is written only for the save-slot builder, whose
    // stack buffer is large; the combined-string wrapper expands the
    // year in its (larger) output buffer instead (see ui.rs).
    if current_year_form() == YearForm::Full
        && caller_call_site_rva() == FORMAT_CALL_SITE_RVA
        && let Some(expanded) =
            expanded_date(&current, datetime.month, datetime.day, datetime.year, order)
    {
        // SAFETY: the builder's date buffer is hundreds of bytes; the
        // expanded form is ten characters plus the terminator.
        unsafe { ptr::copy_nonoverlapping(expanded.as_ptr(), date_out.cast::<u8>(), 11) };
        return;
    }
    // SAFETY: same length as the formatter's own output, NUL included.
    unsafe { ptr::copy_nonoverlapping(reordered.as_ptr(), date_out.cast::<u8>(), 8) };
}

/// `current` rewritten in the wanted field order, keeping its separator:
/// the three fields are two digits each, as the formatter emits them.
/// `None` when the output is not that shape or the fields are not a
/// plausible month/day, so anything unexpected is left untouched.
pub fn reordered_date(
    current: &[u8; 8],
    month: i32,
    day: i32,
    year: i32,
    order: Order,
) -> Option<[u8; 8]> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if ![0, 1, 3, 4, 6, 7].iter().all(|&at| current[at].is_ascii_digit()) {
        return None;
    }
    let separator = current[2];
    if current[5] != separator || separator.is_ascii_digit() || separator == 0 {
        return None;
    }
    let month = month as u32;
    let day = day as u32;
    let year = year.rem_euclid(100) as u32;
    let (first, second, third) = match order {
        Order::MonthDayYear => (month, day, year),
        Order::DayMonthYear => (day, month, year),
        Order::YearMonthDay => (year, month, day),
    };
    let mut out = [0u8; 8];
    write_two_digits(&mut out[0..2], first);
    out[2] = separator;
    write_two_digits(&mut out[3..5], second);
    out[5] = separator;
    write_two_digits(&mut out[6..8], third);
    Some(out)
}

fn write_two_digits(out: &mut [u8], value: u32) {
    out[0] = b'0' + ((value / 10) % 10) as u8;
    out[1] = b'0' + (value % 10) as u8;
}

fn write_four_digits(out: &mut [u8], value: u32) {
    out[0] = b'0' + ((value / 1000) % 10) as u8;
    out[1] = b'0' + ((value / 100) % 10) as u8;
    out[2] = b'0' + ((value / 10) % 10) as u8;
    out[3] = b'0' + (value % 10) as u8;
}

/// Like [`reordered_date`] but with the year in full (four digits):
/// ten characters plus the terminator in an eleven-byte array, e.g.
/// `27/12/26` becomes `27/12/2026`. Same validation rules.
pub fn expanded_date(
    current: &[u8; 8],
    month: i32,
    day: i32,
    year: i32,
    order: Order,
) -> Option<[u8; 11]> {
    // Validation and separator come from reordered_date's checks.
    reordered_date(current, month, day, year, order)?;
    let separator = current[2];
    let month = month as u32;
    let day = day as u32;
    let year = year.rem_euclid(10000) as u32;
    let mut out = [0u8; 11];
    match order {
        Order::MonthDayYear => {
            write_two_digits(&mut out[0..2], month);
            out[2] = separator;
            write_two_digits(&mut out[3..5], day);
            out[5] = separator;
            write_four_digits(&mut out[6..10], year);
        }
        Order::DayMonthYear => {
            write_two_digits(&mut out[0..2], day);
            out[2] = separator;
            write_two_digits(&mut out[3..5], month);
            out[5] = separator;
            write_four_digits(&mut out[6..10], year);
        }
        Order::YearMonthDay => {
            write_four_digits(&mut out[0..4], year);
            out[4] = separator;
            write_two_digits(&mut out[5..7], month);
            out[7] = separator;
            write_two_digits(&mut out[8..10], day);
        }
    }
    Some(out)
}

/// Expands the year in a combined `date time` string whose date part
/// is the eight-character form the formatter hook produced, e.g.
/// `27/12/26 23:45` becomes `27/12/2026 23:45` and `26/12/27 23:45`
/// becomes `2026/12/27 23:45`. `None` when the date part is not that
/// shape, so anything unexpected is left untouched.
pub fn expand_combined(input: &[u8], year: i32, order: Order) -> Option<Vec<u8>> {
    if input.len() < 8 || !(input.len() == 8 || input[8] == b' ') {
        return None;
    }
    let current: [u8; 8] = input[..8].try_into().ok()?;
    let two = |at: usize| -> Option<i32> {
        let hi = current[at];
        let lo = current[at + 1];
        (hi.is_ascii_digit() && lo.is_ascii_digit())
            .then(|| ((hi - b'0') as i32) * 10 + (lo - b'0') as i32)
    };
    let first = two(0)?;
    let second = two(3)?;
    let third = two(6)?;
    let (month, day) = match order {
        Order::MonthDayYear => (first, second),
        Order::DayMonthYear => (second, first),
        Order::YearMonthDay => (second, third),
    };
    let expanded = expanded_date(&current, month, day, year, order)?;
    let mut out = Vec::with_capacity(input.len() + 2);
    out.extend_from_slice(&expanded[..10]);
    out.extend_from_slice(&input[8..]);
    Some(out)
}

/// Installs the detour once for the title image at `base`. Its caller has
/// already checked that the formatter entry is the supported build's.
pub fn install_once(base: usize) {
    if STATE
        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let target = base.wrapping_add(FORMAT_RVA);
    // SAFETY: the image check read the entry from the mapped image, and
    // the title has not started (mods load before it).
    let prepared = unsafe {
        detour::prepare(target, &FORMAT_ENTRY, format_datetime as *const () as usize)
    };
    let installed = match prepared {
        Ok(prepared) => prepared.commit(&ORIGINAL_FORMAT),
        Err(error) => Err(error),
    };
    match installed {
        Ok(()) => {
            STATE.store(2, Ordering::Release);
            TITLE_BASE.store(base, Ordering::Release);
            say("Date format: detour installed; save dates use the selected order.");
            crate::ui::install_wrapper(base);
            crate::ui::install_deferred(base);
        }
        Err(detour::DetourError::RollbackFailed) => {
            STATE.store(3, Ordering::Release);
            say(concat!(
                "Date format: could not install the detour; ",
                "rollback failed, a detour may still be active."
            ));
        }
        Err(_) => {
            STATE.store(3, Ordering::Release);
            say("Date format: could not install the detour; no changes made.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_first_output_becomes_day_first() {
        let current = b"12/27/26";
        let out = reordered_date(current, 12, 27, 2026, Order::DayMonthYear).unwrap();
        assert_eq!(&out, b"27/12/26");
    }

    #[test]
    fn day_first_output_becomes_month_first_when_asked() {
        let current = b"27/12/26";
        let out = reordered_date(current, 12, 27, 2026, Order::MonthDayYear).unwrap();
        assert_eq!(&out, b"12/27/26");
    }

    #[test]
    fn year_first_keeps_the_two_digit_year_and_separator() {
        let current = b"12.27.26";
        let out = reordered_date(current, 12, 27, 2026, Order::YearMonthDay).unwrap();
        assert_eq!(&out, b"26.12.27");
    }

    #[test]
    fn the_same_order_leaves_the_text_unchanged() {
        let current = b"05/06/26";
        let out = reordered_date(current, 5, 6, 2026, Order::MonthDayYear).unwrap();
        assert_eq!(&out, current);
    }

    #[test]
    fn anything_unexpected_is_left_alone() {
        // Not three two-digit fields.
        assert!(reordered_date(b"1/27/266", 12, 27, 2026, Order::DayMonthYear).is_none());
        assert!(reordered_date(b"12-27/26", 12, 27, 2026, Order::DayMonthYear).is_none());
        assert!(reordered_date(b"Dec 27th", 12, 27, 2026, Order::DayMonthYear).is_none());
        // Fields that are not a plausible month/day.
        assert!(reordered_date(b"12/27/26", 0, 27, 2026, Order::DayMonthYear).is_none());
        assert!(reordered_date(b"12/27/26", 13, 27, 2026, Order::DayMonthYear).is_none());
        assert!(reordered_date(b"12/27/26", 12, 0, 2026, Order::DayMonthYear).is_none());
        assert!(reordered_date(b"12/27/26", 12, 32, 2026, Order::DayMonthYear).is_none());
    }

    #[test]
    fn setting_words_parse_case_insensitively() {
        assert_eq!(parse_setting("dmy"), Setting::Fixed(Order::DayMonthYear));
        assert_eq!(parse_setting(" DMY "), Setting::Fixed(Order::DayMonthYear));
        assert_eq!(parse_setting("Month/Day/Year"), Setting::Fixed(Order::MonthDayYear));
        assert_eq!(parse_setting("ymd"), Setting::Fixed(Order::YearMonthDay));
        assert_eq!(parse_setting("off"), Setting::Stock);
        assert_eq!(parse_setting("0"), Setting::Stock);
        assert_eq!(parse_setting("nonsense"), Setting::Stock);
    }

    #[test]
    fn year_form_words_parse() {
        assert_eq!(YearForm::parse("yyyy"), Some(YearForm::Full));
        assert_eq!(YearForm::parse(" FULL "), Some(YearForm::Full));
        assert_eq!(YearForm::parse("yy"), Some(YearForm::Short));
        assert_eq!(YearForm::parse("two-digit"), Some(YearForm::Short));
        assert_eq!(YearForm::parse("nonsense"), None);
        assert_eq!(YearForm::Full.index(), 1);
        assert_eq!(YearForm::Short.word(), "yy");
    }

    #[test]
    fn expanded_date_shows_the_full_year_in_each_order() {
        let current = b"12/27/26";
        assert_eq!(
            &expanded_date(current, 12, 27, 2026, Order::DayMonthYear).unwrap()[..10],
            b"27/12/2026"
        );
        assert_eq!(
            &expanded_date(current, 12, 27, 2026, Order::MonthDayYear).unwrap()[..10],
            b"12/27/2026"
        );
        assert_eq!(
            &expanded_date(current, 12, 27, 2026, Order::YearMonthDay).unwrap()[..10],
            b"2026/12/27"
        );
        // The array is NUL-terminated for direct copy into a buffer.
        assert_eq!(expanded_date(current, 12, 27, 2026, Order::DayMonthYear).unwrap()[10], 0);
        // Anything unexpected is still left alone.
        assert!(expanded_date(b"1/27/266", 12, 27, 2026, Order::DayMonthYear).is_none());
        assert!(expanded_date(b"12/27/26", 13, 27, 2026, Order::DayMonthYear).is_none());
    }

    #[test]
    fn expand_combined_rewrites_only_the_year() {
        assert_eq!(
            expand_combined(b"27/12/26 23:45", 2026, Order::DayMonthYear).unwrap(),
            b"27/12/2026 23:45"
        );
        assert_eq!(
            expand_combined(b"26/12/27 23:45:56", 2026, Order::YearMonthDay).unwrap(),
            b"2026/12/27 23:45:56"
        );
        assert_eq!(
            expand_combined(b"12.27.26", 2026, Order::MonthDayYear).unwrap(),
            b"12.27.2026"
        );
        assert!(expand_combined(b"Dec 27th", 2026, Order::DayMonthYear).is_none());
        assert!(expand_combined(b"27/12/26x", 2026, Order::DayMonthYear).is_none());
        assert!(expand_combined(b"27/13/26", 2026, Order::DayMonthYear).is_none());
    }
}
