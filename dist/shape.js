"use strict";
// Deleting and adding rows and columns. The backend counts the rest anew, so
// everything the page keeps per column is renumbered.

// Runs a change of the active tab's document. Whatever comes next waits for
// it, as it does for a typed cell.
async function changeDocument(t, run) {
  // A cell that was just opened again would be written by its old number.
  if (t.id === null || undoing || rBusy || editing) return;
  if (t.applying) { setMessage(tr("editWhileApplying"), true, t); return; }
  undoing = t;
  hideMenu();
  // Rows still loading would come with other columns than the page has.
  t.cacheGen = next();
  t.pending = new Set();
  const { gen } = t;
  const work = async () => {
    try {
      await run(() => gen === t.gen);
    } catch (e) {
      if (gen === t.gen) setMessage(errorText(e), true, t);
    } finally {
      undoing = null;
      if (state.selected >= 0 && !state.selRow && !editing) paintCell();
      scheduleRender(); // reads the rows that were held back
    }
    return true;
  };
  cellSaved = work();
  await cellSaved;
}

// The active tab once a typed cell is saved and any change under way is done;
// null if columns named before are no longer the same ones.
async function settled() {
  const t = state;
  const { gen, colGen } = t;
  return (await confirmCell()) && t === state && gen === t.gen && colGen === t.colGen ? t : null;
}

// Takes over what the backend says about the document after a change.
function takeEdit(t, r) {
  t.edits = { undo: r.undo, redo: r.redo, dirty: r.dirty };
  if (r.redo === 0) t.recuts = [];
  t.totalRows = r.total;
  t.header = r.first;
  if (t.view && r.shown !== null) t.view.count = r.shown;
}

async function deleteRows() {
  if (!(await confirmCell())) return;
  const t = state;
  const sel = selection();
  if (!sel || sel.to < sel.from) return;
  const count = sel.to - sel.from + 1;
  const request = { tab: t.id, start: source(sel.from), count, view: t.view !== null };
  await changeDocument(t, async (current) => {
    const r = await invoke("delete_rows", request);
    if (!current()) return;
    takeEdit(t, r);
    afterEdit(t, tr("rowsDeleted", { rows: rowsText(count) }));
    // The next row takes the place, to go on from there.
    if (t === state && dataRows() > 0) select(Math.min(sel.from, dataRows() - 1), -1);
  });
}

// Whether the filter or sort shown needs one of `cols`; says so if it does.
function isUsed(cols) {
  const used = (state.applied?.conditions ?? []).map((f) => f.col).filter((c) => c !== "").map(Number);
  if (state.sort) used.push(state.sort.col);
  const busy = used.find((c) => cols.includes(c));
  if (busy !== undefined) setMessage(tr("deleteUsedColumn", { col: columnLabel(busy) }), true);
  return busy !== undefined;
}

async function deleteColumns(picked = null) {
  const t = await settled();
  if (!t) return;
  const sel = selection();
  if (!picked && !sel) return;
  const cols = [...(picked ?? sel.cols)].sort((a, b) => a - b);
  if (cols.length >= t.lay.shown.length) { setMessage(tr("deleteAllColumns"), true); return; }
  if (isUsed(cols)) return;
  await changeDocument(t, async (current) => {
    const r = await invoke("delete_columns", { tab: t.id, cols });
    if (!current()) return;
    const place = t.lay.shown.findIndex((c) => cols.includes(c));
    cutColumns(t, cols);
    takeEdit(t, r);
    afterEdit(t, tr("columnsDeleted", { columns: tr("columns", { n: cols.length }) }));
    // The next column takes the place, to go on from there.
    if (t !== state) return;
    t.selCol = t.lay.shown[Math.min(place, t.lay.shown.length - 1)];
    paintCell();
  });
}

// Ctrl+-: rows or columns, whichever are selected as a whole.
function deleteSelected() {
  const kind = selection()?.kind;
  if (kind === "rows") deleteRows();
  else if (kind === "cols") deleteColumns();
  else setMessage(tr("deleteWhat"), true);
}

// Adds as many empty rows as are selected, above or below them. With a filter
// or sort they go next to the same row there and in the document.
async function addRows(below) {
  if (!(await confirmCell())) return;
  const t = state;
  const sel = selection();
  const none = isBare();
  if (!none && (!sel || sel.to < sel.from)) return;
  const count = none ? 1 : sel.to - sel.from + 1;
  const after = none || below;
  const request = { tab: t.id, at: none ? 0 : source(below ? sel.to : sel.from), after, count, view: t.view !== null };
  await changeDocument(t, async (current) => {
    const r = await invoke("add_rows", request);
    if (!current()) return;
    const col = t.selCol >= 0 ? -1 : t.activeCol;
    takeEdit(t, r);
    afterEdit(t, tr("rowsAdded", { rows: rowsText(count) }));
    if (t !== state) return;
    const d = none ? 0 : below ? sel.to + 1 : sel.from;
    select(d, col);
    keepRowInView(d);
  });
}

// Whether the document has nothing but its column names, so no row to select.
const isBare = () => state.id !== null && !state.view && state.totalRows > 0 && dataRows() === 0;

// Where the column being named in the dialog goes.
let newColumn = null;

// Adds a column left or right of column `c`, asking for its name if columns
// have one.
async function addColumn(c, right) {
  const t = await settled();
  if (!t) return;
  if (t.applying) { setMessage(tr("editWhileApplying"), true); return; }
  newColumn = { t, c, right, colGen: t.colGen };
  if (!t.headerOn) { insertColumn(null); return; }
  $("column-name").value = "";
  columnNote("");
  if (!$("column-dialog").open) $("column-dialog").showModal();
}

function columnNote(text) {
  $("column-note").textContent = text;
  $("column-note").className = "save-note error";
}

// The column goes next to `c` in the file and on screen.
async function insertColumn(name) {
  const { t, c, right, colGen } = newColumn;
  // An undo pressed just before has given the columns other numbers.
  if (colGen !== t.colGen) { $("column-dialog").close(); return; }
  const at = right ? c + 1 : c;
  await changeDocument(t, async (current) => {
    let r;
    try {
      r = await invoke("add_column", { tab: t.id, at, name });
    } catch (e) {
      // The dialog stays open, so the name can be changed.
      if (!$("column-dialog").open) throw e;
      columnNote(errorText(e));
      return;
    }
    if (!current()) return;
    $("column-dialog").close();
    renumberColumns(t, (x) => (x >= at ? x + 1 : x));
    t.widths[at] = Math.max(DEFAULT_COL_W, Math.min(360, nameWidth(name ?? "")));
    t.order.splice(t.order.indexOf(right ? c : c + 1) + (right ? 1 : 0), 0, at);
    layout(t);
    takeEdit(t, r);
    t.cuts.push({ added: at, undo: r.undo });
    afterEdit(t, tr("columnAdded"));
    if (t === state) { selectColumn(at); scrollToColumn(at); }
  });
}

$("column-ok").addEventListener("click", () => insertColumn($("column-name").value));
$("column-cancel").addEventListener("click", () => $("column-dialog").close());
$("column-name").addEventListener("input", () => columnNote(""));
onEnter("column-name", () => insertColumn($("column-name").value));

// Ctrl+Shift+=: above the selected rows or left of the selected columns.
function addSelected() {
  const sel = selection();
  if (sel?.kind === "rows" || isBare()) addRows(false);
  else if (sel?.kind === "cols") addColumn(sel.cols[0], false);
  else setMessage(tr("addWhat"), true);
}

// ---------- column numbers ----------

// `to` gives the new number of a column, or -1 if it is gone.
function renumberColumns(t, to) {
  t.colGen++;
  $("r-col").value = ""; // the replace dialog starts with the column used last
  const widths = [];
  t.widths.forEach((w, c) => { if (to(c) >= 0) widths[to(c)] = w; });
  // The frozen part ends at the last of its columns that stays.
  const edge = t.order.slice(0, t.order.indexOf(t.frozenThrough) + 1).findLast((c) => to(c) >= 0);
  const moved = (list) => list.map(to).filter((c) => c >= 0);
  Object.assign(t, {
    widths, order: moved(t.order), hidden: new Set(moved([...t.hidden])),
    frozenThrough: edge === undefined ? -1 : to(edge),
  });
  const conditions = [...t.filters, ...(t.applied?.conditions ?? [])];
  for (const f of conditions) if (f.col !== "") f.col = to(Number(f.col)) >= 0 ? String(to(Number(f.col))) : "";
  for (const mark of t.view?.marks ?? []) if (mark.col !== null) mark.col = to(mark.col);
  if (t.sort) t.sort = { ...t.sort, col: to(t.sort.col) };
}

// Takes `cols` (in order) out of what is kept per column, and remembers it
// for undo.
function cutColumns(t, cols) {
  const gone = new Set(cols);
  const kept = t.order
    .map((c, i) => ({ c, after: t.order[i - 1], width: t.widths[c], hidden: t.hidden.has(c) }))
    .filter(({ c }) => gone.has(c));
  const frozen = t.frozenThrough;
  renumberColumns(t, (c) => (gone.has(c) ? -1 : c - cols.filter((g) => g < c).length));
  t.cuts.push({ cols, kept, frozen, frozenNow: t.frozenThrough });
  layout(t);
}

// Whether the next undo takes out a column that the filter or sort needs.
function undoNeedsColumn(t) {
  const last = t.cuts.at(-1);
  return last?.added !== undefined && last.undo === t.edits.undo && isUsed([last.added]);
}

// The same for the next step to do again, if that takes out columns.
function redoNeedsColumn(t) {
  const last = t.recuts.at(-1);
  return last?.cols !== undefined && last.redo === t.edits.redo && isUsed(last.cols);
}

// Does the last deletion or addition of columns again; returns how many.
function redoColumns(t, r) {
  const { cols, added, place, width } = t.recuts.pop();
  if (cols) { cutColumns(t, cols); return cols.length; }
  renumberColumns(t, (c) => (c >= added ? c + 1 : c));
  t.widths[added] = width;
  t.order.splice(place, 0, added);
  layout(t);
  t.cuts.push({ added, undo: r.undo });
  return 1;
}

// Undoes the last deletion or addition of columns; returns how many.
function undoColumns(t, r) {
  const { added, cols } = t.cuts.at(-1);
  if (added === undefined) {
    t.recuts.push({ cols, redo: r.redo });
    return pasteColumns(t);
  }
  t.recuts.push({ added, place: t.order.indexOf(added), width: t.widths[added], redo: r.redo });
  t.cuts.pop();
  renumberColumns(t, (c) => (c === added ? -1 : c > added ? c - 1 : c));
  layout(t);
  return 1;
}

// Puts back the columns that were last taken out.
function pasteColumns(t) {
  const { cols, kept, frozen, frozenNow } = t.cuts.pop();
  const sameEdge = t.frozenThrough === frozenNow;
  renumberColumns(t, (c) => cols.reduce((n, gone) => (n >= gone ? n + 1 : n), c));
  for (const { c, after, width, hidden } of kept) {
    t.widths[c] = width;
    t.order.splice(t.order.indexOf(after) + 1, 0, c);
    if (hidden) t.hidden.add(c);
  }
  if (sameEdge) t.frozenThrough = frozen;
  layout(t);
  return cols.length;
}
