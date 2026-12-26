(() => {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  const { getCurrentWindow } = window.__TAURI__.window;

  const HISTORY_KEY = "harkdive_overlay_history_v1";
  const PREFS_KEY = "harkdive_overlay_prefs_v1";
  const MAX_HISTORY = 30;

  const shell = document.getElementById("shell");
  const expandedView = document.getElementById("expanded-view");
  const compactView = document.getElementById("compact-view");
  const statusDot = document.getElementById("status-dot");
  const daemonBadge = document.getElementById("daemon-badge");
  const taskInput = document.getElementById("task-input");
  const attachmentsBar = document.getElementById("attachments-bar");
  const appInput = document.getElementById("app-input");
  const runningAppsList = document.getElementById("running-apps-list");
  const modeFastBtn = document.getElementById("mode-fast");
  const modeHumanBtn = document.getElementById("mode-human");
  const providerSelect = document.getElementById("provider-select");
  const effortSelect = document.getElementById("effort-select");
  const sendBtn = document.getElementById("send-btn");
  const historyBtn = document.getElementById("history-btn");
  const historyPanel = document.getElementById("history-panel");
  const clearHistoryBtn = document.getElementById("clear-history-btn");
  const historyList = document.getElementById("history-list");
  const settingsBtn = document.getElementById("settings-btn");
  const settingsPanel = document.getElementById("settings-panel");
  const permAx = document.getElementById("perm-ax");
  const permSr = document.getElementById("perm-sr");
  const warmAgy = document.getElementById("warm-agy");
  const warmCodex = document.getElementById("warm-codex");
  const autostartCheckbox = document.getElementById("autostart-checkbox");
  const openConfigBtn = document.getElementById("open-config-btn");
  const openTracesBtn = document.getElementById("open-traces-btn");
  const restartDaemonBtn = document.getElementById("restart-daemon-btn");
  const settingsMsg = document.getElementById("settings-msg");
  const hideBtn = document.getElementById("hide-btn");
  const resultPanel = document.getElementById("result-panel");
  const resultMeta = document.getElementById("result-meta");
  const resultBody = document.getElementById("result-body");
  const refillBtn = document.getElementById("refill-btn");
  const traceBtn = document.getElementById("trace-btn");
  const toggleStepsBtn = document.getElementById("toggle-steps-btn");
  const stepsTimeline = document.getElementById("steps-timeline");
  const copyBtn = document.getElementById("copy-btn");
  const closeResultBtn = document.getElementById("close-result-btn");
  const compactText = document.getElementById("compact-text");
  const compactTimer = document.getElementById("compact-timer");
  const stopBtn = document.getElementById("stop-btn");

  let isComposing = false;
  let prefs = loadPrefs();
  let humanMode = Boolean(prefs.humanMode);
  let preferredModelId =
    typeof prefs.modelSelectionId === "string"
      ? prefs.modelSelectionId
      : typeof prefs.provider === "string"
      ? prefs.provider
      : "";
  let preferredEffort = typeof prefs.effort === "string" ? prefs.effort : "";
  const modelCatalogMap = new Map();
  let isBusy = false;
  let isCompact = false;
  let localRunActive = false;
  let runStartedAt = 0;
  let timerHandle = null;
  let pollHandle = null;
  let lastAnswerText = "";
  let lastSubmittedTask = "";
  let lastTraceDir = "";
  let currentActiveTokens = 0;
  let attachedItems = [];
  let history = loadHistory();
  let historyIndex = -1;

  function loadPrefs() {
    try {
      const raw = localStorage.getItem(PREFS_KEY);
      const parsed = raw ? JSON.parse(raw) : {};
      return parsed && typeof parsed === "object" ? parsed : {};
    } catch {
      return {};
    }
  }

  function savePrefs() {
    try {
      localStorage.setItem(
        PREFS_KEY,
        JSON.stringify({
          humanMode,
          modelSelectionId: preferredModelId,
          effort: preferredEffort
        })
      );
    } catch {
      // 忽略存储异常
    }
  }

  function applyModeButtons() {
    if (humanMode) {
      modeHumanBtn.classList.add("active");
      modeFastBtn.classList.remove("active");
    } else {
      modeFastBtn.classList.add("active");
      modeHumanBtn.classList.remove("active");
    }
  }

  function loadHistory() {
    try {
      const raw = localStorage.getItem(HISTORY_KEY);
      const parsed = raw ? JSON.parse(raw) : [];
      return Array.isArray(parsed) ? parsed.slice(0, MAX_HISTORY) : [];
    } catch {
      return [];
    }
  }

  function saveHistory() {
    try {
      localStorage.setItem(HISTORY_KEY, JSON.stringify(history));
    } catch {
      // 忽略存储异常
    }
  }

  function renderHistoryPanel() {
    if (!historyList) return;
    while (historyList.firstChild) {
      historyList.removeChild(historyList.firstChild);
    }
    const items = history.slice(0, 8);
    if (items.length === 0) {
      const empty = document.createElement("div");
      empty.className = "history-empty";
      empty.textContent = "暂无历史指令";
      historyList.appendChild(empty);
      return;
    }

    for (let i = 0; i < items.length; i++) {
      const text = items[i];
      const row = document.createElement("div");
      row.className = "history-item";
      row.title = text;

      const label = document.createElement("span");
      label.className = "history-text";
      label.textContent = text;

      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "icon-btn";
      delBtn.title = "删除";
      delBtn.textContent = "×";

      row.addEventListener("click", () => {
        taskInput.value = text;
        lastSubmittedTask = text;
        autoResizeTextarea();
        if (historyPanel) historyPanel.classList.add("hidden");
        syncExpandedHeight(false);
        taskInput.focus();
      });

      delBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        history.splice(i, 1);
        saveHistory();
        renderHistoryPanel();
        syncExpandedHeight(false);
      });

      row.appendChild(label);
      row.appendChild(delBtn);
      historyList.appendChild(row);
    }
  }

  function pushHistory(text) {
    const trimmed = text.trim();
    if (!trimmed) return;
    history = [trimmed, ...history.filter((x) => x !== trimmed)].slice(0, MAX_HISTORY);
    saveHistory();
    historyIndex = -1;
    if (historyPanel && !historyPanel.classList.contains("hidden")) {
      renderHistoryPanel();
    }
  }

  function autoResizeTextarea() {
    taskInput.style.height = "auto";
    const next = Math.min(92, Math.max(36, taskInput.scrollHeight));
    taskInput.style.height = `${next}px`;
    if (!isCompact) {
      syncExpandedHeight();
    }
  }

  async function syncExpandedHeight(reposition = false) {
    if (isCompact) return;
    const contentH = expandedView.offsetHeight + 28;
    const clamped = Math.max(160, Math.min(404, contentH));
    try {
      await invoke("set_overlay_mode", { compact: false, height: clamped, reposition });
    } catch {
      // 忽略窗口调整错误
    }
  }

  function updateCompactTimerText() {
    if (!runStartedAt) {
      compactTimer.textContent = currentActiveTokens > 0
        ? `${formatCompactTokens(currentActiveTokens)} tok · 0.0s`
        : "0.0s";
      return;
    }
    const elapsed = (Date.now() - runStartedAt) / 1000;
    compactTimer.textContent = currentActiveTokens > 0
      ? `${formatCompactTokens(currentActiveTokens)} tok · ${elapsed.toFixed(1)}s`
      : `${elapsed.toFixed(1)}s`;
  }

  function startStopwatch() {
    if (timerHandle) return;
    if (!runStartedAt) runStartedAt = Date.now();
    updateCompactTimerText();
    timerHandle = setInterval(updateCompactTimerText, 100);
  }

  function stopStopwatch() {
    if (timerHandle) {
      clearInterval(timerHandle);
      timerHandle = null;
    }
    runStartedAt = 0;
    currentActiveTokens = 0;
  }

  async function setCompactMode(compact, statusLabel) {
    if (statusLabel) {
      compactText.textContent = statusLabel;
    }
    if (isCompact === compact) return;
    isCompact = compact;

    if (compact) {
      shell.classList.remove("expanded");
      shell.classList.add("compact");
      expandedView.classList.add("hidden");
      compactView.classList.remove("hidden");
      startStopwatch();
      try {
        await invoke("set_overlay_mode", { compact: true, height: null, reposition: true });
      } catch {
        // 忽略窗口调整错误
      }
    } else {
      stopStopwatch();
      shell.classList.remove("compact");
      shell.classList.add("expanded");
      compactView.classList.add("hidden");
      expandedView.classList.remove("hidden");
      await syncExpandedHeight(true);
      setTimeout(() => taskInput.focus(), 40);
    }
  }

  const PROVIDER_LABELS = {
    codex_fast: "Codex 快速",
    codex: "Codex 强力",
    agy_helium: "Gemini Helium",
    agy_neon: "Gemini Neon",
    claude_fast: "Claude 快速",
    claude: "Claude 强力"
  };

  function formatEffortSuffix(model) {
    if (!model) return "";
    const lower = String(model).toLowerCase();
    if (lower.includes("-xhigh")) return "（超高）";
    if (lower.includes("-high")) return "（高）";
    if (lower.includes("-medium")) return "（中）";
    if (lower.includes("-low")) return "（低）";
    return "";
  }

  function formatProviderLabel(p) {
    const base = PROVIDER_LABELS[p.name] || p.name;
    let effortSuffix = "";
    if (p.name === "agy_helium" || p.name === "agy_neon") {
      effortSuffix = formatEffortSuffix(p.model);
    }
    const modelHint = !PROVIDER_LABELS[p.name] && p.model ? ` (${p.model})` : "";
    const suffix = p.available ? "" : " · 未就绪";
    return `${base}${effortSuffix}${modelHint}${suffix}`;
  }

  function updateWarmBadge(el, label, ready, running) {
    if (!el) return;
    el.classList.remove("ok", "miss");
    if (!running) {
      el.textContent = `${label}：未启动`;
      return;
    }
    if (ready) {
      el.classList.add("ok");
      el.textContent = `${label}：已就绪`;
    } else {
      el.textContent = `${label}：启动中`;
    }
  }

  function updateDaemonBadge(st) {
    statusDot.classList.remove("ready", "warming", "offline");
    daemonBadge.classList.remove("ready", "warming");
    if (!st || !st.running) {
      statusDot.classList.add("offline");
      daemonBadge.textContent = "未启动";
      updateWarmBadge(warmAgy, "Gemini Helium", false, false);
      updateWarmBadge(warmCodex, "Codex", false, false);
      return;
    }
    const agyReady = Boolean(st.warm_agy_ready);
    const codexReady = Boolean(st.warm_codex_ready);
    updateWarmBadge(warmAgy, "Gemini Helium", agyReady, true);
    updateWarmBadge(warmCodex, "Codex", codexReady, true);
    if (agyReady || codexReady) {
      statusDot.classList.add("ready");
      daemonBadge.classList.add("ready");
      daemonBadge.textContent = "已就绪";
    } else {
      statusDot.classList.add("warming");
      daemonBadge.classList.add("warming");
      daemonBadge.textContent = "启动中…";
    }
  }

  function formatCompactStatus(st) {
    const step = st && st.current_step ? Number(st.current_step) : 0;
    const thought = st && st.last_thought ? String(st.last_thought).trim() : "";
    const active = st && st.active_task ? String(st.active_task).trim() : "执行中…";
    if (step > 0 && thought) {
      return `第 ${step} 步 · ${thought}`;
    }
    if (step > 0) {
      return `第 ${step} 步 · ${active}`;
    }
    return active || "正在规划…";
  }

  function schedulePoll(ms) {
    if (pollHandle) clearTimeout(pollHandle);
    pollHandle = setTimeout(pollStatus, ms);
  }

  async function pollStatus() {
    let nextMs = 2500;
    try {
      const st = await invoke("get_status");
      updateDaemonBadge(st);
      const daemonBusy = Boolean(st && st.busy);
      isBusy = daemonBusy || localRunActive;

      if (daemonBusy || localRunActive) {
        nextMs = 500;
        const rawTok = st && typeof st.active_tokens === "number" ? st.active_tokens : 0;
        currentActiveTokens = rawTok > 0 ? rawTok : 0;
        await setCompactMode(true, formatCompactStatus(st));
        updateCompactTimerText();
      } else if (isCompact) {
        currentActiveTokens = 0;
        await setCompactMode(false);
      } else {
        currentActiveTokens = 0;
      }
    } catch {
      updateDaemonBadge(null);
    }
    schedulePoll(nextMs);
  }

  function updatePermBadge(el, label, ok) {
    if (!el) return;
    el.classList.remove("ok", "miss");
    el.classList.add(ok ? "ok" : "miss");
    el.textContent = `${label}：${ok ? "已授权" : "未授权"}`;
  }

  function setSettingsMsg(text, isErr = false) {
    if (!settingsMsg) return;
    settingsMsg.textContent = text;
    settingsMsg.className = isErr ? "settings-msg err" : "settings-msg";
  }

  const EFFORT_LABELS = {
    low: "思考：低",
    medium: "思考：中",
    high: "思考：高",
    xhigh: "思考：超高"
  };
  const EFFORT_ORDER = ["low", "medium", "high", "xhigh"];

  function clearSelectChildren(sel) {
    while (sel.firstChild) {
      sel.removeChild(sel.firstChild);
    }
  }

  function syncEffortSelector() {
    if (!effortSelect) return;
    clearSelectChildren(effortSelect);

    const selId = providerSelect.value || "";
    if (!selId) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "默认档位";
      effortSelect.appendChild(opt);
      effortSelect.disabled = true;
      effortSelect.value = "";
      return;
    }

    const item = modelCatalogMap.get(selId);
    const efforts = item && Array.isArray(item.efforts) ? item.efforts : [];
    if (efforts.length === 0) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "固定档位";
      effortSelect.appendChild(opt);
      effortSelect.disabled = true;
      effortSelect.value = "";
      return;
    }

    for (const eff of efforts) {
      const opt = document.createElement("option");
      opt.value = eff;
      opt.textContent = EFFORT_LABELS[eff] || eff;
      effortSelect.appendChild(opt);
    }
    effortSelect.disabled = false;

    if (preferredEffort && efforts.includes(preferredEffort)) {
      effortSelect.value = preferredEffort;
    } else if (preferredEffort) {
      // 若偏好 xhigh 但当前模型最高支持 high，则平滑对齐至最近档位
      const targetIdx = EFFORT_ORDER.indexOf(preferredEffort);
      let best = efforts[0];
      let bestDist = Infinity;
      for (const eff of efforts) {
        const idx = EFFORT_ORDER.indexOf(eff);
        const dist = targetIdx >= 0 && idx >= 0 ? Math.abs(idx - targetIdx) : 99;
        if (dist <= bestDist) {
          bestDist = dist;
          best = eff;
        }
      }
      effortSelect.value = best;
    } else if (item.default_effort && efforts.includes(item.default_effort)) {
      effortSelect.value = item.default_effort;
    } else {
      effortSelect.value = efforts.includes("medium") ? "medium" : efforts[0];
    }
  }

  async function loadProviders() {
    try {
      const [doc, catalog] = await Promise.all([
        invoke("get_doctor").catch(() => null),
        invoke("get_models").catch(() => null)
      ]);

      if (doc) {
        updatePermBadge(permAx, "辅助功能", Boolean(doc.ax_trusted));
        updatePermBadge(permSr, "屏幕录制", Boolean(doc.screen_recording));
        const daemonRunning = Boolean(doc.daemon_running);
        updateWarmBadge(warmAgy, "Gemini Helium", Boolean(doc.warm_agy_ready), daemonRunning);
        updateWarmBadge(warmCodex, "Codex", Boolean(doc.warm_codex_ready), daemonRunning);
      }

      modelCatalogMap.clear();
      clearSelectChildren(providerSelect);

      const groups = catalog && Array.isArray(catalog.groups) ? catalog.groups : [];
      if (groups.length > 0) {
        const defOpt = document.createElement("option");
        defOpt.value = "";
        defOpt.textContent = (catalog && catalog.default_label) || "自动（推荐）";
        providerSelect.appendChild(defOpt);

        for (const g of groups) {
          if (!g || !Array.isArray(g.items) || g.items.length === 0) continue;
          const optgroup = document.createElement("optgroup");
          optgroup.label = String(g.group || "模型");
          for (const item of g.items) {
            if (!item || !item.id) continue;
            modelCatalogMap.set(item.id, item);
            const opt = document.createElement("option");
            opt.value = item.id;
            const suffix = item.available ? "" : " · 未就绪";
            opt.textContent = `${item.label || item.id}${suffix}`;
            optgroup.appendChild(opt);
          }
          providerSelect.appendChild(optgroup);
        }
      } else {
        // 兼容旧 daemon：回退到 doctor.providers
        const defOpt = document.createElement("option");
        defOpt.value = "";
        defOpt.textContent = "自动（推荐）";
        providerSelect.appendChild(defOpt);

        const list = Array.isArray(doc && doc.providers) ? doc.providers : [];
        for (const p of list) {
          if (!p || !p.name) continue;
          modelCatalogMap.set(p.name, {
            id: p.name,
            label: formatProviderLabel(p),
            provider: p.name,
            model: null,
            efforts: [],
            default_effort: null,
            available: Boolean(p.available)
          });
          const opt = document.createElement("option");
          opt.value = p.name;
          opt.textContent = formatProviderLabel(p);
          providerSelect.appendChild(opt);
        }
      }

      if (preferredModelId && modelCatalogMap.has(preferredModelId)) {
        providerSelect.value = preferredModelId;
      } else {
        providerSelect.value = "";
      }
      syncEffortSelector();
    } catch {
      // 保留默认选项
    }
  }

  async function loadRunningApps() {
    try {
      const report = await invoke("list_running_apps");
      const apps = Array.isArray(report && report.apps) ? report.apps : [];
      runningAppsList.replaceChildren();
      for (const name of apps) {
        if (!name) continue;
        const opt = document.createElement("option");
        opt.value = name;
        runningAppsList.appendChild(opt);
      }
    } catch {
      // 忽略异常
    }
  }

  async function loadAutostart() {
    try {
      const enabled = await invoke("get_autostart");
      autostartCheckbox.checked = Boolean(enabled);
    } catch {
      autostartCheckbox.checked = false;
    }
  }

  function formatCompactTokens(n) {
    if (typeof n !== "number" || !Number.isFinite(n) || n <= 0) return "";
    if (n < 1000) return `${n}`;
    return `${(n / 1000).toFixed(1)}k`;
  }

  function formatUsageTooltip(u) {
    if (!u || typeof u !== "object") return "";
    const total = Number(u.total_tokens || 0);
    const input = Number(u.input_tokens || 0);
    const output = Number(u.output_tokens || 0);
    const thought = Number(u.reasoning_tokens || 0);
    const cached = Number(u.cached_tokens || 0);
    return `Token 明细：总计 ${total}（输入 ${input}，输出 ${output}，思考 ${thought}，缓存命中 ${cached}）`;
  }

  function renderStepsTimeline(steps) {
    if (!stepsTimeline || !toggleStepsBtn) return;
    while (stepsTimeline.firstChild) {
      stepsTimeline.removeChild(stepsTimeline.firstChild);
    }
    stepsTimeline.classList.add("hidden");

    if (!Array.isArray(steps) || steps.length === 0) {
      toggleStepsBtn.classList.add("hidden");
      toggleStepsBtn.textContent = "步骤";
      return;
    }

    toggleStepsBtn.textContent = `步骤 (${steps.length})`;
    toggleStepsBtn.classList.remove("hidden");

    for (let i = 0; i < steps.length; i++) {
      const s = steps[i] || {};
      const item = document.createElement("div");
      item.className = "step-item";

      const head = document.createElement("div");
      head.className = "step-head";
      const stepNum = typeof s.step === "number" ? s.step : i + 1;
      const elapsedSec =
        typeof s.elapsed_ms === "number" ? (s.elapsed_ms / 1000).toFixed(1) : "0.0";
      if (s.usage && Number(s.usage.total_tokens) > 0) {
        const tokText = formatCompactTokens(Number(s.usage.total_tokens));
        head.textContent = `第 ${stepNum} 步 · ${elapsedSec}s · ${tokText} tok`;
        head.title = formatUsageTooltip(s.usage);
      } else {
        head.textContent = `第 ${stepNum} 步 · ${elapsedSec}s`;
      }

      const thought = document.createElement("div");
      thought.className = "step-thought";
      const rawThought = s.thought ? String(s.thought).trim() : "";
      const errText = s.error ? String(s.error).trim() : "";
      thought.textContent = errText
        ? `${rawThought ? `${rawThought}\n` : ""}异常：${errText}`
        : rawThought || "（无摘要）";

      item.appendChild(head);
      item.appendChild(thought);
      stepsTimeline.appendChild(item);
    }
  }

  function showResult(ok, meta, body, steps = [], metaTitle = "", traceDir = "") {
    lastAnswerText = body || "";
    lastTraceDir = traceDir || "";
    resultMeta.textContent = meta;
    resultMeta.title = metaTitle || "";
    resultMeta.className = `result-meta ${ok ? "ok" : "err"}`;
    resultBody.textContent = body || "";
    if (traceBtn) {
      traceBtn.classList.toggle("hidden", !lastTraceDir);
    }
    renderStepsTimeline(steps);
    resultPanel.classList.remove("hidden");
    syncExpandedHeight(false);
  }

  const MAX_ATTACHMENTS = 8;

  function addAttachmentItems(items) {
    if (!Array.isArray(items) || items.length === 0) return;
    let added = false;
    for (const raw of items) {
      if (attachedItems.length >= MAX_ATTACHMENTS) break;
      if (!raw || !raw.path) continue;
      const path = String(raw.path);
      if (attachedItems.some((x) => x.path === path)) continue;
      const kind = raw.kind === "image" ? "image" : "file";
      const name = raw.name ? String(raw.name) : path.split(/[\\/]/).pop() || path;
      attachedItems.push({ path, name, kind });
      added = true;
    }
    if (added) {
      renderAttachmentsBar();
      syncExpandedHeight(false);
    }
  }

  function renderAttachmentsBar() {
    if (!attachmentsBar) return;
    while (attachmentsBar.firstChild) {
      attachmentsBar.removeChild(attachmentsBar.firstChild);
    }
    if (attachedItems.length === 0) {
      attachmentsBar.classList.add("hidden");
      return;
    }
    attachmentsBar.classList.remove("hidden");
    for (let i = 0; i < attachedItems.length; i++) {
      const item = attachedItems[i];
      const chip = document.createElement("span");
      chip.className = "attach-chip";
      chip.title = item.path;

      const label = document.createElement("span");
      label.className = "attach-name";
      const icon = item.kind === "image" ? "🖼" : "📄";
      label.textContent = `${icon} ${item.name}`;

      const rmBtn = document.createElement("button");
      rmBtn.type = "button";
      rmBtn.className = "attach-remove";
      rmBtn.title = "移除";
      rmBtn.textContent = "×";
      rmBtn.addEventListener("click", () => {
        attachedItems.splice(i, 1);
        renderAttachmentsBar();
        syncExpandedHeight(false);
      });

      chip.appendChild(label);
      chip.appendChild(rmBtn);
      attachmentsBar.appendChild(chip);
    }
  }

  async function submitTask() {
    const task = taskInput.value.trim();
    if ((!task && attachedItems.length === 0) || localRunActive) return;

    const app = appInput.value.trim() || null;
    const selId = providerSelect.value || "";
    const selectedItem = selId ? modelCatalogMap.get(selId) : null;

    if (selectedItem && selectedItem.available === false) {
      const label = selectedItem.label || selectedItem.id || selId;
      showResult(
        false,
        "模型未就绪",
        `所选模型「${label}」当前未就绪（请先在终端登录对应账号或配置 API Key，或切换为 Antigravity / Codex 模型）`,
        []
      );
      return;
    }

    const displayTask = task || "请查看附带的文件/图片";
    const imagePaths = attachedItems.filter((x) => x.kind === "image").map((x) => x.path);
    const filePaths = attachedItems.filter((x) => x.kind !== "image").map((x) => x.path);
    const sections = [displayTask];
    if (imagePaths.length > 0) {
      sections.push(
        `[用户附带本地图片路径（可直接读取或用 write_clipboard_image 发送）]:\n${imagePaths.join("\n")}`
      );
    }
    if (filePaths.length > 0) {
      sections.push(
        `[用户附带本地文件路径（可直接读取或用 write_clipboard_files 一键贴入聊天框发送）]:\n${filePaths.join("\n")}`
      );
    }
    const effectiveTask = sections.join("\n\n");

    lastSubmittedTask = displayTask;
    if (task) pushHistory(task);
    if (historyPanel) historyPanel.classList.add("hidden");
    const provider = selectedItem ? selectedItem.provider || null : selId || null;
    const model = selectedItem && selectedItem.model ? selectedItem.model : null;
    const effort =
      effortSelect && !effortSelect.disabled && effortSelect.value
        ? effortSelect.value
        : null;

    localRunActive = true;
    isBusy = true;
    sendBtn.disabled = true;
    currentActiveTokens = 0;
    runStartedAt = Date.now();
    await setCompactMode(true, `启动中 · ${displayTask}`);
    schedulePoll(500);

    try {
      const res = await invoke("run_task", {
        task: effectiveTask,
        app,
        provider,
        model,
        effort,
        human: humanMode,
        dryRun: false
      });

      const ok = res && (res.status === "done" || res.status === "dry_run" || res.exit_code === 0);
      const steps = res && typeof res.steps_taken === "number" ? res.steps_taken : 0;
      const elapsedSec =
        res && typeof res.total_elapsed_ms === "number"
          ? (res.total_elapsed_ms / 1000).toFixed(1)
          : "0.0";
      let modelLabel = "";
      if (res && Array.isArray(res.steps) && res.steps.length > 0) {
        for (let i = res.steps.length - 1; i >= 0; i--) {
          const m = res.steps[i] && res.steps[i].model ? String(res.steps[i].model).trim() : "";
          if (m) {
            modelLabel = m;
            break;
          }
        }
      }
      const modelSuffix = modelLabel ? ` · ${modelLabel}` : "";
      let tokSuffix = "";
      let metaTitle = "";
      if (res && res.total_usage && Number(res.total_usage.total_tokens) > 0) {
        const tokText = formatCompactTokens(Number(res.total_usage.total_tokens));
        const cachedNum = Number(res.total_usage.cached_tokens || 0);
        tokSuffix =
          cachedNum > 0
            ? ` · ${tokText} tok (缓存 ${formatCompactTokens(cachedNum)})`
            : ` · ${tokText} tok`;
        metaTitle = formatUsageTooltip(res.total_usage);
      }
      const meta = ok
        ? `已完成 · ${steps} 步 · ${elapsedSec}s${modelSuffix}${tokSuffix}`
        : `未完成 (${(res && res.status) || "error"}) · ${steps} 步 · ${elapsedSec}s${modelSuffix}${tokSuffix}`;
      const body = ok
        ? (res && res.answer) || "任务已完成"
        : (res && (res.error || res.answer)) || "任务未完成";

      if (ok) {
        taskInput.value = "";
        attachedItems = [];
        renderAttachmentsBar();
        autoResizeTextarea();
      }
      localRunActive = false;
      isBusy = false;
      currentActiveTokens = 0;
      sendBtn.disabled = false;
      await setCompactMode(false);
      const traceDir = res && typeof res.trace_dir === "string" ? res.trace_dir : "";
      showResult(
        ok,
        meta,
        body,
        res && Array.isArray(res.steps) ? res.steps : [],
        metaTitle,
        traceDir
      );
    } catch (err) {
      localRunActive = false;
      isBusy = false;
      currentActiveTokens = 0;
      sendBtn.disabled = false;
      await setCompactMode(false);
      showResult(false, "调用失败", String(err), [], "", "");
    } finally {
      schedulePoll(2500);
    }
  }

  async function triggerCancel() {
    compactText.textContent = "正在停止…";
    try {
      await invoke("cancel_task");
    } catch {
      // 忽略异常
    }
  }

  async function hideOverlay() {
    try {
      await getCurrentWindow().hide();
    } catch {
      // 忽略异常
    }
  }

  // 中文输入法（IME）选词保护
  taskInput.addEventListener("compositionstart", () => {
    isComposing = true;
  });
  taskInput.addEventListener("compositionend", () => {
    isComposing = false;
  });

  taskInput.addEventListener("input", autoResizeTextarea);

  taskInput.addEventListener("paste", async (e) => {
    const cd = e.clipboardData;
    if (!cd) return;
    const types = cd.types ? Array.from(cd.types) : [];
    const hasPlainText = types.includes("text/plain") && Boolean(cd.getData("text/plain"));
    const hasFilesFlag = types.includes("Files");
    const imgFiles = [];
    if (cd.items) {
      for (let i = 0; i < cd.items.length; i++) {
        const it = cd.items[i];
        if (it && it.kind === "file" && it.type && it.type.startsWith("image/")) {
          const blob = it.getAsFile();
          if (blob) imgFiles.push(blob);
        }
      }
    }

    // 纯文本粘贴（且不含 Files 标记 / 图片对象）完全走原生秒贴
    if (hasPlainText && !hasFilesFlag && imgFiles.length === 0) {
      return;
    }

    // 优先探测系统剪贴板真实本地文件路径（Finder 复制的 xlsx/pdf/原图 png 均直取原路径）
    if (hasFilesFlag || !hasPlainText) {
      e.preventDefault();
      try {
        const pbFiles = await invoke("read_pasteboard_files");
        if (Array.isArray(pbFiles) && pbFiles.length > 0) {
          addAttachmentItems(pbFiles);
          return;
        }
      } catch {
        // 忽略读取异常，继续尝试内存图片回退
      }
    }

    if (imgFiles.length === 0) return;
    for (const blob of imgFiles) {
      if (attachedItems.length >= MAX_ATTACHMENTS) break;
      const reader = new FileReader();
      reader.onload = async () => {
        if (typeof reader.result !== "string") return;
        try {
          const savedPath = await invoke("save_pasted_image", {
            base64Data: reader.result
          });
          if (savedPath) {
            const nextIdx = attachedItems.filter((x) => x.kind === "image").length + 1;
            addAttachmentItems([
              {
                path: String(savedPath),
                name: `粘贴图片 ${nextIdx}`,
                kind: "image"
              }
            ]);
          }
        } catch (err) {
          setSettingsMsg(String(err), true);
        }
      };
      reader.readAsDataURL(blob);
    }
  });

  // 阻止 WebView 将拖入文件直接导航打开，并在 Tauri v2 下接收原生拖放路径
  window.addEventListener("dragover", (e) => {
    e.preventDefault();
  });
  window.addEventListener("drop", (e) => {
    e.preventDefault();
  });

  try {
    const win = getCurrentWindow();
    if (win && typeof win.onDragDropEvent === "function") {
      win.onDragDropEvent(async (event) => {
        const payload = event && event.payload ? event.payload : {};
        if (payload.type === "enter" || payload.type === "over") {
          shell.classList.add("drag-over");
        } else if (payload.type === "leave") {
          shell.classList.remove("drag-over");
        } else if (payload.type === "drop") {
          shell.classList.remove("drag-over");
          const paths = Array.isArray(payload.paths) ? payload.paths : [];
          if (paths.length > 0) {
            try {
              const resolved = await invoke("resolve_dropped_files", { paths });
              addAttachmentItems(resolved);
              taskInput.focus();
            } catch (err) {
              setSettingsMsg(String(err), true);
            }
          }
        }
      });
    }
  } catch {
    // 非 Tauri 原生窗口环境静默忽略
  }

  taskInput.addEventListener("keydown", (e) => {
    if (e.isComposing || isComposing || e.keyCode === 229) {
      return;
    }
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      submitTask();
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      if (isBusy) {
        triggerCancel();
      } else {
        hideOverlay();
      }
      return;
    }
    if (e.key === "ArrowUp" && history.length > 0) {
      const atStart = taskInput.selectionStart === 0 && taskInput.selectionEnd === 0;
      const isEmpty = taskInput.value.length === 0;
      if (isEmpty || atStart) {
        e.preventDefault();
        historyIndex = Math.min(history.length - 1, historyIndex + 1);
        taskInput.value = history[historyIndex];
        autoResizeTextarea();
      }
      return;
    }
    if (e.key === "ArrowDown" && historyIndex >= 0) {
      const isEnd = taskInput.selectionStart === taskInput.value.length;
      if (isEnd) {
        e.preventDefault();
        historyIndex -= 1;
        taskInput.value = historyIndex >= 0 ? history[historyIndex] : "";
        autoResizeTextarea();
      }
    }
  });

  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !(e.isComposing || isComposing || e.keyCode === 229)) {
      if (isBusy) {
        e.preventDefault();
        triggerCancel();
      }
    }
  });

  modeFastBtn.addEventListener("click", () => {
    humanMode = false;
    applyModeButtons();
    savePrefs();
  });

  modeHumanBtn.addEventListener("click", () => {
    humanMode = true;
    applyModeButtons();
    savePrefs();
  });

  providerSelect.addEventListener("change", () => {
    preferredModelId = providerSelect.value || "";
    syncEffortSelector();
    if (effortSelect && !effortSelect.disabled && effortSelect.value) {
      preferredEffort = effortSelect.value;
    }
    savePrefs();
  });

  if (effortSelect) {
    effortSelect.addEventListener("change", () => {
      preferredEffort = effortSelect.value || "";
      savePrefs();
    });
  }

  appInput.addEventListener("focus", () => {
    loadRunningApps();
  });

  if (historyBtn && historyPanel) {
    historyBtn.addEventListener("click", () => {
      const opening = historyPanel.classList.contains("hidden");
      historyPanel.classList.toggle("hidden", !opening);
      if (opening) {
        settingsPanel.classList.add("hidden");
        renderHistoryPanel();
      }
      syncExpandedHeight(false);
    });
  }

  if (clearHistoryBtn) {
    clearHistoryBtn.addEventListener("click", () => {
      history = [];
      historyIndex = -1;
      saveHistory();
      renderHistoryPanel();
      syncExpandedHeight(false);
    });
  }

  if (refillBtn) {
    refillBtn.addEventListener("click", () => {
      if (!lastSubmittedTask) return;
      taskInput.value = lastSubmittedTask;
      autoResizeTextarea();
      taskInput.focus();
    });
  }

  if (traceBtn) {
    traceBtn.addEventListener("click", async () => {
      if (!lastTraceDir) return;
      try {
        await invoke("open_specific_trace_dir", { path: lastTraceDir });
      } catch (err) {
        setSettingsMsg(String(err), true);
      }
    });
  }

  settingsBtn.addEventListener("click", async () => {
    const opening = settingsPanel.classList.contains("hidden");
    settingsPanel.classList.toggle("hidden", !opening);
    setSettingsMsg("");
    if (opening) {
      if (historyPanel) historyPanel.classList.add("hidden");
      await Promise.all([loadProviders(), loadAutostart()]);
    }
    syncExpandedHeight(false);
  });

  autostartCheckbox.addEventListener("change", async () => {
    const want = autostartCheckbox.checked;
    try {
      const actual = await invoke("set_autostart", { enabled: want });
      autostartCheckbox.checked = Boolean(actual);
      setSettingsMsg(actual ? "已开启登录自启" : "已关闭登录自启");
    } catch (err) {
      autostartCheckbox.checked = !want;
      setSettingsMsg(String(err), true);
    }
  });

  openConfigBtn.addEventListener("click", async () => {
    try {
      await invoke("open_config_file");
      setSettingsMsg("已打开配置文件");
    } catch (err) {
      setSettingsMsg(String(err), true);
    }
  });

  if (openTracesBtn) {
    openTracesBtn.addEventListener("click", async () => {
      try {
        await invoke("open_traces_dir");
        setSettingsMsg("已打开执行记录");
      } catch (err) {
        setSettingsMsg(String(err), true);
      }
    });
  }

  restartDaemonBtn.addEventListener("click", async () => {
    setSettingsMsg("正在重启…");
    try {
      await invoke("restart_daemon");
      setSettingsMsg("后台服务已重启");
      setTimeout(() => {
        pollStatus();
        loadProviders();
      }, 600);
    } catch (err) {
      setSettingsMsg(String(err), true);
    }
  });

  sendBtn.addEventListener("click", submitTask);
  stopBtn.addEventListener("click", triggerCancel);
  hideBtn.addEventListener("click", hideOverlay);

  if (toggleStepsBtn && stepsTimeline) {
    toggleStepsBtn.addEventListener("click", () => {
      stepsTimeline.classList.toggle("hidden");
      syncExpandedHeight(false);
    });
  }

  closeResultBtn.addEventListener("click", () => {
    resultPanel.classList.add("hidden");
    if (stepsTimeline) stepsTimeline.classList.add("hidden");
    syncExpandedHeight(false);
  });

  copyBtn.addEventListener("click", async () => {
    if (!lastAnswerText) return;
    try {
      await navigator.clipboard.writeText(lastAnswerText);
      const old = copyBtn.textContent;
      copyBtn.textContent = "已复制";
      setTimeout(() => {
        copyBtn.textContent = old;
      }, 1200);
    } catch {
      // 忽略剪贴板权限错误
    }
  });

  listen("overlay-focus", () => {
    if (!isCompact) {
      setTimeout(() => taskInput.focus(), 30);
    }
    loadRunningApps();
    pollStatus();
  });

  // 跨平台快捷键提示（macOS: ⌘⇧H / ⌘V；Windows/Linux: Ctrl+Shift+H / Ctrl+V）
  const isWindows = /Win/i.test(navigator.platform || navigator.userAgent || "");
  const isMac = /Mac/i.test(navigator.platform || navigator.userAgent || "");
  if (isWindows || !isMac) {
    const hotkeyEl = document.querySelector(".hotkey-hint");
    if (hotkeyEl) hotkeyEl.textContent = "Ctrl+Shift+H";
    if (taskInput) {
      taskInput.placeholder =
        "输入任务，支持拖拽文件或 Ctrl+V 粘贴截图/文件…（Enter 发送，↑↓ 历史）";
    }
  }

  // 初始化
  applyModeButtons();
  loadProviders();
  loadRunningApps();
  pollStatus();
  setTimeout(() => taskInput.focus(), 80);
})();
