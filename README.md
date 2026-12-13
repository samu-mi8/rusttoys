# RustToys

A PowerToys-style suite of Windows utilities, written in Rust to stay out of the way:
**one native process, no .NET, no WebView, no GPU, zero CPU while idle.**

| | RustToys 0.2 (8 modules) | PowerToys |
|---|---|---|
| Processes | 1 | one per module, plus helpers (11 on the dev machine) |
| Executable | ~560 KB, no installer | hundreds of MB installed |
| Private memory | ~5–8 MB idle, ~9–13 MB while a tool is open | Command Palette alone ~60 MB |
| CPU while idle | 0 (blocked in `GetMessageW`) | background timers and services |

Measured on Windows 11 with the release build. Working set is higher (~25–50 MB) because it
counts shared system DLLs such as `shell32`, which every Explorer-integrated app maps.

## Modules

| Module | Default hotkey | What it does |
|---|---|---|
| **Launcher** | `Alt+Space` | Search and open apps (desktop and Store, with icons), switch to open windows, inline calculator, `> command` runner |
| **Always On Top** | `Win+Ctrl+T` | Pins the active window above all others and outlines it; press again to unpin |
| **Color Picker** | `Win+Shift+C` | Magnifier that follows the cursor; click copies the colour (HEX or RGB) |
| **Text Extractor** | `Win+Shift+T` | Freeze the screen, drag over text, get it in the clipboard (Windows OCR) |
| **Paste As Plain Text** | `Win+Ctrl+Alt+V` | Pastes the clipboard without formatting (fonts, colours, links, tables) |
| **Find My Mouse** | `Win+Shift+F` | Dims the screen around a spotlight that shrinks onto the cursor |
| **File Locksmith** | — | Explorer context menu "Chi sta usando questo file?": lists the processes holding a file or folder, and ends them |
| **Awake** | — | Keeps the PC from sleeping while switched on (from the tray or Settings) |

The **Settings** window (tray icon click, or start `rusttoys.exe` again) lists every
module with an on/off switch and its hotkey: click a hotkey and press a new combination
to change it. Hotkeys taken by another program are shown in red.

### Launcher details

- Ranking: exact name > prefix > word prefix > initials (`vsc` → Visual Studio Code) >
  substring > tight subsequence, plus a boost for apps you launch often. Accents ignored.
- Empty query shows your most used apps.
- Open windows appear among the results (just below apps that match as well), found by
  title or program name; `<` lists only windows, front to back, and `< chrome` filters them.
  `Enter` brings the window to the front, restoring it if minimized.
- Calculator: `(2+3)*4,5` → `= 22,5`; `Enter` copies. `+ - * / % ^`, parentheses, `pi`, `e`,
  `sqrt sin cos tan ln log abs round floor ceil`.
- Keys: `↑ ↓ PgUp PgDn`, `Enter` opens, `Ctrl+Shift+Enter` as administrator, `Esc` clears
  then hides, `Ctrl+Backspace` deletes a word, `Ctrl+V` pastes.

### Color Picker details

Arrow keys move the cursor by one pixel, `Enter`/`Space` or a click copies, right click or
`Esc` (or the hotkey again) cancels. The click is swallowed, so nothing underneath reacts.

### File Locksmith details

While enabled, the module adds a per-user entry (HKCU, no admin rights) to the context
menu of files and folders; disabling it removes the entry. On Windows 11 it sits under
"Show more options". The lookup uses the Restart Manager (the API installers use for
"close these apps") on the file, or on every file inside a folder (up to 20,000), plus the
programs started from inside the folder. "Termina" ends a process after checking its PID
was not reused; processes of other users or elevated ones need RustToys run as
administrator. Selecting several items in Explorer gathers them in one window.

### Paste As Plain Text details

The hotkey rewrites the clipboard as plain text (dropping HTML, RTF and images) and sends
`Ctrl+V` once the hotkey's modifiers are released, so the target app sees a clean paste.

## Automation

`rusttoys.exe --run <module> [argument]` activates a module in the running instance, as
its hotkey would: handy for Stream Deck buttons, AutoHotkey, desktop shortcuts. Module ids:
`launcher`, `always_on_top`, `color_picker`, `text_extractor`, `plain_paste`,
`find_my_mouse`, `file_locksmith` (takes a path: `--run file_locksmith "C:\file.txt"`).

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
  ui.rs              shared GDI drawing helpers and palette
  tray.rs, autostart.rs, util.rs
  modules/
    mod.rs           Module trait + list
    launcher/        app index, open windows, matcher, calculator, UI
    always_on_top.rs color_picker.rs text_extractor.rs awake.rs
    plain_paste.rs find_my_mouse.rs file_locksmith.rs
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
mouse highlighter, Peek-style quick preview.
