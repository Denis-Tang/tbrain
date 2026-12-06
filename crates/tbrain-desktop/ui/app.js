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
const projectViews = new Map();
const expandedProjects = new Set();

function showToast(msg) {
  const el = document.getElementById("toast");
  el.hidden = false;
  el.textContent = msg;
  requestAnimationFrame(() => el.classList.add("is-visible"));
  clearTimeout(window.__toastTimer);
  window.__toastTimer = setTimeout(() => {
    el.classList.remove("is-visible");
  }, 2800);
}

function escapeHtml(str) {
  return String(str ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function switchTab(tabName) {
  document.querySelectorAll(".nav-item").forEach((b) => {
    b.classList.toggle("active", b.dataset.tab === tabName);
  });
  document.querySelectorAll(".page").forEach((p) => {
    p.classList.toggle("active", p.id === `tab-${tabName}`);
  });
}

function applyAppearance(mode) {
  localStorage.setItem("tbrain-appearance", mode);
  document.documentElement.dataset.theme = mode === "system"
    ? (matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light")
    : mode;
  document.querySelectorAll("#appearance-group button").forEach((b) => {
    b.classList.toggle("active", b.dataset.appearance === mode);
  });
}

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

async function refreshOverviewOnly() {
  overview = await invoke("get_overview");
  document.getElementById("app-version").textContent = `v${overview.version}`;
  setDreamRunning(overview.dream_running);
  renderAgents();
  renderDream();
  renderSettings();
}

async function refreshSchedule() {
  try {
    scheduleStatus = await invoke("get_schedule_status");
    renderDream();
  } catch {
    // ignore schedule query error
  }
}

async function refreshAll() {
  await refreshOverviewOnly();
  renderProjects();
  await loadAllProjectViews();
  renderProjects();
  refreshSchedule();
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
      } catch {
        // ignore single project load error
      }
    })
  );
}

function renderProjects() {
  const projects = overview.config.projects || [];
  const emptyEl = document.getElementById("projects-empty");
  const listEl = document.getElementById("projects-root-list");
  listEl.innerHTML = "";

  if (projects.length === 0) {
    emptyEl.hidden = false;
    return;
  }
  emptyEl.hidden = true;

  for (const p of projects) {
    const view = projectViews.get(p.id);
    const isExpanded = expandedProjects.has(p.id);
    const eff = view?.effective;
    const v = view?.latest_verify;
    const rules = eff?.effective_rules || [];
    const pending = view?.pending || [];
    const suggestions = eff?.hardening_suggestions || [];
    const sessions = view?.sessions || [];

    const gitSummary = eff?.git?.is_git ? `${eff.git.branch} @ ${eff.git.head_sha}` : (p.paths[0] || "");
    const metaText = `${gitSummary} · ${rules.length} 规则 · ${pending.length} 待合并 · ${sessions.length} 会话`;

    let verifyChip = `<span class="chip">未验货</span>`;
    if (v) {
      verifyChip = v.passed
        ? `<span class="chip ok">PASS · ${v.total_duration_ms}ms</span>`
        : `<span class="chip err">FAIL</span>`;
    }

    const verifyBodyHtml = v
      ? `
        ${v.gate_tamper_warning ? `<div class="tamper-strip">门禁变更告警：${escapeHtml((v.git.touched_gate_files || []).join("、"))}</div>` : ""}
        <div class="verify-strip">
          <div class="verify-strip-left">
            <span class="chip ${v.ratchet_status === "violated" ? "err" : v.ratchet_status === "upgraded" ? "blue" : ""}">棘轮 ${escapeHtml(v.ratchet_status)}</span>
            ${(v.checks || []).map((c) => `<span class="chip ${c.status === "passed" ? "ok" : "err"}">${escapeHtml(c.name)}</span>`).join("")}
            ${(v.fitness || []).map((f) => `<span class="chip ${f.passed ? "ok" : "err"}">${escapeHtml(f.name)} (${f.occurrences}/${f.limit})</span>`).join("")}
          </div>
        </div>
        ${(v.ratchet_violations || []).map((rv) => `<div class="tamper-strip">${escapeHtml(rv)}</div>`).join("")}
      `
      : `<div class="muted-line">尚未运行验货</div>`;

    const card = document.createElement("article");
    card.className = "project-card" + (isExpanded ? "" : " is-compact");
    card.innerHTML = `
      <div class="project-heading">
        <button type="button" class="project-title" data-toggle="${escapeHtml(p.id)}">
          <span class="folder-icon">
            <svg viewBox="0 0 24 24"><path d="M3 7a3 3 0 0 1 3-3h3l3 3h6a3 3 0 0 1 3 3v7a3 3 0 0 1-3 3H6a3 3 0 0 1-3-3Z"/></svg>
          </span>
          <span class="project-info">
            <span class="project-name-line">
              <span class="name-text">${escapeHtml(p.name)}</span>
              ${verifyChip}
              ${pending.length > 0 ? `<span class="chip warn">L1 ×${pending.length}</span>` : ""}
            </span>
            <span class="project-meta">${escapeHtml(metaText)}</span>
          </span>
        </button>
        <div class="project-actions">
          <button type="button" class="btn secondary sm" data-verify="${escapeHtml(p.id)}">验货</button>
          <button type="button" class="btn quiet sm" data-open-dir="${escapeHtml(view?.memory_dir || "")}">目录</button>
          <button type="button" class="chevron" data-toggle="${escapeHtml(p.id)}" aria-label="展开">
            <svg viewBox="0 0 16 16"><path d="m4 6 4 4 4-4"/></svg>
          </button>
        </div>
      </div>

      <div class="card-details">
        <div class="details-inner">
          <div class="project-body">
            <div class="p-section">
              <div class="p-section-head"><h3>工作目录</h3></div>
              ${(p.paths || []).map((pt) => `
                <div class="path-row">
                  <span>${escapeHtml(pt)}</span>
                  <button type="button" class="btn quiet sm" data-open-path="${escapeHtml(pt)}">打开</button>
                </div>
              `).join("")}
            </div>

            <div class="p-section">
              <div class="p-section-head">
                <h3>门禁与棘轮</h3>
                <div class="item-actions">
                  ${v?.ratchet_status === "violated" ? `<button type="button" class="btn danger-ghost sm" data-approve="${escapeHtml(p.id)}">批准变更</button>` : ""}
                  ${v?.artifact_path ? `<button type="button" class="btn quiet sm" data-open-path="${escapeHtml(v.artifact_path)}">证据单</button>` : ""}
                </div>
              </div>
              ${verifyBodyHtml}
            </div>

            ${pending.length > 0 ? `
              <div class="p-section">
                <div class="p-section-head"><h3>未合并变更 (L1)</h3><span class="chip warn">${pending.length}</span></div>
                <div class="item-list">
                  ${pending.map((item) => `
                    <div class="item-row">
                      <div class="item-main">
                        <div class="item-title"><span class="chip warn">${escapeHtml(item.kind.toUpperCase())}</span> 第 ${item.round} 轮 · ${escapeHtml(item.note || item.block_id)}</div>
                        <div class="item-sub">${escapeHtml(item.user_timestamp)} · ${escapeHtml(item.session_rel_path)}</div>
                      </div>
                      <button type="button" class="btn quiet sm" data-open-path="${escapeHtml(view.memory_dir + "\\" + item.session_rel_path.replaceAll("/", "\\"))}">原话</button>
                    </div>
                  `).join("")}
                </div>
              </div>
            ` : ""}

            <div class="p-section">
              <div class="p-section-head">
                <h3>长期规则</h3>
                <button type="button" class="btn quiet sm" data-open-path="${escapeHtml(view?.index_path || "")}">INDEX.md</button>
              </div>
              ${rules.length === 0 ? `<div class="muted-line">暂无规则</div>` : `
                <div class="item-list">
                  ${rules.map((r) => `
                    <div class="item-row">
                      <div class="item-main">
                        <div class="item-title">
                          <span class="chip ${r.level === "L3" ? "ok" : ""}">${escapeHtml(r.level)}</span>
                          <span>${escapeHtml(r.id)} · ${escapeHtml(r.text)}</span>
                        </div>
                        <div class="item-sub">${escapeHtml(r.source_ref)}</div>
                      </div>
                    </div>
                  `).join("")}
                </div>
              `}
            </div>

            ${suggestions.length > 0 ? `
              <div class="p-section">
                <div class="p-section-head"><h3>待加固建议</h3><span class="chip warn">${suggestions.length}</span></div>
                <div class="item-list">
                  ${suggestions.map((s) => `
                    <div class="item-row">
                      <div class="item-main">
                        <div class="item-title">${escapeHtml(s.rule_id)} → ${escapeHtml(s.suggested_kind)}</div>
                        <div class="item-sub">${escapeHtml(s.symptom)}</div>
                      </div>
                    </div>
                  `).join("")}
                </div>
              </div>
            ` : ""}

            ${sessions.length > 0 ? `
              <div class="p-section">
                <div class="p-section-head"><h3>最近会话</h3><span class="chip">${sessions.length}</span></div>
                <div class="item-list">
                  ${sessions.slice(0, 6).map((s) => `
                    <div class="item-row">
                      <div class="item-main">
                        <div class="item-title">${escapeHtml(s.date)} · ${escapeHtml(s.title)}</div>
                        <div class="item-sub">${escapeHtml(s.host)} · ${escapeHtml(s.raw_rel_path)}</div>
                      </div>
                      <div class="item-actions">
                        ${s.pruned_rel_path ? `<button type="button" class="btn quiet sm" data-open-path="${escapeHtml(view.memory_dir + "\\" + s.pruned_rel_path.replaceAll("/", "\\"))}">精简版</button>` : ""}
                        <button type="button" class="btn quiet sm" data-open-path="${escapeHtml(view.memory_dir + "\\" + s.raw_rel_path.replaceAll("/", "\\"))}">原话</button>
                      </div>
                    </div>
                  `).join("")}
                </div>
              </div>
            ` : ""}

            <div class="project-footer">
              <span class="agent-hint">ID: ${escapeHtml(p.id)}</span>
              <button type="button" class="btn danger-ghost sm" data-remove="${escapeHtml(p.id)}">移除项目</button>
            </div>
          </div>
        </div>
      </div>
    `;

    card.querySelectorAll("[data-toggle]").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (expandedProjects.has(p.id)) {
          expandedProjects.delete(p.id);
          card.classList.add("is-compact");
        } else {
          expandedProjects.add(p.id);
          card.classList.remove("is-compact");
        }
      });
    });

    card.querySelector(`[data-verify="${CSS.escape(p.id)}"]`)?.addEventListener("click", async (e) => {
      const btn = e.currentTarget;
      btn.disabled = true;
      btn.textContent = "运行中...";
      try {
        const res = await invoke("run_project_verify", { projectId: p.id });
        showToast(res.passed ? `验货通过 (${res.total_duration_ms}ms)` : "验货未通过");
        expandedProjects.add(p.id);
        await refreshAll();
      } catch (err) {
        showToast(String(err));
      } finally {
        btn.disabled = false;
        btn.textContent = "验货";
      }
    });

    card.querySelector(`[data-approve="${CSS.escape(p.id)}"]`)?.addEventListener("click", async () => {
      await invoke("approve_project_ratchet", { projectId: p.id });
      showToast("已批准门禁变更");
      await refreshAll();
    });

    const removeBtn = card.querySelector(`[data-remove="${CSS.escape(p.id)}"]`);
    let removeArmed = false;
    let removeTimer = null;
    removeBtn?.addEventListener("click", async () => {
      if (!removeArmed) {
        removeArmed = true;
        removeBtn.textContent = "确认移除？";
        removeBtn.classList.remove("danger-ghost");
        removeBtn.classList.add("danger-confirm");
        removeTimer = setTimeout(() => {
          removeArmed = false;
          removeBtn.textContent = "移除项目";
          removeBtn.classList.remove("danger-confirm");
          removeBtn.classList.add("danger-ghost");
        }, 3000);
        return;
      }
      clearTimeout(removeTimer);
      await invoke("remove_project", { idOrName: p.id });
      expandedProjects.delete(p.id);
      projectViews.delete(p.id);
      showToast(`已移除 ${p.name}`);
      await refreshAll();
    });

    card.querySelectorAll("[data-open-dir], [data-open-path]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const target = btn.dataset.openDir || btn.dataset.openPath;
        if (target) invoke("open_path", { path: target });
      });
    });

    listEl.appendChild(card);
  }
}

function renderAgents() {
  const list = document.getElementById("agent-list");
  list.innerHTML = "";
  for (const h of overview.hosts) {
    const row = document.createElement("div");
    row.className = "agent-row";
    row.innerHTML = `
      <div class="agent-main">
        <div class="agent-name-line">
          <span class="status-dot ${h.connected ? "on" : ""}"></span>
          <span class="agent-name">${escapeHtml(h.display_name)}</span>
          <span class="chip ${h.connected ? "ok" : ""}">${h.connected ? "已接通" : "未接入"}</span>
        </div>
        <div class="agent-hint">${escapeHtml(h.reload_hint)}</div>
      </div>
      <label class="switch">
        <input type="checkbox" ${h.connected ? "checked" : ""} />
        <span></span>
      </label>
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
        showToast(String(err));
      } finally {
        input.disabled = false;
      }
    });
    list.appendChild(row);
  }
}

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

function renderSettings() {
  const cfg = overview.config;
  document.getElementById("cfg-memory-root").value = cfg.memory_root || "";
  document.getElementById("cfg-llm-url").value = cfg.llm.base_url || "";
  document.getElementById("cfg-llm-model").value = cfg.llm.model || "";
  document.getElementById("cfg-llm-key").value = cfg.llm.api_key || "";
  document.getElementById("cfg-ignore-sub").checked = cfg.role_policy.ignore_subprocesses;
  document.getElementById("cfg-worker-read").checked = cfg.role_policy.worker_read_rules;
  applyAppearance(localStorage.getItem("tbrain-appearance") || "system");
}

// Nav switching
document.querySelectorAll(".nav-item").forEach((btn) => {
  btn.addEventListener("click", () => switchTab(btn.dataset.tab));
});

// Appearance
document.querySelectorAll("#appearance-group button").forEach((b) => {
  b.addEventListener("click", () => applyAppearance(b.dataset.appearance));
});

// Project Dialog
const projDialog = document.getElementById("project-dialog");
const openAddProj = () => {
  document.getElementById("new-proj-name").value = "";
  document.getElementById("new-proj-path").value = "";
  projDialog.showModal();
};
document.getElementById("btn-open-add-project").addEventListener("click", openAddProj);
document.getElementById("btn-empty-add").addEventListener("click", openAddProj);
document.getElementById("btn-cancel-project").addEventListener("click", () => projDialog.close());

document.getElementById("btn-pick-proj-path").addEventListener("click", async () => {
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
});

document.getElementById("project-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const name = document.getElementById("new-proj-name").value.trim();
  const path = document.getElementById("new-proj-path").value.trim();
  if (!name || !path) return;
  await invoke("add_project", { name, path });
  projDialog.close();
  showToast(`已添加 ${name}`);
  await refreshAll();
});

// Toolbar actions
document.getElementById("btn-refresh-projects").addEventListener("click", refreshAll);
document.getElementById("btn-refresh-hooks").addEventListener("click", refreshOverviewOnly);
document.getElementById("btn-disconnect-all").addEventListener("click", async () => {
  await invoke("disconnect_all_hosts");
  showToast("已断开全部 Agent");
  await refreshOverviewOnly();
});

document.getElementById("btn-start-dream").addEventListener("click", async () => {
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
    appendDreamLog(String(err), true);
    showToast(String(err));
  }
});

document.getElementById("btn-cancel-dream").addEventListener("click", async () => {
  await invoke("cancel_dream");
  appendDreamLog("已请求中止...");
});

document.getElementById("btn-sync-schedule").addEventListener("click", async () => {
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
    showToast(String(err));
  }
});

document.getElementById("btn-pick-root").addEventListener("click", async () => {
  const cur = document.getElementById("cfg-memory-root").value.trim() || null;
  const chosen = await invoke("pick_folder", { initial: cur });
  if (chosen) {
    document.getElementById("cfg-memory-root").value = chosen;
  }
});

document.getElementById("btn-open-root").addEventListener("click", () => {
  if (overview) invoke("open_path", { path: overview.config.memory_root });
});

async function saveAllSettings(silentMsg = "已保存") {
  const next = structuredClone(overview.config);
  next.memory_root = document.getElementById("cfg-memory-root").value.trim() || "D:\\TbrainMemory";
  next.llm.base_url = document.getElementById("cfg-llm-url").value.trim();
  next.llm.model = document.getElementById("cfg-llm-model").value.trim();
  next.llm.api_key = document.getElementById("cfg-llm-key").value;
  next.role_policy.ignore_subprocesses = document.getElementById("cfg-ignore-sub").checked;
  next.role_policy.worker_read_rules = document.getElementById("cfg-worker-read").checked;
  await invoke("save_settings", { newConfig: next });
  showToast(silentMsg);
  await refreshOverviewOnly();
}

document.getElementById("btn-save-settings").addEventListener("click", () => saveAllSettings("配置已保存"));
document.getElementById("cfg-ignore-sub").addEventListener("change", () => saveAllSettings("已更新角色隔离"));
document.getElementById("cfg-worker-read").addEventListener("change", () => saveAllSettings("已更新角色隔离"));

document.getElementById("btn-test-llm").addEventListener("click", async () => {
  try {
    const msg = await invoke("test_llm");
    showToast(msg);
  } catch (err) {
    showToast(String(err));
  }
});

// Live Dreaming stream
listen("dream-progress", (event) => {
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
  setDreamRunning(false);
  const reports = event.payload || [];
  renderDreamReports(reports);
  showToast(`整理完成 (${reports.length} 项目)`);
  refreshAll();
});

async function bootstrap() {
  try {
    await refreshOverviewOnly();
    renderProjects();
  } catch {
    // still reveal window on error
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
  await loadAllProjectViews();
  renderProjects();
  refreshSchedule();
}

bootstrap();
