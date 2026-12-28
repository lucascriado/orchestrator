const $ = (s, el = document) => el.querySelector(s);
/** Cria elementos sem innerHTML: textos de agentes nunca viram HTML. */
function h(tag, props = {}, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else if (k in el && k !== "list") el[k] = v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  el.append(...kids.flat().filter((k) => k != null && k !== false));
  return el;
}

const STATUS = {
  queued: "na fila", running: "rodando", done: "pronta", attention: "precisa de você", failed: "falhou", cancelled: "parada",
};
const MODES = {
  padrao: "padrão: executa e revisa", rapido: "rápido: só executa", completo: "completo: planeja, executa e revisa",
  gestor: "gestor: ele decide quem participa",
};
const ROLES = { manage: "coordena", plan: "planeja", execute: "executa", review: "revisa" };
const PROVIDERS = { claude: "Claude Code", opencode: "OpenCode", codex: "Codex (ChatGPT)" };
const active = (t) => t.status === "queued" || t.status === "running";

let S = { tasks: [], projects: [], agents: [], settings: {} };
let view = null; // { update?(), term?(event), resync?(), close?() }

let toastTimer;
function toast(msg) {
  const el = $("#toast");
  el.textContent = msg;
  el.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (el.hidden = true), 6000);
}

async function api(method, path, body) {
  let res;
  try {
    res = await fetch("/api" + path, {
      method,
      headers: body ? { "content-type": "application/json" } : {},
      body: body && JSON.stringify(body),
    });
  } catch {
    throw new Error("o servidor não respondeu; o orchestrator está aberto?");
  }
  if (!res.ok) {
    const text = await res.text();
    let msg = text;
    try { msg = JSON.parse(text).error; } catch {}
    throw Object.assign(new Error(msg || `erro ${res.status}`), { status: res.status });
  }
  return res;
}
/** Roda uma ação de botão: trava o botão e mostra o erro, se houver. */
const act = (fn) => async (e) => {
  const b = e?.currentTarget;
  if (b) b.disabled = true;
  try { await fn(e); } catch (err) { toast(err.message); }
  if (b) b.disabled = false;
};

/* ── em andamento ── */
/** Quadradinhos que varrem de um lado ao outro. O atraso vem do relógio, para a
    animação não recomeçar quando o trecho da tela é refeito. */
const loader = () => h("span", { class: "loader", "aria-hidden": "true", style: `--t:-${Date.now() % 1200}ms` },
  ...Array.from({ length: 5 }, () => h("i")));

/* ── avisos na aba ── */
/** Tarefas que terminaram e a pessoa ainda não abriu. */
let unseen = new Set();
const readUnseen = () => { try { unseen = new Set(JSON.parse(localStorage.unseen ?? "[]")); } catch { unseen = new Set(); } };
const saveUnseen = () => (localStorage.unseen = JSON.stringify([...unseen]));
const looking = (id) => document.visibilityState === "visible" && document.hasFocus() && here()[0] === "t" && here()[1] === id;

/** Compara com o estado anterior e marca o que acabou de terminar. */
function noteFinished(before, after) {
  const was = new Map(before.map((t) => [t.id, active(t)]));
  for (const t of after) {
    if (active(t)) unseen.delete(t.id);
    else if (was.get(t.id)) {
      quietUsage();
      if (t.status !== "cancelled" && !looking(t.id)) unseen.add(t.id);
    }
  }
  saveUnseen();
}
function markSeen() {
  const [page, id] = here();
  if (page === "t" && looking(id) && unseen.delete(id)) { saveUnseen(); chrome(); }
}

let frame = 0;
function tabIcon() {
  const news = S.tasks.filter((t) => unseen.has(t.id));
  const running = S.tasks.some((t) => t.status === "running");
  document.title = (news.length ? `(${news.length}) ` : "") + "orchestrator";
  const side = ["M3 4h10", "M12 3v10", "M13 12H3", "M4 13V3"];
  const box = side.map((d, i) => `<path d="${d}" stroke="${!running || i === frame % 4 ? "#fafafa" : "#5c5c5c"}" stroke-width="2"/>`).join("");
  const bad = news.some((t) => t.status !== "done");
  const n = news.length > 9 ? "+" : news.length;
  const badge = news.length ? `<path d="M6 6h10v10H6z" fill="${bad ? "#e5a84b" : "#4cc38a"}"/>
    <text x="11" y="14.4" font-family="monospace" font-size="10" font-weight="700" text-anchor="middle" fill="#0c0c0c">${n}</text>` : "";
  const href = "data:image/svg+xml," + encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M0 0h16v16H0z" fill="#161616"/>${box}${badge}</svg>`);
  const link = $("link[rel=icon]");
  if (link.href !== href) link.href = href;
}
setInterval(() => { if (S.tasks.some((t) => t.status === "running")) { frame++; tabIcon(); } }, 500);
addEventListener("focus", markSeen);
document.addEventListener("visibilitychange", markSeen);
// Outra janela do orchestrator viu a tarefa.
addEventListener("storage", (e) => { if (e.key === "unseen") { readUnseen(); chrome(); } });
readUnseen();

/* ── terminais ── */
const THEME = {
  background: "#0c0c0c", foreground: "#dbdbdb", cursor: "#dbdbdb", selectionBackground: "#4b4b4b",
  red: "#ff6b5e", green: "#4cc38a", yellow: "#e5a84b", blue: "#4f8bff",
};
function terminal(outer, opts = {}) {
  // O ajuste de colunas ignora o padding do elemento, então ele fica no de fora.
  const host = h("div", { class: "fit" });
  outer.append(host);
  const term = new Terminal({
    fontFamily: "OpenMono, ui-monospace, Menlo, Consolas, monospace", fontSize: 13, lineHeight: 1.25,
    theme: THEME, scrollback: 10000, convertEol: true, disableStdin: true, ...opts,
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(host);
  const ro = new ResizeObserver(() => { if (host.clientWidth && host.clientHeight) fit.fit(); });
  ro.observe(host);
  fit.fit();
  return { term, close() { ro.disconnect(); term.dispose(); } };
}

/* ── campo com @menção ── */
function mentionBox(attrs, onSubmit) {
  const box = h("div", { class: "suggest", hidden: true });
  const ta = h("textarea", attrs);
  let items = [], idx = 0;
  const token = () => /(^|[^\p{L}\p{N}_-])@([\p{L}\p{N}_-]*)$/u.exec(ta.value.slice(0, ta.selectionStart));
  const pick = (a) => {
    const at = ta.selectionStart - token()[2].length;
    ta.setRangeText(a.id + " ", at, ta.selectionStart, "end");
    ta.focus();
    refresh();
    ta.dispatchEvent(new Event("input"));
  };
  function refresh() {
    const m = token();
    items = m ? S.agents.filter((a) => a.id.startsWith(m[2].toLowerCase()) && a.id !== m[2].toLowerCase()) : [];
    idx = Math.min(idx, Math.max(0, items.length - 1));
    box.hidden = !items.length;
    box.replaceChildren(...items.map((a, i) =>
      h("button", { type: "button", class: i === idx ? "on" : "", onmousedown: (e) => { e.preventDefault(); pick(a); } },
        "@" + a.id, h("span", { class: "weak" }, ROLES[a.role]))));
  }
  ta.addEventListener("input", refresh);
  ta.addEventListener("click", refresh);
  ta.addEventListener("blur", () => (box.hidden = true));
  ta.addEventListener("keydown", (e) => {
    if (e.isComposing) return;
    if (!box.hidden) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        idx = (idx + (e.key === "ArrowDown" ? 1 : items.length - 1)) % items.length;
        return refresh();
      }
      if (e.key === "Tab" || e.key === "Enter") { e.preventDefault(); return pick(items[idx]); }
      if (e.key === "Escape") return void (box.hidden = true);
    }
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); onSubmit(); }
  });
  return { ta, box };
}

/* ── campo com imagens ── */
const TOKEN = /<@(anexo[1-9]\d*)>/g;
const tokensIn = (text) => [...text.matchAll(TOKEN)].map((m) => m[1]);
/** O campo que recebe o que for solto em qualquer lugar da página. */
let dropTo = null;

/**
 * mentionBox que aceita imagens soltas, coladas ou escolhidas. Cada uma entra no
 * texto como <@anexoN>; apagar do texto tira o anexo.
 * `state` = { text, files } sobrevive à troca de tela; `used` diz o último número já gasto.
 */
function composer(attrs, onSubmit, state, used = () => 0) {
  const { ta, box } = mentionBox({ ...attrs, value: state.text }, onSubmit);
  const strip = h("div", { class: "strip" });
  const input = h("input", { type: "file", accept: "image/png,image/jpeg,image/gif,image/webp", multiple: true, hidden: true });
  const button = h("button", { type: "button", onclick: () => input.click() }, "Anexar imagem");

  function sync() {
    state.text = ta.value;
    const now = new Set(tokensIn(ta.value));
    // Quem saiu do texto fica guardado, para o desfazer (Ctrl+Z) funcionar.
    const live = state.files.filter((f) => now.has(f.token));
    strip.hidden = !live.length;
    strip.replaceChildren(...live.map((f) => h("figure", { class: f.id ? "" : "sending" },
      h("img", { src: f.url, alt: f.name }), h("figcaption", {}, f.token),
      h("button", { type: "button", class: "x", "aria-label": "Tirar " + f.token, onclick: () => remove(f) }, "×"))));
  }
  function remove(f) {
    ta.value = ta.value.replace(new RegExp(` ?<@${f.token}>`, "g"), "").trimStart();
    sync();
  }
  function add(list) {
    if (ta.disabled) return toast("Aguarde ou pare a tarefa para anexar.");
    const images = [...list].filter((f) => /^image\/(png|jpeg|gif|webp)$/.test(f.type));
    if (images.length < list.length) toast("Só dá para anexar imagens PNG, JPG, GIF ou WebP.");
    for (const file of images) {
      if (file.size > 10 * 1024 * 1024) { toast(`${file.name} passa de 10 MB.`); continue; }
      const n = Math.max(used(), ...state.files.map((f) => Number(f.token.slice(5)))) + 1;
      const f = { token: "anexo" + n, name: file.name, url: URL.createObjectURL(file), id: null };
      state.files.push(f);
      const at = ta.selectionStart;
      const gap = at && !/\s/.test(ta.value[at - 1]) ? " " : "";
      ta.setRangeText(`${gap}<@${f.token}> `, at, ta.selectionEnd, "end");
      f.sent = fetch("/api/uploads", { method: "POST", body: file }).then(async (r) => {
        if (!r.ok) throw new Error((await r.json().catch(() => ({}))).error ?? "não consegui enviar a imagem");
        f.id = (await r.json()).id;
      }).catch((e) => { toast(e.message); remove(f); }).finally(sync);
    }
    if (images.length) ta.focus();
    sync();
  }
  input.addEventListener("change", () => { add(input.files); input.value = ""; });
  ta.addEventListener("input", sync);
  ta.addEventListener("paste", (e) => {
    // Copiar do Excel ou do Word traz texto e imagem: aí vale o texto.
    if (!e.clipboardData.files.length || e.clipboardData.types.includes("text/plain")) return;
    e.preventDefault();
    add(e.clipboardData.files);
  });
  const target = dropTo = { add, ta };
  sync();
  return {
    ta, box, strip, button, input, sync,
    /** Espera os envios e devolve o corpo do pedido. */
    async body() {
      await Promise.all(state.files.map((f) => f.sent));
      const now = new Set(tokensIn(ta.value));
      return { text: ta.value, attachments: state.files.filter((f) => f.id && now.has(f.token)).map(({ token, id }) => ({ token, id })) };
    },
    clear() {
      state.files.forEach((f) => URL.revokeObjectURL(f.url));
      state.files = [];
      ta.value = "";
      sync();
    },
    close() { if (dropTo === target) dropTo = null; },
  };
}
const hasFiles = (e) => e.dataTransfer?.types.includes("Files");
// Sem isto, soltar uma imagem fora do campo faria o navegador abrir o arquivo.
addEventListener("dragover", (e) => {
  if (!hasFiles(e)) return;
  e.preventDefault();
  dropTo?.ta.classList.add("drop");
});
addEventListener("dragleave", (e) => { if (!e.relatedTarget) dropTo?.ta.classList.remove("drop"); });
addEventListener("drop", (e) => {
  if (!hasFiles(e)) return;
  e.preventDefault();
  dropTo?.ta.classList.remove("drop");
  if (dropTo) dropTo.add(e.dataTransfer.files);
  else toast("Abra um projeto ou uma tarefa para anexar imagens.");
});

/* ── projetos ── */
const addProject = () => pickFolder((p) => { location.hash = "#/p/" + p.id; });

function home() {
  const last = S.projects.find((p) => p.id === localStorage.project) ?? S.projects[0];
  if (last) return void location.replace("#/p/" + last.id);
  return h("div", { class: "page" },
    h("h1", {}, "Adicione um projeto"),
    h("p", {}, "Um projeto é uma pasta do seu computador, com as próprias tarefas e branches."),
    h("button", { class: "primary", onclick: addProject }, "Escolher pasta"));
}

const drafts = new Map(); // projeto → texto e imagens ainda não enviados

function projectView(id, tab) {
  const get = () => S.projects.find((p) => p.id === id);
  if (!get()) return h("div", { class: "page" }, h("h1", {}, "Projeto não encontrado"), h("p", {}, h("a", { href: "#/" }, "Ver projetos")));
  localStorage.project = id;
  const changes = tab === "alteracoes";
  let git = null;

  /* nome */
  const title = h("div", { class: "row ptitle" });
  function showTitle() {
    title.replaceChildren(h("h1", {}, get().name),
      h("button", { class: "plain", onclick: editTitle }, "Renomear"),
      h("button", { class: "plain", onclick: act(async () => {
        const n = S.tasks.filter((t) => t.project_id === id).length;
        const hist = n ? ` e o histórico de ${n} ${n === 1 ? "tarefa" : "tarefas"}` : "";
        if (!confirm(`Remover ${get().name}${hist} do orchestrator? A pasta no computador não muda.`)) return;
        await api("DELETE", "/projects/" + id);
        await load();
        location.hash = "#/";
      }) }, "Remover"));
  }
  function editTitle() {
    const input = h("input", { value: get().name, maxLength: 60, "aria-label": "Nome do projeto" });
    const save = act(async () => {
      await api("PATCH", "/projects/" + id, { name: input.value });
      await load();
      chrome();
      showTitle();
    });
    input.addEventListener("keydown", (e) => { if (e.key === "Enter") save(); if (e.key === "Escape") showTitle(); });
    title.replaceChildren(h("div", { class: "grow" }, input), h("button", { class: "primary", onclick: save }, "Salvar"),
      h("button", { class: "plain", onclick: showTitle }, "Cancelar"));
    input.focus();
    input.select();
  }
  showTitle();

  /* branches */
  const branch = h("select", { "aria-label": "Branch", disabled: true });
  const bar = h("div", { class: "row branchbar" });
  const newBranch = h("div", { class: "row", hidden: true });
  const tabs = h("div", { class: "tabs" });
  const NEW = "nova";
  function showGit(g) {
    git = g;
    const opts = (kind, names) => names.map((n) => h("option", { value: kind + ":" + n }, n));
    branch.replaceChildren(...[
      g.detached && h("option", { value: "" }, "commit " + g.branch),
      h("optgroup", { label: "Neste computador" }, opts("local", g.local)),
      g.remote.length && h("optgroup", { label: "Só no remoto" }, opts("remote", g.remote)),
      h("option", { value: NEW }, "+ nova branch…"),
    ].filter(Boolean));
    branch.value = g.detached ? "" : "local:" + g.branch;
    branch.disabled = false;
    fetchBtn.hidden = !g.has_remote;
    showTabs();
  }
  const showTabs = () => tabs.replaceChildren(
    h("a", { href: "#/p/" + id, "aria-current": !changes && "page" }, "Nova tarefa"),
    h("a", { href: `#/p/${id}/alteracoes`, "aria-current": changes && "page" }, "Alterações" + (git?.changed ? ` (${git.changed})` : "")));
  let asked = 0;
  async function refresh() {
    const n = ++asked;
    try {
      const g = await (await api("GET", `/projects/${id}/git`)).json();
      if (n !== asked) return;
      if (newBranch.hidden) showGit(g);
      if (changes) await loadChanges();
    } catch (e) { toast(e.message); }
  }
  async function change(name, kind) {
    asked++;
    branch.disabled = true;
    try {
      const g = await (await api("POST", `/projects/${id}/branch`, { name, kind })).json();
      newBranch.hidden = true;
      showGit(g);
      toast("Agora em " + g.branch + ".");
      if (changes) loadChanges();
      return true;
    } catch (e) {
      toast(e.message);
      if (git && newBranch.hidden) showGit(git);
      branch.disabled = false;
      return false;
    }
  }
  const closeNew = () => { newBranch.hidden = true; showGit(git); };
  const nameInput = h("input", { placeholder: "nome-da-branch", "aria-label": "Nome da nova branch", spellcheck: false });
  const create = act(() => change(nameInput.value, "new"));
  nameInput.addEventListener("keydown", (e) => { if (e.key === "Enter") create(); if (e.key === "Escape") closeNew(); });
  newBranch.append(h("div", { class: "grow" }, nameInput), h("button", { class: "primary", onclick: create }, "Criar"),
    h("button", { class: "plain", onclick: closeNew }, "Cancelar"));
  branch.addEventListener("change", () => {
    if (branch.value === NEW) {
      newBranch.hidden = false;
      nameInput.value = "";
      nameInput.focus();
      return;
    }
    newBranch.hidden = true;
    const at = branch.value.indexOf(":");
    if (at > 0) change(branch.value.slice(at + 1), branch.value.slice(0, at));
  });
  const fetchBtn = h("button", { class: "plain", hidden: true, onclick: act(async () => {
    showGit(await (await api("POST", `/projects/${id}/fetch`)).json());
    toast("Branches atualizadas.");
  }) }, "Buscar do remoto");
  bar.append(h("span", { class: "weak" }, "branch"), branch, fetchBtn);
  showTabs();

  /* alterações */
  const body = h("div");
  let field = null;
  const diff = h("div");
  let shown = null;
  async function loadChanges() {
    const text = await (await api("GET", `/projects/${id}/diff`)).text();
    if (text === shown) return;
    shown = text;
    commitBox.hidden = !text.trim();
    renderDiff(diff, text, "Nenhuma alteração desde o último commit.");
  }
  const msg = h("input", { placeholder: "Mensagem do commit", "aria-label": "Mensagem do commit" });
  const commit = act(async () => {
    asked++;
    const g = await (await api("POST", `/projects/${id}/commit`, { message: msg.value })).json();
    msg.value = "";
    showGit(g);
    toast("Commit feito em " + g.branch + ".");
    await loadChanges();
  });
  msg.addEventListener("keydown", (e) => e.key === "Enter" && commit());
  const commitBox = h("div", { class: "row", hidden: true, style: "margin-bottom:16px" },
    h("div", { class: "grow" }, msg), h("button", { class: "primary", onclick: commit }, "Fazer commit de tudo"));

  if (changes) {
    body.append(commitBox, diff);
  } else {
    const submit = act(async () => {
      const t = await (await api("POST", "/tasks", { ...(await field.body()), project_id: id, mode: mode.value })).json();
      localStorage.mode = mode.value;
      field.clear();
      location.hash = "#/t/" + t.id;
    });
    if (!drafts.has(id)) drafts.set(id, { text: "", files: [] });
    field = composer({ rows: 5, placeholder: "O que precisa ser feito? Use @ para escolher os agentes e solte ou cole imagens aqui.", "aria-label": "Nova tarefa" }, submit, drafts.get(id));
    const mode = h("select", { "aria-label": "Fluxo" }, Object.entries(MODES).map(([k, v]) => h("option", { value: k }, v)));
    if (MODES[localStorage.mode]) mode.value = localStorage.mode;
    body.append(h("div", { class: "composer" }, field.ta, field.box, field.strip, field.input,
      h("div", { class: "row" }, mode, field.button, h("span", { class: "grow" }), h("button", { class: "primary", onclick: submit }, "Executar"))),
      h("p", { class: "weak small", style: "margin-top:16px" }, "Sem menção, o executor é escolhido pelas palavras-chave de cada agente."));
    setTimeout(() => field.ta.focus());
  }

  const statuses = () => S.tasks.filter((t) => t.project_id === id).map((t) => t.id + active(t)).join();
  let was = statuses();
  // Commits e trocas feitos fora daqui aparecem quando a pessoa volta para a aba.
  addEventListener("focus", refresh);
  view = {
    update() {
      if (!get()) return void (location.hash = "#/");
      if (!title.querySelector("input")) showTitle();
      const now = statuses();
      if (now !== was) refresh();
      was = now;
    },
    close() { removeEventListener("focus", refresh); field?.close(); },
  };
  refresh();
  return h("div", { class: changes ? "page wide" : "page" }, title,
    h("p", { class: "weak small path" }, get().path), bar, newBranch, tabs, body);
}

/** Um bloco por arquivo; o conteúdo só é montado quando aberto. */
function renderDiff(el, text, empty) {
  if (!text.trim()) return el.replaceChildren(h("p", { class: "weak" }, empty));
  const MAX = 3000;
  const files = text.trimEnd().split(/^(?=diff --git )/m).filter(Boolean).map((f) => f.trimEnd().split("\n"));
  el.replaceChildren(...files.map((lines) => {
    const start = lines.findIndex((l) => l.startsWith("@@"));
    const code = start < 0 ? [] : lines.slice(start);
    const meta = start < 0 ? lines : lines.slice(0, start);
    const pick = (p) => meta.find((l) => l.startsWith(p))?.slice(p.length).replace(/\t$/, "");
    const name = pick("+++ b/") ?? pick("--- a/") ?? pick("rename to ") ?? lines[0].replace(/^diff --git a\/.* b\//, "");
    const kind = meta.some((l) => l.startsWith("new file")) ? "novo" : meta.some((l) => l.startsWith("deleted")) ? "apagado"
      : meta.some((l) => l.startsWith("rename")) ? "renomeado" : "";
    const count = (c) => code.filter((l) => l[0] === c).length;
    const pre = h("pre", { class: "diff" });
    const d = h("details", {}, h("summary", {}, h("span", { class: "fname" }, name), kind && h("span", { class: "weak" }, kind),
      start < 0 ? h("span", { class: "weak" }, "sem texto para mostrar") : [h("span", { class: "s-done" }, "+" + count("+")), h("span", { class: "s-failed" }, "-" + count("-"))]), pre);
    d.addEventListener("toggle", () => {
      if (!d.open || pre.childElementCount) return;
      const rows = (code.length ? code : meta).slice(0, MAX);
      pre.append(...rows.map((l) => h("span", { class: { "@": "h", "+": "a", "-": "d" }[code.length ? l[0] : ""] ?? "" }, l || " ")));
      if (code.length > MAX) pre.append(h("span", { class: "weak" }, `… mais ${code.length - MAX} linhas`));
    });
    d.open = files.length <= 8 && code.length > 0 && code.length <= 400;
    return d;
  }));
}

/** Navega pelas pastas do computador e devolve o projeto escolhido. */
function pickFolder(done) {
  let at = "";
  const path = h("input", { "aria-label": "Caminho da pasta", spellcheck: false });
  const drives = h("div", { class: "row" });
  const list = h("div", { class: "folders" });
  const error = h("p", { class: "s-failed small", role: "alert", hidden: true });
  const fail = (msg) => { error.textContent = msg ?? ""; error.hidden = !msg; };
  let last = 0;
  async function open(to) {
    const n = ++last;
    try {
      const r = await (await api("GET", "/folders?path=" + encodeURIComponent(to))).json();
      if (n !== last) return false;
      at = r.path;
      path.value = r.path;
      fail();
      drives.replaceChildren(...(r.drives.length > 1 ? r.drives.map((d) => h("button", { onclick: () => open(d) }, d)) : []));
      list.replaceChildren(
        ...(r.parent ? [h("button", { onclick: () => open(r.parent) }, "↑ voltar")] : []),
        ...r.folders.map((f) => h("button", { onclick: () => open(f.path) }, h("span", {}, f.name), f.git && h("span", { class: "weak" }, "git"))),
        ...(r.folders.length ? [] : [h("p", { class: "weak" }, "Não há pastas aqui dentro.")]));
      list.scrollTop = 0;
      localStorage.folder = r.path;
      return true;
    } catch (e) {
      if (n === last) fail(e.message);
      return false;
    }
  }
  const use = async (e) => {
    const b = e.currentTarget;
    b.disabled = true;
    try {
      // O caminho digitado vale mesmo sem Enter.
      if (path.value.trim() !== at && !(await open(path.value))) return;
      let res;
      try {
        res = await api("POST", "/projects", { path: at });
      } catch (err) {
        if (err.status !== 409) throw err;
        if (!confirm("Esta pasta ainda não usa git, que mostra o que cada tarefa mudou. Criar um repositório nela?")) return;
        res = await api("POST", "/projects", { path: at, init: true });
      }
      const project = await res.json();
      localStorage.project = project.id;
      await load();
      dialog.close();
      done(project);
    } catch (err) {
      fail(err.message);
    } finally {
      b.disabled = false;
    }
  };
  path.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); open(path.value); } });
  const dialog = h("dialog", { "aria-label": "Escolher pasta", onclose: () => dialog.remove() },
    h("h2", {}, "Escolher pasta"), path, drives, list, error,
    h("div", { class: "row" }, h("span", { class: "grow" }),
      h("button", { class: "plain", onclick: () => dialog.close() }, "Cancelar"),
      h("button", { class: "primary", onclick: use }, "Usar esta pasta")));
  document.body.append(dialog);
  dialog.showModal();
  open(localStorage.folder ?? "").then((ok) => ok || open(""));
}

/* ── tarefa ── */
const secs = (s) => {
  const n = Math.round(((s.ended ?? Date.now()) - s.started) / 1000);
  return n < 60 ? `${n}s` : `${Math.floor(n / 60)}m${String(n % 60).padStart(2, "0")}s`;
};
const kilo = (n) => (n < 1000 ? String(n) : n < 999950 ? (n / 1000).toFixed(1).replace(".", ",") + "k" : (n / 1e6).toFixed(1).replace(".", ",") + "M");

function taskView(id) {
  const get = () => S.tasks.find((t) => t.id === id);
  if (!get()) return h("div", { class: "page" }, h("h1", {}, "Tarefa não encontrada"), h("p", {}, h("a", { href: "#/" }, "Criar uma nova")));
  const main = $("#main");
  main.className = "task";
  const head = h("div", { class: "thead" });
  const body = h("div", { class: "panes" });
  const diffEl = h("div", { class: "taskdiff", hidden: true });
  const panes = new Map();
  const images = h("div", { class: "strip" });
  let showDiff = false;

  const send = act(async () => {
    await api("POST", `/tasks/${id}/message`, await field.body());
    field.clear();
    if (showDiff) toggleDiff();
  });
  const spent = () => Math.max(0, ...(get()?.attachments ?? []).map((a) => Number(a.token.slice(5))));
  const field = composer({ "aria-label": "Mensagem" }, () => !btn.disabled && send(), { text: "", files: [] }, spent);
  const { ta } = field;
  const btn = h("button", { class: "primary", onclick: send }, "Enviar");
  const reply = h("div", { class: "reply composer" }, field.box, field.strip, field.input, h("div", { class: "row" }, h("div", { class: "grow" }, ta), field.button, btn));

  async function loadDiff() {
    let text;
    try { text = await (await api("GET", `/tasks/${id}/diff`)).text(); } catch (e) { text = ""; toast(e.message); }
    renderDiff(diffEl, text, "Nenhuma mudança.");
  }
  function toggleDiff() {
    showDiff = !showDiff;
    diffEl.hidden = !showDiff;
    body.hidden = showDiff;
    if (showDiff) loadDiff();
    update();
  }

  async function loadPane(p) {
    p.queue = [];
    try {
      const buf = new Uint8Array(await (await api("GET", `/tasks/${id}/log/${encodeURIComponent(p.agent)}`)).arrayBuffer());
      p.term.reset();
      p.term.write(buf);
      p.end = buf.length;
    } catch (e) { toast(e.message); }
    const q = p.queue;
    p.queue = null;
    q.forEach((e) => write(p, e));
  }
  const write = (p, e) => {
    if (p.queue) return p.queue.push(e);
    if (e.end > p.end) { p.term.write(e.data); p.end = e.end; }
  };
  function pane(agent) {
    const info = h("span");
    const host = h("div", { class: "term" });
    const el = h("section", { class: "pane", "aria-label": "Terminal de @" + agent },
      h("div", { class: "bar" }, h("b", {}, "@" + agent), h("div", { class: "side" }, info, loader())), host);
    if (!panes.size) body.replaceChildren();
    body.append(el);
    const t = terminal(host);
    const p = { agent, el, info, term: t.term, close: t.close, end: 0, queue: null };
    panes.set(agent, p);
    loadPane(p);
  }

  function update() {
    const t = get();
    if (!t) return void (location.hash = "#/");
    const project = S.projects.find((p) => p.id === t.project_id);
    for (const s of t.steps) if (!panes.has(s.agent)) pane(s.agent);
    body.classList.toggle("two", panes.size > 1);
    if (!panes.size) {
      body.replaceChildren(h("div", { class: "empty" }, t.status === "queued" ? "Esperando a outra tarefa deste projeto terminar." : "Nenhum agente rodou."));
    }
    for (const p of panes.values()) {
      const mine = t.steps.filter((s) => s.agent === p.agent);
      const last = mine.at(-1);
      p.el.classList.toggle("live", last.status === "running");
      const tok = mine.reduce((a, s) => [a[0] + s.tokens.input, a[1] + s.tokens.output], [0, 0]);
      const model = S.agents.find((a) => a.id === p.agent)?.model ?? "";
      p.info.textContent = [model, tok[1] ? `${kilo(tok[0])} ↑ ${kilo(tok[1])} ↓` : "", secs(last)].filter(Boolean).join(" · ");
    }
    // Só remonta quando chega imagem nova: o cabeçalho é refeito a cada segundo.
    if (images.childElementCount !== t.attachments.length) {
      images.replaceChildren(...t.attachments.map((a) => {
        const src = `/api/tasks/${id}/attachments/${a.token}`;
        return h("a", { href: src, target: "_blank" }, h("figure", {}, h("img", { src, alt: a.token }), h("figcaption", {}, a.token)));
      }));
    }
    const trail = t.steps.flatMap((s, i) => [i ? h("i", {}, "→") : null,
      h("span", { class: "s-" + s.status, title: STATUS[s.status] }, `@${s.agent} ${secs(s)}`)]);
    head.replaceChildren(
      h("div", { class: "title" }, t.text),
      ...(t.attachments.length ? [images] : []),
      h("div", { class: "row" },
        h("b", { class: "s-" + t.status }, STATUS[t.status]),
        t.status === "running" && loader(),
        h("div", { class: "trail grow" }, trail),
        project && h("a", { class: "weak", href: "#/p/" + project.id, title: project.path }, project.name + (t.branch ? " · " + t.branch : "")),
        h("button", { onclick: toggleDiff }, showDiff ? "Ver terminais" : "Ver mudanças"),
        active(t) && h("button", { onclick: act(() => api("POST", `/tasks/${id}/cancel`)) }, "Parar"),
        ["failed", "cancelled"].includes(t.status) && h("button", { onclick: act(() => api("POST", `/tasks/${id}/retry`)) }, "Tentar de novo"),
        !active(t) && h("button", { class: "plain", onclick: act(async () => {
          if (confirm("Apagar a tarefa e o histórico dela? Os arquivos do projeto não mudam.")) await api("DELETE", `/tasks/${id}`);
        }) }, "Apagar")),
      t.reason && h("div", { class: "note", style: t.status === "failed" ? "border-color:var(--bad)" : t.status === "done" ? "border-color:var(--ok)" : "" }, t.reason));
    btn.disabled = field.button.disabled = active(t);
    ta.disabled = active(t);
    ta.placeholder = active(t) ? "Aguarde ou pare a tarefa para responder." : "Continue a tarefa. Sem @, vai para o último executor.";
  }

  main.replaceChildren(head, body, diffEl, reply);
  update();
  let was = get().status;
  const clock = setInterval(() => get()?.status === "running" && update(), 1000);
  view = {
    update() {
      update();
      const now = get()?.status;
      if (showDiff && now !== was) loadDiff();
      was = now;
    },
    term: (e) => e.task === id && panes.has(e.agent) && write(panes.get(e.agent), e),
    resync: () => panes.forEach(loadPane),
    close() { clearInterval(clock); field.close(); panes.forEach((p) => p.close()); },
  };
}

/* ── agentes ── */
const field = (label, input, cls = "") => h("label", { class: cls }, label, input);
const options = (map, value) => {
  const s = h("select", {}, Object.entries(map).map(([k, v]) => h("option", { value: k }, v)));
  s.value = value;
  return s;
};
/** Modelos do Zen sem "-free" são cobrados por uso, fora da assinatura Go. */
const paid = (a) => a.provider === "opencode" && a.model && !a.model.startsWith("opencode-go/") && !/-free$/.test(a.model);

const CLAUDE_MODELS = {
  "claude-opus-5-6": "Opus 5.6", "claude-sonnet-5-6": "Sonnet 5.6", "claude-haiku-5-5": "Haiku 5.5", "claude-fable-5-2": "Fable 5.2",
};
const START = {
  claude: { model: "claude-opus-5-6", effort: "medium" },
  opencode: { model: "opencode-go/deepseek-v4.1-flash", effort: "" },
  codex: { model: "gpt-6.3-astra", effort: "medium" },
};
const EFFORTS = { claude: ["low", "medium", "high", "xhigh", "max"], opencode: ["minimal", "low", "medium", "high", "max"], codex: ["low", "medium", "high", "xhigh", "max"] };
let opencodeModels = null; // null = ainda não consultado
let codexModels = [];
const effortsOf = (a) => (a.provider === "codex" && codexModels.find((m) => m.id === a.model)?.efforts) || EFFORTS[a.provider];

/** Lista de modelos da CLI do agente; "outro" abre um campo livre. */
function modelPicker(a, changed) {
  const OTHER = "\0outro";
  const sel = h("select");
  const free = h("input", { spellcheck: false, "aria-label": "Identificador do modelo", placeholder: { claude: "claude-…", codex: "gpt-…" }[a.provider] ?? "provedor/modelo", hidden: true });
  const opt = (value, label) => h("option", { value }, label);
  const group = (label, items) => items.length && h("optgroup", { label }, items);
  function fill() {
    let groups, known;
    if (a.provider === "claude") {
      known = Object.keys(CLAUDE_MODELS);
      groups = Object.entries(CLAUDE_MODELS).map(([v, l]) => opt(v, l));
    } else if (a.provider === "codex") {
      known = codexModels.map((m) => m.id);
      groups = codexModels.map((m) => opt(m.id, m.name));
    } else {
      known = opencodeModels ?? [];
      const go = known.filter((m) => m.startsWith("opencode-go/"));
      const gratis = known.filter((m) => !go.includes(m) && m.endsWith("-free"));
      const rest = known.filter((m) => !go.includes(m) && !gratis.includes(m));
      const short = (m) => opt(m, m.slice(m.indexOf("/") + 1));
      groups = [group("Assinatura Go", go.map(short)), group("Gratuitos", gratis.map(short)),
        group("Podem cobrar por uso", rest.map((m) => opt(m, m)))];
    }
    const current = a.model && !known.includes(a.model)
      && opt(a.model, a.model + (a.provider === "opencode" && opencodeModels?.length ? " (não aparece na sua conta)" : ""));
    sel.replaceChildren(...[current, ...groups, opt(OTHER, "outro…")].filter(Boolean));
    if (free.hidden) sel.value = a.model;
    else sel.value = OTHER;
  }
  sel.addEventListener("input", () => {
    free.hidden = sel.value !== OTHER;
    if (free.hidden) a.model = sel.value;
    else { free.value = a.model; free.focus(); free.select(); }
    changed();
  });
  free.addEventListener("input", () => { a.model = free.value.trim(); changed(); });
  fill();
  return { el: h("div", { class: "picker" }, sel, free), fill };
}

function agentsView() {
  const list = h("div", { class: "list" });
  const draft = structuredClone(S.agents);
  let pickers = [];
  const kept = new Map(); // agente → o que ele usava em cada CLI
  api("GET", "/models").then((r) => r.json()).then((ms) => {
    opencodeModels = ms.opencode;
    codexModels = ms.codex;
    const best = codexModels.find((m) => m.default) ?? codexModels[0];
    if (best) START.codex.model = best.id;
    pickers.forEach((p) => p.fill());
  }).catch((e) => toast(e.message));
  function swap(a, to) {
    const mem = kept.get(a) ?? {};
    mem[a.provider] = { model: a.model, effort: a.effort };
    kept.set(a, mem);
    Object.assign(a, mem[to] ?? START[to], { provider: to });
  }

  function render() {
    pickers = [];
    list.replaceChildren(...draft.map((a, i) => {
      const bind = (el, key, parse = (v) => v, again) => {
        el.addEventListener("input", () => { a[key] = parse(el.value); warn(); if (again) render(); });
        return el;
      };
      const note = h("div", { class: "note" }, "Este modelo pode ser cobrado por uso, fora da assinatura. Prefira opencode-go/… ou um que termine em -free.");
      const warn = () => (note.hidden = !paid(a));
      warn();
      const exec = a.role === "execute";
      const picker = modelPicker(a, warn);
      pickers.push(picker);
      const cli = options(PROVIDERS, a.provider);
      cli.addEventListener("input", () => { swap(a, cli.value); render(); });
      const levels = effortsOf(a);
      const efforts = { "": "padrão", ...Object.fromEntries((a.effort && !levels.includes(a.effort) ? [a.effort, ...levels] : levels).map((e) => [e, e])) };
      return h("div", { class: "item" },
        h("div", { class: "row" }, h("b", { class: "grow" }, "@" + (a.id || "novo")),
          h("button", { class: "plain", onclick: () => { draft.splice(i, 1); render(); } }, "Remover")),
        h("div", { class: "grid" },
          field("nome", bind(h("input", { value: a.id, spellcheck: false }), "id")),
          field("papel", bind(options(ROLES, a.role), "role", undefined, true)),
          field("CLI", cli),
          field("modelo", picker.el, "wide"),
          field("esforço", bind(options(efforts, a.effort), "effort")),
          exec && field("permissão", bind(options({ dev: "editar e comandos de dev", total: "total, sem restrição" }, a.permission), "permission")),
          field("instruções", bind(h("textarea", { rows: 2, value: a.instructions }), "instructions"), "wide"),
          exec && field("palavras-chave para escolher este agente quando não há @",
            bind(h("input", { value: a.keywords.join(" ") }), "keywords", (v) => v.split(/[\s,]+/).filter(Boolean)), "wide")),
        note);
    }));
  }
  render();
  return h("div", { class: "page" },
    h("h1", {}, "Agentes"),
    h("p", {}, "Quem coordena, planeja ou revisa só lê arquivos. Só executores editam o projeto."),
    list,
    h("div", { class: "row", style: "margin-top:16px" },
      h("button", { class: "primary", onclick: act(async () => { await api("PUT", "/agents", draft); await load(); route(); toast("Agentes salvos."); }) }, "Salvar"),
      h("button", { onclick: () => {
        draft.push({ id: "", role: "execute", provider: "claude", ...START.claude, permission: "dev", instructions: "", keywords: [] });
        render();
      } }, "Adicionar agente")));
}

/* ── contas ── */
function accountsView() {
  const body = h("div", { class: "list" }, h("div", { class: "item weak" }, "Consultando as CLIs…"));
  let session = null;
  const INFO = {
    claude: { install: "npm install -g @anthropic-ai/claude-code", about: "Usa a sua assinatura Claude (Pro ou Max).", actions: { login: "Conectar" } },
    codex: { install: "npm install -g @openai/codex", about: "Usa a sua conta do ChatGPT. O login abre no navegador; se não abrir, entre com um código.", actions: { login: "Conectar ChatGPT", codigo: "Entrar com código" } },
    opencode: { install: "npm install -g opencode-ai", about: "Usa a sua assinatura OpenCode Go. O terminal pede a chave da assinatura, que fica em opencode.ai/auth.", actions: { login: "Conectar OpenCode Go", outro: "Outro provedor" } },
  };
  function open(provider, action, slot) {
    session?.close();
    const host = h("div", { class: "term" });
    slot.replaceChildren(h("div", { class: "login" }, host));
    const t = terminal(host, { disableStdin: false, cursorBlink: true, convertEol: false });
    const ws = new WebSocket(`ws://${location.host}/ws/pty/${provider}/${action}?cols=${t.term.cols}&rows=${t.term.rows}`);
    ws.binaryType = "arraybuffer";
    const tx = (m) => ws.readyState === 1 && ws.send(JSON.stringify(m));
    ws.onmessage = (e) => t.term.write(typeof e.data === "string" ? e.data : new Uint8Array(e.data));
    t.term.onData((d) => tx({ in: d }));
    t.term.onResize(({ cols, rows }) => tx({ resize: [cols, rows] }));
    ws.onclose = () => { if (session === me) { t.term.write("\r\n\x1b[2mterminal encerrado\x1b[0m\r\n"); refresh(true); } };
    const me = (session = { slot, close() { session = null; ws.close(); t.close(); slot.replaceChildren(); } });
    t.term.focus();
    slot.scrollIntoView({ block: "nearest" });
  }
  async function refresh(keep) {
    let acc;
    try { acc = await (await api("GET", "/accounts")).json(); } catch (e) { return toast(e.message); }
    const kept = keep && session?.slot;
    body.replaceChildren(...Object.entries(INFO).map(([id, info]) => {
      const a = acc[id];
      const slot = kept && kept.dataset.id === id ? kept : h("div", { "data-id": id });
      const state = !a.installed ? ["failed", "não instalado"] : a.connected ? ["done", "conectado"] : ["attention", "não conectado"];
      return h("div", { class: "item" },
        h("div", { class: "row" }, h("b", {}, PROVIDERS[id]), h("span", { class: "s-" + state[0] }, state[1]),
          h("span", { class: "grow" }),
          a.installed && Object.entries(info.actions).map(([k, label]) =>
            h("button", { onclick: () => open(id, k, slot) }, k === "login" && a.connected ? "Reconectar" : label)),
          a.installed && a.connected && h("button", { class: "plain", onclick: () => open(id, "logout", slot) }, "Sair")),
        h("div", { class: "small" }, a.installed ? [info.about, " ", h("span", { class: "weak" }, [a.detail, a.version].filter(Boolean).join(" · "))]
          : ["Instale com ", h("code", {}, info.install), " e reabra o orchestrator."]),
        a.ignored_env.length > 0 && h("div", { class: "note" },
          `${a.ignored_env.join(" e ")} está no ambiente e é ignorada, para não cobrar por uso.`),
        slot);
    }));
  }
  refresh();
  view = { close() { session?.close(); } };
  return h("div", { class: "page" },
    h("h1", {}, "Contas"),
    h("p", {}, "O login é feito pela própria CLI, no terminal abaixo. O orchestrator não guarda suas credenciais; só lê a chave do OpenCode Go para consultar o uso em opencode.ai."),
    body,
    h("div", { class: "row", style: "margin-top:16px" }, h("button", { onclick: act(() => refresh(true)) }, "Verificar de novo")));
}

/* ── uso ── */
let U = null; // { claude, opencode, codex, spent }
const BRANDS = { claude: "Claude", opencode: "Go", codex: "ChatGPT" };
async function loadUsage(force = false) {
  U = await (await api("GET", "/usage" + (force ? "?force=true" : ""))).json();
  usageBar();
  view?.usage?.();
}
const quietUsage = () => loadUsage().catch(() => {});
setInterval(() => document.visibilityState === "visible" && quietUsage(), 5 * 60 * 1000);

const heat = (p) => (p >= 90 ? "bad" : p >= 70 ? "warn" : "");
const meter = (w, label) => h("span", { class: "meter " + heat(w.percent), role: "meter", "aria-label": label,
  "aria-valuemin": 0, "aria-valuemax": 100, "aria-valuenow": Math.round(w.percent) }, h("i", { style: `width:${w.percent}%` }));
/** Resumo no topo: a janela mais apertada de cada assinatura. */
function usageBar() {
  const el = $("#usage");
  const items = Object.entries(BRANDS).flatMap(([id, name]) => {
    const ws = U?.[id].windows ?? [];
    if (!ws.length) return [];
    const w = ws.reduce((a, b) => (b.percent > a.percent ? b : a));
    return [h("span", { title: ws.map((w) => `${w.name}: ${Math.round(w.percent)}%`).join("\n") },
      name, meter(w, `${name}, ${w.name}`), Math.round(w.percent) + "%")];
  });
  el.hidden = !items.length;
  el.replaceChildren(...items);
}
function renews(v) {
  const at = new Date(typeof v === "number" && v < 1e12 ? v * 1000 : v ?? NaN);
  const min = Math.ceil((at - Date.now()) / 60000);
  if (isNaN(min)) return "";
  if (min <= 0) return "já renovou";
  if (min < 60) return `renova em ${min} min`;
  if (min < 24 * 60) return `renova em ${Math.floor(min / 60)}h${String(min % 60).padStart(2, "0")}`;
  return "renova " + at.toLocaleString("pt-BR", { weekday: "short", day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" });
}
function usageView() {
  const body = h("div");
  const spent = () => {
    const since = (days) => { const d = new Date(); d.setHours(0, 0, 0, 0); d.setDate(d.getDate() - days + 1); return d.getTime(); };
    const starts = [since(1), since(7), since(30)];
    const models = new Map();
    for (const r of U.spent) {
      const key = r.provider + " " + r.model;
      const m = models.get(key) ?? models.set(key, { ...r, cols: starts.map(() => ({ runs: 0, input: 0, output: 0 })) }).get(key);
      starts.forEach((s, i) => {
        if (r.hour < s) return;
        m.cols[i].runs += r.runs; m.cols[i].input += r.tokens.input; m.cols[i].output += r.tokens.output;
      });
    }
    const rows = [...models.values()].filter((m) => m.cols[2].runs).sort((a, b) => b.cols[2].output - a.cols[2].output);
    if (!rows.length) return h("p", { class: "weak" }, "Nenhum agente rodou nos últimos 30 dias.");
    const sum = [0, 1, 2].map((i) => rows.reduce((a, m) => ({ runs: a.runs + m.cols[i].runs, input: a.input + m.cols[i].input, output: a.output + m.cols[i].output }), { runs: 0, input: 0, output: 0 }));
    const cells = (cols) => cols.map((c) => h("td", {}, c.runs ? [`${kilo(c.input)} ↑ ${kilo(c.output)} ↓`, h("small", {}, c.runs === 1 ? "1 execução" : c.runs + " execuções")] : "-"));
    return h("div", { class: "scroll" }, h("table", { class: "usage" },
      h("thead", {}, h("tr", {}, ["Modelo", "Hoje", "7 dias", "30 dias"].map((t) => h("th", { scope: "col" }, t)))),
      h("tbody", {}, rows.map((m) => h("tr", {}, h("th", { scope: "row" }, m.model.split("/").pop(), h("small", {}, PROVIDERS[m.provider])), cells(m.cols)))),
      rows.length > 1 && h("tfoot", {}, h("tr", {}, h("th", { scope: "row" }, "Total"), cells(sum)))));
  };
  function draw() {
    if (!U) return body.replaceChildren(h("p", { class: "weak" }, "Consultando…"));
    body.replaceChildren(
      h("div", { class: "list" }, Object.keys(BRANDS).map((id) => {
        const l = U[id];
        return h("div", { class: "item" },
          h("div", { class: "row" }, h("b", { class: "grow" }, { opencode: "OpenCode Go", codex: "ChatGPT" }[id] ?? PROVIDERS[id]),
            l.windows.length > 0 && h("span", { class: "weak small" }, "lido às " + new Date(l.at).toLocaleTimeString("pt-BR", { hour: "2-digit", minute: "2-digit" }))),
          l.windows.map((w) => h("div", { class: "limit" }, h("span", {}, w.name), meter(w, w.name),
            h("b", {}, Math.round(w.percent) + "%"), h("span", { class: "weak small" }, renews(w.resets)))),
          l.error && h("div", { class: "small weak" }, l.error[0].toUpperCase() + l.error.slice(1) + "."),
          l.extra && h("div", { class: "note" }, "O uso extra está ligado nesta conta: passando do limite, a Anthropic cobra à parte. Dá para desligar em claude.ai, em Configurações › Uso."));
      })),
      h("h2", {}, "Gasto pelo orchestrator"),
      h("p", { class: "small" }, "Tokens de entrada ↑ e saída ↓, sem contar o cache. Os limites acima valem para a conta toda, inclusive o que você usa fora daqui."),
      spent());
  }
  draw();
  view = { usage: draw };
  loadUsage().catch((e) => toast(e.message));
  return h("div", { class: "page" }, h("h1", {}, "Uso"),
    h("p", {}, "Quanto das suas assinaturas já foi usado. Consultar não gasta tokens."), body,
    h("div", { class: "row", style: "margin-top:16px" }, h("button", { onclick: act(() => loadUsage(true)) }, "Atualizar")));
}

/* ── ajustes ── */
function settingsView() {
  const s = { ...S.settings };
  const num = (key, scale = 1) => {
    const el = h("input", { type: "number", min: 0, step: "any", value: s[key] / scale });
    el.addEventListener("input", () => (s[key] = Math.round(Number(el.value) * scale)));
    return el;
  };
  return h("div", { class: "page" },
    h("h1", {}, "Ajustes"),
    h("p", {}, "Os limites que impedem os agentes de ficar em círculo. Ao bater em um deles, a tarefa para e espera você."),
    h("div", { class: "grid" },
      field("correções pedidas pelo revisor", num("max_fix_rounds")),
      field("execuções por rodada", num("max_steps")),
      field("tempo máximo por agente (min)", num("step_timeout_secs", 60)),
      field("tempo máximo em silêncio (min)", num("idle_timeout_secs", 60))),
    h("div", { class: "row", style: "margin-top:16px" },
      h("button", { class: "primary", onclick: act(async () => { await api("PUT", "/settings", s); toast("Ajustes salvos."); }) }, "Salvar")));
}

/* ── navegação ── */
const PAGES = { "": ["Projetos", home], agentes: ["Agentes", agentsView], uso: ["Uso", usageView], contas: ["Contas", accountsView], ajustes: ["Ajustes", settingsView] };
const here = () => location.hash.replace(/^#\/?/, "").split("/");

function chrome() {
  const [page, id] = here();
  const inProjects = ["", "p", "t"].includes(page);
  $("#nav").replaceChildren(...Object.entries(PAGES).map(([k, [label]]) =>
    h("a", { href: "#/" + k, "aria-current": (k === page || (k === "" && inProjects)) && "page" }, label)));
  tabIcon();
  const side = $("#tasks");
  side.hidden = !S.projects.length && !S.tasks.length;
  const open = page === "p" ? id : page === "t" ? S.tasks.find((t) => t.id === id)?.project_id : localStorage.project;
  const of = (p) => S.tasks.filter((t) => t.project_id === p).sort((a, b) => b.created - a.created);
  const row = (t) => {
    const cur = active(t) && t.steps.at(-1);
    return h("a", { class: "sub", href: "#/t/" + t.id, "aria-current": page === "t" && t.id === id && "page" },
      unseen.has(t.id) && h("span", { class: "new" + (t.status === "done" ? "" : " bad"), role: "img", "aria-label": "nova resposta" }),
      h("span", { class: "t" }, t.text.replace(TOKEN, "").trim() || "imagem"),
      h("small", {}, h("span", { class: "s-" + t.status }, STATUS[t.status]), t.status === "running" && loader(), cur ? ` · @${cur.agent}` : t.branch ? ` · ${t.branch}` : ""));
  };
  const lost = S.tasks.filter((t) => !S.projects.some((p) => p.id === t.project_id));
  side.replaceChildren(
    h("div", { class: "row sidehead" }, h("span", { class: "grow weak small" }, "Projetos"),
      h("button", { class: "plain", onclick: addProject }, "+ adicionar")),
    ...S.projects.flatMap((p) => {
      const tasks = of(p.id);
      const n = (s) => tasks.filter(s).length;
      const run = n(active), wait = n((t) => t.status === "attention"), fresh = n((t) => unseen.has(t.id));
      return [h("a", { class: "proj", href: "#/p/" + p.id, title: p.path, "aria-current": page === "p" && p.id === id && "page" },
        h("span", { class: "t" }, p.name),
        fresh > 0 && h("span", { class: "count" + (n((t) => unseen.has(t.id) && t.status !== "done") ? " bad" : ""), "aria-label": fresh === 1 ? "1 resposta nova" : fresh + " respostas novas" }, String(fresh)),
        run ? h("small", { class: "s-running" }, `${run} rodando`) : wait ? h("small", { class: "s-attention" }, `${wait} esperando`)
          : tasks.length > 0 && h("small", {}, String(tasks.length))),
      ...(p.id === open ? tasks.map(row) : [])];
    }),
    ...(lost.length ? [h("div", { class: "sidehead weak small" }, "De projetos removidos"), ...lost.map(row)] : []));
}
function route() {
  view?.close?.();
  view = null;
  chrome();
  markSeen();
  const [page, id, tab] = here();
  const main = $("#main");
  main.className = "";
  const el = page === "t" ? taskView(id) : page === "p" ? projectView(id, tab) : (PAGES[page] ?? PAGES[""])[1]();
  if (el) main.replaceChildren(el);
}

async function load() {
  const next = await (await api("GET", "/state")).json();
  noteFinished(S.tasks, next.tasks);
  unseen = new Set([...unseen].filter((id) => next.tasks.some((t) => t.id === id)));
  S = next;
}
let first = true;
function connect() {
  const ws = new WebSocket(`ws://${location.host}/ws`);
  ws.onopen = async () => {
    $("#offline").hidden = true;
    try { await load(); } catch { return ws.close(); }
    if (first) { route(); quietUsage(); } else { chrome(); view?.update?.(); view?.resync?.(); }
    first = false;
  };
  ws.onmessage = async (m) => {
    const e = JSON.parse(m.data);
    if (e.type === "term") return view?.term?.(e);
    if (e.type === "task") {
      const i = S.tasks.findIndex((t) => t.id === e.task.id);
      noteFinished(i < 0 ? [] : [S.tasks[i]], [e.task]);
      if (i < 0) S.tasks.push(e.task); else S.tasks[i] = e.task;
    } else if (e.type === "deleted") {
      S.tasks = S.tasks.filter((t) => t.id !== e.id);
      if (unseen.delete(e.id)) saveUnseen();
    }
    else await load().catch(() => {});
    chrome();
    view?.update?.();
    if (e.type === "resync") view?.resync?.();
  };
  ws.onclose = () => { $("#offline").hidden = false; setTimeout(connect, 1500); };
}

addEventListener("hashchange", () => { $("#toast").hidden = true; route(); });
// O xterm mede a fonte ao abrir; sem isso as colunas saem erradas.
await Promise.all([document.fonts.load("13px OpenMono"), document.fonts.load("700 13px OpenMono")]).catch(() => {});
connect();
