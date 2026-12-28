//! Date Format: a standalone native mod for LARP-based runners.
//!
//! The runner loads every `.dll` in `mods` before the title starts (the
//! convention shared by VODKA, LarpCity and other forks). This DLL
//! registers for loader notifications, finds the mapped title image by
//! checking the datetime formatter it hooks, and rewrites that
//! formatter's numeric date into the field order the player picked
//! (the title's month/day/year unless configured otherwise), keeping
//! the locale's separator and showing the full year by default. The
//! title has no Date Format setting of its own: the
//! order comes from the locale in its formatter.
//!
//! Nothing is written to the title's files: only the mapped image
//! changes. The picked order is read from `LARP_DATE_FORMAT` or the
//! `date_format` key in LARP's `settings.ini` (the file Native
//! Settings writes its menu rows to).

#![cfg(windows)]
// In the test build the load-time entry point is not linked, so the mod code
// it reaches has no caller.
#![cfg_attr(test, allow(dead_code))]

mod date_format;
mod detour;
mod image;
mod notify;
mod ui;

/// Runs when the runner loads this DLL, before the title is mapped.
#[cfg(not(test))]
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static INIT: unsafe extern "C" fn() = notify::init;
