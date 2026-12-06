const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

let overview = null;
let currentMemoryView = null;

function showToast(msg) {
  const el = document.getElementById("toast");
  el.textContent = msg;
  el.classList.remove("hidden");
  clearTimeout(window.__toastTimer);
  window.__toastTimer = setTimeout(() => el.classList.add("hidden"), 3200);
}

function appendDreamLog(msg, isErr = false) {
  const box = document.getElementById("dream-log-box");
  if (box.querySelector(".log-empty")) box.innerHTML = "";
  const line = document.createElement("div");
  line.className = "log-line" + (isErr ? " err" : "");
  const time = new Date().toLocaleTimeString();
  line.textContent = `[${time}] ${msg}`;
  box.appendChild(line);
  box.scrollTop = box.scrollHeight;
}

function setDreamRunning(running) {
  document.getElementById("btn-start-dream").classList.toggle("hidden", running);
  document.getElementById("btn-cancel-dream").classList.toggle("hidden", !running);
}

async function refreshAll() {
  overview = await invoke("get_overview");
  document.getElementById("sidebar-memory-root").textContent = overview.config.memory_root;
  setDreamRunning(overview.dream_running);
  renderHosts();
  renderProjectsAndSettings();
  renderSchedule();
  await refreshMemoryTab();
}

function renderHosts() {
  const grid = document.getElementById("host-grid");
  grid.innerHTML = "";
  for (const h of overview.hosts) {
    const card = document.createElement("div");
    card.className = "host-card";
    card.innerHTML = `
      <div class="host-top">
        <div>
          <div class="host-name">${h.display_name}</div>
        </div>
        <span class="pill ${h.connected ? "pill-ok" : ""}">${h.connected ? "已接通" : "已断开"}</span>
      </div>
      <div class="host-detail">${h.detail}</div>
      <div class="host-hint">${h.reload_hint}</div>
      <div class="form-row">
        <button class="btn ${h.connected ? "btn-danger-outline" : "btn-primary"} btn-sm" data-host="${h.host}" data-connect="${!h.connected}">
          ${h.connected ? "清爽断开 Hook" : "一键接通 Hook"}
        </button>
      </div>
    `;
    card.querySelector("button").addEventListener("click", async (e) => {
      const btn = e.currentTarget;
      btn.disabled = true;
      try {
        const res = await invoke("toggle_host", {
          host: btn.dataset.host,
          connect: btn.dataset.connect === "true",
        });
        showToast(`${res.detail}（${res.reload_hint}）`);
        await refreshAll();
      } catch (err) {
        showToast(`操作失败: ${err}`);
      } finally {
        btn.disabled = false;
      }
    });
    grid.appendChild(card);
  }
}

function renderSchedule() {
  const s = overview.config.dream_schedule;
  document.getElementById("sched-enabled").checked = s.enabled;
  document.getElementById("sched-time").value = s.time || "23:30";
  document.getElementById("sched-boot").checked = s.run_on_boot;
  const pill = document.getElementById("schedule-status-pill");
  pill.textContent = overview.schedule.detail;
  pill.className = "pill " + (overview.schedule.nightly_registered ? "pill-ok" : "");
}

function renderProjectsAndSettings() {
  const cfg = overview.config;
  document.getElementById("cfg-memory-root").value = cfg.memory_root || "";
  document.getElementById("cfg-llm-url").value = cfg.llm.base_url || "";
  document.getElementById("cfg-llm-model").value = cfg.llm.model || "";
  document.getElementById("cfg-llm-key").value = cfg.llm.api_key || "";
  document.getElementById("cfg-ignore-sub").checked = cfg.role_policy.ignore_subprocesses;
  document.getElementById("cfg-worker-read").checked = cfg.role_policy.worker_read_rules;

  // Dream project dropdown
  const dreamSel = document.getElementById("dream-project-select");
  const prevDream = dreamSel.value;
  dreamSel.innerHTML = `<option value="">全部项目（${cfg.projects.length}）</option>`;
  for (const p of cfg.projects) {
    dreamSel.innerHTML += `<option value="${p.id}">${p.name}</option>`;
  }
  dreamSel.value = prevDream;

  // Memory project dropdown
  const memSel = document.getElementById("memory-project-select");
  const prevMem = memSel.value;
  memSel.innerHTML = "";
  for (const p of cfg.projects) {
    memSel.innerHTML += `<option value="${p.id}">${p.name}</option>`;
  }
  if (prevMem && cfg.projects.some((p) => p.id === prevMem)) {
    memSel.value = prevMem;
  }

  // Settings project list
  const list = document.getElementById("projects-list");
  list.innerHTML = "";
  if (cfg.projects.length === 0) {
    list.innerHTML = `<div class="host-detail">暂无已绑定项目，请在上方添加。</div>`;
  }
  for (const p of cfg.projects) {
    const row = document.createElement("div");
    row.className = "list-row";
    row.innerHTML = `
      <div class="row-main">
        <div class="row-title">${p.name} <span class="pill">${p.id}</span></div>
        <div class="row-sub">${(p.paths || []).join(" ; ")}</div>
      </div>
      <button class="btn btn-danger-outline btn-sm">移除</button>
    `;
    row.querySelector("button").addEventListener("click", async () => {
      await invoke("remove_project", { idOrName: p.id });
      showToast(`已移除项目 ${p.name}`);
      await refreshAll();
    });
    list.appendChild(row);
  }
}

async function refreshMemoryTab() {
  const projects = overview.config.projects || [];
  const emptyEl = document.getElementById("memory-empty");
  const contentEl = document.getElementById("memory-content");
  if (projects.length === 0) {
    emptyEl.classList.remove("hidden");
    contentEl.classList.add("hidden");
    return;
  }
  emptyEl.classList.add("hidden");
  contentEl.classList.remove("hidden");

  const pid = document.getElementById("memory-project-select").value || projects[0].id;
  currentMemoryView = await invoke("get_project_memory", { projectId: pid });

  // Verify Cockpit & Ratchet
  const v = currentMemoryView.latest_verify;
  const vPill = document.getElementById("verify-status-pill");
  const vMeta = document.getElementById("verify-meta-line");
  const vTamper = document.getElementById("verify-tamper-banner");
  const vList = document.getElementById("verify-items-list");
  const btnApprove = document.getElementById("btn-approve-ratchet");
  const btnOpenArt = document.getElementById("btn-open-artifact");
  vList.innerHTML = "";

  if (!v) {
    vPill.textContent = "尚未验货";
    vPill.className = "pill";
    vMeta.textContent = "点击右上角“一键运行 Verify”执行必跑硬门禁、结构扫描与棘轮校验。";
    vTamper.classList.add("hidden");
    btnApprove.classList.add("hidden");
    btnOpenArt.classList.add("hidden");
  } else {
    vPill.textContent = v.passed ? `PASS · ${v.total_duration_ms}ms` : "FAIL · 门禁未通过";
    vPill.className = "pill " + (v.passed ? "pill-ok" : "pill-err");
    const dirtyTag = v.git.dirty ? "含未提交改动" : "工作区干净";
    vMeta.textContent = `Git: ${v.git.branch} @ ${v.git.head_sha} (${dirtyTag}) | 棘轮: ${v.ratchet_status} | 时间: ${v.timestamp}`;
    btnOpenArt.classList.toggle("hidden", !v.artifact_path);
    btnApprove.classList.toggle("hidden", v.ratchet_status !== "violated");

    if (v.gate_tamper_warning) {
      vTamper.textContent = `⚠️ 本次改动触及了门禁或测试定义（${v.git.touched_gate_files.join("、")}），请人工核对是否放宽了门禁。`;
      vTamper.classList.remove("hidden");
    } else {
      vTamper.classList.add("hidden");
    }

    for (const rv of v.ratchet_violations || []) {
      const row = document.createElement("div");
      row.className = "list-row";
      row.innerHTML = `<div class="row-main"><div class="row-title" style="color:var(--danger)">${rv}</div></div>`;
      vList.appendChild(row);
    }
    for (const c of v.checks || []) {
      const row = document.createElement("div");
      row.className = "list-row";
      row.innerHTML = `
        <div class="row-main">
          <div class="row-title">[行为门禁] ${c.name} <span class="pill ${c.status === "passed" ? "pill-ok" : "pill-err"}">${c.status.toUpperCase()}</span></div>
          <div class="row-sub">${c.command} · ${c.duration_ms} ms</div>
        </div>
      `;
      vList.appendChild(row);
    }
    for (const f of v.fitness || []) {
      const row = document.createElement("div");
      row.className = "list-row";
      row.innerHTML = `
        <div class="row-main">
          <div class="row-title">[结构防长歪] ${f.name} <span class="pill ${f.passed ? "pill-ok" : "pill-err"}">${f.passed ? "PASS" : "FAIL"}</span></div>
          <div class="row-sub">命中 ${f.occurrences} 处（上限 ${f.limit}）${f.fix_hint ? " · " + f.fix_hint : ""}</div>
        </div>
      `;
      vList.appendChild(row);
    }
  }

  // Hardening suggestions
  const hSec = document.getElementById("hardening-section");
  const hList = document.getElementById("hardening-list");
  const suggestions = (currentMemoryView.effective && currentMemoryView.effective.hardening_suggestions) || [];
  document.getElementById("hardening-count-pill").textContent = `${suggestions.length} 条`;
  hList.innerHTML = "";
  if (suggestions.length === 0) {
    hSec.classList.add("hidden");
  } else {
    hSec.classList.remove("hidden");
    for (const s of suggestions) {
      const row = document.createElement("div");
      row.className = "list-row";
      row.innerHTML = `
        <div class="row-main">
          <div class="row-title">规则 ${s.rule_id} → 建议升级为 [${s.suggested_kind}]</div>
          <div class="row-sub">${s.symptom}</div>
        </div>
      `;
      hList.appendChild(row);
    }
  }

  // Pending changes
  const pSec = document.getElementById("pending-section");
  const pList = document.getElementById("pending-list");
  document.getElementById("pending-count-pill").textContent = `${currentMemoryView.pending.length} 条`;
  pList.innerHTML = "";
  if (currentMemoryView.pending.length === 0) {
    pSec.classList.add("hidden");
  } else {
    pSec.classList.remove("hidden");
    for (const p of currentMemoryView.pending) {
      const row = document.createElement("div");
      row.className = "list-row";
      row.innerHTML = `
        <div class="row-main">
          <div class="row-title">[${p.kind.toUpperCase()}] 第 ${p.round} 轮 (${p.block_id}) ${p.note ? "· " + p.note : ""}</div>
          <div class="row-sub">时间: ${p.user_timestamp} | 出处: ${p.session_rel_path}</div>
        </div>
        <button class="btn btn-ghost btn-sm">打开原话</button>
      `;
      row.querySelector("button").addEventListener("click", () => {
        invoke("open_path", { path: `${currentMemoryView.memory_dir}\\${p.session_rel_path.replaceAll("/", "\\")}` });
      });
      pList.appendChild(row);
    }
  }

  // Long-term rules (L3 / L2 unified)
  const rList = document.getElementById("rules-list");
  const effRules = (currentMemoryView.effective && currentMemoryView.effective.effective_rules) || [];
  document.getElementById("rules-count-pill").textContent = `${effRules.length} 条`;
  rList.innerHTML = "";
  if (effRules.length === 0) {
    rList.innerHTML = `<div class="host-detail">暂无沉淀的长期规则。</div>`;
  } else {
    for (const r of effRules) {
      const isHard = r.level === "L3";
      const row = document.createElement("div");
      row.className = "list-row";
      row.innerHTML = `
        <div class="row-main">
          <div class="row-title"><span class="pill ${isHard ? "pill-ok" : ""}">${r.level} ${isHard ? "硬门禁" : "待加固"}</span> ${r.id} · ${r.text}</div>
          <div class="row-sub">出处: ${r.source_ref}${r.linked_check ? " | 关联门禁: " + r.linked_check : ""}</div>
        </div>
      `;
      rList.appendChild(row);
    }
  }

  // Sessions
  const sList = document.getElementById("sessions-list");
  document.getElementById("sessions-count-pill").textContent = `${currentMemoryView.sessions.length} 场`;
  sList.innerHTML = "";
  if (currentMemoryView.sessions.length === 0) {
    sList.innerHTML = `<div class="host-detail">暂无会话记录。</div>`;
  } else {
    for (const s of currentMemoryView.sessions) {
      const row = document.createElement("div");
      row.className = "list-row";
      row.innerHTML = `
        <div class="row-main">
          <div class="row-title">${s.date} · [${s.host}] ${s.title}</div>
          <div class="row-sub">${s.raw_rel_path}</div>
        </div>
        <div class="header-actions">
          ${s.pruned_rel_path ? `<button class="btn btn-ghost btn-sm" data-open="${s.pruned_rel_path}">精简版</button>` : ""}
          <button class="btn btn-ghost btn-sm" data-open="${s.raw_rel_path}">原话</button>
        </div>
      `;
      row.querySelectorAll("button[data-open]").forEach((btn) => {
        btn.addEventListener("click", () => {
          invoke("open_path", { path: `${currentMemoryView.memory_dir}\\${btn.dataset.open.replaceAll("/", "\\")}` });
        });
      });
      sList.appendChild(row);
    }
  }
}

// Navigation
document.querySelectorAll(".nav-item").forEach((btn) => {
  btn.addEventListener("click", () => {
    document.querySelectorAll(".nav-item").forEach((b) => b.classList.remove("active"));
    document.querySelectorAll(".panel").forEach((p) => p.classList.remove("active"));
    btn.classList.add("active");
    document.getElementById(`tab-${btn.dataset.tab}`).classList.add("active");
    if (btn.dataset.tab === "memory") refreshMemoryTab();
  });
});

// Event bindings
document.getElementById("btn-refresh-hooks").addEventListener("click", refreshAll);
document.getElementById("btn-open-root").addEventListener("click", () => {
  if (overview) invoke("open_path", { path: overview.config.memory_root });
});
document.getElementById("btn-disconnect-all").addEventListener("click", async () => {
  await invoke("disconnect_all_hosts");
  showToast("已清爽断开全部五端 Hook");
  await refreshAll();
});

document.getElementById("btn-start-dream").addEventListener("click", async () => {
  const pid = document.getElementById("dream-project-select").value || null;
  const force = document.getElementById("dream-force").checked;
  document.getElementById("dream-log-box").innerHTML = "";
  document.getElementById("dream-progress-fill").style.width = "5%";
  document.getElementById("dream-percent").textContent = "5%";
  document.getElementById("dream-stage-text").textContent = "正在启动内置 Dreaming 微代理...";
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
  appendDreamLog("已发送中止信号，等待当前步收尾...");
});

document.getElementById("btn-sync-schedule").addEventListener("click", async () => {
  try {
    const res = await invoke("sync_schedule", {
      enabled: document.getElementById("sched-enabled").checked,
      time: document.getElementById("sched-time").value || "23:30",
      runOnBoot: document.getElementById("sched-boot").checked,
    });
    showToast(res.detail);
    await refreshAll();
  } catch (err) {
    showToast(`同步定时任务失败: ${err}`);
  }
});

document.getElementById("memory-project-select").addEventListener("change", refreshMemoryTab);
document.getElementById("btn-run-verify").addEventListener("click", async (e) => {
  if (!currentMemoryView) return;
  const btn = e.currentTarget;
  btn.disabled = true;
  btn.textContent = "验货运行中...";
  try {
    const res = await invoke("run_project_verify", { projectId: currentMemoryView.project.id });
    showToast(res.passed ? `验货全绿（${res.total_duration_ms}ms，棘轮：${res.ratchet_status}）` : "验货未通过，请查看下方红灯项");
    await refreshMemoryTab();
  } catch (err) {
    showToast(`验货失败: ${err}`);
  } finally {
    btn.disabled = false;
    btn.textContent = "一键运行 Verify";
  }
});
document.getElementById("btn-approve-ratchet").addEventListener("click", async () => {
  if (!currentMemoryView) return;
  await invoke("approve_project_ratchet", { projectId: currentMemoryView.project.id });
  showToast("已批准本次门禁变更并重置棘轮地板");
  await refreshMemoryTab();
});
document.getElementById("btn-open-artifact").addEventListener("click", () => {
  if (currentMemoryView?.latest_verify?.artifact_path) {
    invoke("open_path", { path: currentMemoryView.latest_verify.artifact_path });
  }
});
document.getElementById("btn-open-index").addEventListener("click", () => {
  if (currentMemoryView) invoke("open_path", { path: currentMemoryView.index_path });
});
document.getElementById("btn-open-proj-dir").addEventListener("click", () => {
  if (currentMemoryView) invoke("open_path", { path: currentMemoryView.memory_dir });
});

document.getElementById("btn-add-project").addEventListener("click", async () => {
  const name = document.getElementById("new-proj-name").value.trim();
  const path = document.getElementById("new-proj-path").value.trim();
  if (!name || !path) return showToast("请填写项目名称和根目录路径");
  await invoke("add_project", { name, path });
  document.getElementById("new-proj-name").value = "";
  document.getElementById("new-proj-path").value = "";
  showToast(`已添加项目 ${name}`);
  await refreshAll();
});

document.getElementById("btn-save-settings").addEventListener("click", async () => {
  const next = structuredClone(overview.config);
  next.memory_root = document.getElementById("cfg-memory-root").value.trim() || "D:\\TbrainMemory";
  next.llm.base_url = document.getElementById("cfg-llm-url").value.trim();
  next.llm.model = document.getElementById("cfg-llm-model").value.trim();
  next.llm.api_key = document.getElementById("cfg-llm-key").value;
  next.role_policy.ignore_subprocesses = document.getElementById("cfg-ignore-sub").checked;
  next.role_policy.worker_read_rules = document.getElementById("cfg-worker-read").checked;
  await invoke("save_settings", { newConfig: next });
  showToast("配置已保存");
  await refreshAll();
});

document.getElementById("btn-test-llm").addEventListener("click", async () => {
  try {
    const msg = await invoke("test_llm");
    showToast(msg);
  } catch (err) {
    showToast(`连接失败: ${err}`);
  }
});

// Live Dreaming progress stream from Rust backend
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
  showToast(`Dreaming 整理完成（共 ${reports.length} 个项目）`);
  refreshAll();
});

refreshAll();
