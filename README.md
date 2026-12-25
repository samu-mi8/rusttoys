# RustToys

A PowerToys-style suite of Windows utilities, written in Rust to stay out of the way:
**one native process, no .NET, no WebView, no GPU, zero CPU while idle.**

| | RustToys 0.8 (28 modules) | PowerToys |
|---|---|---|
| Processes | 1 | one per module, plus helpers (11 on the dev machine) |
| Executable | ~1.9 MB, no installer | hundreds of MB installed |
| Private memory | ~6–9 MB idle, ~9–13 MB while a tool is open | Command Palette alone ~60 MB |
| CPU while idle | 0 (blocked in `GetMessageW`) | background timers and services |

Measured on Windows 11 with the release build. Working set is higher (~25–50 MB) because it
counts shared system DLLs such as `shell32`, which every Explorer-integrated app maps.

## Modules

| Module | Default hotkey | What it does |
|---|---|---|
| **Launcher** | `Alt+Space` | Search and open apps (desktop and Store, with icons), switch to open windows, `/ files` through the Windows Search index, inline calculator and unit conversion, `> command` runner, `? web search` |
| **Window Walker** | `Win+Ctrl+W` | `Alt+Tab` with search: type part of a title or program name, `Enter` switches, `Ctrl+W` closes the window |
| **Always On Top** | `Win+Ctrl+T` | Pins the active window above all others and outlines it; press again to unpin |
| **Window Layouts** | `Win+Ctrl+Alt+Z` | Drag a window with `Shift` held to snap it into a zone of its monitor's layout; the hotkey picks the layout |
| **Color Picker** | `Win+Shift+C` | Magnifier that follows the cursor; click copies the colour (HEX, RGB, HSL, HSV, CSS); remembers the last 10 |
| **Text Extractor** | `Win+Shift+T` | Freeze the screen, drag over text, get it in the clipboard (Windows OCR) |
| **Screen Ruler** | `Win+Alt+M` | Measures on screen in pixels or DIPs: hover to find the edges around the cursor, drag for a box, `S` for the spacing around an object, `P` pins a guide |
| **Crop And Lock** | `Win+Alt+T` | Crops part of the active window into a small live copy that stays on top (see-through, click-through); `Win+Alt+Shift+T` crops the real, usable window instead |
| **Paste As Plain Text** | `Win+Ctrl+Alt+V` | Pastes the clipboard without formatting (fonts, colours, links, tables) |
| **Clipboard History** | `Win+Alt+V` | Remembers the texts and images you copied, with pins, and pastes any of them again |
| **Text Snippets** | — | Type an abbreviation (`;mail`) and it becomes a longer text, in any app *(off by default)* |
| **Quick Accent** | — | Hold a letter and tap `Space` (or `Left`/`Right`, configurable) to pick `è é ê ë…`, or a symbol key for `– « € …` *(off by default)* |
| **Find My Mouse** | `Win+Shift+F` | Dims the screen around a spotlight that shrinks onto the cursor |
| **Mouse Highlighter** | `Win+Shift+H` | While on, every click shows a coloured circle (left yellow, right blue), optionally with a spotlight on the cursor |
| **Mouse Jump** | `Win+Shift+D` | A small live picture of all your monitors: click a spot and the cursor jumps there; hovering names the window |
| **Zoom** | `Win+Shift+Z` | Magnifies the screen around the cursor for presentations; wheel or `+`/`-` change the level |
| **Workspaces** | `Win+Ctrl+Alt+W` | Saves the open app windows and where they are under a name; restoring moves them back and starts the missing apps |
| **Keyboard Manager** | — | Remaps keys and shortcuts (`CapsLock -> Esc`, `Ctrl+Q -> Alt+F4`), per app or to a text, with a rules editor in the Settings window |
| **File Locksmith** | — | Explorer context menu "What is using this file?": lists the processes holding a file or folder, and ends them |
| **Power Menu** | `Win+Ctrl+Alt+P` | Lock, sleep, hibernate, sign out, restart, shut down or turn the screen off, from the keyboard |
| **Image Resizer** | — | Explorer context menu "Resize pictures": one or many images to a preset or custom size and another format, metadata and GIF animation kept |
| **New+** | — | Explorer context menu "New from template" on a folder or its background: a picker lists your template files and folders, the copy gets a free name, `{date}`/`{time}`/`{user}` filled in, and starts in rename mode |
| **Shortcut Guide** | hold `Win` | Hold the Windows key for a moment: an overlay lists the RustToys hotkeys (as configured) and the most useful Windows shortcuts |
| **Peek** | `Ctrl+Space` (in File Explorer) | Previews the selected file without opening an app: pictures, text and code, PDFs and documents through the shell preview handlers; arrows walk the folder |
| **Hosts File Editor** | — | Lists the entries of the `hosts` file: switch them on and off, add, edit, delete; asks for admin rights only to save (from the tray) |
| **Environment Variables** | — | Edits user and system variables, keeping their type, with `Path` and other lists edited entry by entry (missing folders and duplicates marked), secret values hidden until shown; admin rights only to save system ones (from the tray) |
| **Registry Preview** | — | Explorer context menu "Preview" on `.reg` files (or from the tray): key by key, what importing would add, change or delete compared with the live registry, then import |
| **Awake** | — | Keeps the PC from sleeping while switched on (from the tray or Settings) |

The **Settings** window (tray icon click, or start `rusttoys.exe` again) lists every
module with an on/off switch and its hotkey: click a hotkey and press a new combination
to change it. Hotkeys taken by another program are shown in red. The list scrolls with
the mouse wheel when it does not fit on screen.

Modules with options have a chevron at the right end of their card: click it (or anywhere
on the card's header) and the options open in rows under the card. Switches flip with a
click; numbers have `-`/`+` buttons and can be typed after clicking the value; choices
cycle with a click (right click goes back). Once a number or choice row was clicked (its
controls get an accent border) the mouse wheel over it changes the value; otherwise the
wheel just scrolls the list, so passing over a control never changes it. Colours show a swatch and a `#RRGGBB` field; text options are a single-line
field. In a field, `Enter` (or `Tab`, or clicking elsewhere) saves, `Esc` cancels; numbers
are kept within their range and an invalid value is explained under the label. Every
change is written to `config.ini` at once and applied to the module straight away (it is
restarted with the new value if it is on; Color Picker and Clipboard History apply it in
place and keep their history). **Open config.ini** in the footer opens the file.

Two lists have an editor window of their own, opened by a button in the module's options
(its row says how many entries there are): **Edit rules…** for the Keyboard Manager and
**Edit snippets…** for Text Snippets. The editor shows one row per rule or snippet, checks
each row as you type with the same parser the module uses (the reason appears under the
row in red; warnings, such as a rule that never applies, in the accent colour), and writes
nothing until **Save** (`Ctrl+S`); **Cancel** drops the changes, and closing the window (or
the Settings window) with unsaved changes asks first. `Tab` moves between fields. Saving
is refused while a row has an error, and applies the list to the module at once.

Every RustToys window (Settings, Launcher, popups, overlays) follows the Windows light or
dark app mode and uses the system accent colour, and switches as soon as either changes in
the Windows settings. The **Theme** button in the Settings header cycles
System → Light → Dark (`general.theme` in `config.ini`).

**About RustToys** (tray menu, or `--run about`) shows the version, build date and Windows
build, links to the GitHub repository and the data folder, and what the process costs right
now, refreshed every second while the window is open: private bytes, working set, Rust heap
(live, peak, allocations), handles, GDI and USER objects, threads, uptime and CPU time. Each
module is listed with its state and what it kept when it was switched on (heap, GDI and
USER objects, handles); see [Memory per module](#memory-per-module) for why that is the
honest measure.

### Launcher details

- Ranking: exact name > prefix > word prefix > initials (`vsc` → Visual Studio Code) >
  substring > tight subsequence, plus a boost for apps you launch often. Accents ignored.
- Empty query shows your most used apps.
- Open windows appear among the results (just below apps that match as well), found by
  title or program name; `<` lists only windows, front to back, and `< chrome` filters them.
  `Enter` brings the window to the front, restoring it if minimized.
- Calculator: `(2+3)*4,5` → `= 22,5`; `Enter` copies. `+ - * / % ^`, parentheses, `pi`, `e`,
  `sqrt sin cos tan ln log abs round floor ceil`.
- Unit conversion: `10 km in mi` → `= 6.21371 mi`, also with `to` (`100 f to c`, `2 GB to MB`)
  and a decimal comma (`1,5 kg in lb`). Length (`m km cm mm µm nm mi yd ft in nmi`), mass
  (`kg g mg µg t lb oz st`), temperature (`c f k`, with or without `°`), volume (`l ml cl dl
  m3 cm3 gal qt pt cup floz tbsp tsp`, US measures) and data (`B KB MB GB TB PB` decimal,
  `KiB MiB GiB TiB` binary, `bit kbit Mbit Gbit`). Results have 6 significant digits.
- Web search: `? query` shows a row that opens the default browser on `launcher.search_url`
  (DuckDuckGo by default; `{query}` marks where the encoded search goes).
- Files: `/ report` (the space is optional) searches file and folder names in the Windows
  Search index, the one Explorer and Start use, so only indexed locations are found (add
  folders in Indexing Options). Words match as prefixes (`/ ann rep` finds `Annual
  report.docx`); exact and prefix name matches come first, then the index's own ranking,
  up to 20 rows with the file's icon, folder, date and size. The search starts 150 ms after
  typing pauses and runs on a worker thread, so app search is never slowed down; until the
  answer comes the previous rows stay. `Enter` opens the file, `Ctrl+Enter` opens its folder
  with the file selected, `Ctrl+C` copies its path, `Ctrl+Shift+Enter` opens it as
  administrator. If the Windows Search service is stopped or disabled, one row says so and
  `Enter` opens Services. The query goes through `ISearchQueryHelper`, which writes the SQL
  for the Search OLE DB provider, so what is typed is never pasted into SQL.
- Keys: `↑ ↓ PgUp PgDn`, `Enter` opens, `Ctrl+Shift+Enter` as administrator, `Esc` clears
  then hides, `Ctrl+Backspace` deletes a word, `Ctrl+V` pastes.

### Window Walker details

The hotkey lists the open windows front to back (the same list the Launcher's `<` switcher
shows), each with its program icon, title and program name, and whether it is minimized. As
with `Alt+Tab`, the window you came from is first and the one before it is preselected, so
hotkey + `Enter` goes back to the previous window.

- Type to filter by title or program name, ranked like the Launcher (`vsc` finds Visual
  Studio Code, `chrome` every Chrome window); accents ignored.
- `↑ ↓`, `Tab`/`Shift+Tab` (wrapping), `PgUp PgDn Home End` or the mouse choose;
  `Enter` or a click switches, restoring the window if minimized.
- `Ctrl+W`, `Del` or a middle click closes the selected window (as its X button would)
  and the list refreshes. A window that asks "save changes?" stays open and comes back in
  the list; windows of programs running as administrator cannot be closed from here unless
  RustToys runs elevated too.
- `Esc`, the hotkey again or clicking elsewhere hides the list.

It does not take over `Alt+Tab`; pick any other combination in the Settings window.
Nothing runs while the list is hidden: the window list is read when it opens.

### Window Layouts details

Every monitor has a layout of zones: **2 columns**, **3 columns**, **2 rows**, a **2 × 2 grid**,
a **priority grid** (a wide centre column with a narrow one on each side, the default) or a
**custom** one from `config.ini`. The hotkey shows them as thumbnails for the monitor under
the cursor: click one and it becomes that monitor's layout (remembered per monitor, by its
model and connection, in `config.ini` as `layout_<monitor> = <layout>`).

- Drag a window by its title bar and hold `Shift`: the zones appear over the monitor under
  the cursor, the one under the cursor lit. Drop it with `Shift` still held and its visible
  frame fills that zone (the invisible resize borders Windows adds are compensated, and a
  maximized window is restored first). Releasing `Shift` before dropping is a normal move.
- `Ctrl+Shift` spans: the window covers every zone from the one where `Ctrl` was pressed to
  the one under the cursor.
- `Win+Ctrl+Alt+Left/Right` move the active window to the previous or next zone of its
  monitor; past the last zone `Right` goes on to the first zone of the next monitor (left
  to right), and `Left` before the first zone to the last zone of the previous one,
  wrapping around (with one monitor, around its zones). Registered only if no other
  program holds them; `move_hotkeys = false` turns them off.
- A window remembers the size it had before it was first snapped (moving it from zone to
  zone keeps that size). Drag it out of its zone and drop it outside any zone, and it gets
  that size back, with the title bar still under the cursor. A click on the title bar
  without moving, maximizing, or Windows Snap leave it alone. The sizes are kept in memory
  for windows that are still open (a WinEvent hook for window destruction exists only
  while some are remembered) and are forgotten when the module is switched off.
- The hotkey is `Win+Ctrl+Alt+Z` ("zones"): a letter exists on every keyboard layout, while
  the old default (PowerToys' `Win+Shift` plus the key left of `1`) needs a key the Italian
  layout does not have; it sits with the `Win+Ctrl+Alt+Left/Right` moves, and Windows uses no
  `Win+Ctrl+Alt+letter` combination (`Win+Shift+letter` is crowded: `S`, `M`, `R`...; any
  combination with `Win+L` locks the PC). A hotkey already saved in `config.ini` is kept.
- A custom layout is written as relative sizes: `cols 30 40 30`, `rows 60 40`, or both for a
  grid (`cols 50 50 rows 70 30`). `spacing` is the gap around and between zones, in pixels at
  100% scaling.

While enabled the module holds only a WinEvent hook told by Windows when a window starts and
stops moving. During a drag it follows that window (`EVENT_OBJECT_LOCATIONCHANGE`, for that
window's thread only), re-reads `Shift`/`Ctrl` every 50 ms and shows the overlay; all of
that goes away when the drag ends. Windows of programs running as administrator cannot be
moved unless RustToys runs as administrator too.

### Color Picker details

Arrow keys move the cursor by one pixel, `Enter`/`Space` or a click copies, right click or
`Esc` (or the hotkey again) cancels. The click is swallowed, so nothing underneath reacts.

`color_picker.format` picks what is copied: `hex` (`#12ABFF`, default), `rgb`
(`18, 171, 255`), `css` (`rgb(18, 171, 255)`), `hsl` (`hsl(201, 100%, 54%)`) or `hsv`
(`hsv(201, 93%, 100%)`). The magnifier shows that format and, below it, HEX (CSS when
the format is HEX).

The last 10 colours picked are remembered **in memory only** (switching the module off
forgets them) and shown as a strip of swatches under the magnifier, newest on the left.
`Tab` or `H` walks through them (`Shift` backwards) and `Enter` copies the chosen one again;
moving the mouse goes back to the colour under the cursor. `1`-`9` and `0` copy a swatch
straight away.

### Text Extractor details

The hotkey freezes every monitor; drag over the text and it lands in the clipboard. `Esc`, a
right click or the hotkey again cancel. Recognition uses the OCR engine built into Windows,
on a worker thread, so nothing leaves the PC.

- `text_extractor.language` picks the OCR language: `auto` (default) uses your Windows
  profile languages, or write a tag such as `it-IT` or `en-US`. A language whose OCR is not
  installed is reported in a notification and `auto` is used instead.
- While selecting, `L` cycles `auto` and every installed OCR language; the hint at the top
  shows the current one. The choice lasts until RustToys restarts or settings are reloaded.
- `text_extractor.lines`: `keep` (default) copies the lines as recognised; `join` merges
  them into paragraphs (a new paragraph where the gap between lines is wider than usual)
  and rejoins words split across lines (`exam-` + `ple` → `example` when the next line
  starts lowercase; `Jean-` + `Paul` keeps the hyphen).

To add an OCR language, add the language in Windows Settings → Time & language → Language &
region (its "Optical character recognition" feature comes with it), or only the OCR part,
from an administrator PowerShell:

```powershell
Get-WindowsCapability -Online -Name "Language.OCR*"      # what is available / installed
Add-WindowsCapability -Online -Name "Language.OCR~~~it-IT~0.0.1.0"
```

### Screen Ruler details

The hotkey freezes every monitor. Hovering shows the run of similar colour around the cursor,
left to right and top to bottom, as `width × height`: point inside a button and you get the
button's size. Dragging measures a rectangle instead. A click, `Enter` or the end of a drag
copies the measurement (`120 × 32`); arrow keys move the cursor by one pixel; `Esc` or a
right click cancels. How different a colour must be to count as an edge is
`screen_ruler.tolerance` (0-255, default 30). A hint at the top of the monitor lists the keys:

- `S` (or holding `Ctrl`) switches to **spacing**: from the object under the cursor, four
  guides run to the next edge on the left, right, above and below (along the cursor's row
  and column), each with its length; the main label shows the object's size. A click copies
  `left 12, right 40, top 8, bottom 8`. A side where the object touches the screen edge has
  no guide.
- `U` switches between physical pixels and **DIPs** (pixels at 100% scaling, as apps and CSS
  count them), using the scale of the monitor under the cursor: `120 × 32 px` becomes
  `96 × 25.6 dip @125%`. The choice is remembered (`screen_ruler.units = px | dip`).
- `P` **pins** the current measurement: a copy of its guides and labels stays on screen,
  always on top and click-through, after the ruler closes (press `P` again on other things
  to pin several). `Esc` with the mouse over a guide, or the ruler hotkey (while the ruler
  is closed), removes the guides; the next hotkey press opens the ruler again. While guides
  are pinned a low-level keyboard hook watches for that `Esc` (only over a guide is it
  swallowed); it goes away with the last guide.

### Crop And Lock details

Press the hotkey with the window you care about in front, then drag over the part to keep:
it becomes a small window of its own, always on top, showing that part **live** (a progress
bar, a chat, a video). The copy is a DWM thumbnail: the compositor draws it straight from
the original window, so no pixels are copied and RustToys does no work to keep it updated.
Resize the copy and the content scales with it; click it to bring the original to the
front. It closes by itself when the original window closes.

- **Opacity**: `Ctrl+wheel` over a copy makes it more or less see-through, in steps of 10%
  from 100% down to 30%; the same steps are in its **right-click menu**. New copies start at
  `crop_and_lock.opacity` (also in the Settings window).
- **Click-through**: `T` (with the copy active) or "Click-through" in the right-click menu
  lets clicks go to whatever is below the copy, so a see-through copy can sit over your
  work. A click-through window cannot be clicked back, so the way back is the **module
  hotkey** (or Crop And Lock in the tray menu): while any copy is click-through, it makes
  every copy clickable again instead of starting a new crop (a notification says so), and
  the next press crops as usual.

**Real window (reparent) mode.** A copy can only be looked at. To *use* the cropped part
(type in a chat box, press a button) press `Win+Alt+Shift+T`
(`crop_and_lock.reparent_hotkey`), or press `Tab` in the selector to switch between "live
copy" and "real window" (the hint says which one is on). After the drag, the window itself
moves into a small RustToys window, always on top, that shows only the selected part: it is
the real window, clicks and keys go straight to it. Close the small window (its `×`, or
`Alt+F4`) and the window goes back exactly as it was: parent, styles, position, size and
maximized state.

As in PowerToys, this works by making the window a *child* of the RustToys window
(`SetParent`, with an offset so only the selected part is inside), so:

- **The window always comes back**: when its RustToys window closes, when Crop And Lock is
  switched off, when RustToys exits, and even if RustToys crashes with a Rust panic. If the
  app closes its window, or takes it back itself, the RustToys window simply closes. The only
  case that cannot be covered is RustToys being **killed** (Task Manager) while a window is
  inside: Windows then destroys the window with it, and unsaved work in that window is lost.
- Some apps **misbehave** when they are not a top-level window: menus or pop-ups in odd
  places, a window that redraws badly or stops responding to some keys, browsers and
  Electron apps that resize themselves. That is why it is not the default: if an app looks
  wrong, close the crop and use the live copy.
- While a window is inside, RustToys and the app share their input queue: if one of them
  hangs, the other may stop reacting to input until it recovers.
- **Refused**, with a notification saying why: windows of apps running as administrator
  (Windows' UIPI does not let a normal program move them, unless RustToys runs elevated
  too), Store/UWP apps (drawn by a separate `ApplicationFrameHost` process), dialogs and tool
  windows owned by another window, windows that are not responding, and RustToys' own
  windows.
- Moving the crop to a monitor with another scale keeps its size in physical pixels: the
  window inside is no longer top-level, so Windows does not rescale it, and apps with a
  different DPI awareness may look blurry or too small while inside.

### Keyboard Manager details

Rules are separated by `;`. Edit them with **Edit rules…** in the module's options in the
Settings window (applied when you save) or in `config.ini` (applied after "Reload
settings"):

```ini
[keyboard_manager]
remap = CapsLock -> Esc; Ctrl+Q -> Alt+F4; RAlt -> RCtrl; ScrollLock -> None; F13 -> "Best regards,\nSamuele"; [code.exe, devenv] Ctrl+Shift+D -> Ctrl+D; [!game.exe] Win -> None
```

- A key mapped to a key is held down for as long as the original, so modifiers work too
  (`RAlt -> RCtrl`) and other modifiers combine with it (`Shift+CapsLock` sends `Shift+Esc`).
- A shortcut, or a key mapped to a shortcut, is sent as one press with exactly the target's
  modifiers: `Ctrl+Q -> Alt+F4` releases `Ctrl` for the moment, without opening menus.
- `-> None` disables a key. Generic modifiers (`Ctrl`) match both sides; `LCtrl`/`RCtrl`
  only one. Key names: letters, digits, `F1`-`F24`, `Num0`-`Num9`, arrows, `Home`, `End`,
  `PgUp`, `PgDn`, `Insert`, `Delete`, `Backspace`, `Tab`, `Enter`, `Space`, `Esc`, `CapsLock`,
  `NumLock`, `ScrollLock`, `Pause`, `PrintScreen`, `Apps`, media and volume keys.
- **Key to text**: a quoted target is typed as Unicode text, whatever the keyboard layout:
  `F13 -> "text"`, `Ctrl+Alt+M -> "name@example.com"`. Inside the quotes `\n` is Enter, `\t`
  Tab, `\"` a quote and `\\` a backslash; a `;` does not end the rule. Modifiers held for the
  shortcut are released while the text is typed and put back afterwards.
- **Per-app rules**: a list of executables in brackets before a rule limits it to those apps
  (`[code.exe, devenv] Ctrl+Q -> Alt+F4`); with `!` first it applies everywhere except there
  (`[!game.exe, steam.exe] Win -> None`). Names are case-insensitive and `.exe` may be left
  out. For the same key, rules for named apps win over `[!...]` rules, which win over rules
  without a list; otherwise the first written wins. Store apps (UWP) run inside
  `applicationframehost.exe`, which is the name they match.

**The rules editor** lists one rule per row: a checkbox (on/off), **From**, **To** and
**Apps** (`code.exe, devenv`, or `!game.exe` for everywhere else; empty for every app),
with up/down buttons to reorder (order matters among rules for the same apps) and a
delete button. The record button next to From and To captures a key or a shortcut by
pressing it: while it waits, the RustToys hotkeys and the Keyboard Manager's own hook are
off, so the key arrives as you press it (`CapsLock` is recorded as `CapsLock` even if a
rule maps it). A modifier pressed and released alone is recorded by itself: the left one
as the generic name (`Ctrl`, both sides), the right one as its own (`RCtrl`). Any click
or switching window cancels recording; keys Windows keeps for itself (`Win+L`) cannot be
recorded and are typed instead. A text target is typed in To with its quotes
(`"Best regards,\nSamuele"`). A rule switched off stays in the list, written with a `#`
in front (`remap = CapsLock -> Esc; # Ctrl+Q -> Alt+F4`), which the module skips; files
written by older versions read the same. Rows that repeat an earlier rule's key for the
same apps get a warning, since the first one wins.

Rules that cannot be read are reported in a notification with the reason
(`"Foo -> A" (unknown key or shortcut "Foo")`) and skipped. The keyboard hook runs on a
thread of its own, so a busy window can never delay typing, and exists only while the module
is on and has rules. With per-app rules the same thread keeps the name of the foreground app
in memory, refreshed by a WinEvent hook (`EVENT_SYSTEM_FOREGROUND`) when another window
comes to the front: a keystroke only compares strings, it never queries processes. Without
per-app rules that hook is not installed. Keys RustToys sends are marked, so rules never chain.

### Clipboard History details

While enabled, the module is told about every clipboard change by Windows
(`AddClipboardFormatListener`: no polling) and keeps the last 30 texts (`max_items`) and
5 images (`max_images`, `0` turns images off) **in memory**. Copying something that is
already in the list moves it to the top. Switching the module off forgets everything that
is not saved (see persistence below).

The hotkey opens the list next to the text caret (or the mouse, in apps without a Win32
caret): type to filter, `↑ ↓` to choose, `Enter` or a click pastes into the window that was
active, `Esc` clears the filter and then closes.

- **Pins.** `Ctrl+P` (or the pin icon at the right of the row under the mouse) pins or
  unpins an entry. Pinned entries sit at the top in their own group, are never evicted by
  `max_items`/`max_images`, and survive `Ctrl+Del`, which forgets every entry that is not
  pinned. `Del` forgets the selected entry; for a pinned one it asks first (press `Del`
  again to confirm, any other key keeps it).
- **Images.** Bitmaps copied as `CF_DIB`/`CF_DIBV5` are kept (up to 32 MB each) and shown
  with a thumbnail, scaled once with GDI's HALFTONE filter and cached. Pasting puts the
  image back as `CF_DIB`, plus `CF_DIBV5` when it was copied that way (keeps transparency).
  Filter with `image` or the size, e.g. `image 1920x1080`. Text wins when a copy has both.
- **Privacy.** Content that its source marks as private
  (`ExcludeClipboardContentFromMonitorProcessing`, `Clipboard Viewer Ignore`,
  `CanIncludeInClipboardHistory = 0`) is never recorded, text or image. On top of that,
  nothing is recorded from the programs listed in `exclude` (exe file names, separated by
  `;`, case-insensitive), identified as the process that owns the clipboard
  (`GetClipboardOwner`), or the foreground window when the content has no owner. The
  default list covers KeePass, KeePassXC, 1Password and Bitwarden; set `exclude =` to
  empty to turn it off.
- **Persistence** (off by default). With `persist = true`, pinned **texts** are saved to
  `%APPDATA%\RustToys\clipboard.bin` and come back when the module starts; with
  `persist_recent = true` the other texts are saved too. The file is encrypted with Windows
  DPAPI (`CryptProtectData`, current-user scope, with an application entropy value), so
  only your Windows account on this PC can read it and any change to it makes it
  unreadable; a file that cannot be read is ignored (one notification) and replaced at the
  next save. DPAPI protects the file from other users of the PC and from other machines
  (a copied file cannot be decrypted elsewhere), **not from programs running as you**: any
  program started by your account can ask Windows to decrypt it, as it could read the
  clipboard itself. Saving happens about 1.5 s after the last change (one-shot timer) and
  when the module stops. **Images are never written to disk.** Turning `persist` off in the
  Settings window deletes the file at once; set to `false` by hand in `config.ini`, the file
  goes the next time the module starts (Reload settings, or switching it off and on).
  Changing these options in the Settings window keeps the history in memory.

### Text Snippets details

Edit the snippets with **Edit snippets…** in the module's options in the Settings window
(the prefix has its own row there), or in `config.ini`. Each key of the `[text_snippets]`
section is an abbreviation (after the prefix) and its value the text it becomes:

```ini
[text_snippets]
enabled = true
prefix = ;
mail = name@example.com
sig = Best regards,\nSamuele
today = {date}
quote = «{clipboard}»
b = <b>{cursor}</b>
```

Typing `;mail` anywhere replaces it with the address. In texts, `\n` is a new line, `\t` a
tab and `\\` a backslash; `{date}` and `{time}` become today's date and the time in your
Windows format, `{clipboard}` the text in the clipboard. Abbreviations only expand at the
start of a word (`x;mail` does not), are lowercase (INI keys are), and a short one fires as
soon as it is typed, so `;m` would hide `;mail`. The text is typed as Unicode input, so it
works whatever the keyboard layout.

`{cursor}` marks where the caret ends up: after typing, the snippet presses `Left` once
per character after it (a line break, an accented letter or an emoji with a skin tone
count as one), so `b = <b>{cursor}</b>` leaves you typing between the tags. Editors that
indent new lines by themselves may land it a few characters off.

**Per-app snippets** go in a section named after the app's executable; they expand only
there, and in that app they win over a general snippet with the same abbreviation:

```ini
[text_snippets.code.exe]
log = console.log({cursor})
sig = // Samuele
```

The section flattens to keys like `code.exe.log` inside `[text_snippets]`, which is an
equivalent way to write it (and the form the Settings window writes back when it saves the
file). A key names an app when it contains `.exe.`, so ordinary abbreviations with dots
(`e.g`) stay general. With per-app snippets the hook thread keeps the name of the
foreground app in memory, refreshed by a WinEvent hook when another window comes to the
front (the same helper the Keyboard Manager uses): typing never queries processes.

**The snippets editor** lists one snippet per row: **Abbreviation** (without the prefix),
**App** (an executable such as `code.exe`; empty for every app) and a one-line preview of
the **Text**. The text of the selected snippet is edited in the box under the list with
real line breaks (`Enter`) and tabs (`Tab`); it is written back escaped (`\n`, `\t`,
`\\`), under a line listing the placeholders. Save rewrites the snippet keys of
`[text_snippets]` (a deleted snippet is removed, per-app ones are written as
`code.exe.log`), leaving `enabled`, `prefix` and every other section alone; like every
save from the Settings window, the file is rewritten in RustToys' own layout, so comments
in it do not survive. Rows are checked as you type: an empty or repeated abbreviation, one
with spaces, `=` or the prefix typed in, an app that is not an `.exe`, an empty text or an
abbreviation too long to be recognised are errors; an abbreviation hidden by a shorter
one that starts it (`;m` and `;mail`, also across a general and a per-app snippet), spaces
at the ends of the text (the file trims them) and capitals (saved in lowercase) get a
warning.

To recognise abbreviations the module keeps the last 40 characters typed, **in memory
only**, and forgets them on `Enter`, `Tab`, arrow keys, shortcuts and when another window
comes to the front. It is off by default; its keyboard hook runs only while it is on and
has snippets.

### Quick Accent details

Hold a letter and tap `Space`: a strip of accented letters appears above the text caret
(`è é ê ë ē ė ę ě` for `e`). Each `Space` moves to the next (`Shift+Space` or the arrow keys
move either way); releasing the letter types the chosen one in place of the letter. `Esc`
keeps the plain letter. `Shift` or `Caps Lock` give capitals (`É`).

`quick_accent.activation` chooses the key that opens the strip:

- `space` (default): as above; the arrows only move a strip that is already open.
- `left_right`: like PowerToys, `Right` opens the strip on the first choice and `Left` on
  the last, then both move; `Space` always types a normal space (and closes an open strip,
  keeping the plain letter).
- `both`: either key opens it.

The strip opens only once the letter has been held for `quick_accent.delay_ms` (250 ms),
so typing fast ("la casa") never triggers it: an activation key pressed sooner is typed
as usual. While the module is on, a held letter does not auto-repeat. Letters:
`a c d e g i l n o r s t u x y z`. Off by default.

`quick_accent.language` (`it`, `fr`, `de`, `es`, `pt` or `all`; default `it`) puts the
letters that language uses most first: `à` for `a` in Italian, `ä` in German, `ã` in
Portuguese. Some letters end with symbols: `e` → `€`, `o` → `° º`, `c` → `©`, `r` → `®`,
`t` → `™`, `x` → `×`.

Punctuation keys work the same way. They are recognised by the character they type on
the active keyboard layout, so on the Italian layout `?` is `Shift` + the `'` key and on
the US one `Shift` + `/`; hold `Shift` too while choosing (it does not go backwards then):

| Character typed | Offers | US key | Italian key |
|---|---|---|---|
| `-` | `– — − ‑` (en, em dash, minus, non-breaking hyphen) | `-` | `-` (next to right `Shift`) |
| `'` or `"` | `« » “ ” ‘ ’ „` | `'`, `Shift+'` | `'` (next to `0`), `Shift+2` |
| `4` or `$` | `€ £ ¥ ¢` | `4`, `Shift+4` | `4`, `Shift+4` |
| `.` | `… · •` | `.` | `.` |
| `?` / `!` | `¿` / `¡` | `Shift+/` / `Shift+1` | `Shift+'` / `Shift+1` |
| `/` | `÷` | `/` | `Shift+7` |
| `<` / `>` | `≤ ≥ ← →` | `Shift+,` / `Shift+.` | `<` / `Shift+<` |
| `=` | `≠ ≈ ±` | `=` | `Shift+0` |

Dead keys (the quotes of US International) type nothing until the next key, so they are
left alone.

### Mouse Jump details

The hotkey shows the whole desktop, every monitor outlined, in a picture half the size of
the current monitor and centred on the cursor. Click a spot and the cursor jumps there;
`Ctrl+click` also brings the window under that spot to the front. `Esc`, a right click or
clicking elsewhere closes it. Handy on big or multiple monitors.

The picture is live: videos keep playing and text keeps appearing in it. The desktop itself
(wallpaper and icons) cannot be shown live, because DWM thumbnails need a top-level source
window and the shell draws the wallpaper differently across Windows builds. So the picture
is a screenshot taken when the hotkey is pressed, with a DWM thumbnail of each visible
window (the 48 frontmost) laid over it at its scaled position, back to front. The
compositor keeps the thumbnails up to date without RustToys copying pixels or running a
timer, and all of them are unregistered when the picture closes. Windows that open or move
while it is shown are not followed, and a window's thumbnail can cover the monitor
outlines. `mouse_jump.live = false` shows the plain screenshot instead.

Hovering shows the title and icon of the window under the pointer in a small label next to
it (a dialog is named after its app window; nothing is shown over the bare desktop). The
window is found in the list taken when the picture opened, front to back, by its visible
frame: `WindowFromPoint` would only find the picture itself, which covers that spot.

### Zoom details

The hotkey magnifies the screen around the cursor (`zoom.level`, 2× by default); the mouse
wheel or `+`/`-` change the level between 1.25× and 8× in steps of `zoom.step` (0.5), and
`Esc` or the hotkey again restore the normal view. The next zoom starts at the last level
used. The view follows the mouse proportionally: the pointer stays where it really is on
the monitor, so every corner can be reached and clicks land where you see them. The
screen stays live (videos play, typing shows up) and the wheel zooms instead of scrolling.

Zooming uses the Windows full-screen magnifier (`MagSetFullscreenTransform`): the
compositor scales the screen, so RustToys draws nothing and has no window or timer; the
mouse and keyboard hooks exist only while zoomed. The transform covers the whole desktop,
so with several monitors all of them are magnified, aimed at the one under the cursor.
It cannot run while the Windows Magnifier is on, and pen and touch input are not remapped.

### Workspaces details

The hotkey opens a small list of the saved workspaces, each with its window count and apps.
`Enter` or a click restores the selected one. The first row, "Save current windows as…" (or
just typing), asks for a name and saves every app window on screen under it; a name already
in use is replaced. `Del` deletes a workspace after asking, `Esc` closes. `--run workspaces
"Coding"` restores one directly, for a Stream Deck button or a desktop shortcut.

Saving records every window you could `Alt+Tab` to (not tool windows, windows on other
virtual desktops or RustToys' own): the program, the title, the monitor, the position and
size, and whether it is maximized or minimized. A snapped window is saved as it looks.
Restoring then:

- reuses windows that are already open: same program, closest title, each window used once;
- starts the apps that are missing and waits for their new windows without polling: a
  WinEvent hook exists only while a restore waits, and gives up after
  `workspaces.launch_timeout` seconds (30) with a notification naming the apps that did not
  show up. Windows of started apps are checked once more a second later, in case the app
  moved them while starting;
- puts each window back where it was. If its monitor has moved or changed resolution, the
  window keeps its place relative to the monitor; if the monitor is gone, it goes to the
  primary one, inside the work area. A window moving to a monitor with another scale is
  placed twice, so the app's own DPI resize does not change its size.

Store and other packaged apps are saved by their AppUserModelID and started through
`shell:AppsFolder`, as the Launcher does. Limits: programs are started without command-line
arguments, so documents, folders and browser tabs are not reopened (apps that restore their
own session, such as browsers, still do); windows of programs running as administrator can
only be moved when RustToys runs as administrator too.

Workspaces are kept in `%APPDATA%\RustToys\workspaces.ini`, plain text that can be edited
by hand: one section per workspace, one line per window, front to back.

```ini
[Coding]
window = maximized | 0,0,1280,1392 | \\.\DISPLAY1@0,0,2560,1440 | C:\Program Files\Microsoft VS Code\Code.exe | main.rs - rusttoys - Visual Studio Code
window = normal | 1280,0,2560,1392 | \\.\DISPLAY1@0,0,2560,1440 | shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App | Windows PowerShell
```

The fields are the state (`normal`, `maximized`, `minimized`, `minimized_maximized`), the
rectangle of the restored window in physical screen pixels, the monitor's device name and
rectangle when saved, the app (an executable or `shell:AppsFolder\<AppUserModelID>`) and the
title, used only to choose between several open windows of the same app.

### Mouse Highlighter details

The hotkey switches highlighting on (a white blip under the cursor confirms it) and off.
While on, a low-level mouse hook draws a circle under every click that follows the mouse
while the button is held and fades out on release. The hook exists only while
highlighting is on. Radius, colours and opacity are set in the Settings window (or
`config.ini`).

`mouse_highlighter.spotlight` adds a spotlight that stays on the cursor the whole time
highlighting is on (click circles still show on top of it):

- `ring`: a soft halo in the left-click colour around the cursor. It is a small
  click-through layered window whose picture is drawn once per monitor scale; following
  the mouse only moves it.
- `dim`: the desktop is darkened except a circle around the cursor, like Find My Mouse but
  persistent. One click-through layered window covers the virtual screen (about 4 bytes
  per desktop pixel while on); each move redraws and hands to the compositor only the
  squares around the old and the new hole.

Moves reported by the hook are coalesced into a single posted message, so a burst of
events costs one redraw; there is no timer, and nothing runs while the mouse is still.
`spotlight_radius` (pixels at 100%) and `spotlight_opacity` (percent: the halo, or how dark
the screen gets) tune it.

### File Locksmith details

While enabled, the module adds a per-user entry (HKCU, no admin rights) to the context
menu of files and folders; disabling it removes the entry. On Windows 11 it sits under
"Show more options". The lookup uses the Restart Manager (the API installers use for
"close these apps") on the file, or on every file inside a folder (up to 20,000), plus the
programs started from inside the folder. "End" ends a process after checking its PID
was not reused; processes of other users or elevated ones need RustToys run as
administrator. Selecting several items in Explorer gathers them in one window.

### Image Resizer details

While enabled, the module adds "Resize pictures" to the context menu of every file
Windows considers an image (per-user, no admin rights; on Windows 11 under "Show more
options"). Selecting several pictures gathers them in one window, where you pick a size:

- **Small** 854×480, **Medium** 1366×768, **Large** 1920×1080, **Phone** 320×568, **Half** 50%.
  Presets are editable in the Settings window or `config.ini`.
- **Custom**: type a width, a height or both, or a percent (typing in one clears the
  other). With one side only, the other follows the aspect ratio; with both, the picture
  fits inside that box as typed (unlike presets, a custom box does not turn for portrait
  pictures). Digits typed anywhere in the window go to the custom width; `Tab` moves
  between the fields. Copies are named after the size: `photo (800x600).jpg`,
  `photo (800w).jpg`, `photo (600h).jpg`, `photo (50%).jpg`.
- Pictures keep their aspect ratio and presets their orientation (a portrait photo fits
  768×1366 for "Medium"); smaller pictures are not enlarged unless you ask. A percent is
  applied as typed (above 100% enlarges).
- **Format**: *Same* (the original's), *JPEG*, *PNG*, *BMP*, and *WebP* when a WebP encoder
  is installed (Windows ships a WebP decoder, not always an encoder: the window lists WebP
  only if WIC enumerates one). JPEG uses `jpeg_quality` (1-100, default 90), also passed to
  a WebP encoder. Transparent areas become white in formats without transparency.
- The copy goes next to the original as `photo (Medium).jpg`, or replaces the original when
  it keeps the original's format (a converted copy is always a new file).

Resizing uses WIC (the Windows Imaging Component) on a worker thread, with high-quality
cubic scaling. With *Same*, JPEG, PNG, BMP, GIF and TIFF (and WebP with an encoder) keep
their format and metadata (EXIF, orientation, colour profile); formats Windows can read but
not write (HEIC, RAW…) become JPEG. **Animated GIFs** that stay GIFs keep every frame, the
frame delays and the loop count: frames are first composed on the full picture (offsets,
transparency, disposal), then each one is scaled the same way and written as a full frame
with a palette of its own. Animated GIFs converted to another format, and multi-page TIFFs,
keep their first frame only.

### New+ details

While enabled, the module adds "New from template" to the context menu of folders and of
the empty area of a folder window (per-user, under
`HKCU\Software\Classes\Directory\shell` and `Directory\Background\shell`, no admin rights;
on Windows 11 under "Show more options"); disabling it removes both entries. The tray
entry opens the templates folder.

- **Templates** are the files and folders inside `new_plus.templates` (default
  `%APPDATA%\RustToys\Templates`; environment variables work). When the folder does not
  exist yet it is created with a few examples: `Notes.txt`, `README.md`,
  `Meeting {date}.md` and a `Project` folder with `src\` and `.gitignore`. Hidden and system
  items, Office lock files (`~$…`) and links are not listed.
- The entry opens a small picker at the cursor: folders first, then files, in natural
  order ("2" before "10"), each with its shell icon and folders tagged **folder**. Typing
  filters (names starting with the text first), arrows and `PgUp`/`PgDn` move, `Enter` or
  a click creates, `Esc` or clicking elsewhere closes, `Ctrl+O` opens the templates folder.
- The copy goes into the folder under a free name, numbered like Explorer does
  (`Notes.txt` → `Notes (2).txt`, `Project` → `Project (2)`); folders are copied with
  everything inside (links and junctions are skipped). Copies are new files with the
  current time; read-only and other attributes are not carried over. Then Explorer selects
  the new item with its name ready to edit, as after its own "New" (on a folder that is not
  open, a window opens on it).
- `{date}` (`2026-12-25`), `{time}` (`14-30` in names) and `{user}` are replaced in names,
  also inside copied folders. With `new_plus.replace_in_files = true` they are replaced
  inside text files under 1 MB as well (`{time}` as `14:30`): UTF-8 with or without BOM,
  UTF-16 with BOM; the encoding is kept and anything else is copied byte for byte.
- Copying runs on a worker thread, so a big template folder never freezes anything; an
  error comes as a notification and whatever was half-created is removed.

Why a picker and not a submenu with one entry per template: a static cascading menu needs
a registry key per template, rebuilt whenever the folder changes (so the folder would have
to be watched all the time), and a dynamic one needs a shell extension DLL loaded into
every Explorer process. One fixed entry never goes stale and costs nothing while idle.

### Peek details

Select a file (or folder) in File Explorer or on the desktop and press `Ctrl+Space`: a
window opens with a preview, its title showing the name, size and date modified. The
window is resizable and remembers its size (`peek.width` / `peek.height`, in pixels at 100%
scaling); it follows the theme and the monitor's scaling.

- `←` `→` (or `↑` `↓`) show the previous or next item of the same folder, folders first,
  then files, in natural order (`file2` before `file10`), hidden and system files skipped.
- `Space`, `Esc` or the hotkey again close it; `Enter` opens the file with its default app.
  `PgUp` `PgDn` `Home` `End` and the mouse wheel scroll text.
- **Pictures** (JPEG, PNG, GIF, BMP, TIFF, ICO, and WebP, HEIC or AVIF when their Windows
  codecs are installed) are decoded with WIC on a worker thread, upright according to their
  EXIF orientation, shrunk to the monitor's size and fitted to the window (never enlarged).
  Icons show their largest size, GIFs their first frame.
- **Text and code** (by extension, or any file without a preview handler that looks like
  text) are shown in a monospace font with line numbers: UTF-8, UTF-16 (with or without a
  byte order mark) or the ANSI code page, up to 512 KB. The bottom bar shows the encoding
  and the number of lines.
- **Everything else** (PDF, Word, Excel, PowerPoint, videos, fonts…) is shown by the
  **preview handler** registered for its type, the same component Explorer's preview pane
  uses. It runs out of process (in `prevhost.exe` or the handler's own server), so a
  misbehaving handler cannot take RustToys down, and it is unloaded as soon as you move to
  another file or close the window. Keys stay with Peek until you click into the preview;
  inside it, handlers that cooperate pass `Esc`, `←`, `→` and `Enter` back to Peek.
- Files without a handler, and folders, show their thumbnail or large icon with the type,
  size and date; folders count their files, subfolders and total size in the background
  (up to 200,000 entries).

`Ctrl+Space` stays free for every other program (input methods, editors' autocompletion):
the module registers it only while File Explorer or the desktop is the foreground window,
following the foreground through a WinEvent hook (`EVENT_SYSTEM_FOREGROUND`), the only
thing it holds while enabled. If another program holds the combination while Explorer is
in front, a notification says so once. Explorer's own `Ctrl+Space` (select or deselect the
focused item) gives way to Peek while the module is on. Workers, pictures and handlers exist only while
the window is open. `--run peek "C:\file.pdf"` previews a given file.

### Power Menu details

The hotkey opens a small menu in the middle of the monitor you are working on. Each action
has a letter: `L` Lock, `O` Screen off, `S` Sleep, `H` Hibernate, `I` Sign out, `R` Restart,
`U` Shut down (the Win+X letters where Windows has one); `↑ ↓` and `Enter` or a click work
too. Sign out, restart and shut down ask first: the row turns red and runs only when you
press its letter or `Enter` again; `Esc` cancels the question, a second `Esc` closes the
menu, as does clicking elsewhere. Holding a key never confirms (auto-repeat is ignored).

- Actions run once every key is released, so the release of `Enter` cannot wake the screen
  that was just turned off.
- Sleep and Hibernate use `SetSuspendState`; Hibernate is listed only when it is turned on
  (`powercfg /hibernate on`). On Modern Standby PCs, which have no classic sleep, Sleep
  turns the screen off, which is how they go to standby.
- Sign out, restart and shut down use `ExitWindowsEx` without forcing: apps with unsaved
  work can still ask to save it. Shut down is a full shutdown, not Fast Startup's.

### Shortcut Guide details

Hold the Windows key alone for `shortcut_guide.delay_ms` (900 ms) and an overlay appears on
the monitor of the active window: the screen dims and a panel shows cards of shortcuts in
columns, with keys drawn as keycaps.

- **RustToys**: every enabled module that has a hotkey, with its icon and the hotkey it
  has *now* in `config.ini` (a hotkey taken by another program is shown in red as "not
  active"), plus how to use the modules that have no hotkey of their own or a second one,
  as they are configured: Quick Accent (with its activation key), Text Snippets (with your
  prefix), Window Layouts, the Launcher prefixes (`/` files, `?` web, `>` command, `<`
  windows) and Crop And Lock's real-window hotkey, each only when the module is on. These
  options are read when the guide is switched on (or reloaded).
- **Windows**: Start, Explorer, Search, Run, Settings, `Win+X`, quick settings,
  notifications, lock, Task Manager; `Alt+Tab`, task view, show desktop, `Win+1…9`,
  maximize, minimize, snap, snap layouts, move to the other monitor; virtual desktops;
  clipboard history, emoji, screenshots, voice typing, input language.

Releasing `Win`, pressing any other key or clicking hides it. Keys are never swallowed:
`Win+E` pressed while the guide is up opens Explorer as usual. When releasing `Win` is what
closes the guide, a dummy key is sent before the release so the Start menu does not open
too. A quick tap of `Win` still opens Start, and `Win+<key>` shortcuts typed at any speed
never show the guide. The columns are balanced and the content shrinks (down to about half
size) when it does not fit, so it reads on small and high-DPI screens alike.

`--run shortcut_guide` or the tray entry show it until a key or a click.

It is **on by default**: while on, the module has one idle thread with a low-level keyboard
hook that looks at the Windows keys only (a couple of comparisons per key event, everything
else passes straight through) and a hidden window; the delay timer exists only while `Win`
is held, and the overlay's picture is drawn once when it opens and not kept. Switch it off
in the Settings window if you would rather not have the hook.

### Hosts File Editor details

Opens from the tray menu (or `--run hosts_editor`) and lists the entries of
`%SystemRoot%\System32\drivers\etc\hosts`: the checkbox switches an entry on and off (off
means the line is commented out, `# 127.0.0.1 example.local`), the pencil edits address,
host names and comment, the bin deletes. "Add entry" appends one at the end of the file.
Type in the box to filter by address, host name or comment; `↑ ↓` select, `Enter` edits,
`Ctrl+N` adds, `Ctrl+S` saves, `Esc` cancels an edit, clears the filter, then closes.

- Nothing is written until **Save**; **Revert** reloads the file. The title shows unsaved
  changes, and closing with some asks first. If another program changed the file since it
  was opened, Save warns once before overwriting it.
- Warnings (they never block saving): an address that is not IPv4 or IPv6, an invalid
  host name, a name mapped by two enabled entries of the same family (`127.0.0.1` and `::1`
  for the same name is fine), more than 9 names on one line.
- Everything the editor does not touch stays **byte for byte**: comments, blank lines,
  order, tabs and alignment, CRLF or LF line endings, a UTF-8 BOM, a missing final newline,
  lines it does not understand. Switching an entry on or off only removes or adds the `#`.
  A commented line counts as an entry only when it reads as one (a valid address followed
  by valid names); the examples of the stock Windows file (`rhino.acme.com`, `x.acme.com`
  and the two commented `localhost` lines) are documentation and stay comments.
- Reading needs no rights. Saving first copies the current file to `hosts.rusttoys.bak`
  next to it. If RustToys runs as administrator it writes directly; otherwise it writes the
  new content to a temp file and starts `rusttoys.exe --hosts-save <file>` elevated (one UAC
  prompt): that helper checks the file, makes the backup, replaces `hosts` and exits. The
  rest of RustToys never runs elevated. Windows picks up the change by itself.

### Environment Variables details

Opens from the tray menu (or `--run env_vars`) with two tabs: **User** (`HKCU\Environment`)
and **System** (`HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`). Each
row shows the name and the value; a value that refers to others (`%USERPROFILE%\bin`) is
stored as `REG_EXPAND_SZ`, marked `expand`, and its expansion is shown in grey below it.
Type in the box to filter by name or value; `↑ ↓` select, `Enter` or a double click edits,
`Ctrl+N` adds, `Ctrl+Tab` switches tab, `Ctrl+S` saves, `Esc` cancels an edit, clears the
filter, then closes.

- **Types are kept**: editing a value never changes `REG_SZ` into `REG_EXPAND_SZ` or back
  unless you tick or untick "Expand %references%". A new variable whose value contains a
  `%NAME%` reference starts as expandable. Values of other registry types are left alone.
- **Lists**: `Path`, `PATHEXT`, `PSModulePath`, and any value of `;`-separated entries that
  all look like folders, open in a list editor: one entry per row, in search order, with
  Add, Remove, Move up/down (`Ctrl+↑ ↓`) and an edit box for the selected entry. Entries
  whose folder does not exist (after expanding `%VAR%`) are shown in amber as `missing`;
  repeats (ignoring case, quotes and a trailing `\`) are marked `duplicate`. "Remove
  duplicates" keeps the first of each, "Remove missing" and "Remove empty" do what they
  say; nothing is dropped otherwise, and untouched entries keep their exact spelling
  (quoted entries containing `;` included). Network paths are not checked. "Edit as text"
  and "Edit as list" switch between the two views without changing the value.
- **Secret values are hidden** (option `env_vars.mask_secrets`, on by default): a variable
  whose name looks secret shows `•••••••• (46 chars)` instead of its value, and is tagged
  `secret`. The name is split into words (`GITHUB_TOKEN`, `githubToken` and `GitHub-Token`
  all give `GITHUB` + `TOKEN`); it is secret if a word is `TOKEN`, `SECRET`, `PASSWORD`,
  `PASSWD`, `PASS`, `PWD`, `PASSPHRASE`, `CREDENTIAL(S)`, `AUTH`, `AUTHORIZATION`, `BEARER`,
  `APIKEY`, `PAT`, `COOKIE`, `WEBHOOK` or `DSN` (or ends in `TOKEN`, `PASSWORD`, `SECRET`,
  as in `PGPASSWORD`), if it has `API KEY`, `ACCESS KEY`, `PRIVATE KEY`, `CLIENT SECRET` or
  `CONNECTION STRING`, or if it ends in `KEY`. Words count only whole, so `KEYBOARD_LAYOUT`,
  `HOTKEY`, `GIT_AUTHOR_NAME` and `GIT_ASKPASS` stay visible; so do names that describe a
  secret rather than hold it (`TOKEN_URL`, `PASSWORD_FILE`, `SSH_AUTH_SOCK`,
  `AWS_ACCESS_KEY_ID`, `GIT_CREDENTIAL_HELPER`), `PUBLIC_KEY`, and `PWD` / `OLDPWD` (the
  working directory of Unix shells). Whatever the name, a value that is plainly a
  credential is hidden too: a token with a well-known prefix (`ghp_`, `github_pat_`,
  `glpat-`, `sk-`, `sk_live_`, `xoxb-`, `hf_`, `npm_`, `AIza`, `AKIA`...), a JWT
  (`eyJ….….…`), a Telegram bot token (`123456:ABC…`), a PEM private key or a URL with a
  password (`postgres://user:pw@host`). The eye on a row shows that value until the window
  closes (click again to hide it); **Show secrets** in the list header, off every time the
  window opens, shows them all. The filter matches hidden values only once they are shown
  (names always match). Editing a hidden value keeps it as dots, with an eye next to the
  field; "Edit as list" waits until it is shown.
- **Warnings** (they never block saving): a value longer than 32,767 characters, which
  Windows will not pass to programs, and a `Path` longer than 2,047, which some older
  programs cut short.
- Nothing is written until **Save**; **Revert** reloads both tabs. Unsaved changes show in
  the title, the header and the tab (`User •`), changed rows have a dot, and closing with
  changes asks first. If another program changed the variables since they were read, Save
  warns once before writing.
- Saving writes **only what changed** (new, changed and deleted variables; a rename is a
  delete and a set). User variables are written directly. System variables need admin
  rights: if RustToys is not elevated, the changes go to a temp file and
  `rusttoys.exe --env-save <file>` runs elevated (one UAC prompt), checks the file and
  applies just those changes. The rest of RustToys never runs elevated. Then
  `WM_SETTINGCHANGE` "Environment" is broadcast, so Explorer and programs started from now
  on get the new values (programs already running keep theirs).

### Registry Preview details

While enabled, the module adds "Preview" to the context menu of `.reg` files (per-user,
under `HKCU\Software\Classes\SystemFileAssociations\.reg\shell`, no admin rights; on
Windows 11 under "Show more options"); disabling it removes the entry. The tray entry opens
a file picker, and `--run registry_preview "C:\file.reg"` opens a file directly.

- Reads both dialects: "Windows Registry Editor Version 5.00" (regedit's UTF-16 export) and
  "REGEDIT4" (ANSI, in the system code page). Keys `[HKEY_...\path]` and deletions
  `[-HKEY_...]`, values `"name"="text"` (with `\\` and `\"` escapes), `@=` for the default
  value, `dword:`, `hex:`, `hex(0)`…`hex(b)` (`hex(2)` REG_EXPAND_SZ, `hex(7)` REG_MULTI_SZ,
  `hex(b)` REG_QWORD…), value deletions `"name"=-`, `\` line continuations, `;` comments,
  and the root abbreviations HKLM, HKCU, HKCR, HKU, HKCC. Lines it cannot read are listed
  under **Problems** with their line number and left out; the rest is still shown.
- The left pane is the tree of keys in the file (a parent that only leads to one key is
  folded into it), each tagged **new**, **changes**, **same**, **delete**, **replace**
  (deleted then created again) or **absent** (to delete, but not there). The right pane
  shows the values of the selected key: **New**, **Changed** (current → after import),
  **Same**, **Delete** (exists and will be removed) or **Already absent**, with readable
  data: strings in quotes, numbers in hex and decimal, lists one item per line, binary as a
  hex dump. A deleted key shows how many subkeys and values it holds now.
- The comparison follows the file's order like an import does: a later value replaces an
  earlier one, `[-key]` also wipes whatever the file set below it, and a key created after
  a deletion starts empty. Strings compare as text (with or without the final NUL), lists
  as lists, everything else byte for byte. **Only changes** hides keys and values that stay
  the same. The summary bar counts "N keys, M values: X new, Y changed, Z deleted" (new and
  deleted include keys).
- The registry is only read (`KEY_READ`, 64-bit view), on a worker thread, as is the file.
  **Import** asks first, with the counts, then runs `reg.exe import`: as administrator (one
  UAC prompt) when the file writes outside HKEY_CURRENT_USER, as you otherwise. The
  comparison is refreshed afterwards, so it shows what actually changed. **Open in Regedit**
  points Regedit at the selected key (or its closest existing parent) through its `LastKey`
  setting and opens a new Regedit window. `F5` refreshes, `Ctrl+O` opens another file.

### Paste As Plain Text details

The hotkey rewrites the clipboard as plain text (dropping HTML, RTF and images) and sends
`Ctrl+V` once the hotkey's modifiers are released, so the target app sees a clean paste.

## Automation

`rusttoys.exe --run <module> [argument]` activates a module in the running instance, as
its hotkey would: handy for Stream Deck buttons, AutoHotkey, desktop shortcuts. Module ids:
`launcher`, `window_walker`, `always_on_top`, `window_layouts`, `color_picker`,
`text_extractor`, `screen_ruler`, `crop_and_lock`, `plain_paste`, `clipboard_history`,
`text_snippets`, `quick_accent`, `find_my_mouse`, `mouse_highlighter`, `mouse_jump`, `zoom`,
`keyboard_manager`, `power_menu`, `shortcut_guide` (shows the guide until a key or click),
`hosts_editor`, `env_vars`, `file_locksmith`, `image_resizer`, `registry_preview` and `peek`
(these four take a path: `--run image_resizer "C:\photo.jpg"`; without one, Registry
Preview asks for a file and `peek` previews the selection of the front File Explorer
window), `new_plus` (with a folder it opens the New+ picker there: `--run new_plus
"C:\folder"`; without, it opens the templates folder) and `workspaces` (with a name it
restores that workspace: `--run workspaces "Coding"`; without, it opens the list).
`--run about` opens the About window.

## Design

- **Rust + raw Win32** through the `windows` crate (plus WinRT for OCR and WIC for images).
  UI drawn with GDI into off-screen bitmaps, repainted only on input: no animation loops,
  and the few short timers (a fade, a paste) exist only while they run.
- **One host process** (`src/main.rs`) owns a hidden window that receives global hotkeys,
  tray events and single-instance requests (`WM_COPYDATA` for `--run`).
- **Modules** (`src/modules/`) implement one trait and **hold resources only while
  enabled or in use**: the Always On Top WinEvent hook exists only while a window is pinned,
  the Color Picker's low-level hooks only while picking, the Mouse Highlighter's only while
  highlighting, the Keyboard Manager's only while it has rules, the Text Extractor's,
  Screen Ruler's and Mouse Jump's screenshots (and Mouse Jump's window thumbnails) only
  while open. A disabled module costs a few bytes.
- **Keyboard hooks** (`src/keys.rs`): Keyboard Manager, Quick Accent, Text Snippets and
  Shortcut Guide each run their low-level hook on a thread of their own, so a busy window
  never delays typing. Every key RustToys sends is tagged and ignored by all of them: one
  module's output is never another's input.
- **Theme** (`src/theme.rs`): one palette (`Theme`: `bg`, `card`, `card_border`, `chip`,
  `chip_hover`, `text`, `subtle`, `accent`, `accent_text`, `danger`, `danger_text`,
  `selected`, `line`, `border`) in a dark and a light variant. The light/dark choice comes
  from `AppsUseLightTheme` (or `general.theme`), the accent from the shades Windows computes
  (`Explorer\Accent\AccentPalette`, falling back to `DWM\AccentColor` and
  `DwmGetColorizationColor`), lightened or darkened if needed to stay readable on the
  background (WCAG 4.5:1), with black or white text on it, whichever contrasts more. UIs call
  `ui::theme()` at the start of each paint (a copy from a static: no registry access) and
  read `t.bg`, `t.text`...; windows with a frame call `ui::apply_window_theme(hwnd)` once
  after creation (`DWMWA_USE_IMMERSIVE_DARK_MODE` and the caption colour). The host
  refreshes the palette on `WM_SETTINGCHANGE` "ImmersiveColorSet" and
  `WM_DWMCOLORIZATIONCOLORCHANGED`, then re-applies the frame and repaints every open
  RustToys window. Functional colours (Mouse Highlighter circles, Color Picker samples, Find
  My Mouse dimming) stay as they are. There are no fixed palette constants: every UI colour
  comes from `let t = ui::theme();`.
- **Settings** live in `%APPDATA%\RustToys\config.ini` (plain INI written by the Settings
  window, also editable by hand + "Reload settings" in the tray menu); launcher usage
  counts in `usage.tsv` next to it.
- **Crash log** (`src/crash.rs`): `%APPDATA%\RustToys\crash.log`, written only when
  RustToys crashes (`general.crash_log = true` by default; `false` turns it off). A panic
  hook covers Rust panics (the release build aborts on panic, the hook runs first) and
  `SetUnhandledExceptionFilter` covers Windows exceptions nobody handles, such as an access
  violation inside an FFI call or a stack overflow. Each entry has the local time, version
  and build date, Windows build (`CurrentBuild.UBR` and `DisplayVersion` from the registry),
  thread, the panic message and source location or the exception code, address and faulting
  access, and up to 48 stack frames as `module+offset` (`RtlCaptureStackBackTrace`). The
  exception path allocates nothing: paths and the Windows version are prepared at start-up,
  the entry is formatted into a stack buffer and written with `WriteFile`. Before the log
  would pass 256 KB it is moved to `crash.old.log`. On the next start, an entry not seen yet
  (`general.crash_seen` keeps the time stamp of the last one) brings a notification.
  The release build stays `strip = true`: the frames are not symbolised in the log, but the
  code layout does not depend on stripping, so building the same commit with
  `CARGO_PROFILE_RELEASE_STRIP=none` and running `addr2line -f -C -e rusttoys.exe <address>`
  (address = `0x140000000` + offset) names them. Keeping symbols would cost size for little
  gain: measured on 0.6, the exe is 1.03 MB stripped, 1.30 MB with `strip = "debuginfo"`
  (+26%, function names only) and 3.0 MB unstripped.
- **About** (`src/about.rs`, `src/heap.rs`): the global allocator is `std::alloc::System`
  wrapped with three relaxed atomic counters (live bytes, peak, allocation count): one
  `lock xadd` per allocation and per free, a few nanoseconds next to `HeapAlloc` itself, no
  per-block overhead. It counts only Rust allocations; GDI bitmaps, COM/WIC/OCR buffers,
  icons, DLLs and stacks are in the private bytes only. `build.rs` sets the build date
  (`SOURCE_DATE_EPOCH` overrides it).

#### Memory per module

All modules run in one process and share one heap, so exact memory per module is not
measured. Attributing every allocation would need a "current module" tag around each entry
point, but most module code is called by Windows directly (window procedures, hook
callbacks, worker threads), not through the host, and memory allocated in one callback is
often freed in another, so the tags would be both costly and wrong. Instead the host
measures each module around `Module::enable`: the change in Rust heap, GDI and USER objects
and kernel handles is what the module kept when it was switched on, and the About window
lists it. What a module allocates later (opening its window, a hook while in use) shows
only in the process totals.

```
src/
  main.rs            host: tray, hotkeys, module registry, --run
  settings.rs        Settings window, with the module options editor
  settings_editors.rs editor windows for Keyboard Manager rules and Text Snippets
  options.rs         option specs: validation, clamping, stepping, formatting
  about.rs           About window: version, process figures, per-module measurements
  crash.rs           crash log: panic hook and unhandled-exception filter
  heap.rs            counting global allocator
  config.rs          INI load/save
  hotkey.rs          "Win+Ctrl+T" <-> RegisterHotKey
  keys.rs            keyboard hook threads, sending keys and text
  ui.rs              shared GDI drawing helpers
  theme.rs           light/dark palette, accent colour, window frames
  tray.rs, autostart.rs, util.rs
  modules/
    mod.rs           Module trait + list
    launcher/        app index, open windows, matcher, calculator, units, web search,
                     files.rs: Windows Search index (OLE DB worker), UI
    window_walker.rs Alt+Tab with search, on the launcher's window list
    hosts_editor/    window and elevated save; parse.rs: lossless hosts parser
    env_vars/        window; store.rs: registry and --env-save; model.rs: lists, diff;
                     secrets.rs: which names and values are hidden
    registry_preview/ window and import; parse.rs: .reg parser; diff.rs: plan, comparison,
                     key tree; live.rs: read-only registry access
    window_layouts/  zone geometry, drag tracking and snapping, zones overlay, layout chooser
    clipboard_history/ dib.rs images, owner.rs per-app exclusions, store.rs DPAPI file
    always_on_top.rs color_picker.rs text_extractor.rs screen_ruler.rs
    crop_and_lock.rs plain_paste.rs clipboard_history.rs text_snippets.rs
    quick_accent.rs find_my_mouse.rs mouse_highlighter.rs mouse_jump.rs
    keyboard_manager.rs file_locksmith.rs image_resizer.rs power_menu.rs awake.rs zoom.rs
    workspaces.rs    save and restore window layouts (workspaces.ini)
    shortcut_guide.rs hold Win: overlay of RustToys and Windows shortcuts
    new_plus.rs      "New from template": templates folder, picker, collision-safe copy
    peek/            Explorer selection and preview handlers (shell.rs), workers (load.rs),
                     viewer window, formats.rs: file kinds, text decoding, natural sort
    crop_and_lock/   reparent.rs: real-window crops (SetParent into a host, restoring)
```

### Adding a module

Implement `modules::Module` (id, name, description, glyph, optional default hotkey,
`enable`/`disable`/`activate`) and add it to `modules::all()`. The host handles config,
hotkey registration, the tray entry and the Settings card. A hotkey that should only work
in some places returns `true` from `owns_hotkey`: the host then passes the combination to
`set_own_hotkey` (or `None` to release it) and the module registers it itself, as Peek
does while File Explorer is in front.

Options: write their defaults in `default_options` (`cfg.set_default("my_module.size", 8)`)
and read them in `enable`, as before. To make them editable in the Settings window, also
list them in `options()` (`src/options.rs`: `Bool`, `Int`, `Float`, `Choice`, `Color`,
`Text`, and `Button`, which opens an editor window from `src/settings_editors.rs`):

```rust
fn options(&self) -> &'static [crate::modules::OptionSpec] {
    use crate::modules::OptionSpec as O;
    const OPTIONS: &[O] = &[
        O::int("size", "Size", "In pixels at 100%", 1, 100, 1),
        O::choice("mode", "Mode", "What happens", &[("fast", "Fast"), ("safe", "Safe")]),
    ];
    OPTIONS
}
```

Keys are relative to the module's section. A changed option is saved and applied with
`reconfigure`, which by default disables and re-enables the module; override it when that
would lose state (the Color Picker only updates its format, keeping its history). A test
checks that every declared option has a default its editor accepts unchanged.

## Configuration

Comments go on lines of their own (`;` or `#` first): anything after `=` is the value.

```ini
[general]
; system (follow Windows), light or dark
theme = system
; write %APPDATA%\RustToys\crash.log if RustToys crashes
crash_log = true
; written by RustToys: time stamp of the last crash.log entry already notified
crash_seen = 2026-12-25 09:05:01.007

[launcher]
enabled = true
hotkey = Alt+Space
max_rows = 8
; {query} becomes the encoded search, for example https://www.google.com/search?q={query}
search_url = https://duckduckgo.com/?q={query}

[window_walker]
hotkey = Win+Ctrl+W
max_rows = 8

[window_layouts]
hotkey = Win+Ctrl+Alt+Z
; two_columns, three_columns, two_rows, grid, priority_grid or custom
default_layout = priority_grid
; pixels at 100% scaling, around and between zones
spacing = 8
custom = cols 30 40 30
; Win+Ctrl+Alt+Left/Right
move_hotkeys = true
; written by the layout chooser, one per monitor
layout_gsm5b7f_uid4352 = three_columns

[color_picker]
; hex, rgb, css, hsl or hsv
format = hex

[text_extractor]
; auto (Windows profile languages) or a language tag such as it-IT, en-US
language = auto
; keep (line by line) or join (paragraphs, words split by a hyphen rejoined)
lines = keep

[clipboard_history]
max_items = 30
; 0 turns images off; images over 32 MB are skipped
max_images = 5
; programs whose copies are never recorded (exe names, case-insensitive)
exclude = KeePass.exe; KeePassXC.exe; 1Password.exe; Bitwarden.exe
; save pinned texts, DPAPI-encrypted, in %APPDATA%\RustToys\clipboard.bin (never images)
persist = false
; with persist, also save the texts that are not pinned
persist_recent = false

[mouse_highlighter]
radius = 22
left_color = #FFD60A
right_color = #3BA0FF
; percent
opacity = 60
; off, ring or dim: a spotlight on the cursor while highlighting is on
spotlight = off
; pixels at 100% scaling (20-400)
spotlight_radius = 80
; percent (10-90): the ring, or how dark the screen gets
spotlight_opacity = 45

[mouse_jump]
; live window thumbnails over the screenshot (false: the screenshot only)
live = true

[screen_ruler]
; 0-255, how different a colour must be to count as an edge
tolerance = 30
; px (physical pixels) or dip (pixels at 100% scaling); U switches while measuring
units = px

[crop_and_lock]
hotkey = Win+Alt+T
; percent (30-100) of new live copies; Ctrl+wheel on a copy changes it
opacity = 100
; crops the real, usable window instead of a copy (empty: off; Tab in the selector also works)
reparent_hotkey = Win+Alt+Shift+T

[quick_accent]
delay_ms = 250
; it, fr, de, es, pt or all: which accented letters come first
language = it
; space, left_right (the arrows open the strip, Space types a space) or both
activation = space

[keyboard_manager]
; [apps] From -> To; To is a key, a shortcut, None or a "quoted text"; # = switched off
remap = CapsLock -> Esc; Ctrl+Q -> Alt+F4; [code.exe] F13 -> "TODO: "

[zoom]
; starting magnification, 1.25-8
level = 2.0
; change per wheel notch or +/- press
step = 0.5

[image_resizer]
presets = Small 854x480; Medium 1366x768; Large 1920x1080; Phone 320x568; Half 50%
; 1-100, for JPEG (and WebP) copies
jpeg_quality = 90

[new_plus]
; files and folders in here are the templates (environment variables allowed)
templates = %APPDATA%\RustToys\Templates
; also replace {date} {time} {user} inside text files under 1 MB, not only in names
replace_in_files = false

[env_vars]
; show values of variables such as API_KEY or GITHUB_TOKEN as dots until revealed
mask_secrets = true

[peek]
; only registered while File Explorer or the desktop is in front
hotkey = Ctrl+Space
; window size, pixels at 100% scaling (remembered when you resize it)
width = 960
height = 640

[power_menu]
enabled = true
hotkey = Win+Ctrl+Alt+P

[workspaces]
; seconds a restore waits for the windows of the apps it starts (5-300)
launch_timeout = 30

[awake]
keep_display = false

[shortcut_guide]
enabled = true
; how long Win must be held alone before the guide shows (200-5000)
delay_ms = 900
```

If PowerToys is running it holds `Alt+Space`, `Win+Shift+C` and `Win+Shift+T`; either
close it or pick other combinations in the Settings window.

## Download

Prebuilt `rusttoys.exe` (Windows x64) is on the
[GitHub Releases](https://github.com/samu-mi8/rusttoys/releases) page, with its SHA256 in the
release notes. It is a single portable file: no installer, put it anywhere and run it.

## Building

CI (GitHub Actions, `.github/workflows/ci.yml`) runs `cargo fmt --check`, `cargo clippy
--release -- -D warnings`, `cargo test` and a release build on every push and pull request to
`main`, using the MSVC toolchain of the Windows runner. Pushing a tag `vX.Y.Z` that matches the
`Cargo.toml` version runs `.github/workflows/release.yml`, which publishes the exe and a zip to
GitHub Releases. A winget manifest template is in `packaging/winget/`.

Locally it builds with the GNU toolchain (no Visual Studio needed):

```powershell
rustup default stable-x86_64-pc-windows-gnu
cargo test
cargo build --release
```

The MinGW `bin` directory (WinLibs) must be on `PATH`. Keep the target directory outside
OneDrive with `CARGO_TARGET_DIR`.

## Roadmap

### New modules

- [x] **Window layouts** (FancyZones-like): drag a window with `Shift` held onto a zone of a
      per-monitor layout, chosen from templates in a small GDI chooser or written as
      fractions in `config.ini`.
- [x] **Keyboard Manager**: remap a key or a shortcut to another (`CapsLock` → `Esc`), on a
      dedicated hook thread so a busy UI never delays typing.
- [x] **Peek**: `Ctrl+Space` on a file in Explorer previews it (images, text, PDF through the
      shell preview handlers) without opening an app.
- [x] **Screen Ruler**: measure the distance between edges on screen, in pixels.
- [x] **Crop And Lock**: keep a live, cropped thumbnail of part of a window (DWM thumbnails,
      no copying of pixels).
- [x] **Quick Accent**: hold a letter and press `Space` to pick `à á â ä…`.
- [x] **Workspaces**: save a set of apps with their window positions and restore it with one
      hotkey.
- [x] **Shortcut Guide**: hold `Win` to see the Windows and RustToys shortcuts.
- [x] **Mouse Jump**: jump across large or multiple monitors by clicking on a thumbnail of
      the desktop.
- [x] **New+**: "New from template" in Explorer's context menu, from a folder of templates.
- [x] **Text snippets**: type an abbreviation (`;mail`) and it expands into a longer text.
- [x] **Hosts File Editor**: view and toggle entries of the `hosts` file, elevating only to save.
- [x] **Environment Variables**: edit user and system variables, with `PATH` as a list.
- [x] **Registry Preview**: open a `.reg` file and see, key by key, what it would change
      before importing it.
- [x] **Zoom**: magnify the area around the cursor with a hotkey (presentations), through
      the compositor's full-screen magnifier.
- [x] **Window walker**: `Alt+Tab` replacement with search, built on the Launcher's window
      list.
- [x] **Power menu**: one hotkey for lock, sleep, restart, shut down and turning the screen
      off.

### Improvements to existing modules

- [x] Clipboard History: pinned entries, images, optional encrypted persistence across
      restarts, per-app exclusions.
- [x] Image Resizer: custom size and format conversion in the window, all frames of
      animated GIFs, JPEG quality setting.
- [x] Launcher: files through the Windows Search index (`/ query`).
- [ ] Launcher: currency conversion.
- [x] Color Picker: history of picked colours, HSL and other formats.
- [x] Text Extractor: choose the OCR language, keep line breaks or join lines.
- [x] Mouse Highlighter: optional always-on spotlight around the cursor (a ring, or the
      screen dimmed around it).
- [x] Keyboard Manager: rules that apply only in some apps, remapping a key to a text.
- [x] Keyboard Manager: an editor for the rules in the Settings window.
- [x] Screen Ruler: spacing mode (distance between two objects), measuring in DIPs on
      scaled monitors, a guide that stays on screen.
- [x] Text Snippets: per-app snippets.
- [x] Text Snippets: an editor in the Settings window.
- [x] Quick Accent: a configurable activation key (`Space`, `Left`/`Right` or both).
- [x] Mouse Jump: live preview (DWM thumbnails of the windows over a snapshot of the
      desktop), window titles on hover, `Ctrl+click` to also activate a window.
- [x] Window Layouts: restoring a window's size when it is dragged out of a zone, moving to
      the next monitor after the last zone.
- [ ] Window Layouts: a graphical zone editor.
- [x] Crop And Lock: opacity and click-through for the copy.
- [x] Crop And Lock: a "reparent" mode that moves the real window into the crop so it can be
      used.
- [x] Environment Variables: values of secret-looking variables hidden until shown.

### Settings and project

- [x] Per-module options in the Settings window (switches, steppers, choices, colours and
      text fields under each module's card).
- [x] Light theme following Windows, and accent colour from the system.
- [ ] UI strings in one table, so translations can be added.
- [x] Release builds on GitHub Releases from CI, and a winget manifest template
      (`packaging/winget/`).
- [ ] Publish the package to winget-pkgs.
- [x] Optional crash log, and an About window with the process figures and what each module
      keeps when switched on (exact per-module memory is not measurable in one shared heap).

## License

[MIT](LICENSE)
