# RustToys

A PowerToys-style suite of Windows utilities, written in Rust to stay out of the way:
**one native process, no .NET, no WebView, no GPU, zero CPU while idle.**

| | RustToys 0.1 (5 modules) | PowerToys |
|---|---|---|
| Processes | 1 | one per module, plus helpers (11 on the dev machine) |
| Executable | ~500 KB, no installer | hundreds of MB installed |
| Private memory | ~8 MB at start, ~9–11 MB after use | Command Palette alone ~60 MB |
| CPU while idle | 0 (blocked in `GetMessageW`) | background timers and services |

Measured on Windows 11 with the release build. Working set is higher (~25–50 MB) because it
counts shared system DLLs such as `shell32`, which every Explorer-integrated app maps.

## Modules

| Module | Default hotkey | What it does |
|---|---|---|
| **Launcher** | `Alt+Space` | Search and open apps (desktop and Store, with icons), inline calculator, `> command` runner |
| **Always On Top** | `Win+Ctrl+T` | Pins the active window above all others and outlines it; press again to unpin |
| **Color Picker** | `Win+Shift+C` | Magnifier that follows the cursor; click copies the colour (HEX or RGB) |
| **Text Extractor** | `Win+Shift+T` | Freeze the screen, drag over text, get it in the clipboard (Windows OCR) |
| **Awake** | — | Keeps the PC from sleeping while switched on (from the tray or Settings) |

The **Settings** window (tray icon click, or start `rusttoys.exe` again) lists every
module with an on/off switch and its hotkey: click a hotkey and press a new combination
to change it. Hotkeys taken by another program are shown in red.

### Launcher details

- Ranking: exact name > prefix > word prefix > initials (`vsc` → Visual Studio Code) >
  substring > tight subsequence, plus a boost for apps you launch often. Accents ignored.
- Empty query shows your most used apps.
- Calculator: `(2+3)*4,5` → `= 22,5`; `Enter` copies. `+ - * / % ^`, parentheses, `pi`, `e`,
  `sqrt sin cos tan ln log abs round floor ceil`.
- Keys: `↑ ↓ PgUp PgDn`, `Enter` opens, `Ctrl+Shift+Enter` as administrator, `Esc` clears
  then hides, `Ctrl+Backspace` deletes a word, `Ctrl+V` pastes.

### Color Picker details

Arrow keys move the cursor by one pixel, `Enter`/`Space` or a click copies, right click or
`Esc` (or the hotkey again) cancels. The click is swallowed, so nothing underneath reacts.

## Automation

`rusttoys.exe --run <module>` activates a module in the running instance, as its hotkey
would: handy for Stream Deck buttons, AutoHotkey, desktop shortcuts. Module ids:
`launcher`, `always_on_top`, `color_picker`, `text_extractor`.

## Design

- **Rust + raw Win32** through the `windows` crate (plus WinRT for OCR). UI drawn with GDI
  into off-screen bitmaps, repainted only on input: no timers, no animation loops.
- **One host process** (`src/main.rs`) owns a hidden window that receives global hotkeys,
  tray events and single-instance requests (`WM_COPYDATA` for `--run`).
- **Modules** (`src/modules/`) implement one trait and **hold resources only while
  enabled or in use**: the Always On Top WinEvent hook exists only while a window is pinned,
  the Color Picker's low-level hooks only while picking, the Text Extractor's screenshot only
  while selecting. A disabled module costs a few bytes.
- **Settings** live in `%APPDATA%\RustToys\config.ini` (plain INI written by the Settings
  window, also editable by hand + "Ricarica impostazioni" in the tray menu); launcher
  usage counts in `usage.tsv` next to it.

```
src/
  main.rs            host: tray, hotkeys, module registry, --run
  settings.rs        Settings window
  config.rs          INI load/save
  hotkey.rs          "Win+Ctrl+T" <-> RegisterHotKey
  tray.rs, autostart.rs, util.rs
  modules/
    mod.rs           Module trait + list
    launcher/        app index, matcher, calculator, UI
    always_on_top.rs color_picker.rs text_extractor.rs awake.rs
```

### Adding a module

Implement `modules::Module` (id, name, description, glyph, optional default hotkey,
`enable`/`disable`/`activate`) and add it to `modules::all()`. The host handles config,
hotkey registration, the tray entry and the Settings card.

## Configuration

```ini
[launcher]
enabled = true
hotkey = Alt+Space
max_rows = 8

[color_picker]
format = hex        ; or rgb

[awake]
keep_display = false
```

If PowerToys is running it holds `Alt+Space`, `Win+Shift+C` and `Win+Shift+T`; either
close it or pick other combinations in the Settings window.

## Building

Builds with the GNU toolchain (no Visual Studio needed):

```powershell
rustup default stable-x86_64-pc-windows-gnu
cargo test
cargo build --release
```

The MinGW `bin` directory (WinLibs) must be on `PATH`. Keep the target directory outside
OneDrive with `CARGO_TARGET_DIR`.

## Roadmap

Clipboard history, FancyZones-like window layouts, keyboard remapping, image resizer,
"what is locking this file", mouse utilities (find my mouse, highlighter), Peek-style
quick preview.
