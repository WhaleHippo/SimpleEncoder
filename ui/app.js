"use strict";

const { core, dialog, window: appWindow } = window.__TAURI__;
const el = id => document.getElementById(id);
const play = el("action-icon").getAttribute("d");
const stop = "M5 5h14v14H5z";
const plus = "M11 3h2v8h8v2h-8v8h-2v-8H3v-2h8z";
let selection = null;
let phase = "empty";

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

function feedback(text = "", kind = "") {
  el("feedback").hidden = !text;
  el("feedback").className = kind;
  el("message").textContent = text;
  el("percent").textContent = "";
  el("progress").hidden = kind !== "busy";
}

function busy() {
  return ["loading", "running", "cancelling"].includes(phase);
}

function render(next) {
  phase = next;
  const loading = phase === "loading";
  const done = phase === "done";
  const encoding = phase === "running" || phase === "cancelling";
  el("empty").hidden = loading || !!selection;
  el("loading").hidden = !loading;
  el("source").hidden = loading || !selection;
  el("drop").classList.toggle("filled", !!selection);
  el("remove").hidden = busy();
  el("change").disabled = !selection || busy() || done;
  el("destination").value = selection?.output || "";
  el("destination").title = el("destination").value;
  el("codecs").textContent = selection && !selection.info.audioCodec ? "H.264 · 무음" : "H.264 + AAC";
  el("action").disabled = !selection || loading || phase === "cancelling";
  el("action").classList.toggle("primary", !encoding);
  el("action-icon").setAttribute("d", done ? plus : encoding ? stop : play);
  el("action-label").textContent = done ? "다른 파일 선택" :
    phase === "cancelling" ? "취소 중…" : encoding ? "인코딩 취소" : "인코딩 시작";
}

async function load(input) {
  if (!input || busy()) return;
  const previous = phase;
  feedback();
  render("loading");
  try {
    const result = await core.invoke("inspect", { input });
    const { info, thumbnail } = result;
    const meta = [
      info.width + " × " + info.height,
      info.fps && Number(info.fps.toFixed(2)) + " fps",
      info.duration && formatTime(info.duration),
      formatSize(info.size),
    ];
    selection = { ...result, input };
    el("name").textContent = input.split(/[\\/]/).pop();
    el("name").title = input;
    el("details").textContent = meta.filter(Boolean).join("　·　");
    el("thumbnail").src = thumbnail ? "data:image/jpeg;base64," + thumbnail : "video.svg";
    render("ready");
  } catch (error) {
    render(previous);
    feedback(String(error), "error");
  }
}

async function choose() {
  try {
    const path = await dialog.open({
      title: "동영상 선택",
      filters: [
        { name: "동영상", extensions: ["mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "flv", "ts", "m2ts", "mts", "mpeg", "mpg", "3gp", "ogv"] },
        { name: "모든 파일", extensions: ["*"] },
      ],
    });
    await load(path);
  } catch (error) {
    feedback(String(error), "error");
  }
}

el("choose").onclick = choose;
el("remove").onclick = () => {
  selection = null;
  el("thumbnail").removeAttribute("src");
  feedback();
  render("empty");
  el("choose").focus();
};

el("change").onclick = async () => {
  try {
    const output = await dialog.save({
      title: "저장 위치 선택",
      defaultPath: selection.output,
      filters: [{ name: "MP4", extensions: ["mp4"] }],
    });
    if (!output) return;
    selection.output = /\.mp4$/i.test(output) ? output : output + ".mp4";
    feedback();
    render("ready");
  } catch (error) {
    feedback(String(error), "error");
  }
};

async function encode() {
  const { input, output, info } = selection;
  render("running");
  feedback("인코딩 중", "busy");
  const progress = new core.Channel();
  // Allow cancellation once the worker has registered this job.
  el("action").disabled = true;
  el("progress").value = 0;
  progress.onmessage = seconds => {
    if (phase !== "running") return;
    el("action").disabled = false;
    if (info.duration) {
      const percent = Math.min(99, Math.floor(100 * seconds / info.duration));
      el("progress").value = percent;
      el("percent").textContent = percent + "%";
    } else {
      el("progress").removeAttribute("value");
      el("percent").textContent = formatTime(seconds);
    }
  };
  try {
    const outcome = await core.invoke("encode", { input, output, progress });
    if (outcome === "completed") {
      render("done");
      feedback("인코딩이 완료되었습니다.", "success");
    } else {
      render("ready");
      feedback("인코딩을 취소했습니다.");
    }
  } catch (error) {
    render("ready");
    feedback(String(error), "error");
  }
}

el("action").onclick = async () => {
  if (phase === "done") return choose();
  if (phase === "ready") return encode();
  if (phase !== "running") return;
  render("cancelling");
  try {
    await core.invoke("cancel");
  } catch (error) {
    if (phase === "cancelling") {
      render("running");
      feedback(String(error), "error");
    }
  }
};

appWindow.getCurrentWindow().onDragDropEvent(({ payload }) => {
  if (busy()) return;
  el("drop").classList.toggle("over", ["enter", "over"].includes(payload.type));
  if (payload.type === "drop") {
    if (payload.paths.length === 1) load(payload.paths[0]);
    else feedback("동영상을 한 번에 하나씩 선택해 주세요.", "error");
  }
}).catch(() => feedback("끌어놓기를 사용할 수 없습니다. 파일 선택을 이용해 주세요.", "error"));
