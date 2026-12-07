// OpenClaw chat window. Same-origin WebSocket to the Gateway (protocol v4).
// Everything the model or a tool returns is shown with textContent, never parsed as HTML.
"use strict";

(function () {
  const TOKEN_KEY = "openclaw.token";
  const SESSION_KEY = "openclaw.session";
  const PROTOCOL = 4;
  const REQUEST_TIMEOUT_MS = 30000;

  const $ = (id) => document.getElementById(id);
  const ui = {
    login: $("login"), loginForm: $("login-form"), token: $("token"), loginError: $("login-error"),
    app: $("app"), model: $("model"), session: $("session"), newSession: $("new-session"),
    status: $("status"), logout: $("logout"), messages: $("messages"),
    composer: $("composer"), input: $("input"), send: $("send"),
    kioskToggle: $("kiosk-toggle"), kiosk: $("kiosk"), kioskRefresh: $("kiosk-refresh"),
    kioskStatus: $("kiosk-status"), kioskMine: $("kiosk-mine"), kioskSystem: $("kiosk-system"),
    kioskNew: $("kiosk-new"),
  };
  // Starting an app can download images for many minutes.
  const KIOSK_TIMEOUT_MS = 65 * 60 * 1000;

  let ws = null;
  let nextId = 1;
  const pending = new Map();
  let connected = false;
  let retryMs = 1000;
  let retryTimer = null;
  let busyRuns = new Set();
  let thinking = null;
  let currentSession = sessionStorage.getItem(SESSION_KEY) || "main";

  function uuid() {
    if (crypto.randomUUID) return crypto.randomUUID();
    const b = crypto.getRandomValues(new Uint8Array(16));
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
    return h.slice(0, 8) + "-" + h.slice(8, 12) + "-" + h.slice(12, 16) + "-" + h.slice(16, 20) + "-" + h.slice(20);
  }

  function setStatus(text, kind) {
    ui.status.textContent = text;
    ui.status.className = "status" + (kind ? " " + kind : "");
  }

  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function scrollDown() {
    if (thinking) ui.messages.appendChild(thinking);
    ui.messages.scrollTop = ui.messages.scrollHeight;
  }

  function addMessage(role, text) {
    if (!text) return;
    ui.messages.appendChild(el("div", "msg " + role, text));
    scrollDown();
  }

  function addTool(text, failed) {
    ui.messages.appendChild(el("div", "tool" + (failed ? " failed" : ""), text));
    scrollDown();
  }

  function showThinking(on) {
    if (on && !thinking) {
      thinking = el("div", "thinking", "El agente está trabajando…");
      ui.messages.appendChild(thinking);
      scrollDown();
    } else if (!on && thinking) {
      thinking.remove();
      thinking = null;
    }
  }

  function refreshBusy() {
    const busy = busyRuns.size > 0;
    ui.send.disabled = busy || !connected;
    showThinking(busy);
  }

  function textOf(content) {
    if (typeof content === "string") return content;
    if (!Array.isArray(content)) return "";
    return content
      .filter((b) => b && b.type === "text" && typeof b.text === "string")
      .map((b) => b.text)
      .join("\n");
  }

  function preview(value) {
    let text;
    try { text = typeof value === "string" ? value : JSON.stringify(value); } catch (_) { text = ""; }
    if (!text) return "";
    return text.length > 160 ? text.slice(0, 160) + "…" : text;
  }

  // ---- protocol ----

  function request(method, params, timeoutMs) {
    return new Promise((resolve, reject) => {
      if (!ws || ws.readyState !== WebSocket.OPEN) {
        reject(new Error("sin conexión"));
        return;
      }
      const id = String(nextId++);
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error("sin respuesta del Gateway"));
      }, timeoutMs || REQUEST_TIMEOUT_MS);
      pending.set(id, { resolve, reject, timer });
      ws.send(JSON.stringify({ type: "req", id, method, params: params || {} }));
    });
  }

  function handleResponse(frame) {
    const entry = pending.get(String(frame.id));
    if (!entry) return;
    pending.delete(String(frame.id));
    clearTimeout(entry.timer);
    if (frame.ok) {
      entry.resolve(frame.payload);
    } else {
      const message = (frame.error && frame.error.message) || "error";
      entry.reject(new Error(message));
    }
  }

  function connect() {
    const token = sessionStorage.getItem(TOKEN_KEY);
    if (!token) {
      showLogin("");
      return;
    }
    clearTimeout(retryTimer);
    setStatus("Conectando…", "warn");
    const scheme = location.protocol === "https:" ? "wss:" : "ws:";
    const socket = new WebSocket(scheme + "//" + location.host + "/");
    ws = socket;

    socket.addEventListener("message", (event) => {
      let frame;
      try { frame = JSON.parse(event.data); } catch (_) { return; }
      if (frame.type === "res") {
        handleResponse(frame);
      } else if (frame.type === "event") {
        if (frame.event === "connect.challenge") {
          handshake(token);
        } else {
          handleEvent(frame.event, frame.payload || {});
        }
      }
    });

    socket.addEventListener("close", () => {
      if (ws !== socket) return;
      connected = false;
      for (const [, entry] of pending) {
        clearTimeout(entry.timer);
        entry.reject(new Error("conexión cerrada"));
      }
      pending.clear();
      busyRuns = new Set();
      refreshBusy();
      document.querySelectorAll(".approval .actions").forEach((node) => {
        const card = node.parentElement;
        node.remove();
        card.appendChild(el("span", "result", "Conexión perdida: la acción no se ejecutó."));
      });
      if (!sessionStorage.getItem(TOKEN_KEY)) return;
      setStatus("Desconectado; reintentando…", "warn");
      retryTimer = setTimeout(connect, retryMs);
      retryMs = Math.min(retryMs * 2, 15000);
    });
  }

  async function handshake(token) {
    try {
      const hello = await request("connect", {
        minProtocol: PROTOCOL,
        maxProtocol: PROTOCOL,
        auth: { token },
        role: "operator",
        client: { id: "openclaw-web", version: "1", platform: "web" },
      });
      connected = true;
      retryMs = 1000;
      showApp();
      setStatus("Conectado", "ok");
      ui.model.textContent = (hello && hello.snapshot && hello.snapshot.model) || "";
      refreshBusy();
      await loadSessions();
      await loadHistory();
    } catch (error) {
      const text = String(error.message || error);
      if (/auth|token|unauthor/i.test(text)) {
        sessionStorage.removeItem(TOKEN_KEY);
        if (ws) ws.close();
        showLogin("Token rechazado. Revisa que sea el del Gateway.");
      } else {
        setStatus("Error: " + text, "warn");
      }
    }
  }

  function handleEvent(name, payload) {
    if (name === "chat") {
      if (payload.sessionKey && payload.sessionKey !== currentSession) return;
      busyRuns.delete(payload.runId);
      if (payload.state === "error") {
        addMessage("error", "No se pudo completar: " + (payload.errorMessage || "error desconocido"));
      } else if (payload.message) {
        addMessage("assistant", textOf(payload.message.content));
      }
      refreshBusy();
    } else if (name === "agent") {
      if (payload.sessionKey && payload.sessionKey !== currentSession) return;
      const data = payload.data || {};
      if (payload.stream === "tool" && payload.phase === "start") {
        addTool("▸ " + (data.name || "herramienta") + " " + preview(data.input));
      } else if (payload.stream === "tool" && payload.phase === "end" && data.ok === false) {
        addTool("✗ " + (data.name || "herramienta") + " falló", true);
      }
    } else if (name === "approval.request") {
      showApproval(payload);
    }
  }

  function showApproval(req) {
    const card = el("div", "approval");
    card.appendChild(el("strong", null, "El agente pide tu aprobación"));
    card.appendChild(el("div", null, req.summary || ("Usar " + (req.tool || "una herramienta"))));
    const detail = el("pre", null, preview(req.input) ? JSON.stringify(req.input, null, 2) : "");
    if (detail.textContent) card.appendChild(detail);
    const actions = el("div", "actions");
    const yes = el("button", null, "Aprobar");
    yes.type = "button";
    const no = el("button", "deny", "Rechazar");
    no.type = "button";
    actions.append(yes, no);
    card.appendChild(actions);
    ui.messages.appendChild(card);
    scrollDown();

    const answer = async (approve) => {
      yes.disabled = true;
      no.disabled = true;
      try {
        await request("approval.resolve", { id: req.id, approve });
        actions.remove();
        card.appendChild(el("span", "result", approve ? "Aprobado." : "Rechazado."));
      } catch (error) {
        yes.disabled = false;
        no.disabled = false;
        card.appendChild(el("span", "result", "No se pudo enviar: " + error.message));
      }
    };
    yes.addEventListener("click", () => answer(true));
    no.addEventListener("click", () => answer(false));
  }

  // ---- sessions and history ----

  async function loadSessions() {
    let rows = [];
    try {
      const result = await request("sessions.list", {});
      rows = (result && result.sessions) || [];
    } catch (_) { /* the list is optional */ }
    const keys = rows.map((row) => row.key);
    if (!keys.includes(currentSession)) keys.unshift(currentSession);
    ui.session.replaceChildren();
    for (const key of keys) {
      const option = el("option", null, key);
      option.value = key;
      option.selected = key === currentSession;
      ui.session.appendChild(option);
    }
  }

  async function loadHistory() {
    ui.messages.replaceChildren();
    thinking = null;
    let messages = [];
    try {
      const result = await request("chat.history", { sessionKey: currentSession });
      messages = (result && result.messages) || [];
    } catch (error) {
      addMessage("error", "No se pudo leer el historial: " + error.message);
      return;
    }
    for (const message of messages) {
      const blocks = Array.isArray(message.content) ? message.content : [];
      if (message.role === "user") {
        addMessage("user", textOf(blocks));
      } else if (message.role === "assistant") {
        addMessage("assistant", textOf(blocks));
        for (const block of blocks) {
          if (block && block.type === "tool_use") {
            addTool("▸ " + block.name + " " + preview(block.input));
          }
        }
      }
    }
    if (messages.length === 0) {
      addMessage("assistant", "Hola. Dime qué necesitas y te guío paso a paso. " +
        "Antes de cambiar algo en el sistema te pediré aprobación aquí mismo.");
    }
    refreshBusy();
  }

  async function sendMessage() {
    const text = ui.input.value.trim();
    if (!text || !connected || busyRuns.size > 0) return;
    ui.input.value = "";
    addMessage("user", text);
    try {
      const result = await request("chat.send", {
        sessionKey: currentSession,
        message: text,
        idempotencyKey: uuid(),
      });
      if (result && result.runId) busyRuns.add(result.runId);
    } catch (error) {
      addMessage("error", "No se envió: " + error.message);
    }
    refreshBusy();
  }

  // ---- app kiosk ----

  function draft(text) {
    ui.input.value = text;
    ui.input.focus();
    ui.input.setSelectionRange(text.length, text.length);
  }

  function appCard(title, description, on, onLabel, offLabel) {
    const card = el("div", "app-card");
    const head = el("div", "title");
    head.appendChild(el("strong", null, title));
    head.appendChild(el("span", "badge" + (on ? " on" : ""), on ? onLabel : offLabel));
    card.appendChild(head);
    if (description) card.appendChild(el("div", "desc", description));
    const actions = el("div", "actions");
    card.appendChild(actions);
    return { card, actions };
  }

  function kioskButton(label, ghost, action) {
    const button = el("button", ghost ? "ghost" : null, label);
    button.type = "button";
    button.addEventListener("click", async () => {
      button.disabled = true;
      try {
        await action();
      } finally {
        button.disabled = false;
      }
    });
    return button;
  }

  async function kioskRun(label, method, params) {
    ui.kioskStatus.textContent = label + "…";
    try {
      await request(method, params, KIOSK_TIMEOUT_MS);
      ui.kioskStatus.textContent = label + ": hecho.";
    } catch (error) {
      ui.kioskStatus.textContent = label + ": " + error.message;
    }
    await loadKiosk(true);
  }

  function renderMine(apps) {
    ui.kioskMine.replaceChildren();
    if (!apps.length) {
      ui.kioskMine.appendChild(el("p", "muted", "Aún no hay apps tuyas."));
      return;
    }
    for (const app of apps) {
      const { card, actions } = appCard(app.name, app.description, app.published, "publicada", "privada");
      if (app.published) {
        const open = el("a", "open", "Abrir");
        open.href = app.url;
        open.target = "_blank";
        open.rel = "noopener noreferrer";
        actions.appendChild(open);
      }
      actions.appendChild(kioskButton(app.published ? "Retirar" : "Publicar", true, () =>
        kioskRun((app.published ? "Retirando " : "Publicando ") + app.name, "kiosk.publish",
          { app: app.id, published: !app.published })));
      actions.appendChild(kioskButton("Mejorar", true, async () =>
        draft("Mejora la app " + app.id + " (apps/" + app.id + "): ")));
      ui.kioskMine.appendChild(card);
    }
  }

  function renderSystem(apps, error) {
    ui.kioskSystem.replaceChildren();
    if (error) {
      ui.kioskSystem.appendChild(el("p", "error", error));
      return;
    }
    if (!apps) {
      ui.kioskSystem.appendChild(el("p", "muted", "Este equipo no tiene apps del sistema (solo en OpenClaw OS)."));
      return;
    }
    for (const app of apps) {
      const { card, actions } = appCard(app.id, app.description, app.active, "activa", "apagada");
      if (app.active && app.port) {
        const open = el("a", "open", "Abrir");
        open.href = "https://" + location.hostname + ":" + app.port + "/";
        open.target = "_blank";
        open.rel = "noopener noreferrer";
        actions.appendChild(open);
      }
      actions.appendChild(kioskButton(app.active ? "Desactivar" : "Activar", app.active, async () => {
        if (app.active && !confirm("¿Apagar " + app.id + "? Sus datos se conservan.")) return;
        await kioskRun((app.active ? "Apagando " : "Activando ") + app.id, "kiosk.set",
          { app: app.id, enabled: !app.active });
      }));
      ui.kioskSystem.appendChild(card);
    }
  }

  async function loadKiosk(keepStatus) {
    if (ui.kiosk.hidden) return;
    if (!keepStatus) ui.kioskStatus.textContent = "Cargando…";
    try {
      const data = await request("kiosk.list", {});
      renderMine(data.mine || []);
      renderSystem(data.system, data.systemError);
      if (!keepStatus) ui.kioskStatus.textContent = "";
    } catch (error) {
      ui.kioskStatus.textContent = "No se pudo cargar: " + error.message;
    }
  }

  ui.kioskToggle.addEventListener("click", () => {
    ui.kiosk.hidden = !ui.kiosk.hidden;
    ui.kioskToggle.setAttribute("aria-expanded", String(!ui.kiosk.hidden));
    loadKiosk(false);
  });
  ui.kioskRefresh.addEventListener("click", () => loadKiosk(false));
  ui.kioskNew.addEventListener("click", () => draft("Créame una app web que "));

  // ---- screens ----

  function showLogin(error) {
    ui.app.hidden = true;
    ui.login.hidden = false;
    ui.loginError.textContent = error || "";
    ui.token.value = "";
    ui.token.focus();
  }

  function showApp() {
    ui.login.hidden = true;
    ui.app.hidden = false;
    ui.input.focus();
  }

  ui.loginForm.addEventListener("submit", (event) => {
    event.preventDefault();
    const token = ui.token.value.trim();
    if (!token) return;
    sessionStorage.setItem(TOKEN_KEY, token);
    ui.loginError.textContent = "";
    connect();
  });

  ui.logout.addEventListener("click", () => {
    sessionStorage.removeItem(TOKEN_KEY);
    const socket = ws;
    ws = null;
    connected = false;
    clearTimeout(retryTimer);
    if (socket) socket.close();
    showLogin("");
  });

  ui.composer.addEventListener("submit", (event) => {
    event.preventDefault();
    sendMessage();
  });

  ui.input.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      sendMessage();
    }
  });

  ui.session.addEventListener("change", () => {
    currentSession = ui.session.value;
    sessionStorage.setItem(SESSION_KEY, currentSession);
    busyRuns = new Set();
    loadHistory();
  });

  ui.newSession.addEventListener("click", () => {
    const stamp = new Date().toISOString().slice(0, 16).replace(/[-:T]/g, "");
    currentSession = "chat-" + stamp;
    sessionStorage.setItem(SESSION_KEY, currentSession);
    const option = el("option", null, currentSession);
    option.value = currentSession;
    ui.session.appendChild(option);
    ui.session.value = currentSession;
    busyRuns = new Set();
    loadHistory();
  });

  connect();
})();
