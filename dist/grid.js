"use strict";
// Grid of the active tab: column layout, virtual rendering, frozen panes,
// selection and keyboard navigation. `state` (the active tab) lives in main.js.

const ROW_H = 24;
const HEAD_H = 28;
const MAX_SCROLL_H = 8_000_000; // browsers cap element height; scale beyond this
const DEFAULT_COL_W = 120;

const $ = (id) => document.getElementById(id);
const viewport = $("viewport");
const canvas = $("canvas");
const head = $("head");
const rowsLayer = $("rows");
let rafQueued = false;

// ---------- column layout ----------

// Recomputes the display order, shown columns and their offsets. Every known
// column appears in `t.order` exactly once; new columns are appended.
function layout(t = state) {
  const known = new Set(t.order);
  for (let c = 0; c < t.widths.length; c++) if (!known.has(c)) t.order.push(c);
  const shown = t.order.filter((c) => !t.hidden.has(c));
  const left = new Map();
  let x = 0;
  for (const c of shown) {
    left.set(c, x);
    x += t.widths[c];
  }
  // Frozen through a column id, so hiding or showing others keeps the edge.
  const edge = t.order.indexOf(t.frozenThrough);
  const frozen = edge < 0 ? [] : shown.filter((c) => t.order.indexOf(c) <= edge);
  const frozenW = frozen.reduce((w, c) => w + t.widths[c], 0);
  t.lay = { shown, left, total: x, frozen, frozenW };
}

// Frozen columns are always drawn; the rest only where they are not hidden
// behind the frozen ones or outside the viewport.
function visibleColumns() {
  const { shown, left, frozen, frozenW } = state.lay;
  const gw = state.gutterW;
  const from = viewport.scrollLeft + gw + frozenW;
  const to = viewport.scrollLeft + viewport.clientWidth;
  const scrolling = [];
  for (const c of shown.slice(frozen.length)) {
    const x = gw + left.get(c);
    if (x + state.widths[c] > from && x <= to) scrolling.push(c);
  }
  return { frozen, scrolling };
}

function cellLeft(c) {
  const x = state.gutterW + state.lay.left.get(c);
  return state.lay.frozen.includes(c) ? x + viewport.scrollLeft : x;
}

// ---------- geometry ----------

// Frozen rows are display rows [0, R) drawn inside the sticky header, so only
// rows from R on scroll.
function geometry() {
  const n = dataRows();
  const frozenRows = Math.min(state.frozenRows, n);
  const m = n - frozenRows;
  const topH = HEAD_H + frozenRows * ROW_H;
  const contentH = m * ROW_H;
  const scaled = contentH > MAX_SCROLL_H;
  const spacerH = (scaled ? MAX_SCROLL_H : contentH) + topH;
  const viewH = Math.max(0, viewport.clientHeight - topH);
  const visible = Math.ceil(viewH / ROW_H) + 1;
  const maxScroll = Math.max(1, spacerH - viewport.clientHeight);
  // At the bottom, show only rows that fit fully so the last row is not cut.
  const maxFirst = Math.max(0, m - Math.max(1, Math.floor(viewH / ROW_H)));
  let first;
  const anchor = state.anchor;
  if (scaled && anchor && anchor.scrollTop === viewport.scrollTop) {
    // Set by scrollToRow: one pixel covers many rows here, so the row it
    // aimed at is kept instead of being derived back from the pixel.
    first = anchor.first;
  } else {
    first = scaled
      ? Math.round((Math.min(viewport.scrollTop, maxScroll) / maxScroll) * maxFirst)
      : Math.floor(viewport.scrollTop / ROW_H);
  }
  first = Math.max(0, Math.min(first, maxFirst));
  return { n, m, frozenRows, topH, scaled, spacerH, viewH, visible, maxScroll, maxFirst, first };
}

// Scrolls so display row `d` is visible.
function scrollToRow(d) {
  const g = geometry();
  const i = d - g.frozenRows;
  const fullRows = Math.max(1, Math.floor(g.viewH / ROW_H));
  if (i >= 0) {
    if (g.scaled) {
      if (i >= g.first && i < g.first + fullRows) { scheduleRender(); return; }
      const first = Math.max(0, Math.min(g.maxFirst, i - 2));
      viewport.scrollTop = g.maxFirst > 0 ? (first / g.maxFirst) * g.maxScroll : 0;
      state.anchor = { first, scrollTop: viewport.scrollTop };
    } else {
      const top = i * ROW_H;
      if (top < viewport.scrollTop || top + ROW_H > viewport.scrollTop + g.viewH) {
        viewport.scrollTop = Math.max(0, top - g.viewH / 3);
      }
    }
  }
  scheduleRender();
}

// Scrolls horizontally so column `c` is not hidden behind the frozen ones.
function scrollToColumn(c) {
  if (c < 0 || state.lay.frozen.includes(c) || !state.lay.left.has(c)) return;
  const x = state.lay.left.get(c);
  const w = state.widths[c];
  const viewW = viewport.clientWidth - state.gutterW - state.lay.frozenW;
  const visLeft = viewport.scrollLeft + state.lay.frozenW;
  if (x < visLeft) viewport.scrollLeft = x - state.lay.frozenW;
  else if (x + w > visLeft + viewW) viewport.scrollLeft = x + w - viewW - state.lay.frozenW;
}

// ---------- render ----------

function scheduleRender() {
  if (rafQueued) return;
  rafQueued = true;
  requestAnimationFrame(() => { rafQueued = false; render(); });
}

const cellText = (text) => text.replace(/\r?\n/g, " ↵ ");

function makeCell(cls, left, width, text) {
  const el = document.createElement("div");
  el.className = cls;
  el.style.left = `${left}px`;
  el.style.width = `${width}px`;
  el.textContent = cellText(text);
  return el;
}

// The pattern for typed text, as the backend matches it: literal, with case
// ignored unless asked. Null if there is nothing to mark: no text, or more than
// a cell shows (2000 characters), where a huge pattern would throw.
function textPattern(value, matchCase) {
  if (!value || value.length > 4000) return null;
  return new RegExp(value.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&"), matchCase ? "gu" : "giu");
}

// The same for a regular expression. The backend uses Rust regex; JS reads
// most of it the same way. Where it cannot, null: no mark beats a wrong one,
// as JS without the u flag would read e.g. \pL as the letters "pL".
function regexPattern(value, matchCase) {
  if (!value) return null;
  let src = value;
  let flags = matchCase ? "gu" : "giu";
  if (src.startsWith("(?i)")) { src = src.slice(4); flags = "giu"; }
  try { return new RegExp(src, flags); } catch { return null; }
}

const searchPattern = () =>
  ($("search-regex").checked ? regexPattern : textPattern)($("search").value, $("search-case").checked);

// [start, end, class] for every match of `re` in `text`.
function occurrences(text, re, cls) {
  const out = [];
  if (!re) return out;
  for (const m of text.matchAll(re)) {
    if (m[0]) out.push([m.index, m.index + m[0].length, cls]);
  }
  return out;
}

// What the applied filter matched in column `c`: the matching text for
// contains and regex, the whole cell for a comparison every row meets.
function filterRanges(text, c) {
  if (!state.view || text === "") return [];
  const out = [];
  for (const f of state.view.marks) {
    if (f.col !== null && f.col !== c) continue;
    if (f.whole) return [[0, text.length, "f"]];
    // Conditions can match overlapping text, which is marked once.
    out.push(...outside(occurrences(text, f.re, "f"), out));
    out.sort((a, b) => a[0] - b[0]);
  }
  return out;
}

const LEAD_CHARS = 6; // context kept before a match that had to be moved into view
const ruler = document.createElement("canvas").getContext("2d");

// Where to start drawing `text` so that `range` fits in column `c`: 0 unless
// the match would be clipped by the right edge.
function clipStart(text, range, c) {
  if (!ruler.letterFont) ruler.font = ruler.letterFont = getComputedStyle(viewport).font;
  const room = state.widths[c] - 18;
  if (ruler.measureText(text.slice(0, range[1])).width <= room) return 0;
  return Math.max(0, range[0] - LEAD_CHARS);
}

// The parts of `ranges` that no range in `over` covers.
function outside(ranges, over) {
  const out = [];
  for (const [s, e, cls] of ranges) {
    let pos = s;
    for (const [a, b] of over) {
      if (b <= pos) continue;
      if (a >= e) break;
      if (a > pos) out.push([pos, a, cls]);
      pos = b;
    }
    if (pos < e) out.push([pos, e, cls]);
  }
  return out;
}

// Fills `el` with `text`, wrapping search hits and filter matches in <mark>.
// Where the two overlap the search hit wins. A long cell starts just before
// its first match, or the match would sit out of sight past the cell edge.
function fillHighlighted(el, text, query, c) {
  const shown = cellText(text);
  const found = occurrences(shown, query, "");
  const filtered = filterRanges(shown, c);
  if (found.length === 0 && filtered.length === 0) {
    el.textContent = shown;
    return;
  }
  el.classList.add(found.length > 0 ? "hit" : "fhit");
  let pos = clipStart(shown, found[0] ?? filtered[0], c);
  const ranges = [...found, ...outside(filtered, found)].sort((a, b) => a[0] - b[0]);
  el.textContent = pos > 0 ? "…" : "";
  for (const [s, e, cls] of ranges) {
    if (s < pos) continue;
    if (s > pos) el.append(shown.slice(pos, s));
    const m = document.createElement("mark");
    if (cls) m.className = cls;
    m.textContent = shown.slice(s, e);
    el.append(m);
    pos = e;
  }
  if (pos < shown.length) el.append(shown.slice(pos));
}

function headerCell(c) {
  const frozen = state.lay.frozen;
  let cls = "hcell";
  if (frozen.includes(c)) cls += " frozen";
  if (c === frozen.at(-1)) cls += " frozen-edge";
  if (c === state.selCol) cls += " colsel";
  const filters = state.view ? state.view.marks.filter((f) => f.col === c) : [];
  if (filters.length > 0) cls += " filtered";
  const h = makeCell(cls, cellLeft(c), state.widths[c], columnLabel(c));
  h.dataset.col = c;
  if (filters.length > 0) {
    h.title = tr("filterTip", { label: filters.map((f) => `${opLabel(f.op)} ${f.value}`).join(", ") });
  }
  const sorted = state.sort && state.sort.col === c;
  const sortBtn = document.createElement("span");
  sortBtn.className = sorted ? "sortbtn on" : "sortbtn";
  sortBtn.textContent = sorted ? (state.sort.desc ? "▼" : "▲") : "▲";
  sortBtn.title = tr("sortButton.tip");
  const grip = document.createElement("div");
  grip.className = "grip";
  grip.title = tr("grip.tip");
  h.append(sortBtn, grip);
  return h;
}

function buildRow(d, top, cols, width, query) {
  const row = getRow(source(d));
  const el = document.createElement("div");
  el.className = d === state.selected ? "row selected" : "row";
  el.style.top = `${top}px`;
  el.style.width = `${width}px`;
  el.dataset.row = d;
  if (row) {
    const frozen = state.lay.frozen;
    for (const c of cols) {
      let cls = "cell";
      if (frozen.includes(c)) cls += " frozen";
      if (c === frozen.at(-1)) cls += " frozen-edge";
      if (c === state.selCol) cls += " colsel";
      if (d === state.selected && c === state.activeCol) cls += " active";
      const cell = makeCell(cls, cellLeft(c), state.widths[c], "");
      fillHighlighted(cell, row.cells[c] ?? "", query, c);
      cell.dataset.col = c;
      el.append(cell);
    }
  }
  const num = row ? rowNumber(row.id).toLocaleString() : "...";
  el.append(makeCell("cell gutter", viewport.scrollLeft, state.gutterW, num));
  return el;
}

function render() {
  const g = geometry();
  const gw = state.gutterW;
  const totalW = gw + state.lay.total;
  const width = Math.max(totalW, viewport.clientWidth);
  const query = searchPattern();
  $("empty").style.display = state.path ? "none" : "flex";
  canvas.style.height = `${g.spacerH}px`;
  canvas.style.width = `${width}px`;
  head.style.width = `${width}px`;
  head.style.height = `${g.topH}px`;
  $("filter-bar").classList.toggle("active", state.view !== null);

  const { frozen, scrolling } = visibleColumns();
  const cols = [...scrolling, ...frozen]; // frozen last so they paint on top

  const headFrag = document.createDocumentFragment();
  for (const c of cols) headFrag.append(headerCell(c));
  if (state.path) headFrag.append(makeCell("hcell gutter", viewport.scrollLeft, gw, "#"));
  for (let d = 0; d < g.frozenRows; d++) {
    const el = buildRow(d, HEAD_H + d * ROW_H, cols, width, query);
    el.classList.add("pinned");
    if (d === g.frozenRows - 1) el.classList.add("pinned-edge");
    headFrag.append(el);
  }
  head.replaceChildren(headFrag);

  rowsLayer.style.top = `${(g.scaled ? viewport.scrollTop : g.first * ROW_H) + g.topH}px`;
  rowsLayer.style.width = `${totalW}px`;
  const frag = document.createDocumentFragment();
  const last = Math.min(g.m, g.first + g.visible);
  for (let i = g.first; i < last; i++) {
    frag.append(buildRow(g.frozenRows + i, (i - g.first) * ROW_H, cols, width, query));
  }
  rowsLayer.replaceChildren(frag);
}

// ---------- selection ----------

// `row` can be passed when the caller has it and the cache may not.
function select(d, col, row = d >= 0 ? getRow(source(d)) : null) {
  state.selected = d;
  state.selRow = row;
  state.activeCol = col;
  if (col >= 0) state.selCol = -1;
  paintInspector();
  scheduleRender();
}

// The bottom panel: the selected cell in full, or the selected column.
function paintInspector() {
  const { selRow: row, activeCol: c, selCol } = state;
  $("inspector").textContent = row && c >= 0
    ? tr("inspectCell", { row: rowNumber(row.id), col: columnLabel(c), value: row.cells[c] ?? "" })
    : selCol >= 0 ? tr("columnSelected", { col: columnLabel(selCol) }) : "";
}

// Header click: selects the whole column and makes it the filter target.
function selectColumn(c) {
  state.selCol = c;
  clearSelection(state);
  if (takesColumn()) setFilterColumn(c);
  scheduleRender();
}

// Arrow keys, PageUp/PageDown, Home/End (columns), Ctrl+Home/End (rows).
function navigate(e) {
  const n = dataRows();
  if (n === 0) return false;
  const shown = state.lay.shown;
  const g = geometry();
  const page = Math.max(1, Math.floor(g.viewH / ROW_H) - 1);
  let d = state.selected >= 0 ? state.selected : g.frozenRows + g.first;
  let pos = shown.indexOf(state.activeCol);
  const mod = e.ctrlKey || e.metaKey;
  switch (e.key) {
    case "ArrowDown": d += mod ? n : 1; break;
    case "ArrowUp": d -= mod ? n : 1; break;
    case "PageDown": d += page; break;
    case "PageUp": d -= page; break;
    case "ArrowRight": pos = mod ? shown.length - 1 : pos + 1; break;
    case "ArrowLeft": pos = mod ? 0 : Math.max(0, pos - 1); break;
    case "Home": if (mod) { d = 0; viewport.scrollTop = 0; } else pos = 0; break;
    case "End": if (mod) d = n - 1; else pos = shown.length - 1; break;
    default: return false;
  }
  d = Math.max(0, Math.min(n - 1, d));
  pos = Math.max(-1, Math.min(shown.length - 1, pos));
  const col = pos >= 0 ? shown[pos] : -1;
  select(d, col);
  scrollToRow(d);
  scrollToColumn(col);
  return true;
}

// ---------- header and cell mouse ----------

function gripColumn(e) {
  if (!e.target.closest(".grip")) return -1;
  return Number(e.target.closest(".hcell").dataset.col);
}

// Double-clicking a grip fits the column to the rows loaded so far.
head.addEventListener("dblclick", (e) => {
  const c = gripColumn(e);
  if (c < 0) return;
  let w = 8 * displayLength(columnLabel(c)) + 48;
  for (const block of state.cache.values()) {
    for (const row of block.rows) if (row[c] !== undefined) w = Math.max(w, 24 + 8 * displayLength(row[c]));
  }
  state.widths[c] = Math.min(800, Math.max(40, w));
  layout();
  scheduleRender();
});

head.addEventListener("mousedown", (e) => {
  if (e.button !== 0 || e.target.closest(".row")) return;
  const cell = e.target.closest(".hcell");
  if (!cell || cell.dataset.col === undefined) return;
  const c = Number(cell.dataset.col);
  if (e.target.closest(".sortbtn")) { toggleSort(c); return; }
  if (gripColumn(e) < 0) { selectColumn(c); return; }
  e.preventDefault();
  if (e.detail > 1) return; // second click of a double-click
  const t = state;
  const startX = e.clientX;
  const startW = t.widths[c];
  // Keep the resize cursor while dragging outside the grip.
  document.body.classList.add("resizing");
  const move = (ev) => {
    t.widths[c] = Math.max(30, startW + ev.clientX - startX);
    layout(t);
    scheduleRender();
  };
  const up = () => {
    document.body.classList.remove("resizing");
    window.removeEventListener("mousemove", move);
    window.removeEventListener("mouseup", up);
  };
  window.addEventListener("mousemove", move);
  window.addEventListener("mouseup", up);
});

// Rows live both in the scrolling layer and (frozen) in the header.
function rowTarget(e) {
  const rowEl = e.target.closest(".row");
  if (!rowEl) return null;
  const cellEl = e.target.closest(".cell");
  const col = cellEl && cellEl.dataset.col !== undefined ? Number(cellEl.dataset.col) : -1;
  return { d: Number(rowEl.dataset.row), col };
}

viewport.addEventListener("click", (e) => {
  const hit = rowTarget(e);
  if (hit) select(hit.d, hit.col);
});
