# Cassetta

A lightweight suite of Windows utilities, in the spirit of PowerToys but built to stay out
of the way: **one native process, no .NET, no WebView, no GPU, zero CPU while idle.**

| | Cassetta 0.1 (launcher) | PowerToys |
|---|---|---|
| Processes | 1 | ~10+ (one per module, plus helpers) |
| Executable | ~430 KB | hundreds of MB installed |
| Private memory | ~7 MB at start, ~11 MB after use | Command Palette alone ~60 MB |
| CPU while hidden | 0 (blocked in `GetMessageW`) | background timers and services |

Measured on Windows 11 with the release build; working set is higher (~25–50 MB) because
it counts shared system DLLs such as `shell32`, which every Explorer-integrated app maps.

## Modules

### Launcher (`Alt+Space`)

- Finds every app the Start menu knows, desktop and Store alike (`shell:AppsFolder`), with
  real icons loaded lazily for visible rows only.
- Ranking: exact name > prefix > word prefix > initials (`vsc` → Visual Studio Code) >
  substring > tight subsequence, plus a boost for apps you launch often. Accents are ignored.
- Empty query shows your most used apps.
- Calculator: `(2+3)*4,5` → `= 22,5`; `Enter` copies the result. Supports `+ - * / % ^`,
  parentheses, `pi`, `e`, `sqrt sin cos tan ln log abs round floor ceil`.
- Shell: `> ipconfig /all` runs the command in a Command Prompt.
- Keys: `↑ ↓ PgUp PgDn` move, `Enter` opens, `Ctrl+Shift+Enter` opens as administrator,
  `Esc` clears then hides, `Ctrl+Backspace` deletes a word, `Ctrl+V` pastes.

## Design

- **Rust + raw Win32** through the `windows` crate. The UI is drawn with GDI into an
  off-screen bitmap and repainted only on input: no timers, no animation loop.
- **One host process** (`src/main.rs`) owns a hidden window that receives global hotkeys,
  tray events and single-instance requests, and dispatches them to modules. New modules
  are Rust modules in the same binary, not new processes.
- **Indexing off the UI thread**: the app catalogue is built on a short-lived worker
  thread, then posted back to the window; it is refreshed when the launcher opens and
  the catalogue is older than ten minutes.
- **Settings** live in `%APPDATA%\Cassetta\config.ini` (plain INI, no serde); launch
  counts in `usage.tsv` next to it.

## Configuration

```ini
[launcher]
hotkey = Alt+Space   # Ctrl / Alt / Shift / Win + A-Z, 0-9, F1-F24, Space, Enter, Tab, Esc, Backquote
max_rows = 8
```

If the hotkey is taken (PowerToys Command Palette uses `Alt+Space` too), Cassetta shows a
notification and keeps working from its tray icon; change the key and pick
**Ricarica impostazioni** from the tray menu.

## Building

Builds with the GNU toolchain (no Visual Studio needed):

```powershell
rustup default stable-x86_64-pc-windows-gnu
cargo test
cargo build --release
```

On this machine the MinGW `bin` directory (WinLibs) must be on `PATH`, and the target
directory is kept outside OneDrive with `CARGO_TARGET_DIR`, e.g.
`C:\Users\<you>\.cargo-target\cassetta`.

## Roadmap

Candidate modules, each a module of the same process: always-on-top toggle, color picker,
keep-awake, text extractor (OCR via `Windows.Media.Ocr`), clipboard history, window
layouts (FancyZones-like), image resizer, file locksmith.
