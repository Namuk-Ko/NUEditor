// "Save as" dialog: writes the active tab to a new file with the chosen
// delimiter and encoding. Uses state, invoke and helpers from main.js.

const saveDialog = $("save-dialog");
let target = null; // the tab the dialog was opened for
let saving = null; // the tab being written
let lossy = null;  // request waiting for the user to accept substitute characters
let replacing = null; // { spec, view } to replace while saving, from the replace dialog

const saveNote = (text, isError = false) => {
  $("save-note").textContent = text;
  $("save-note").classList.toggle("error", isError);
};

let checking = null; // the check of the file under way before a save
let changeAccepted = false; // the user saves although the file changed

async function openSaveDialog(replace = null) {
  if (!(await confirmCell())) return;
  if (openDialog() || state.id === null || state.totalRows === 0) return;
  if (state.applying) { setMessage(tr("saveWhileApplying"), true); return; }
  const t = (target = state);
  replacing = replace;
  changeAccepted = false;
  const known = [...$("save-delim").options].some((o) => o.value === t.delimUsed);
  $("save-delim").value = known ? t.delimUsed : "custom";
  $("save-custom").value = known ? "" : escapeDelimiter(t.delimUsed);
  $("save-custom").hidden = known;
  $("save-enc").value = t.enc === "EUC-KR" ? "cp949" : t.bom ? "utf8bom" : "utf8";
  $("save-view-row").hidden = t.view === null;
  // Replacing while saving covers the rows that were counted.
  $("save-view").checked = replacing ? replacing.view : t.view !== null;
  $("save-pending").hidden = !isPending(t);
  $("save-replace").hidden = !replacing;
  if (replacing) {
    const short = (s) => (s.length > 40 ? `${s.slice(0, 40)}...` : s);
    $("save-replace").textContent = tr("saveReplacing", { find: short(replacing.spec.find), with: short(replacing.spec.with) });
  }
  if (t.view) $("save-view-count").textContent = rowsText(t.view.count);
  const moved = t.order.some((c, i) => c !== i);
  $("save-cols").hidden = t.hidden.size === 0 && !moved;
  saveNote("");
  askLoss(null);
  lockSave(false);
  saveDialog.showModal();
  // Enter saves as it is. After replacing, a held Enter must not go on to that.
  if (!replacing) $("save-ok").focus();
}

function savedName(path, delim) {
  const stem = baseName(path).replace(/\.(csv|tsv|txt)$/i, "");
  const ext = { ",": "csv", "\t": "tsv" }[delim] ?? "txt";
  return `${stem}_saved.${ext}`;
}

function lockSave(locked) {
  lockControls(saveDialog, saveDialog.querySelectorAll("select, input, #save-ok"), locked);
  if (replacing) $("save-view").disabled = true;
}

function askLoss(request) {
  lossy = request;
  $("save-ok").textContent = tr(request ? "saveAnyway" : "pickLocation");
}

// Request from the dialog's fields, or null if it is incomplete or cancelled.
async function newRequest(t) {
  const custom = $("save-delim").value === "custom";
  const delimiter = custom ? unescapeDelimiter($("save-custom").value) : $("save-delim").value;
  if (!validDelimiter(delimiter)) {
    saveNote(tr("badDelimiter"), true);
    return null;
  }
  const dir = t.path.slice(0, t.path.length - baseName(t.path).length);
  const path = await invoke("pick_save_path", { dir, name: savedName(t.path, delimiter), allFiles: tr("allFiles") });
  const view = t.view !== null && $("save-view").checked;
  return path && {
    path, delimiter, encoding: $("save-enc").value, view, header: t.headerOn, allowLossy: false,
    replace: replacing && replacing.spec,
  };
}

// The dialog does not wait for this, as the new file is there already.
async function warnIfChanged(t) {
  const { gen } = t;
  if ((await fileState(t)) === "changed" && gen === t.gen) setMessage(tr("savedWhileChanged"), true, t);
}

async function runSave() {
  const t = target;
  if ($("save-ok").disabled) return;
  lockSave(true);
  // Asking a network drive that went away takes long, so it can be cancelled.
  const mine = (checking = {});
  const before = await fileState(t);
  if (checking !== mine) return;
  checking = null;
  try {
    if (before === "changed" && !changeAccepted) {
      if (!(await confirmDiscard(tr("saveChanged"), "saveAsIs"))) return;
      changeAccepted = true;
    }
    const request = lossy ? { ...lossy, allowLossy: true } : await newRequest(t);
    if (!request) return;
    askLoss(null);
    const info = await writeFile(t, request);
    const lost = lossyPlace(t, info);
    if (!info.saved) {
      askLoss(request);
      const enc = $("save-enc").selectedOptions[0].textContent;
      saveNote(tr("lossyAsk", { enc, where: lost }), true);
      return;
    }
    const done = {
      name: baseName(request.path), rows: rowsText(info.rows - offset(t)), secs: (info.ms / 1000).toFixed(2), where: lost,
    };
    setMessage(tr(info.lossy_rows > 0 ? "savedLossy" : "saved", done), false, t);
    t.edits.dirty = info.dirty;
    renderTabs();
    saveDialog.close();
    if (before === "same") warnIfChanged(t);
  } catch (e) {
    const cancelled = String(e) === "cancelled";
    saveNote(cancelled ? tr("saveCancelled") : errorText(e), !cancelled);
  } finally {
    lockSave(false);
  }
}

// Where characters do not fit the encoding, e.g. "header, 3 rows".
function lossyPlace(t, info) {
  if (info.lossy_rows === 0) return "";
  const inHeader = t.headerOn && info.first_lossy === 0;
  const rows = info.lossy_rows - (inHeader ? 1 : 0);
  const parts = inHeader ? [tr("lossyHeader")] : [];
  if (rows > 0) parts.push(tr("lossyRows", { n: rows }));
  if (!inHeader) parts.push(tr("lossyFirst", { row: rowNumber(info.first_lossy) }));
  return parts.join(", ");
}

async function writeFile(t, request) {
  const total = request.view ? t.view.count : t.totalRows;
  const timer = setInterval(async () => {
    const done = await invoke("save_progress", { tab: t.id }).catch(() => 0);
    if (saving) saveNote(tr("savingPct", { pct: Math.min(100, Math.floor((100 * done) / Math.max(1, total))) }));
  }, 150);
  saving = t;
  saveNote(tr("saving"));
  try {
    return await invoke("save_as", { tab: t.id, request });
  } finally {
    clearInterval(timer);
    saving = null;
  }
}

function closeSaveDialog() {
  if (saving) invoke("cancel_save", { tab: saving.id }).catch(() => {});
  else if (checking || !$("save-ok").disabled) { checking = null; saveDialog.close(); } // else the file picker is open
}

$("btn-save").addEventListener("click", () => openSaveDialog());
saveDialog.addEventListener("close", () => { replacing = null; });
$("save-ok").addEventListener("click", runSave);
onEnter("save-custom", runSave);
$("save-cancel").addEventListener("click", closeSaveDialog);
// Escape while saving cancels the save and keeps the dialog for the message.
saveDialog.addEventListener("cancel", (e) => { e.preventDefault(); closeSaveDialog(); });
$("save-delim").addEventListener("change", () => {
  const custom = $("save-delim").value === "custom";
  $("save-custom").hidden = !custom;
  if (custom) $("save-custom").focus();
});
// A changed setting makes the pending question obsolete.
for (const type of ["input", "change"]) {
  saveDialog.addEventListener(type, () => { if (lossy) { askLoss(null); saveNote(""); } });
}
