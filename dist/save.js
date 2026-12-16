// "Save as" dialog: writes the active tab to a new file with the chosen
// delimiter and encoding. Uses state, invoke and helpers from main.js.

const saveDialog = $("save-dialog");
let target = null; // the tab the dialog was opened for
let saving = null; // the tab being written
let lossy = null;  // request waiting for the user to accept substitute characters

const saveNote = (text, isError = false) => {
  $("save-note").textContent = text;
  $("save-note").classList.toggle("error", isError);
};

function openSaveDialog() {
  if (saveDialog.open || state.id === null || state.totalRows === 0) return;
  if (state.applying) { setMessage("필터나 정렬이 끝난 뒤에 저장해 주세요", true); return; }
  const t = (target = state);
  const known = [...$("save-delim").options].some((o) => o.value === t.delimUsed);
  $("save-delim").value = known ? t.delimUsed : "custom";
  $("save-custom").value = known ? "" : escapeDelimiter(t.delimUsed);
  $("save-custom").hidden = known;
  $("save-enc").value = t.enc === "EUC-KR" ? "cp949" : t.bom ? "utf8bom" : "utf8";
  $("save-view-row").hidden = t.view === null;
  $("save-view").checked = t.view !== null;
  if (t.view) $("save-view-count").textContent = `${t.view.count.toLocaleString()}행`;
  const moved = t.order.some((c, i) => c !== i);
  $("save-cols").hidden = t.hidden.size === 0 && !moved;
  saveNote("");
  askLoss(null);
  saveDialog.showModal();
}

function savedName(path, delim) {
  const stem = baseName(path).replace(/\.(csv|tsv|txt)$/i, "");
  const ext = { ",": "csv", "\t": "tsv" }[delim] ?? "txt";
  return `${stem}_saved.${ext}`;
}

function lockSave(locked) {
  for (const el of saveDialog.querySelectorAll("select, input, #save-ok")) el.disabled = locked;
}

function askLoss(request) {
  lossy = request;
  $("save-ok").textContent = request ? "바꿔서 저장" : "저장 위치 선택";
}

// Request from the dialog's fields, or null if it is incomplete or cancelled.
async function newRequest(t) {
  const custom = $("save-delim").value === "custom";
  const delimiter = custom ? unescapeDelimiter($("save-custom").value) : $("save-delim").value;
  if (!validDelimiter(delimiter)) {
    saveNote(BAD_DELIMITER, true);
    return null;
  }
  const dir = t.path.slice(0, t.path.length - baseName(t.path).length);
  const path = await invoke("pick_save_path", { dir, name: savedName(t.path, delimiter) });
  const view = t.view !== null && $("save-view").checked;
  return path && { path, delimiter, encoding: $("save-enc").value, view, header: t.headerOn, allowLossy: false };
}

async function runSave() {
  const t = target;
  if ($("save-ok").disabled) return;
  lockSave(true);
  try {
    const request = lossy ? { ...lossy, allowLossy: true } : await newRequest(t);
    if (!request) return;
    askLoss(null);
    const info = await writeFile(t, request);
    const lost = lossyPlace(t, info);
    if (!info.saved) {
      askLoss(request);
      const enc = $("save-enc").selectedOptions[0].textContent;
      saveNote(`${enc} 인코딩에 없는 글자가 있어 저장하지 않았습니다 (${lost}). 대체 문자(? 등)로 바꿔서 저장할까요?`, true);
      return;
    }
    const rows = (info.rows - offset(t)).toLocaleString();
    const changed = info.lossy_rows > 0 ? `, 글자가 바뀐 곳: ${lost}` : "";
    setMessage(`저장했습니다: ${baseName(request.path)} (${rows}행, ${(info.ms / 1000).toFixed(2)}초${changed})`, false, t);
    saveDialog.close();
  } catch (e) {
    const cancelled = String(e) === "cancelled";
    saveNote(cancelled ? "저장을 취소했습니다" : errorText(e), !cancelled);
  } finally {
    lockSave(false);
  }
}

// Where characters do not fit the encoding, e.g. "헤더, 3개 행, 첫 행 12".
function lossyPlace(t, info) {
  if (info.lossy_rows === 0) return "";
  const inHeader = t.headerOn && info.first_lossy === 0;
  const rows = info.lossy_rows - (inHeader ? 1 : 0);
  const parts = inHeader ? ["헤더"] : [];
  if (rows > 0) parts.push(`${rows.toLocaleString()}개 행`);
  if (!inHeader) parts.push(`첫 위치 ${rowNumber(info.first_lossy).toLocaleString()}행`);
  return parts.join(", ");
}

async function writeFile(t, request) {
  const total = request.view ? t.view.count : t.totalRows;
  const timer = setInterval(async () => {
    const done = await invoke("save_progress", { tab: t.id }).catch(() => 0);
    if (saving) saveNote(`저장 중... ${Math.min(100, Math.floor((100 * done) / Math.max(1, total)))}%`);
  }, 150);
  saving = t;
  saveNote("저장 중...");
  try {
    return await invoke("save_as", { tab: t.id, request });
  } finally {
    clearInterval(timer);
    saving = null;
  }
}

function closeSaveDialog() {
  if (saving) invoke("cancel_save", { tab: saving.id }).catch(() => {});
  else if (!$("save-ok").disabled) saveDialog.close(); // else the file picker is open
}

$("btn-save").addEventListener("click", openSaveDialog);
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
