"use strict";
// Deleting rows and columns. The backend leaves them out from then on and
// counts the rest anew, so everything the page keeps per column is renumbered.

// Runs a change of the active tab's document. Whatever comes next waits for
// it, as it does for a typed cell.
async function changeDocument(t, run) {
  // A cell that was just opened again would be written by its old number.
  if (t.id === null || undoing || rBusy || editing) return;
  if (t.applying) { setMessage(tr("editWhileApplying"), true, t); return; }
  undoing = true;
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
      undoing = false;
      scheduleRender(); // reads the rows that were held back
    }
    return true;
  };
  cellSaved = work();
  await cellSaved;
}

// Takes over what the backend says about the document after a change.
function takeEdit(t, r) {
  t.edits = { undo: r.undo, dirty: r.dirty };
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

async function deleteColumns(picked = null) {
  if (!(await confirmCell())) return;
  const t = state;
  const sel = selection();
  if (!picked && !sel) return;
  const cols = [...(picked ?? sel.cols)].sort((a, b) => a - b);
  if (cols.length >= t.lay.shown.length) { setMessage(tr("deleteAllColumns"), true); return; }
  const used = (t.applied?.conditions ?? []).map((f) => f.col).filter((c) => c !== "").map(Number);
  if (t.sort) used.push(t.sort.col);
  const busy = used.find((c) => cols.includes(c));
  if (busy !== undefined) { setMessage(tr("deleteUsedColumn", { col: columnLabel(busy) }), true); return; }
  await changeDocument(t, async (current) => {
    const r = await invoke("delete_columns", { tab: t.id, cols });
    if (!current()) return;
    cutColumns(t, cols);
    takeEdit(t, r);
    afterEdit(t, tr("columnsDeleted", { columns: tr("columns", { n: cols.length }) }));
  });
}

// Ctrl+-: rows or columns, whichever are selected as a whole.
function deleteSelected() {
  const kind = selection()?.kind;
  if (kind === "rows") deleteRows();
  else if (kind === "cols") deleteColumns();
  else setMessage(tr("deleteWhat"), true);
}

// ---------- column numbers ----------

// `to` gives the new number of a column, or -1 if it is gone.
function renumberColumns(t, to) {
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
