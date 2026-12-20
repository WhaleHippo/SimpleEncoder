"use strict";

const { core, dialog, window: appWindow } = window.__TAURI__;
const el = id => document.getElementById(id);
const play = el("action-icon").getAttribute("d");
const stop = "M5 5h14v14H5z";
const plus = "M11 3h2v8h8v2h-8v8h-2v-8H3v-2h8z";
const statusLabels = { ready: "대기", completed: "완료", failed: "실패", cancelled: "취소됨" };
let files = [];
let directory = null;
let phase = "idle";
let dialogOpen = false;
let cancellation;
const active = new Set();

const pending = file => file.info && file.state !== "completed";
const done = () => files.length > 0 && !files.some(pending);
const busy = () => phase !== "idle" || dialogOpen;
const filename = path => path.split(/[\\/]/).pop();
const preview = file => file.thumbnail ? "data:image/jpeg;base64," + file.thumbnail : "video.svg";

// Check once per user action, even when the selection contains many files.
async function withTools(action) {
  if (busy()) return;
  dialogOpen = true;
  try {
    await core.invoke("check_tools");
  } catch (error) {
    const message = String(error);
    await dialog.message(message, {
      title: "FFmpeg 설치 안내",
      kind: "warning",
      buttons: { ok: "확인" },
    }).catch(() => feedback(message, "error"));
    return;
  } finally {
    dialogOpen = false;
  }
  await action?.();
}

function formatTime(seconds) {
  const n = Math.floor(seconds);
  return [Math.floor(n / 3600), Math.floor(n / 60) % 60, n % 60]
    .map(part => String(part).padStart(2, "0")).join(":");
}

function formatSize(bytes) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (bytes >= 1024 && i < units.length - 1) {
    bytes /= 1024;
    i++;
  }
  return Number(bytes.toFixed(1)) + " " + units[i];
}

function details(info) {
  return [
    info.width + " × " + info.height,
    info.fps && Number(info.fps.toFixed(2)) + " fps",
    info.duration && formatTime(info.duration),
    formatSize(info.size),
  ].filter(Boolean).join(files.length > 1 ? "  ·  " : "　·　");
}

function feedback(text = "", kind = "") {
  el("feedback").hidden = !text;
  el("feedback").className = kind;
  el("message").textContent = text;
  el("percent").textContent = "";
  el("progress").hidden = kind !== "busy";
}

function showProgress(file, seconds) {
  const progress = file.row ? file.row.querySelector("progress") : el("progress");
  const label = file.row ? file.row.querySelector(".file-status") : el("percent");
  if (file.info.duration) {
    const percent = Math.min(99, Math.floor(100 * seconds / file.info.duration));
    progress.value = percent;
    label.textContent = percent + "%";
  } else {
    progress.removeAttribute("value");
    label.textContent = formatTime(seconds);
  }
}

function updateSummary() {
  const completed = files.filter(file => file.state === "completed").length;
  const failed = files.filter(file => file.state === "failed").length;
  const summary = ["동영상 " + files.length + "개"];
  if (completed) summary.push("완료 " + completed + "개");
  if (failed) summary.push("실패 " + failed + "개");
  el("summary").textContent = summary.join("　·　");
}

function updateRow(file) {
  const { row, state } = file;
  row.dataset.state = state;
  row.querySelector("p").hidden = state === "running";
  row.querySelector("progress").hidden = state !== "running";
  if (state === "running") {
    showProgress(file, 0);
  } else {
    const detail = row.querySelector("p");
    detail.textContent = file.error || (state === "completed" ? file.output : details(file.info));
    detail.title = file.error || file.output;
    row.querySelector(".file-status").textContent = statusLabels[state];
  }
}

function createRow(file) {
  const row = el("file-template").content.firstElementChild.cloneNode(true);
  const name = filename(file.input);
  row.querySelector("img").src = preview(file);
  row.querySelector("strong").textContent = name;
  row.querySelector("strong").title = file.input;
  row.querySelector("progress").setAttribute("aria-label", name + " 인코딩 진행률");
  const remove = row.querySelector("button");
  remove.setAttribute("aria-label", name + " 제거");
  remove.onclick = () => removeFile(file);
  return row;
}

function renderRows() {
  const rows = files.map(file => {
    file.row ??= createRow(file);
    file.row.querySelector("button").hidden = busy();
    updateRow(file);
    return file.row;
  });
  el("files").replaceChildren(...rows);
  updateSummary();
}

function renderAction() {
  const encoding = phase === "running" || phase === "cancelling";
  const finished = done() && !encoding;
  el("action").disabled = !files.length || phase === "loading" || phase === "cancelling";
  el("action").classList.toggle("primary", !encoding);
  el("action-icon").setAttribute("d", finished ? plus : encoding ? stop : play);
  el("action-label").textContent = finished ? "다른 파일 선택" :
    phase === "cancelling" ? "취소 중…" : encoding ? "인코딩 취소" : "인코딩 시작";
}

function render() {
  const loading = phase === "loading";
  const single = files.length === 1 && !!files[0].info;
  const batch = files.length > 0 && !single;
  el("empty").hidden = loading || !!files.length;
  el("loading").hidden = !loading;
  el("source").hidden = loading || !single;
  el("batch").hidden = loading || !batch;
  el("drop").classList.toggle("filled", !!files.length);
  el("drop").classList.toggle("multiple", batch && !loading);
  el("remove").hidden = busy();
  el("add").hidden = !files.length || busy() || done();

  if (single) {
    const file = files[0];
    file.row = null;
    el("name").textContent = filename(file.input);
    el("name").title = file.input;
    el("details").textContent = details(file.info);
    el("thumbnail").src = preview(file);
  } else {
    el("thumbnail").removeAttribute("src");
  }
  if (batch) renderRows();
  else el("files").replaceChildren();
  el("change").disabled = busy() || !files.some(pending);
  el("destination").value = single ? files[0].output : directory || "";
  el("destination").placeholder = files.some(file => file.custom) ? "파일별 저장 위치" : "원본 파일과 같은 폴더";
  el("destination").title = el("destination").value;
  el("codecs").textContent = files.some(file => file.info) && !files.some(file => file.info?.audioCodec)
    ? "H.264 · 무음" : "H.264 + AAC";
  renderAction();
}

function removeFile(file) {
  if (busy()) return;
  files = files.filter(entry => entry !== file);
  if (!files.length) directory = null;
  feedback();
  render();
  if (!files.length) el("choose").focus();
  if (files.length === 1 && files[0].info) {
    if (done()) feedback("인코딩이 완료되었습니다.", "success");
    else if (files[0].error) feedback(files[0].error, "error");
  }
}

// The backend reserves existing files and previously chosen paths while naming the batch.
async function suggestOutputs(list, folder, preserveCustom) {
  const rename = file => pending(file) && !(preserveCustom && file.custom);
  const targets = list.filter(rename);
  if (!targets.length) return;
  const outputs = await core.invoke("suggest_outputs", {
    inputs: targets.map(file => file.input),
    directory: folder,
    reserved: list.filter(file => file.output && !rename(file)).map(file => file.output),
  });
  targets.forEach((file, i) => {
    file.output = outputs[i];
    file.custom = false;
  });
}

async function load(paths) {
  if (busy() || !paths?.length) return;
  if (typeof paths === "string") paths = [paths];
  const replace = done();
  const next = replace ? [] : [...files];
  const folder = replace ? null : directory;
  const inputs = [...new Set(paths)].filter(input => !next.some(file => file.input === input));
  if (!inputs.length) return feedback("이미 추가한 동영상입니다.");
  feedback();
  phase = "loading";
  render();
  try {
    for (const [index, input] of inputs.entries()) {
      el("loading").textContent = "동영상 정보를 읽는 중…" +
        (inputs.length > 1 ? " (" + (index + 1) + "/" + inputs.length + ")" : "");
      try {
        const result = await core.invoke("inspect", { input });
        next.push({ input, ...result, state: "ready" });
      } catch (error) {
        if (inputs.length === 1 && !next.length) throw error;
        next.push({ input, state: "failed", error: String(error) });
      }
    }
    if (next.length > 1) await suggestOutputs(next, folder, true);
    files = next;
    directory = folder;
  } catch (error) {
    feedback(String(error), "error");
  } finally {
    phase = "idle";
    render();
  }
}

async function choose() {
  if (busy()) return;
  dialogOpen = true;
  let paths;
  try {
    paths = await dialog.open({
      title: "동영상 선택",
      multiple: true,
      filters: [
        { name: "동영상", extensions: ["mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "flv", "ts", "m2ts", "mts", "mpeg", "mpg", "3gp", "ogv"] },
        { name: "모든 파일", extensions: ["*"] },
      ],
    });
  } catch (error) {
    feedback(String(error), "error");
  } finally {
    dialogOpen = false;
  }
  await load(paths);
}

el("choose").onclick = el("add").onclick = () => withTools(choose);
el("remove").onclick = () => removeFile(files[0]);

el("change").onclick = async () => {
  if (busy()) return;
  dialogOpen = true;
  try {
    if (files.length > 1) {
      const folder = await dialog.open({
        title: "저장 폴더 선택",
        directory: true,
        defaultPath: directory || undefined,
      });
      if (!folder) return;
      await suggestOutputs(files, folder, false);
      directory = folder;
    } else {
      const output = await dialog.save({
        title: "저장 위치 선택",
        defaultPath: files[0].output,
        filters: [{ name: "MP4", extensions: ["mp4"] }],
      });
      if (!output) return;
      files[0].output = /\.mp4$/i.test(output) ? output : output + ".mp4";
      files[0].custom = true;
      directory = null;
    }
    feedback();
  } catch (error) {
    feedback(String(error), "error");
  } finally {
    dialogOpen = false;
    render();
  }
};

async function encodeOne(file) {
  const progress = new core.Channel();
  let registered;
  const started = new Promise(resolve => { registered = resolve; });
  active.add(started);
  file.state = "running";
  if (file.row) updateRow(file);
  progress.onmessage = seconds => {
    registered();
    if (active.has(started) && phase === "running") showProgress(file, seconds);
  };
  try {
    const { input, output } = file;
    file.state = await core.invoke("encode", { input, output, progress });
  } catch (error) {
    file.error = String(error);
    file.state = "failed";
  } finally {
    registered();
    active.delete(started);
    if (file.row) {
      updateRow(file);
      updateSummary();
    }
  }
}

async function encode() {
  const queue = files.filter(pending);
  for (const file of queue) {
    file.state = "ready";
    file.error = "";
  }
  phase = "running";
  cancellation = null;
  render();
  feedback();
  if (files.length === 1) {
    feedback("인코딩 중", "busy");
    showProgress(files[0], 0);
  }

  let cursor = 0;
  async function worker() {
    while (phase === "running" && cursor < queue.length) {
      await encodeOne(queue[cursor++]);
    }
  }
  await Promise.all([worker(), worker()]);
  if (cancellation) await cancellation;
  for (const file of queue) {
    if (file.state === "ready") file.state = "cancelled";
  }
  phase = "idle";
  render();
  const cancelled = queue.some(file => file.state === "cancelled");
  if (cancelled) feedback("인코딩을 취소했습니다.");
  else if (files.length === 1) {
    if (files[0].error) feedback(files[0].error, "error");
    else feedback("인코딩이 완료되었습니다.", "success");
  }
}

el("action").onclick = () => {
  if (phase === "running") {
    phase = "cancelling";
    renderAction();
    // Stop taking new work now. Send cancel after all in-flight jobs have registered.
    cancellation = Promise.all(active)
      .then(() => active.size ? core.invoke("cancel") : null)
      .catch(error => feedback(String(error), "error"));
  } else if (!busy()) {
    withTools(done() ? choose : encode);
  }
};

appWindow.getCurrentWindow().onDragDropEvent(({ payload }) => {
  if (busy()) return;
  el("drop").classList.toggle("over", ["enter", "over"].includes(payload.type));
  if (payload.type === "drop") withTools(() => load(payload.paths));
}).catch(() => feedback("끌어놓기를 사용할 수 없습니다. 파일 선택을 이용해 주세요.", "error"));

withTools();
