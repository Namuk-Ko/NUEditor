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
  $("save-custom").value = known ? "" : delimiterLabel(t.delimUsed);
  $("save-custom").hidden = known;
  $("save-enc").value = t.enc === "EUC-KR" ? "cp949" : t.bom ? "utf8bom" : "utf8";
  $("save-view-row").hidden = t.view === null;
  $("save-view").checked = t.view !== null;
  if (t.view) $("save-view-count").textContent = `${t.view.count.toLocaleString()}행`;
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
    saveNote("구분자를 입력하세요. 따옴표와 줄바꿈은 쓸 수 없습니다", true);
    return null;
  }
  const dir = t.path.slice(0, t.path.length - baseName(t.path).length);
  const path = await invoke("pick_save_path", { dir, name: savedName(t.path, delimiter) });
  const view = t.view !== null && $("save-view").checked;
  return path && { path, delimiter, encoding: $("save-enc").value, view, header: t.headerOn, allowLossy: false };
}

async function runSave() {
  const t = target;
  lockSave(true);
  try {
    const request = lossy ? { ...lossy, allowLossy: true } : await newRequest(t);
    if (!request) return;
    askLoss(null);
    const info = await writeFile(t, request);
    const count = info.lossy_rows.toLocaleString();
    if (!info.saved) {
      askLoss(request);
      const enc = $("save-enc").selectedOptions[0].textContent;
      const first = info.first_lossy === null ? 0 : rowNumber(info.first_lossy);
      saveNote(`${enc}(으)로 옮길 수 없는 글자가 ${count}개 행에 있어 저장하지 않았습니다 (첫 위치: ${first > 0 ? `${first.toLocaleString()}행` : "헤더"}). 대체 문자(? 등)로 바꿔서 저장할까요?`, true);
      return;
    }
    const lost = info.lossy_rows > 0 ? `, 글자가 바뀐 행 ${count}개` : "";
    setMessage(`저장 완료: ${baseName(request.path)} (${info.rows.toLocaleString()}행, ${(info.ms / 1000).toFixed(2)}초${lost})`, false, t);
    saveDialog.close();
  } catch (e) {
    saveNote(saveErrorText(e), String(e) !== "cancelled");
  } finally {
    lockSave(false);
  }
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

function saveErrorText(e) {
  const s = String(e);
  if (s === "cancelled") return "저장을 취소했습니다";
  if (s === "the file is open") return "지금 열려 있는 파일에는 덮어쓸 수 없습니다. 다른 이름을 골라 주세요";
  if (s === "the delimiter does not exist in the encoding of the open file") return "이 구분자는 원본 파일의 인코딩에 없는 문자라 쓸 수 없습니다";
  if (s === "the delimiter does not exist in this encoding") return "이 구분자는 선택한 인코딩으로 저장할 수 없습니다";
  return `저장하지 못했습니다: ${s}`;
}

function closeSaveDialog() {
  if (saving) invoke("cancel_save", { tab: saving.id }).catch(() => {});
  else if (!$("save-ok").disabled) saveDialog.close(); // else the file picker is open
}

$("btn-save").addEventListener("click", openSaveDialog);
$("save-ok").addEventListener("click", runSave);
$("save-cancel").addEventListener("click", closeSaveDialog);
// Escape while saving cancels the save and keeps the dialog for the message.
saveDialog.addEventListener("cancel", (e) => { e.preventDefault(); closeSaveDialog(); });
$("save-delim").addEventListener("change", () => {
  const custom = $("save-delim").value === "custom";
  $("save-custom").hidden = !custom;
  if (custom) $("save-custom").focus();
});
// A changed setting makes the pending question obsolete.
saveDialog.addEventListener("change", () => { if (lossy) { askLoss(null); saveNote(""); } });
