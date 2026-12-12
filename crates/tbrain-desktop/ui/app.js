const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const appWindow = window.__TAURI__.window.getCurrentWindow();

document.getElementById("win-min")?.addEventListener("click", () => appWindow.minimize());
document.getElementById("win-max")?.addEventListener("click", () => appWindow.toggleMaximize());
document.getElementById("win-close")?.addEventListener("click", () => appWindow.close());
document.querySelector(".drag-spacer")?.addEventListener("dblclick", () => appWindow.toggleMaximize());

document.querySelectorAll(".drag-handle").forEach((el) => {
  el.addEventListener("mousedown", (e) => {
    if (e.button === 0 && e.detail === 1) {
      appWindow.startDragging();
    }
  });
});

let overview = null;
let scheduleStatus = null;
let viewsLoaded = false;
const projectViews = new Map();
const projectErrors = new Map();
const expandedProjects = new Set();
const openDisclosures = new Set();
const showAllSections = new Set();

const SECTION_LIMIT = 5;

/* ───────────── Helpers ───────────── */

function showToast(msg, isError = false) {
  const el = document.getElementById("toast");
  el.hidden = false;
  el.textContent = msg;
  el.classList.toggle("is-error", isError);
  requestAnimationFrame(() => el.classList.add("is-visible"));
  clearTimeout(window.__toastTimer);
  window.__toastTimer = setTimeout(() => {
    el.classList.remove("is-visible");
  }, isError ? 4800 : 2600);
}

function errText(err) {
  const s = String(err ?? "未知错误");
  return s.replace(/^Error:\s*/, "");
}

/** Run an async action with a busy button and uniform error toast. */
async function withBusy(btn, fn) {
  if (btn) {
    btn.disabled = true;
    btn.classList.add("is-busy");
  }
  try {
    return await fn();
  } catch (err) {
    showToast(errText(err), true);
    return undefined;
  } finally {
    if (btn) {
      btn.disabled = false;
      btn.classList.remove("is-busy");
    }
  }
}

/**
 * Modal confirmation. `bodyHtml` must already be escaped.
 * Resolves true only when the user presses the confirm button.
 */
function confirmDialog({ title, bodyHtml, confirmLabel = "确认", danger = true }) {
  const dlg = document.getElementById("confirm-dialog");
  const ok = document.getElementById("confirm-ok");
  document.getElementById("confirm-title").textContent = title;
  document.getElementById("confirm-body").innerHTML = bodyHtml;
  ok.textContent = confirmLabel;
  ok.className = "btn " + (danger ? "danger" : "primary");
  return new Promise((resolve) => {
    const cancel = document.getElementById("confirm-cancel");
    const form = document.getElementById("confirm-form");
    const finish = (result) => {
      form.removeEventListener("submit", onSubmit);
      cancel.removeEventListener("click", onCancel);
      dlg.removeEventListener("close", onClose);
      if (dlg.open) dlg.close();
      resolve(result);
    };
    const onSubmit = (e) => { e.preventDefault(); finish(true); };
    const onCancel = () => finish(false);
    const onClose = () => finish(false);
    form.addEventListener("submit", onSubmit);
    cancel.addEventListener("click", onCancel);
    dlg.addEventListener("close", onClose);
    dlg.showModal();
    cancel.focus();
  });
}

/* ───────────── Overflow menu ───────────── */

const menuEl = document.getElementById("project-menu");
let menuAnchor = null;

function closeMenu() {
  if (menuEl.hidden) return;
  menuEl.hidden = true;
  menuEl.innerHTML = "";
  menuAnchor?.setAttribute("aria-expanded", "false");
  menuAnchor = null;
}

/** items: [{label, icon, danger, disabled, onClick} | "sep"] */
function openMenu(anchor, items) {
  if (menuAnchor === anchor) {
    closeMenu();
    return;
  }
  closeMenu();
  menuAnchor = anchor;
  anchor.setAttribute("aria-expanded", "true");
  menuEl.innerHTML = items.map((it, i) => it === "sep"
    ? `<div class="menu-sep"></div>`
    : `<button type="button" role="menuitem" class="menu-item ${it.danger ? "danger" : ""}" data-i="${i}" ${it.disabled ? "disabled" : ""}>${MENU_ICONS[it.icon] || ""}<span>${escapeHtml(it.label)}</span></button>`
  ).join("");
  menuEl.querySelectorAll("[data-i]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const item = items[Number(btn.dataset.i)];
      closeMenu();
      item.onClick?.();
    });
  });
  menuEl.hidden = false;
  const r = anchor.getBoundingClientRect();
  const mw = menuEl.offsetWidth;
  const mh = menuEl.offsetHeight;
  let left = r.right - mw;
  let top = r.bottom + 6;
  if (left < 8) left = 8;
  if (top + mh > window.innerHeight - 8) top = Math.max(8, r.top - mh - 6);
  menuEl.style.left = `${left}px`;
  menuEl.style.top = `${top}px`;
  menuEl.querySelector(".menu-item:not(:disabled)")?.focus();
}

document.addEventListener("mousedown", (e) => {
  if (!menuEl.hidden && !menuEl.contains(e.target) && !menuAnchor?.contains(e.target)) closeMenu();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeMenu();
});
window.addEventListener("resize", closeMenu);
document.querySelector(".main").addEventListener("scroll", closeMenu, { passive: true });

const MENU_ICONS = {
  folder: '<svg viewBox="0 0 16 16"><path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6l1.5 1.5h4.9A1.5 1.5 0 0 1 14 6v5.5a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 11.5Z"/></svg>',
  memory: '<svg viewBox="0 0 16 16"><rect x="3" y="2" width="10" height="12" rx="1.5"/><path d="M5.5 5.5h5M5.5 8h5M5.5 10.5h3"/></svg>',
  file: '<svg viewBox="0 0 16 16"><path d="M9 2H4.5A1.5 1.5 0 0 0 3 3.5v9A1.5 1.5 0 0 0 4.5 14h7a1.5 1.5 0 0 0 1.5-1.5V6Z"/><path d="M9 2v4h4"/></svg>',
  trash: '<svg viewBox="0 0 16 16"><path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.6 8.1a1.5 1.5 0 0 0 1.5 1.4h2.8a1.5 1.5 0 0 0 1.5-1.4l.6-8.1"/></svg>',
};

function escapeHtml(str) {
  return String(str ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function joinPath(dir, rel) {
  if (!dir || !rel) return "";
  return dir.replace(/[\\/]+$/, "") + "\\" + rel.replaceAll("/", "\\");
}

const pad2 = (n) => String(n).padStart(2, "0");

/** "2026-12-08 09:12" / RFC3339 → "12-08 09:12"; date-only → "12-08". */
function shortTime(raw) {
  if (!raw) return "";
  const s = String(raw).trim();
  const m = s.match(/^(\d{4})-(\d{2})-(\d{2})(?:[ T](\d{2}):(\d{2}))?/);
  if (m && !/[zZ]|[+-]\d{2}:?\d{2}$/.test(s)) {
    return m[4] ? `${m[2]}-${m[3]} ${m[4]}:${m[5]}` : `${m[2]}-${m[3]}`;
  }
  const d = new Date(s);
  if (!Number.isNaN(d.getTime())) {
    return `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  }
  return s;
}

function relativeTime(raw) {
  if (!raw) return "";
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return shortTime(raw);
  const diff = (Date.now() - d.getTime()) / 1000;
  if (diff < 60) return "刚刚";
  if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`;
  if (diff < 86400) return `${Math.floor(diff / 3600)} 小时前`;
  if (diff < 86400 * 7) return `${Math.floor(diff / 86400)} 天前`;
  return shortTime(raw);
}

function formatMs(ms) {
  if (ms == null) return "";
  return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)} 秒`;
}

function hostName(id) {
  const h = overview?.hosts?.find((x) => x.host === id);
  if (h) return h.display_name.replace(/\s*\(.*\)$/, "");
  return id || "";
}

const ICONS = {
  warn: '<svg viewBox="0 0 16 16"><path d="M8 5v3.5M8 11h.01"/><path d="M7.1 2.6 1.9 11.8A1 1 0 0 0 2.8 13.3h10.4a1 1 0 0 0 .9-1.5L8.9 2.6a1 1 0 0 0-1.8 0Z"/></svg>',
  plus: '<svg viewBox="0 0 16 16"><path d="M8 3.5v9M3.5 8h9"/></svg>',
  edit: '<svg viewBox="0 0 16 16"><path d="M10.5 2.5 13.5 5.5 6 13H3v-3Z"/></svg>',
  minus: '<svg viewBox="0 0 16 16"><path d="M3.5 8h9"/></svg>',
  shield: '<svg viewBox="0 0 16 16"><path d="M8 1.8 13 3.8v3.7c0 3-2.1 5.4-5 6.7-2.9-1.3-5-3.7-5-6.7V3.8Z"/></svg>',
  bulb: '<svg viewBox="0 0 16 16"><path d="M6 12.5h4M6.5 14.5h3M8 1.8a4.2 4.2 0 0 0-2.4 7.6c.5.4.9 1 .9 1.6h3c0-.6.4-1.2.9-1.6A4.2 4.2 0 0 0 8 1.8Z"/></svg>',
  check: '<svg viewBox="0 0 16 16"><path d="m3.5 8.5 3 3 6-7"/></svg>',
  chevronRight: '<svg viewBox="0 0 16 16"><path d="m6 4 4 4-4 4"/></svg>',
};

const PENDING_KIND = {
  new_rule: { label: "新增规则", icon: "plus", sev: "info" },
  conflict: { label: "修改规则", icon: "edit", sev: "" },
  revoke: { label: "撤销规则", icon: "minus", sev: "" },
};

const CHECK_STATUS = {
  passed: "通过",
  failed: "失败",
  env_error: "环境错误",
  duration_exceeded: "超时",
};

const RATCHET_TEXT = {
  upgraded: "门禁已加强",
  steady: "门禁未变",
  violated: "门禁被放宽",
  no_contract: "未配置门禁",
};

/* ───────────── Navigation & appearance ───────────── */

function switchTab(tabName) {
  document.querySelectorAll(".nav-item").forEach((b) => {
    b.classList.toggle("active", b.dataset.tab === tabName);
  });
  document.querySelectorAll(".page").forEach((p) => {
    p.classList.toggle("active", p.id === `tab-${tabName}`);
  });
}

function applyAppearance(mode) {
  try {
    localStorage.setItem("tbrain-appearance", mode);
  } catch {
    // storage unavailable
  }
  document.documentElement.dataset.theme = mode === "system"
    ? (matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light")
    : mode;
  document.querySelectorAll("#appearance-group button").forEach((b) => {
    b.classList.toggle("active", b.dataset.appearance === mode);
  });
}

/* ───────────── Dreaming (frozen; UI kept for later) ───────────── */

function appendDreamLog(msg, isErr = false) {
  const box = document.getElementById("dream-log-box");
  const line = document.createElement("div");
  line.className = "log-line" + (isErr ? " err" : "");
  const time = new Date().toLocaleTimeString();
  line.textContent = `[${time}] ${msg}`;
  box.appendChild(line);
  box.scrollTop = box.scrollHeight;
}

function setDreamRunning(running) {
  document.getElementById("btn-start-dream").hidden = running;
  document.getElementById("btn-cancel-dream").hidden = !running;
  document.getElementById("dream-pulse-dot").hidden = !running;
  document.getElementById("dream-progress-card").classList.toggle("is-running", running);
  const pill = document.getElementById("dream-run-pill");
  if (pill) {
    pill.textContent = running ? "运行中" : "就绪";
    pill.className = "chip " + (running ? "blue" : "");
  }
}

/* ───────────── Data loading ───────────── */

async function refreshOverviewOnly() {
  overview = await invoke("get_overview");
  document.getElementById("app-version").textContent = `v${overview.version}`;
  // Dreaming 冻结时隐藏“整理”页与“整理模型”设置
  const dreamOn = Boolean(overview.dreaming_enabled);
  document.getElementById("nav-dream").hidden = !dreamOn;
  document.getElementById("tab-dream").hidden = !dreamOn;
  document.getElementById("card-dream-llm").hidden = !dreamOn;
  if (!dreamOn && document.getElementById("tab-dream").classList.contains("active")) {
    switchTab("projects");
  }
  renderAgents();
  if (dreamOn) {
    setDreamRunning(overview.dream_running);
    renderDream();
  }
  renderSettings();
}

async function refreshSchedule() {
  if (!overview?.dreaming_enabled) return;
  try {
    scheduleStatus = await invoke("get_schedule_status");
    renderDream();
  } catch {
    // ignore schedule query error
  }
}

async function refreshAll() {
  try {
    await refreshOverviewOnly();
    renderProjects();
    await loadAllProjectViews();
    renderProjects();
    refreshSchedule();
  } catch (err) {
    showToast(errText(err), true);
  }
}

async function loadAllProjectViews() {
  const projects = overview.config.projects || [];
  if (expandedProjects.size === 0 && projects.length > 0) {
    expandedProjects.add(projects[0].id);
  }
  await Promise.all(
    projects.map(async (p) => {
      try {
        const view = await invoke("get_project_memory", { projectId: p.id });
        projectViews.set(p.id, view);
        projectErrors.delete(p.id);
      } catch (err) {
        projectErrors.set(p.id, errText(err));
      }
    })
  );
  viewsLoaded = true;
}

/* ───────────── Projects ───────────── */

/** Collect everything that needs the user's attention, most severe first. */
function collectAttention(p, view) {
  const items = [];
  const v = view?.contract_present ? view.latest_verify : null;
  const memDir = view?.memory_dir || "";

  if (v?.gate_tamper_warning) {
    items.push({
      sev: "err",
      icon: "shield",
      kind: "门禁文件被改动",
      title: (v.git?.touched_gate_files || []).join("、") || "检测到门禁相关文件变更",
      sub: "请确认这些改动是你本人有意为之",
    });
  }
  if (v?.ratchet_status === "violated") {
    items.push({
      sev: "err",
      icon: "shield",
      kind: "门禁被放宽",
      title: (v.ratchet_violations || []).join("；") || "本次验货的门禁比上次更宽松",
      sub: "如果是你有意删减或放宽检查，批准后会以当前状态为新基线",
      actions: [{ label: "批准变更", attr: "data-approve", value: p.id, cls: "danger-ghost", confirm: "确认批准？" }],
    });
  }
  for (const c of v?.checks || []) {
    if (c.status !== "passed") {
      items.push({
        sev: "err",
        icon: "warn",
        kind: `检查${CHECK_STATUS[c.status] || c.status}`,
        title: c.name,
        sub: c.command ? `${c.command} · ${formatMs(c.duration_ms)}` : formatMs(c.duration_ms),
      });
    }
  }
  for (const f of v?.fitness || []) {
    if (!f.passed) {
      items.push({
        sev: "",
        icon: "warn",
        kind: "结构超限",
        title: `${f.name}：${f.occurrences} / 上限 ${f.limit}`,
        sub: "代码结构约束未满足",
      });
    }
  }
  for (const c of view?.candidate_rules || []) {
    items.push({
      sev: "info",
      icon: "bulb",
      kind: c.supersedes_rule_id ? `候选规则 · 替换 ${c.supersedes_rule_id}` : "候选规则",
      title: c.text,
      sub: c.reason || c.source_ref,
      actions: [
        { label: "驳回", attr: "data-reject", value: c.id, cls: "quiet" },
        { label: "批准", attr: "data-accept", value: c.id, cls: "secondary" },
      ],
    });
  }
  for (const item of view?.pending || []) {
    const k = PENDING_KIND[item.kind] || { label: item.kind, icon: "edit", sev: "" };
    const target = item.target_rule ? ` · 针对 ${item.target_rule}` : "";
    const superseded = item.status === "superseded";
    const label = superseded
      ? `已被 ${item.superseded_by} 取代 · 不再生效`
      : "现行 · 等待合并进长期规则";
    items.push({
      superseded,
      sev: superseded ? "quiet" : k.sev,
      icon: k.icon,
      kind: k.label + target,
      title: item.note || `第 ${item.round} 轮原话 ${item.block_id}`,
      sub: `${shortTime(item.user_timestamp)} · 第 ${item.round} 轮 · ${label}`,
      actions: [{ label: "原话", attr: "data-open-path", value: joinPath(memDir, item.session_rel_path), cls: "quiet" }],
    });
  }
  for (const s of (view?.contract_present && view.hardening_suggestions) || []) {
    items.push({
      sev: "info",
      icon: "bulb",
      kind: s.suggested_kind === "fitness" ? "建议加结构约束" : "建议升级为自动检查",
      title: `${s.rule_id}：${s.symptom}`,
      sub: "这条文字规则多次被违反，可以改成门禁自动拦截",
    });
  }
  return items;
}

function attentionCount(items) {
  return items.filter((item) => !item.superseded).length;
}

function renderAttention(items) {
  if (items.length === 0) {
    return `<div class="all-clear">${ICONS.check}<span>没有需要你处理的事项</span></div>`;
  }
  return `
    <div class="attn-list">
      ${items.map((it) => `
        <div class="attn-row">
          <span class="sev ${it.sev}">${ICONS[it.icon] || ICONS.warn}</span>
          <div class="attn-main">
            <div class="attn-title${it.superseded ? " muted-line" : ""}"><span class="attn-kind">${escapeHtml(it.kind)}</span>${escapeHtml(it.title)}</div>
            ${it.sub ? `<div class="attn-sub">${escapeHtml(it.sub)}</div>` : ""}
          </div>
          ${(it.actions || []).length ? `
            <div class="item-actions">
              ${it.actions.map((a) => `<button type="button" class="btn ${a.cls} sm" ${a.attr}="${escapeHtml(a.value)}" ${a.confirm ? `data-confirm="${escapeHtml(a.confirm)}"` : ""}>${escapeHtml(a.label)}</button>`).join("")}
            </div>` : ""}
        </div>
      `).join("")}
    </div>`;
}

function sectionRows(key, rows) {
  const collapsed = rows.length > SECTION_LIMIT && !showAllSections.has(key);
  return {
    cls: collapsed ? "is-collapsed" : "",
    html: rows.map((r, i) => (i >= SECTION_LIMIT ? r.replace('class="item-row', 'class="item-row is-extra') : r)).join(""),
    more: rows.length > SECTION_LIMIT
      ? `<button type="button" class="show-more" data-show-all="${escapeHtml(key)}">${collapsed ? `显示全部 ${rows.length} 条` : "收起"}</button>`
      : "",
  };
}

function verifyHeaderChip(v) {
  if (!v || v.ratchet_status === "no_contract") return `<span class="chip plain">未验货</span>`;
  const when = relativeTime(v.timestamp);
  const tip = `${when ? when + " · " : ""}耗时 ${formatMs(v.total_duration_ms)}`;
  return v.passed
    ? `<span class="chip ok status-chip" title="${escapeHtml(tip)}">验货通过</span>`
    : `<span class="chip err status-chip" title="${escapeHtml(tip)}">验货未通过</span>`;
}

function renderProjectSummary(projects) {
  const el = document.getElementById("projects-summary");
  if (!projects.length) {
    el.textContent = "";
    return;
  }
  let attention = 0;
  for (const p of projects) {
    const view = projectViews.get(p.id);
    if (view) attention += attentionCount(collectAttention(p, view));
  }
  el.textContent = viewsLoaded
    ? `${projects.length} 个项目 · ${attention ? `${attention} 项待处理` : "全部正常"}`
    : `${projects.length} 个项目`;
}

function renderProjects() {
  const projects = overview.config.projects || [];
  const emptyEl = document.getElementById("projects-empty");
  const listEl = document.getElementById("projects-root-list");
  closeMenu(); // its anchor button is about to be replaced
  listEl.innerHTML = "";
  renderProjectSummary(projects);

  if (projects.length === 0) {
    emptyEl.hidden = false;
    return;
  }
  emptyEl.hidden = true;

  for (const p of projects) {
    const view = projectViews.get(p.id);
    const loadError = projectErrors.get(p.id);
    const loading = !view && !loadError;
    const isExpanded = expandedProjects.has(p.id);
    const contractPresent = Boolean(view?.contract_present);
    const v = contractPresent ? view.latest_verify : null;
    const rules = view?.rules || [];
    const sessions = view?.sessions || [];
    const memDir = view?.memory_dir || "";
    const attention = view ? collectAttention(p, view) : [];
    const count = attentionCount(attention);

    const where = view?.git?.is_git
      ? `${view.git.branch} · ${view.git.head_sha}`
      : (p.paths?.[0] || memDir);
    const metaHtml = loading
      ? `<span class="skeleton"></span>`
      : loadError
        ? `<span style="color: var(--danger)">读取失败：${escapeHtml(loadError)}</span>`
        : escapeHtml(`${where} · ${rules.length} 条规则 · ${sessions.length} 场会话`);

    // Rules
    const ruleRows = rules.map((r) => `
      <div class="item-row" title="${escapeHtml(r.source_ref)}">
        <span class="row-lead ${r.level === "L3" ? "gate" : ""}">${r.level === "L3" ? "硬门禁" : r.level === "L1" ? "待合并" : "规则"}</span>
        <span class="row-text wrap">${escapeHtml(r.text)}</span>
        <span class="host-tag">${escapeHtml(r.id)}</span>
      </div>`);
    const rulesSec = sectionRows(`${p.id}:rules`, ruleRows);

    // Sessions (newest first as stored)
    const sessionRows = sessions.map((s) => `
      <div class="item-row">
        <span class="row-date">${escapeHtml(shortTime(s.date))}</span>
        <span class="row-text" title="${escapeHtml(s.title)}">${escapeHtml(s.title)}</span>
        <div class="swap-wrap">
          <span class="host-tag reveal-swap">${escapeHtml(hostName(s.host))}</span>
          <div class="reveal">
            ${s.pruned_rel_path ? `<button type="button" class="btn quiet sm" data-open-path="${escapeHtml(joinPath(memDir, s.pruned_rel_path))}">精简版</button>` : ""}
            <button type="button" class="btn quiet sm" data-open-path="${escapeHtml(joinPath(memDir, s.raw_rel_path))}">原话</button>
          </div>
        </div>
      </div>`);
    const sessSec = sectionRows(`${p.id}:sessions`, sessionRows);

    // Verify details
    const verifyIntro = `<div class="verify-intro">验货会按仓库里的 <code>.tbrain/contract.toml</code> 运行你配置的测试/构建命令，扫描禁止的代码模式，并检查门禁有没有被悄悄删减。</div>`;
    const verifyDetail = v
      ? `${verifyIntro}
        <div class="verify-meta">上次验货 ${escapeHtml(relativeTime(v.timestamp) || "—")} · 耗时 ${escapeHtml(formatMs(v.total_duration_ms))} · ${escapeHtml(RATCHET_TEXT[v.ratchet_status] || v.ratchet_status)}</div>
        <div class="verify-strip">
          <div class="verify-strip-left">
            ${(v.checks || []).map((c) => `<span class="chip ${c.status === "passed" ? "ok" : "err"}" title="${escapeHtml(c.command || "")}">${escapeHtml(c.name)} · ${escapeHtml(CHECK_STATUS[c.status] || c.status)}</span>`).join("")}
            ${(v.fitness || []).map((f) => `<span class="chip ${f.passed ? "ok" : "err"}">${escapeHtml(f.name)} ${f.occurrences}/${f.limit}</span>`).join("")}
            ${!(v.checks || []).length && !(v.fitness || []).length ? `<span class="muted-line">未配置检查项</span>` : ""}
          </div>
          ${v.artifact_path ? `<button type="button" class="btn quiet sm" data-open-path="${escapeHtml(v.artifact_path)}">证据单</button>` : ""}
        </div>`
      : `${verifyIntro}<div class="muted-line">还没有验货记录，点右上角“验货”运行一次。</div>`;

    const discKey = `${p.id}:more`;
    const card = document.createElement("article");
    card.className = "project-card" + (isExpanded ? "" : " is-compact");
    card.innerHTML = `
      <div class="project-heading">
        <button type="button" class="project-title" data-toggle aria-expanded="${isExpanded}">
          <span class="folder-icon">
            <svg viewBox="0 0 24 24"><path d="M3 7a3 3 0 0 1 3-3h3l3 3h6a3 3 0 0 1 3 3v7a3 3 0 0 1-3 3H6a3 3 0 0 1-3-3Z"/></svg>
          </span>
          <span class="project-info">
            <span class="project-name-line">
              <span class="name-text">${escapeHtml(p.name)}</span>
              ${contractPresent ? verifyHeaderChip(v) : ""}
              ${count ? `<span class="chip warn">${count} 项待处理</span>` : ""}
            </span>
            <span class="project-meta">${metaHtml}</span>
          </span>
        </button>
        <div class="project-actions">
          ${contractPresent ? `<button type="button" class="btn secondary sm" data-verify title="按 .tbrain/contract.toml 运行测试、代码扫描和门禁检查">验货</button>` : ""}
          <button type="button" class="icon-btn" data-menu aria-label="更多操作" aria-haspopup="menu" aria-expanded="false" title="更多操作">
            <svg viewBox="0 0 16 16"><circle cx="3.5" cy="8" r="1.3"/><circle cx="8" cy="8" r="1.3"/><circle cx="12.5" cy="8" r="1.3"/></svg>
          </button>
          <button type="button" class="chevron" data-toggle aria-label="${isExpanded ? "收起" : "展开"}">
            <svg viewBox="0 0 16 16"><path d="m4 6 4 4 4-4"/></svg>
          </button>
        </div>
      </div>

      <div class="card-details">
        <div class="details-inner">
          <div class="project-body">
            ${loading ? `<div class="muted-line">正在读取项目记忆…</div>` : loadError ? `<div class="tamper-strip">${escapeHtml(loadError)}</div>` : `
            <div class="p-section">
              <div class="p-section-head"><h3>需要处理 ${count ? `<span class="count warn">${count}</span>` : ""}</h3></div>
              ${renderAttention(attention)}
            </div>

            <div class="p-section ${rulesSec.cls}">
              <div class="p-section-head">
                <h3>长期规则 <span class="count">${rules.length}</span></h3>
                <button type="button" class="btn quiet sm" data-open-path="${escapeHtml(view?.index_path || "")}">打开 INDEX.md</button>
              </div>
              ${rules.length === 0
                ? `<div class="muted-line">还没有长期规则。在对话里用 tbrain flag 标记的新规则会先出现在“需要处理”里。</div>`
                : `<div class="item-list">${rulesSec.html}</div>${rulesSec.more}`}
            </div>

            <div class="p-section ${sessSec.cls}">
              <div class="p-section-head"><h3>最近会话 <span class="count">${sessions.length}</span></h3></div>
              ${sessions.length === 0
                ? `<div class="muted-line">还没有记录到会话。接通 Agent 后，主会话的原话会自动保存到这里。</div>`
                : `<div class="item-list">${sessSec.html}</div>${sessSec.more}`}
            </div>

            ${p.paths?.length ? `<div class="disclosure ${openDisclosures.has(discKey) ? "is-open" : ""}">
              <button type="button" class="disclosure-toggle" data-disclosure="${escapeHtml(discKey)}">
                ${ICONS.chevronRight}<span>${contractPresent ? "验货明细与工作目录" : "工作目录"}</span>
              </button>
              <div class="disclosure-body">
                ${contractPresent ? `<div class="p-section">
                  <div class="p-section-head"><h3>验货明细</h3></div>
                  ${verifyDetail}
                </div>` : ""}
                <div class="p-section">
                  <div class="p-section-head"><h3>工作目录</h3></div>
                  ${(p.paths || []).map((pt) => `
                    <div class="path-row">
                      <span title="${escapeHtml(pt)}">${escapeHtml(pt)}</span>
                      <button type="button" class="btn quiet sm" data-open-path="${escapeHtml(pt)}">打开</button>
                    </div>
                  `).join("")}
                </div>
              </div>
            </div>` : ""}
            `}
          </div>
        </div>
      </div>
    `;

    card.querySelectorAll("[data-toggle]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const open = !expandedProjects.has(p.id);
        if (open) expandedProjects.add(p.id);
        else expandedProjects.delete(p.id);
        card.classList.toggle("is-compact", !open);
        card.querySelector(".project-title").setAttribute("aria-expanded", String(open));
      });
    });

    card.querySelector("[data-disclosure]")?.addEventListener("click", (e) => {
      const key = e.currentTarget.dataset.disclosure;
      const wrap = e.currentTarget.closest(".disclosure");
      const open = !wrap.classList.contains("is-open");
      wrap.classList.toggle("is-open", open);
      if (open) openDisclosures.add(key);
      else openDisclosures.delete(key);
    });

    card.querySelectorAll("[data-show-all]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const key = btn.dataset.showAll;
        const sec = btn.closest(".p-section");
        const collapsed = sec.classList.toggle("is-collapsed");
        if (collapsed) showAllSections.delete(key);
        else showAllSections.add(key);
        const total = sec.querySelectorAll(".item-row").length;
        btn.textContent = collapsed ? `显示全部 ${total} 条` : "收起";
      });
    });

    card.querySelector("[data-verify]")?.addEventListener("click", async (e) => {
      const btn = e.currentTarget;
      await withBusy(btn, async () => {
        const res = await invoke("run_project_verify", { projectId: p.id });
        showToast(res.passed ? `${p.name} 验货通过（${formatMs(res.total_duration_ms)}）` : `${p.name} 验货未通过`, !res.passed);
        expandedProjects.add(p.id);
        await refreshAll();
      });
    });

    const approveBtn = card.querySelector("[data-approve]");
    approveBtn?.addEventListener("click", async () => {
      const ok = await confirmDialog({
        title: "批准放宽门禁？",
        bodyHtml: `“${escapeHtml(p.name)}”本次验货的检查比上次少或更宽松。只有当这是你本人有意为之（比如删掉过时的测试）时才批准，批准后会以当前配置作为新的底线。`,
        confirmLabel: "批准",
      });
      if (!ok) return;
      await withBusy(approveBtn, async () => {
        await invoke("approve_project_ratchet", { projectId: p.id });
        showToast("已批准门禁变更");
        await refreshAll();
      });
    });

    card.querySelector("[data-menu]")?.addEventListener("click", (e) => {
      const repo = p.paths?.[0] || "";
      openMenu(e.currentTarget, [
        { label: "打开记忆目录", icon: "memory", disabled: !memDir, onClick: () => openPath(memDir) },
        { label: "打开工作目录", icon: "folder", disabled: !repo, onClick: () => openPath(repo) },
        ...(repo ? [{
          label: contractPresent ? "编辑检查配置" : "创建检查配置",
          icon: "file",
          onClick: () => createOrOpenContract(p),
        }] : []),
        "sep",
        { label: "移除项目…", icon: "trash", danger: true, onClick: () => removeProject(p, memDir) },
      ]);
    });

    card.querySelectorAll("[data-accept], [data-reject]").forEach((btn) => {
      btn.addEventListener("click", () => withBusy(btn, async () => {
        const approve = btn.hasAttribute("data-accept");
        const candidateId = btn.dataset.accept || btn.dataset.reject;
        await invoke("review_candidate", { projectId: p.id, candidateId, approve });
        showToast(approve ? "已批准为长期规则" : "已驳回候选规则");
        await refreshAll();
      }));
    });

    card.querySelectorAll("[data-open-path]").forEach((btn) => {
      btn.addEventListener("click", () => openPath(btn.dataset.openPath));
    });

    listEl.appendChild(card);
  }
}

async function openPath(target) {
  if (!target) return;
  try {
    await invoke("open_path", { path: target });
  } catch (err) {
    showToast(errText(err), true);
  }
}

async function createOrOpenContract(p) {
  try {
    const path = await invoke("init_contract", { projectId: p.id });
    await openPath(path);
    showToast("已打开检查配置，按模板里的注释取消注释并填写即可");
    await refreshAll();
  } catch (err) {
    showToast(errText(err), true);
  }
}

async function removeProject(p, memDir) {
  const ok = await confirmDialog({
    title: `移除项目“${p.name}”？`,
    bodyHtml: `只会把它从 Tbrain 的项目列表里去掉，不会删除任何文件。${memDir ? `记忆文件仍保留在 <code>${escapeHtml(memDir)}</code>，` : ""}以后用同样的名字重新添加即可恢复。`,
    confirmLabel: "移除",
  });
  if (!ok) return;
  try {
    await invoke("remove_project", { idOrName: p.id });
    expandedProjects.delete(p.id);
    projectViews.delete(p.id);
    projectErrors.delete(p.id);
    showToast(`已移除 ${p.name}`);
    await refreshAll();
  } catch (err) {
    showToast(errText(err), true);
  }
}

/* ───────────── Agents ───────────── */

function renderAgents() {
  const list = document.getElementById("agent-list");
  list.innerHTML = "";
  const connected = overview.hosts.filter((h) => h.connected).length;
  const stale = overview.hosts.filter((h) => h.status === "stale");
  document.getElementById("agents-summary").textContent =
    `已接通 ${connected} / ${overview.hosts.length} · 断开只移除 Tbrain 自己的钩子，不影响其他插件`;
  document.getElementById("btn-disconnect-all").disabled = connected === 0;
  document.getElementById("stale-notice").hidden = stale.length === 0;
  document.getElementById("stale-title").textContent =
    `${stale.map((h) => h.display_name.replace(/\s*\(.*\)$/, "")).join("、")} 需要重新接通`;
  setNavBadge("agents", stale.length > 0);

  for (const h of overview.hosts) {
    const isStale = h.status === "stale";
    const row = document.createElement("div");
    row.className = "agent-row" + (h.connected ? " is-on" : "") + (isStale ? " is-stale" : "");
    const hint = isStale
      ? "钩子指向旧位置的 tbrain.exe，点上方“一键修复”"
      : h.connected ? `已接通 · ${h.reload_hint}` : `未接入 · 接通后${h.reload_hint}`;
    row.innerHTML = `
      <div class="agent-main">
        <div class="agent-name-line">
          <span class="status-dot ${isStale ? "stale" : h.connected ? "on" : ""}"></span>
          <span class="agent-name">${escapeHtml(h.display_name)}</span>
        </div>
        <div class="agent-hint">${escapeHtml(hint)}</div>
      </div>
      <div class="agent-right">
        <label class="switch" title="${h.connected ? "断开" : "接通"} ${escapeHtml(h.display_name)}">
          <input type="checkbox" ${h.connected ? "checked" : ""} aria-label="${escapeHtml(h.display_name)}" />
          <span></span>
        </label>
      </div>
    `;
    const input = row.querySelector("input");
    input.addEventListener("change", async () => {
      input.disabled = true;
      try {
        const res = await invoke("toggle_host", { host: h.host, connect: input.checked });
        showToast(res.detail);
        await refreshOverviewOnly();
      } catch (err) {
        input.checked = !input.checked;
        showToast(errText(err), true);
      } finally {
        input.disabled = false;
      }
    });
    list.appendChild(row);
  }
}

/* ───────────── Dreaming render (hidden while frozen) ───────────── */

function renderDreamReports(reports) {
  const box = document.getElementById("dream-report-list");
  if (!reports || reports.length === 0) {
    box.innerHTML = "";
    return;
  }
  box.innerHTML = `
    <div class="item-list">
      ${reports.map((r) => `
        <div class="item-row">
          <div class="item-main">
            <div class="item-title">${escapeHtml(r.project_name)}</div>
            <div class="item-sub">${escapeHtml(r.summary || `处理 ${r.sessions_processed} 会话 · 规则 ${r.rules_count} · 销账 ${r.pending_cleared}`)}</div>
          </div>
          <span class="chip ok">已完成</span>
        </div>
      `).join("")}
    </div>
  `;
}

function renderDream() {
  const cfg = overview.config;
  const sel = document.getElementById("dream-project-select");
  const prev = sel.value;
  sel.innerHTML = `<option value="">全部项目 (${cfg.projects.length})</option>`;
  for (const p of cfg.projects) {
    sel.innerHTML += `<option value="${escapeHtml(p.id)}">${escapeHtml(p.name)}</option>`;
  }
  sel.value = prev;

  const s = cfg.dream_schedule;
  document.getElementById("sched-enabled").checked = s.enabled;
  document.getElementById("sched-time").value = s.time || "23:30";
  document.getElementById("sched-boot").checked = s.run_on_boot;
  const pill = document.getElementById("schedule-status-pill");
  if (scheduleStatus) {
    pill.textContent = scheduleStatus.detail;
    pill.className = "chip " + (scheduleStatus.nightly_registered ? "ok" : "");
  } else {
    pill.textContent = s.enabled ? "已启用" : "未启用";
    pill.className = "chip " + (s.enabled ? "ok" : "");
  }

  renderDreamReports(overview.last_reports);
}

/* ───────────── Settings ───────────── */

function renderSettings() {
  const cfg = overview.config;
  const rootInput = document.getElementById("cfg-memory-root");
  if (document.activeElement !== rootInput) rootInput.value = cfg.memory_root || "";
  document.getElementById("cfg-llm-url").value = cfg.llm.base_url || "";
  document.getElementById("cfg-llm-model").value = cfg.llm.model || "";
  document.getElementById("cfg-llm-key").value = cfg.llm.api_key || "";
  document.getElementById("cfg-ignore-sub").checked = cfg.role_policy.ignore_subprocesses;
  document.getElementById("cfg-worker-read").checked = cfg.role_policy.worker_read_rules;
  document.getElementById("about-version").textContent = `Tbrain ${overview.version}`;
  const appVer = document.getElementById("app-version");
  appVer.title = "当前版本";
  const cli = document.getElementById("about-cli");
  cli.textContent = overview.cli_exe || "—";
  cli.title = overview.cli_exe || "";
  let mode = "system";
  try {
    mode = localStorage.getItem("tbrain-appearance") || "system";
  } catch {
    // storage unavailable
  }
  applyAppearance(mode);
}

async function saveAllSettings(msg = "已保存") {
  const next = structuredClone(overview.config);
  next.memory_root = document.getElementById("cfg-memory-root").value.trim() || "D:\\TbrainMemory";
  next.llm.base_url = document.getElementById("cfg-llm-url").value.trim();
  next.llm.model = document.getElementById("cfg-llm-model").value.trim();
  next.llm.api_key = document.getElementById("cfg-llm-key").value;
  next.role_policy.ignore_subprocesses = document.getElementById("cfg-ignore-sub").checked;
  next.role_policy.worker_read_rules = document.getElementById("cfg-worker-read").checked;
  try {
    await invoke("save_settings", { newConfig: next });
    showToast(msg);
    const rootChanged = next.memory_root !== overview.config.memory_root;
    await refreshOverviewOnly();
    if (rootChanged) {
      projectViews.clear();
      viewsLoaded = false;
      await refreshAll();
    }
  } catch (err) {
    showToast(errText(err), true);
    renderSettings();
  }
}

/* ───────────── Event wiring ───────────── */

document.querySelectorAll(".nav-item").forEach((btn) => {
  btn.addEventListener("click", () => switchTab(btn.dataset.tab));
});

document.querySelectorAll("#appearance-group button").forEach((b) => {
  b.addEventListener("click", () => applyAppearance(b.dataset.appearance));
});

// Project dialog
const projDialog = document.getElementById("project-dialog");
const projError = document.getElementById("project-form-error");
const openAddProj = () => {
  document.getElementById("new-proj-name").value = "";
  document.getElementById("new-proj-path").value = "";
  projError.hidden = true;
  projDialog.showModal();
};
document.getElementById("btn-open-add-project").addEventListener("click", openAddProj);
document.getElementById("btn-empty-add").addEventListener("click", openAddProj);
document.getElementById("btn-cancel-project").addEventListener("click", () => projDialog.close());

document.getElementById("btn-pick-proj-path").addEventListener("click", async () => {
  try {
    const cur = document.getElementById("new-proj-path").value.trim() || null;
    const chosen = await invoke("pick_folder", { initial: cur });
    if (chosen) {
      document.getElementById("new-proj-path").value = chosen;
      const nameInput = document.getElementById("new-proj-name");
      if (!nameInput.value.trim()) {
        const parts = chosen.replace(/[\\/]+$/, "").split(/[\\/]/);
        nameInput.value = parts[parts.length - 1] || "";
      }
    }
  } catch (err) {
    showToast(errText(err), true);
  }
});

document.getElementById("project-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const name = document.getElementById("new-proj-name").value.trim();
  const path = document.getElementById("new-proj-path").value.trim();
  if (!name) return;
  const exists = (overview.config.projects || []).some((p) => p.name.toLowerCase() === name.toLowerCase());
  if (exists) {
    projError.textContent = `已经有名为“${name}”的项目了，换个名字或先移除旧项目。`;
    projError.hidden = false;
    return;
  }
  const submitBtn = document.getElementById("btn-submit-project");
  submitBtn.disabled = true;
  submitBtn.classList.add("is-busy");
  try {
    await invoke("add_project", { name, path });
    projDialog.close();
    showToast(`已添加 ${name}`);
    await refreshAll();
  } catch (err) {
    projError.textContent = errText(err);
    projError.hidden = false;
  } finally {
    submitBtn.disabled = false;
    submitBtn.classList.remove("is-busy");
  }
});

// Toolbar actions
document.getElementById("btn-refresh-projects").addEventListener("click", (e) =>
  withBusy(e.currentTarget, refreshAll)
);
document.getElementById("btn-refresh-hooks").addEventListener("click", (e) =>
  withBusy(e.currentTarget, refreshOverviewOnly)
);
const disconnectAllBtn = document.getElementById("btn-disconnect-all");
disconnectAllBtn.addEventListener("click", async () => {
  const names = overview.hosts.filter((h) => h.connected).map((h) => escapeHtml(h.display_name));
  const ok = await confirmDialog({
    title: "断开全部 Agent？",
    bodyHtml: `将从 ${names.join("、")} 的配置里移除 Tbrain 钩子，之后的对话不会再被记录。其他插件的钩子不受影响，随时可以重新接通。`,
    confirmLabel: "全部断开",
  });
  if (!ok) return;
  await withBusy(disconnectAllBtn, async () => {
    await invoke("disconnect_all_hosts");
    showToast("已断开全部 Agent");
    await refreshOverviewOnly();
  });
});

document.getElementById("btn-repair-hosts").addEventListener("click", (e) =>
  withBusy(e.currentTarget, async () => {
    const res = await invoke("repair_hosts");
    showToast(`已修复 ${res.length} 个 Agent 的钩子路径`);
    await refreshOverviewOnly();
  })
);

/* ───────────── Updates ───────────── */

let pendingUpdate = null;

function setNavBadge(tab, on) {
  const btn = document.querySelector(`.nav-item[data-tab="${tab}"]`);
  if (!btn) return;
  let dot = btn.querySelector(".nav-badge");
  if (on && !dot) {
    dot = document.createElement("span");
    dot.className = "nav-badge";
    btn.appendChild(dot);
  } else if (!on && dot) {
    dot.remove();
  }
}

function renderUpdateState(text, { installable = false } = {}) {
  document.getElementById("update-status").textContent = text;
  document.getElementById("btn-install-update").hidden = !installable;
  setNavBadge("settings", installable);
}

async function checkForUpdate({ silent = false } = {}) {
  try {
    const info = await invoke("check_update");
    if (info) {
      pendingUpdate = info;
      renderUpdateState(`发现新版本 ${info.version}${info.notes ? `：${info.notes}` : ""}`, { installable: true });
      if (silent) showToast(`Tbrain ${info.version} 可以更新了，在“设置 → 关于”里安装`);
    } else {
      pendingUpdate = null;
      renderUpdateState(`已是最新版本 · 检查于 ${new Date().toLocaleTimeString()}`);
    }
  } catch (err) {
    renderUpdateState(silent ? "暂时无法检查更新" : errText(err));
    if (!silent) showToast(errText(err), true);
  }
}

document.getElementById("btn-check-update").addEventListener("click", (e) =>
  withBusy(e.currentTarget, () => checkForUpdate())
);

document.getElementById("btn-install-update").addEventListener("click", async (e) => {
  if (!pendingUpdate) return;
  const ok = await confirmDialog({
    title: `更新到 ${pendingUpdate.version}？`,
    bodyHtml: "会下载并校验安装包签名，然后关闭 Tbrain 完成覆盖安装并自动重新打开。项目、规则和会话记录都不受影响。",
    confirmLabel: "下载并安装",
    danger: false,
  });
  if (!ok) return;
  const btn = e.currentTarget;
  document.getElementById("update-progress").hidden = false;
  renderUpdateState("正在下载更新…", { installable: true });
  await withBusy(btn, async () => {
    try {
      await invoke("install_update");
    } finally {
      document.getElementById("update-progress").hidden = true;
    }
  });
});

listen("update-progress", (event) => {
  const { downloaded, total } = event.payload;
  const pct = total ? Math.min(100, Math.round((downloaded / total) * 100)) : 0;
  document.getElementById("update-progress-fill").style.width = `${pct}%`;
  document.getElementById("update-status").textContent = total
    ? `正在下载更新… ${pct}%（${(downloaded / 1048576).toFixed(1)} / ${(total / 1048576).toFixed(1)} MB）`
    : `正在下载更新… ${(downloaded / 1048576).toFixed(1)} MB`;
});

// Dreaming controls (hidden while frozen)
document.getElementById("btn-start-dream").addEventListener("click", async () => {
  if (!overview?.dreaming_enabled) return;
  const pid = document.getElementById("dream-project-select").value || null;
  const force = document.getElementById("dream-force").checked;
  document.getElementById("dream-log-box").innerHTML = "";
  document.getElementById("dream-progress-fill").style.width = "5%";
  document.getElementById("dream-percent").textContent = "5%";
  document.getElementById("dream-stage-text").textContent = "正在启动...";
  setDreamRunning(true);
  try {
    await invoke("start_dream", { projectId: pid, force });
  } catch (err) {
    setDreamRunning(false);
    appendDreamLog(errText(err), true);
    showToast(errText(err), true);
  }
});

document.getElementById("btn-cancel-dream").addEventListener("click", async () => {
  if (!overview?.dreaming_enabled) return;
  await invoke("cancel_dream");
  appendDreamLog("已请求中止...");
});

document.getElementById("btn-sync-schedule").addEventListener("click", async () => {
  if (!overview?.dreaming_enabled) return;
  try {
    const res = await invoke("sync_schedule", {
      enabled: document.getElementById("sched-enabled").checked,
      time: document.getElementById("sched-time").value || "23:30",
      runOnBoot: document.getElementById("sched-boot").checked,
    });
    scheduleStatus = res;
    showToast(res.detail);
    await refreshOverviewOnly();
  } catch (err) {
    showToast(errText(err), true);
  }
});

// Settings: everything auto-saves
const rootInput = document.getElementById("cfg-memory-root");
const saveRootIfChanged = () => {
  const val = rootInput.value.trim();
  if (overview && val && val !== overview.config.memory_root) {
    saveAllSettings("记忆库目录已更新");
  } else if (overview && !val) {
    rootInput.value = overview.config.memory_root || "";
  }
};
rootInput.addEventListener("keydown", (e) => {
  if (e.key === "Enter") {
    e.preventDefault();
    rootInput.blur();
  } else if (e.key === "Escape") {
    rootInput.value = overview?.config.memory_root || "";
    rootInput.blur();
  }
});
rootInput.addEventListener("blur", saveRootIfChanged);

document.getElementById("btn-pick-root").addEventListener("click", async () => {
  try {
    const cur = rootInput.value.trim() || null;
    const chosen = await invoke("pick_folder", { initial: cur });
    if (chosen) {
      rootInput.value = chosen;
      saveRootIfChanged();
    }
  } catch (err) {
    showToast(errText(err), true);
  }
});

document.getElementById("btn-open-root").addEventListener("click", async () => {
  if (!overview) return;
  try {
    await invoke("open_path", { path: overview.config.memory_root });
  } catch (err) {
    showToast(errText(err), true);
  }
});

document.getElementById("cfg-ignore-sub").addEventListener("change", () => saveAllSettings("已更新角色隔离"));
document.getElementById("cfg-worker-read").addEventListener("change", () => saveAllSettings("已更新角色隔离"));
["cfg-llm-url", "cfg-llm-model", "cfg-llm-key"].forEach((id) => {
  document.getElementById(id).addEventListener("change", () => saveAllSettings("已更新整理模型"));
});

document.getElementById("btn-test-llm").addEventListener("click", (e) =>
  overview?.dreaming_enabled && withBusy(e.currentTarget, async () => {
    const msg = await invoke("test_llm");
    showToast(msg);
  })
);

// Live Dreaming stream
listen("dream-progress", (event) => {
  if (!overview?.dreaming_enabled) return;
  const ev = event.payload;
  document.getElementById("dream-progress-fill").style.width = `${ev.percent}%`;
  document.getElementById("dream-percent").textContent = `${ev.percent}%`;
  document.getElementById("dream-stage-text").textContent = ev.message;
  appendDreamLog(ev.message, Boolean(ev.error));
  if (ev.done) {
    setDreamRunning(false);
    refreshAll();
  }
});

listen("dream-finished", (event) => {
  if (!overview?.dreaming_enabled) return;
  setDreamRunning(false);
  const reports = event.payload || [];
  renderDreamReports(reports);
  showToast(`整理完成 (${reports.length} 项目)`);
  refreshAll();
});

/* ───────────── Boot ───────────── */

async function bootstrap() {
  try {
    await refreshOverviewOnly();
    renderProjects();
  } catch (err) {
    showToast(errText(err), true);
  }
  requestAnimationFrame(() => {
    requestAnimationFrame(async () => {
      try {
        await appWindow.show();
      } catch {
        // ignore if already visible
      }
      document.body.classList.add("is-ready");
    });
  });
  if (overview) {
    await loadAllProjectViews();
    renderProjects();
    refreshSchedule();
    setTimeout(() => checkForUpdate({ silent: true }), 4000);
  }
}

bootstrap();
