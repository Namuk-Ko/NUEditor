"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const BLOCK = 200;              // rows per fetch
const CACHE_CHARS = 40_000_000; // LRU budget per tab, in decoded characters

// One counter for every generation number, so values never repeat across
// tabs and a stale response can be told apart by comparing numbers.
let seq = 0;
const next = () => ++seq;

function blankTab() {
  return {
    id: null,         // backend tab id, set once open_file returns
    path: null,
    closed: false,
    gen: 0,           // bumps on every (re)open
    told: null,       // "changed" or "gone" once the user knows the file changed outside; see outside.js
    colGen: 0,        // bumps when columns get other numbers; see shape.js
    cacheGen: next(), // bumps whenever the row source changes
    totalRows: 0,     // records in the file, including the header row
    cache: new Map(),
    cacheChars: 0,
    pending: new Set(),
    widths: [],
    order: [],        // display order of columns (display-only, file untouched)
    hidden: new Set(),
    frozenThrough: -1, // columns up to this one (display order) stay pinned
    anchor: null,     // scroll target kept by scrollToRow in scaled mode
    frozenRows: 0,    // leading display rows pinned under the header
    lay: { shown: [], left: new Map(), total: 0, frozen: [], frozenW: 0 },
    header: null,
    gutterW: 72,
    selected: -1,     // display row index
    selRow: null,     // { id, cells } of the selected row
    activeCol: -1,
    tabFrom: -1,      // column where Tab was first pressed, see moveCell
    ext: null,        // { d, c } the other end of the selection, see select.js
    reveal: false,    // scroll to the selection when the tab is shown again
    findGen: 0,       // bumps with every search, so only the last one counts
    selCol: -1,       // column selected by a header click
    view: null,       // { count, marks } while a filter/sort is active
    applied: null,    // filter behind the view; `filters` is what the bar shows
    viewGen: 0,       // bumps when a pending filter result must be ignored
    sort: null,       // { col, desc }
    applying: false,
    headerOn: true,
    quoteAware: true,
    encoding: "",     // "utf8" or "cp949" if the user chose one, else detected
    delim: "",        // delimiter text, or "" to detect
    notice: null,     // { suggestion } while the delimiter looks wrong
    noticeOff: false, // the user chose to keep the delimiter
    delimUsed: ",",   // delimiter the file was read with
    enc: "UTF-8",
    bom: false,
    delimText: null,  // what was typed for a custom delimiter, null for a preset
    dropped: false,   // reopening removed a filter or sort
    size: 0,
    filters: [blankCondition()], // conditions in the bar, applied or not
    filterAny: false, // one condition is enough
    filterCur: 0,     // the condition last used
    scrollTop: 0,
    scrollLeft: 0,
    msg: "",
    msgError: false,
    progress: 0,
    edits: { undo: 0, redo: 0, dirty: false }, // steps to undo and to do again; unsaved changes
    cuts: [],         // columns deleted or added, for undo; see shape.js
    recuts: [],       // the same for steps undone, to do again
  };
}

let tabs = [];
let state = blankTab(); // the active tab

const offset = (t = state) => (t.headerOn && t.totalRows > 0 ? 1 : 0);
const dataRows = () => (state.view ? state.view.count : Math.max(0, state.totalRows - offset()));
// Index into the current row source: a view position, or a row.
const source = (d) => (state.view ? d : d + offset());

function setMessage(text, isError = false, t = state) {
  t.msg = text;
  t.msgError = isError;
  if (t === state) paintStatus();
}

function setProgress(pct, t = state) {
  t.progress = pct;
  if (t === state) $("progress-bar").style.width = `${pct}%`;
}

function paintStatus() {
  const el = $("st-msg");
  el.textContent = state.msg;
  el.classList.toggle("error", state.msgError);
  $("st-file").textContent = state.path || tr("noFile");
  $("st-file").title = state.path || "";
  $("st-meta").textContent = $("st-meta").title = metaText(state);
  $("progress-bar").style.width = `${state.progress}%`;
}

// Syncs every control outside the grid with the active tab.
function paintChrome() {
  paintStatus();
  $("opt-header").checked = state.headerOn;
  $("opt-quote").checked = state.quoteAware;
  $("opt-enc").value = state.encoding;
  paintDelimiter();
  paintButtons();
  paintNotice();
  paintFilters();
  paintCell();
  renderTabs();
}

// Buttons that would do nothing right now are disabled.
function paintButtons() {
  const ready = state.totalRows > 0;
  for (const id of ["btn-find", "btn-prev"]) $(id).disabled = !ready;
  $("btn-apply").disabled = !ready; // works while applying, with the new conditions
  for (const id of ["btn-save", "btn-clear", "btn-replace", "btn-join"]) $(id).disabled = !ready || state.applying;
  $("btn-undo").disabled = state.applying || state.edits.undo === 0;
  $("btn-redo").disabled = state.applying || state.edits.redo === 0;
  $("opt-header").disabled = state.applying;
  // How to read a file is chosen for the open one.
  for (const id of ["opt-quote", "opt-delim", "opt-enc"]) $(id).disabled = state.path === null;
  paintPending();
}

// Size, rows without the header, and how the file was read.
function metaText(t) {
  if (t.totalRows === 0) return "";
  const total = rowsText(t.totalRows - offset(t));
  return tr("meta", {
    // Searching and sorting replace the message that told it.
    rows: t.view?.filtered ? tr("filteredRows", { rows: rowsText(t.view.count), total }) : total,
    hidden: t.hidden.size > 0 ? ` | ${tr("hiddenColumns", { columns: tr("columns", { n: t.hidden.size }) })}` : "",
    size: formatBytes(t.size),
    enc: t.enc === "EUC-KR" ? "CP949" : t.enc,
    delim: delimiterName(t.delimUsed),
  });
}

function clearSelection(t) {
  t.selected = -1;
  t.selRow = null;
  t.activeCol = -1;
  t.selCol = -1;
  t.ext = null;
  t.tabFrom = -1;
  t.reveal = false;
  if (t === state) paintCell();
}

function resetCache(t = state) {
  t.cacheGen = next();
  t.cache = new Map();
  t.cacheChars = 0;
  t.pending = new Set();
}

// ---------- tabs ----------

const baseName = (p) => p.split(/[\\/]/).pop();

function renderTabs() {
  const frag = document.createDocumentFragment();
  tabs.forEach((t) => {
    const el = document.createElement("div");
    el.className = t === state ? "tab active" : "tab";
    el.title = tr("tab.tip", { path: t.path }) + (t.edits.dirty ? `\n${tr("unsaved.tip")}` : "");
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = baseName(t.path) + (t.edits.dirty ? " *" : "");
    const close = document.createElement("button");
    close.className = "close";
    close.textContent = "×";
    close.title = tr("close.tip");
    close.addEventListener("click", (e) => { e.stopPropagation(); closeTab(t); });
    el.addEventListener("mousedown", (e) => {
      if (e.button === 1) { e.preventDefault(); closeTab(t); }
      else if (e.button === 0 && !e.target.closest(".close")) { e.preventDefault(); activate(t); } // keeps the focus
    });
    el.append(name, close);
    frag.append(el);
  });
  $("tabs").replaceChildren(frag);
  // Only when it changes, as the user may be looking at other tabs.
  if (state !== tabInView) $("tabs").querySelector(".active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  tabInView = state;
}
let tabInView = null;

function activate(t) {
  if (t === state) return;
  hideMenu();
  state.scrollTop = viewport.scrollTop;
  state.scrollLeft = viewport.scrollLeft;
  state = t;
  paintChrome();
  render(); // sizes the canvas so the saved scroll position fits
  viewport.scrollTop = t.scrollTop;
  viewport.scrollLeft = t.scrollLeft;
  if (t.reveal) {
    t.reveal = false;
    scrollToRow(t.selected);
    scrollToColumn(t.activeCol);
  }
  render();
  checkFile();
}

async function closeTab(t) {
  if (!(await mayDiscard(t, "discardClose", { name: baseName(t.path) })) || t.closed) return;
  t.closed = true;
  t.gen = next();
  t.viewGen = next();
  if (t.id !== null) invoke("close_tab", { tab: t.id });
  const i = tabs.indexOf(t);
  if (i >= 0) tabs.splice(i, 1);
  if (t === state) {
    const nextTab = tabs[Math.min(i, tabs.length - 1)];
    if (nextTab) {
      state = blankTab(); // so activate() does not save into the closed tab
      activate(nextTab);
    } else {
      state = blankTab();
      paintChrome();
      render();
    }
  } else {
    renderTabs();
  }
}

// ---------- open / load ----------

const openDialog = () => ["save-dialog", "replace-dialog", "join-dialog", "column-dialog", "discard-dialog"].map($).find((d) => d.open);

// Locks controls of a dialog while it works. A locked control loses the focus,
// and gets it back when they are free again.
const unfocused = new WeakMap();
function lockControls(dialog, controls, locked) {
  const { activeElement } = document;
  for (const el of controls) el.disabled = locked;
  if (locked) {
    if ([...controls].includes(activeElement)) unfocused.set(dialog, activeElement);
    return;
  }
  const el = unfocused.get(dialog);
  unfocused.delete(dialog);
  if (el && dialog.open && [el, dialog, document.body].includes(document.activeElement)) el.focus();
}

// Opens files in new tabs, one after another so they keep their order. A file
// that is open already is shown instead.
let openingFiles = Promise.resolve();
function openFiles(paths) {
  openingFiles = openingFiles.then(async () => {
    paths = [...paths];
    for (const [i, path] of paths.entries()) {
      // Opening switches tabs, and a dialog is about the current one.
      for (let d = openDialog(); d; d = openDialog()) await new Promise((r) => d.addEventListener("close", r, { once: true }));
      const id = await invoke("tab_of", { path }).catch(() => null);
      // The answer to a question asked meanwhile can change which tab it is.
      if (openDialog()) { paths.splice(i + 1, 0, path); continue; }
      const t = id !== null && tabs.find((tab) => tab.id === id);
      if (t) activate(t); else await openPath(path);
    }
  });
}

// Opens what the system gave the app: files double-clicked in Explorer or
// Finder, or named on the command line.
async function openGiven() {
  openFiles(await invoke("take_files"));
}

// Opens `path` in a new tab, or reopens tab `t` in place.
async function openPath(path, t = null) {
  if (!path) return;
  if (!t) {
    t = blankTab();
    t.path = path;
    tabs.push(t);
    activate(t);
  }
  const gen = (t.gen = next());
  abandonApply(t);
  resetCache(t);
  clearSelection(t);
  // Kept until a file opens, as reopening twice in a row clears it only once.
  t.dropped ||= t.applied !== null || t.sort !== null;
  t.edits = { undo: 0, redo: 0, dirty: false }; // the backend starts the file afresh
  t.cuts = [];
  t.recuts = [];
  t.told = null;
  Object.assign(t, {
    path, totalRows: 0, widths: [], order: [], hidden: new Set(), frozenThrough: -1, frozenRows: 0,
    anchor: null,
    header: null, view: null, applied: null, sort: null,
    notice: null, scrollTop: 0, scrollLeft: 0,
  });
  layout(t);
  setMessage(tr("opening"), false, t);
  if (t === state) {
    viewport.scrollTop = 0;
    viewport.scrollLeft = 0;
    paintChrome();
    render();
  }
  let id;
  try {
    id = await invoke("open_file", {
      path, quoteAware: t.quoteAware, delimiter: t.delim || null, encoding: t.encoding || null, tab: t.id,
    });
  } catch (e) {
    if (gen === t.gen) setMessage(errorText(e), true, t);
    return;
  }
  if (t.closed) { invoke("close_tab", { tab: id }); return; }
  t.id = id;
  pollStatus(t, gen, performance.now());
}

async function pollStatus(t, gen, started) {
  if (gen !== t.gen) return;
  let s;
  try {
    s = await invoke("status", { tab: t.id });
  } catch (e) {
    return; // closed meanwhile
  }
  if (gen !== t.gen) return;
  const pct = s.total > 0 ? (100 * s.progress) / s.total : 100;
  setProgress(s.state === "loading" ? pct : 0, t);
  if (s.state === "loading") {
    setMessage(tr("openingPct", { pct: pct.toFixed(0) }), false, t);
    setTimeout(() => pollStatus(t, gen, started), 100);
    return;
  }
  if (s.state === "error") {
    setMessage(errorText(s.error), true, t);
    return;
  }
  const secs = ((performance.now() - started) / 1000).toFixed(2);
  t.totalRows = s.rows;
  t.delimUsed = s.delimiter;
  t.enc = s.encoding;
  t.bom = s.bom;
  t.gutterW = Math.max(56, 20 + 8 * s.rows.toLocaleString().length);
  t.size = s.total;
  t.notice = s.check_delimiter && !t.noticeOff ? { current: s.delimiter, suggestion: s.suggestion } : null;
  const dropped = t.dropped ? ` ${tr("droppedView")}` : "";
  if (s.suspect_quotes) setMessage(tr("suspectQuotes") + dropped, true, t);
  else setMessage(`${tr("opened", { secs })}${t.dropped ? "." : ""}${dropped}`, false, t);
  t.dropped = false;
  if (t === state) {
    paintStatus();
    paintButtons();
    paintNotice();
    render();
  }
}

// Every place that names or offers a delimiter uses this list.
const DELIMITERS = { ",": "delim.comma", "\t": "delim.tab", "|": "delim.pipe", ";": "delim.semicolon", "¶": "delim.pilcrow" };
const delimiterName = (d) =>
  DELIMITERS[d] ? tr(DELIMITERS[d]) : d === " " ? tr("delim.space") : `'${escapeDelimiter(d)}'`;

// What to type for a delimiter: blanks and control characters as \t or \xHH.
const escapeDelimiter = (d) =>
  d.replace(/[\x00-\x20\x7f-\xa0]/g, (c) => (c === "\t" ? "\\t" : `\\x${c.charCodeAt(0).toString(16).padStart(2, "0")}`));

// The reverse: \t and \xHH turned into the characters they stand for.
const unescapeDelimiter = (text) =>
  text.replace(/\\t|\\x([0-9a-f]{2})/gi, (m, hex) => (hex ? String.fromCharCode(parseInt(hex, 16)) : "\t"));

const validDelimiter = (d) => d !== "" && !/["\r\n]/.test(d);
// Fills both delimiter lists in the current language, keeping the choice.
function fillDelimiterLists() {
  for (const id of ["opt-delim", "save-delim"]) {
    const sel = $(id);
    const value = sel.value;
    const options = id === "opt-delim" ? [new Option(tr("auto"), "")] : [];
    for (const [d, key] of Object.entries(DELIMITERS)) options.push(new Option(tr(key), d));
    options.push(new Option(tr("delim.custom"), "custom"));
    sel.replaceChildren(...options);
    sel.value = value;
  }
}
fillDelimiterLists();

function formatBytes(n) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i ? 1 : 0)} ${units[i]}`;
}

// ---------- row cache ----------

// Returns { id, cells } for a source index of the active tab, or null while
// it loads.
function getRow(src) {
  const b = Math.floor(src / BLOCK);
  const block = state.cache.get(b);
  if (!block) { fetchBlock(state, b); return null; }
  state.cache.delete(b); // refresh LRU position
  state.cache.set(b, block);
  const k = src - b * BLOCK;
  return k < block.rows.length ? { id: block.ids[k], cells: block.rows[k] } : null;
}

async function fetchBlock(t, b) {
  if (t.pending.has(b) || t.id === null || undoing === t) return;
  const cacheGen = t.cacheGen;
  const inView = t.view !== null;
  t.pending.add(b);
  try {
    const block = await invoke("get_rows", { tab: t.id, start: b * BLOCK, count: BLOCK, view: inView });
    if (cacheGen !== t.cacheGen) return;
    block.chars = block.rows.reduce((n, r) => n + r.reduce((m, c) => m + c.length, 0), 0);
    t.cache.set(b, block);
    t.cacheChars += block.chars;
    while (t.cacheChars > CACHE_CHARS && t.cache.size > 1) {
      const oldest = t.cache.keys().next().value;
      t.cacheChars -= t.cache.get(oldest).chars;
      t.cache.delete(oldest);
    }
    absorbColumns(t, block.rows, !inView && b === 0);
    if (t === state) {
      if (t.selected >= 0 && !t.selRow) paintCell(); // selected before it was read
      scheduleRender();
    }
  } catch (e) {
    if (cacheGen === t.cacheGen) setMessage(errorText(e), true, t);
  } finally {
    if (cacheGen === t.cacheGen) t.pending.delete(b);
  }
}

// Column widths are measured from the file's first block only, so they stay
// put while scrolling. Later blocks only add columns at the default width.
function absorbColumns(t, rows, measure) {
  const widths = t.widths;
  const before = widths.length;
  for (const row of rows) {
    for (let c = 0; c < row.length; c++) {
      if (widths[c] === undefined) widths[c] = measure ? 60 : DEFAULT_COL_W;
      if (measure) widths[c] = Math.max(widths[c], Math.min(360, 24 + 8 * displayLength(row[c])));
    }
  }
  if (measure) rows[0]?.forEach((name, c) => { widths[c] = Math.max(widths[c], Math.min(360, nameWidth(name))); });
  if (measure && rows.length > 0) t.header = rows[0];
  layout(t);
  if (t === state && (measure || widths.length !== before)) refreshColumnSelect();
}

// A name is bold and shares its cell with the sort button and the mark of a
// filter.
const nameRuler = document.createElement("canvas").getContext("2d");
function nameWidth(name) {
  if (!nameRuler.ready) {
    const { fontSize, fontFamily } = getComputedStyle(viewport);
    nameRuler.font = `600 ${fontSize} ${fontFamily}`;
    nameRuler.ready = true;
  }
  return 50 + Math.ceil(nameRuler.measureText(name.slice(0, 60)).width);
}

function displayLength(s) {
  let n = 0;
  for (const ch of s.slice(0, 60)) n += ch.charCodeAt(0) > 0x2e80 ? 2 : 1;
  return n;
}

function letterName(c) {
  let s = "";
  for (let n = c + 1; n > 0; n = Math.floor((n - 1) / 26)) {
    s = String.fromCharCode(65 + ((n - 1) % 26)) + s;
  }
  return s;
}

function columnLabel(c, t = state) {
  if (t.headerOn && t.header && t.header[c] !== undefined && t.header[c] !== "") return t.header[c];
  return letterName(c);
}

// Number (1-based) of a data row, from its place in the document.
const rowNumber = (id, t = state) => id - offset(t) + 1;

// ---------- search / goto ----------

// Finds the next (or previous) row containing the search text, wrapping.
async function findNext(backward = false) {
  const t = state;
  const query = $("search").value;
  const matchCase = $("search-case").checked;
  const regex = $("search-regex").checked;
  if (!query || t.totalRows === 0 || t.id === null) return;
  const cacheGen = t.cacheGen;
  const gen = (t.findGen = next());
  const stale = () => gen !== t.findGen || cacheGen !== t.cacheGen;
  const inView = t.view !== null;
  const off = inView ? 0 : offset(t);
  const g = geometry();
  const here = t.selected >= 0 ? t.selected : g.frozenRows + g.first - (backward ? 0 : 1);
  const from = backward ? here : here + 1;
  setMessage(tr("searching"), false, t);
  try {
    let hit = await invoke("find", { tab: t.id, query, fromRow: from + off, view: inView, backward, matchCase, regex });
    // A match in the header row does not count; search on past it.
    if (!stale() && hit !== null && hit < off) {
      hit = await invoke("find", { tab: t.id, query, fromRow: backward ? 0 : off, view: false, backward, matchCase, regex });
    }
    if (stale()) {
      // A newer search has its own message; otherwise the rows changed.
      if (gen === t.findGen && t.msg === tr("searching")) setMessage("", false, t);
      return;
    }
    if (hit === null || hit < off) {
      setMessage(tr("notFound", { query: query.slice(0, 50) }), false, t);
      return;
    }
    const { ids, rows } = await invoke("get_rows", { tab: t.id, start: hit, count: 1, view: inView });
    if (stale()) return;
    const d = hit - off;
    const re = (regex ? regexPattern : textPattern)(query, matchCase);
    // Point at the matching cell too: in a wide file it is often off screen.
    const col = t.lay.shown.find((c) => occurrences(rows[0]?.[c] ?? "", re).length > 0) ?? -1;
    const wrapped = backward ? d >= from : d < from;
    const notes = [];
    if (wrapped) notes.push(tr(backward ? "wrappedEnd" : "wrappedStart"));
    // A regex can match where JS sees nothing (\w is wider in Rust, an empty
    // match is not marked), so only text proves the cell is out of sight.
    if (col < 0 && !regex) notes.push(tr("hiddenHit"));
    const row = ids[0] - offset(t) + 1;
    setMessage(`${tr("found", { row })}${notes.length ? ` (${notes.join(", ")})` : ""}`, false, t);
    const found = rows[0] ? { id: ids[0], cells: rows[0] } : null;
    if (t !== state) {
      Object.assign(t, { selected: d, activeCol: col, selCol: -1, ext: null, tabFrom: -1, selRow: found, reveal: true });
      return;
    }
    select(d, col, found);
    scrollToRow(d);
    scrollToColumn(col);
  } catch (e) {
    if (!stale()) setMessage(tr("searchError", { error: errorText(e) }), true, t);
  }
}

// Selects the cell at display row `d`, in column `c` or else the one used last,
// and scrolls to it.
function showCell(d, c = -1) {
  const { shown } = state.lay;
  const col = [c, state.activeCol, state.selCol].find((x) => shown.includes(x)) ?? visibleColumns().scrolling[0] ?? shown[0] ?? -1;
  select(d, col);
  scrollToRow(d);
  scrollToColumn(col);
}

// Goes to the row with this number in the "#" column.
async function gotoRow() {
  const t = state;
  const n = parseInt($("goto").value, 10);
  const total = t.totalRows - offset(t);
  if (!Number.isFinite(n) || total <= 0) return;
  if (n < 1 || n > total) {
    setMessage(tr("gotoRange", { total }), true);
    return;
  }
  let d = n - 1;
  if (t.view) {
    const cacheGen = t.cacheGen;
    try {
      d = await invoke("locate", { tab: t.id, row: n - 1 + offset(t) });
    } catch (e) {
      setMessage(errorText(e), true, t);
      return;
    }
    if (t !== state || cacheGen !== t.cacheGen) return;
    if (d === null) {
      setMessage(tr("notInView", { row: n }), true);
      return;
    }
  }
  setMessage("");
  showCell(d);
  if (document.activeElement === $("goto")) focusGrid();
}

// ---------- filter / sort ----------

// Interface text for every error the engine returns, by text key. An
// unknown one is shown as it is, after an introduction.
const ERRORS = [
  [/^cannot (open|map) file: (.*)/s, "err.open", 2],
  [/^UTF-16 files/, "err.utf16"],
  [/^the delimiter does not exist in (EUC-KR|UTF-8|the encoding of the open file)$/, "err.delimNotInFile"],
  [/^the delimiter does not exist in this encoding/, "err.delimNotInSave"],
  [/^unsupported delimiter/, "err.badDelimiter"],
  [/^invalid regex: (.*)/s, "err.badRegex", 1],
  [/^choose a column to compare/, "err.chooseColumn"],
  [/^not a number: (.*)/s, "err.notANumber", 1],
  [/^text is too long/, "err.tooLong"],
  [/^too many rows/, "err.tooManyRows"],
  [/^tab is closed/, "err.tabClosed"],
  [/^file is still loading/, "err.loading"],
  [/^no filter is active/, "err.noView"],
  [/^row out of range/, "err.noRow"],
  [/^the row is too long to copy/, "err.rowTooLong"],
  [/^the clipboard cannot hold/, "err.clipboard"],
  [/^too much to copy/, "err.tooMuchToCopy"],
  [/^the row is too long to edit/, "err.rowTooLongToEdit"],
  [/^the cell has broken characters/, "err.brokenCell"],
  [/^the cell has changed/, "err.cellChanged"],
  [/^the text does not exist in/, "err.textEncoding"],
  [/^the cell cannot hold this text/, "err.cellCannotHold"],
  [/^a cell would run into/, "err.cellRunsOn"],
  [/^too many changes to keep/, "err.tooManyChanges"],
  [/^a row is too long/, "err.recordTooLong"],
  [/^the result has too many rows/, "joinTooMany"],
  [/^a row has too many cells/, "joinTooWide"],
  [/^the file is open/, "err.fileOpen"],
  [/^cannot (create|write|replace) file: (.*)/s, "err.save", 2],
  [/^cancelled/, "err.cancelled"],
  [/^nothing to replace/, "err.nothingToReplace"],
  [/^the replacement does not exist in/, "err.replacementEncoding"],
  [/^count the changes again/, "err.countAgain"],
  [/^nothing to undo/, "err.nothingToUndo"],
];

function errorText(e) {
  const s = String(e);
  for (const [pattern, key, detail] of ERRORS) {
    const m = s.match(pattern);
    const text = m && tr(key);
    // The regex engine draws the spot over several lines; its last line says why.
    if (m) return detail ? `${text} (${m[detail].trim().split("\n").pop().replace(/^error: /, "")})` : text;
  }
  return tr("unexpected", { error: s });
}

// Filters and sorts the active tab. `what` says what the user did: "filter"
// applies the conditions in the bar, while "sort" and "header" keep the ones
// already applied, whatever the bar shows by now. "refresh" does the same after
// rows came back, and then says `message`.
async function applyView(what, prevSort = state.sort, t = state, message = "") {
  if (t.totalRows === 0 || t.id === null || (undoing === t && what !== "refresh")) return;
  if (t.applying) {
    if (what !== "filter") return;
    // The conditions changed meanwhile, so the result under way is of no use.
    readConditions();
    t.again = true;
    if (["filter", "sort"].includes(t.applying)) invoke("cancel_view", { tab: t.id }).catch(() => {});
    return;
  }
  const prevApplied = t.applied;
  if (what === "filter") {
    if (t === state) readConditions();
    const typed = typedFilter(t);
    if (typed && typed.conditions.some((c) => !TEXT_OPS.includes(c.op) && c.col === "")) {
      setMessage(errorText("choose a column to compare"), true, t);
      // A sort given up for these conditions is not shown either.
      t.sort = prevSort;
      if (t === state) render();
      return;
    }
    t.applied = typed;
  }
  const f = t.applied;
  if (!f && !t.sort) {
    clearView(t, tr(what === "sort" ? "sortCleared" : "filterCleared"));
    return;
  }
  // Opening, clearing or closing bumps viewGen, so a result that arrives
  // after that is dropped.
  const viewGen = (t.viewGen = next());
  const stale = () => viewGen !== t.viewGen;
  t.applying = what;
  let shownSort = prevSort; // of the result on screen
  if (t === state) paintButtons();
  const timer = setInterval(async () => {
    let p;
    try { p = await invoke("view_progress", { tab: t.id }); } catch { return; }
    if (!t.applying || stale() || !p.phase) return;
    const pct = p.total > 0 ? (100 * p.done) / p.total : 0;
    setProgress(pct, t);
    // Ordering comes after the keys are read and has no progress of its own.
    const step = p.phase === "filter" ? "filtering" : pct < 100 ? "sorting" : "sortFinishing";
    setMessage(tr(step, { pct: pct.toFixed(0) }), false, t);
  }, 150);
  try {
    // A change made later would stop this.
    if (!(await cellSaved)) throw "cell refused";
    const info = await invoke("apply_view", {
      tab: t.id,
      filter: f && filterRequest(f),
      sort: t.sort ? { column: t.sort.col, desc: t.sort.desc } : null,
      header: t.headerOn,
    });
    if (stale()) return;
    t.view = { count: info.count, filtered: f !== null, marks: f ? filterMarks(f) : [], undo: t.edits.undo };
    shownSort = t.sort;
    resetCache(t);
    clearSelection(t);
    t.scrollTop = 0;
    if (t === state) { hideMenu(); viewport.scrollTop = 0; }
    const secs = (info.ms / 1000).toFixed(2);
    const done = what === "sort" && !t.sort ? tr("sortCleared")
      : what === "sort" || !f ? tr("sorted") : tr("filterResult", { rows: rowsText(info.count) });
    const ordered = f && f.conditions.some((c) => ["gt", "ge", "lt", "le"].includes(c.op) && /^\s*[-+]?\d+\s*$/.test(c.value));
    const why = what === "filter" && info.count === 0 && ordered ? `. ${tr("filterNumbersOnly")}` : "";
    setMessage(message || tr("timed", { what: done, secs }) + why, false, t);
  } catch (e) {
    if (stale()) return;
    // The result shown lacks the rows that came back.
    if (what === "refresh") { clearView(t, tr("viewCleared")); return; }
    // The backend keeps the previous result, so the conditions go back too.
    if (t.again && String(e) === "cancelled") { t.applied = prevApplied; return; }
    t.sort = prevSort;
    t.applied = prevApplied;
    if (what === "header") {
      t.headerOn = !t.headerOn;
      resetCache(t);
      if (t === state) paintChrome();
    }
    const name = what === "sort" || !f ? "sort" : "filter";
    if (e === "cell refused") { /* its own message stays */ }
    else if (String(e) === "cancelled") setMessage(tr(`${name}Cancelled`), false, t);
    else setMessage(tr(`${name}Error`, { error: errorText(e) }), true, t);
  } finally {
    clearInterval(timer);
    if (stale()) return;
    t.applying = false;
    setProgress(0, t);
    if (t === state) { paintButtons(); render(); }
    if (t.again) { t.again = false; applyView("filter", shownSort, t); }
  }
}

// A pending apply_view result is dropped from here on, so release its lock
// on the controls instead of waiting for a sort that cannot be stopped.
function abandonApply(t) {
  t.viewGen = next();
  t.applying = false;
  t.again = false;
  setProgress(0, t);
  if (t === state) paintButtons();
}

async function clearView(t, message) {
  abandonApply(t);
  t.applied = null;
  t.sort = null;
  if (t.id !== null) await invoke("clear_view", { tab: t.id }).catch(() => {});
  t.view = null;
  resetCache(t);
  clearSelection(t);
  t.scrollTop = 0;
  setMessage(message, false, t);
  if (t === state) {
    hideMenu();
    viewport.scrollTop = 0;
    paintPending();
    render();
  }
}

function toggleSort(c) {
  if (state.totalRows === 0 || state.applying || undoing === state) return;
  const prev = state.sort;
  if (!prev || prev.col !== c) state.sort = { col: c, desc: false };
  else if (!prev.desc) state.sort = { col: c, desc: true };
  else state.sort = null;
  applyView("sort", prev);
}

// ---------- events ----------

async function pickAndOpen() {
  const path = await invoke("pick_file", { allFiles: tr("allFiles") });
  if (path) openFiles([path]);
}

$("btn-open").addEventListener("click", pickAndOpen);
$("btn-find").addEventListener("click", () => findNext());
$("btn-prev").addEventListener("click", () => findNext(true));
$("btn-apply").addEventListener("click", () => applyView("filter"));
$("btn-clear").addEventListener("click", () => {
  resetFilters();
  clearView(state, tr("viewCleared"));
});

// Enter confirms a typed value, except the Enter that ends Korean composition
// (WebKit reports that one only through keyCode 229).
const isEnter = (e) => e.key === "Enter" && !e.isComposing && e.keyCode !== 229;

function onEnter(id, action) {
  $(id).addEventListener("keydown", (e) => { if (isEnter(e)) action(e); });
}

onEnter("search", (e) => findNext(e.shiftKey));
onEnter("goto", (e) => { e.stopPropagation(); gotoRow(); }); // the grid would take the key too
onEnter("delim-custom", typeDelimiter);
// Matches in visible cells are highlighted while typing.
$("search").addEventListener("input", scheduleRender);
$("search-case").addEventListener("change", scheduleRender);
$("search-regex").addEventListener("change", scheduleRender);
$("opt-header").addEventListener("change", () => {
  if (undoing === state) { $("opt-header").checked = state.headerOn; return; }
  state.headerOn = $("opt-header").checked;
  // Row numbers and column names depend on the header row; resetting the
  // cache also drops a find that was computed with the old offset.
  resetCache();
  clearSelection(state);
  refreshColumnSelect();
  paintStatus();
  if (state.view) applyView("header"); else render();
});
$("opt-quote").addEventListener("change", async () => {
  const t = state;
  if (!(await mayDiscard(t, "discardReopen"))) {
    if (t === state) $("opt-quote").checked = t.quoteAware;
    return;
  }
  t.quoteAware = $("opt-quote").checked;
  if (t.path) openPath(t.path, t);
});
$("opt-enc").addEventListener("change", async () => {
  const t = state;
  const encoding = $("opt-enc").value;
  if (!(await mayDiscard(t, "discardReopen"))) {
    if (t === state) $("opt-enc").value = t.encoding;
    return;
  }
  t.encoding = encoding;
  if (t.path) openPath(t.path, t);
});

// Asks about the delimiter when the rows do not split evenly with it.
function paintNotice() {
  const n = state.notice;
  $("notice").hidden = !n;
  if (!n) return;
  const current = tr("noticeCurrent", { delim: delimiterName(n.current) });
  $("notice-text").textContent = n.suggestion
    ? tr("noticeSuggest", { current, delim: delimiterName(n.suggestion[0]), cols: n.suggestion[1] })
    : tr("noticeUneven", { current });
  $("notice-ok").textContent = tr(n.suggestion ? "change" : "chooseDelimiter");
}

$("notice-ok").addEventListener("click", () => {
  const { suggestion } = state.notice;
  if (!suggestion) { $("opt-delim").focus(); $("opt-delim").showPicker?.(); return; }
  const preset = [...$("opt-delim").options].some((o) => o.value === suggestion[0]);
  setDelimiter(suggestion[0], preset ? null : escapeDelimiter(suggestion[0]));
});
$("notice-no").addEventListener("click", () => {
  state.notice = null;
  state.noticeOff = true;
  paintNotice();
});

async function setDelimiter(delim, text) {
  const t = state;
  if (!(await mayDiscard(t, "discardReopen"))) {
    if (t === state) paintDelimiter();
    return;
  }
  t.noticeOff = false;
  t.delim = delim;
  t.delimText = text;
  for (const f of t.filters) f.col = ""; // the columns change, so the old number means another one
  if (t.path) openPath(t.path, t);
}

// Shows the delimiter in use, dropping one that was typed but not confirmed.
function paintDelimiter() {
  $("opt-delim").value = state.delimText === null ? state.delim : "custom";
  $("delim-custom").hidden = state.delimText === null;
  $("delim-custom").value = state.delimText ?? "";
}

// Choosing "custom" only shows the input; the file reopens once one is typed.
$("opt-delim").addEventListener("change", () => {
  if ($("opt-delim").value !== "custom") { setDelimiter($("opt-delim").value, null); return; }
  $("delim-custom").hidden = false;
  $("delim-custom").focus();
});
$("delim-custom").addEventListener("blur", () => {
  // Switching to another app is not giving up, nor is a question that comes up.
  if (document.hasFocus() && !openDialog()) paintDelimiter();
});

function typeDelimiter() {
  const text = $("delim-custom").value;
  const delim = unescapeDelimiter(text);
  if (validDelimiter(delim)) setDelimiter(delim, text);
  else setMessage(tr("badDelimiter"), true);
}
viewport.addEventListener("scroll", scheduleRender, { passive: true });
window.addEventListener("resize", scheduleRender);

const typing = () => !onCell() && document.activeElement.matches("input:not([type=checkbox]), select, textarea");

window.addEventListener("keydown", (e) => {
  // A dialog handles its own keys.
  const mod = e.ctrlKey || e.metaKey;
  const key = e.key.toLowerCase();
  if (openDialog()) {
    if (mod && key === "j") e.preventDefault(); // the web view would show its downloads
    return;
  }
  // Escape closes what is open or stops what is running.
  if (e.key === "Escape") {
    if (!menu.hidden) hideMenu();
    else if (document.activeElement === $("delim-custom")) $("delim-custom").blur();
    else if (filling) invoke("cancel_view", { tab: filling.id }).catch(() => {});
    else if (state.applying) {
      state.again = false;
      invoke("cancel_view", { tab: state.id }).catch(() => {});
    }
    // Back from the boxes above the grid, which keep their text.
    else if (!e.isComposing && e.keyCode !== 229 && document.activeElement.matches("#search, #goto, .f-value")) { e.preventDefault(); focusGrid(); }
    return;
  }
  if (mod && key === "o") { e.preventDefault(); pickAndOpen(); }
  else if (mod && key === "s") { e.preventDefault(); openSaveDialog(); }
  else if (mod && key === "j") { e.preventDefault(); openJoinDialog(); }
  else if (mod && key === "h") { e.preventDefault(); openReplaceDialog(); }
  else if (mod && key === "f") { e.preventDefault(); $("search").select(); }
  else if (mod && key === "g") { e.preventDefault(); $("goto").select(); }
  else if (mod && key === "l") { e.preventDefault(); filterInput().select(); }
  else if (mod && key === "w") { e.preventDefault(); if (tabs.includes(state)) closeTab(state); }
  else if (mod && e.key === "Tab" && tabs.length > 1) {
    e.preventDefault();
    const i = tabs.indexOf(state);
    activate(tabs[(i + (e.shiftKey ? tabs.length - 1 : 1)) % tabs.length]);
  }
  else if (e.key === "F2") { e.preventDefault(); startCell(); }
  else if (onGrid() && (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey))) { e.preventDefault(); openMenu(); }
  else if (onGrid() && e.key === " " && mod !== e.shiftKey && selection()) { e.preventDefault(); selectWhole(mod ? "cols" : "rows"); focusGrid(); }
  else if (e.key === "F3") { e.preventDefault(); findNext(e.shiftKey); }
  else if (typing()) { /* leave keys to the focused field */ }
  else if (mod && (key === "y" || (key === "z" && e.shiftKey))) { e.preventDefault(); undoReplace(true); }
  else if (mod && key === "z") { e.preventDefault(); undoReplace(); }
  // Ctrl+C copies the selection unless the user selected text to copy.
  else if (mod && key === "c" && selection() && (onCell() || window.getSelection().isCollapsed)) {
    e.preventDefault();
    copySelection({ wholeRows: e.shiftKey });
  }
  else if (mod && key === "a") { e.preventDefault(); selectAll(); }
  else if (mod && key === "-") { e.preventDefault(); deleteSelected(); }
  // The key is "=" with Shift, and "+" on a number pad or other layouts.
  else if (mod && (key === "+" || (key === "=" && e.shiftKey))) { e.preventDefault(); addSelected(); }
  else if (onGrid() && state.selected >= 0 && nextCell(e, false)) { e.preventDefault(); moveCell(...nextCell(e, false)); focusGrid(); }
  else if (onGrid() && e.key === "Delete" && !mod && !e.shiftKey && selection()) { e.preventDefault(); clearCells(); }
  else if (state.path && navigate(e)) { e.preventDefault(); focusGrid(); }
});

listen("files-given", openGiven).then(openGiven); // some came before the page did

listen("tauri://drag-drop", (e) => {
  // Opening switches tabs, and a dialog is about the current one.
  if (openDialog()) return;
  const paths = (e.payload && e.payload.paths) || [];
  openFiles(paths);
});

// The language list shows each language in its own name.
for (const [code, name] of Object.entries(LANGS)) $("lang").append(new Option(name, code));
$("lang").value = lang;
$("lang").addEventListener("change", () => {
  setLanguage($("lang").value);
  hideMenu();
  fillDelimiterLists();
  // Shown messages were written in the old language.
  for (const t of [...tabs, state]) t.msg = "";
  paintChrome();
  render();
});

setCellLines(Number(localStorage.getItem("cellLines")) || 2);
paintChrome();
render();
