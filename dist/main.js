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
    activeCol: -1,
    selCol: -1,       // column selected by a header click
    view: null,       // { count } while a filter/sort is active
    viewGen: 0,       // bumps when a pending filter result must be ignored
    sort: null,       // { col, desc }
    applying: false,
    headerOn: true,
    quoteAware: true,
    delim: "",        // delimiter text, or "" to detect
    notice: null,     // { suggestion } while the delimiter looks wrong
    noticeOff: false, // the user chose to keep the delimiter
    delimUsed: ",",   // delimiter the file was read with
    enc: "UTF-8",
    bom: false,
    delimText: null,  // what was typed for a custom delimiter, null for a preset
    filter: { col: "", op: "contains", value: "", matchCase: false },
    scrollTop: 0,
    scrollLeft: 0,
    msg: "",
    msgError: false,
    meta: "",
    progress: 0,
  };
}

let tabs = [];
let state = blankTab(); // the active tab

const offset = (t = state) => (t.headerOn && t.totalRows > 0 ? 1 : 0);
const dataRows = () => (state.view ? state.view.count : Math.max(0, state.totalRows - offset()));
// Index into the current row source: a view position, or a file row.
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
  $("st-file").textContent = state.path || "파일 없음";
  $("st-file").title = state.path || "";
  $("st-meta").textContent = state.meta;
  $("progress-bar").style.width = `${state.progress}%`;
}

// Syncs every control outside the grid with the active tab.
function paintChrome() {
  paintStatus();
  $("opt-header").checked = state.headerOn;
  $("opt-quote").checked = state.quoteAware;
  $("opt-delim").value = state.delimText === null ? state.delim : "custom";
  $("delim-custom").hidden = state.delimText === null;
  $("delim-custom").value = state.delimText ?? "";
  $("opt-header").disabled = state.applying;
  $("btn-apply").disabled = state.applying;
  $("f-op").value = state.filter.op;
  $("filter").value = state.filter.value;
  paintNotice();
  $("f-case").checked = state.filter.matchCase;
  paintCase();
  refreshColumnSelect();
  $("inspector").textContent = "";
  renderTabs();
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
    el.title = t.path;
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = baseName(t.path);
    const close = document.createElement("button");
    close.className = "close";
    close.textContent = "×";
    close.title = "닫기 (Ctrl+W)";
    close.addEventListener("click", (e) => { e.stopPropagation(); closeTab(t); });
    el.addEventListener("mousedown", (e) => {
      if (e.button === 1) { e.preventDefault(); closeTab(t); }
      else if (e.button === 0 && !e.target.closest(".close")) activate(t);
    });
    el.append(name, close);
    frag.append(el);
  });
  $("tabs").replaceChildren(frag);
}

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
  render();
}

function closeTab(t) {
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
  Object.assign(t, {
    path, totalRows: 0, widths: [], order: [], hidden: new Set(), frozenThrough: -1, frozenRows: 0,
    anchor: null,
    header: null, selected: -1, activeCol: -1, selCol: -1, view: null, sort: null, meta: "",
    notice: null, scrollTop: 0, scrollLeft: 0,
  });
  layout(t);
  setMessage("인덱스 생성 중...", false, t);
  if (t === state) {
    viewport.scrollTop = 0;
    viewport.scrollLeft = 0;
    paintChrome();
    render();
  }
  let id;
  try {
    id = await invoke("open_file", {
      path, quoteAware: t.quoteAware, delimiter: t.delim || null, tab: t.id,
    });
  } catch (e) {
    if (gen === t.gen) setMessage(String(e), true, t);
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
    setMessage(`인덱스 생성 중... ${pct.toFixed(0)}%`, false, t);
    setTimeout(() => pollStatus(t, gen, started), 100);
    return;
  }
  if (s.state === "error") {
    setMessage(s.error, true, t);
    return;
  }
  const secs = ((performance.now() - started) / 1000).toFixed(2);
  t.totalRows = s.rows;
  t.delimUsed = s.delimiter;
  t.enc = s.encoding;
  t.bom = s.bom;
  t.gutterW = Math.max(56, 20 + 8 * s.rows.toLocaleString().length);
  t.meta = `${s.rows.toLocaleString()} 행 | ${formatBytes(s.total)} | ${s.encoding} | 구분자 ${delimiterLabel(s.delimiter)}`;
  t.notice = s.check_delimiter && !t.noticeOff ? { current: s.delimiter, suggestion: s.suggestion } : null;
  if (s.suspect_quotes) {
    setMessage("짝이 안 맞는 따옴표가 있어 행이 합쳐졌을 수 있습니다. '따옴표 인식'을 끄고 다시 열어 보세요.", true, t);
  } else {
    setMessage(`인덱스 완료 (${secs}초)`, false, t);
  }
  if (t === state) {
    paintStatus();
    paintNotice();
    render();
  }
}

function delimiterLabel(d) {
  const named = { "\t": "TAB", " ": "공백" }[d];
  return named ?? d.replace(/[\x00-\x1f]/g, (c) => `\\x${c.charCodeAt(0).toString(16).padStart(2, "0")}`);
}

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
  if (t.pending.has(b) || t.id === null) return;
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
    if (t === state) scheduleRender();
  } catch (e) {
    if (cacheGen === t.cacheGen) setMessage(String(e), true, t);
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
  if (measure && rows.length > 0) t.header = rows[0];
  layout(t);
  if (t === state && (measure || widths.length !== before)) refreshColumnSelect();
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

function refreshColumnSelect() {
  const sel = $("f-col");
  const frag = document.createDocumentFragment();
  const all = new Option("행 전체", "");
  frag.append(all);
  for (let c = 0; c < state.widths.length; c++) frag.append(new Option(columnLabel(c), String(c)));
  sel.replaceChildren(frag);
  sel.value = state.filter.col;
  if (sel.value !== state.filter.col) sel.value = "";
}

// Original data row number (1-based) of a file row id.
const rowNumber = (id) => id - offset() + 1;

// ---------- search / goto ----------

// Finds the next (or previous) row containing the search text, wrapping.
async function findNext(backward = false) {
  const t = state;
  const query = $("search").value;
  if (!query || dataRows() === 0 || t.id === null) return;
  const cacheGen = t.cacheGen;
  const inView = t.view !== null;
  const off = inView ? 0 : offset(t);
  const g = geometry();
  const here = t.selected >= 0 ? t.selected : g.frozenRows + g.first - (backward ? 0 : 1);
  const from = backward ? here : here + 1;
  $("btn-find").disabled = true;
  $("btn-prev").disabled = true;
  setMessage("검색 중...", false, t);
  try {
    let hit = await invoke("find", { tab: t.id, query, fromRow: from + off, view: inView, backward });
    // A match in the header row does not count; search on past it.
    if (hit !== null && hit < off) {
      hit = await invoke("find", { tab: t.id, query, fromRow: backward ? 0 : off, view: false, backward });
    }
    if (cacheGen !== t.cacheGen) {
      if (t.msg === "검색 중...") setMessage("", false, t);
      return;
    }
    if (hit === null || hit < off) {
      setMessage(`"${query}" 없음`, false, t);
      return;
    }
    const d = hit - off;
    const wrapped = backward ? d >= from : d < from;
    const note = wrapped ? (backward ? " (끝에서 다시 검색)" : " (처음부터 다시 검색)") : "";
    setMessage(`${(d + 1).toLocaleString()}번째${note}`, false, t);
    if (t !== state) { t.selected = d; return; }
    // Point at the matching cell too: in a wide file it is often off screen.
    const { ids, rows } = await invoke("get_rows", { tab: t.id, start: hit, count: 1, view: inView });
    if (t !== state || cacheGen !== t.cacheGen) return;
    const col = t.lay.shown.find((c) => (rows[0]?.[c] ?? "").includes(query)) ?? -1;
    select(d, col, rows[0] ? { id: ids[0], cells: rows[0] } : null);
    scrollToRow(d);
    scrollToColumn(col);
  } catch (e) {
    setMessage(String(e), true, t);
  } finally {
    $("btn-find").disabled = false;
    $("btn-prev").disabled = false;
  }
}

function gotoRow() {
  const n = parseInt($("goto").value, 10);
  if (!Number.isFinite(n) || dataRows() === 0) return;
  const d = Math.max(0, Math.min(dataRows() - 1, n - 1));
  select(d, -1);
  scrollToRow(d);
}

// ---------- filter / sort ----------

const TEXT_OPS = ["contains", "regex"];

function readFilter() {
  state.filter = {
    col: $("f-col").value, op: $("f-op").value, value: $("filter").value, matchCase: $("f-case").checked,
  };
  paintCase();
  return state.filter;
}

// Only "contains" has a choice about case.
function paintCase() {
  $("f-case").disabled = state.filter.op !== "contains";
}

const OP_LABELS = { contains: "포함", regex: "정규식", eq: "=", ne: "!=", gt: ">", ge: ">=", lt: "<", le: "<=" };

// The filter as applied, kept for highlighting. Inputs can change afterwards
// without changing what the rows on screen were filtered by.
function appliedFilter(f) {
  const col = f.col === "" ? null : Number(f.col);
  let re = null;
  if (f.op === "contains") {
    // The backend folds case the same way, so every match gets its mark.
    // Cells are shown up to 2000 characters, so a longer value has nothing to
    // mark, and a huge pattern would throw while drawing.
    if (f.value.length <= 4000) re = new RegExp(f.value.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&"), f.matchCase ? "gu" : "giu");
  } else if (f.op === "regex") {
    // The backend uses Rust regex; JS accepts nearly all of it. Without a
    // working translation the rows still show, just without marks.
    let src = f.value;
    let flags = "g";
    if (src.startsWith("(?i)")) { src = src.slice(4); flags += "i"; }
    try { re = new RegExp(src, flags + "u"); } catch {
      try { re = new RegExp(src, flags); } catch { re = null; }
    }
  }
  return { col, op: f.op, value: f.value, re, label: `${OP_LABELS[f.op] ?? f.op} ${f.value}` };
}

function errorText(e) {
  const s = String(e);
  if (s.startsWith("invalid regex: ")) return `정규식 오류: ${s.slice(15)}`;
  if (s === "choose a column to compare") return "비교 조건은 대상 컬럼을 골라야 합니다";
  return s;
}

async function applyView(prevSort = state.sort) {
  const t = state;
  if (t.totalRows === 0 || t.applying || t.id === null) return;
  const f = readFilter();
  const hasFilter = f.value !== "" || !TEXT_OPS.includes(f.op);
  if (!hasFilter && !t.sort) { clearView(t); return; }
  if (hasFilter && f.col === "" && !TEXT_OPS.includes(f.op)) {
    t.sort = prevSort;
    setMessage(errorText("choose a column to compare"), true, t);
    render();
    return;
  }
  // Opening, clearing, closing or flipping the header bumps viewGen, so a
  // result that arrives after that is dropped.
  const viewGen = (t.viewGen = next());
  const stale = () => viewGen !== t.viewGen;
  // Taken now: clicking a column while this runs changes the inputs.
  const applied = hasFilter ? appliedFilter(f) : null;
  t.applying = true;
  if (t === state) { $("btn-apply").disabled = true; $("opt-header").disabled = true; }
  const timer = setInterval(async () => {
    let p;
    try { p = await invoke("view_progress", { tab: t.id }); } catch { return; }
    if (!t.applying || stale() || !p.phase) return;
    const pct = p.total > 0 ? (100 * p.done) / p.total : 0;
    setProgress(pct, t);
    setMessage(`${p.phase === "filter" ? "필터링" : "정렬"} 중... ${pct.toFixed(0)}%`, false, t);
  }, 150);
  try {
    const info = await invoke("apply_view", {
      tab: t.id,
      filter: hasFilter ? { column: f.col === "" ? null : Number(f.col), op: f.op, value: f.value, match_case: f.matchCase } : null,
      sort: t.sort ? { column: t.sort.col, desc: t.sort.desc } : null,
      header: t.headerOn,
    });
    if (stale()) return;
    t.view = { count: info.count, filter: applied };
    resetCache(t);
    t.selected = -1;
    if (t === state) viewport.scrollTop = 0;
    const secs = (info.ms / 1000).toFixed(2);
    setMessage(hasFilter ? `필터 결과 ${info.count.toLocaleString()}행 (${secs}초)` : `정렬 완료 (${secs}초)`, false, t);
  } catch (e) {
    if (stale()) return;
    // The backend keeps the previous result on error, so only undo the sort mark.
    t.sort = prevSort;
    setMessage(`필터 오류: ${errorText(e)}`, true, t);
  } finally {
    clearInterval(timer);
    if (stale()) return;
    t.applying = false;
    setProgress(0, t);
    if (t === state) {
      $("btn-apply").disabled = false;
      $("opt-header").disabled = false;
      render();
    }
  }
}

// A pending apply_view result is dropped from here on, so release its lock
// on the controls instead of waiting for a sort that cannot be stopped.
function abandonApply(t) {
  t.viewGen = next();
  t.applying = false;
  setProgress(0, t);
  if (t === state) {
    $("btn-apply").disabled = false;
    $("opt-header").disabled = false;
  }
}

async function clearView(t = state, announce = true) {
  abandonApply(t);
  if (t.id !== null) await invoke("clear_view", { tab: t.id }).catch(() => {});
  t.view = null;
  resetCache(t);
  t.selected = -1;
  if (announce) setMessage("필터 해제", false, t);
  if (t === state) {
    viewport.scrollTop = 0;
    render();
  }
}

function toggleSort(c) {
  if (state.totalRows === 0 || state.applying) return;
  const prev = state.sort;
  if (!prev || prev.col !== c) state.sort = { col: c, desc: false };
  else if (!prev.desc) state.sort = { col: c, desc: true };
  else state.sort = null;
  applyView(prev);
}

// ---------- events ----------

async function pickAndOpen() {
  const path = await invoke("pick_file");
  if (path) openPath(path);
}

$("btn-open").addEventListener("click", pickAndOpen);
$("btn-find").addEventListener("click", () => findNext());
$("btn-prev").addEventListener("click", () => findNext(true));
$("btn-apply").addEventListener("click", () => applyView());
$("btn-clear").addEventListener("click", () => {
  $("filter").value = "";
  readFilter();
  state.sort = null;
  clearView();
});
$("filter").addEventListener("keydown", (e) => { if (e.key === "Enter") applyView(); });
$("filter").addEventListener("input", readFilter);
$("f-col").addEventListener("change", readFilter);
$("f-op").addEventListener("change", readFilter);
$("f-case").addEventListener("change", readFilter);
$("search").addEventListener("keydown", (e) => { if (e.key === "Enter") findNext(e.shiftKey); });
// Matches in visible cells are highlighted while typing.
$("search").addEventListener("input", scheduleRender);
$("goto").addEventListener("keydown", (e) => { if (e.key === "Enter") gotoRow(); });
$("opt-header").addEventListener("change", () => {
  state.headerOn = $("opt-header").checked;
  // Row numbers and column names depend on the header row; resetting the
  // cache also drops a find that was computed with the old offset.
  state.sort = null;
  resetCache();
  refreshColumnSelect();
  if (state.view) clearView(); else { state.selected = -1; render(); }
});
$("opt-quote").addEventListener("change", () => {
  state.quoteAware = $("opt-quote").checked;
  if (state.path) openPath(state.path, state);
});

// Typed delimiter with \t and \xHH turned into the characters they stand for.
const unescapeDelimiter = (text) =>
  text.replace(/\\t|\\x([0-9a-f]{2})/gi, (m, hex) => (hex ? String.fromCharCode(parseInt(hex, 16)) : "\t"));

const DELIM_NAMES = { ",": "쉼표(,)", "\t": "탭", "|": "파이프(|)", ";": "세미콜론(;)", "¶": "필크로우(¶)" };
const delimiterName = (d) => DELIM_NAMES[d] ?? `'${delimiterLabel(d)}'`;

// Asks about the delimiter when the rows do not split evenly with it.
function paintNotice() {
  const n = state.notice;
  $("notice").hidden = !n;
  if (!n) return;
  const now = `현재 구분자: ${delimiterName(n.current)}.`;
  $("notice-text").textContent = n.suggestion
    ? `구분자 확인이 필요합니다. ${now} 이 파일은 ${delimiterName(n.suggestion[0])} 기준으로 나누면 ${n.suggestion[1]}열로 맞습니다. 변경할까요?`
    : `구분자 확인이 필요합니다. ${now} 이 구분자로는 열이 고르게 나뉘지 않습니다.`;
  $("notice-ok").textContent = n.suggestion ? "변경" : "구분자 설정";
}

$("notice-ok").addEventListener("click", () => {
  const { suggestion } = state.notice;
  if (!suggestion) { $("opt-delim").focus(); $("opt-delim").showPicker?.(); return; }
  const preset = [...$("opt-delim").options].some((o) => o.value === suggestion[0]);
  setDelimiter(suggestion[0], preset ? null : delimiterLabel(suggestion[0]));
});
$("notice-no").addEventListener("click", () => {
  state.notice = null;
  state.noticeOff = true;
  paintNotice();
});

const validDelimiter = (d) => d !== "" && !/["\r\n]/.test(d);

function setDelimiter(delim, text) {
  state.noticeOff = false;
  state.delim = delim;
  state.delimText = text;
  state.filter.col = ""; // the columns change, so the old number means another one
  if (state.path) openPath(state.path, state);
}

// Choosing "custom" only shows the input; the file reopens once one is typed.
$("opt-delim").addEventListener("change", () => {
  const custom = $("opt-delim").value === "custom";
  if (!custom) { $("delim-custom").hidden = true; setDelimiter($("opt-delim").value, null); return; }
  state.delimText = "";
  $("delim-custom").hidden = false;
  $("delim-custom").value = "";
  $("delim-custom").focus();
});
$("delim-custom").addEventListener("keydown", (e) => {
  if (e.key !== "Enter" || e.isComposing) return;
  const text = $("delim-custom").value;
  const delim = unescapeDelimiter(text);
  if (!validDelimiter(delim)) {
    setMessage("구분자를 입력하세요. 따옴표와 줄바꿈은 쓸 수 없습니다", true);
    return;
  }
  setDelimiter(delim, text);
});
viewport.addEventListener("scroll", scheduleRender, { passive: true });
window.addEventListener("resize", scheduleRender);

const typing = () => /^(INPUT|SELECT|TEXTAREA)$/.test(document.activeElement.tagName);

window.addEventListener("keydown", (e) => {
  if ($("save-dialog").open) return; // the dialog handles its own keys
  const mod = e.ctrlKey || e.metaKey;
  const key = e.key.toLowerCase();
  if (e.key === "Escape" && !menu.hidden) { hideMenu(); return; }
  if (mod && key === "o") { e.preventDefault(); pickAndOpen(); }
  else if (mod && key === "s") { e.preventDefault(); openSaveDialog(); }
  else if (mod && key === "f") { e.preventDefault(); $("search").select(); }
  else if (mod && key === "g") { e.preventDefault(); $("goto").select(); }
  else if (mod && key === "l") { e.preventDefault(); $("filter").select(); }
  else if (mod && key === "w") { e.preventDefault(); if (tabs.includes(state)) closeTab(state); }
  else if (mod && e.key === "Tab" && tabs.length > 1) {
    e.preventDefault();
    const i = tabs.indexOf(state);
    activate(tabs[(i + (e.shiftKey ? tabs.length - 1 : 1)) % tabs.length]);
  }
  else if (e.key === "F3") { e.preventDefault(); findNext(e.shiftKey); }
  else if (typing()) { /* leave keys to the focused field */ }
  // Ctrl+C copies the selected cell unless the user selected text to copy.
  else if (mod && key === "c" && state.selected >= 0 && window.getSelection().isCollapsed) {
    e.preventDefault();
    if (e.shiftKey || state.activeCol < 0) copyRow(state.selected);
    else copyCell(state.selected, state.activeCol);
  }
  else if (state.path && navigate(e)) { e.preventDefault(); viewport.focus(); }
});

listen("tauri://drag-drop", (e) => {
  // Opening switches tabs, and the save dialog is about the current one.
  if ($("save-dialog").open) return;
  const paths = (e.payload && e.payload.paths) || [];
  for (const p of paths) openPath(p);
});

paintChrome();
render();
