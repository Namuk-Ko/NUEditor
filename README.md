# NUEditor

English | [한국어](README.ko.md)

These days, AI agents do much of the file reading for us. Still, there are always times when a person has to open a large CSV file and check what is in it. NUEditor is a tool for those times. It opens CSV files of several gigabytes quickly, and lets you search, filter and sort them.

I wanted something like a lightweight [EmEditor](https://www.emeditor.com/), so I built this as a personal project.

> **This is a test version (v0.2.0).** It has been tested on Windows 10. On macOS, we have only checked that the app starts. If you run into a problem, please [open an issue](https://github.com/Namuk-Ko/NUEditor/issues).

![US patent claims filtered by "battery", with "electrode" as the search text](docs/screenshot.png)

The screenshot shows 119,384 US patents with 666 columns, from a [public patent claims test set](https://huggingface.co/datasets/AI-Growth-Lab/patents_claims_1.5m_traim_test).

## Why use it

- **Large files open right away.** NUEditor finds where each row starts, then loads only the part you are looking at. It took 0.29 seconds to open a file with 40 million rows (2.7 GB) ([how we measured](#speed)).
- **Your original file stays as it is.** Saving always creates a new file.
- **Your files are never sent over the internet.** All the work happens on your computer.

## Download

Get the file for your system from [Releases](https://github.com/Namuk-Ko/NUEditor/releases).

| System | File | How to install |
|---|---|---|
| Windows 10, 11 (64-bit) | `NUEditor_x.y.z_x64-setup.exe` | Run it |
| Windows, portable | `NUEditor_x.y.z_x64-portable.zip` | Unzip it and run `NUEditor.exe` |
| macOS (Intel, Apple Silicon) | `NUEditor_x.y.z_universal.dmg` | Open it and drag the app to Applications |

The portable version needs [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/), which comes with Windows 11 and is already on most Windows 10 PCs. If the app does not start, use the installer.

If you use the installer, NUEditor appears under "Open with" for CSV and TSV files. Your default app does not change, so to open files with a double-click, choose NUEditor there and select "Always use this app". With the portable version, use "Choose another app" and find `NUEditor.exe` yourself.

The app is not code-signed, so you will see a security warning the first time you run it.

- Windows: click "More info", then "Run anyway".
- macOS: try to open the app once, then go to System Settings, "Privacy & Security", and click "Open Anyway".

## Features

**Opening files**
- Open several files in tabs (you can drop files onto the window)
- Open files straight from "Open with" in Explorer or Finder. If the app is already running, they open as new tabs
- Detect UTF-8 or CP949 (EUC-KR) encoding and the delimiter automatically, or choose them yourself
- Choose the delimiter (comma, tab, pipe, semicolon, pilcrow) or type your own
- Warn you when the delimiter does not seem to fit, and suggest one that does
- Read quoted cells that contain commas or line breaks

**Finding data**
- Search the whole file, for text or a regular expression
- Filter rows by text, regular expression or comparison, with up to 5 conditions that must all match or of which any one is enough
- Match or ignore case when you search and filter
- Highlight the text that matched
- Sort numbers as numbers and text as text (values like `1,500` count as numbers)

**Changing data**
- Select a cell and type to change it. Longer text is edited in the box above the grid (you can change its height)
- Clear several cells, or paste a block copied from Excel
- Replace text in every column or one, in the whole file or only in the filtered rows
- See how many places will change before replacing, and use regular expression groups (`(\d+)-(\d+)` to `$2-$1`)
- Add empty rows, or a column with a name
- Delete the selected rows or columns, for example everything a filter found, or every column you do not need
- Undo and redo changes. The original file is never changed: save the result as a new file, and you are asked before unsaved changes are discarded
- Get asked to reopen a file that another program changed while it was open

**Join**
- Add columns from another file where the keys match. Use several columns as the key, or treat `001` and `1`, or `1,000` and `1000`, as the same
- See how many rows match and how many the result will have before saving
- Leave cells empty or leave the row out when nothing matches, and add all matches or only the first. The result is saved to a new file

**Viewing and exporting**
- Freeze rows and columns, and hide, reorder or resize columns
- Select and copy cells, rows or columns, with the column names if you like. They paste into Excel cell by cell
- Korean and English interface (it follows your system language, and you can change it in the status bar)
- Save the whole file, or just the filtered and sorted rows, with another delimiter or encoding (UTF-8, UTF-8 with BOM, CP949)

Click a column name to select the column. Right-click it to sort, freeze, hide or delete it, or to add one next to it.

### Shortcuts

On macOS, you can use Cmd instead of Ctrl.

| Key | Action |
|---|---|
| Ctrl+O | Open a file |
| Ctrl+S | Save as a new file |
| Ctrl+H | Replace |
| Ctrl+J | Join |
| Type on a cell | Replace its value |
| F2, double-click a cell | Edit its value (Shift+Enter adds a line, Esc cancels) |
| Enter, Tab | Confirm and go to the cell below or on the right (with Shift, the other way; while editing, only Tab). Enter after Tab goes back to the column where Tab was first pressed |
| Delete | Clear the selected cells |
| Ctrl+Shift+= | Add rows above the selected ones, or a column left of the selected one |
| Ctrl+- | Delete the selected rows or columns |
| Ctrl+Z | Undo the last change |
| Ctrl+Y, Ctrl+Shift+Z | Redo what was undone |
| Ctrl+F | Go to the search box |
| F3, Shift+F3 | Find next, find previous |
| Ctrl+L | Go to the filter box |
| Ctrl+G | Go to a row number |
| Drag, Shift+click, Shift+arrow keys | Select several cells (whole rows or columns from the row numbers or column names) |
| Ctrl+A | Select everything |
| Ctrl+Space, Shift+Space | Select the whole column, the whole row of the selected cell |
| Menu key, Shift+F10 | Open the menu for the selection (arrow keys to choose, Enter to run). With a column selected: sort, freeze, hide |
| Ctrl+C | Copy the selected cells |
| Ctrl+Shift+C | Copy the whole selected rows |
| Ctrl+V | Paste from the selected cell on |
| Ctrl+Home, Ctrl+End | First row, last row |
| Ctrl+Tab | Next tab |
| Ctrl+W | Close the tab |
| Esc | Cancel a running filter, sort, count, clearing or pasting. From the search or filter box, go back to the grid |

## For AI agents

If an AI agent will open files here or work in the window for you, have it read [docs/agent-guide.md](docs/agent-guide.md). The same file comes with the app.

## Speed

| Task | 40 million rows × 6 columns (2.7 GB) | 2 million rows × 40 columns (2.4 GB) |
|---|---:|---:|
| Open | 0.29 s | 0.17 s |
| Search the whole file | 0.08 s | 0.07 s |
| Filter | 0.12 to 0.60 s | 0.03 to 0.08 s |
| Sort | 1.27 to 3.41 s | 0.09 to 0.79 s |
| Replace in 200,000 rows (count, then replace) | - | 0.27 to 0.32 s |
| Join with a file of 670,000 rows and save | - | 2.1 s |

Measured on a Ryzen 7 5800X3D with 64 GB of memory and an NVMe SSD. The files were already in the operating system's cache, so opening a file for the first time takes longer, depending on your disk.

## Not available yet

- Opening UTF-16 files

## Build from source

You need [Rust](https://rustup.rs) and [Node.js](https://nodejs.org) 22 or later. See the [Tauri docs](https://v2.tauri.app/start/prerequisites/) for what else each system needs.

```sh
npm ci
npx tauri dev      # run for development
npx tauri build    # build the installer
```

To test the engine, run `cargo test` in the `src-tauri` folder.

## License

[MIT](LICENSE). The open source libraries in the app are listed in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
