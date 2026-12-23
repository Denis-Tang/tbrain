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

function hostName(id) {
  const h = overview?.hosts?.find((x) => x.host === id);
  if (h) return h.display_name.replace(/\s*\(.*\)$/, "");
  return id || "";
}

const ICONS = {
  chevronRight: '<svg viewBox="0 0 16 16"><path d="m6 4 4 4-4 4"/></svg>',
};

const RULE_LEVEL = {
  constraint: "硬约束",
  principle: "原则",
  decision: "决定",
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

/* ───────────── Data loading ───────────── */

async function refreshOverviewOnly() {
  overview = await invoke("get_overview");
  document.getElementById("app-version").textContent = `v${overview.version}`;
  renderAgents();
  renderSettings();
}

async function refreshAll() {
  try {
    await refreshOverviewOnly();
    renderProjects();
    await loadAllProjectViews();
    renderProjects();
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

function renderProjectSummary(projects) {
  const el = document.getElementById("projects-summary");
  if (!projects.length) {
    el.textContent = "";
    return;
  }
  el.textContent = `${projects.length} 个项目`;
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
    const rules = view?.rules || [];
    const sessions = view?.sessions || [];
    const memDir = view?.memory_dir || "";

    const where = p.paths?.[0] || memDir;
    const metaHtml = loading
      ? `<span class="skeleton"></span>`
      : loadError
        ? `<span style="color: var(--danger)">读取失败：${escapeHtml(loadError)}</span>`
        : escapeHtml(`${where} · ${rules.length} 条规则 · ${sessions.length} 场会话`);

    // Rules
    const ruleRows = rules.map((r) => `
      <div class="item-row" title="${escapeHtml(r.source_ref)}">
        <span class="row-lead ${r.level === "constraint" ? "gate" : ""}">${escapeHtml(RULE_LEVEL[r.level] || r.level)}</span>
        <span class="row-text wrap">${escapeHtml(r.text)}</span>
        ${r.repeats?.length ? `<span class="host-tag">纠正 ${r.repeats.length} 次</span>` : ""}
        <span class="host-tag">${escapeHtml(`${r.id} v${r.version}`)}</span>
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
            <button type="button" class="btn quiet sm" data-open-path="${escapeHtml(joinPath(memDir, s.raw_rel_path))}">原话</button>
          </div>
        </div>
      </div>`);
    const sessSec = sectionRows(`${p.id}:sessions`, sessionRows);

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
            </span>
            <span class="project-meta">${metaHtml}</span>
          </span>
        </button>
        <div class="project-actions">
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
            <div class="p-section ${rulesSec.cls}">
              <div class="p-section-head">
                <h3>长期规则 <span class="count">${rules.length}</span></h3>
                <button type="button" class="btn quiet sm" data-open-path="${escapeHtml(view?.index_path || "")}">打开 INDEX.md</button>
              </div>
              ${rules.length === 0
                ? `<div class="muted-line">还没有长期规则。</div>`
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
                ${ICONS.chevronRight}<span>工作目录</span>
              </button>
              <div class="disclosure-body">
                <div class="p-section">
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

    card.querySelector("[data-menu]")?.addEventListener("click", (e) => {
      const repo = p.paths?.[0] || "";
      openMenu(e.currentTarget, [
        { label: "打开记忆目录", icon: "memory", disabled: !memDir, onClick: () => openPath(memDir) },
        { label: "打开工作目录", icon: "folder", disabled: !repo, onClick: () => openPath(repo) },
        "sep",
        { label: "移除项目…", icon: "trash", danger: true, onClick: () => removeProject(p, memDir) },
      ]);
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

/* ───────────── Settings ───────────── */

function renderSettings() {
  const cfg = overview.config;
  const rootInput = document.getElementById("cfg-memory-root");
  if (document.activeElement !== rootInput) rootInput.value = cfg.memory_root || "";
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
    setTimeout(() => checkForUpdate({ silent: true }), 4000);
  }
}

bootstrap();
