# RWF: Reactive Worker Filemanager - User Guide

## Table of Contents

1. [Introduction](#introduction)
2. [Getting Started](#getting-started)
3. [Key Bindings](#key-bindings)
4. [Configuration](#configuration)
5. [Custom Functions](#custom-functions)
6. [Usage Examples](#usage-examples)
7. [Advanced Features](#advanced-features)

## Introduction

The Two-Pane File Manager is a terminal-based file manager built in Rust that provides efficient dual-pane navigation, asynchronous file operations, and extensive customization options. It follows the TWF (Two-pane File manager for Windows) design philosophy while being cross-platform.

### Key Features

- **Dual-pane interface** for easy file comparison and transfer
- **Tab management** with independent pane states per tab
- **Asynchronous file operations** that never block the UI
- **Custom functions** with macro expansion
- **Archive browsing** (zip / 7z / tar / iso built in; RAR, LZH, ARJ, CAB, … through 7-Zip)
- **Advanced search** with wildcards, regex, and migemo support
- **Registered folders** for quick navigation
- **Multiple display modes** (1-8 columns or detailed view)
- **Text/hex/image viewer** with encoding support; images and videos preview as truecolor blocks when `ffmpeg` is on PATH
- **Pattern-based batch rename**
- **File comparison** and split/join operations
- **Session persistence** with tab restoration

## Getting Started

### Installation

```bash
cargo build --release
```

The binary will be located at `target/release/rwf`.

### First Launch

On first launch, the application will:
1. Initialize both panes with your current working directory
2. Create default configuration files in `~/.config/rwf/` (Linux), `~/Library/Application Support/rwf/` (macOS) or `%APPDATA%\rwf\` (Windows)
3. Load TWF-compatible default key bindings

### Basic Navigation

- **Tab**: Switch between left and right panes
- **Up/Down** or **k/j**: Move cursor up/down
- **Enter**: Enter directory or browse archive
- **Backspace** or **Left**: Go to parent directory
- **Home/End**: Jump to first/last entry
- **Page Up/Down**: Scroll by page

## Key Bindings

All key bindings are configurable via `keybindings.json`. Below are the default TWF-compatible bindings:

### Navigation

| Key | Action | Description |
|-----|--------|-------------|
| `Tab` | Switch Pane | Toggle between left and right panes |
| `Up` / `k` | Cursor Up | Move cursor up one entry |
| `Down` / `j` | Cursor Down | Move cursor down one entry |
| `Left` / `Backspace` | Parent Directory | Navigate to parent directory |
| `Right` / `Enter` | Enter Directory | Enter directory or browse archive |
| `Home` | Jump to First | Move cursor to first entry |
| `End` | Jump to Last | Move cursor to last entry |
| `Page Up` | Page Up | Scroll up by one page |
| `Page Down` | Page Down | Scroll down by one page |
| `Alt+Left` | History Back | Navigate to previous location in history |
| `Alt+Right` | History Forward | Navigate to next location in history |
| `Shift+H` | History List | Search and jump to a visited directory |

**History list.** Opens on the history of the active pane, newest on top. Type to
filter (space-separated words must all match; migemo applies when enabled), so letters
such as `j` / `k` are search text here. Move with `↑↓`, `Home`, `End`, `PageUp` and
`PageDown`; `Ctrl+K` clears the search.

| Key | In the history list |
|-----|---------------------|
| `Tab` / `Left` / `Right` | Switch between the left and right pane histories |
| `Shift+Left` / `Shift+Right` | Show the previous / next tab's history |
| `*` | Show every tab's history together, each path once (press again to return) |
| `Enter` | Go to the highlighted directory |
| `Esc` | Close |

On the current tab's own history, `Enter` moves that pane to that point in its history.
On another tab's history or the all-tabs list, the current tab's active pane goes to the
directory, and the other tab is left as it was.

### File Operations

| Key | Action | Description |
|-----|--------|-------------|
| `C` | Copy | Copy selected/marked files to opposite pane |
| `M` | Move | Move selected/marked files to opposite pane |
| `D` | Delete | Delete selected/marked files |
| `R` | Rename | Rename current file |
| `Shift+K` | Create Directory | Create new directory |
| `Shift+E` | Create File | Create new empty file |
| `Shift+R` | Pattern Rename | Batch rename with pattern |
| `H` | Calculate Size | Calculate directory size |

### Marking

| Key | Action | Description |
|-----|--------|-------------|
| `Space` | Toggle Mark | Mark/unmark current file |
| `*` | Mark All | Mark all files in pane |
| `Ctrl+U` | Unmark All | Clear all marks |
| `@` | Mark Pattern | Mark files matching wildcard pattern |
| `Ctrl+Space` | Range Mark | Mark range from initial to current position |
| `Home` (with Shift) | Invert Marks | Invert all marks in pane |

### Search and Filtering

| Key | Action | Description |
|-----|--------|-------------|
| `/` or `Ctrl+F` | Start Search | Enter incremental search mode |
| `F` | Filter | Apply file mask filter |
| `Ctrl+K` | Clear Filter | Clear active search/filter |
| `F3` | Next Match | Find next search result |
| `Shift+F3` | Previous Match | Find previous search result |

### Sorting and Display

| Key | Action | Description |
|-----|--------|-------------|
| `s` then `n` | Sort by Name | Sort files by name |
| `s` then `s` | Sort by Size | Sort files by size |
| `s` then `d` | Sort by Date | Sort files by modification date |
| `s` then `e` | Sort by Extension | Sort files by extension |
| `1`-`8` | Column Mode | Set display to 1-8 columns |
| `0` | Detailed Mode | Show detailed file information |

### Tab Management

| Key | Action | Description |
|-----|--------|-------------|
| `Ctrl+N` / `Ctrl+T` | New Tab | Create new tab |
| `Ctrl+W` | Close Tab | Close current tab (if not last) |
| `Ctrl+PageDown` / `Alt+L` | Next Tab | Switch to next tab |
| `Ctrl+PageUp` / `Alt+H` | Previous Tab | Switch to previous tab |
| `Ctrl+T` / `Ctrl+B` | Tab Selector | Show tab selector dialog |

### Custom Functions and Folders

| Key | Action | Description |
|-----|--------|-------------|
| `Shift+T` / `Shift+F` | Custom Functions | Show custom function selector |
| `I` / `G` / `Shift+F` | Registered Folders | Show registered folder selector |
| `Shift+B` | Register Folder | Register current directory |
| `Shift+M` | Move to Registered | Move marked files to registered folder |

### Archive Operations

| Key | Action | Description |
|-----|--------|-------------|
| `Enter` (on archive) | Browse Archive | Open virtual folder view of archive |
| `Shift+Enter` (on archive) | Extract Archive | Extract archive to opposite pane |
| `C` (inside an archive) | Copy Out | Extract the cursor / marked entries (files or folders) to the opposite pane |
| `P` | Create Archive | Create .zip archive from marked files |

**Formats.** zip, 7z, tar (.tar / .tgz / .tar.gz) and iso are built in. When 7-Zip is
installed, rwf also reads **RAR, LZH/LHA, ARJ, CAB, CPIO and WIM** — and reads zip, 7z,
.tar and iso through 7-Zip too. 7-Zip is used in-process through its library (`7z.dll`
on Windows, `7z.so` on Linux / macOS); no `7z` command is started. Creating archives
always uses the built-in zip / 7z / tar writers.

| Platform | Where rwf looks for 7-Zip | Install |
|---|---|---|
| Windows | `%ProgramFiles%\7-Zip\7z.dll` (must match rwf's 64/32-bit build) | 7-Zip installer |
| Debian / Ubuntu | `/usr/lib/7zip/7z.so` | `apt install 7zip` |
| macOS / Linux (Homebrew) | `/opt/homebrew/lib/7z.so`, `/usr/local/lib/7z.so`, `/home/linuxbrew/.linuxbrew/lib/7z.so` | `brew install sevenzip` |

Somewhere else: set it in `config.json`:

```json
"Archive": { "SevenZipLibrary": "D:\\tools\\7-Zip\\7z.dll" }
```

7-Zip 23 or newer is required. The library is loaded the first time an archive is
opened, not at startup; after changing the setting, reload the configuration.

- **RAR on Linux / macOS** is read by a built-in UnRAR (`unrar-ng`), because those 7-Zip
  builds cannot decompress RAR. It works without 7-Zip too.
- **Without 7-Zip** (Windows RAR, and LZH / ARJ / CAB / CPIO / WIM everywhere), entering
  the archive shows "… needs 7-Zip".
- Password-protected archives and multi-volume sets (`.part1.rar`, `.001`) are not
  supported.

### Viewing and Comparison

| Key | Action | Description |
|-----|--------|-------------|
| `V` | Text Viewer | Open text viewer for current file |
| `F8` / `B` | Hex Viewer | Open hex viewer for current file |
| `W` | Compare Files | Compare current file with opposite pane |
| `Shift+W` | Split/Join | Show file split/join dialog |
| `Shift+I` | File Info | Show detailed file information |

### Pane Operations

| Key | Action | Description |
|-----|--------|-------------|
| `O` | Sync Panes | Synchronize opposite pane to active pane path |
| `Shift+O` | Swap Panes | Swap left and right pane paths |

### Application Control

| Key | Action | Description |
|-----|--------|-------------|
| `Q` / `Escape` | Quit | Exit application |
| `Shift+Q` | Exit and CD | Exit and change shell directory |
| `?` / `F1` | Help | Show help dialog |
| `Shift+Z` | Reload Config | Reload configuration without restart |
| `Y` | Edit Config | Launch editor with configuration file |
| `Ctrl+J` | Job Manager | Show detailed job manager dialog |
| `\` / `` ` `` | Context Menu | Show context menu |
| `Shift+L` | Drive Selection | Show drive/share selection dialog |

### Task Panel

| Key | Action | Description |
|-----|--------|-------------|
| `Ctrl+Up` | Increase Panel | Increase task panel height |
| `Ctrl+Down` | Decrease Panel | Decrease task panel height |
| `Alt+Up` | Scroll Up | Scroll task panel up |
| `Alt+Down` | Scroll Down | Scroll task panel down |

### Pane Width

| Key | Action | Description |
|-----|--------|-------------|
| `Ctrl+Right` | Widen Left Pane | Move the divider 2 columns right |
| `Ctrl+Left` | Widen Right Pane | Move the divider 2 columns left |
| `Ctrl+\|` | Reset Split | Back to an even split. Windows Terminal drops `Shift` from `Ctrl+Shift+\`, so plain `Ctrl+\` works too; on Unix terminals it arrives as `Ctrl+4` |

Each tab has its own width (a new tab starts even), which the side-by-side viewer
shares. It is remembered across restarts and keeps its proportion when the terminal
is resized. Each side keeps at least 16 columns.

**Directory reads.** While a pane is reading its directory, that pane's tab shows a spinner
(`/`, one per running job) and the read is listed in the job manager. It reaches the task
panel only if it is still running after half a second, or if it fails — a local directory
is long read by then, so ordinary navigation writes nothing, while a read stuck on an
unreachable share shows up as `Read \\host\share: Started`.

**When a directory cannot be read** and no directory above it can be read either, a dialog
names the failure (*Directory Unavailable*, *Directory Not Found*, *Permission Denied*, …),
the tab and pane, whether it happened while restoring your session, the path, the
system's own error text and a hint. `[Retry]` reads it again; `[Dismiss]` (the default, so
`Enter` never re-waits on a dead share by accident) closes it. `←`/`→` or `Tab` move between
them, `r` retries directly. If only the directory itself is gone, rwf instead opens the
nearest readable directory above it and says so in the task panel.

### Viewer Mode Keys

When in text/hex viewer:

| Key | Action | Description |
|-----|--------|-------------|
| `Escape` / `Q` | Close Viewer | Exit viewer and return to file manager |
| `Up` / `Down` | Scroll | Scroll content up/down |
| `Page Up` / `Page Down` | Page Scroll | Scroll by page |
| `Home` | Line Start | Move to start of current line |
| `End` | Line End | Move to end of current line |
| `F5` | File Start | Jump to start of file |
| `F6` | File End | Jump to end of file |
| `F4` | Search | Enter search mode |
| `F3` | Next Match | Find next search result |
| `Shift+F3` | Previous Match | Find previous search result |
| `Shift+E` | Cycle Encoding | Cycle through text encodings |

Image and video files (`png jpg jpeg gif bmp webp tif tiff ico mp4 mkv mov avi webm wmv m4v`)
open in **Image** mode: the first frame (videos: at 3 s) is shown as truecolor blocks.
This needs `ffmpeg` on `PATH`; without it, or for a file ffmpeg cannot read, the viewer
shows the bytes in Hex mode and the title says why. `b` cycles Image → Hex → Text.
Previews are cached in `%LOCALAPPDATA%\rwf\thumbs\` (Linux/macOS: `~/.cache/rwf/thumbs/`),
trimmed to 30 days / 256 MB.

Video thumbnails decode on the CPU by default. To try GPU decoding, set an ffmpeg
`-hwaccel` method in `config.json` (`ffmpeg -hwaccels` lists the ones your build has):

```json
"ImagePreview": { "HwAccel": "auto" }
```

Typical values: `auto`, `cuda` (NVIDIA), `d3d11va` / `dxva2` (Windows, any vendor), `qsv`
(Intel), `vaapi` (Linux). Empty means CPU. If a video fails with the setting, it is decoded
again on the CPU, so a wrong value only costs time. For a single frame the GPU's start-up
often outweighs the decode it saves (on an Intel HD 620, `d3d11va` was 3-5x slower than
the CPU), so measure before keeping it on.

## Configuration

Configuration files are stored in:
- **Linux**: `~/.config/rwf/` (`$XDG_CONFIG_HOME/rwf/` if that is set)
- **macOS**: `~/Library/Application Support/rwf/`
- **Windows**: `%APPDATA%\rwf\`

### How config files layer over the built-in defaults

rwf ships a built-in version of every config file and **always loads it**. Your file only has to contain what you want to change; a fresh install with no config files works out of the box.

| File | Matched by | An entry in your file… |
|---|---|---|
| `config.json` | field name | overrides that field |
| `colors.json` | field name | overrides that colour, also one set in `config.json` |
| `keybindings.json` | key, per mode | rebinds that key |
| `custom_functions.json` | `Name` | replaces the built-in of the same name, or adds a new one |
| `menu_*.json` | file name | replaces the built-in menu of that name as a whole |
| `extension_associations.json` | `Extension` + `FileType` | is checked first; a built-in with the same key is hidden |
| `file_type_map.json` | `Extension` | is checked first; a built-in with the same key is hidden |

**Removing a built-in.** Because the built-ins are always there, deleting an entry from your file does not remove it — the built-in fills the gap. Remove one explicitly instead:

```json
// keybindings.json — unbind a key (null or "None")
{ "NormalMode": { "F4": null } }

// custom_functions.json — remove a built-in function
{ "Functions": [ { "Name": "fzf jump to dir", "Disabled": true } ] }

// extension_associations.json / file_type_map.json — remove a built-in entry
[ { "Extension": "jpg", "Disabled": true } ]
```

A `Disabled` entry needs only its name or key — no `Command` or `Actions`.

**Exported files.** `rwf --export-config-files DIR` writes the complete built-in files, which is the easiest way to see every default and start editing. An exported file used unchanged behaves exactly like having no file. The one difference from older versions: **deleting an entry from an exported file no longer removes it** — use `"Disabled": true` or `null` as above.

**Switching the layering off.** Set `"UseBuiltInDefaults": false` in `config.json` to make each of your files *replace* its built-in (deleting an entry removes it again; a file you don't have still falls back to the built-in). Two command-line flags do the same for one run:

- `rwf --no-default-config` — like `"UseBuiltInDefaults": false`, for this run only.
- `rwf --no-user-config` — ignore your config directory entirely and run on the built-ins only (handy for checking whether a problem comes from your config). Your session and registered folders are still used.

The config load report (`Shift+F2` verbose version info, and the `Z` reload message) shows the active mode and how each file layered, for example `custom_functions.json (3 user entries over 17 built-in, 1 disabled)`. The Custom Functions list and the help view mark each function `built-in` or `user`.

### Main Configuration (`config.json`)

```json
{
  "display": {
    "show_hidden": false,
    "show_system": false,
    "date_format": "%Y-%m-%d %H:%M",
    "time_format": "TwentyFourHour",
    "cjk_width": 2
  },
  "file_operations": {
    "confirm_delete": true,
    "confirm_overwrite": true,
    "buffer_size": 8192,
    "preserve_timestamps": true
  },
  "search": {
    "case_sensitive": false,
    "use_regex": false,
    "use_migemo": true,
    "max_results": 1000
  },
  "ui": {
    "refresh_rate": 30,
    "scroll_offset": 3,
    "tab_width": 4
  },
  "worker_pool_size": 4,
  "log_level": "Info",
  "session_persistence": true
}
```

### Colors (`colors.json`)

Only the colours you want to change:

```json
{
  "DirectoryColor": "LightGreen",
  "PaneBorderColor": "DarkGray"
}
```

`rwf --export-config-files DIR` writes every key. The names are `Black`, `Red`, `Green`,
`Yellow`, `Blue`, `Magenta`, `Cyan`, `White`, `Gray`, `DarkGray`, and `Light…` (or `Bright…`)
of the six hues. A key or name rwf does not know is listed in the load report (`Shift+F2`, `Z`).

Colours used to be set under `Display` in `config.json`. That still works; a colour that is
also in `colors.json` is taken from there. "edit colors file" in the config menu opens the file.
If you have your own `menu_config.json`, add the entry to it; the function itself is built in:

```json
{ "Name": "edit colors file", "Action": "edit colors file" }
```

### Migemo (romaji → Japanese file names)

Leap (`F3`) and incremental search match Japanese names from romaji input
(`nihon` finds `日本.txt`). Two engines are available; rwf picks one at start-up:

1. **C/Migemo** (`migemo.dll` on Windows, `libmigemo.so.1` on Linux,
   `libmigemo.dylib` on macOS) — preferred. Starts instantly: it reads the text
   dictionary as is. The 64-bit rwf needs the 64-bit DLL.
2. **Built-in** (`rustmigemo`) — used when no working C/Migemo library is found.
   Converts the text dictionary on first use (a few seconds, cached afterwards).

Migemo is used whenever a dictionary is found. `"Search": { "UseMigemo": false }` in
`config.json` turns it off (plain substring matching); the start-up version line then says
`Migemo: off`. Before 2026-12 this setting was ignored, so a `config.json` exported by an
older rwf may still carry `false`.

**Getting C/Migemo (Windows)** — rwf does not ship the dictionary (it comes from
the SKK dictionary and is GPL). Run `scripts\install-migemo.ps1` (add `-WhatIf` to
preview): it downloads the official cmigemo release, checks its SHA-256, and puts
`migemo.dll` and the UTF-8 dictionary into `%APPDATA%\rwf`, where rwf looks first.
A file that already exists with different contents is left alone unless you add
`-Force` (the old one is kept as `.bak-<date>`). On Linux use `apt install cmigemo`.

**Library** — `Search.MigemoLibrary` in `config.json` (or the `RWF_MIGEMO_LIBRARY`
environment variable) names it; otherwise rwf looks next to `rwf.exe`, in the
settings folder (`%APPDATA%\rwf\migemo.dll`, `~/.config/rwf/libmigemo.so.1`), and
in the usual package locations (Debian/Ubuntu: `apt install cmigemo`). The current
directory and `PATH` are never searched.

**Dictionary** — the first `migemo-dict` found, in this order (each folder's
`utf-8/` subdirectory is tried before the folder itself):

1. `Search.DictPath` (a file or a folder), then `RWF_MIGEMO_DICT`
2. the settings folder: `%APPDATA%\rwf\dict`, `~/.config/rwf/dict`
3. `dict` next to the executable
4. `~/.migemo`, `~/.config/migemo`
5. `/usr/share/cmigemo`, `/usr/share/migemo`, `/usr/local/share/cmigemo`,
   `/usr/local/share/migemo`, `/opt/homebrew/share/migemo`

C/Migemo also reads `roma2hira.dat`, `hira2kata.dat`, `han2zen.dat` and
`zen2han.dat` from the dictionary's folder. Only a UTF-8 dictionary works (the
`cp932` one does not). A `migemo-compact-dict` is used by the built-in engine only,
when no `migemo-dict` exists.

`F2` (`ShowVersionInfo`) shows which engine is in use; the start-up lines in the
task panel and the log show the dictionary and library too, and the log lists
every path checked. C/Migemo 1.8.0 and later escapes regex characters, so a query
such as `c++` still goes through migemo and matches literally. With an older
library (no `migemo_set_escape_chars`), a query containing a regex character
(`\ ^ $ | ? * + ( ) [ ] { }`) is matched as plain text instead.

### Key Bindings (`keybindings.json`)

```json
{
  "normal_mode": {
    "Tab": "SwitchPane",
    "Up": "CursorUp",
    "Down": "CursorDown",
    "k": "CursorUp",
    "j": "CursorDown",
    "Enter": "EnterDirectory",
    "Backspace": "ParentDirectory",
    "Space": "ToggleMark",
    "*": "MarkAll",
    "Ctrl+U": "UnmarkAll",
    "C": "Copy",
    "M": "Move",
    "D": "Delete",
    "R": "Rename",
    "Shift+K": "CreateDirectory",
    "Q": "Quit",
    "Escape": "Quit"
  },
  "viewer_mode": {
    "Escape": "CloseViewer",
    "Q": "CloseViewer",
    "F4": "StartSearch",
    "F3": "NextMatch",
    "Shift+F3": "PrevMatch",
    "Shift+E": "CycleEncoding"
  }
}
```

### Custom Functions (`custom_functions.json`)

Custom functions allow you to define shell commands with macro expansion. rwf ships built-in functions (the `F6` clip menu, the `z` config menu, `F4`/`Shift+F4` fzf jumps, …) that are always loaded; your file adds to them, replaces one by writing an entry with the same `Name`, or removes one with `"Disabled": true` (see [How config files layer](#how-config-files-layer-over-the-built-in-defaults)).

```json
[
  {
    "name": "Open Terminal Here",
    "key": "Ctrl+Shift+T",
    "command": "gnome-terminal --working-directory=$P",
    "shell": "bash",
    "description": "Open terminal in current directory"
  },
  {
    "name": "Git Status",
    "key": "Ctrl+G",
    "command": "git status",
    "shell": "bash",
    "pipe_to_action": null,
    "description": "Show git status"
  },
  {
    "name": "Find Large Files",
    "key": null,
    "command": "find $P -type f -size +100M",
    "shell": "bash",
    "pipe_to_action": "JumpToPath",
    "description": "Find files larger than 100MB"
  }
]
```

#### Macro Reference

| Macro | Expands To | Description |
|-------|------------|-------------|
| `$P` | Active pane path | Current directory of active pane |
| `$O` | Opposite pane path | Current directory of opposite pane |
| `$L` | Left pane path | Current directory of left pane |
| `$R` | Right pane path | Current directory of right pane |
| `$F` | Cursor file name | Name of file under cursor |
| `$W` | File name without extension | Name without extension |
| `$E` | File extension | Extension of file under cursor |
| `$/` | Path separator | `\` on Windows, `/` elsewhere — so `$P$/$F` is the cursor file's full path on every OS |
| `$MFS` | Marked names, shell form | Space-separated, shell-quoted |
| `$MPS` | Marked full paths, shell form | Space-separated, shell-quoted |
| `$MFL` | Marked names, list form | Newline-separated, unquoted. Name only — `c:\a\b\c.txt` → `c.txt` |
| `$MPL` | Marked full paths, list form | Newline-separated, unquoted |
| `$*` | All files in pane | Space-separated list of all files |
| `$I` | User input prompt | Prompts user for input |
| `$V"NAME"` | Environment variable | `$V"APPDATA"` → the value of `APPDATA` (empty if unset) |
| `$~` | Home directory | User's home directory |
| `$#` | File count | Number of files in active pane |
| `${RWF_CONFIG_DIR}` | Settings folder | The folder rwf reads its config files from, on every OS |
| `${RWF_COLORS_FILE}` | Colour file in use | Full path of the `colors.json` rwf reads, on every OS |

The four `$M...` macros are `$M` + **what** (`F` = file name, `P` = full path) +
**how** (`S` = shell form, `L` = list form). All four fall back to the cursor entry
when nothing is marked. Nothing ties a form to a particular field — all four are
just values, usable anywhere macros are. The difference is only how the list is
joined and whether it is shell-quoted, so in practice the `S` forms suit `Command`
(the shell needs the quoting) and the `L` forms suit `ClipText`, a file list, or
anything reading one item per line.

> **`$M` was removed.** It only produced *names*, always shell-quoted, so there was no
> way to hand a command the marked files' *full paths* safely — `$P$/$M` applies the
> prefix to the first item only. Replace `$M` with `$MFS` for identical behaviour, or
> `$MPS` for the full paths you probably wanted. A leftover `$M` is reported as a
> config error on startup rather than silently surviving as literal text.

Prefer `${VAR}` or `$env:VAR` over bare `$VAR` for environment variables: bare `$VAR`
is expanded after the macros above, so a variable whose name starts with `P`, `O`, `L`,
`R`, `F`, `W`, `E` or `M` is unreachable that way. (This is also why the separator macro
is `$/` and not `$S` — `$S` would have eaten `$SYSTEMROOT`.)

#### PipeToAction Directives

What to do with the command's standard output:

- **JumpToPath**: Navigate to the path returned by the command. A *directory* is opened
  directly; a *file* opens its parent folder with the cursor parked on that file.
  Relative output is resolved against the pane's directory, so a picker that prints
  relative paths needs no wrapper.
- **ExecuteFile**: Execute the file path returned by the command
- **ExecuteFileWithEditor**: Open the file path in configured editor
- **ClipText**: Copy the command's output to the clipboard

#### `Suspend` — running interactive terminal programs

`"Suspend": true` hands the terminal to the command: rwf leaves the alternate screen,
the command owns the console (inheriting stdin and stderr), its standard output is
captured, and rwf redraws when it exits. That is what makes full-screen tools usable
from rwf — `vim`, `lazygit`, `htop`, `less`, and pickers like `fzf`.

`Suspend` and `PipeToAction` are independent; either works without the other:

```json
{
  "Name": "fzf jump to file",
  "Command": "fzf --walker=file,follow,hidden",
  "Suspend": true,
  "PipeToAction": "JumpToPath"
}
```

fzf draws its interface on stderr and prints the selection on stdout, which is exactly
the split `Suspend` sets up — so the picker is interactive *and* its result drives
navigation. Bound to `Ctrl+P` (files) and `Alt+P` (directories) by default; both
require [fzf](https://github.com/junegunn/fzf) on `PATH`.

**Without `Suspend`, an interactive program shares the console with rwf.** Both draw on
the screen and both act on every key, so keys meant for the picker also trigger rwf
actions. rwf therefore reports a function that runs `fzf`, `sk`, `peco`, `percol` or
`fzy` without `Suspend` as `[NG]` at startup and on Reload, naming the fix. When such a
command finishes, rwf takes the terminal back (raw input, alternate screen) and repaints.
`Ctrl+L` does the same by hand if anything else leaves the screen garbled.

#### `ClipText` — copying to the clipboard

`ClipText` is a third kind of entry, alongside `Command` and `Menu`. It runs no process
at all: the macro template is expanded and the result goes straight to the clipboard —
no `echo`, no console flash, no trailing newline, no shell quoting to get wrong.

```json
{ "Name": "full path",         "ClipText": "$P$/$F" },
{ "Name": "marked full paths", "ClipText": "$MPL" }
```

Exactly one of `Command`, `Menu` and `ClipText` may be present; combining them is a
startup config error rather than a silent precedence rule. The default
`menu_clip.json` collects these on `F6`, and the menu's own title supplies the verb —
which is why the entries are named `full path` rather than `clip full path`.

Each menu entry shows its function's `Description` dimmed beside the label, so a label
can stay short. To word one entry differently in one menu without touching the function,
give the menu item its own `Description`:

```json
{ "Name": "full path", "Action": "full path", "Description": "for pasting into a shell" }
```

A menu entry's `Action` is looked up by function `Name`, so the two files must be
renamed together: change only one and the entry silently does nothing. Descriptions are
looked up once, when the configuration loads — editing either file, including a
`Description`, takes effect on the next config reload (`Z`).

**Clipboard backend** (`config.json`):

```json
"Clipboard": { "Backend": "Auto" }
```

| Backend | Behaviour |
|---------|-----------|
| `Auto` (default) | Native clipboard; falls back to OSC 52 if unavailable |
| `Native` | Win32 / NSPasteboard / X11 / Wayland only |
| `Osc52` | Always emit the OSC 52 terminal escape sequence |
| `None` | Disable copying |

The OSC 52 fallback is what makes copying work **over SSH** — the escape sequence is
interpreted by your local terminal emulator, so the text lands on the clipboard of the
machine you are sitting at rather than on the remote host. Force `Osc52` if the remote
has a display server but you still want your local clipboard. Not every terminal
supports it, and payload size is capped.

> **X11 note:** X11 has no clipboard daemon — the selection is owned by a running
> process. rwf holds the clipboard while it runs, but copied text is lost once rwf
> exits. Use a clipboard manager if you need it to persist.

### Opening Files (`Enter`, `Ctrl+Enter`)

Pressing **Enter** on a file checks, in order:

1. **`extension_associations.json`** — an arbitrary external command for this extension, if you've configured one.
2. **`file_type_map.json`** — RWF's built-in map of common extensions (images, video, audio, documents) to "open via OS default application." Ships with sensible cross-platform defaults; nothing to configure for common file types.
3. Otherwise, RWF's own internal text/hex viewer (the original, always-available fallback).

**Ctrl+Enter** always opens the cursor file via the OS's default association, regardless of the above — a direct escape hatch for anything the map doesn't cover (or files you specifically want to hand off to the OS rather than preview). It never runs on directories/archives (behaves like Enter there instead). By default, no extension in `file_type_map.json` maps to an executable, so plain Enter won't auto-run one out of the box — but if you manually add an extension like `exe` with `"OsDefault"`, plain Enter will launch it exactly like Ctrl+Enter would. There is currently no extension-vs-content safety check (a magic-byte mismatch warning is tracked as a future improvement in ROADMAP Phase 8.7); avoid mapping executable extensions to `OsDefault` unless you intend Enter to run them.

#### `extension_associations.json`

For per-extension (and, since Phase 7.3b, per-detected-content-type) custom commands — for example, opening `.log` files in a specific pager instead of RWF's viewer:

```json
[
  { "Extension": "log", "Command": "less $F", "Shell": "bash" },
  { "FileType": "image", "Command": "feh $F" }
]
```

Fields: `Extension` (no leading dot, case-insensitive; optional since Phase 7.3b), `FileType` (optional — a detected-content-type key or group alias, see below), `Command` (supports the same macros as custom functions — `$P`/`$F`/`$W`/`$E`/etc., see the Macro Reference above), optional `Description`, optional `Shell`. At least one of `Extension`/`FileType` must be set — an entry with neither is skipped (with a warning) at load time. Location: `%APPDATA%\rwf\extension_associations.json`. The built-in list is empty — there's no universally-correct default command to pre-fill, so this file exists purely for your own entries. Your entries are checked before any built-in, and one with the same `Extension` + `FileType` as a built-in hides it (see [How config files layer](#how-config-files-layer-over-the-built-in-defaults)).

**`FileType` (Phase 7.3b, requires magic-byte detection to be enabled — see `magic_byte_detection_enabled` in `config.json`):** matches the file's *detected* content, not its name. When both `FileType` and `Extension` are set on the same entry, both must match (AND) for that entry to be a candidate. Resolution order when detection is on and the target is a local file: entries whose `FileType` matches the detected content are tried first; if none match (or the content is unrecognized), RWF falls back to plain `Extension`-only entries. With detection off, or for non-local files (e.g. inside an archive), only `Extension`-only entries are ever considered.

Recognized `FileType` values (case-insensitive):
- Exact kinds: `png`, `jpeg`, `gif`, `bmp`, `webp`, `zip`, `gzip`, `7z`, `pdf`, `pe`, `elf`, `macho`
- Group aliases: `image` (png/jpeg/gif/bmp/webp), `archive` (zip/gzip/7z), `executable` (pe/elf/macho)

#### `file_type_map.json`

RWF's built-in extension classification for Enter's auto-routing. Location: `%APPDATA%\rwf\file_type_map.json`. The embedded defaults (common image/video/audio/document extensions) are always loaded, so this works out of the box with zero configuration; if your file is invalid, the built-ins are used alone and the load report flags it.

```json
[
  { "Extension": "mp4", "FileType": "video/mp4", "Actions": ["OsDefault"] }
]
```

Fields: `Extension`, optional `FileType` (a MIME-ish string, currently informational only), and `Actions` — an ordered list; today only `"OsDefault"` (open via OS association) does anything, but the list format is forward-compatible with future action kinds. Your entries layer over the built-ins: add an extension with its own entry, change a built-in by writing an entry with the same `Extension`, and remove one with `{ "Extension": "jpg", "Disabled": true }`. Deleting a line from an exported copy does not remove the built-in.

### Registered Folders (`registered_directory.json`)

```json
[
  {
    "name": "Projects",
    "path": "$HOME/projects",
    "description": "Development projects"
  },
  {
    "name": "Downloads",
    "path": "$HOME/Downloads",
    "description": "Download folder"
  },
  {
    "name": "Documents",
    "path": "%USERPROFILE%\\Documents",
    "description": "Documents folder (Windows)"
  }
]
```

Environment variables are expanded using:
- **Unix**: `$VAR` or `${VAR}`
- **Windows**: `%VAR%` or `$env:VAR`

### Color Configuration

Available colors:
- Basic: `Black`, `Red`, `Green`, `Yellow`, `Blue`, `Magenta`, `Cyan`, `White`
- Bright: `BrightBlack`, `BrightRed`, `BrightGreen`, `BrightYellow`, `BrightBlue`, `BrightMagenta`, `BrightCyan`, `BrightWhite`
- Gray shades: `Gray`, `DarkGray`
- RGB: `"#RRGGBB"` (e.g., `"#FF5733"`)

### Log Levels

- **None**: No logging
- **Trace**: Very detailed debugging information
- **Debug**: Debugging information
- **Info**: General informational messages (default)
- **Warning**: Warning messages
- **Error**: Error messages only
- **Critical**: Critical errors only

## Custom Functions

### Creating Custom Functions

1. Edit `custom_functions.json` in your config directory
2. Add a new function object with required fields
3. Optionally bind to a key in `keybindings.json`
4. Reload configuration with `Shift+Z`

### Example: Git Operations

```json
{
  "name": "Git Commit",
  "key": null,
  "command": "git add . && git commit -m \"$I\"",
  "shell": "bash",
  "description": "Stage all and commit with message"
}
```

When executed, this will prompt for commit message (`$I` macro).

### Example: File Processing

```json
{
  "name": "Convert to PDF",
  "key": null,
  "command": "libreoffice --headless --convert-to pdf $F --outdir $O",
  "shell": "bash",
  "description": "Convert document to PDF in opposite pane"
}
```

### Example: Search and Navigate

```json
{
  "name": "Find File by Name",
  "key": "Ctrl+Shift+F",
  "command": "find $P -name \"$I\" -type f | head -1",
  "shell": "bash",
  "pipe_to_action": "JumpToPath",
  "description": "Find file and navigate to it"
}
```

## Usage Examples

### Example 1: Copying Files Between Directories

1. Navigate left pane to source directory
2. Navigate right pane to destination directory
3. Mark files in left pane with `Space` or `*` (mark all)
4. Press `C` to copy marked files to right pane
5. Confirm the operation in the dialog
6. Monitor progress in the task panel

### Example 2: Batch Renaming Files

1. Mark files you want to rename
2. Press `Shift+R` for pattern rename
3. Enter pattern, e.g., `photo_*.jpg` → `vacation_*.jpg`
4. Preview the changes
5. Confirm to execute

### Example 3: Working with Archives

1. Navigate to a .zip file
2. Press `Enter` to browse archive contents
3. Navigate through the virtual folder structure
4. Press `Backspace` to exit archive view
5. Or press `Shift+Enter` to extract to opposite pane

### Example 4: Using Multiple Tabs

1. Press `Ctrl+N` to create a new tab
2. Navigate to different directories in each tab
3. Use `Ctrl+PageDown`/`Ctrl+PageUp` (or `Alt+L`/`Alt+H`) to switch between tabs
4. Each tab maintains independent pane states
5. Tabs with active operations show a busy indicator (~)

### Example 5: Quick Navigation with Registered Folders

1. Navigate to a frequently-used directory
2. Press `Shift+B` to register it
3. Edit `registered_directory.json` to add a name
4. Press `I` or `G` to open registered folder selector
5. Type to filter, select, and navigate instantly

### Example 6: Searching for Files

1. Press `/` to enter search mode
2. Type search pattern (supports wildcards: `*.txt`, `photo??.jpg`)
3. For regex: `/pattern/` or `/pattern/i` (case-insensitive)
4. Press `Enter` to jump to first match
5. Use `F3`/`Shift+F3` to navigate results

### Example 7: Monitoring Background Jobs

1. Start a long-running operation (e.g., copying large files)
2. The task panel shows progress automatically
3. Press `Ctrl+J` to open detailed job manager
4. View queued, active, and completed jobs
5. Cancel jobs if needed
6. Jobs execute in FIFO order

### Example 8: Synchronizing Panes

1. Navigate left pane to desired directory
2. Press `O` to sync right pane to same location
3. Or press `Shift+O` to swap left and right pane paths
4. Useful for comparing directory contents

## Advanced Features

### Session Persistence

The application automatically saves:
- All open tabs and their pane states
- Marked files across all tabs
- Current cursor positions
- Display modes and sort settings

On next launch, your session is restored automatically.

### Directory Size Calculation

Press `H` on a directory to calculate its total size recursively. The operation runs as a background job and updates the display when complete. Multiple directories can be calculated simultaneously.

### File Comparison

Press `W` to compare the file under cursor with the file at the same position in the opposite pane. The comparison view shows differences side-by-side.

### Pattern-Based Filtering

Press `F` to apply a file mask:
- Wildcards: `*.txt`, `photo*.jpg`, `file?.dat`
- Multiple patterns: `*.txt:*.md` (include .txt and .md files)
- Exclude patterns: `*:*.tmp` (all files except .tmp)

### Text Encoding Support

The text viewer supports multiple encodings:
- UTF-8, UTF-16 (LE/BE)
- ASCII, ISO-8859-1
- Shift-JIS, EUC-JP (Japanese)
- GB2312, GBK (Chinese)
- And more...

Press `Shift+E` in viewer to cycle through encodings.

### Shell Integration (Exit and CD)

To change your shell's directory when exiting:

**Bash/Zsh** - Add to `~/.bashrc` or `~/.zshrc`:
```bash
function fm() {
    local output=$(rwf -cwd)
    if [ -d "$output" ]; then
        cd "$output"
    fi
}
```

**PowerShell** - Add to profile:
```powershell
function fm {
    $output = rwf -cwd
    if (Test-Path $output -PathType Container) {
        Set-Location $output
    }
}
```

Then use `fm` command and exit with `Shift+Q` to change directory.

### Multi-Language Help

Press `L` in the help dialog to cycle through available languages. The application supports:
- English (en)
- Japanese (jp)
- Additional languages via `help.{lang}.json` files

### Logging and Debugging

- Logs are written to `logs/session.log`
- Configure log level in `config.json`
- Press configured key to save current session log
- Logs automatically rotate at 10MB
- Slow operations (>5s) are logged automatically

### Configuration Reload

Press `Shift+Z` to reload configuration without restarting. This reloads:
- Main configuration (`config.json`)
- Key bindings (`keybindings.json`)
- File-type extension associations (`extension_associations.json`)
- Built-in file-type map (`file_type_map.json`)
- Custom functions (`custom_functions.json`)
- Registered folders (`registered_directory.json`)
- Color scheme (`colors.json`)

Press `Y` to launch your configured editor with the main config file for quick editing.

## Troubleshooting

### UI Not Responsive

The UI should never block. If it does:
1. Check log file for errors
2. Verify worker pool size in config (default: 4)
3. Cancel a long-running job in the Job Manager (`Alt+J` or `Ctrl+J`): select it and press `C`.
   A cancelled extraction keeps the files it had finished and removes the one it was writing;
   a cancelled compression removes the unfinished archive

### Files Not Showing

1. Check if hidden files are enabled in config
2. Verify file mask filter is not active (shown in status bar)
3. Press `Ctrl+K` to clear any active filters

### Configuration Not Loading

1. Check config file syntax with a JSON validator
2. Review log file for parsing errors
3. Delete config file to regenerate defaults
4. Verify file permissions

### Custom Functions Not Working

1. Verify shell is correctly specified
2. Check macro syntax (case-sensitive)
3. Test command in terminal first
4. Review logs for execution errors

### Archive Browsing Issues

1. Verify archive is not corrupted
2. Check if format is supported (see *Archive Operations*; RAR / LZH / … need 7-Zip — the log says which 7-Zip library was loaded, or why none was)
3. Ensure sufficient permissions
4. Review logs for detailed error messages

### Recording a Problem for Diagnosis

When something misbehaves in a way that is hard to describe — a brief freeze, a pane that
shows the wrong thing, a key that seems to do nothing — record a **diagnostic session**
instead of trying to write it up from memory.

1. Press `F12`. `● DIAG mm:ss` appears in the top-right corner and the task panel shows where
   the bundle is being written.
2. Reproduce the problem.
3. Press `F11` at any moment worth a screenshot. As many times as you like.
4. Press `F12` again. Describe what happened when prompted.

The result is one folder containing the keys you pressed, the state changes they caused, the
background jobs involved, the logs, and pictures of the screen — enough for someone (or an AI)
to reconstruct the sequence afterwards.

Both keys also work inside the viewer, in leap mode, and while a dialog is open.

If the problem happens during startup, before you can press a key:

```bash
RWF_DIAGNOSTICS=1 rwf
```

**Before sharing a bundle, look at it.** It contains the file paths and screen contents from
your session verbatim, and `config_effective.json` includes your custom function command
lines.

To turn the feature off entirely:

```json
"Diagnostics": { "Enabled": false }
```

Format details and analysis guidance: [DIAGNOSTIC_BUNDLES.md](DIAGNOSTIC_BUNDLES.md).

## Performance Tips

1. **Adjust worker pool size**: Increase for faster parallel operations on systems with many cores
2. **Disable session persistence**: If you don't need tab restoration
3. **Reduce refresh rate**: Lower `refresh_rate` in config for slower systems
4. **Use file masks**: Filter large directories to improve rendering
5. **Disable directory caching**: If working with rapidly changing directories

## Keyboard Shortcuts Summary

Quick reference card:

```
Navigation:        Tab, ↑↓←→, Home/End, PgUp/PgDn
File Ops:          C(opy), M(ove), D(elete), R(ename)
Marking:           Space, *, Ctrl+U, @
Search:            /, F, Ctrl+K
Tabs:              Ctrl+N, Ctrl+W, Ctrl+←→
View:              V(iew), F8(hex), W(compare)
Panes:             O(sync), Shift+O(swap)
App:               Q(uit), ?(help), Shift+Z(reload)
Jobs:              Ctrl+J (job manager)
Diagnostics:       F12 (record session), F11 (snapshot)
```

---

For developer documentation, see [DEVELOPER_GUIDE.md](DEVELOPER_GUIDE.md).
For API documentation, see [API_REFERENCE.md](API_REFERENCE.md).
For diagnostic bundle format, see [DIAGNOSTIC_BUNDLES.md](DIAGNOSTIC_BUNDLES.md).
