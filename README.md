# Date Format

A standalone native mod for the title that shows the numeric date — on the
save slots (`12/27/26 23:45`) and other timestamps — in a selectable
field order with the year in full by default, so the example above reads
`12/27/2026 23:45` by default and `27/12/2026 23:45` in day/month/year
order. It is a DLL and works on the title's own code in memory,
so it does not depend on the runner that launched the game: VODKA,
LarpCity, [Kelvaroq](https://github.com/fablinoo/kelvaroq) and other runners all
work, as does any loader that puts the DLL in the game process.

The title has no Date Format setting to switch on: its order comes from
the locale inside its datetime formatter, and the **Clock Format** row
under *Settings → UI → Units of Measurement* only changes the time. This
mod adds the missing choice.

<img width="2560" height="1440" alt="Settings UI tab showing Date Format and Year Format rows below Clock Format in Units of Measurement" src="docs/screenshots/settings-date-format.png" />

## Install

1. Download `larp_date_format.dll` from the
   [latest release](https://github.com/SavageCore/larp-date-format/releases/latest).
2. Copy it into the `mods` folder next to the runner executable
   (`<runner>\mods\larp_date_format.dll`, for example beside `vodka.exe`). Create `mods`
   if it does not exist.
3. Start the game through the runner as usual.

To remove it, delete the DLL from `mods`. `LARP_DATE_FORMAT=0` also turns
it off without removing the file.

## Choosing the order

The default is the title's own month/day/year order. To change it, any
of these works, in this order of precedence:

- The `LARP_DATE_FORMAT` environment variable: `dmy`, `mdy` or `ymd`
  (`off`/`0` leaves the title's locale order alone).
- The `date_format` key in LARP's title `settings.ini`
  (`<LARP data dir>\7952987A\settings.ini`), with the same values.
- A **Date Format** row the mod adds itself to the title's own Settings
  screen (*Settings → UI → Units of Measurement*, directly below
  **Clock Format**). No other mod is required for it.

The locale's separator is kept (`27.12.2026` stays dotted), and the time
part is unchanged. No restart is needed: the choice is read again each
time a date is formatted, and the menu row applies as soon as you change
it.

## Choosing the year form

The year is shown in full (`2026`) by default. Switch it to two digits
(`26`) with any of these, in this order of precedence:

- The `LARP_DATE_YEAR` environment variable: `yyyy` (full) or `yy`
  (two-digit).
- The `date_year` key in the title `settings.ini`, with the same values.
- The **Year Format** row the mod adds itself, directly below
  **Date Format** in *Settings → UI → Units of Measurement*
  (Two-digit year / Full year).

## With Native Settings installed

[Native Settings](https://git.gtahub.st/rdtg/native-settings) hooks the
same title functions the standalone rows use, and refuses to load when
another provider owns them. So the mod checks for a grace period after
the title loads: if the existing hooks belong to Native Settings, the
standalone rows stand down and nothing changes for Native Settings. In
that case, merge the section from `NativeSettings.date-format.xml` (in
the release) into the UI tab of your `NativeSettings.xml` to get the
same rows — Native Settings adds a tab's extra sections after the
title's own, so they appear at the end of the UI tab under a *Date and
Time* header. Both sets of rows write the same `date_format` /
`date_year` keys, so the conversion behaves identically. Other menu
providers (for example the VISE host under Tequila) are chained onto
instead: the rows install through their hooks and coexist. If Native
Settings is installed but refuses to initialize (as under Tequila,
where it reports the title absent), its hooks never land and the
standalone rows install instead.

## My other mods

- [Exit Game](https://github.com/SavageCore/larp-exit-game): shows the pause menu's
  Exit Game item and makes it end the title instead of reloading the last save.
- [GTA+ Unlock](https://github.com/SavageCore/larp-gta-plus-unlock): makes the title's
  local GTA+ membership checks report an active membership.
- [Quicksave](https://github.com/SavageCore/larp-quicksave): F5 quick save and F6 quick
  load for the title without opening the pause menu.
- [RSG Account](https://github.com/SavageCore/larp-rsg-account): makes the Rockstar
  Account Linking Reward report as owned.

## Verify the download

Each release ships `larp_date_format.dll.sha256` beside the DLL:

```powershell
$expected = (Get-Content .\larp_date_format.dll.sha256).Split()[0]
(Get-FileHash .\larp_date_format.dll -Algorithm SHA256).Hash.ToLower() -eq $expected
```

`True` means the file is intact. To compare by eye:

```powershell
Get-FileHash .\larp_date_format.dll -Algorithm SHA256
```

In cmd.exe: `certutil -hashfile larp_date_format.dll SHA256`

In Git Bash or WSL with `sha256sum`: `sha256sum -c larp_date_format.dll.sha256`

The DLL is unsigned, so Windows SmartScreen may warn; the hash is the check.

## How it works

- On load, the mod registers for loader DLL notifications (`LdrRegisterDllNotification`).
- For each loaded module it checks the PE header's `SizeOfImage` and the
  bytes at the formatter it hooks plus its save-slot call site. The check
  is name-agnostic: any loader that maps the supported image as a module
  is recognized.
- On a match it detours the title's broken-down-datetime formatter
  (RVA `0x28952C0`): the original runs first, then the three two-digit
  fields of its date output are rewritten in the chosen order (`month`
  and `day` of the input struct, two-digit year), keeping the separator
  character the locale produced. Output that is not three two-digit
  fields, or fields that are not a plausible month/day, is left alone.
- The chosen order is read on every call: `LARP_DATE_FORMAT` first, then
  `date_format` in the title's `settings.ini` (LARP's or Tequila's data
  folder), else month/day/year. `off`/`0`/unrecognized values leave the
  title's locale order untouched.
- The year form is read the same way (`LARP_DATE_YEAR`, then `date_year`,
  else full year). With the full form, the save-slot builder's date is
  written with four year digits directly (its stack buffer is large),
  and the combined date+time wrapper's output has its year expanded
  after it runs; with the two-digit form both keep the formatter's
  two-digit year as rewritten above.
- After a 15-second grace period in which it watches the settings page
  sort and text lookup for another provider to hook them first, the mod
  hooks those functions itself (detouring free sites, chaining onto
  occupied ones) and appends its Date Format and Year Format rows to
  Units of Measurement, below Clock Format, using the title's own
  slider widget shape. Changing a row writes its key. If the hooks
  belong to Native Settings, the rows stand down (see above).

Only the mapped image changes; the title's files are untouched (the
`date_format` / `date_year` INI keys are the mod's own settings).

Supported build: the original title executable with BLAKE3
`b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93` (the
build the other mods target, 1.0.2.1). Any other build is refused because
the code bytes do not match.

## Build

```powershell
cargo build --release
```

The DLL is written to `target\release\larp_date_format.dll`. The toolchain is pinned in
`rust-toolchain.toml`; the MSVC target and linker are required.

`cargo test` runs the reorder and setting-parser tests.

## Releases

The workflow in `.github/workflows/release.yml` runs on tags:

```powershell
git tag v0.1.0
git push origin v0.1.0
```

It tests, builds, writes `larp_date_format.dll.sha256`, and publishes a
GitHub release with the DLL, the checksum file, and
`NativeSettings.date-format.xml`.

## Scope and limits

- Local and in-memory only: it changes what the title's own formatter
  emits in this process. Nothing is written to the game files (the
  `date_format` / `date_year` INI keys are only read).
- The separator stays the locale's, so year/month/day in full reads
  e.g. `2026/12/27`, not ISO `2026-12-27`.
- The time is not touched: the title's Clock Format setting still
  governs clocks elsewhere, and save-slot times were always written in
  24-hour form by this formatter.
- Unsigned. Use at your own risk. Not affiliated with Rockstar Games or rdtg.

## License

MIT. See [LICENSE](LICENSE). The detour and loader-notification code
follows the sibling mods in this series; the settings row uses
[Native Settings](https://git.gtahub.st/rdtg/native-settings) by rdtg/CNF,
whose XML format is documented there.
