"use strict";

const byId = (id) => document.getElementById(id);
const ui = Object.fromEntries([
  "setup", "display", "preset", "bandwidth", "start", "stop", "notice", "status-pill",
  "screen", "screen-title", "screen-detail", "video-stat", "audio-stat", "viewer-stat",
  "empty", "peers", "add", "invite-dialog", "offer", "copy", "close", "reply-form", "reply",
  "invite-notice", "accept", "exit", "audio-source", "diagnostics", "diagnostics-dialog",
  "close-diagnostics", "log-location", "log-lines",
].map((id) => [id, byId(id)]));
const key = document.querySelector('meta[name="nexo-key"]').content;
const labels = {
  pending: "Aguardando resposta",
  connecting: "Conectando",
  connected: "Assistindo",
  disconnected: "Conexão interrompida",
  failed: "Falha na conexão",
};

let presets = [];
let displays = [];
let status = { broadcast: null, error: null };
let busy = false;
let leaving = false;
let inviteId = null;
let peerKey = "";
let serverError = null;
let requestVersion = 0;

async function api(path, data) {
  const request = data === undefined ? {} : {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-Nexo-Key": key },
    body: JSON.stringify(data),
  };
  const response = await fetch("/api/" + path, request);
  const result = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(result.error || "O Janjinha não conseguiu concluir a operação.");
  return result;
}

function notice(message = "", error = false, modal = false) {
  const box = modal ? ui["invite-notice"] : ui.notice;
  box.textContent = message;
  box.classList.toggle("error", error);
  if (!modal) box.hidden = !message;
}

async function refresh() {
  const version = ++requestVersion;
  const next = await api("status");
  if (version !== requestVersion || leaving) return;
  status = next;
  if (next.error && next.error !== serverError) {
    notice(next.error, true);
  }
  serverError = next.error;
  if (inviteId && !next.broadcast?.peers.some((peer) => peer.id === inviteId)) {
    ui["invite-dialog"].close();
    notice("Esse convite não está mais ativo.", true);
  }
  render();
}

async function perform(task, progress, modal = false) {
  if (busy || leaving) return;
  busy = true;
  notice(progress, false, modal);
  render();
  try {
    await task();
    if (!leaving) await refresh();
  } catch (error) {
    notice(error.message, true, modal);
  } finally {
    busy = false;
    render();
  }
}

let audioKbps = 0;

function bandText(preset) {
  return ((preset.kbps + audioKbps) / 1000).toLocaleString("pt-BR", {
    maximumFractionDigits: 1,
  }) + " Mb/s por amigo";
}

function render() {
  const broadcast = status.broadcast;
  const active = Boolean(broadcast);
  const viewers = broadcast?.peers.filter((peer) => peer.state === "connected").length ?? 0;
  const measurements = broadcast?.metrics;
  const starting = status.starting === true;
  const locked = busy || leaving;
  ui.start.hidden = active;
  ui.stop.hidden = !active;
  ui.start.disabled = locked || starting || !ui.display.value || !ui.preset.value;
  ui.display.disabled = locked || active || !ui.display.value;
  ui.preset.disabled = locked || active || presets.length === 0;
  ui.stop.disabled = locked;
  ui.add.disabled = locked || !active || broadcast.peers.length >= 8;
  ui.exit.disabled = locked;
  ui.accept.disabled = locked;
  ui.close.disabled = locked;

  ui["status-pill"].lastChild.textContent = leaving ? "Encerrada" : active ? "Transmitindo" : "Inativa";
  ui["status-pill"].classList.toggle("live", active);
  ui.screen.classList.toggle("on", active);
  ui["screen-title"].textContent = leaving ? "Aplicativo encerrado" : active ? "Tela sendo compartilhada" : "Tela em espera";
  ui["screen-detail"].textContent = leaving ? "Você já pode fechar esta aba." :
    active ? `${broadcast.source} · ${broadcast.codec}` : "A captura começa quando você iniciar.";
  ui["video-stat"].textContent = active ?
    `${broadcast.preset.width} × ${broadcast.preset.height} · ${measurements?.encoded_fps ?? broadcast.preset.fps} fps` : "—";
  ui["audio-stat"].textContent = !active ? "—" : !measurements ? "Opus · estéreo" :
    measurements.audio_buffers === 0 ? "Sem amostras" :
    measurements.audio_dbfs === null || measurements.audio_dbfs < -65 ? "Silencioso" :
    `Opus · ${Math.round(measurements.audio_dbfs)} dBFS`;
  ui["viewer-stat"].textContent = viewers;
  const preset = presets.find((option) => option.id === ui.preset.value);
  ui.bandwidth.textContent = preset ? "Envio previsto de " + bandText(preset) : "";
  ui.empty.hidden = Boolean(broadcast?.peers.length);
  ui.empty.textContent = active ? "Nenhum amigo convidado." : "Inicie a transmissão para criar um convite.";

  const peers = broadcast?.peers ?? [];
  const nextKey = JSON.stringify([peers.map(({ id, state }) => [id, state]), locked]);
  if (nextKey !== peerKey) {
    ui.peers.replaceChildren(...peers.map(peerRow));
    peerKey = nextKey;
  }
}

function peerRow(peer, index) {
  const item = document.createElement("li");
  item.className = "peer";
  const name = document.createElement("strong");
  name.textContent = "Convite " + (index + 1);
  const label = document.createElement("span");
  label.className = "pill";
  label.classList.toggle("live", peer.state === "connected");
  label.classList.toggle("warn", ["failed", "disconnected"].includes(peer.state));
  label.append(document.createElement("span"), labels[peer.state]);
  item.append(name, label);
  if (peer.invite && peer.state === "pending") {
    item.append(rowButton("Abrir convite", () => showInvite(peer.id, peer.invite)));
  }
  item.append(rowButton("Remover", () => {
    perform(async () => {
      await api("remove", { id: peer.id });
      notice("");
    }, "Removendo conexão…");
  }));
  if (peer.state === "failed") {
    const note = document.createElement("p");
    note.className = "peer-note";
    note.textContent = "As duas redes precisam permitir comunicação direta por UDP.";
    item.append(note);
  }
  return item;
}

function rowButton(label, action) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "button small quiet";
  button.disabled = busy || leaving;
  button.textContent = label;
  button.addEventListener("click", action);
  return button;
}

function showInvite(id, code) {
  inviteId = id;
  ui.offer.value = code;
  ui.reply.value = "";
  notice("", false, true);
  ui["invite-dialog"].showModal();
}

ui.preset.addEventListener("change", render);
ui.setup.addEventListener("submit", (event) => {
  event.preventDefault();
  if (!ui.display.value) return;
  const display = displays.find((screen) => String(screen.id) === ui.display.value);
  perform(async () => {
    await api("start", { display: Number(ui.display.value), preset: ui.preset.value });
    notice("");
  }, display?.system_picker ? "Escolha a tela na janela do sistema." : "Iniciando a captura…");
});
ui.stop.addEventListener("click", () => perform(async () => {
  await api("stop", {});
  notice("");
}, "Encerrando a transmissão…"));
ui.add.addEventListener("click", () => perform(async () => {
  const invite = await api("invite", {});
  await refresh();
  notice("");
  showInvite(invite.id, invite.code);
}, "Preparando o convite e os endereços da conexão…"));
ui["reply-form"].addEventListener("submit", (event) => {
  event.preventDefault();
  const code = ui.reply.value.trim();
  if (!code || !inviteId) return;
  perform(async () => {
    await api("answer", { code, id: inviteId });
    ui["invite-dialog"].close();
    notice("Resposta aceita. Aguardando a conexão direta.");
  }, "Validando a resposta…", true);
});
ui.close.addEventListener("click", () => ui["invite-dialog"].close());
ui["invite-dialog"].addEventListener("cancel", (event) => {
  if (busy) event.preventDefault();
});
ui["invite-dialog"].addEventListener("close", () => { inviteId = null; });
ui.copy.addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(ui.offer.value);
    notice("Convite copiado.", false, true);
  } catch {
    ui.offer.focus();
    ui.offer.select();
    notice("Pressione Ctrl+C para copiar o código selecionado.", false, true);
  }
});
ui.exit.addEventListener("click", () => perform(async () => {
  await api("exit", {});
  leaving = true;
  status = { broadcast: null, error: null };
  notice("");
}, "Encerrando o Janjinha…"));

async function updateDiagnostics() {
  try {
    const data = await api("diagnostics");
    ui["log-location"].textContent = data.path || "Log desta sessão disponível para download.";
    const log = ui["log-lines"];
    const follow = log.scrollHeight - log.scrollTop - log.clientHeight < 32;
    const recent = data.recent.join("\n");
    if (recent !== log.textContent) {
      log.textContent = recent;
      if (follow) log.scrollTop = log.scrollHeight;
    }
  } catch {
    ui["log-location"].textContent = "O aplicativo local está indisponível.";
  }
}

ui.diagnostics.addEventListener("click", () => {
  ui["diagnostics-dialog"].showModal();
  updateDiagnostics();
});
ui["close-diagnostics"].addEventListener("click", () => ui["diagnostics-dialog"].close());

async function init() {
  try {
    const config = await api("config");
    presets = config.presets;
    audioKbps = config.audio_kbps;
    displays = config.displays;
    ui["audio-source"].textContent = config.audio_source;
    ui.display.replaceChildren(...displays.map((screen) =>
      new Option(screen.system_picker ? "Escolher no seletor do sistema" :
        `Tela ${screen.id + 1} · ${screen.width} × ${screen.height}${screen.primary ? " (principal)" : ""}`, screen.id)
    ));
    if (!displays.length) {
      ui.display.add(new Option("Nenhuma tela disponível", ""));
      notice("Nenhuma tela disponível. Abra o Janjinha a partir da sua sessão gráfica.", true);
    }
    ui.preset.replaceChildren(...presets.map((preset) =>
      new Option(`Até ${preset.height}p · ${preset.fps} fps`, preset.id)
    ));
    ui.preset.value = "1080p30";
    await refresh();
  } catch (error) {
    notice(error.message, true);
  }
  render();
  window.setInterval(() => {
    if (ui["diagnostics-dialog"].open && !document.hidden) updateDiagnostics();
    if (!busy && !leaving && !document.hidden) {
      refresh().catch(() => notice("O aplicativo local foi fechado ou perdeu a conexão.", true));
    }
  }, 1600);
}
init();
