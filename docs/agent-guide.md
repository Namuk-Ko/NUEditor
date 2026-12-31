# NUEditor guide for AI agents

For agents that **use** NUEditor on someone's computer. To change its source code, read [AGENTS.md](https://github.com/Namuk-Ko/NUEditor/blob/main/AGENTS.md) instead.

## What it is for

NUEditor is a window where a person looks through a large CSV file. Use it to show your user the data behind your answer, or to work in the window when they ask you to.

It has no command line mode. It takes file names and nothing else: no options, no output, no exit code that tells whether the file was read. To count, aggregate or transform data yourself, use DuckDB, Polars or similar, and open the result here for your user to check.

## Open files

Windows (PowerShell). The installer puts the app in `%LOCALAPPDATA%\NUEditor` unless another folder was chosen. The portable version is `NUEditor.exe` in the folder it was unzipped to.

```powershell
Start-Process "$env:LOCALAPPDATA\NUEditor\nueditor.exe" -ArgumentList '"C:\data\orders.csv"', '"C:\data\customers.csv"'
```

macOS:

```sh
open -a NUEditor /data/orders.csv /data/customers.csv
```

- Start it detached, as above. The process lives as long as the window.
- If the app is already running, the files open as new tabs in that window.
- A file that is open already is shown again. If it changed since, it opens in another tab with the same name, and the old tab keeps the old data.
- Errors only show in the window.

## Tell your user where to look

Give them something to type rather than a description:

- A row number, for `Ctrl+G`. Row 1 is the first row after the header. A cell can contain line breaks, so do not use line numbers of the file.
- A search text, for `Ctrl+F`, or a filter value, for `Ctrl+L`.

Example: "Press Ctrl+G and enter 48211. The amount there is negative."

## Work in the window

You need a tool that can press keys and take screenshots. On macOS use Cmd for Ctrl. The interface is in Korean or English, following the system.

**Look at a screenshot before you press Enter** in a menu or dialog, and after each step.

| To do this | Press |
|---|---|
| Go to a row | `Ctrl+G`, number, `Enter`. It selects a cell in that row |
| Select another cell | Arrow keys. `Home`, `End`: first, last column. `Ctrl+Home`, `Ctrl+End`: first, last row |
| Search | `Ctrl+F`, text, `Enter`. `F3` for the next match |
| Go back to the grid from a box | `Esc` |
| Filter by one column | Select a cell in it, `Ctrl+Space`, `Shift+F10`, choose `Filter by this column` (이 열로 필터), then text, `Enter` |
| Change the filter value | `Ctrl+L`, text, `Enter`. The column stays: check the list on the left of the box. `Any cell` (아무 셀이나) looks in all columns |
| Remove the filter | `Ctrl+L`, `Backspace`, `Enter`. The sort stays. The `Clear` (해제) button removes both |
| Sort, freeze or hide a column | Select a cell in it, `Ctrl+Space`, `Shift+F10`, arrow keys to the item, `Enter` |
| Change a cell | Select it, type, `Enter`. This goes on to the next row. `F2` edits the old value |
| Replace | `Ctrl+H`, search text, `Tab` to the next box, new text, `Enter` to count, `Enter` again to replace |
| Undo, redo | `Ctrl+Z`, `Ctrl+Y` |
| Save to a new file | `Ctrl+S`, `Enter`, then the system's file window |

After a filter or a sort nothing is selected. Press an arrow key to select a cell again.

The status bar at the bottom tells the result:

- In the middle: what happened last, or an error in red. Not every action has a message.
- On the right: the number of rows, hidden columns, the encoding and the delimiter. With a filter it says `Filter result: 7 rows / Total: 999 rows` (필터 결과 7행 / 전체 999행). If it does not, you are looking at every row.

If the columns look wrong, change the delimiter in the toolbar. If characters look broken, change the encoding.

## Be careful

- **Do not discard changes without asking.** If the app says that unsaved changes will be lost, stop and ask your user. They may be their edits, not yours. A `*` in a tab's name means unsaved changes.
- **Typing in the grid changes data.** A letter typed while a cell is selected replaces its value. Open a box with its shortcut first, then type.
- **With a filter on, replace and save cover only the filtered rows** unless you turn that off in the dialog. Hidden columns are saved too.
- **The original file is never changed.** Edits exist only in the window until they are saved to a new file. Remember the folder you chose and tell your user: the app shows only the file name.
- **Do not write to a file that is open here.** On Windows most writes fail, and appending succeeds without the window showing it. Write to a new file and open that.
- **Check the result.** After saving, count the rows of the new file with another tool.

## Good to know

- Search and filter ignore case unless `Aa` is on. The regular expression button `.*` uses Rust syntax, without lookaround or backreferences.
- `=` compares numbers as numbers, so `1` equals `1.0`. Values with leading zeros, such as `007`, are compared as text.
- Files can be UTF-8 or CP949 (EUC-KR). UTF-16 files do not open.
- The app sends nothing over the internet, but a screenshot you take contains your user's data.
