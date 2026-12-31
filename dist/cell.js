// The bar above the grid: where the selected cell is, and its value, which
// can be changed there. Uses state, invoke and helpers from the other files.

const cellInput = $("cell-text");
// The cell being edited: { t, gen, view, d, selRow, col, full, typed }. `full` is the
// text it started from, null until it arrives.
let editing = null;
// Resolves once the last change is in the document: true, or false if it was
// refused, in which case the text is back in the box.
let cellSaved = Promise.resolve(true);

// Confirms what is being typed. False if it cannot be written; whatever was
// about to happen should not go on then.
function confirmCell() {
  endCell(true);
  return cellSaved;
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
  cellInput.scrollTop = 0;
}

// How many rows and columns are selected.
function selectionSize({ kind, from, to, cols }) {
  const rows = rowsText(to - from + 1);
  const columns = tr("columns", { n: cols.length });
  return [kind === "cells" ? `${rows} × ${columns}` : kind === "rows" ? rows : columns, tr("selected")];
}

// The shown text can be cut, so the whole cell is fetched first.
async function startCell() {
  const t = state;
  if (editing) return;
  if (undoing) { viewport.focus({ preventScroll: true }); return; }
  if (t.id === null || !t.selRow || t.activeCol < 0 || t.applying) {
    viewport.focus({ preventScroll: true });
    if (t.applying) setMessage(tr("editWhileApplying"), true);
    return;
  }
  const e = (editing = { t, gen: t.gen, view: t.view, d: t.selected, selRow: t.selRow, col: t.activeCol, full: null, typed: false });
  cellInput.classList.add("editing");
  try {
    await cellSaved;
    if (editing !== e) return;
    const full = await invoke("get_cell", { tab: t.id, row: e.selRow.id, col: e.col });
    if (editing !== e) return;
    e.full = full;
    const { selectionStart: from, selectionEnd: to } = cellInput;
    if (cellInput.value !== sameBreaks(full)) {
      cellInput.value = full;
      cellInput.setSelectionRange(from, to);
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
  cellInput.readOnly = true;
  cellInput.classList.remove("editing");
  cellInput.style.height = "";
  cellInput.scrollTop = 0;
  if (document.activeElement === cellInput) viewport.focus({ preventScroll: true });
  if (e.full !== null && keep && text !== sameBreaks(e.full)) {
    cellSaved = saveCell(e, text);
    return;
  }
  if (e.full !== null) cellSaved = Promise.resolve(true);
  if (e.typed) invoke("set_typing", { on: false });
  if (e.t === state) paintCell();
}

async function saveCell(e, text) {
  const { t, col } = e;
  const row = e.selRow.id;
  let r, error;
  try {
    r = await invoke("set_cell", { tab: t.id, row, col, old: e.full, text: restoreBreaks(e.full, text) });
  } catch (err) {
    error = err;
  }
  await mouseReleased;
  if (e.gen !== t.gen || t.closed) {
    invoke("set_typing", { on: false });
    return true;
  }
  if (!r) {
    resumeCell(e, text);
    setMessage(errorText(error), true, t);
    return false;
  }
  takeEdit(t, r);
  if (e.typed) invoke("set_typing", { on: false });
  showRow(t, r.row, tr("cellChanged", { row: rowNumber(row, t) }));
  return true;
}

// Goes back to a text that could not be written, for the user to change it.
function resumeCell(e, text) {
  editing = null; // at most an edit waiting for this one
  if (e.t !== state) activate(e.t);
  const selected = e.view === state.view ? e.d : -1; // else the row is elsewhere by now
  Object.assign(state, { selected, selRow: e.selRow, activeCol: e.col, selCol: -1, ext: null });
  paintCell();
  editing = e;
  cellInput.classList.add("editing");
  cellInput.readOnly = false;
  cellInput.value = text;
  cellInput.focus();
  fitCell();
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

cellInput.addEventListener("focus", startCell);
cellInput.addEventListener("blur", () => {
  // Switching to another app is not finishing.
  if (document.hasFocus()) endCell(true);
});
cellInput.addEventListener("input", () => {
  if (!editing) return;
  if (!editing.typed) { editing.typed = true; invoke("set_typing", { on: true }); }
  fitCell();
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
  if (isEnter(e) && !e.shiftKey) { e.preventDefault(); endCell(true); }
  else if (e.key === "Escape") {
    e.stopPropagation();
    // While composing Korean, it only ends the composition.
    if (!e.isComposing && e.keyCode !== 229) {
      e.preventDefault();
      endCell(false);
      setMessage(""); // why the text was refused no longer matters
    }
  }
});
// The Enter that ends Korean composition adds no line.
cellInput.addEventListener("beforeinput", (e) => {
  if ((e.inputType === "insertLineBreak" || e.inputType === "insertParagraph") && !shiftEnter) e.preventDefault();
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
