// The bar above the grid: where the selected cell is, and its value, which
// can be changed there. While the grid has the keyboard, the box holds the
// focus with its text marked, so a key typed on a cell replaces the value and
// Korean is composed from the first letter on. Also clearing and pasting cells.
// Uses state, invoke and helpers from the other files.

const cellInput = $("cell-text");
// The cell being edited: { t, gen, view, d, selRow, col, shown, full, typed, over,
// moves, refused }. `shown` is what the box had, which can be cut, and `full` the
// text it started from, null until it arrives. `over` means that the text was
// typed over the old one, which is not read then, and `moves` that the arrow keys
// go to the next cell. `refused` is set once the text could not be written.
let editing = null;
// Texts to go back to after the refused one on screen, as { e, text }.
let refused = [];
let sending = 0; // cells on their way to the document
// Resolves once the last change is in the document: true, or false if it was
// refused, in which case the text is back in the box.
let cellSaved = Promise.resolve(true);

// Confirms what is being typed. False if it cannot be written; whatever was
// about to happen should not go on then.
async function confirmCell() {
  endCell(true);
  for (let last = null; last !== cellSaved; ) {
    last = cellSaved;
    if (!(await last)) return false;
  }
  return true;
}

// Tells the backend whether closing the app would lose something typed.
let toldTyping = false;
function tellTyping() {
  const on = sending > 0 || refused.length > 0 || editing?.typed === true;
  if (on !== toldTyping) invoke("set_typing", { on });
  toldTyping = on;
}

// Shows the selected cell, or the selected column. Moving to another cell
// confirms what was typed.
function paintCell() {
  endCell(true);
  // A row that was not read yet when it was selected; fetchBlock comes back.
  if (state.selected >= 0 && !state.selRow) state.selRow = getRow(source(state.selected));
  const { selRow: row, activeCol: c, selCol } = state;
  const isCell = row !== null && c >= 0;
  const place = state.ext ? selectionSize(selection())
    : isCell ? [tr("cellRow", { row: rowNumber(row.id) }), columnLabel(c)]
    : selCol >= 0 ? [tr("columnSelected", { col: columnLabel(selCol) })] : [];
  $("cell-place").replaceChildren(...place.map((text) => {
    const line = document.createElement("div");
    line.textContent = text;
    line.title = text;
    return line;
  }));
  cellInput.value = isCell ? row.cells[c] ?? "" : "";
  cellInput.readOnly = !isCell;
  if (onCell()) cellInput.select();
  cellInput.scrollTop = 0;
}

// Whether the box holds the focus for the grid.
const onCell = () => !editing && document.activeElement === cellInput;
// Whether keys are meant for the grid.
const onGrid = () => onCell() || [viewport, document.body].includes(document.activeElement);

// Gives the keyboard to the grid.
function focusGrid() {
  if (selection()) cellInput.focus({ preventScroll: true });
  else viewport.focus({ preventScroll: true });
}

// The start of editing the selected cell, or null if that is not possible now.
function newEdit(over) {
  const t = state;
  // Clearing and pasting keep the rows where they are, so typing can go on.
  if ((undoing === t && !(over && filling === t)) || t.id === null || !t.selRow || t.activeCol < 0) return null;
  if (t.applying) { setMessage(tr("editWhileApplying"), true); return null; }
  return {
    t, gen: t.gen, view: t.view, d: t.selected, selRow: t.selRow, col: t.activeCol, shown: cellInput.value,
    full: null, typed: false, over, moves: over, refused: false,
  };
}

// A key typed on the selected cell: what comes takes the place of its value.
function typeOver() {
  const e = newEdit(true);
  if (!e) return false;
  editing = e;
  cellInput.classList.add("editing");
  keepRowInView(e.d);
  scrollToColumn(e.col);
  return true;
}

// How many rows and columns are selected.
function selectionSize({ kind, from, to, cols }) {
  const rows = rowsText(to - from + 1);
  const columns = tr("columns", { n: cols.length });
  return [kind === "cells" ? `${rows} × ${columns}` : kind === "rows" ? rows : columns, tr("selected")];
}

// The shown text can be cut, so the whole cell is fetched first.
async function startCell() {
  if (editing) return;
  const t = state;
  const e = newEdit(false);
  if (!e) { focusGrid(); return; }
  editing = e;
  cellInput.classList.add("editing");
  cellInput.readOnly = true; // until all of the text is there
  cellInput.focus();
  cellInput.setSelectionRange(cellInput.value.length, cellInput.value.length);
  try {
    await cellSaved;
    if (editing !== e) return;
    const full = await invoke("get_cell", { tab: t.id, row: e.selRow.id, col: e.col });
    if (editing !== e) return;
    e.full = full;
    const { selectionStart: from, selectionEnd: to, value } = cellInput;
    if (value !== sameBreaks(full)) {
      cellInput.value = full;
      if (from < value.length) cellInput.setSelectionRange(from, to);
    }
    cellInput.readOnly = false;
    fitCell();
  } catch (error) {
    if (editing !== e) return;
    endCell(false);
    setMessage(errorText(error), true, t);
  }
}

// Grows the box with its text, over the grid.
function fitCell() {
  cellInput.style.height = "";
  if (cellInput.scrollHeight > cellInput.clientHeight) cellInput.style.height = `${cellInput.scrollHeight}px`;
}

// Leaves the box, keeping what was typed if `keep`.
function endCell(keep) {
  if (!editing) return;
  const e = editing;
  const text = cellInput.value;
  editing = null;
  cellInput.classList.remove("editing");
  cellInput.style.height = "";
  cellInput.scrollTop = 0;
  if (document.activeElement === cellInput) {
    cellInput.blur(); // ends Korean composition
    focusGrid();
  }
  scheduleRender(); // the cell showed what was typed
  if (keep && (e.over ? e.refused || e.typed : e.full !== null && text !== sameBreaks(e.full))) {
    cellSaved = saveCell(e, text, cellSaved);
    return;
  }
  if (e.t === state) paintCell();
  if (e.refused) cellSaved = Promise.resolve(!nextRefused());
  tellTyping();
}

// Goes on to the next text that could not be written. False if there is none.
function nextRefused() {
  refused = refused.filter(({ e }) => e.gen === e.t.gen && !e.t.closed);
  if (refused.length === 0) return false;
  const { e, text } = refused.shift();
  resumeCell(e, text);
  return true;
}

async function saveCell(e, text, before) {
  const { t, col } = e;
  const row = e.selRow.id;
  const was = e.over ? e.selRow.cells[col] ?? "" : e.full;
  let r, error;
  sending++;
  tellTyping();
  await before; // the order of the steps to undo
  try {
    r = await invoke("set_cell", { tab: t.id, row, col, old: e.full, text: restoreBreaks(was, text) });
  } catch (err) {
    error = err;
  }
  await mouseReleased;
  sending--;
  if (e.gen !== t.gen || t.closed) {
    tellTyping();
    return true;
  }
  if (!r) {
    e.error = errorText(error);
    if (editing?.refused) refused.push({ e, text }); // one at a time
    else resumeCell(e, text);
    return false;
  }
  takeEdit(t, r);
  showRow(t, r.row, r.rows ? tr("cellChanged", { row: rowNumber(row, t) }) : "");
  const open = editing?.refused || nextRefused();
  tellTyping();
  return !open;
}

// Goes back to a text that could not be written, for the user to change it.
function resumeCell(e, text) {
  // What is being typed by now comes back after this one.
  if (editing?.typed) refused.push({ e: editing, text: cellInput.value });
  editing = null;
  cellInput.blur(); // ends Korean composition
  cellInput.style.height = "";
  if (e.t !== state) activate(e.t);
  const selected = e.view === state.view ? e.d : -1; // else the row is elsewhere by now
  Object.assign(state, { selected, selRow: e.selRow, activeCol: e.col, selCol: -1, ext: null, tabFrom: -1 });
  paintCell();
  editing = e;
  e.moves = false;
  e.refused = true;
  if (selected >= 0) keepRowInView(selected);
  cellInput.classList.add("editing");
  cellInput.readOnly = false;
  cellInput.value = text;
  cellInput.focus();
  fitCell();
  if (e.error) setMessage(e.error, true, e.t);
  tellTyping();
  scheduleRender();
}

// Shows one changed row, keeping the selection and the scroll position.
function showRow(t, { id, cells }, message) {
  // Rows still loading are from before the change.
  t.cacheGen = next();
  t.pending = new Set();
  for (const block of t.cache.values()) {
    const k = block.ids.indexOf(id);
    if (k >= 0) block.rows[k] = cells;
  }
  if (t.selRow && t.selRow.id === id) t.selRow = { id, cells };
  absorbColumns(t, [cells], false);
  if (id === 0) {
    t.header = cells;
    if (t === state) refreshColumnSelect();
  }
  setMessage(message, false, t);
  renderTabs();
  if (t !== state) return;
  if (!editing) paintCell();
  paintButtons();
  render();
}

// A text box turns every line break into "\n".
const sameBreaks = (s) => s.replace(/\r\n?/g, "\n");

// `text`, typed over `old`, with the line breaks of `old` where it is the
// same, and of the same kind where it is new.
function restoreBreaks(old, text) {
  if (!old.includes("\r")) return text;
  const units = old.match(/\r\n|[^]/g);
  const same = (unit, ch) => unit === ch || (ch === "\n" && unit[0] === "\r");
  const most = Math.min(units.length, text.length);
  let head = 0;
  while (head < most && same(units[head], text[head])) head++;
  let tail = 0;
  while (tail < most - head && same(units[units.length - 1 - tail], text[text.length - 1 - tail])) tail++;
  const eol = old.match(/\r\n?|\n/)[0];
  const out = units.slice(0, head).join("")
    + text.slice(head, text.length - tail).replaceAll("\n", eol)
    + units.slice(units.length - tail).join("");
  // Breaks of different kinds can join into one.
  return sameBreaks(out) === text ? out : text;
}

cellInput.addEventListener("focus", () => {
  if (editing) return;
  if (selection()) cellInput.select();
  else viewport.focus({ preventScroll: true });
});
viewport.addEventListener("focus", () => { if (selection()) focusGrid(); });
// Clicking the text edits it where it was clicked.
cellInput.addEventListener("mousedown", () => { if (!editing) startCell(); });
cellInput.addEventListener("blur", () => {
  // Switching to another app is not finishing.
  if (document.hasFocus()) endCell(true);
});
cellInput.addEventListener("input", (e) => {
  if (!editing) return;
  // Undone as far as to the text that was typed over, which can be a cut one.
  if (e.inputType === "historyUndo" && editing.over && cellInput.value === editing.shown) { endCell(false); return; }
  editing.typed = true;
  tellTyping();
  fitCell();
  scheduleRender(); // the cell shows it too
});
cellInput.addEventListener("compositionstart", () => {
  if (onCell() && !typeOver()) { cellInput.blur(); setTimeout(() => { if (onGrid()) focusGrid(); }); }
});
// On a Mac these also come from the menu.
cellInput.addEventListener("copy", (e) => { if (onCell()) { e.preventDefault(); copySelection(); } });
cellInput.addEventListener("cut", (e) => { if (onCell()) e.preventDefault(); });
window.addEventListener("paste", (e) => {
  if (menu.contains(document.activeElement)) hideMenu();
  if (!onGrid() || openDialog()) return;
  e.preventDefault();
  pasteCells(e.clipboardData.getData("text/plain"));
});
// Excel ends a copied cell with a line break that is not part of it.
cellInput.addEventListener("paste", (e) => {
  const text = e.clipboardData.getData("text/plain");
  if (!editing || cellInput.readOnly || !/[\r\n]$/.test(text)) return;
  e.preventDefault();
  shiftEnter = true; // line breaks inside the text stay
  document.execCommand("insertText", false, text.replace(/\r?\n$|\r$/, ""));
  shiftEnter = false;
});
let shiftEnter = false;
cellInput.addEventListener("keydown", (e) => {
  if (!editing) return;
  shiftEnter = e.shiftKey;
  const go = !isEnter(e) || !e.shiftKey ? nextCell(e, editing.moves) : null; // Shift+Enter adds a line
  if (go) { e.preventDefault(); e.stopPropagation(); endCell(true); moveCell(...go); }
  else if (e.key === "Escape") {
    e.stopPropagation();
    // While composing Korean, it only ends the composition.
    if (!e.isComposing && e.keyCode !== 229) {
      e.preventDefault();
      setMessage(""); // why the text was refused no longer matters
      endCell(false);
    }
  }
});
// Where a key goes from the selected cell, as [rows, columns, key]; null if it
// does something else.
function nextCell(e, arrows) {
  if (e.isComposing || e.keyCode === 229 || e.ctrlKey || e.metaKey || e.altKey) return null;
  const back = e.shiftKey ? -1 : 1;
  if (e.key === "Enter") return [back, 0, e.key];
  if (e.key === "Tab") return [0, back, e.key];
  if (!arrows || e.shiftKey) return null;
  return { ArrowUp: [-1, 0], ArrowDown: [1, 0], ArrowLeft: [0, -1], ArrowRight: [0, 1] }[e.key] ?? null;
}

// Selects the cell so many rows and columns on, as far as there are any. Enter
// goes back to the column where Tab was first pressed, to fill in row by row.
function moveCell(rows, columns, key) {
  const { shown } = state.lay;
  const { selected, tabFrom } = state;
  if (selected < 0) return;
  const d = Math.max(0, Math.min(dataRows() - 1, selected + rows));
  // At the last row it stays, so as not to write over what was just typed.
  const activeCol = key === "Enter" && d !== selected && shown.includes(tabFrom) ? tabFrom : state.activeCol;
  const at = shown.indexOf(activeCol);
  const c = at < 0 ? activeCol : shown[Math.max(0, Math.min(shown.length - 1, at + columns))];
  select(d, c);
  if (key === "Tab") state.tabFrom = tabFrom >= 0 ? tabFrom : activeCol;
  keepRowInView(d);
  scrollToColumn(c);
}

// The Enter that ends Korean composition adds no line.
cellInput.addEventListener("beforeinput", (e) => {
  if ((e.inputType === "insertLineBreak" || e.inputType === "insertParagraph") && (onCell() || !shiftEnter)) e.preventDefault();
  else if (onCell() && !typeOver()) e.preventDefault();
});

// Settles when no mouse button is held. Drawing the rows or tabs again while
// one is would take away what was pressed, and the click with it.
let mouseReleased = Promise.resolve();
window.addEventListener("mousedown", (e) => {
  mouseReleased = new Promise((done) => {
    window.addEventListener("mouseup", () => setTimeout(done), { once: true, capture: true });
    setTimeout(done, 1000); // released where the page cannot see it
  });
  // Some buttons work on mousedown, before the box loses the focus.
  if (editing && e.target !== cellInput) endCell(true);
}, true);

// ---------- several cells ----------

let filling = null; // the tab whose cells are being written, which Escape stops

// Writes `values` over `count` rows from display row `from` on, starting over
// where there are fewer values than cells.
async function fillCells({ from, count, cols, values, select: marked }, done) {
  const t = state;
  const { view, selected, activeCol, selCol, ext } = t;
  // Another cell may be chosen or typed into meanwhile, or the filter be gone.
  const canMark = () => marked && view === t.view && editing?.t !== t
    && selected === t.selected && activeCol === t.activeCol && selCol === t.selCol && ext === t.ext;
  await changeDocument(t, async (current) => {
    filling = t;
    const timer = setInterval(async () => {
      const p = await invoke("view_progress", { tab: t.id }).catch(() => null);
      if (filling === t && current() && p?.phase === "replace") {
        setMessage(tr("writing", { pct: Math.floor((100 * p.done) / Math.max(1, p.total)) }), false, t);
      }
    }, 300);
    let r;
    try {
      r = await invoke("fill_cells", { tab: t.id, start: from + (t.view ? 0 : offset(t)), count, cols, values, view: t.view !== null });
    } finally {
      clearInterval(timer);
      if (!r) filling = null;
    }
    if (!current()) { filling = null; return; }
    if (r.rows === 0) { filling = null; setMessage(tr("nothingChanged"), false, t); return; }
    takeEdit(t, r);
    resetCache(t);
    // The selected row is read before the selection moves, so both stay the same row.
    const d = canMark() ? from : t.selected;
    if (d >= 0) {
      const now = await invoke("get_rows", { tab: t.id, start: d + (t.view ? 0 : offset(t)), count: 1, view: t.view !== null }).catch(() => null);
      if (!current()) { filling = null; return; }
      if (canMark()) Object.assign(t, { selected: from, activeCol: cols[0], selCol: -1, ext: { d: from + count - 1, c: cols.at(-1) } });
      if (d === t.selected) t.selRow = now?.ids.length ? { id: now.ids[0], cells: now.rows[0] } : null;
    }
    filling = null;
    setMessage(done, false, t);
    renderTabs();
    if (t === state) { paintButtons(); if (!editing) paintCell(); render(); }
  });
}

// The selection once what was typed is in the document; null if it was refused.
async function settledSelection() {
  const t = state;
  return (await confirmCell()) && t === state && t.id !== null ? selection() : null;
}

async function clearCells() {
  const sel = await settledSelection();
  if (!sel || sel.to < sel.from) return;
  await fillCells({ from: sel.from, count: sel.to - sel.from + 1, cols: sel.cols, values: [[""]] }, tr("cellsCleared"));
}

// The cells in tab-separated text, as spreadsheets and this app copy them.
function readCells(text) {
  if (text === "") return [];
  // The clipboard can change the line breaks, and one cell is copied as it is.
  if (copied && sameBreaks(text) === sameBreaks(copied.text)) {
    if (copied.one) return [[copied.text]];
    text = copied.text;
  }
  const rows = [[]];
  const end = /[\t\r\n]|$/g;
  for (let at = 0; ; ) {
    let to = at;
    if (text[at] === '"') {
      do to = text.indexOf('"', to + 1); while (to > 0 && text[to + 1] === '"' && ++to);
      if (to < 0 || !/^[\t\r\n]?$/.test(text[to + 1] ?? "")) to = at; // a quote like any other letter
    }
    if (to > at) rows.at(-1).push(text.slice(at + 1, to++).replaceAll('""', '"'));
    else {
      end.lastIndex = at;
      to = end.exec(text).index;
      rows.at(-1).push(text.slice(at, to));
    }
    at = to;
    if (at >= text.length) break;
    if (text[at] === "\t") { at++; continue; }
    at += text.startsWith("\r\n", at) ? 2 : 1;
    if (at >= text.length) break; // a line break at the end starts no row
    rows.push([]);
  }
  const width = rows.reduce((n, r) => Math.max(n, r.length), 0);
  return rows.map((r) => [...r, ...Array(width - r.length).fill("")]);
}

// Pastes from the first selected cell on. One cell fills the whole selection,
// and so does a block that fits into a selected block several times.
async function pasteCells(text) {
  const sel = await settledSelection();
  if (!sel) { setMessage(tr("pasteWhere"), true); return; }
  const values = readCells(text);
  if (values.length === 0) { setMessage(tr("pasteNothing"), true); return; }
  const [high, wide] = [values.length, values[0].length];
  const { shown } = state.lay;
  let { from, cols } = sel;
  let count = sel.to - from + 1;
  const one = high === 1 && wide === 1;
  const fits = one || (sel.kind === "cells" && count % high === 0 && cols.length % wide === 0);
  if (!fits) {
    cols = shown.slice(shown.indexOf(cols[0])).slice(0, wide);
    count = high;
    if (from + high > dataRows()) { setMessage(tr("pasteFewRows", { rows: rowsText(from + high - dataRows()) }), true); return; }
    if (cols.length < wide) { setMessage(tr("pasteFewColumns", { columns: tr("columns", { n: wide - cols.length }) }), true); return; }
  }
  if (count < 1) return;
  const done = tr("pasted", { rows: rowsText(count), columns: tr("columns", { n: cols.length }) });
  await fillCells({ from, count, cols, values, select: !fits }, done);
}

// ---------- height of the bar ----------

const CELL_LINE = 18;
const cellBar = $("cell-bar");

function setCellLines(n) {
  const most = Math.max(1, Math.floor((window.innerHeight * 0.4) / CELL_LINE));
  const lines = Math.max(1, Math.min(most, Math.round(n)));
  cellBar.style.setProperty("--lines", lines);
  scheduleRender();
  return lines;
}

$("cell-grip").addEventListener("mousedown", (e) => {
  if (e.button !== 0) return;
  e.preventDefault();
  const startY = e.clientY;
  const startLines = Number(getComputedStyle(cellBar).getPropertyValue("--lines"));
  document.body.classList.add("resizing-rows");
  const move = (ev) => {
    localStorage.setItem("cellLines", setCellLines(startLines + (ev.clientY - startY) / CELL_LINE));
  };
  window.addEventListener("mousemove", move);
  window.addEventListener("mouseup", () => {
    document.body.classList.remove("resizing-rows");
    window.removeEventListener("mousemove", move);
  }, { once: true });
});
$("cell-grip").addEventListener("dblclick", () => {
  localStorage.removeItem("cellLines");
  setCellLines(2);
});
