// Lpanel 前端：首页仪表盘（mock 数据，接口预留给 Rust/Tauri SSH 命令）
'use strict';

const $ = (sel) => document.querySelector(sel);
const el = (tag, cls, html) => {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (html != null) n.innerHTML = html;
  return n;
};
const svg = (id) => `<svg><use href="#${id}"/></svg>`;

// ---------------------------------------------------------------- 软件风格对话框（替代浏览器 alert/confirm/prompt）
// 用法：await uiAlert('消息')；await uiConfirm('确定吗？') → true/false；await uiPrompt('标题', '默认值') → string/null
function uiDialog({ msg = '', input = null, okText = '确定', cancelText = '' }) {
  return new Promise(resolve => {
    const ov = el('div', 'msg-overlay');
    const box = el('div', 'modal-box msg-box');

    const body = el('div', 'msg-body');
    body.textContent = msg; // textContent 防注入，\n 由 CSS pre-wrap 换行
    box.appendChild(body);

    let inp = null;
    if (input !== null) {
      inp = el('input', 'msg-input');
      inp.type = 'text'; inp.value = input;
      box.appendChild(inp);
    }

    const foot = el('div', 'modal-footer');
    const btnOk = el('button', 'btn primary msg-ok');
    btnOk.type = 'button'; btnOk.textContent = okText;
    foot.appendChild(btnOk);
    let btnCancel = null; // 提升到外层作用域，后面挂监听要用
    if (cancelText) {
      btnCancel = el('button', 'top-btn msg-cancel');
      btnCancel.type = 'button'; btnCancel.textContent = cancelText;
      foot.appendChild(btnCancel);
    }
    box.appendChild(foot);
    ov.appendChild(box);
    document.body.appendChild(ov);

    const close = (val) => {
      document.removeEventListener('keydown', onKey, true);
      ov.remove();
      resolve(val);
    };
    const onOk = () => close(inp ? inp.value : true);
    const onCancel = () => close(inp ? null : false);
    const onKey = (e) => {
      if (e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); onOk(); }
      else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); onCancel(); }
    };
    btnOk.addEventListener('click', onOk);
    if (btnCancel) btnCancel.addEventListener('click', onCancel);
    if (inp) inp.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') { e.preventDefault(); onOk(); }
    });
    document.addEventListener('keydown', onKey, true);
    if (inp) { inp.focus(); inp.select(); } else btnOk.focus();
  });
}
const uiAlert = (msg) => uiDialog({ msg, okText: '确定' });
const uiConfirm = (msg) => uiDialog({ msg, okText: '确定', cancelText: '取消' }).then(v => v === true);
const uiPrompt = (msg, val = '') => uiDialog({ msg, input: val, okText: '确定', cancelText: '取消' });

// ---------------------------------------------------------------- 全局忙碌遮罩
// 所有 Tauri 命令执行期间显示转圈并阻止一切点击，避免：无反馈重复点击、
// 等了很久才弹窗、切到别的页面后旧操作才弹窗。
let busyCount = 0;
let busyTimer = null;
function busyStart() {
  busyCount++;
  if (busyCount > 1) return;
  clearTimeout(busyTimer);
  // 延迟 150ms：极快的命令不闪烁
  busyTimer = setTimeout(() => {
    const ov = $('#busy-overlay');
    if (ov) ov.hidden = false;
  }, 150);
}
function busyEnd() {
  if (busyCount > 0) busyCount--;
  if (busyCount > 0) return;
  clearTimeout(busyTimer);
  const ov = $('#busy-overlay');
  if (ov) ov.hidden = true;
}

// 桌面应用内屏蔽 WebView2 的浏览器右键菜单（输入框内保留系统粘贴能力）
document.addEventListener('contextmenu', (e) => {
  const t = e.target;
  if (!(t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable))) e.preventDefault();
});

// ---------------------------------------------------------------- 服务器管理
const SERVERS_KEY = 'lpanel-servers';
const CURRENT_KEY = 'lpanel-current-server';
// 预置两台示例服务器，方便直接体验切换；可在下拉里删除
const DEFAULT_SERVERS = [
  { id: 'srv-1', host: '192.168.1.100', port: '22', user: 'root', auth: 'password', secret: '', note: '摩芙服务器' },
  { id: 'srv-2', host: '192.168.1.101', port: '22', user: 'root', auth: 'password', secret: '', note: '测试服务器' },
];

let servers = loadServers();
let currentId = localStorage.getItem(CURRENT_KEY) || '';
// 连接状态不持久化：每次启动进入连接页，需手动连接；始终只有一个服务器处于连接态
let connected = false;
// 正在建立 SSH 连接：期间禁止重复点击连接/切换
let connecting = false;
// 用户为进网站页同意切换 root 重连：重连成功后自动进入网站页
let pendingSiteNav = false;
// 弹窗当前编辑的服务器 id，空表示新增
let editingId = '';

function loadServers() {
  try {
    const raw = localStorage.getItem(SERVERS_KEY);
    const parsed = raw ? JSON.parse(raw) : null;
    return Array.isArray(parsed) ? parsed : DEFAULT_SERVERS.slice();
  } catch (_) { return DEFAULT_SERVERS.slice(); }
}
function saveServers() { localStorage.setItem(SERVERS_KEY, JSON.stringify(servers)); }
function currentServer() { return servers.find(s => s.id === currentId) || null; }
function displayName(s) { return s && s.note && s.note.trim() ? s.note.trim() : (s ? s.host : '未添加服务器'); }
function authLabel(s) {
  if (!s || s.auth !== 'key') return '密码认证';
  return s.keySource === 'path' ? '私钥(本地路径)' : '私钥认证';
}
function escapeHtml(x) {
  return String(x).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

function renderServerBar() {
  const s = currentServer();
  const label = $('#server-label');
  label.textContent = displayName(s);
  label.title = s ? `${s.user}@${s.host}:${s.port}` : '点击添加服务器';
}

// 视图切换：未连接显示连接页，连接后显示主界面
function applyView() {
  $('#connect-view').hidden = connected;
  $('#app').hidden = !connected;
}

// 连接页服务器列表
function renderConnList() {
  const list = $('#conn-server-list');
  list.innerHTML = '';
  if (!servers.length) {
    list.innerHTML = '<div class="connect-empty">暂无服务器，点击右上角「添加服务器」开始</div>';
    return;
  }
  servers.forEach(s => {
    const row = el('div', 'conn-server');
    row.dataset.serverId = s.id;
    row.innerHTML = `<span class="srv-dot"></span><div class="srv-main"><div class="srv-name">${escapeHtml(displayName(s))}</div><div class="srv-sub">${escapeHtml(s.user)}@${escapeHtml(s.host)}:${escapeHtml(s.port)} · ${authLabel(s)}</div></div><button class="conn-connect">连接</button><button class="srv-edit" title="编辑服务器">✎</button><button class="srv-del" title="删除服务器">×</button>`;
    row.querySelector('.conn-connect').addEventListener('click', (e) => { e.stopPropagation(); connectTo(s.id); });
    row.querySelector('.srv-edit').addEventListener('click', (e) => { e.stopPropagation(); openServerModal(s); });
    row.querySelector('.srv-del').addEventListener('click', (e) => { e.stopPropagation(); deleteServer(s.id); });
    list.appendChild(row);
  });
}

// 连接进行中：目标按钮转为转圈等待，其余连接按钮禁用，避免重复点击；
// 若是从主界面顶部切换服务器，顶栏按钮同步显示等待状态
function setConnectingUI(id, on) {
  document.querySelectorAll('.conn-server').forEach(row => {
    const btn = row.querySelector('.conn-connect');
    if (!btn) return;
    const isTarget = row.dataset.serverId === id;
    if (on) {
      btn.disabled = true;
      btn.classList.toggle('connecting', isTarget);
      if (isTarget) btn.innerHTML = '<span class="btn-spin"></span>连接中…';
    } else {
      btn.disabled = false;
      btn.classList.remove('connecting');
      if (isTarget) btn.innerHTML = '连接';
    }
  });
  const trigger = $('#server-trigger');
  if (trigger) trigger.classList.toggle('connecting', on);
}

// 建立连接：走后端 SSH 认证，成功后才进入面板；失败留在连接页并提示原因
function connectTo(id) {
  if (connecting) return; // 已有连接正在进行，忽略重复点击
  const s = servers.find(x => x.id === id);
  if (!s) return;
  const errBox = $('#connect-error');
  errBox.hidden = true;

  const enter = () => {
    currentId = id;
    localStorage.setItem(CURRENT_KEY, id);
    connected = true;
    applyView();
    renderServerBar();
    renderServerList();
    startRefresh();
    // 为进网站页而切换 root 重连的场景：连上后自动进入网站页
    if (pendingSiteNav) {
      pendingSiteNav = false;
      const nav = document.querySelector('#nav-menu .nav-item[data-key="site"]');
      if (nav) nav.click();
    }
  };

  const invoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
  if (!invoke) {
    // 浏览器预览没有后端，进入面板但无法采集数据
    enter();
    setRefreshStatus('浏览器预览：需桌面应用连接服务器后采集', true);
    return;
  }
  // 前端 localStorage 用 camelCase + 字符串端口；后端 ServerConfig 用 snake_case + u16，此处统一映射
  const payload = {
    id: s.id,
    host: s.host,
    port: Number(s.port) || 22,
    user: s.user,
    auth: s.auth,
    secret: s.secret || '',
    key_source: s.keySource || 'content',
    key_content: s.keyContent || '',
    key_path: s.keyPath || '',
    passphrase: s.passphrase || '',
    note: s.note || '',
  };
  connecting = true;
  setConnectingUI(id, true);
  invoke('connect_server', { server: payload }).then(() => {
    connecting = false;
    setConnectingUI(id, false);
    enter();
  }).catch(err => {
    connecting = false;
    setConnectingUI(id, false); // 清理按钮与顶栏的等待状态，避免残留挡住点击
    stopRefresh();
    connected = false;
    applyView();
    renderConnList();
    errBox.textContent = '连接失败：' + err;
    errBox.hidden = false;
  });
}

// 断开连接，回到连接页
function disconnect() {
  if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) {
    window.__TAURI__.core.invoke('disconnect_server').catch(() => {});
  }
  stopRefresh();
  connected = false;
  $('#server-dropdown').hidden = true;
  applyView();
  renderConnList();
}

function renderServerList() {
  const list = $('#server-list');
  list.innerHTML = '';
  if (!servers.length) {
    list.innerHTML = '<div class="dropdown-empty">暂无服务器，请在下方添加</div>';
    return;
  }
  servers.forEach(s => {
    const opt = el('div', 'srv-option' + (s.id === currentId ? ' active' : ''));
    opt.innerHTML = `<span class="srv-dot"></span><div class="srv-main"><div class="srv-name">${escapeHtml(displayName(s))}</div><div class="srv-sub">${escapeHtml(s.user)}@${escapeHtml(s.host)}:${escapeHtml(s.port)}</div></div><button class="srv-del" title="删除服务器">×</button>`;
    opt.addEventListener('click', () => switchServer(s.id));
    opt.querySelector('.srv-del').addEventListener('click', (e) => { e.stopPropagation(); deleteServer(s.id); });
    list.appendChild(opt);
  });
}

// 切换服务器：先断开当前（始终只保持一个连接），再连新的
function switchServer(id) {
  if (id === currentId) { $('#server-dropdown').hidden = true; return; }
  // 关闭下拉，让顶栏按钮的等待转圈可见（connectTo 内部有防重复点击保护）
  $('#server-dropdown').hidden = true;
  connectTo(id);
}

function deleteServer(id) {
  const wasCurrent = id === currentId;
  servers = servers.filter(s => s.id !== id);
  saveServers();
  if (wasCurrent) {
    currentId = '';
    localStorage.removeItem(CURRENT_KEY);
    if (connected) disconnect();
  }
  renderServerBar();
  renderServerList();
  renderConnList();
}

function openServerModal(server) {
  editingId = server ? server.id : '';
  const s = server || {};
  $('#server-modal-title').textContent = server ? '编辑服务器' : '添加服务器';
  $('#srv-host').value = s.host || '';
  $('#srv-port').value = s.port || '22';
  $('#srv-user').value = s.user || 'root';
  $('#srv-auth').value = s.auth || 'password';
  $('#srv-secret').value = s.secret || '';
  $('#srv-key-source').value = s.keySource || 'content';
  $('#srv-key-content').value = s.keyContent || '';
  $('#srv-key-path').value = s.keyPath || '';
  $('#srv-key-file').value = '';
  $('#srv-passphrase').value = s.passphrase || '';
  $('#srv-note').value = s.note || '';
  updateAuthFields();
  $('#server-modal').hidden = false;
  $('#srv-host').focus();
}

// 根据认证方式与私钥来源切换表单字段显隐
function updateAuthFields() {
  const auth = $('#srv-auth').value;
  const isKey = auth === 'key';
  $('#srv-password-row').hidden = isKey;
  $('#srv-key-area').hidden = !isKey;
  if (isKey) {
    const fromPath = $('#srv-key-source').value === 'path';
    $('#srv-key-content-row').hidden = fromPath;
    $('#srv-key-path-row').hidden = !fromPath;
  }
}

function saveServer() {
  const host = $('#srv-host').value.trim();
  if (!host) { $('#srv-host').focus(); return; }
  const auth = $('#srv-auth').value;
  const s = {
    id: 'srv-' + Date.now(), host,
    port: $('#srv-port').value.trim() || '22',
    user: $('#srv-user').value.trim() || 'root',
    auth: auth,
    note: $('#srv-note').value.trim(),
  };
  if (auth === 'key') {
    s.keySource = $('#srv-key-source').value;
    s.keyContent = $('#srv-key-source').value === 'content' ? $('#srv-key-content').value : '';
    s.keyPath = $('#srv-key-source').value === 'path' ? $('#srv-key-path').value.trim() : '';
    s.passphrase = $('#srv-passphrase').value;
    if (s.keySource === 'path' && !s.keyPath) { $('#srv-key-path').focus(); return; }
    if (s.keySource === 'content' && !s.keyContent) { $('#srv-key-content').focus(); return; }
  } else {
    s.secret = $('#srv-secret').value;
  }
  const reconnect = !!editingId && connected && currentId === editingId;
  if (editingId) {
    const idx = servers.findIndex(x => x.id === editingId);
    if (idx >= 0) servers[idx] = s;
  } else {
    servers.push(s);
  }
  saveServers();
  $('#server-modal').hidden = true;
  if (reconnect) {
    // 当前连接的信息已变更：断开旧会话，用新配置重连
    if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) {
      window.__TAURI__.core.invoke('disconnect_server').catch(() => {});
    }
    connected = false;
    connectTo(s.id);
  } else {
    // 添加/编辑非当前服务器：停留在当前视图，仅刷新列表
    renderServerList();
    renderConnList();
  }
}

// ---------------------------------------------------------------- 左侧菜单
const NAV = [
  ['home', '首页', 'i-home'], ['site', '网站', 'i-site'],
  ['docker', 'Docker', 'i-docker'], ['monitor', '监控', 'i-monitor'], ['system', '系统', 'i-system'],
  ['file', '文件', 'i-file'], ['log', '日志', 'i-log'],
  ['terminal', '终端', 'i-terminal'], ['task', '计划任务', 'i-task'],
];

function renderNav() {
  const menu = $('#nav-menu');
  menu.innerHTML = '';
  NAV.forEach(([key, label, icon], idx) => {
    const item = el('div', 'nav-item' + (idx === 0 ? ' active' : ''), `${svg(icon)}<span>${label}</span>`);
    item.dataset.key = key;
    item.addEventListener('click', () => {
      menu.querySelectorAll('.nav-item').forEach(n => n.classList.remove('active'));
      item.classList.add('active');
      onNavChange(key);
    });
    menu.appendChild(item);
  });
}

function setActiveNav(key) {
  document.querySelectorAll('#nav-menu .nav-item').forEach(n => n.classList.toggle('active', n.dataset.key === key));
}

function onNavChange(key) {
  // 网站管理需要 root 权限：当前连接不是 root 时先询问；
  // 同意 → 打开服务器编辑（预填 root、聚焦密码，保存后自动重连）；拒绝 → 留在首页不进网站页
  if (key === 'site' && window.__TAURI__) {
    const s = servers.find(x => x.id === currentId);
    if (s && (s.user || '').trim() !== 'root') {
      setActiveNav('home'); // 撤销网站菜单高亮，保持首页
      uiConfirm(
        `网站管理功能需要使用 root 账户登录服务器。\n\n` +
        `当前服务器「${s.note || s.host}」使用的是 ${s.user || 'root'} 账户。\n\n` +
        `是否切换为 root 账户重新连接？（需要输入 root 的密码或私钥）`
      ).then(yes => {
        if (!yes) return; // 用户不同意：不使用网站页，留在首页
        pendingSiteNav = true; // 保存并重连成功后自动进网站页
        openServerModal(s);
        $('#srv-user').value = 'root';
        $('#srv-secret').value = '';
        $('#srv-secret').focus();
      });
      return;
    }
  }
  // 页面显隐：page-home / page-site / ...；离开首页时暂停 SSH 采集
  monStopTimer(); // 离开监控页停止定时刷新
  document.querySelectorAll('#content > section[id^="page-"]').forEach(sec => {
    sec.hidden = sec.id !== 'page-' + key;
  });
  if (key === 'home') {
    // 回到首页：恢复定时刷新
    if (connected) startRefresh();
  } else {
    // 切到其他页面：首页数据停止采集，节省 SSH 请求
    stopRefresh();
    if (key === 'site') loadSitePage();
    else if (key === 'docker') loadDockerPage();
    else if (key === 'monitor') loadMonitorPage();
    else if (key === 'system') loadSystemPage();
    else if (key === 'file') loadFilePage();
    else if (key === 'log') loadLogPage();
    else if (key === 'terminal') loadTermPage();
    else if (key === 'task') loadTaskPage();
    else console.log('[Lpanel] 导航待实现:', key);
  }
}

// ---------------------------------------------------------------- 状态信息渲染
// 所有指标均由后端通过 SSH 在服务器上执行采集，前端只负责展示
const fmtBytes = (kb) => kb >= 1024 * 1024 ? (kb / 1024 / 1024).toFixed(2) + ' GB'
  : kb >= 1024 ? (kb / 1024).toFixed(1) + ' MB' : kb.toFixed(1) + ' KB';

const kvRow = (k, v, cls) => `<div class="kv"><span class="k">${k}</span><span class="v${cls ? ' ' + cls : ''}">${v}</span></div>`;

function applyInfo(s) {
  $('#os-label').textContent = s.os || '--';
  $('#sys-host').textContent = s.host;
  $('#sys-info').innerHTML = [
    kvRow('操作系统', s.os),
    kvRow('内核版本', s.kernel, 'mono'),
    kvRow('系统架构', s.arch),
    kvRow('负载均值', s.loadAvg, 'mono'),
  ].join('');
  $('#net-iface').textContent = s.iface;
  $('#net-info').innerHTML = [
    kvRow('内网 IP', s.ip, 'mono'),
    kvRow('公网 IP', s.publicIp, 'mono'),
    kvRow('MAC 地址', s.mac, 'mono'),
    kvRow('实时速率', `↓ ${fmtBytes(s.rx)}/s · ↑ ${fmtBytes(s.tx)}/s`, 'good'),
  ].join('');
  $('#run-time').textContent = s.uptime;
  $('#run-info').innerHTML = [
    kvRow('运行时长', s.uptime),
    kvRow('进程 / 线程', `${s.processes} / ${s.threads}`),
    kvRow('TCP 连接', String(s.tcpConns)),
    kvRow('登录用户', String(s.loginUsers)),
  ].join('');
  const on = s.services.filter(x => x.on).length;
  $('#service-summary').textContent = `${on}/${s.services.length} 运行中`;
  $('#service-list').innerHTML = s.services.map(x =>
    `<div class="svc"><span class="svc-dot${x.on ? '' : ' off'}"></span><span class="svc-name">${x.name}</span><span class="svc-status${x.on ? '' : ' off'}">${x.on ? '运行中' : '已停止'}</span></div>`
  ).join('');
}

// ---------------------------------------------------------------- 曲线
// 双真实曲线：flow 为上行/下行，io 为读/写
function renderChart(seriesA, seriesB, color) {
  const chart = $('#traffic-chart');
  const w = 520, h = 150, pad = 4;
  const max = Math.max(...seriesA, ...seriesB, 1) * 1.2;
  const pts = (arr) => arr.map((v, i) => {
    const x = pad + i * (w - pad * 2) / (arr.length - 1);
    const y = h - pad - (v / max) * (h - pad * 2);
    return [x, y];
  });
  const toPath = (p) => p.map(([x, y], i) => `${i ? 'L' : 'M'}${x.toFixed(1)},${y.toFixed(1)}`).join(' ');
  const a = pts(seriesA);
  const b = pts(seriesB);
  const area = `${toPath(a)} L${w - pad},${h - pad} L${pad},${h - pad} Z`;
  chart.innerHTML = `
    <defs>
      <linearGradient id="grad-up" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0%" stop-color="${color}" stop-opacity="0.28"/>
        <stop offset="100%" stop-color="${color}" stop-opacity="0"/>
      </linearGradient>
    </defs>
    ${[0.25, 0.5, 0.75].map(f => `<line x1="0" y1="${h * f}" x2="${w}" y2="${h * f}" stroke="var(--border)" stroke-dasharray="3 4"/>`).join('')}
    <path d="${area}" fill="url(#grad-up)" stroke="none"/>
    <path d="${toPath(a)}" stroke="${color}" stroke-width="2"/>
    <path d="${toPath(b)}" stroke="#f5a623" stroke-width="1.6" opacity="0.85"/>
  `;
}

// 曲线缓冲区：上行/下行、读/写各一条，长度固定为 30
const N = 30;
let FLOW_UP = Array(N).fill(0), FLOW_DOWN = Array(N).fill(0);
let IO_READ = Array(N).fill(0), IO_WRITE = Array(N).fill(0);
// 当前下拉选中项：all 表示全部
let selectedIface = 'all';
let selectedDisk = 'all';
let lastStatus = null;

// ---------------------------------------------------------------- 状态数据渲染
function currentChartColor() { return document.body.classList.contains('dark') ? '#5fc470' : '#20a53a'; }

function applyStatus(s) {
  const setRing = (id, pct) => {
    const ring = $(id);
    if (!ring) return;
    ring.style.setProperty('--pct', pct);
    ring.style.setProperty('--ring-color', pct >= 80 ? '#f56c6c' : pct >= 60 ? 'var(--orange)' : 'var(--green)');
    ring.querySelector('.ring-value').textContent = pct;
  };
  setRing('#ring-load', s.load);
  setRing('#ring-cpu', s.cpu);
  setRing('#ring-mem', s.memPct);
  setRing('#ring-disk', s.diskPct);
  $('#metric-load-sub').textContent =
    s.load < 30 ? '运行流畅' : s.load < 60 ? '负载正常' : '负载较高';
  $('#metric-cpu-sub').textContent = `${s.cpuCores} 核心`;
  $('#metric-mem-sub').textContent = `${s.memUsed}GB / ${s.memTotal}GB`;
  $('#disk-list').innerHTML = s.disks.map(d =>
    `<div class="disk-item"><span class="disk-path">${d.path}</span><span class="disk-pct">${d.pct}%</span><span class="disk-detail">${d.used}/${d.total}</span></div>`
  ).join('');
  applyInfo(s);
  lastStatus = s;
  renderSelectors(s);
  $('#stat-tx').textContent = s.txTotal;
  $('#stat-rx').textContent = s.rxTotal;
  $('#server-time').textContent = s.time || '--';
  $('#last-update').textContent = new Date().toTimeString().slice(0, 8);
  // 曲线滚动：按当前选中项写入服务器采集的速率
  const pick = (list, key, a, b, fallbackA, fallbackB) => {
    const item = (list || []).find(x => x.name === key);
    return item ? [item[a] || 0, item[b] || 0] : [fallbackA || 0, fallbackB || 0];
  };
  const [fUp, fDown] = pick(s.ifaces, selectedIface, 'tx', 'rx', s.tx, s.rx);
  const [dRead, dWrite] = pick(s.diskIos, selectedDisk, 'read', 'write', s.ioRead, s.ioWrite);
  FLOW_UP.push(fUp); FLOW_UP.shift();
  FLOW_DOWN.push(fDown); FLOW_DOWN.shift();
  IO_READ.push(dRead); IO_READ.shift();
  IO_WRITE.push(dWrite); IO_WRITE.shift();
  renderCurrent();
}

// 动态生成网卡/磁盘下拉，保留当前选中
function renderSelectors(s) {
  const fill = (sel, list, allLabel) => {
    const cur = sel.value || 'all';
    const names = (list || []).map(x => x.name).sort();
    const valid = names.includes(cur) ? cur : 'all';
    sel.innerHTML = `<option value="all">${allLabel}</option>` +
      names.map(n => `<option value="${escapeHtml(n)}">${escapeHtml(n)}</option>`).join('');
    sel.value = valid;
    return valid;
  };
  selectedIface = fill($('#net-select'), s.ifaces, '所有网卡');
  selectedDisk = fill($('#disk-select'), s.diskIos, '所有磁盘');
}

// 按当前 tab 与选中项刷新统计数值与曲线
function renderCurrent() {
  const s = lastStatus;
  const isIo = $('.tab.active') && $('.tab.active').dataset.tab === 'io';
  $('#label-up').textContent = isIo ? '读取' : '上行';
  $('#label-down').textContent = isIo ? '写入' : '下行';
  if (s) {
    const pick = (list, key, a, b, fa, fb) => {
      const item = (list || []).find(x => x.name === key);
      return item ? [item[a] || 0, item[b] || 0] : [fa || 0, fb || 0];
    };
    const [a, b] = isIo
      ? pick(s.diskIos, selectedDisk, 'read', 'write', s.ioRead, s.ioWrite)
      : pick(s.ifaces, selectedIface, 'tx', 'rx', s.tx, s.rx);
    $('#stat-up').textContent = fmtBytes(a);
    $('#stat-down').textContent = fmtBytes(b);
  }
  renderChart(isIo ? IO_READ : FLOW_UP, isIo ? IO_WRITE : FLOW_DOWN, currentChartColor());
}

// 定时刷新控制：仅在已连接时运行，默认 10 秒
let refreshTimer = null;
let refreshMs = 10000;

function setRefreshStatus(text, isError) {
  const label = $('#refresh-label');
  label.textContent = text;
  label.classList.toggle('error', !!isError);
  $('.refresh-bar').classList.toggle('paused', !!isError);
}

function refreshData() {
  const invoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
  if (!invoke) {
    setRefreshStatus('浏览器预览：需桌面应用连接服务器后采集', true);
    return;
  }
  invoke('system_status').then(s => {
    applyStatus(s);
    setRefreshStatus('实时监控中', false);
  }).catch(err => {
    setRefreshStatus('采集失败：' + err, true);
  });
}

function startRefresh() {
  stopRefresh();
  refreshData();
  refreshTimer = setInterval(refreshData, refreshMs);
}

function stopRefresh() {
  if (refreshTimer) { clearInterval(refreshTimer); refreshTimer = null; }
  setRefreshStatus('已暂停', false);
}

// ---------------------------------------------------------------- 网站管理页
// nginx 检测/服务控制/站点增删查改全部通过后端 SSH 命令完成，前端只做展示与参数收集
// T() → 带全局忙碌遮罩的 invoke；T(true) → 静默（后台轮询用，不弹遮罩）
const T = (quiet) => {
  const inv = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
  if (!inv || quiet) return inv;
  return (cmd, args) => {
    busyStart();
    auditAction(cmd, args, inv);   // 重要操作写入面板审计日志（异步、失败静默）
    return Promise.resolve().then(() => inv(cmd, args)).finally(busyEnd);
  };
};

// ---------------------------------------------------------------- 操作审计
// 只记录"会改变服务器状态"的命令；读取类不记，避免刷屏。不带参数内容，防止密码等敏感信息入日志。
const AUDIT_LABELS = {
  connect_server: '连接服务器', disconnect_server: '断开服务器', server_reboot: '重启服务器',
  nginx_install: '安装 Nginx', nginx_uninstall: '卸载 Nginx', nginx_service: 'Nginx 服务操作',
  write_site_conf: '编辑站点配置', write_main_conf: '编辑 Nginx 主配置',
  site_add_html: '创建 HTML 站点', site_add_proxy: '创建反向代理站点', site_delete: '删除站点',
  site_set_status: '切换站点状态', site_set_domains: '修改站点域名',
  site_ssl_deploy: '部署 SSL 证书', site_ssl_close: '关闭站点 SSL',
  ssl_cert_add: '添加证书', ssl_cert_delete: '删除证书', ssl_cert_issue: '申请证书', ssl_acme_renew: '续签证书',
  site_proxy_save: '保存反向代理', site_proxy_save_rule_conf: '保存代理规则',
  docker_container_action: '容器操作', docker_container_prune: '清理容器', docker_service: 'Docker 服务操作',
  docker_image_pull: '拉取镜像', docker_image_delete: '删除镜像', docker_image_prune: '清理镜像',
  docker_compose_save: '保存容器编排', docker_compose_action: '编排操作',
  docker_network_add: '添加网络', docker_network_delete: '删除网络', docker_network_prune: '清理网络',
  docker_volume_add: '添加存储卷', docker_volume_delete: '删除存储卷', docker_volume_prune: '清理存储卷',
  docker_settings_save: '保存 Docker 设置', docker_daemon_save: '保存 daemon.json',
  docker_private_reg_save: '保存私有仓库凭证', docker_uninstall: '卸载 Docker',
  monitor_enable: '开启监控采集', monitor_disable: '关闭监控采集', monitor_clear: '清空监控数据',
  monitor_set_days: '设置监控保留天数',
  fw_set_enable: '开关防火墙', fw_set_ping: '禁 ping 设置',
  fw_rule_add: '添加防火墙规则', fw_rule_delete: '删除防火墙规则',
  ssh_service_set: 'SSH 服务开关', ssh_config_save: '修改 SSH 配置',
  ssh_root_password_set: '重置 Root 密码', ssh_account_add: '添加 SSH 账号', ssh_account_action: 'SSH 账号操作',
  f2b_jail_set: 'fail2ban 防护配置', f2b_unban: '解封 IP', f2b_service_set: 'fail2ban 服务开关',
  file_upload: '上传文件', file_mkdir: '新建目录', file_newfile: '新建文件',
  file_rename: '重命名', file_delete: '删除文件/目录', file_transfer: '复制/移动文件',
  file_write_text: '保存文件内容', file_chmod: '修改权限',
  web_log_clear: '清空网站日志',
  job_save: '保存计划任务/脚本', job_toggle: '启停计划任务', job_delete: '删除计划任务/脚本',
  repo_apply: '切换软件源', repo_restore: '恢复默认软件源',
};

function auditAction(cmd, args, inv) {
  const label = AUDIT_LABELS[cmd];
  if (!label) return;
  let detail = '';
  if (args && typeof args === 'object') {
    const pick = ['name', 'site', 'path', 'rel', 'dir', 'host', 'domains', 'ip'];
    for (const k of pick) {
      if (typeof args[k] === 'string' && args[k].trim()) { detail = args[k].trim(); break; }
    }
    if (args.action && typeof args.action === 'string') detail = (detail ? detail + ' ' : '') + args.action;
  }
  const text = detail ? `${label}：${detail.slice(0, 160)}` : label;
  Promise.resolve().then(() => inv('op_log_add', { action: text })).catch(() => {});
}
let nginxInfo = null;   // nginx_info 结果
let sites = [];         // sites_list 结果
let settingsSite = null;// 当前打开设置弹窗的站点

async function loadSitePage() {
  const inv = T();
  nginxInfo = null;
  sites = [];
  if (inv) {
    try {
      nginxInfo = await inv('nginx_info');
      if (nginxInfo && nginxInfo.installed) sites = await inv('sites_list');
    } catch (e) {
      console.error('[Lpanel] 网站页加载失败:', e);
    }
  }
  renderNginxBar();
  renderSiteTable();
}

function renderNginxBar() {
  const installed = !!(nginxInfo && nginxInfo.installed);
  const inv = T();
  $('#nginx-badge').hidden = !installed;
  $('#nginx-actions').hidden = !installed;
  $('#btn-nginx-install').hidden = installed || !inv;
  if (!installed) return;
  $('#nginx-version').textContent = nginxInfo.version || 'Nginx';
  $('#nginx-dot').className = 'nginx-dot ' + (nginxInfo.running ? 'on' : 'off');
  $('#nginx-dot').title = nginxInfo.running ? '运行中（systemd 服务，独立安装 /Lpanel/nginx）' : '已停止';
  // 系统其他 nginx 在跑时提示端口冲突风险
  if (nginxInfo.sys_nginx && !nginxInfo.running) {
    console.warn('[Lpanel] 检测到系统自带 nginx 正在运行，启动 Lpanel nginx 前请先停止它，否则 80/443 端口会被占用');
    $('#nginx-dot').title += '；注意：系统自带 nginx 正在运行，可能占用端口';
  }
}

function renderSiteTable() {
  const tbody = $('#site-tbody');
  const inv = T();
  const running = !!(nginxInfo && nginxInfo.running);
  if (!inv) {
    tbody.innerHTML = '';
    $('#site-empty').hidden = false;
    $('#site-empty').textContent = '浏览器预览无后端，需桌面应用连接服务器后管理网站';
    $('#site-count').textContent = '共 0 个';
    return;
  }
  if (!nginxInfo || !nginxInfo.installed) {
    tbody.innerHTML = '';
    $('#site-empty').hidden = false;
    $('#site-empty').textContent = '未安装 Nginx，点击上方"安装 Nginx"开始部署网站服务';
    $('#site-count').textContent = '共 0 个';
    return;
  }
  tbody.innerHTML = sites.map(s => {
    const siteRunning = s.running !== false; // 旧后端返回 undefined 时按运行中处理
    let state = siteRunning
      ? '<span class="st-state"><i class="dot green"></i>运行中</span>'
      : '<span class="st-state"><i class="dot orange"></i>已停止</span>';
    if (!running) state += '<span class="st-hint">nginx 服务未启动</span>';
    const type = s.kind === 'proxy' ? '<span class="st-type proxy">反向代理</span>' : '<span class="st-type">HTML</span>';
    const path = s.kind === 'proxy' ? escapeHtml(s.target || '--') : escapeHtml(s.root || '--');
    const doms = escapeHtml(s.domains.join(' '));
    const note = escapeHtml(s.note || '--');
    const nm = escapeHtml(s.name);
    const toggleText = siteRunning ? '停用' : '启用';
    return `<tr>
      <td class="st-name" title="点击打开设置">${nm}</td>
      <td>${state}</td>
      <td>${type}</td>
      <td class="st-path" title="${path}">${path}</td>
      <td class="st-dom" title="${doms}">${doms || '--'}</td>
      <td>${note}</td>
      <td class="st-ssl">${s.ssl ? '<span class="ssl-on">已部署</span>' : '--'}</td>
      <td class="st-ops"><button class="op-toggle" data-name="${nm}" data-running="${siteRunning ? '1' : '0'}">${toggleText}</button><button class="op-set" data-name="${nm}">设置</button><button class="op-del" data-name="${nm}">删除</button></td>
    </tr>`;
  }).join('');
  const empty = sites.length === 0;
  $('#site-empty').hidden = !empty;
  $('#site-empty').textContent = '列表为空，点击"添加项目"创建第一个网站';
  $('#site-count').textContent = `共 ${sites.length} 个`;

  tbody.querySelectorAll('.st-name, .op-set').forEach(b => {
    b.addEventListener('click', () => openSiteSettings(b.dataset.name || b.textContent));
  });
  tbody.querySelectorAll('.op-del').forEach(b => {
    b.addEventListener('click', () => deleteSite(b.dataset.name));
  });
  tbody.querySelectorAll('.op-toggle').forEach(b => {
    b.addEventListener('click', (ev) => toggleSiteStatus(b.dataset.name, b.dataset.running === '1', ev.currentTarget));
  });
}

/// 站点启停：停用时 nginx 返回提示页，配置与文件都保留，可随时恢复
async function toggleSiteStatus(name, running, btn) {
  const inv = T();
  if (!inv) return;
  const action = running ? '停用' : '启用';
  const tip = running
    ? `停用后访问该站点会显示「网站已经停止访问」，配置文件和网站文件都会保留。`
    : `启用后该站点将恢复正常访问。`;
  if (!(await uiConfirm(`确定${action}站点 ${name} 吗？\n\n${tip}`))) return;
  await siteAction(() => inv('site_set_status', { name, running: !running }), btn);
}

async function siteAction(promiseFn, btn) {
  const old = btn ? btn.innerHTML : '';
  if (btn) { btn.disabled = true; btn.innerHTML = '<span class="btn-spin"></span>执行中...'; }
  try {
    const msg = await promiseFn();
    if (msg) await uiAlert(msg);
    await loadSitePage();
  } catch (e) {
    await uiAlert('操作失败：' + e);
  } finally {
    if (btn) { btn.disabled = false; btn.innerHTML = old; }
  }
}

// 安装/升级 nginx：源码从 nginx.org 下载后编译安装到 /Lpanel/nginx（独立于系统 nginx）。
// 服务器后台执行安装脚本，弹窗每 2 秒轮询日志进度；升级时旧配置自动备份恢复
let installPolling = null;
let installStarting = false; // 防抖：启动安装/探测版本期间禁止重复点击

async function startNginxInstall(btn) {
  const inv = T();
  if (!inv || installStarting) return;
  // 已有安装任务在服务器后台跑：再次点击只重新打开进度弹窗（"后台运行"后回来看日志）
  let st = null;
  try { st = await inv('nginx_install_status'); } catch (_) {}
  if (st && st.running) {
    $('#nginx-install-title').textContent = 'Nginx 编译安装进度';
    $('#nginx-install-modal').hidden = false;
    pollInstallStatus();
    return;
  }
  installStarting = true;
  const old = btn.textContent;
  btn.disabled = true;
  btn.innerHTML = '<span class="btn-spin"></span>启动安装...';
  // 直接安装最新稳定版（长期支持分支）；探测失败（服务器连不上 nginx.org）时用上次安装的版本或 1.28.0 兜底
  let version = localStorage.getItem('lpanel-nginx-ver') || '1.28.0';
  try {
    version = await Promise.race([
      inv('nginx_latest_version'),
      new Promise((_, rej) => setTimeout(() => rej(new Error('探测超时')), 8000)),
    ]);
  } catch (_) { /* 探测失败用回退版本，安装日志里会有下载失败的具体原因 */ }
  if (!/^\d[\d.]*$/.test(version) || version.length > 20) version = '1.28.0';
  localStorage.setItem('lpanel-nginx-ver', version);
  try {
    await inv('nginx_install', { version });
  } catch (e) {
    installStarting = false;
    btn.disabled = false; btn.textContent = old;
    await uiAlert('启动安装失败：' + e);
    return;
  }
  installStarting = false;
  btn.disabled = false; btn.textContent = old;
  $('#nginx-install-title').textContent = `Nginx ${version} 编译安装进度`;
  $('#install-log').textContent = '安装任务已启动，正在下载源码并编译（取决于服务器性能，约 3~10 分钟）...\n';
  $('#nginx-install-modal').hidden = false;
  pollInstallStatus();
}

function pollInstallStatus() {
  clearInterval(installPolling);
  installPolling = setInterval(async () => {
    const inv = T(true);
    if (!inv) { clearInterval(installPolling); return; }
    let st;
    try { st = await inv('nginx_install_status'); }
    catch (_) { return; } // 偶发网络抖动，下一轮再取
    $('#install-log').textContent = st.log_tail || '执行中...';
    $('#install-log').scrollTop = $('#install-log').scrollHeight;
    if (!st.running) {
      clearInterval(installPolling);
      if (st.success) {
        $('#nginx-install-title').textContent = '✅ 安装成功';
        loadSitePage();
      } else {
        $('#nginx-install-title').textContent = '❌ 安装失败';
      }
    }
  }, 2000);
}

// 打开站点设置弹窗（域名管理 / 网站目录 / 配置文件）
function openSiteSettings(name) {
  const s = sites.find(x => x.name === name);
  if (!s) return;
  settingsSite = s;
  $('#site-settings-title').textContent = `站点修改[${s.name}]`;
  $('#settings-tab-proxy').hidden = s.kind !== 'html'; // 路径级代理只对 HTML 站点有意义
  $('#settings-domains').value = s.domains.join('\n');
  $('#fm-root-hint').textContent = s.kind === 'proxy'
    ? `反向代理站点无本地文件（目标 ${s.target}），文件管理仅对 HTML 项目有效`
    : `网站根目录 ${s.root} · 支持拖放上传；点击文件夹进入，文件可下载、编辑、删除`;
  $('#settings-conf').value = '加载中...';
  showSettingsPane('domains');
  $('#site-settings-modal').hidden = false;
  // 懒加载配置文件内容
  const inv = T();
  if (inv) {
    inv('read_site_conf', { name: s.name }).then(txt => {
      $('#settings-conf').value = txt;
    }).catch(e => { $('#settings-conf').value = '读取失败：' + e; });
  } else {
    $('#settings-conf').value = '（浏览器预览无后端）';
  }
}

function showSettingsPane(tab) {
  document.querySelectorAll('#settings-nav button').forEach(b => b.classList.toggle('active', b.dataset.tab === tab));
  document.querySelectorAll('.settings-pane').forEach(p => { p.hidden = p.id !== 'pane-' + tab; });
  if (tab === 'dir' && settingsSite) loadFileList('');
  if (tab === 'proxy' && settingsSite) loadProxyRules();
  if (tab === 'ssl' && settingsSite) loadSslTab();
}

// ---------------------------------------------------------------- SSL 证书夹与站点部署
let sslCerts = [];

/// 渲染 SSL tab：当前状态、证书夹下拉、KEY/PEM 回显
async function loadSslTab() {
  const inv = T();
  if (!inv || !settingsSite) return;
  const s = settingsSite;
  const st = $('#ssl-state');
  st.innerHTML = s.ssl
    ? `当前状态：<span class="ssl-on">已部署 SSL</span> · 证书 <b>${escapeHtml(s.ssl)}</b> · 强制HTTPS ${s.httpsOnly ? '开' : '关'}`
    : '当前状态：未部署 SSL（HTTP 访问）';
  $('#ssl-force').checked = !!s.httpsOnly;
  $('#ssl-key').value = '';
  $('#ssl-pem').value = '';
  // 证书夹下拉
  const sel = $('#ssl-cert-select');
  sel.innerHTML = '<option value="">-- 从证书夹选择证书 --</option>';
  try {
    sslCerts = await inv('ssl_cert_list');
    sslCerts.forEach(c => {
      const o = document.createElement('option');
      o.value = c.name;
      o.textContent = `${c.name}（${(c.domains || []).join(' ')} · 至 ${c.notAfter || '--'}）`;
      sel.appendChild(o);
    });
    // 当前站点已部署的证书默认选中
    if (s.ssl && sslCerts.some(c => c.name === s.ssl)) sel.value = s.ssl;
    if (s.ssl && s.ssl !== '?') {
      // 回显已部署证书内容，方便查看/续签替换
      const raw = await inv('ssl_cert_read', { name: s.ssl });
      $('#ssl-pem').value = raw.split('__LP_KEY__')[0].replace('__LP_PEM__', '').trim();
      $('#ssl-key').value = (raw.split('__LP_KEY__')[1] || '').replace('__LP_END__', '').trim();
    }
  } catch (e) { /* 证书夹为空或读取失败不阻塞 */ }
}

/// 保存并部署：粘贴了 KEY/PEM 时先存证书夹（名称取主域名），再部署
async function saveSiteSsl(btn) {
  const inv = T();
  if (!inv || !settingsSite) return;
  const keyTxt = $('#ssl-key').value.trim();
  const pemTxt = $('#ssl-pem').value.trim();
  const selName = $('#ssl-cert-select').value;
  const force = $('#ssl-force').checked;

  if (!selName && (!pemTxt || !keyTxt)) {
    await uiAlert('请先从证书夹选择证书，或粘贴 KEY 和 PEM 内容');
    return;
  }

  let certName = selName;
  try {
    if (pemTxt && keyTxt) {
      // 新粘贴内容：证书名自动取站点主域名（非法字符转连字符），同名覆盖
      certName = slug((settingsSite.domains && settingsSite.domains[0]) || settingsSite.name);
      await inv('ssl_cert_add', { name: certName, certPem: pemTxt, keyPem: keyTxt });
    }
    if (!certName) { await uiAlert('请选择要部署的证书'); return; }
    const msg = await inv('site_ssl_deploy', { name: settingsSite.name, certName, forceHttps: force });
    await uiAlert(msg);
    await loadSites();
    await loadSslTab();
  } catch (e) {
    await uiAlert('部署失败：' + e);
  }
}

function slug(s) { return (s || 'cert').toLowerCase().replace(/[^a-z0-9_-]/g, '-').replace(/^-+|-+$/g, '').slice(0, 64) || 'cert'; }

async function closeSiteSsl(btn) {
  const inv = T();
  if (!inv || !settingsSite) return;
  if (!(await uiConfirm(`确定关闭站点 ${settingsSite.name} 的 SSL 吗？\n\nHTTPS 将停止访问，HTTP 恢复正常。`))) return;
  try {
    const msg = await inv('site_ssl_close', { name: settingsSite.name });
    await uiAlert(msg);
    await loadSites();
    await loadSslTab();
  } catch (e) {
    await uiAlert('关闭失败：' + e);
  }
}

// ---- 证书夹弹窗 ----
let certFilter = 'all';
const certSel = new Set();   // 勾选的证书名
let acmeEntries = [];        // acme.sh 续签记录（mainDomain 命中的证书可手动续签）

async function openSslCerts() {
  $('#ssl-cert-form').hidden = true;
  $('#ssl-certs-modal').hidden = false;
  await loadSslCerts();
  loadAcmeInfo();
  // 已有申请/续签任务在后台跑：重新打开进度弹窗
  const inv = T();
  if (inv) {
    try {
      const st = await inv('ssl_acme_status');
      if (st.running) { $('#ssl-issue-progress-modal').hidden = false; pollSslIssue(); }
    } catch (_) {}
  }
}

function certBadge(c) {
  const d = Number(c.leftDays) || 0;
  if (c.expired) return '<span class="ssl-badge expired">已过期</span>';
  if (d <= 30) return `<span class="ssl-badge soon">剩 ${d} 天</span>`;
  return `<span class="ssl-badge ok">有效</span>`;
}

function filteredCerts() {
  return sslCerts.filter(c => {
    if (certFilter === 'valid') return !c.expired && (Number(c.leftDays) || 0) > 30;
    if (certFilter === 'soon') return !c.expired && (Number(c.leftDays) || 0) <= 30;
    if (certFilter === 'expired') return c.expired;
    return true;
  });
}

function renderSslCerts() {
  const tbody = $('#ssl-certs-tbody');
  const list = filteredCerts();
  tbody.innerHTML = list.map(c => {
    const nm = escapeHtml(c.name);
    const canRenew = acmeEntries.some(e => e.mainDomain === c.name);
    const sel = certSel.has(c.name);
    return `<tr>
      <td class="fm-check"><input type="checkbox" class="sc-check" data-name="${nm}" ${sel ? 'checked' : ''} /></td>
      <td class="fm-nametext">${nm}</td>
      <td>${certBadge(c)}</td>
      <td class="fm-nametext" title="${escapeHtml((c.domains || []).join(' '))}">${escapeHtml((c.domains || []).join(' ') || '--')}</td>
      <td>${escapeHtml(c.issuer || '--')}</td>
      <td class="fm-time">${escapeHtml(c.notAfter || '--')}</td>
      <td class="fm-ops">
        ${canRenew ? `<button class="sc-renew" data-name="${nm}">续签</button>` : ''}
        <button class="sc-dl" data-name="${nm}">下载</button>
        <button class="sc-del op-del" data-name="${nm}">删除</button>
      </td>
    </tr>`;
  }).join('') || '';
  $('#ssl-certs-empty').hidden = list.length > 0;
  $('#ssl-certs-empty').textContent = sslCerts.length === 0
    ? '证书夹为空，点击「添加证书」粘贴 KEY 和 PEM，或「申请证书」自动签发'
    : '当前筛选条件下没有证书';
  $('#ssl-cert-batch-del').textContent = certSel.size ? `删除选中(${certSel.size})` : '删除选中';
  tbody.querySelectorAll('.sc-check').forEach(b => b.addEventListener('change', (ev) => {
    if (ev.target.checked) certSel.add(b.dataset.name); else certSel.delete(b.dataset.name);
    $('#ssl-cert-batch-del').textContent = certSel.size ? `删除选中(${certSel.size})` : '删除选中';
  }));
  tbody.querySelectorAll('.sc-dl').forEach(b => b.addEventListener('click', () => downloadCert(b.dataset.name)));
  tbody.querySelectorAll('.sc-del').forEach(b => b.addEventListener('click', (ev) => deleteCert(b.dataset.name, ev.currentTarget)));
  tbody.querySelectorAll('.sc-renew').forEach(b => b.addEventListener('click', (ev) => renewCert(b.dataset.name, ev.currentTarget)));
}

async function loadSslCerts() {
  const inv = T();
  if (!inv) return;
  const tbody = $('#ssl-certs-tbody');
  tbody.innerHTML = '<tr><td colspan="7"><div class="fm-loading">加载中...</div></td></tr>';
  try {
    sslCerts = await inv('ssl_cert_list');
    certSel.clear();
    renderSslCerts();
  } catch (e) {
    tbody.innerHTML = `<tr><td colspan="7"><div class="fm-loading">读取失败：${escapeHtml(String(e))}</div></td></tr>`;
    $('#ssl-certs-empty').hidden = true;
  }
}

/// 证书夹顶部：acme.sh / 自动续签状态
async function loadAcmeInfo() {
  const inv = T();
  const el = $('#ssl-acme-info');
  if (!inv || !el) return;
  try {
    const st = await inv('ssl_acme_status');
    acmeEntries = st.entries || [];
    el.textContent = st.installed
      ? `自动续签：acme.sh 已安装 · 定时任务${st.cronOk ? '正常' : '未检测到（服务器可能未启用 cron）'} · 共 ${acmeEntries.length} 条续签记录`
      : '自动续签：尚未安装 acme.sh，点击「申请证书」会自动安装并配置定时任务';
    renderSslCerts(); // 刷新续签按钮可见性
  } catch (e) {
    acmeEntries = [];
    el.textContent = '';
  }
}

/// 解析 openssl 到期时间（如 "Dec 28 23:59:59 2026 GMT"）计算剩余天数（备用，服务器端已直接返回 leftDays）
function certDaysLeft(s) {
  if (!s) return -1;
  const t = Date.parse(s);
  if (isNaN(t)) return -1;
  return Math.ceil((t - Date.now()) / 86400000);
}

function openCertForm() {
  $('#sc-name').value = '';
  $('#sc-key').value = '';
  $('#sc-pem').value = '';
  $('#ssl-cert-form').hidden = false;
}

async function saveCert(btn) {
  const inv = T();
  if (!inv) return;
  const name = $('#sc-name').value.trim();
  const pem = $('#sc-pem').value.trim();
  const key = $('#sc-key').value.trim();
  if (!name) { await uiAlert('请填写证书名称'); return; }
  if (!pem || !key) { await uiAlert('请粘贴 KEY 和 PEM 内容'); return; }
  const old = btn.innerHTML;
  btn.disabled = true; btn.innerHTML = '<span class="btn-spin"></span>执行中...';
  try {
    const msg = await inv('ssl_cert_add', { name, certPem: pem, keyPem: key });
    await uiAlert(msg);
    $('#ssl-cert-form').hidden = true;
    await loadSslCerts();
  } catch (e) {
    await uiAlert('保存失败：' + e);
  } finally {
    btn.disabled = false; btn.innerHTML = old;
  }
}

async function deleteCert(name, btn) {
  const inv = T();
  if (!inv) return;
  if (!(await uiConfirm(`确定删除证书「${name}」吗？\n\n正在被站点使用的证书会自动跳过。`))) return;
  await siteAction(() => inv('ssl_cert_delete', { names: [name] }), btn);
  certSel.clear();
  await loadSslCerts();
}

/// 批量删除勾选的证书（被站点引用的自动跳过并在结果中说明）
async function deleteSelectedCerts(btn) {
  const inv = T();
  if (!inv) return;
  const names = [...certSel];
  if (!names.length) { await uiAlert('请先勾选要删除的证书'); return; }
  if (!(await uiConfirm(`确定删除选中的 ${names.length} 个证书吗？\n\n${names.join('\n')}\n\n被站点引用的证书会自动跳过。`))) return;
  await siteAction(() => inv('ssl_cert_delete', { names }), btn);
  certSel.clear();
  await loadSslCerts();
}

// ---- 申请证书（acme.sh + Let's Encrypt） ----
async function openSslIssue() {
  const inv = T();
  if (!inv) return;
  const sel = $('#issue-site');
  sel.innerHTML = sites.map(s =>
    `<option value="${escapeHtml(s.name)}">${escapeHtml(s.name)}（${s.kind === 'proxy' ? '反向代理' : 'HTML'}）</option>`
  ).join('') || '<option value="">（无站点）</option>';
  sel.onchange = prefillIssueDomains;
  $('#ssl-cert-form').hidden = true;
  $('#ssl-issue-modal').hidden = false;
  prefillIssueDomains();
}

function prefillIssueDomains() {
  const s = sites.find(x => x.name === $('#issue-site').value);
  $('#issue-domains').value = s ? (s.domains || []).join('\n') : '';
}

async function startSslIssue(btn) {
  const inv = T();
  if (!inv) return;
  const site = $('#issue-site').value;
  const domains = $('#issue-domains').value.trim();
  const email = $('#issue-email').value.trim();
  if (!site) { await uiAlert('请选择用于验证的站点'); return; }
  if (!domains) { await uiAlert('请填写域名（每行一个，第一个为主域名）'); return; }
  const old = btn.innerHTML;
  btn.disabled = true; btn.innerHTML = '<span class="btn-spin"></span>启动中...';
  try {
    await inv('ssl_cert_issue', { site, domains, email });
    $('#ssl-issue-modal').hidden = true;
    $('#ssl-issue-progress-title').textContent = '证书申请进度';
    $('#ssl-issue-log').textContent = '任务已启动：安装 acme.sh → 申请证书 → 保存到证书夹...\n';
    $('#ssl-issue-progress-modal').hidden = false;
    pollSslIssue();
  } catch (e) {
    await uiAlert('启动失败：' + e);
  } finally {
    btn.disabled = false; btn.innerHTML = old;
  }
}

/// 手动立即续签（acme.sh 定时任务平时自动续签，这里是补签入口）
async function renewCert(name, btn) {
  const inv = T();
  if (!inv) return;
  if (!(await uiConfirm(`立即续签证书「${name}」吗？\n\n签发时记录的域名不变，续签后自动写回证书夹并重载 nginx。`))) return;
  try {
    await inv('ssl_acme_renew', { mainDomain: name });
    $('#ssl-issue-progress-title').textContent = `证书续签进度【${name}】`;
    $('#ssl-issue-log').textContent = '续签任务已启动...\n';
    $('#ssl-issue-progress-modal').hidden = false;
    pollSslIssue();
  } catch (e) {
    await uiAlert('启动续签失败：' + e);
  }
}

let sslIssuePolling = null;
function pollSslIssue() {
  clearInterval(sslIssuePolling);
  sslIssuePolling = setInterval(async () => {
    const inv = T(true);
    if (!inv) { clearInterval(sslIssuePolling); return; }
    let st;
    try { st = await inv('ssl_acme_status'); }
    catch (_) { return; } // 偶发网络抖动，下一轮再取
    $('#ssl-issue-log').textContent = st.logTail || '执行中...';
    $('#ssl-issue-log').scrollTop = $('#ssl-issue-log').scrollHeight;
    if (!st.running) {
      clearInterval(sslIssuePolling);
      $('#ssl-issue-progress-title').textContent = st.success ? '✅ 完成，已自动续签/保存到证书夹' : '❌ 失败';
      loadAcmeInfo();
      loadSslCerts();
    }
  }, 2500);
}

/// 下载证书内容到本地（key + pem 打包为一个文本，方便另存）
async function downloadCert(name) {
  const inv = T();
  if (!inv) return;
  try {
    const raw = await inv('ssl_cert_read', { name });
    const blob = new Blob([raw.split('__LP_KEY__')[0].replace('__LP_PEM__', '').trim() + '\n'], { type: 'text/plain' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = name + '.pem';
    a.click();
    URL.revokeObjectURL(a.href);
  } catch (e) {
    await uiAlert('下载失败：' + e);
  }
}

// ---------------------------------------------------------------- 站点路径级反向代理
let proxyRules = [];
let editingProxyIdx = -1;

async function loadProxyRules() {
  const inv = T();
  if (!inv || !settingsSite) return;
  if (settingsSite.kind !== 'html') {
    $('#proxy-tbody').innerHTML = '';
    $('#proxy-empty').hidden = false;
    $('#proxy-empty').textContent = '反向代理站点为整站转发，无需配置路径级代理';
    return;
  }
  try {
    proxyRules = (await inv('site_proxy_list', { name: settingsSite.name })) || [];
  } catch (e) {
    console.error('[Lpanel] 读取代理规则失败:', e);
    proxyRules = [];
    await uiAlert('读取反向代理规则失败：' + e);
  }
  renderProxyTable();
}

function renderProxyTable() {
  const tbody = $('#proxy-tbody');
  const esc = (v) => escapeHtml(String(v == null ? '' : v));
  tbody.innerHTML = proxyRules.map((r, i) => {
    const cache = r.cache ? `开启 ${r.cacheMinutes} 分钟` : '关闭';
    const state = r.enabled
      ? '<span class="st-state"><i class="dot green"></i>运行中</span>'
      : '<span class="st-state"><i class="dot orange"></i>已停用</span>';
    return `<tr>
      <td>${esc(r.name)}</td>
      <td>${esc(r.path)}</td>
      <td class="st-path" title="${esc(r.target)}">${esc(r.target)}</td>
      <td>${cache}</td>
      <td>${state}</td>
      <td class="fm-ops">
        <button class="px-toggle" data-i="${i}">${r.enabled ? '停用' : '启用'}</button>
        <button class="px-edit" data-i="${i}">编辑</button>
        <button class="px-conf" data-i="${i}">配置</button>
        <button class="px-del op-del" data-i="${i}">删除</button>
      </td>
    </tr>`;
  }).join('');
  $('#proxy-empty').hidden = proxyRules.length > 0;
  tbody.querySelectorAll('.px-toggle').forEach(b => b.addEventListener('click', () => toggleProxyRule(Number(b.dataset.i), b)));
  tbody.querySelectorAll('.px-edit').forEach(b => b.addEventListener('click', () => openProxyRule(Number(b.dataset.i))));
  tbody.querySelectorAll('.px-conf').forEach(b => b.addEventListener('click', () => openProxyConf(Number(b.dataset.i))));
  tbody.querySelectorAll('.px-del').forEach(b => b.addEventListener('click', (ev) => deleteProxyRule(Number(b.dataset.i), ev.currentTarget)));
}

function openProxyRule(idx) {
  editingProxyIdx = idx;
  const r = idx >= 0 ? proxyRules[idx] : {
    name: '', enabled: true, cache: false, advanced: false,
    cacheMinutes: 1, path: '', target: '', host: '$http_host', replacements: [],
  };
  $('#proxy-rule-title').textContent = idx >= 0 ? `修改反向代理【${r.name}】` : '添加反向代理';
  $('#pr-name').value = r.name || '';
  $('#pr-cache-min').value = r.cache ? (r.cacheMinutes || 1) : '';
  $('#pr-path').value = r.path || '';
  $('#pr-target').value = r.target || '';
  $('#pr-host').value = r.host || '$http_host';
  $('#pr-reps').innerHTML = '';
  (r.replacements || []).forEach(x => addRepRow(x.from, x.to));
  $('#proxy-rule-modal').hidden = false;
}

function addRepRow(from = '', to = '') {
  const row = el('div', 'form-row pr-rep-row');
  row.innerHTML = '<input type="text" class="rep-from" placeholder="原内容" value="' + escapeHtml(from) + '" />'
    + '<span class="pr-arrow">→</span>'
    + '<input type="text" class="rep-to" placeholder="替换为" value="' + escapeHtml(to) + '" />'
    + '<button type="button" class="top-btn rep-del">删除</button>';
  row.querySelector('.rep-del').addEventListener('click', () => row.remove());
  $('#pr-reps').appendChild(row);
}

async function saveProxyRules(btn, msg) {
  const inv = T();
  if (!inv || !settingsSite) return false;
  const backup = JSON.parse(JSON.stringify(proxyRules));
  const old = btn ? btn.innerHTML : '';
  if (btn) { btn.disabled = true; btn.innerHTML = '<span class="btn-spin"></span>执行中...'; }
  try {
    const res = await inv('site_proxy_save', { name: settingsSite.name, rules: proxyRules });
    await uiAlert(msg || res);
    await loadProxyRules();
    return true;
  } catch (e) {
    proxyRules = backup;
    renderProxyTable();
    await uiAlert('保存失败：' + e);
    return false;
  } finally {
    if (btn) { btn.disabled = false; btn.innerHTML = old; }
  }
}

async function saveProxyRule(btn) {
  const name = $('#pr-name').value.trim();
  const path = $('#pr-path').value.trim();
  const target = $('#pr-target').value.trim();
  const host = $('#pr-host').value.trim();
  if (!name || !path || !target || !host) { await uiAlert('代理名称、代理目录、目标 URL、发送域名都要填写'); return; }
  if (!path.startsWith('/')) { await uiAlert('代理目录需以 / 开头，如 /api/'); return; }
  const reps = Array.from(document.querySelectorAll('#pr-reps .pr-rep-row')).map(row => ({
    from: row.querySelector('.rep-from').value,
    to: row.querySelector('.rep-to').value,
  })).filter(r => r.from.trim());
  if (reps.length > 3) { await uiAlert('内容替换最多 3 条'); return; }
  const minutes = Number($('#pr-cache-min').value) || 0;
  const prev = editingProxyIdx >= 0 ? (proxyRules[editingProxyIdx] || {}) : {};
  const rule = {
    name, path, target, host,
    enabled: prev.enabled !== undefined ? prev.enabled : true, // 启停由列表操作，编辑时保留
    cache: minutes > 0,
    advanced: !!prev.advanced,
    cacheMinutes: minutes,
    replacements: reps,
  };
  if (editingProxyIdx >= 0) proxyRules[editingProxyIdx] = rule;
  else proxyRules.push(rule);
  if (await saveProxyRules(btn, '反向代理规则已保存')) $('#proxy-rule-modal').hidden = true;
}

async function toggleProxyRule(idx, btn) {
  const r = proxyRules[idx];
  if (!r) return;
  r.enabled = !r.enabled;
  await saveProxyRules(btn, `规则「${r.name}」已${r.enabled ? '启用' : '停用'}`);
}

async function deleteProxyRule(idx, btn) {
  const r = proxyRules[idx];
  if (!r || !(await uiConfirm(`确定删除反向代理「${r.name}」吗？`))) return;
  proxyRules.splice(idx, 1);
  await saveProxyRules(btn, '反向代理规则已删除');
}

/// 直接编辑单条规则生成的 location 配置（对应 conf 中 LPANEL-PROXY-RULE 标记后的内容）
let proxyConfRule = ''; // 当前打开配置编辑弹窗的规则名

async function openProxyConf(idx) {
  const inv = T();
  const r = proxyRules[idx];
  if (!inv || !settingsSite || !r) return;
  if (!r.enabled) { await uiAlert(`规则「${r.name}」已停用，请先启用后再编辑配置`); return; }
  proxyConfRule = r.name;
  $('#proxy-conf-title').textContent = `规则配置文件【${r.name}】`;
  $('#proxy-conf-text').value = '加载中...';
  $('#proxy-conf-modal').hidden = false;
  try {
    $('#proxy-conf-text').value = await inv('site_proxy_rule_conf', { name: settingsSite.name, ruleName: r.name });
  } catch (e) {
    $('#proxy-conf-modal').hidden = true;
    await uiAlert('读取规则配置失败：' + e);
  }
}

async function saveProxyConf(btn) {
  const inv = T();
  if (!inv || !settingsSite || !proxyConfRule) return;
  const old = btn.innerHTML;
  btn.disabled = true; btn.innerHTML = '<span class="btn-spin"></span>执行中...';
  try {
    const msg = await inv('site_proxy_save_rule_conf', {
      name: settingsSite.name,
      ruleName: proxyConfRule,
      content: $('#proxy-conf-text').value,
    });
    await uiAlert(msg);
    $('#proxy-conf-modal').hidden = true;
    await loadProxyRules();
  } catch (e) {
    await uiAlert('保存失败：' + e);
  } finally {
    btn.disabled = false; btn.innerHTML = old;
  }
}

// ---------------------------------------------------------------- 网站文件管理
let fmRel = '';       // 当前目录（站点根目录下的相对路径）
let fmBusy = false;   // 上传中防重入

function fmPath(rel) { return fmRel ? fmRel + '/' + rel : rel; }

function fmtSize(n) {
  if (!n) return '—';
  if (n < 1024) return n + ' B';
  if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
  return (n / 1048576).toFixed(2) + ' MB';
}

async function loadFileList(rel) {
  const inv = T();
  if (!inv || !settingsSite) return;
  if (settingsSite.kind === 'proxy') {
    fmRel = '';
    $('#fm-crumb').innerHTML = '<span class="fm-crumb-sep">反向代理站点无本地文件目录</span>';
    $('#fm-tbody').innerHTML = '<tr><td colspan="4" class="fm-loading">反向代理站点没有本地网站目录，文件在后端服务上管理</td></tr>';
    $('#fm-empty').hidden = true;
    return;
  }
  fmRel = rel || '';
  const crumb = $('#fm-crumb');
  const parts = fmRel ? fmRel.split('/') : [];
  crumb.innerHTML = '<button class="fm-crumb-btn" data-rel="">网站根目录</button>' +
    parts.map((p, i) => `<span class="fm-crumb-sep">/</span><button class="fm-crumb-btn" data-rel="${escapeHtml(parts.slice(0, i + 1).join('/'))}">${escapeHtml(p)}</button>`).join('');
  crumb.querySelectorAll('.fm-crumb-btn').forEach(b => b.addEventListener('click', () => loadFileList(b.dataset.rel)));

  const tbody = $('#fm-tbody');
  tbody.innerHTML = '<tr><td colspan="4" class="fm-loading">加载中...</td></tr>';
  try {
    const list = await inv('site_files_list', { site: settingsSite.name, rel: fmRel });
    tbody.innerHTML = '';
    $('#fm-empty').hidden = list.length > 0;
    for (const f of list) {
      const path = fmPath(f.name);
      const tr = document.createElement('tr');
      tr.innerHTML = `<td class="fm-name">${f.is_dir ? '<span class="fm-icon dir">📁</span>' : '<span class="fm-icon">📄</span>'}<span class="fm-nametext" title="${escapeHtml(f.name)}">${escapeHtml(f.name)}</span></td>
        <td class="fm-size">${f.is_dir ? '—' : fmtSize(f.size)}</td>
        <td class="fm-time">${escapeHtml(f.mtime || '')}</td>
        <td class="fm-ops">${f.is_dir
          ? '<button class="op-set" data-open="' + escapeHtml(path) + '">进入</button><button class="op-del" data-del="' + escapeHtml(path) + '">删除</button>'
          : '<button class="op-set" data-edit="' + escapeHtml(path) + '">编辑</button><button class="op-set" data-down="' + escapeHtml(path) + '">下载</button><button class="op-del" data-del="' + escapeHtml(path) + '">删除</button>'}</td>`;
      tbody.appendChild(tr);
    }
    tbody.querySelectorAll('[data-open]').forEach(b => b.addEventListener('click', () => loadFileList(b.dataset.open)));
    tbody.querySelectorAll('[data-del]').forEach(b => b.addEventListener('click', () => fmDelete(b.dataset.del)));
    tbody.querySelectorAll('[data-down]').forEach(b => b.addEventListener('click', () => fmDownload(b.dataset.down)));
    tbody.querySelectorAll('[data-edit]').forEach(b => b.addEventListener('click', () => fmOpenEditor(b.dataset.edit)));
  } catch (e) {
    tbody.innerHTML = `<tr><td colspan="4" class="fm-loading">加载失败：${escapeHtml(String(e))}</td></tr>`;
  }
}

async function fmDelete(path) {
  if (!(await uiConfirm(`确定删除 ${path} 吗？\n（目录会连同其中所有文件一起删除，不可恢复）`))) return;
  const inv = T();
  if (!inv) return;
  try {
    await inv('site_file_delete', { site: settingsSite.name, rel: path });
    await loadFileList(fmRel);
  } catch (e) { await uiAlert('删除失败：' + e); }
}

async function fmDownload(path) {
  const inv = T();
  if (!inv) return;
  try {
    const b64 = await inv('site_file_download', { site: settingsSite.name, rel: path });
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    const blob = new Blob([bytes], { type: 'application/octet-stream' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = path.split('/').pop() || 'download';
    document.body.appendChild(a);
    a.click();
    setTimeout(() => { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
  } catch (e) { await uiAlert('下载失败：' + e); }
}

async function fmOpenEditor(path) {
  const inv = T();
  if (!inv) return;
  $('#file-edit-title').textContent = `编辑文件 [${path}]`;
  $('#file-edit-text').value = '加载中...';
  $('#file-edit-modal').hidden = false;
  try {
    const txt = await inv('site_file_read_text', { site: settingsSite.name, rel: path });
    $('#file-edit-text').value = txt;
    $('#file-edit-text').dataset.path = path;
  } catch (e) {
    $('#file-edit-text').value = '读取失败：' + e;
    $('#file-edit-text').dataset.path = '';
  }
}

// 文件转 base64（FileReader）
function fileToB64(file) {
  return new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onload = () => resolve(String(r.result).split(',')[1] || '');
    r.onerror = () => reject(new Error('读取本地文件失败：' + file.name));
    r.readAsDataURL(file);
  });
}

async function fmUploadFiles(files) {
  const inv = T();
  if (!inv || fmBusy || !settingsSite || !files.length) return;
  fmBusy = true;
  const btn = $('#fm-upload');
  const old = btn.innerHTML;
  btn.disabled = true;
  let ok = 0, fail = [];
  for (const file of files) {
    btn.innerHTML = `<span class="btn-spin"></span>${ok + fail.length + 1}/${files.length}`;
    try {
      if (file.size > 10 * 1024 * 1024) throw new Error('超过 10MB 上限');
      const b64 = await fileToB64(file);
      await inv('site_file_upload', { site: settingsSite.name, rel: fmRel, name: file.name, contentB64: b64 });
      ok++;
    } catch (e) { fail.push(`${file.name}：${e}`); }
  }
  btn.disabled = false;
  btn.innerHTML = old;
  fmBusy = false;
  await loadFileList(fmRel);
  if (fail.length) await uiAlert(`上传完成 ${ok} 个，失败 ${fail.length} 个：\n` + fail.join('\n'));
  else await uiAlert(`成功上传 ${ok} 个文件`);
}

async function deleteSite(name) {
  if (!(await uiConfirm(`确定删除站点 ${name} 吗？`))) return;
  const removeRoot = await uiConfirm(`是否同时删除网站根目录？\n（HTML 项目为 /Lpanel/wwwroot/${name}，确定=删除，取消=保留）`);
  const inv = T();
  if (!inv) return;
  await siteAction(() => inv('site_delete', { name, removeRoot }));
}

// ---------------------------------------------------------------- 交互绑定
function bindEvents() {
  // 服务器：下拉切换 / 弹窗 / 认证方式
  $('#server-trigger').addEventListener('click', (e) => {
    e.stopPropagation();
    const dd = $('#server-dropdown');
    dd.hidden = !dd.hidden;
    if (!dd.hidden) renderServerList();
  });
  $('#btn-add-server').addEventListener('click', (e) => { e.stopPropagation(); openServerModal(); });
  $('#btn-edit-server').addEventListener('click', (e) => {
    e.stopPropagation();
    const s = currentServer();
    if (s) openServerModal(s);
  });
  $('#conn-add').addEventListener('click', () => openServerModal());
  $('#btn-disconnect').addEventListener('click', (e) => { e.stopPropagation(); disconnect(); });
  $('#modal-cancel').addEventListener('click', () => { $('#server-modal').hidden = true; });
  $('#modal-save').addEventListener('click', saveServer);
  $('#srv-auth').addEventListener('change', updateAuthFields);
  $('#srv-key-source').addEventListener('change', updateAuthFields);
  $('#srv-key-browse').addEventListener('click', () => $('#srv-key-file').click());
  $('#srv-key-file').addEventListener('change', (e) => {
    const f = e.target.files && e.target.files[0];
    if (f) $('#srv-key-path').value = f.path || f.name;
  });
  document.addEventListener('click', (e) => {
    if (!$('#server-switch').contains(e.target)) $('#server-dropdown').hidden = true;
  });

  $('#btn-reboot').addEventListener('click', async () => {
    if (!window.__TAURI__) { await uiAlert('需要桌面应用环境'); return; }
    if (!connected) { await uiAlert('请先连接服务器'); return; }
    const s = currentServer();
    if (!await uiConfirm(`确定重启服务器「${displayName(s)}」吗？\n\n重启期间所有服务将中断、SSH 会断开，通常需要 1-2 分钟后才能重新连接。`)) return;
    const inv = T();
    if (!inv) return;
    try {
      await inv('server_reboot');
      await uiAlert('重启命令已下发，服务器正在重启。\n\n请等待约 1-2 分钟，再从连接页重新连接。');
      disconnect();
    } catch (e) { await uiAlert('重启失败：' + e); }
  });
  $('#btn-theme').addEventListener('click', () => {
    document.body.classList.toggle('dark');
    const dark = document.body.classList.contains('dark');
    localStorage.setItem('lpanel-theme', dark ? 'dark' : 'light');
    renderCurrent();
  });
  document.querySelector('.side-tool').addEventListener('click', () => $('#sidebar').classList.toggle('collapsed'));
  document.querySelectorAll('.tab').forEach(tab => {
    tab.addEventListener('click', () => {
      document.querySelectorAll('.tab').forEach(t => t.classList.remove('active'));
      tab.classList.add('active');
      const isIo = tab.dataset.tab === 'io';
      $('#net-select').hidden = isIo;
      $('#disk-select').hidden = !isIo;
      $('#stat-extra1-wrap').hidden = isIo;
      $('#stat-extra2-wrap').hidden = isIo;
      renderCurrent();
    });
  });
  $('#net-select').addEventListener('change', (e) => { selectedIface = e.target.value; renderCurrent(); });
  $('#disk-select').addEventListener('change', (e) => { selectedDisk = e.target.value; renderCurrent(); });

  // 仪表盘刷新控制
  $('#btn-refresh').addEventListener('click', refreshData);
  $('#refresh-interval').addEventListener('change', (e) => {
    refreshMs = parseInt(e.target.value, 10) || 5000;
    if (connected) startRefresh();
  });

  // 网站页：添加项目下拉 / nginx 控制 / 弹窗
  $('#btn-add-site').addEventListener('click', (e) => {
    e.stopPropagation();
    $('#add-site-menu').hidden = !$('#add-site-menu').hidden;
  });
  document.addEventListener('click', (e) => {
    if (!$('#add-site-wrap').contains(e.target)) $('#add-site-menu').hidden = true;
  });
  document.querySelectorAll('#add-site-menu button').forEach(b => {
    b.addEventListener('click', () => {
      $('#add-site-menu').hidden = true;
      if (b.dataset.kind === 'html') $('#site-html-modal').hidden = false;
      else $('#site-proxy-modal').hidden = false;
    });
  });
  // 通用弹窗关闭
  document.querySelectorAll('[data-close]').forEach(b => {
    b.addEventListener('click', () => { $('#' + b.dataset.close).hidden = true; });
  });
  // 弹窗点遮罩关闭
  document.querySelectorAll('.modal-mask').forEach(m => {
    m.addEventListener('click', (e) => { if (e.target === m) m.hidden = true; });
  });

  $('#html-save').addEventListener('click', async () => {
    const inv = T();
    if (!inv) { await uiAlert('浏览器预览无后端，需在桌面应用中操作'); return; }
    siteAction(() => inv('site_add_html', {
      name: $('#html-name').value.trim(),
      domains: $('#html-domains').value,
      note: $('#html-note').value,
    })).then(() => { $('#site-html-modal').hidden = true; });
  });
  $('#proxy-save').addEventListener('click', async () => {
    const inv = T();
    if (!inv) { await uiAlert('浏览器预览无后端，需在桌面应用中操作'); return; }
    const isUnix = $('#proxy-target-type').value === 'unix';
    siteAction(() => inv('site_add_proxy', {
      name: $('#proxy-name').value.trim(),
      domains: $('#proxy-domains').value,
      target: isUnix ? $('#proxy-target').value.trim() : $('#proxy-target').value.trim(),
      hostHeader: $('#proxy-host').value.trim() || '$http_host',
      note: $('#proxy-note').value,
    })).then(() => { $('#site-proxy-modal').hidden = true; });
  });
  $('#proxy-target-type').addEventListener('change', (e) => {
    $('#proxy-target').placeholder = e.target.value === 'unix' ? '/tmp/panel.sock' : 'http://127.0.0.1:8060';
  });

  // nginx 服务控制
  document.querySelectorAll('#nginx-actions [data-nginx]').forEach(b => {
    b.addEventListener('click', () => {
      const inv = T();
      if (!inv) return;
      const action = b.dataset.nginx;
      siteAction(() => inv('nginx_service', { action }), b);
    });
  });
  $('#btn-nginx-install').addEventListener('click', () => startNginxInstall($('#btn-nginx-install')));
  $('#btn-nginx-upgrade').addEventListener('click', () => startNginxInstall($('#btn-nginx-upgrade')));
  $('#btn-nginx-uninstall').addEventListener('click', async () => {
    if (!(await uiConfirm('确定卸载 Lpanel 独立版 Nginx 吗？\n\n· 停止 nginx 服务、取消开机自启并删除 /Lpanel/nginx\n· 配置自动备份到 /Lpanel/nginx-conf-backup\n· /Lpanel/wwwroot 下的站点文件保留，卸载后网站停止服务'))) return;
    const inv = T();
    if (!inv) return;
    siteAction(() => inv('nginx_uninstall'), $('#btn-nginx-uninstall'));
  });

  // 主配置文件
  $('#btn-main-conf').addEventListener('click', async () => {
    const inv = T();
    if (!inv) { await uiAlert('浏览器预览无后端，需在桌面应用中操作'); return; }
    $('#main-conf-text').value = '加载中...';
    $('#main-conf-modal').hidden = false;
    try {
      const full = await inv('read_main_conf');
      const [path, ...rest] = full.split('\n');
      $('#main-conf-title').textContent = `nginx 主配置 [${path.trim()}]`;
      $('#main-conf-text').value = rest.join('\n');
    } catch (e) {
      $('#main-conf-text').value = '读取失败：' + e;
    }
  });
  $('#main-conf-save').addEventListener('click', (ev) => {
    const inv = T();
    if (!inv) return;
    siteAction(() => inv('write_main_conf', { content: $('#main-conf-text').value }), ev.currentTarget)
      .then(() => { $('#main-conf-modal').hidden = true; });
  });

  // 站点设置弹窗：tab 切换与保存
  document.querySelectorAll('#settings-nav button').forEach(b => {
    b.addEventListener('click', () => showSettingsPane(b.dataset.tab));
  });
  $('#settings-domains-save').addEventListener('click', (ev) => {
    const inv = T();
    if (!inv || !settingsSite) return;
    siteAction(() => inv('site_set_domains', {
      name: settingsSite.name,
      domains: $('#settings-domains').value,
    }), ev.currentTarget).then(() => { $('#site-settings-modal').hidden = true; });
  });
  $('#settings-conf-save').addEventListener('click', (ev) => {
    const inv = T();
    if (!inv || !settingsSite) return;
    siteAction(() => inv('write_site_conf', {
      name: settingsSite.name,
      content: $('#settings-conf').value,
    }), ev.currentTarget).then(() => { $('#site-settings-modal').hidden = true; });
  });

  // 站点路径级反向代理
  $('#proxy-add').addEventListener('click', () => openProxyRule(-1));
  $('#proxy-refresh').addEventListener('click', () => loadProxyRules());
  $('#pr-add-rep').addEventListener('click', () => addRepRow());
  $('#pr-save').addEventListener('click', (ev) => saveProxyRule(ev.currentTarget));
  $('#proxy-conf-save').addEventListener('click', (ev) => saveProxyConf(ev.currentTarget));

  // SSL 证书夹与站点部署
  $('#ssl-save').addEventListener('click', (ev) => saveSiteSsl(ev.currentTarget));
  $('#ssl-close-btn').addEventListener('click', () => closeSiteSsl());
  $('#ssl-manage').addEventListener('click', () => openSslCerts());
  $('#btn-ssl-certs').addEventListener('click', () => openSslCerts());
  $('#ssl-cert-add').addEventListener('click', () => openCertForm());
  $('#ssl-cert-refresh').addEventListener('click', () => loadSslCerts());
  $('#ssl-cert-issue').addEventListener('click', () => openSslIssue());
  $('#issue-start').addEventListener('click', (ev) => startSslIssue(ev.currentTarget));
  $('#ssl-cert-filter').addEventListener('change', (ev) => { certFilter = ev.target.value; certSel.clear(); renderSslCerts(); });
  $('#ssl-cert-batch-del').addEventListener('click', (ev) => deleteSelectedCerts(ev.currentTarget));
  $('#sc-check-all').addEventListener('change', (ev) => {
    const list = filteredCerts();
    if (ev.target.checked) list.forEach(c => certSel.add(c.name)); else certSel.clear();
    renderSslCerts();
  });
  $('#sc-save').addEventListener('click', (ev) => saveCert(ev.currentTarget));
  $('#sc-cancel').addEventListener('click', () => { $('#ssl-cert-form').hidden = true; });

  // 文件管理：工具栏 / 拖放 / 编辑保存
  $('#fm-refresh').addEventListener('click', () => loadFileList(fmRel));
  $('#fm-up').addEventListener('click', () => {
    const idx = fmRel.lastIndexOf('/');
    loadFileList(idx < 0 ? '' : fmRel.slice(0, idx));
  });
  $('#fm-upload').addEventListener('click', () => $('#fm-file-input').click());
  $('#fm-file-input').addEventListener('change', (e) => {
    fmUploadFiles(Array.from(e.target.files));
    e.target.value = '';
  });
  $('#fm-newdir').addEventListener('click', async () => {
    const name = await uiPrompt('新建目录名称');
    if (!name || !settingsSite) return;
    const inv = T();
    if (!inv) return;
    try {
      await inv('site_file_mkdir', { site: settingsSite.name, rel: fmRel, name: name.trim() });
      await loadFileList(fmRel);
    } catch (e) { await uiAlert('创建失败：' + e); }
  });

  const drop = $('#fm-drop');
  let dragDepth = 0;
  drop.addEventListener('dragenter', (e) => { e.preventDefault(); dragDepth++; drop.classList.add('dragover'); });
  drop.addEventListener('dragover', (e) => { e.preventDefault(); e.dataTransfer.dropEffect = 'copy'; });
  drop.addEventListener('dragleave', (e) => { e.preventDefault(); if (--dragDepth <= 0) { dragDepth = 0; drop.classList.remove('dragover'); } });
  drop.addEventListener('drop', (e) => {
    e.preventDefault();
    dragDepth = 0;
    drop.classList.remove('dragover');
    fmUploadFiles(Array.from(e.dataTransfer.files));
  });

  $('#file-edit-save').addEventListener('click', async (ev) => {
    const path = $('#file-edit-text').dataset.path;
    if (!path || !settingsSite) return;
    const inv = T();
    if (!inv) return;
    const btn = ev.currentTarget;
    btn.disabled = true;
    btn.innerHTML = '<span class="btn-spin"></span>保存中...';
    try {
      const text = $('#file-edit-text').value;
      const b64 = btoa(unescape(encodeURIComponent(text))); // UTF-8 文本 → base64
      await inv('site_file_upload', { site: settingsSite.name, rel: path.split('/').slice(0, -1).join('/'), name: path.split('/').pop(), contentB64: b64 });
      $('#file-edit-modal').hidden = true;
      await uiAlert('文件已保存');
      if (!$('#pane-dir').hidden) await loadFileList(fmRel);
    } catch (e) { await uiAlert('保存失败：' + e); }
    finally { btn.disabled = false; btn.textContent = '保存'; }
  });
}

// ---------------------------------------------------------------- Docker 管理页
// 数据全部由后端 SSH 采集（docker CLI --format json），前端只做展示、筛选与操作转发
const esc = (v) => escapeHtml(String(v == null ? '' : v));

let dockerOverview = null;      // 总览缓存（含容器列表）
let dockerTab = 'overview';     // 当前子页签
let dockerLoadedTabs = {};      // 各子页签是否已加载过（惰性加载）

const D_STATE_LABEL = { running: '运行中', exited: '已停止', paused: '已暂停', created: '已创建', restarting: '重启中', dead: '异常', removing: '移除中' };

function dockerGoTab(tab) {
  dockerTab = tab;
  document.querySelectorAll('#docker-subnav button').forEach(b => b.classList.toggle('active', b.dataset.tab === tab));
  document.querySelectorAll('#page-docker .docker-pane').forEach(p => { p.hidden = p.id !== 'docker-pane-' + tab; });
  // 惰性加载：总览随 loadDockerPage 加载，其余子页签首次进入时拉取
  if (tab === 'containers' && !dockerLoadedTabs.containers) dockerLoadContainers();
  if (tab === 'images' && !dockerLoadedTabs.images) dockerLoadImages();
  if (tab === 'compose' && !dockerLoadedTabs.compose) dockerLoadCompose();
  if (tab === 'networks' && !dockerLoadedTabs.networks) dockerLoadNetworks();
  if (tab === 'volumes' && !dockerLoadedTabs.volumes) dockerLoadVolumes();
  if (tab === 'settings' && !dockerLoadedTabs.settings) dockerLoadSettings();
}

async function loadDockerPage() {
  const inv = T();
  if (!inv) return;
  const grid = $('#docker-ov-grid'), err = $('#docker-ov-error');
  grid.innerHTML = '<div class="fm-empty">加载中...</div>';
  err.hidden = true;
  dockerOverview = null;
  try {
    dockerOverview = await inv('docker_overview');
  } catch (e) {
    grid.innerHTML = '';
    err.textContent = '获取 Docker 信息失败：' + e;
    err.hidden = false;
    return;
  }
  dockerLoadedTabs = { overview: true };
  const ov = dockerOverview;
  if (!ov.dockerOk) {
    grid.innerHTML = '';
    err.textContent = ov.error || '服务器未安装 Docker';
    err.hidden = false;
    $('#docker-ct-grid').innerHTML = '';
    return;
  }
  // 资源概览 6 卡片
  const cells = [
    ['容器数量', `${ov.containersRunning}<i style="font-size:12px;color:var(--muted);font-style:normal"> / ${ov.containersTotal}</i>`, '运行中 / 总数'],
    ['编排数量', ov.composeTotal, 'Docker Compose 项目'],
    ['镜像数量', ov.imagesTotal, `占用空间${ov.imagesSize}`],
    ['网络数量', ov.networksTotal, '已创建的网络'],
    ['存储卷数量', ov.volumesTotal, `占用空间${ov.volumesSize}`],
    ['镜像仓库数量', ov.registriesTotal, '已配置的仓库'],
  ];
  grid.innerHTML = cells.map(([t, v, s]) =>
    `<div class="dock-ov-cell"><div class="dock-ov-k">${t}</div><div class="dock-ov-v">${v}</div><div class="dock-ov-s">${s}</div></div>`).join('');

  dockerRenderContainerCards();
}

function dockerFilteredContainers() {
  const ov = dockerOverview;
  if (!ov) return [];
  const state = $('#docker-state-filter').value;
  const kw = $('#docker-search').value.trim().toLowerCase();
  return ov.containers.filter(c =>
    (!state || c.state === state) &&
    (!kw || c.name.toLowerCase().includes(kw) || c.image.toLowerCase().includes(kw)));
}

function dockerStateDot(state) {
  const cls = state === 'running' ? 'green' : (state === 'paused' ? 'orange' : 'red');
  return `<span class="dot ${cls}"></span>`;
}

function dockerRenderContainerCards() {
  const grid = $('#docker-ct-grid'), empty = $('#docker-ct-empty');
  const list = dockerFilteredContainers();
  grid.innerHTML = list.map(c => `
    <div class="dock-ct-card">
      <div class="dock-ct-head"><span class="dock-ct-ico">🖥</span><b class="dock-ct-name" title="${esc(c.name)}">${esc(c.name)}</b>${dockerStateDot(c.state)}</div>
      <div class="dock-ct-img" title="${esc(c.image)}">${esc(c.image)}</div>
      <div class="dock-ct-sub">创建时间：<span>${esc(c.created)}</span></div>
      <div class="dock-ct-metric"><span>CPU使用率</span><b>${esc(c.cpu)}</b></div>
      <div class="dock-bar"><div class="dock-bar-fill ${c.cpuPct >= 80 ? 'hot' : ''}" style="width:${Math.min(100, c.cpuPct)}%"></div></div>
      <div class="dock-ct-metric"><span>内存使用情况</span><b>${esc(c.memUsage)}${c.memLimit ? ' / ' + esc(c.memLimit) : ''}</b></div>
      <div class="dock-bar"><div class="dock-bar-fill ${c.memPct >= 80 ? 'hot' : ''}" style="width:${Math.min(100, c.memPct)}%"></div></div>
    </div>`).join('');
  empty.hidden = list.length > 0;
}

// 容器页（宝塔式：工具栏 + 勾选/批量 + 分页表格）
let dockerCtPage = 1, dockerCtSize = 10, dockerCtKw = '';
const dockerCtChecked = {}; // 容器 id -> 勾选

function dockerPortPills(ports) {
  if (!ports) return '<span class="dock-muted">--</span>';
  // docker ps Ports 串："0.0.0.0:8088->80/tcp, :::8088->80/tcp"，IPv6 重复项去掉
  const items = ports.split(', ').map(s => s.trim()).filter(s => s && !s.startsWith(':::'));
  if (!items.length) return '<span class="dock-muted">--</span>';
  return items.map(p => `<span class="dock-port">${esc(p)}</span>`).join(' ');
}

function dockerRenderCtRows() {
  const inv = T();
  const tbody = $('#docker-ct-tbody'), empty = $('#docker-ct2-empty');
  const all = dockerFilteredAll();
  const pages = Math.max(1, Math.ceil(all.length / dockerCtSize));
  if (dockerCtPage > pages) dockerCtPage = pages;
  const list = all.slice((dockerCtPage - 1) * dockerCtSize, dockerCtPage * dockerCtSize);
  tbody.innerHTML = list.map(c => {
    const st = c.state === 'running' ? '<span class="dock-st run">运行中▶</span>'
      : c.state === 'paused' ? '<span class="dock-st pause">已暂停❚❚</span>'
      : '<span class="dock-st stop">已停止❚❚</span>';
    return `<tr data-id="${esc(c.id)}">
      <td class="fm-check"><input type="checkbox" class="dock-ck" data-id="${esc(c.id)}" ${dockerCtChecked[c.id] ? 'checked' : ''} /></td>
      <td class="dock-name" title="${esc(c.name)}" data-ctname="${esc(c.name)}">${esc(c.name)}</td>
      <td class="dock-mono">${esc(c.id)}</td>
      <td>${st}</td>
      <td class="dock-img-cell" title="${esc(c.image)}">${esc(c.image)}</td>
      <td class="dock-ports">${dockerPortPills(c.ports)}</td>
      <td class="dock-ops">
        <button class="dock-op manage" data-ct-op="manage" data-name="${esc(c.name)}">管理</button>
        <button class="dock-op" data-ct-op="terminal" data-name="${esc(c.name)}">终端</button>
        <button class="dock-op danger" data-ct-op="rm" data-name="${esc(c.name)}">删除</button>
        <span class="dock-more">
          <button class="dock-op" data-ct-op="more">更多∨</button>
          <span class="dock-more-menu" hidden>
            <button data-ct-op="start" data-name="${esc(c.name)}">启动</button>
            <button data-ct-op="stop" data-name="${esc(c.name)}">停止</button>
            <button data-ct-op="restart" data-name="${esc(c.name)}">重启</button>
          </span>
        </span>
      </td>
    </tr>`;
  }).join('');
  empty.hidden = all.length > 0;
  // 分页器
  let pager = '<button class="dock-pg" data-pg="prev">‹</button>';
  for (let i = 1; i <= pages; i++) pager += `<button class="dock-pg${i === dockerCtPage ? ' active' : ''}" data-pg="${i}">${i}</button>`;
  pager += '<button class="dock-pg" data-pg="next">›</button>';
  $('#docker-pager').innerHTML = pager;
  $('#docker-page-total').textContent = `共 ${all.length} 条`;
  // 全选框回显
  const pageIds = list.map(c => c.id);
  $('#docker-ct-all').checked = pageIds.length > 0 && pageIds.every(id => dockerCtChecked[id]);
}

function dockerFilteredAll() {
  const ov = dockerOverview;
  if (!ov || !ov.dockerOk) return [];
  const kw = dockerCtKw.trim().toLowerCase();
  return ov.containers.filter(c => !kw
    || c.name.toLowerCase().includes(kw)
    || (c.id || '').toLowerCase().includes(kw)
    || c.image.toLowerCase().includes(kw));
}

function dockerRefreshCt() {
  // 数据依赖 dockerOverview；无缓存时先采集
  const inv = T();
  if (!inv) return;
  if (dockerOverview) { dockerRenderCtRows(); return; }
  dockerOverview = null;
  dockerLoadedTabs = {};
  loadDockerPage().then(() => dockerRenderCtRows());
}

async function dockerLoadContainers() {
  const inv = T();
  if (!inv) return;
  try {
    if (!dockerOverview) dockerOverview = await inv('docker_overview');
    dockerLoadedTabs.containers = true;
    dockerRenderCtRows();
  } catch (e) {
    $('#docker-ct2-empty').hidden = false;
    $('#docker-ct2-empty').textContent = '加载失败：' + e;
  }
}

// 容器详情弹窗：基本信息 + 最近日志
async function dockerCtDetail(name) {
  const inv = T();
  if (!inv) return;
  ctnName = name;
  ctnStopMonitor();
  $('#ctn-d-title').textContent = `容器【${name}】详情`;
  $('#ctn-modal').hidden = false;
  $('#ctn-main').innerHTML = '<div style="padding:24px;color:var(--muted)">加载中...</div>';
  try {
    ctnData = await inv('docker_detail', { name });
    ctnTab = 'status';
    ctnRender();
  } catch (e) {
    $('#ctn-main').innerHTML = `<div style="padding:24px;color:#e05555">${esc(String(e))}</div>`;
  }
}

// 批量操作：对勾选容器顺序执行
async function dockerBatchRun() {
  const inv = T();
  if (!inv) return;
  const op = $('#docker-batch-op').value;
  if (!op) { await uiAlert('请先选择批量操作类型'); return; }
  const all = dockerFilteredAll().filter(c => dockerCtChecked[c.id]);
  if (!all.length) { await uiAlert('请先勾选要操作的容器'); return; }
  const label = { start: '启动', stop: '停止', rm: '删除' }[op];
  if (!await uiConfirm(`确定对已勾选的 ${all.length} 个容器执行「批量${label}」吗？${op === 'rm' ? '删除后容器内未挂载卷的数据将丢失！' : ''}`)) return;
  let ok = 0, fail = [];
  for (const c of all) {
    try { await inv('docker_container_action', { container: c.name, action: op }); ok++; }
    catch (e) { fail.push(`${c.name}: ${e}`); }
  }
  dockerOverview = null;
  dockerLoadedTabs = {};
  await dockerLoadContainers();
  await uiAlert(`批量${label}完成：成功 ${ok} 个${fail.length ? `\n失败 ${fail.length} 个：\n${fail.join('\n')}` : ''}`);
}

async function dockerContainerOp(name, action) {
  const inv = T();
  if (!inv) return;
  const tips = { start: `确定启动容器 ${name} 吗？`, stop: `确定停止容器 ${name} 吗？`, restart: `确定重启容器 ${name} 吗？`, rm: `确定删除容器 ${name} 吗？删除后容器数据（未挂载卷的部分）将丢失！` };
  if (!await uiConfirm(tips[action])) return;
  try {
    const msg = await inv('docker_container_action', { container: name, action });
    await uiAlert(msg);
    dockerOverview = null;
    dockerLoadedTabs = {};
    // 回到总览重新采集，保证各页签数据一致
    loadDockerPage();
    if (!$('#docker-pane-containers').hidden) dockerLoadContainers();
  } catch (e) { await uiAlert('操作失败：' + e); }
}

async function dockerShowLogs(name) {
  const inv = T();
  if (!inv) return;
  $('#docker-log-title').textContent = `容器日志 - ${name}`;
  $('#docker-log-text').textContent = '加载中...';
  $('#docker-log-modal').hidden = false;
  try {
    const logs = await inv('docker_container_logs', { container: name, tail: 500 });
    $('#docker-log-text').textContent = logs || '（无日志输出）';
  } catch (e) {
    $('#docker-log-text').textContent = '日志获取失败：' + e;
  }
}

// 镜像页（宝塔式：工具栏 + 勾选批量 + 分页）
let dockerImgPage = 1, dockerImgSize = 10, dockerImgKw = '';
let dockerImages = [];
const dockerImgChecked = {};

function dockerFilteredImages() {
  const kw = dockerImgKw.trim().toLowerCase();
  return dockerImages.filter(im => !kw
    || im.repo.toLowerCase().includes(kw)
    || (im.id || '').toLowerCase().includes(kw)
    || (im.usedBy || []).some(n => n.toLowerCase().includes(kw)));
}

function dockerRenderImgRows() {
  const tbody = $('#docker-img-tbody'), empty = $('#docker-img-empty');
  const all = dockerFilteredImages();
  const pages = Math.max(1, Math.ceil(all.length / dockerImgSize));
  if (dockerImgPage > pages) dockerImgPage = pages;
  const list = all.slice((dockerImgPage - 1) * dockerImgSize, dockerImgPage * dockerImgSize);
  tbody.innerHTML = list.map(im => `<tr data-id="${esc(im.id)}">
    <td class="fm-check"><input type="checkbox" class="dock-img-ck" data-id="${esc(im.id)}" ${dockerImgChecked[im.id] ? 'checked' : ''} /></td>
    <td class="dock-mono">${esc(im.id)}</td>
    <td class="dock-name" title="${esc(im.repo)}:${esc(im.tag)}">${esc(im.repo)}<span class="dock-muted">:${esc(im.tag)}</span></td>
    <td>${esc(im.size)}</td>
    <td>${esc(im.created)}</td>
    <td class="dock-ports">${(im.usedBy || []).length
      ? im.usedBy.map(n => `<span class="dock-port">${esc(n)}</span>`).join('')
      : '<span class="dock-muted">--</span>'}</td>
    <td class="dock-ops">
      <button class="dock-op" data-img-op="create">创建容器</button>
      <button class="dock-op" data-img-op="push">推送</button>
      <button class="dock-op" data-img-op="export">导出</button>
      <button class="dock-op danger" data-img-op="rm" data-id="${esc(im.id)}" data-ref="${esc(im.repo)}:${esc(im.tag)}">删除</button>
    </td>
  </tr>`).join('');
  empty.hidden = all.length > 0;
  let pager = '<button class="dock-pg" data-pg="prev">‹</button>';
  for (let i = 1; i <= pages; i++) pager += `<button class="dock-pg${i === dockerImgPage ? ' active' : ''}" data-pg="${i}">${i}</button>`;
  pager += '<button class="dock-pg" data-pg="next">›</button>';
  $('#docker-img-pager').innerHTML = pager;
  $('#docker-img-page-total').textContent = `共 ${all.length} 条`;
  const pageIds = list.map(im => im.id);
  $('#docker-img-all').checked = pageIds.length > 0 && pageIds.every(id => dockerImgChecked[id]);
}

async function dockerLoadImages() {
  const inv = T();
  if (!inv) return;
  const empty = $('#docker-img-empty');
  try {
    dockerImages = await inv('docker_image_list');
    dockerLoadedTabs.images = true;
    dockerRenderImgRows();
  } catch (e) {
    empty.hidden = false;
    empty.textContent = '加载失败：' + e;
  }
}

// 拉取镜像
async function dockerPullRun(btn) {
  const inv = T();
  if (!inv) return;
  const name = $('#docker-pull-name').value.trim();
  if (!name) { await uiAlert('请输入镜像名'); return; }
  btn.disabled = true;
  btn.innerHTML = '<span class="btn-spin"></span>拉取中...';
  try {
    const msg = await inv('docker_image_pull', { image: name });
    $('#docker-pull-modal').hidden = true;
    $('#docker-pull-name').value = '';
    await uiAlert(msg);
    dockerLoadImages();
  } catch (e) { await uiAlert('拉取失败：' + e); }
  finally { btn.disabled = false; btn.textContent = '确定'; }
}

// 批量删除勾选镜像
async function dockerImgBatchRun() {
  const inv = T();
  if (!inv) return;
  const op = $('#docker-img-batch-op').value;
  if (!op) { await uiAlert('请先选择批量操作类型'); return; }
  const ids = Object.keys(dockerImgChecked).filter(id => dockerImages.some(im => im.id === id));
  if (!ids.length) { await uiAlert('请先勾选要删除的镜像'); return; }
  if (!await uiConfirm(`确定删除已勾选的 ${ids.length} 个镜像吗？正在被容器使用的镜像会删除失败。`)) return;
  let ok = 0; const fail = [];
  for (const id of ids) {
    try { await inv('docker_image_delete', { id }); ok++; delete dockerImgChecked[id]; }
    catch (e) { fail.push(`${id}: ${e}`); }
  }
  await dockerLoadImages();
  await uiAlert(`批量删除完成：成功 ${ok} 个${fail.length ? `\n失败 ${fail.length} 个：\n${fail.join('\n')}` : ''}`);
}

// 编排页（宝塔式三栏：项目列表 / 容器+日志 / 配置文件）
let dockerCompList = [];
let dockerCompSelected = null; // 当前选中 { name, status, configFiles }
let dockerCompKw = '';

function dockerRenderCompList() {
  const box = $('#docker-comp-list');
  const kw = dockerCompKw.trim().toLowerCase();
  const list = dockerCompList.filter(p => !kw || p.name.toLowerCase().includes(kw));
  box.innerHTML = list.map(p => {
    const running = (p.status || '').toLowerCase().includes('running') || (p.status || '').toLowerCase().includes('up');
    const sel = dockerCompSelected && dockerCompSelected.name === p.name;
    return `<div class="dock-comp-item${sel ? ' sel' : ''}" data-name="${esc(p.name)}" data-files="${esc(p.configFiles || '')}">
      <span class="dot ${running ? 'green' : 'red'}"></span>
      <span class="dock-comp-name" title="${esc(p.name)}">${esc(p.name)}</span>
    </div>`;
  }).join('');
}

async function dockerLoadCompose() {
  const inv = T();
  if (!inv) return;
  try {
    dockerCompList = await inv('docker_compose_list');
    dockerLoadedTabs.compose = true;
    // 当前选中项已不存在时清空选择
    if (dockerCompSelected && !dockerCompList.some(p => p.name === dockerCompSelected.name)) {
      dockerCompSelected = null;
      $('#docker-comp-head').innerHTML = '<div class="dock-comp-hint">从左侧选择一个编排项目查看详情</div>';
      $('#docker-comp-cts-card').hidden = true;
      $('#docker-comp-log-card').hidden = true;
    }
    dockerRenderCompList();
    if (dockerCompSelected) dockerCompSelect(dockerCompSelected.name, dockerCompSelected.configFiles);
  } catch (e) {
    $('#docker-comp-list').innerHTML = `<div class="fm-empty" style="padding:20px 0">加载失败：${esc(e)}</div>`;
  }
}

async function dockerCompSelect(name, files) {
  const inv = T();
  if (!inv) return;
  const configFile = (files || '').split(',')[0].trim();
  dockerCompSelected = { name, configFiles: files || '' };
  dockerRenderCompList();
  const head = $('#docker-comp-head');
  head.innerHTML = '<div class="dock-comp-hint">加载中...</div>';
  try {
    const d = await inv('docker_compose_detail', { name, configFile });
    const running = d.containers.filter(c => c.state === 'running').length;
    head.innerHTML = `
      <div class="dock-comp-head-top">
        <b class="dock-comp-title">${esc(d.name)}</b>
        <span class="dock-comp-meta">容器数量：${d.containers.length}（运行 ${running}）</span>
        <span class="dock-comp-head-ops">
          <button class="btn small" data-comp-op="stop">停止</button>
          <button class="btn small" data-comp-op="restart">重启</button>
          <button class="btn small" data-comp-op="update">更新镜像</button>
          <button class="btn small" data-comp-op="up">重建</button>
          <button class="btn small" data-comp-op="backup">备份</button>
          <button class="btn small danger" data-comp-op="down">删除</button>
        </span>
      </div>
      <div class="dock-comp-meta" title="${esc(d.configFile)}">编排文件：${esc(d.configFile)}</div>`;
    // 容器列表
    const cts = $('#docker-comp-cts');
    if (d.containers.length) {
      cts.innerHTML = d.containers.map(c => `
        <div class="dock-comp-ct">
          <div class="dock-comp-ct-top">
            <b>${esc(c.name)}</b>
            <span class="dock-st ${c.state === 'running' ? 'run' : 'stop'}">${c.state === 'running' ? '运行中▶' : '已停止❚❚'}</span>
            <span class="dock-comp-ct-ops">
              <button class="btn small" data-comp-ct="logs" data-name="${esc(c.name)}">日志</button>
            </span>
          </div>
          <div class="dock-mono">${esc(c.id)}</div>
          <div class="dock-ports">${dockerPortPills(c.ports)}</div>
        </div>`).join('');
    } else {
      cts.innerHTML = '<div class="dock-muted" style="padding:6px 2px">该编排下暂无容器</div>';
    }
    // 编排日志
    $('#docker-comp-log').textContent = d.logs || '（暂无日志）';
    // 配置文件
    $('#docker-comp-file').textContent = d.configFile;
    $('#docker-comp-yaml').value = d.yaml || '';
    $('#docker-comp-env').value = d.env || '';
    $('#docker-comp-env').placeholder = d.envExists ? '同目录 .env 文件内容' : '同目录 .env 文件不存在，填写内容保存后将创建';
    $('#docker-comp-cts-card').hidden = false;
    $('#docker-comp-log-card').hidden = false;
  } catch (e) {
    head.innerHTML = `<div class="dock-comp-hint" style="color:#e05555">加载失败：${esc(e)}</div>`;
  }
}

// 编排操作：stop/restart/up/down + 占位（update/backup）
async function dockerCompOp(op) {
  const inv = T();
  if (!inv) return;
  const s = dockerCompSelected;
  if (!s) return;
  if (op === 'update') { await uiAlert('更新镜像功能开发中（docker compose pull + up -d）'); return; }
  if (op === 'backup') { await uiAlert('备份功能开发中'); return; }
  const tips = {
    stop: `确定停止编排 ${s.name} 吗？`,
    restart: `确定重启编排 ${s.name} 吗？`,
    up: `确定重建编排 ${s.name} 吗？容器将按最新配置强制重建。`,
    down: `确定删除编排 ${s.name} 吗？其容器与网络将被清理（数据卷保留）。`,
  };
  if (!await uiConfirm(tips[op])) return;
  try {
    const msg = await inv('docker_compose_action', { name: s.name, configFile: (s.configFiles || '').split(',')[0].trim(), action: op });
    await uiAlert(msg);
    dockerCompSelected = null;
    dockerLoadCompose();
  } catch (e) { await uiAlert('操作失败：' + e); }
}

// 保存编排配置（yaml + env，b64 传输）
async function dockerCompSave(btn) {
  const inv = T();
  if (!inv) return;
  const s = dockerCompSelected;
  if (!s) { await uiAlert('请先选择编排项目'); return; }
  const yaml = $('#docker-comp-yaml').value;
  const env = $('#docker-comp-env').value;
  if (!yaml.trim()) { await uiAlert('编排文件内容为空'); return; }
  const b64 = (t) => btoa(unescape(encodeURIComponent(t)));
  btn.disabled = true;
  btn.innerHTML = '<span class="btn-spin"></span>保存中...';
  try {
    const msg = await inv('docker_compose_save', {
      name: s.name,
      configFile: (s.configFiles || '').split(',')[0].trim(),
      yamlB64: b64(yaml),
      envB64: env ? b64(env) : '',
    });
    await uiAlert(msg);
  } catch (e) { await uiAlert('保存失败：' + e); }
  finally { btn.disabled = false; btn.textContent = '保存'; }
}

// 网络页（宝塔式：工具栏 + 勾选批量 + 分页）
let dockerNetPage = 1, dockerNetSize = 10, dockerNetKw = '';
let dockerNetworks = [];
const dockerNetChecked = {};

function dockerFilteredNetworks() {
  const kw = dockerNetKw.trim().toLowerCase();
  return dockerNetworks.filter(n => !kw || n.name.toLowerCase().includes(kw));
}

function dockerRenderNetRows() {
  const tbody = $('#docker-net-tbody'), empty = $('#docker-net-empty');
  const all = dockerFilteredNetworks();
  const pages = Math.max(1, Math.ceil(all.length / dockerNetSize));
  if (dockerNetPage > pages) dockerNetPage = pages;
  const list = all.slice((dockerNetPage - 1) * dockerNetSize, dockerNetPage * dockerNetSize);
  tbody.innerHTML = list.map(n => {
    const builtin = ['bridge', 'host', 'none'].includes(n.name);
    return `<tr data-name="${esc(n.name)}">
      <td class="fm-check"><input type="checkbox" class="dock-net-ck" data-name="${esc(n.name)}" ${dockerNetChecked[n.name] ? 'checked' : ''} /></td>
      <td class="dock-name" title="${esc(n.name)}">${esc(n.name)}</td>
      <td>${esc(n.driver)}</td>
      <td class="dock-mono">${esc(n.subnet) || '--'}</td>
      <td class="dock-mono">${esc(n.gateway) || '--'}</td>
      <td>${esc(n.scope)}</td>
      <td>${esc(n.created)}</td>
      <td class="dock-ops">${builtin
        ? '<span class="dock-builtin">内置</span>'
        : `<button class="dock-op danger" data-net-op="rm" data-name="${esc(n.name)}">删除</button>`}</td>
    </tr>`;
  }).join('');
  empty.hidden = all.length > 0;
  let pager = '<button class="dock-pg" data-pg="prev">‹</button>';
  for (let i = 1; i <= pages; i++) pager += `<button class="dock-pg${i === dockerNetPage ? ' active' : ''}" data-pg="${i}">${i}</button>`;
  pager += '<button class="dock-pg" data-pg="next">›</button>';
  $('#docker-net-pager').innerHTML = pager;
  $('#docker-net-page-total').textContent = `共 ${all.length} 条`;
  const pageNames = list.map(n => n.name);
  $('#docker-net-all').checked = pageNames.length > 0 && pageNames.every(n => dockerNetChecked[n]);
}

async function dockerLoadNetworks() {
  const inv = T();
  if (!inv) return;
  try {
    dockerNetworks = await inv('docker_network_list');
    dockerLoadedTabs.networks = true;
    dockerRenderNetRows();
  } catch (e) {
    $('#docker-net-empty').hidden = false;
    $('#docker-net-empty').textContent = '加载失败：' + e;
  }
}

async function dockerNetDelete(name) {
  if (!await uiConfirm(`确定删除网络 ${name} 吗？正在被容器使用的网络会删除失败。`)) return;
  try {
    await T()('docker_network_delete', { name });
    await uiAlert('网络已删除');
    dockerLoadNetworks();
  } catch (err) { await uiAlert('删除失败：' + err); }
}

// 存储卷页（宝塔式：工具栏 + 勾选批量 + 分页）
let dockerVolPage = 1, dockerVolSize = 10, dockerVolKw = '';
let dockerVolumes = [];
const dockerVolChecked = {};

function dockerFilteredVolumes() {
  const kw = dockerVolKw.trim().toLowerCase();
  return dockerVolumes.filter(v => !kw
    || v.name.toLowerCase().includes(kw)
    || (v.usedBy || []).some(n => n.toLowerCase().includes(kw)));
}

function dockerRenderVolRows() {
  const tbody = $('#docker-vol-tbody'), empty = $('#docker-vol-empty');
  const all = dockerFilteredVolumes();
  const pages = Math.max(1, Math.ceil(all.length / dockerVolSize));
  if (dockerVolPage > pages) dockerVolPage = pages;
  const list = all.slice((dockerVolPage - 1) * dockerVolSize, dockerVolPage * dockerVolSize);
  tbody.innerHTML = list.map(v => `<tr>
    <td class="fm-check"><input type="checkbox" class="dock-vol-ck" data-name="${esc(v.name)}" ${dockerVolChecked[v.name] ? 'checked' : ''} /></td>
    <td class="dock-vol-name" title="${esc(v.name)}">${esc(v.name)}</td>
    <td class="dock-mono" title="${esc(v.mountpoint)}">${esc(v.mountpoint)}</td>
    <td class="dock-ports">${(v.usedBy || []).length
      ? v.usedBy.map(n => `<span class="dock-port">${esc(n)}</span>`).join('')
      : '<span class="dock-muted">--</span>'}</td>
    <td>${esc(v.driver)}</td>
    <td>${esc(v.created)}</td>
    <td class="dock-vol-label" title="${esc(v.labels)}">${esc(v.labels) || '--'}</td>
    <td class="dock-ops"><button class="dock-op danger" data-vol-op="rm" data-name="${esc(v.name)}">删除</button></td>
  </tr>`).join('');
  empty.hidden = all.length > 0;
  let pager = '<button class="dock-pg" data-pg="prev">‹</button>';
  for (let i = 1; i <= pages; i++) pager += `<button class="dock-pg${i === dockerVolPage ? ' active' : ''}" data-pg="${i}">${i}</button>`;
  pager += '<button class="dock-pg" data-pg="next">›</button>';
  $('#docker-vol-pager').innerHTML = pager;
  $('#docker-vol-page-total').textContent = `共 ${all.length} 条`;
  const pageNames = list.map(v => v.name);
  $('#docker-vol-all').checked = pageNames.length > 0 && pageNames.every(n => dockerVolChecked[n]);
}

async function dockerLoadVolumes() {
  const inv = T();
  if (!inv) return;
  try {
    dockerVolumes = await inv('docker_volume_list');
    dockerLoadedTabs.volumes = true;
    dockerRenderVolRows();
  } catch (e) {
    $('#docker-vol-empty').hidden = false;
    $('#docker-vol-empty').textContent = '加载失败：' + e;
  }
}

// ---------------- 设置页 ----------------
let dockerSettings = null; // docker_settings_read 返回的原始数据

function b64Utf8(s) {
  const bytes = new TextEncoder().encode(s);
  let bin = '';
  bytes.forEach(b => bin += String.fromCharCode(b));
  return btoa(bin);
}

async function dockerLoadSettings() {
  const inv = T();
  if (!inv) return;
  const list = $('#docker-info-list');
  try {
    const s = await inv('docker_settings_read');
    dockerSettings = s;
    dockerLoadedTabs.settings = true;
    if (!s.installed) {
      $('#docker-set-state').innerHTML = '<span class="set-off">未安装</span>';
      list.innerHTML = '<div class="connect-error">服务器未安装 Docker</div>';
      return;
    }
    $('#docker-set-state').innerHTML = s.serviceActive
      ? '<span class="set-on">开启 ▶</span>' : '<span class="set-off">关闭 ❚❚</span>';
    $('#docker-set-mirrors').value = (s.mirrors || []).join(', ');
    $('#docker-set-compose').value = s.composePath || '--';
    $('#docker-set-compose-v').textContent = s.composeVersion ? `当前版本 ${s.composeVersion}` : '';
    const hasLog = !!(s.logMaxSize || s.logMaxFile);
    $('#docker-set-logsw').checked = hasLog;
    $('#docker-set-log-hint').textContent = hasLog
      ? `*当前：单文件 ${s.logMaxSize || '默认'}，保留 ${s.logMaxFile || '默认'} 份`
      : '*切超文件大小50MB，保留份数3';
    $('#docker-set-ipv6').checked = s.ipv6;
    $('#docker-set-iptables').checked = s.iptables;
    $('#docker-set-live').checked = s.liveRestore;
    const cg = ['cgroupfs', 'systemd'].includes(s.cgroupDriver) ? s.cgroupDriver : '';
    document.querySelectorAll('input[name="dock-cg"]').forEach(r => { r.checked = r.value === cg; });
    $('#docker-set-proxysw').checked = s.proxyEnabled;
    const rows = [
      ['主机名', s.hostname || '--'],
      ['系统版本', s.osVersion || '--'],
      ['架构', s.arch || '--'],
      ['内核版本', s.kernel || '--'],
      ['CPU核心', s.cpuCores || '--'],
      ['内存大小', s.memSize || '--'],
      ['Docker版本', s.dockerVersion || '--'],
      ['docker-compose版本', s.composeVersion ? `${s.composeVersion}（${s.composePath}）` : '--'],
      ['unix地址', s.sockPath || '--'],
      ['数据目录', s.dataRoot || '--'],
    ];
    list.innerHTML = rows.map(([k, v]) => `<div class="kv"><span class="k">${k}</span><span class="v">${esc(String(v))}</span></div>`).join('');
    // 私有仓库（存 Lpanel 侧）
    const regs = await inv('docker_private_reg_get');
    $('#docker-set-reg').value = (regs || []).join('\n');
  } catch (e) {
    list.innerHTML = `<div class="connect-error">获取失败：${esc(e)}</div>`;
  }
}

// 收集当前表单为 daemon.json 补丁
function dockerCollectPatch() {
  const s = dockerSettings || {};
  const logOn = $('#docker-set-logsw').checked;
  return {
    mirrors: $('#docker-set-mirrors').value.split(/[,，\s]+/).filter(Boolean),
    logMaxSize: logOn ? (s.logMaxSize || '50m') : '',
    logMaxFile: logOn ? (s.logMaxFile || '3') : '',
    ipv6: $('#docker-set-ipv6').checked,
    iptables: $('#docker-set-iptables').checked,
    liveRestore: $('#docker-set-live').checked,
    cgroupDriver: (document.querySelector('input[name="dock-cg"]:checked') || {}).value || '',
    proxyEnabled: $('#docker-set-proxysw').checked,
    proxyHttp: s.proxyHttp || '',
    proxyHttps: s.proxyHttps || '',
    proxyNo: s.proxyNo || '',
    fixedCidrV6: s.fixedCidrV6 || '',
  };
}

// 保存配置并询问是否重启 docker
async function dockerApplySettings(label) {
  const inv = T();
  if (!inv) return;
  try {
    await inv('docker_settings_save', { patch: dockerCollectPatch() });
    if (await uiConfirm(`${label}已保存，需重启 Docker 生效，立即重启？重启期间容器会短暂中断。`)) {
      await inv('docker_service', { action: 'restart' });
      await uiAlert('Docker 已重启');
    }
    dockerLoadSettings();
  } catch (e) { await uiAlert('保存失败：' + e); }
}

function bindDockerEvents() {
  // 子页签切换
  $('#docker-subnav').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-tab]');
    if (b) dockerGoTab(b.dataset.tab);
  });
  // 总览筛选/搜索/刷新
  $('#docker-state-filter').addEventListener('change', dockerRenderContainerCards);
  $('#docker-search').addEventListener('input', dockerRenderContainerCards);
  $('#docker-refresh').addEventListener('click', () => { dockerOverview = null; dockerLoadedTabs = {}; loadDockerPage(); });
  // 容器页：工具栏
  $('#docker-ct-create').addEventListener('click', async () => {
    await uiAlert('创建容器功能开发中，可先通过「终端」使用 docker run 创建');
  });
  $('#docker-ct-prune').addEventListener('click', async () => {
    if (!await uiConfirm('清理所有已停止的容器？被清理容器的可写层数据将丢失（挂载卷不受影响）。')) return;
    try {
      const out = await T()('docker_container_prune');
      await uiAlert('清理完成：\n' + (out || '无清理项'));
      dockerOverview = null; dockerLoadedTabs = {};
      await dockerLoadContainers();
    } catch (err) { await uiAlert('清理失败：' + err); }
  });
  $('#docker-ct-search').addEventListener('input', (e) => {
    dockerCtKw = e.target.value; dockerCtPage = 1; dockerRenderCtRows();
  });
  // 容器页：全选/行勾选/分页/每页条数
  $('#docker-ct-all').addEventListener('change', (e) => {
    const checked = e.target.checked;
    dockerFilteredAll().slice((dockerCtPage - 1) * dockerCtSize, dockerCtPage * dockerCtSize)
      .forEach(c => { if (checked) dockerCtChecked[c.id] = true; else delete dockerCtChecked[c.id]; });
    dockerRenderCtRows();
  });
  $('#docker-ct-tbody').addEventListener('change', (e) => {
    const ck = e.target.closest('input.dock-ck');
    if (!ck) return;
    if (ck.checked) dockerCtChecked[ck.dataset.id] = true; else delete dockerCtChecked[ck.dataset.id];
    dockerRenderCtRows();
  });
  $('#docker-pager').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-pg]');
    if (!b) return;
    const pages = Math.max(1, Math.ceil(dockerFilteredAll().length / dockerCtSize));
    if (b.dataset.pg === 'prev') dockerCtPage = Math.max(1, dockerCtPage - 1);
    else if (b.dataset.pg === 'next') dockerCtPage = Math.min(pages, dockerCtPage + 1);
    else dockerCtPage = parseInt(b.dataset.pg, 10) || 1;
    dockerRenderCtRows();
  });
  $('#docker-page-size').addEventListener('change', (e) => {
    dockerCtSize = parseInt(e.target.value, 10) || 10; dockerCtPage = 1; dockerRenderCtRows();
  });
  $('#docker-batch-run').addEventListener('click', dockerBatchRun);
  // 容器详情弹窗：侧栏切换 / 子页按钮 / 关闭时停止监控
  $('#ctn-side').addEventListener('click', (e) => {
    const t = e.target.closest('[data-ctab]');
    if (!t || t.dataset.ctab === ctnTab) return;
    ctnTab = t.dataset.ctab;
    ctnRender();
  });
  $('#ctn-main').addEventListener('click', async (e) => {
    const tab = e.target.closest('[data-ctab]');
    if (tab) { if (tab.dataset.ctab !== ctnTab) { ctnTab = tab.dataset.ctab; ctnRender(); } return; }
    const sc = e.target.closest('[data-csince]');
    if (sc) {
      if (sc.dataset.csince === 'custom') {
        const d = await uiPrompt('查看最近多少小时的日志？', '24');
        if (!d) return;
        ctnLogsSince = Math.max(1, Math.round(+d) || 24);
      } else ctnLogsSince = +sc.dataset.csince;
      ctnRender();
      return;
    }
    const b = e.target.closest('[data-cact]');
    if (!b) return;
    const act = b.dataset.cact;
    if (act === 'logrefresh') ctnLoadLogs();
    else if (act === 'logdownload') ctnDownloadLogs();
    else if (act === 'logclear') ctnClearLogs();
    else if (act === 'stop' || act === 'start' || act === 'restart') {
      const label = act === 'stop' ? '停止' : act === 'restart' ? '重启' : '启动';
      if (!await uiConfirm(`确定${label}容器「${ctnName}」吗？`)) return;
      try {
        await T()('docker_container_action', { container: ctnName, action: act });
        await uiAlert(`容器已${label}`);
        dockerLoadContainers();
        dockerCtDetail(ctnName);
      } catch (err) { await uiAlert('操作失败：' + err); }
    }
  });
  $('#ctn-modal').addEventListener('click', (e) => {
    if (e.target === e.currentTarget || e.target.closest('[data-close="ctn-modal"]')) ctnStopMonitor();
  });
  // 总览页：点击容器名打开详情弹窗
  $('#docker-ct-grid').addEventListener('click', (e) => {
    const n = e.target.closest('.dock-ct-name');
    if (n) dockerCtDetail(n.textContent.trim());
  });
  // 容器页：行操作（含「更多」下拉）
  $('#docker-ct-tbody').addEventListener('click', (e) => {
    const nm = e.target.closest('[data-ctname]');
    if (nm) { dockerCtDetail(nm.dataset.ctname); return; }
    const more = e.target.closest('[data-ct-op="more"]');
    if (more) {
      const menu = more.parentElement.querySelector('.dock-more-menu');
      const wasHidden = menu.hidden;
      document.querySelectorAll('#docker-ct-tbody .dock-more-menu').forEach(m => { m.hidden = true; m.style.position = ''; m.style.left = ''; m.style.top = ''; });
      if (wasHidden) {
        menu.hidden = false;
        // fixed 定位：脱离表格滚动容器的裁剪。注意 body 有 zoom，
        // getBoundingClientRect 是视觉坐标，而 fixed 的 left/top 会被 zoom 再放大，需除回
        const z = parseFloat(getComputedStyle(document.body).zoom || '1') || 1;
        const r = more.getBoundingClientRect();
        menu.style.position = 'fixed';
        menu.style.top = ((r.bottom + 4) / z) + 'px';
        menu.style.left = (Math.max(8 / z, r.right / z - menu.offsetWidth)) + 'px';
        menu.style.zIndex = 500;
      }
      e.stopPropagation();
      return;
    }
    const b = e.target.closest('button[data-ct-op]');
    if (!b) return;
    const { ctOp: action, name } = { ctOp: b.dataset.ctOp, name: b.dataset.name };
    if (action === 'manage') dockerCtDetail(name);
    else if (action === 'terminal') uiAlert('终端功能开发中，敬请期待');
    else if (action === 'rm') dockerContainerOp(name, 'rm');
    else if (action === 'start' || action === 'stop' || action === 'restart') dockerContainerOp(name, action);
  });
  // 点击别处关闭「更多」下拉
  document.addEventListener('click', () => {
    document.querySelectorAll('#docker-ct-tbody .dock-more-menu').forEach(m => { m.hidden = true; });
  });
  // 镜像页：工具栏
  $('#docker-image-pull').addEventListener('click', () => {
    $('#docker-pull-modal').hidden = false;
    $('#docker-pull-name').focus();
  });
  $('#docker-pull-run').addEventListener('click', (e) => dockerPullRun(e.currentTarget));
  $('#docker-image-import').addEventListener('click', async () => {
    await uiAlert('导入镜像（docker load）功能开发中');
  });
  $('#docker-image-build').addEventListener('click', async () => {
    await uiAlert('构建镜像（docker build）功能开发中');
  });
  $('#docker-image-prune').addEventListener('click', async () => {
    if (!await uiConfirm('清理未使用（dangling）镜像？不会影响正在被容器使用的镜像。')) return;
    try {
      const out = await T()('docker_image_prune');
      await uiAlert('清理完成：\n' + (out || '无清理项'));
      dockerLoadImages();
    } catch (err) { await uiAlert('清理失败：' + err); }
  });
  $('#docker-img-search').addEventListener('input', (e) => {
    dockerImgKw = e.target.value; dockerImgPage = 1; dockerRenderImgRows();
  });
  // 镜像页：全选/勾选/分页/每页条数
  $('#docker-img-all').addEventListener('change', (e) => {
    const checked = e.target.checked;
    dockerFilteredImages().slice((dockerImgPage - 1) * dockerImgSize, dockerImgPage * dockerImgSize)
      .forEach(im => { if (checked) dockerImgChecked[im.id] = true; else delete dockerImgChecked[im.id]; });
    dockerRenderImgRows();
  });
  $('#docker-img-tbody').addEventListener('change', (e) => {
    const ck = e.target.closest('input.dock-img-ck');
    if (!ck) return;
    if (ck.checked) dockerImgChecked[ck.dataset.id] = true; else delete dockerImgChecked[ck.dataset.id];
    dockerRenderImgRows();
  });
  $('#docker-img-pager').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-pg]');
    if (!b) return;
    const pages = Math.max(1, Math.ceil(dockerFilteredImages().length / dockerImgSize));
    if (b.dataset.pg === 'prev') dockerImgPage = Math.max(1, dockerImgPage - 1);
    else if (b.dataset.pg === 'next') dockerImgPage = Math.min(pages, dockerImgPage + 1);
    else dockerImgPage = parseInt(b.dataset.pg, 10) || 1;
    dockerRenderImgRows();
  });
  $('#docker-img-page-size').addEventListener('change', (e) => {
    dockerImgSize = parseInt(e.target.value, 10) || 10; dockerImgPage = 1; dockerRenderImgRows();
  });
  $('#docker-img-batch-run').addEventListener('click', dockerImgBatchRun);
  // 镜像页：行操作
  $('#docker-img-tbody').addEventListener('click', async (e) => {
    const b = e.target.closest('button[data-img-op]');
    if (!b) return;
    const op = b.dataset.imgOp;
    if (op === 'create' || op === 'push' || op === 'export') {
      await uiAlert({ create: '创建容器功能开发中', push: '推送镜像功能开发中（需先 docker login 仓库）', export: '导出镜像（docker save）功能开发中' }[op]);
      return;
    }
    if (op === 'rm') {
      if (!await uiConfirm(`确定删除镜像 ${b.dataset.ref} 吗？`)) return;
      try {
        await T()('docker_image_delete', { id: b.dataset.id });
        await uiAlert('镜像已删除');
        dockerLoadImages();
      } catch (err) { await uiAlert('删除失败：' + err); }
    }
  });
  $('#docker-comp-refresh').addEventListener('click', dockerLoadCompose);
  $('#docker-comp-add').addEventListener('click', async () => {
    await uiAlert('添加容器编排功能开发中（可在服务器上先使用 docker compose 命令创建项目）');
  });
  $('#docker-comp-tpl').addEventListener('click', async () => {
    await uiAlert('编排模板功能开发中');
  });
  $('#docker-comp-search').addEventListener('input', (e) => { dockerCompKw = e.target.value; dockerRenderCompList(); });
  $('#docker-comp-list').addEventListener('click', (e) => {
    const item = e.target.closest('.dock-comp-item');
    if (item) dockerCompSelect(item.dataset.name, item.dataset.files);
  });
  $('#docker-comp-head').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-comp-op]');
    if (b) dockerCompOp(b.dataset.compOp);
  });
  $('#docker-comp-cts').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-comp-ct]');
    if (b && b.dataset.compCt === 'logs') dockerShowLogs(b.dataset.name);
  });
  $('#docker-comp-save').addEventListener('click', (e) => dockerCompSave(e.currentTarget));
  $('#docker-net-add').addEventListener('click', () => {
    $('#docker-net-modal').hidden = false;
    $('#docker-net-create-name').focus();
  });
  $('#docker-net-create-run').addEventListener('click', async (e) => {
    const inv = T();
    if (!inv) return;
    const btn = e.currentTarget;
    const name = $('#docker-net-create-name').value.trim();
    if (!name) { await uiAlert('请输入网络名'); return; }
    btn.disabled = true;
    btn.innerHTML = '<span class="btn-spin"></span>创建中...';
    try {
      const msg = await inv('docker_network_add', {
        name,
        driver: $('#docker-net-create-driver').value,
        subnet: $('#docker-net-create-subnet').value.trim(),
        gateway: $('#docker-net-create-gateway').value.trim(),
      });
      $('#docker-net-modal').hidden = true;
      $('#docker-net-create-name').value = '';
      $('#docker-net-create-subnet').value = '';
      $('#docker-net-create-gateway').value = '';
      await uiAlert(msg);
      dockerLoadNetworks();
    } catch (err) { await uiAlert('创建失败：' + err); }
    finally { btn.disabled = false; btn.textContent = '确定'; }
  });
  $('#docker-net-prune').addEventListener('click', async () => {
    if (!await uiConfirm('清理所有未被容器使用的网络？')) return;
    try {
      const out = await T()('docker_network_prune');
      await uiAlert('清理完成：\n' + (out || '无清理项'));
      dockerLoadNetworks();
    } catch (err) { await uiAlert('清理失败：' + err); }
  });
  $('#docker-net-search').addEventListener('input', (e) => {
    dockerNetKw = e.target.value; dockerNetPage = 1; dockerRenderNetRows();
  });
  $('#docker-net-all').addEventListener('change', (e) => {
    const checked = e.target.checked;
    dockerFilteredNetworks().slice((dockerNetPage - 1) * dockerNetSize, dockerNetPage * dockerNetSize)
      .forEach(n => { if (checked) dockerNetChecked[n.name] = true; else delete dockerNetChecked[n.name]; });
    dockerRenderNetRows();
  });
  $('#docker-net-tbody').addEventListener('change', (e) => {
    const ck = e.target.closest('input.dock-net-ck');
    if (!ck) return;
    if (ck.checked) dockerNetChecked[ck.dataset.name] = true; else delete dockerNetChecked[ck.dataset.name];
    dockerRenderNetRows();
  });
  $('#docker-net-pager').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-pg]');
    if (!b) return;
    const pages = Math.max(1, Math.ceil(dockerFilteredNetworks().length / dockerNetSize));
    if (b.dataset.pg === 'prev') dockerNetPage = Math.max(1, dockerNetPage - 1);
    else if (b.dataset.pg === 'next') dockerNetPage = Math.min(pages, dockerNetPage + 1);
    else dockerNetPage = parseInt(b.dataset.pg, 10) || 1;
    dockerRenderNetRows();
  });
  $('#docker-net-page-size').addEventListener('change', (e) => {
    dockerNetSize = parseInt(e.target.value, 10) || 10; dockerNetPage = 1; dockerRenderNetRows();
  });
  $('#docker-net-batch-run').addEventListener('click', async () => {
    const inv = T();
    if (!inv) return;
    const op = $('#docker-net-batch-op').value;
    if (!op) { await uiAlert('请先选择批量操作类型'); return; }
    const names = Object.keys(dockerNetChecked).filter(n => dockerNetworks.some(x => x.name === n));
    if (!names.length) { await uiAlert('请先勾选要删除的网络'); return; }
    if (!await uiConfirm(`确定删除已勾选的 ${names.length} 个网络吗？正在被容器使用的网络会删除失败。`)) return;
    let ok = 0; const fail = [];
    for (const n of names) {
      try { await inv('docker_network_delete', { name: n }); ok++; delete dockerNetChecked[n]; }
      catch (e) { fail.push(`${n}: ${e}`); }
    }
    await dockerLoadNetworks();
    await uiAlert(`批量删除完成：成功 ${ok} 个${fail.length ? `\n失败 ${fail.length} 个：\n${fail.join('\n')}` : ''}`);
  });
  // 网络行操作（删除）
  $('#docker-net-tbody').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-net-op]');
    if (b && b.dataset.netOp === 'rm') dockerNetDelete(b.dataset.name);
  });
  $('#docker-vol-add').addEventListener('click', () => {
    $('#docker-vol-modal').hidden = false;
    $('#docker-vol-create-name').focus();
  });
  $('#docker-vol-create-run').addEventListener('click', async (e) => {
    const inv = T();
    if (!inv) return;
    const btn = e.currentTarget;
    btn.disabled = true;
    btn.innerHTML = '<span class="btn-spin"></span>创建中...';
    try {
      const msg = await inv('docker_volume_add', { name: $('#docker-vol-create-name').value.trim(), driver: 'local' });
      $('#docker-vol-modal').hidden = true;
      $('#docker-vol-create-name').value = '';
      await uiAlert(msg);
      dockerLoadVolumes();
    } catch (err) { await uiAlert('创建失败：' + err); }
    finally { btn.disabled = false; btn.textContent = '确定'; }
  });
  $('#docker-vol-prune').addEventListener('click', async () => {
    if (!await uiConfirm('清理所有未被容器使用的存储卷？卷内数据将永久删除！')) return;
    try {
      const out = await T()('docker_volume_prune');
      await uiAlert('清理完成：\n' + (out || '无清理项'));
      dockerLoadVolumes();
    } catch (err) { await uiAlert('清理失败：' + err); }
  });
  $('#docker-vol-search').addEventListener('input', (e) => {
    dockerVolKw = e.target.value; dockerVolPage = 1; dockerRenderVolRows();
  });
  $('#docker-vol-all').addEventListener('change', (e) => {
    const checked = e.target.checked;
    dockerFilteredVolumes().slice((dockerVolPage - 1) * dockerVolSize, dockerVolPage * dockerVolSize)
      .forEach(v => { if (checked) dockerVolChecked[v.name] = true; else delete dockerVolChecked[v.name]; });
    dockerRenderVolRows();
  });
  $('#docker-vol-tbody').addEventListener('change', (e) => {
    const ck = e.target.closest('input.dock-vol-ck');
    if (!ck) return;
    if (ck.checked) dockerVolChecked[ck.dataset.name] = true; else delete dockerVolChecked[ck.dataset.name];
    dockerRenderVolRows();
  });
  $('#docker-vol-pager').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-pg]');
    if (!b) return;
    const pages = Math.max(1, Math.ceil(dockerFilteredVolumes().length / dockerVolSize));
    if (b.dataset.pg === 'prev') dockerVolPage = Math.max(1, dockerVolPage - 1);
    else if (b.dataset.pg === 'next') dockerVolPage = Math.min(pages, dockerVolPage + 1);
    else dockerVolPage = parseInt(b.dataset.pg, 10) || 1;
    dockerRenderVolRows();
  });
  $('#docker-vol-page-size').addEventListener('change', (e) => {
    dockerVolSize = parseInt(e.target.value, 10) || 10; dockerVolPage = 1; dockerRenderVolRows();
  });
  $('#docker-vol-batch-run').addEventListener('click', async () => {
    const inv = T();
    if (!inv) return;
    const op = $('#docker-vol-batch-op').value;
    if (!op) { await uiAlert('请先选择批量操作类型'); return; }
    const names = Object.keys(dockerVolChecked).filter(n => dockerVolumes.some(x => x.name === n));
    if (!names.length) { await uiAlert('请先勾选要删除的存储卷'); return; }
    if (!await uiConfirm(`确定删除已勾选的 ${names.length} 个存储卷吗？卷内数据将永久删除，正在被容器使用的卷会删除失败。`)) return;
    let ok = 0; const fail = [];
    for (const n of names) {
      try { await inv('docker_volume_delete', { name: n }); ok++; delete dockerVolChecked[n]; }
      catch (e) { fail.push(`${n.slice(0, 16)}...: ${e}`); }
    }
    await dockerLoadVolumes();
    await uiAlert(`批量删除完成：成功 ${ok} 个${fail.length ? `\n失败 ${fail.length} 个：\n${fail.join('\n')}` : ''}`);
  });
  // 存储卷行操作（删除）
  $('#docker-vol-tbody').addEventListener('click', async (e) => {
    const b = e.target.closest('button[data-vol-op]');
    if (!b) return;
    if (!await uiConfirm(`确定删除存储卷 ${b.dataset.name} 吗？卷内数据将永久丢失！`)) return;
    try {
      await T()('docker_volume_delete', { name: b.dataset.name });
      await uiAlert('存储卷已删除');
      dockerLoadVolumes();
    } catch (err) { await uiAlert('删除失败：' + err); }
  });
  // ---------------- 设置页 ----------------
  const svc = async (action) => {
    if (!await uiConfirm(`确定${{ start: '启动', stop: '停止', restart: '重启' }[action]} docker 服务吗？${action !== 'start' ? '该服务器上所有容器将不可用！' : ''}`)) return;
    try {
      const msg = await T()('docker_service', { action });
      await uiAlert(msg);
      dockerLoadSettings();
    } catch (err) { await uiAlert('操作失败：' + err); }
  };
  $('#docker-svc-stop').addEventListener('click', () => svc('stop'));
  $('#docker-svc-restart').addEventListener('click', () => svc('restart'));
  $('#docker-set-refresh').addEventListener('click', dockerLoadSettings);
  // 加速 URL
  $('#docker-set-mirror-save').addEventListener('click', () => dockerApplySettings('加速地址'));
  // 私有仓库
  $('#docker-set-reg-save').addEventListener('click', async () => {
    const list = $('#docker-set-reg').value.split('\n').map(x => x.trim()).filter(Boolean);
    try {
      const msg = await T()('docker_private_reg_save', { list });
      await uiAlert(msg);
    } catch (err) { await uiAlert('保存失败：' + err); }
  });
  // 日志切割
  $('#docker-set-log-btn').addEventListener('click', () => {
    $('#docker-logopt-size').value = dockerSettings?.logMaxSize || '50m';
    $('#docker-logopt-count').value = dockerSettings?.logMaxFile || '3';
    $('#docker-logopt-modal').hidden = false;
  });
  $('#docker-logopt-save').addEventListener('click', async () => {
    const size = $('#docker-logopt-size').value.trim(), count = $('#docker-logopt-count').value.trim();
    if (size && !/^\d+[kKmMgG]b?$/.test(size)) { await uiAlert('单文件上限格式如 50m / 1g / 100k'); return; }
    if (count && !/^\d+$/.test(count)) { await uiAlert('保留份数应为数字'); return; }
    dockerSettings = dockerSettings || {};
    dockerSettings.logMaxSize = size;
    dockerSettings.logMaxFile = count;
    $('#docker-set-logsw').checked = !!(size || count);
    $('#docker-logopt-modal').hidden = true;
    dockerApplySettings('日志切割配置');
  });
  $('#docker-set-logsw').addEventListener('change', () => dockerApplySettings('日志切割配置'));
  // ipv6
  $('#docker-set-ipv6-btn').addEventListener('click', () => {
    $('#docker-ipv6-cidr').value = dockerSettings?.fixedCidrV6 || '';
    $('#docker-ipv6-modal').hidden = false;
  });
  $('#docker-ipv6-save').addEventListener('click', () => {
    const cidr = $('#docker-ipv6-cidr').value.trim();
    if (cidr && !/^[0-9a-fA-F:/]+$/.test(cidr)) { uiAlert('ipv6 子网格式不合法'); return; }
    dockerSettings = dockerSettings || {};
    dockerSettings.fixedCidrV6 = cidr;
    $('#docker-set-ipv6').checked = true;
    $('#docker-ipv6-modal').hidden = true;
    dockerApplySettings('ipv6配置');
  });
  $('#docker-set-ipv6').addEventListener('change', () => dockerApplySettings('ipv6配置'));
  // iptables / live_restore / cgroup driver
  $('#docker-set-iptables').addEventListener('change', () => dockerApplySettings('iptables配置'));
  $('#docker-set-live').addEventListener('change', () => dockerApplySettings('live_restore配置'));
  document.querySelectorAll('input[name="dock-cg"]').forEach(r =>
    r.addEventListener('change', () => dockerApplySettings('cgroup driver')));
  // 配置文件编辑器
  $('#docker-set-daemon-btn').addEventListener('click', () => {
    $('#docker-daemon-text').value = dockerSettings?.daemonRaw || '{\n}\n';
    $('#docker-daemon-modal').hidden = false;
  });
  $('#docker-daemon-save').addEventListener('click', async () => {
    try {
      const msg = await T()('docker_daemon_save', { rawB64: b64Utf8($('#docker-daemon-text').value) });
      $('#docker-daemon-modal').hidden = true;
      if (await uiConfirm(msg + '，立即重启 Docker？')) {
        await T()('docker_service', { action: 'restart' });
        await uiAlert('Docker 已重启');
      }
      dockerLoadSettings();
    } catch (err) { await uiAlert('保存失败：' + err); }
  });
  // Docker 代理
  const fillProxy = () => {
    $('#docker-proxy-http').value = dockerSettings?.proxyHttp || '';
    $('#docker-proxy-https').value = dockerSettings?.proxyHttps || '';
    $('#docker-proxy-no').value = dockerSettings?.proxyNo || '';
    $('#docker-proxy-modal').hidden = false;
  };
  $('#docker-set-proxy-btn').addEventListener('click', fillProxy);
  $('#docker-set-proxysw').addEventListener('change', () => {
    if ($('#docker-set-proxysw').checked) fillProxy();
    else dockerApplySettings('代理配置');
  });
  $('#docker-proxy-save').addEventListener('click', () => {
    const http = $('#docker-proxy-http').value.trim(), https = $('#docker-proxy-https').value.trim();
    if (!http && !https) { uiAlert('HTTP / HTTPS 代理至少填一个'); return; }
    for (const u of [http, https]) {
      if (u && !/^https?:\/\/.+/.test(u)) { uiAlert('代理地址需以 http(s):// 开头'); return; }
    }
    dockerSettings = dockerSettings || {};
    dockerSettings.proxyHttp = http;
    dockerSettings.proxyHttps = https;
    dockerSettings.proxyNo = $('#docker-proxy-no').value.trim();
    dockerSettings.proxyEnabled = true;
    $('#docker-proxy-modal').hidden = true;
    dockerApplySettings('代理配置');
  });
  // 卸载 Docker（双重确认，保留数据目录）
  $('#docker-set-uninstall').addEventListener('click', async () => {
    if (!await uiConfirm('⚠️ 确定卸载 Docker 吗？服务器上所有容器与镜像服务将停止！')) return;
    if (!await uiConfirm('再次确认：将停止并卸载 docker-ce / containerd 等软件包，/var/lib/docker 数据目录会保留。确定继续吗？')) return;
    try {
      const out = await T()('docker_uninstall');
      await uiAlert(out || '卸载完成');
      dockerLoadSettings();
    } catch (err) { await uiAlert('卸载失败：' + err); }
  });
}

// ---------------------------------------------------------------- 监控日志页
const MON_COLORS = { green: '#20a53a', orange: '#f5a623', blue: '#1e88e5', purple: '#9b59b6', red: '#f56c6c' };
let monRange = 'today';
let monProc = {};   // 时间戳 -> 进程快照（供悬浮详情）
let monData = [];   // 原始采样点
let monDec = [];    // 抽稀后的点
let monTimer = null;

function monFmtDate(d) {
  return d.getFullYear() + '-' + String(d.getMonth() + 1).padStart(2, '0') + '-' + String(d.getDate()).padStart(2, '0');
}

// 当前范围 → 日期列表 + 绘图起止时间戳（秒）
function monRangeInfo() {
  const now = new Date();
  const dayStart = d => Math.floor(new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() / 1000);
  if (monRange === 'today') return { dates: [monFmtDate(now)], t0: dayStart(now), t1: Math.floor(now.getTime() / 1000) };
  if (monRange === 'yesterday') {
    const y = new Date(now.getTime() - 86400000);
    return { dates: [monFmtDate(y)], t0: dayStart(y), t1: dayStart(now) };
  }
  if (monRange === '7day') {
    const dates = [];
    for (let i = 6; i >= 0; i--) dates.push(monFmtDate(new Date(now.getTime() - i * 86400000)));
    return { dates, t0: dayStart(new Date(now.getTime() - 6 * 86400000)), t1: Math.floor(now.getTime() / 1000) };
  }
  const sv = $('#mon-date-start').value, ev = $('#mon-date-end').value;
  const dates = [];
  if (sv && ev) {
    const d = new Date(sv + 'T00:00:00');
    const end = new Date(ev + 'T00:00:00');
    let guard = 0;
    while (d <= end && guard++ < 366) { dates.push(monFmtDate(d)); d.setDate(d.getDate() + 1); }
  }
  const t0 = sv ? Math.floor(new Date(sv + 'T00:00:00').getTime() / 1000) : 0;
  const t1 = ev ? Math.floor(new Date(ev + 'T00:00:00').getTime() / 1000) + 86399 : Math.floor(now.getTime() / 1000);
  return { dates, t0, t1 };
}

function monParse(text) {
  const pts = [];
  const proc = {};   // 时间戳 -> [{ pid, user, cpu, rss, comm, args, r, w, tag }]
  for (const line of text.split('\n')) {
    const p = line.trim().split('|');
    if (p[0] === 'P') {
      if (p.length < 11 || !/^\d+$/.test(p[1])) continue;
      const t = +p[1];
      (proc[t] = proc[t] || []).push({ pid: p[2], user: p[3], cpu: +p[4], rss: +p[5],
        comm: p[6], args: p[7], r: +p[8], w: +p[9], tag: p[10] });
      continue;
    }
    if (p.length < 12 || !/^\d+$/.test(p[0])) continue;
    pts.push({ t: +p[0], l1: +p[1], l5: +p[2], l15: +p[3], cpu: +p[4], mem: +p[5],
      rkb: +p[6], wkb: +p[7], riops: +p[8], wiops: +p[9], up: +p[10], down: +p[11] });
  }
  pts.sort((a, b) => a.t - b.t);
  return { pts, proc };
}

// 抽稀：每桶取平均，最多 maxPts 个点，避免几天数据把 SVG 撑爆
function monDecimate(pts, maxPts = 600) {
  if (pts.length <= maxPts) return pts;
  const out = [];
  const bucket = Math.ceil(pts.length / maxPts);
  const keys = Object.keys(pts[0]).filter(k => k !== 't');
  for (let i = 0; i < pts.length; i += bucket) {
    const seg = pts.slice(i, i + bucket);
    const o = { t: seg[0].t };
    for (const k of keys) {
      let s = 0;
      for (const p of seg) s += p[k];
      o[k] = s / seg.length;
    }
    out.push(o);
  }
  return out;
}

function niceMax(v) {
  if (v <= 0) return 1;
  const base = Math.pow(10, Math.floor(Math.log10(v)));
  for (const m of [1, 2, 2.5, 5, 10]) { if (m * base >= v) return m * base; }
  return 10 * base;
}

// 多序列 SVG 折线图（带网格/Y轴/X轴）
function renderMonSeries(id, pts, keys, opts = {}) {
  const svg = $(id);
  if (!svg) return;
  const W = 560, H = 210, L = 46, R = 10, T = 8, B = 24;
  const iw = W - L - R, ih = H - T - B;
  const t0 = opts.t0 ?? (pts.length ? pts[0].t : 0);
  const t1 = Math.max(opts.t1 ?? (pts.length ? pts[pts.length - 1].t : 1), t0 + 1);
  const span = t1 - t0;
  let max = opts.max || 0;
  if (!max) {
    for (const p of pts) for (const k of keys) max = Math.max(max, p[k.key] || 0);
    max = niceMax(max * 1.15);
  }
  const x = t => L + (t - t0) / span * iw;
  const y = v => T + ih - Math.min(v / max, 1) * ih;
  const yl = v => opts.fmtY ? opts.fmtY(v) : (v >= 100 ? Math.round(v) : +v.toFixed(1));
  let html = '';
  for (let i = 0; i <= 4; i++) {
    const gy = T + ih - ih * i / 4;
    html += `<line x1="${L}" y1="${gy.toFixed(1)}" x2="${W - R}" y2="${gy.toFixed(1)}" stroke="var(--border)" stroke-width="1"/>`;
    html += `<text x="${L - 5}" y="${(gy + 3).toFixed(1)}" text-anchor="end" class="mon-ax">${yl(max * i / 4)}</text>`;
  }
  const multiDay = span > 2 * 86400;
  const withSec = span <= 900;   // 跨度 ≤15 分钟时显示到秒
  const p2 = n => String(n).padStart(2, '0');
  const tf = ts => {
    const d = new Date(ts * 1000);
    if (multiDay) return `${p2(d.getMonth() + 1)}-${p2(d.getDate())}`;
    return withSec ? `${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}` : `${p2(d.getHours())}:${p2(d.getMinutes())}`;
  };
  for (let i = 0; i <= 5; i++) {
    const ts = Math.round(t0 + span * i / 5);
    html += `<text x="${x(ts).toFixed(1)}" y="${H - 6}" text-anchor="middle" class="mon-ax">${tf(ts)}</text>`;
  }
  for (const k of keys) {
    if (!pts.length) break;
    const path = pts.map((p, i) => `${i ? 'L' : 'M'}${x(p.t).toFixed(1)},${y(p[k.key] || 0).toFixed(1)}`).join('');
    html += `<path d="${path}" fill="none" stroke="${k.color}" stroke-width="1.5"/>`;
  }
  svg.innerHTML = html;
}

function monLegend(id, keys) {
  const el = $(id);
  if (el) el.innerHTML = keys.map(k => `<span class="lg"><i style="background:${k.color}"></i>${k.label}</span>`).join('');
}

let monChartMeta = {};   // 图表 id -> { pts, keys, t0, t1, kind, full, opts }
let monBrush = {};       // 图表 id -> { a, b }（0..1 区间）
let monDrag = null;
let monChartBound = false;
const MON_PCT = v => Math.round(v) + '%';

// 带区间刷选的主图渲染：按 brush 区间切片后画主图 + 下方手柄条
function monChart(suffix, keys, opts) {
  const id = 'mon-ch-' + suffix;
  const full = monDec;
  const br = monBrush[id] || (monBrush[id] = { a: 0, b: 1 });
  const n = full.length;
  const i0 = n ? Math.floor(br.a * (n - 1)) : 0;
  const i1 = n ? Math.max(i0 + 1, Math.ceil(br.b * (n - 1))) : 0;
  const conv = opts.convert || (x => x);
  const pts = full.slice(i0, i1 + 1).map(conv);
  const t0 = pts.length ? pts[0].t : opts.t0;
  const t1 = pts.length ? pts[pts.length - 1].t : opts.t1;
  monChartMeta[id] = { pts, keys, t0, t1, kind: opts.kind, full, opts };
  renderMonSeries('#' + id, pts, keys, { t0, t1, max: opts.max, fmtY: opts.fmtY });
  monRenderBrush(suffix);
}

function monRenderBrush(suffix) {
  const svg = document.getElementById('mon-br-' + suffix);
  const meta = monChartMeta['mon-ch-' + suffix];
  if (!svg || !meta) return;
  const full = meta.full;
  const br = monBrush['mon-ch-' + suffix];
  // 与主图绘图区对齐：主图 L=46 / R=10，刷选条数据区也映射到 46..550
  const W = 560, H = 34, L = 46, R = 10;
  const key = meta.keys[0];
  let max = 0;
  for (const p of full) max = Math.max(max, p[key.key] || 0);
  if (!max) max = 1;
  const n = full.length;
  const af = f => L + f * (W - L - R);
  let d = `M${L},${H - 5}`;
  full.forEach((p, i) => {
    const x = (n <= 1 ? L : L + i / (n - 1) * (W - L - R)).toFixed(1);
    d += `L${x},${(H - 5 - Math.min((p[key.key] || 0) / max, 1) * (H - 12)).toFixed(1)}`;
  });
  d += `L${W - R},${H - 5}Z`;
  const wa = af(br.a), wb = af(br.b);
  let html = `<path d="${d}" fill="rgba(30,136,229,0.30)"/>`;
  if (wa > L + 1) html += `<rect x="${L}" y="1" width="${(wa - L).toFixed(1)}" height="${H - 2}" fill="rgba(127,127,127,0.25)"/>`;
  if (wb < W - R - 1) html += `<rect x="${wb.toFixed(1)}" y="1" width="${(W - R - wb).toFixed(1)}" height="${H - 2}" fill="rgba(127,127,127,0.25)"/>`;
  html += `<rect x="${wa.toFixed(1)}" y="1" width="${(wb - wa).toFixed(1)}" height="${H - 2}" fill="none" stroke="rgba(30,136,229,0.7)" stroke-width="1"/>`;
  for (const [f] of [[br.a], [br.b]]) {
    const x = af(f);
    // 手柄本体窄条 + 更宽的透明热区（热区不显示，保证好拖）
    html += `<rect x="${(x - 7).toFixed(1)}" y="1" width="14" height="${H - 2}" fill="transparent" style="cursor:ew-resize"/>`;
    html += `<rect x="${(x - 2.5).toFixed(1)}" y="${(H / 2 - 9).toFixed(1)}" width="5" height="18" rx="2.5" fill="#8b95a1" stroke="rgba(255,255,255,0.55)" stroke-width="1"/>`;
    html += `<line x1="${x.toFixed(1)}" y1="${(H / 2 - 5).toFixed(1)}" x2="${x.toFixed(1)}" y2="${(H / 2 + 5).toFixed(1)}" stroke="#4a525c" stroke-width="1"/>`;
  }
  svg.innerHTML = html;
}

// ---- 悬浮详情 tooltip
function monTipShow(x, y, html) {
  let tip = document.getElementById('mon-tip');
  if (!tip) {
    tip = el('div');
    tip.id = 'mon-tip';
    tip.className = 'mon-tip';
    document.body.appendChild(tip);
  }
  tip.innerHTML = html;
  tip.style.display = 'block';
  const w = tip.offsetWidth, h = tip.offsetHeight;
  let left = x + 14, top = y + 14;
  if (left + w > innerWidth - 8) left = x - w - 14;
  if (top + h > innerHeight - 8) top = Math.max(8, y - h - 14);
  tip.style.left = left + 'px';
  tip.style.top = top + 'px';
}

function monTipHide() {
  const tip = document.getElementById('mon-tip');
  if (tip) tip.style.display = 'none';
}

const MON_FMB = v => v >= 1048576 ? (v / 1048576).toFixed(2) + ' MB/s'
  : v >= 1024 ? (v / 1024).toFixed(1) + ' KB/s' : Math.round(v) + ' B/s';

function monTipTable(procs, kind) {
  const cut = x => esc((x || '').slice(0, 30));
  let head, rows;
  if (kind === 'mem') {
    head = '<th>PID</th><th>进程名</th><th>内存占用</th><th>启动用户</th><th>cmd</th>';
    rows = procs.map(x => `<tr><td>${esc(x.pid)}</td><td>${cut(x.comm)}</td><td>${(x.rss / 1024).toFixed(2)} MB</td><td>${cut(x.user)}</td><td>${cut(x.args)}</td></tr>`).join('');
  } else if (kind === 'disk') {
    head = '<th>PID</th><th>进程名</th><th>读写</th><th>读取</th><th>写入</th><th>启动用户</th><th>cmd</th>';
    rows = procs.map(x => `<tr><td>${esc(x.pid)}</td><td>${cut(x.comm)}</td><td>${MON_FMB(x.r + x.w)}</td><td>${MON_FMB(x.r)}</td><td>${MON_FMB(x.w)}</td><td>${cut(x.user)}</td><td>${cut(x.args)}</td></tr>`).join('');
  } else {
    head = '<th>PID</th><th>进程名</th><th>CPU占用</th><th>启动用户</th><th>cmd</th>';
    rows = procs.map(x => `<tr><td>${esc(x.pid)}</td><td>${cut(x.comm)}</td><td>${x.cpu.toFixed(2)}%</td><td>${cut(x.user)}</td><td>${cut(x.args)}</td></tr>`).join('');
  }
  return `<table class="tip-table"><thead><tr>${head}</tr></thead><tbody>${rows}</tbody></table>`;
}

function monTipHtml(p, meta) {
  const d = new Date(p.t * 1000);
  const p2 = n => String(n).padStart(2, '0');
  const date = `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())} ${p2(d.getHours())}:${p2(d.getMinutes())}:00`;
  let html = `<div class="tip-date">◉ 日期：${date}</div>`;
  for (const k of meta.keys) {
    const raw = p[k.key] || 0;
    const v = k.fmt ? k.fmt(raw) : (Math.round(raw * 100) / 100);
    html += `<div class="tip-row"><i style="background:${k.color}"></i>${k.label}：${v}</div>`;
  }
  const kind = meta.kind;
  if (kind && kind !== 'net') {
    const need = kind === 'mem' ? 'm' : kind === 'disk' ? 'd' : 'c';
    const procs = (monProc[p.t] || []).filter(x => (x.tag || '').includes(need));
    if (procs.length) html += monTipTable(procs, kind);
  }
  return html;
}

// ---- 全局交互：图表悬浮 + 手柄拖拽（绑定一次）
function monBindChartInteractions() {
  if (monChartBound) return;
  monChartBound = true;
  document.addEventListener('mousemove', (e) => {
    if (monDrag) {
      const { suffix, mode, startX, a0, b0, rect } = monDrag;
      const dx = (e.clientX - startX) / (rect.width || 1);
      const br = monBrush['mon-ch-' + suffix];
      const minW = 0.02;
      if (mode === 'a') br.a = Math.min(Math.max(0, a0 + dx), br.b - minW);
      else if (mode === 'b') br.b = Math.max(Math.min(1, b0 + dx), br.a + minW);
      else {
        const w = b0 - a0;
        let na = a0 + dx;
        na = Math.max(0, Math.min(1 - w, na));
        br.a = na; br.b = na + w;
      }
      const meta = monChartMeta['mon-ch-' + suffix];
      monChart(suffix, meta.keys, meta.opts);
      return;
    }
    const svg = e.target && e.target.closest ? e.target.closest('svg.mon-svg') : null;
    const meta = svg && monChartMeta[svg.id];
    if (!meta || !meta.pts.length) { monTipHide(); return; }
    const rect = svg.getBoundingClientRect();
    const vx = (e.clientX - rect.left) * 560 / (rect.width || 1);
    const t = meta.t0 + (vx - 46) / (560 - 46 - 10) * (meta.t1 - meta.t0);
    let best = null, bd = Infinity;
    for (const p of meta.pts) {
      const d = Math.abs(p.t - t);
      if (d < bd) { bd = d; best = p; }
    }
    if (!best) { monTipHide(); return; }
    monTipShow(e.clientX, e.clientY, monTipHtml(best, meta));
  });
  document.addEventListener('mouseleave', monTipHide);
  document.addEventListener('mousedown', (e) => {
    const svg = e.target && e.target.closest ? e.target.closest('svg.mon-brush') : null;
    if (!svg) return;
    const suffix = svg.id.replace('mon-br-', '');
    const br = monBrush['mon-ch-' + suffix];
    if (!br) return;
    const rect = svg.getBoundingClientRect();
    const f = Math.max(0, Math.min(1, (e.clientX - rect.left) / (rect.width || 1)));
    const pa = PADF(br.a, rect), pb = PADF(br.b, rect);
    let mode;
    if (Math.abs(e.clientX - pa) < 10) mode = 'a';
    else if (Math.abs(e.clientX - pb) < 10) mode = 'b';
    else if (f > br.a && f < br.b) mode = 'move';
    else {
      const w = Math.max(minBrW(), br.b - br.a);
      let a = f - w / 2;
      a = Math.max(0, Math.min(1 - w, a));
      br.a = a; br.b = a + w;
      mode = 'move';
      const meta = monChartMeta['mon-ch-' + suffix];
      monChart(suffix, meta.keys, meta.opts);
    }
    monDrag = { suffix, mode, startX: e.clientX, a0: br.a, b0: br.b, rect };
    e.preventDefault();
  });
  document.addEventListener('mouseup', () => { monDrag = null; });
  document.addEventListener('dblclick', (e) => {
    const svg = e.target && e.target.closest ? e.target.closest('svg.mon-brush') : null;
    if (!svg) return;
    const suffix = svg.id.replace('mon-br-', '');
    monBrush['mon-ch-' + suffix] = { a: 0, b: 1 };
    const meta = monChartMeta['mon-ch-' + suffix];
    if (meta) monChart(suffix, meta.keys, meta.opts);
  });
}

const minBrW = () => 0.02;
const PADF = (f, rect) => rect.left + 46 / 560 * rect.width + f * (rect.width - 56 / 560 * rect.width);

function monRenderCharts() {
  const info = monRangeInfo();
  const pct = MON_PCT;
  monLegend('#mon-legend-load', [
    { color: MON_COLORS.orange, label: 'CPU使用率' },
    { color: MON_COLORS.blue, label: '1分钟' }, { color: MON_COLORS.green, label: '5分钟' }, { color: MON_COLORS.purple, label: '15分钟' },
  ]);
  monChart('usage', [{ key: 'cpu', color: MON_COLORS.orange, label: '资源使用率', fmt: pct }],
    { t0: info.t0, t1: info.t1, max: 100, kind: 'load' });
  monChart('load', [
    { key: 'l1', color: MON_COLORS.blue, label: '1分钟', fmt: v => (+v).toFixed(2) },
    { key: 'l5', color: MON_COLORS.green, label: '5分钟', fmt: v => (+v).toFixed(2) },
    { key: 'l15', color: MON_COLORS.purple, label: '15分钟', fmt: v => (+v).toFixed(2) },
  ], { t0: info.t0, t1: info.t1, kind: 'load' });
  monChart('cpu', [{ key: 'cpu', color: MON_COLORS.green, label: 'CPU', fmt: pct }],
    { t0: info.t0, t1: info.t1, max: 100, kind: 'cpu' });
  monLegend('#mon-legend-cpu', [{ color: MON_COLORS.green, label: 'CPU使用率' }]);
  monChart('mem', [{ key: 'mem', color: MON_COLORS.green, label: '内存', fmt: pct }],
    { t0: info.t0, t1: info.t1, max: 100, kind: 'mem' });
  monLegend('#mon-legend-mem', [{ color: MON_COLORS.green, label: '内存使用率' }]);
  const kbF = v => v >= 1024 ? (v / 1024).toFixed(2) + ' MB/s' : Math.round(v) + ' KB/s';
  const iopsF = v => Math.round(v) + ' 次/s';
  const dKb = [{ key: 'rkb', color: MON_COLORS.blue, label: '读取', fmt: kbF }, { key: 'wkb', color: MON_COLORS.orange, label: '写入', fmt: kbF }];
  const dIops = [{ key: 'riops', color: MON_COLORS.blue, label: '读取次数', fmt: iopsF }, { key: 'wiops', color: MON_COLORS.orange, label: '写入次数', fmt: iopsF }];
  const dKeys = $('#mon-disk-unit').value === 'iops' ? dIops : dKb;
  monLegend('#mon-legend-disk', dKeys);
  monChart('disk', dKeys, { t0: info.t0, t1: info.t1, kind: 'disk' });
  const mb = $('#mon-net-unit').value === 'mb';
  const nfmt = mb ? v => (+v).toFixed(2) + ' MB/s' : kbF;
  const netKeys = [{ key: 'up', color: MON_COLORS.red, label: '上行', fmt: nfmt }, { key: 'down', color: MON_COLORS.blue, label: '下行', fmt: nfmt }];
  monLegend('#mon-legend-net', netKeys);
  monChart('net', netKeys, { t0: info.t0, t1: info.t1, kind: 'net', convert: mb ? (p => ({ ...p, up: p.up / 1024, down: p.down / 1024 })) : null });
}

async function monLoadCharts(quiet) {
  const inv = T(quiet);
  if (!inv) return;
  const info = monRangeInfo();
  if (!info.dates.length) { await uiAlert('请选择自定义时间的起止日期'); return; }
  try {
    const text = await inv('monitor_query', { dates: info.dates });
    const r = monParse(text);
    monData = r.pts;
    monProc = r.proc;
    monDec = monDecimate(monData);
    $('#mon-no-data').hidden = monData.length > 0;
    $('#mon-state').textContent = monData.length ? `已加载 ${monData.length} 个采样点` : '';
    monRenderCharts();
  } catch (e) {
    $('#mon-no-data').hidden = false;
    $('#mon-no-data-text').textContent = '查询失败：' + e;
  }
}

async function loadMonitorPage(quiet) {
  const inv = T(quiet);
  if (!inv) return;
  monStopTimer();
  try {
    const st = await inv('monitor_status');
    $('#mon-switch').checked = st.enabled;
    if (!$('#mon-days').value) $('#mon-days').value = st.days || 30;
    $('#mon-size').textContent = st.sizeMb > 0 ? st.sizeMb + ' MB' : '0 MB';
    $('#mon-state').textContent = st.enabled ? '每分钟自动采集一次' : '未开启监控';
    if (st.enabled) {
      await monLoadCharts(quiet);
      // 今天视图：每分钟自动刷新图表（静默，不弹遮罩）
      if (monRange === 'today') monTimer = setInterval(() => loadMonitorPage(true), 60000);
    } else {
      $('#mon-no-data').hidden = false;
    }
  } catch (e) {
    $('#mon-no-data').hidden = false;
    $('#mon-no-data-text').textContent = '获取监控状态失败：' + e;
  }
}

function monStopTimer() { if (monTimer) { clearInterval(monTimer); monTimer = null; } }

function bindMonitorEvents() {
  monBindChartInteractions();
  $('#mon-switch').addEventListener('change', async () => {
    const inv = T();
    const on = $('#mon-switch').checked;
    try {
      if (on) {
        const msg = await inv('monitor_enable', { days: Math.max(1, Math.round(+$('#mon-days').value || 30)) });
        await uiAlert(msg);
      } else {
        if (!await uiConfirm('停止监控？采集任务将取消，已采集的数据保留。')) { $('#mon-switch').checked = true; return; }
        await inv('monitor_disable');
      }
      loadMonitorPage();
    } catch (e) { $('#mon-switch').checked = !on; await uiAlert('操作失败：' + e); }
  });
  $('#mon-days-save').addEventListener('click', async () => {
    const inv = T();
    const days = Math.max(1, Math.round(+$('#mon-days').value || 30));
    try {
      const msg = await inv('monitor_set_days', { days });
      $('#mon-days').value = days;
      await uiAlert(msg);
    } catch (e) { await uiAlert('修改失败：' + e); }
  });
  $('#mon-clear').addEventListener('click', async () => {
    if (!await uiConfirm('清空所有监控记录？此操作不可恢复。')) return;
    try { await T()('monitor_clear'); await uiAlert('监控记录已清空'); monLoadCharts(); } catch (e) { await uiAlert('清空失败：' + e); }
  });
  document.querySelectorAll('.mon-range').forEach(b => b.addEventListener('click', () => {
    monRange = b.dataset.range;
    document.querySelectorAll('.mon-range').forEach(x => x.classList.toggle('active', x === b));
    const custom = monRange === 'custom';
    $('#mon-date-start').hidden = !custom;
    $('#mon-date-end').hidden = !custom;
    $('#mon-custom-apply').hidden = !custom;
    if (!custom) monLoadCharts();
  }));
  $('#mon-custom-apply').addEventListener('click', monLoadCharts);
  $('#mon-disk-unit').addEventListener('change', monRenderCharts);
  $('#mon-net-unit').addEventListener('change', monRenderCharts);
}

// ---------------------------------------------------------------- 系统防火墙（ufw）
let fwRules = [];
let fwInstalled = false;
let fwEnabled = false;
let fwFilterType = 'port';   // port / ip
let fwVer = 'all';           // all / 4 / 6
let fwSearch = '';
let fwPage = 1;
let fwSize = 20;
let fwChecked = {};          // num -> bool

let sshSysTab = 'firewall';   // 系统页一级页签：firewall / ssh / fail2ban

function loadSystemPage() {
  if (sshSysTab === 'ssh') {
    sshLoad();
    if (sshSshTab === 'users') sshLoadUsers();
    if (sshSshTab === 'logs') sshLoadLogs();
  } else if (sshSysTab === 'fail2ban') loadF2bPage();
  else if (sshSysTab === 'repo') loadRepo();
  else fwLoad();
}

function fwActLabel(r) {
  const map = { allow: '允许', deny: '拒绝', reject: '拒绝', limit: '限制' };
  return `<span class="fw-act ${r.action}">${map[r.action] || '其他'}</span>`;
}

// IP 规则：指定了来源的规则；端口规则：未指定来源的端口/方向规则
function fwIsIp(r) { return !!r.source && r.source !== 'Anywhere'; }

function fwFilteredAll() {
  const kw = fwSearch.trim().toLowerCase();
  return fwRules.filter(r => {
    if (fwVer === '4' && r.isV6) return false;
    if (fwVer === '6' && !r.isV6) return false;
    const isIp = fwIsIp(r);
    if (fwFilterType === 'port' && isIp) return false;
    if (fwFilterType === 'ip' && !isIp) return false;
    if (!kw) return true;
    return `${r.port} ${r.protocol} ${r.source} ${r.comment}`.toLowerCase().includes(kw);
  });
}

function fwRender() {
  const tbody = $('#fw-tbody');
  const empty = $('#fw-empty');
  const emptyText = $('#fw-empty-text');

  $('#fw-count-port').textContent = fwRules.filter(r => !fwIsIp(r)).length;
  $('#fw-count-ip').textContent = fwRules.filter(r => fwIsIp(r)).length;
  $('#fw-switch').checked = fwEnabled;
  $('#fw-add').textContent = fwFilterType === 'ip' ? '添加IP规则' : '添加端口规则';
  $('#fw-search').placeholder = fwFilterType === 'ip' ? '请输入IP地址/备注' : '请输入端口/备注搜索';

  const thead = $('#fw-thead');
  const isIpTab = fwFilterType === 'ip';
  thead.innerHTML = isIpTab
    ? '<tr><th class="fm-check"><input type="checkbox" id="fw-all" /></th><th>IP地址</th><th>策略</th><th>方向</th><th>备注</th><th>操作</th></tr>'
    : '<tr><th class="fm-check"><input type="checkbox" id="fw-all" /></th><th>协议</th><th>端口</th><th>策略</th><th>方向</th><th>来源</th><th>备注</th><th>操作</th></tr>';
  // 表头每次重建，全选框重新绑定
  $('#fw-all').addEventListener('change', () => {
    const all = fwFilteredAll();
    const on = $('#fw-all').checked;
    all.slice((fwPage - 1) * fwSize, fwPage * fwSize).forEach(r => { fwChecked[r.num] = on; });
    fwRender();
  });

  if (!fwInstalled) {
    tbody.innerHTML = '';
    $('#fw-pager').innerHTML = '';
    $('#fw-page-total').textContent = '共 0 条';
    empty.hidden = false;
    emptyText.innerHTML = '服务器未安装 ufw，请先安装：apt install ufw';
    return;
  }
  if (!fwEnabled) {
    tbody.innerHTML = '';
    $('#fw-pager').innerHTML = '';
    $('#fw-page-total').textContent = '共 0 条';
    empty.hidden = false;
    emptyText.innerHTML = '未开启防火墙，请点击开启';
    return;
  }
  empty.hidden = true;

  const all = fwFilteredAll();
  if (!all.length) {
    tbody.innerHTML = '';
    $('#fw-pager').innerHTML = '';
    $('#fw-page-total').textContent = '共 0 条';
    $('#fw-all').checked = false;
    empty.hidden = false;
    emptyText.textContent = isIpTab ? 'IP列表为空' : '端口列表为空';
    return;
  }
  const pages = Math.max(1, Math.ceil(all.length / fwSize));
  if (fwPage > pages) fwPage = pages;
  const list = all.slice((fwPage - 1) * fwSize, fwPage * fwSize);
  tbody.innerHTML = list.map(r => {
    const v6 = r.isV6 ? ' <span class="fw-v6">v6</span>' : '';
    const dir = r.direction === 'ALL' ? '--' : (r.direction === 'IN' ? '入站' : r.direction === 'OUT' ? '出站' : esc(r.direction));
    const cells = isIpTab
      ? `<td class="dock-mono" title="${esc(r.source)}">${esc(r.source)}${v6}</td>
         <td>${fwActLabel(r)}</td><td>${dir}</td>
         <td title="${esc(r.comment)}">${esc(r.comment || '--')}</td>`
      : `<td>${r.protocol === 'any' ? '全部' : r.protocol.toUpperCase()}</td>
         <td class="dock-mono">${esc(r.port === '' ? '全部' : r.port)}${v6}</td>
         <td>${fwActLabel(r)}</td><td>${dir}</td>
         <td class="dock-mono" title="${esc(r.source)}">${esc(r.source)}</td>
         <td title="${esc(r.comment)}">${esc(r.comment || '--')}</td>`;
    return `<tr data-num="${r.num}">
      <td class="fm-check"><input type="checkbox" class="fw-ck" data-num="${r.num}" ${fwChecked[r.num] ? 'checked' : ''} /></td>
      ${cells}
      <td class="dock-ops"><button class="dock-op danger" data-fw-del="${r.num}">删除</button></td>
    </tr>`;
  }).join('');

  let pager = '<button class="dock-pg" data-pg="prev">‹</button>';
  for (let i = 1; i <= pages; i++) pager += `<button class="dock-pg${i === fwPage ? ' active' : ''}" data-pg="${i}">${i}</button>`;
  pager += '<button class="dock-pg" data-pg="next">›</button>';
  $('#fw-pager').innerHTML = pager;
  $('#fw-page-total').textContent = `共 ${all.length} 条`;
  const pageIds = list.map(r => String(r.num));
  $('#fw-all').checked = pageIds.length > 0 && pageIds.every(id => fwChecked[id]);
}

async function fwLoad() {
  const inv = T();
  if (!inv) return;
  try {
    const st = await inv('fw_status');
    fwInstalled = st.installed;
    fwEnabled = st.enabled;
    fwRules = st.rules || [];
    $('#fw-ping').checked = st.pingBlocked;
    $('#fw-state').textContent = st.installed
      ? (st.enabled ? `防火墙已开启，共 ${fwRules.length} 条规则` : '防火墙未开启')
      : '';
    fwRender();
  } catch (e) {
    await uiAlert('获取防火墙状态失败：' + e);
  }
}

async function fwAddRule() {
  const inv = T();
  if (!inv) return;
  const port = $('#fw-rule-port').value.trim();
  const proto = $('#fw-rule-proto').value;
  const source = $('#fw-rule-src-sel').value === 'spec' ? $('#fw-rule-source').value.trim() : '';
  const direction = $('#fw-rule-dir').value;
  const comment = $('#fw-rule-comment').value.trim();
  if (!port) { await uiAlert('请填写端口'); return; }
  if ($('#fw-rule-src-sel').value === 'spec' && !source) { await uiAlert('请填写来源 IP/网段'); return; }
  try {
    const msg = await inv('fw_rule_add', { action: $('#fw-rule-action').value, port, proto, source, direction, comment });
    $('#fw-rule-modal').hidden = true;
    $('#fw-rule-port').value = ''; $('#fw-rule-source').value = ''; $('#fw-rule-comment').value = '';
    await uiAlert(msg || '添加成功');
    fwLoad();
  } catch (e) { await uiAlert('添加失败：' + e); }
}

async function fwAddIpRule() {
  const inv = T();
  if (!inv) return;
  const ips = $('#fw-ip-list').value.split(/[,，\s]+/).map(s => s.trim()).filter(Boolean);
  const direction = $('#fw-ip-dir').value;
  const comment = $('#fw-ip-comment').value.trim();
  if (!ips.length) { await uiAlert('请填写 IP 地址'); return; }
  if (ips.length > 50) { await uiAlert('一次最多添加 50 个 IP'); return; }
  const action = $('#fw-ip-action').value;
  let ok = 0; const fail = [];
  for (const ip of ips) {
    try {
      await inv('fw_rule_add', { action, port: '', proto: '', source: ip, direction, comment });
      ok++;
    } catch (e) { fail.push(`${ip}：${e}`); }
  }
  if (!fail.length) $('#fw-ip-modal').hidden = true;
  $('#fw-ip-list').value = ''; $('#fw-ip-comment').value = '';
  await uiAlert(`添加完成：成功 ${ok} 条${fail.length ? '\n失败 ' + fail.length + ' 条：\n' + fail.slice(0, 8).join('\n') : ''}`);
  fwLoad();
}

async function fwDelete(nums) {
  const inv = T();
  if (!inv) return;
  if (!await uiConfirm(`确定删除选中的 ${nums.length} 条规则吗？删除后立即生效。`)) return;
  try {
    await inv('fw_rule_delete', { nums });
    fwChecked = {};
    fwLoad();
  } catch (e) { await uiAlert('删除失败：' + e); }
}

function fwExport() {
  const data = fwRules.map(r => ({
    action: r.action, port: r.port, protocol: r.protocol, source: r.source, comment: r.comment,
  }));
  const blob = new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' });
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = 'ufw-rules.json';
  a.click();
  URL.revokeObjectURL(a.href);
}

async function fwImport(file) {
  const inv = T();
  if (!inv) return;
  let data;
  try { data = JSON.parse(await file.text()); }
  catch (e) { await uiAlert('文件解析失败：' + e); return; }
  if (!Array.isArray(data)) { await uiAlert('文件格式不正确（应为规则数组）'); return; }
  let ok = 0, fail = [];
  for (const r of data) {
    try {
      await inv('fw_rule_add', {
        action: r.action === 'deny' || r.action === 'limit' ? r.action : 'allow',
        port: String(r.port || ''), proto: r.protocol === 'tcp' || r.protocol === 'udp' ? r.protocol : '',
        source: r.source && r.source !== 'Anywhere' ? r.source : '', direction: 'in', comment: r.comment || '',
      });
      ok++;
    } catch (e) { fail.push(`${r.port || r.source || '?'}：${e}`); }
  }
  await uiAlert(`导入完成：成功 ${ok} 条${fail.length ? '\n失败 ' + fail.length + ' 条：\n' + fail.slice(0, 8).join('\n') : ''}`);
  fwLoad();
}

function bindSystemEvents() {
  // 子页签
  $('#system-subnav').addEventListener('click', (e) => {
    const b = e.target.closest('button');
    if (!b) return;
    sshSysTab = b.dataset.tab;
    document.querySelectorAll('#system-subnav button').forEach(x => x.classList.toggle('active', x === b));
    $('#fw-card').hidden = sshSysTab !== 'firewall';
    $('#ssh-card').hidden = sshSysTab !== 'ssh';
    $('#f2b-card').hidden = sshSysTab !== 'fail2ban';
    $('#repo-card').hidden = sshSysTab !== 'repo';
    if (sshSysTab === 'ssh') sshLoad();
    else if (sshSysTab === 'fail2ban') loadF2bPage();
    else if (sshSysTab === 'repo') loadRepo();
    else fwLoad();
  });
  // SSH 卡片内子页签
  document.querySelectorAll('[data-sshtab]').forEach(b => b.addEventListener('click', () => {
    sshSshTab = b.dataset.sshtab;
    document.querySelectorAll('[data-sshtab]').forEach(x => x.classList.toggle('active', x === b));
    $('#ssh-pane-base').hidden = sshSshTab !== 'base';
    $('#ssh-pane-users').hidden = sshSshTab !== 'users';
    $('#ssh-pane-logs').hidden = sshSshTab !== 'logs';
    if (sshSshTab === 'users') sshLoadUsers();
    if (sshSshTab === 'logs') sshLoadLogs();
  }));
  bindSshEvents();
  // 软件源
  $('#repo-mirrors').addEventListener('click', (e) => {
    const t = e.target.closest('[data-rmirror]');
    if (!t) return;
    const m = REPO_MIRRORS.find(x => x.id === t.dataset.rmirror);
    if (m && m.aptOnly && repoInfoData && repoInfoData.family !== 'apt') { uiAlert('该镜像仅支持 Debian/Ubuntu 系'); return; }
    if (m && repoInfoData && !repoInfoData.supported) { uiAlert('当前系统不支持自动换源'); return; }
    repoSel = t.dataset.rmirror;
    repoRender();
  });
  $('#repo-apply').addEventListener('click', repoApply);
  $('#repo-restore').addEventListener('click', repoRestore);
  $('#repo-cache').addEventListener('click', repoUpdateCache);
  // 防火墙开关
  $('#fw-switch').addEventListener('change', async () => {
    const on = $('#fw-switch').checked;
    if (on) {
      if (!await uiConfirm('开启防火墙后会按现有规则过滤流量，请确认已放行 SSH 端口（22），否则会失联！')) {
        $('#fw-switch').checked = fwEnabled; return;
      }
    } else {
      if (!await uiConfirm('确定关闭防火墙吗？关闭后所有端口规则将不再生效。')) {
        $('#fw-switch').checked = fwEnabled; return;
      }
    }
    try {
      await T()('fw_set_enable', { enable: on });
      fwLoad();
    } catch (e) { $('#fw-switch').checked = fwEnabled; await uiAlert('操作失败：' + e); }
  });
  // 禁ping
  $('#fw-ping').addEventListener('change', async () => {
    const block = $('#fw-ping').checked;
    try {
      const msg = await T()('fw_set_ping', { block });
      await uiAlert(msg || (block ? '已禁止 ping（外部无法 ping 通本机）' : '已允许 ping'));
      fwLoad();
    } catch (e) { $('#fw-ping').checked = !block; await uiAlert('操作失败：' + e); }
  });
  // IPv4/IPv6 筛选
  $('#fw-ver').addEventListener('change', () => { fwVer = $('#fw-ver').value; fwPage = 1; fwRender(); });
  // 规则类型页签
  document.querySelectorAll('.fw-tab').forEach(b => b.addEventListener('click', () => {
    fwFilterType = b.dataset.type;
    fwPage = 1;
    document.querySelectorAll('.fw-tab').forEach(x => x.classList.toggle('active', x === b));
    fwRender();
  }));
  // 搜索
  $('#fw-search').addEventListener('input', () => { fwSearch = $('#fw-search').value; fwPage = 1; fwRender(); });
  // 添加规则（按当前页签打开对应弹窗）
  $('#fw-add').addEventListener('click', () => {
    if (!fwEnabled) { uiAlert('请先开启防火墙'); return; }
    if (fwFilterType === 'ip') $('#fw-ip-modal').hidden = false;
    else $('#fw-rule-modal').hidden = false;
  });
  $('#fw-rule-save').addEventListener('click', fwAddRule);
  $('#fw-ip-save').addEventListener('click', fwAddIpRule);
  // 端口规则弹窗：来源 所有IP/指定IP 切换
  $('#fw-rule-src-sel').addEventListener('change', () => {
    $('#fw-rule-source').hidden = $('#fw-rule-src-sel').value !== 'spec';
  });
  // 导入/导出
  $('#fw-export').addEventListener('click', fwExport);
  $('#fw-import').addEventListener('click', () => { if (fwEnabled) $('#fw-import-file').click(); else uiAlert('请先开启防火墙'); });
  $('#fw-import-file').addEventListener('change', (e) => {
    const f = e.target.files[0];
    if (f) fwImport(f);
    e.target.value = '';
  });
  // 勾选（fw-all 在 fwRender 里动态绑定；行内勾选走委托）
  // 表格行操作
  $('#fw-tbody').addEventListener('click', (e) => {
    const ck = e.target.closest('.fw-ck');
    if (ck) { fwChecked[+ck.dataset.num] = ck.checked; $('#fw-all').checked = false; return; }
    const del = e.target.closest('[data-fw-del]');
    if (del) fwDelete([+del.dataset.fwDel]);
  });
  // 批量操作
  $('#fw-batch-run').addEventListener('click', () => {
    const op = $('#fw-batch-op').value;
    if (!op) { uiAlert('请选择批量操作'); return; }
    const nums = Object.entries(fwChecked).filter(([, v]) => v).map(([k]) => +k);
    if (!nums.length) { uiAlert('请先勾选规则'); return; }
    if (op === 'del') fwDelete(nums);
  });
  // 分页
  $('#fw-pager').addEventListener('click', (e) => {
    const b = e.target.closest('.dock-pg');
    if (!b) return;
    const pages = Math.max(1, Math.ceil(fwFilteredAll().length / fwSize));
    if (b.dataset.pg === 'prev') fwPage = Math.max(1, fwPage - 1);
    else if (b.dataset.pg === 'next') fwPage = Math.min(pages, fwPage + 1);
    else fwPage = +b.dataset.pg;
    fwRender();
  });
  $('#fw-page-size').addEventListener('change', () => { fwSize = +$('#fw-page-size').value; fwPage = 1; fwRender(); });
}

// ================================================================ SSH 管理

let sshSt = null;          // ssh_status 返回
let sshUsers = [];
let sshLogs = [];
let sshSshTab = 'base';    // base / users / logs

function sshLoad() {
  sshLoadStatus();
  // fail2ban 开关状态（与 fail2ban 页共用同一数据源）
  const inv = T();
  if (!inv) return;
  inv('f2b_overview').then(ov => {
    const j = (ov.jails || []).find(x => x.name === 'sshd');
    $('#ssh-f2b-switch').checked = ov.installed && ov.active && !!j && j.enabled;
  }).catch(() => {});
}

async function sshLoadStatus() {
  const inv = T();
  if (!inv) return;
  try {
    sshSt = await inv('ssh_status');
    sshRenderStatus();
  } catch (e) { await uiAlert('获取 SSH 状态失败：' + e); }
}

function sshRenderStatus() {
  if (!sshSt) return;
  const st = sshSt;
  if (!st.installed) {
    $('#ssh-svc-badge').textContent = '未检测到 SSH 服务';
    $('#ssh-svc-badge').className = 'ssh-badge fail';
    $('#ssh-svc-state').textContent = '未安装';
    $('#ssh-svc-switch').checked = false;
  } else {
    const active = st.active === 'active';
    const badge = $('#ssh-svc-badge');
    badge.textContent = active ? 'SSH服务已启用' : 'SSH服务已停用';
    badge.className = 'ssh-badge ' + (active ? 'ok' : 'fail');
    $('#ssh-svc-state').textContent = active ? '运行中' : '已停止';
    $('#ssh-svc-switch').checked = active;
    $('#ssh-pw-auth').checked = st.passwordAuth;
    $('#ssh-key-auth').checked = st.pubkeyAuth;
    $('#ssh-port').value = st.port;
    $('#ssh-root-login').value = ['yes', 'without-password', 'no'].includes(st.rootLogin) ? st.rootLogin : 'without-password';
  }
  // 登录统计
  const succ = st.succTotal || 0, fail = st.failTotal || 0;
  $('#ssh-stat-succ').textContent = succ;
  $('#ssh-stat-fail').textContent = fail;
  const days = st.days || [];
  const today = new Date();
  const fmt = d => `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
  const daysAgo = n => { const d = new Date(); d.setDate(d.getDate() - n); return fmt(d); };
  const get = date => days.find(x => x.date === date) || { succ: 0, fail: 0 };
  const rows = [
    ['今日', get(fmt(today))],
    ['昨日', get(daysAgo(1))],
    ['7天', { succ, fail }],
  ];
  const maxV = Math.max(1, ...rows.map(([, r]) => Math.max(r.succ, r.fail)));
  $('#ssh-stat-rows').innerHTML = rows.map(([label, r]) => {
    const sw = Math.round(r.succ / maxV * 100), fw = Math.round(r.fail / maxV * 100);
    return `<div class="ssh-stat-row">
      <span class="ssh-stat-label">${label}</span>
      <div class="ssh-stat-bars">
        <div class="ssh-bar succ" style="width:${sw}%"></div>
        <div class="ssh-bar fail" style="width:${fw}%"></div>
      </div>
      <span class="ssh-stat-nums-txt"><i>${r.succ}</i> <i class="f">${r.fail}</i></span>
    </div>`;
  }).join('');
}

function sshRenderUsers() {
  const tbody = $('#ssh-user-tbody');
  tbody.innerHTML = sshUsers.map(u => `<tr>
    <td>${esc(u.name)}</td>
    <td>${u.uid}</td>
    <td>${u.locked ? '<span class="fw-act deny">已锁定</span>' : '<span class="fw-act allow">正常</span>'}</td>
    <td class="dock-mono">${esc(u.home)}</td>
    <td class="dock-mono">${esc(u.shell)}</td>
    <td class="dock-ops">
      <button class="dock-op" data-u-op="setpass" data-name="${esc(u.name)}">改密</button>
      ${u.locked
        ? `<button class="dock-op" data-u-op="unlock" data-name="${esc(u.name)}">解锁</button>`
        : `<button class="dock-op" data-u-op="lock" data-name="${esc(u.name)}">锁定</button>`}
      ${u.uid >= 1000 ? `<button class="dock-op danger" data-u-op="del" data-name="${esc(u.name)}">删除</button>` : ''}
    </td>
  </tr>`).join('');
  $('#ssh-user-empty').hidden = sshUsers.length > 0;
}

async function sshLoadUsers() {
  const inv = T();
  if (!inv) return;
  try {
    sshUsers = await inv('ssh_accounts_list');
    sshRenderUsers();
  } catch (e) { await uiAlert('获取用户列表失败：' + e); }
}

async function sshLoadLogs() {
  const inv = T();
  if (!inv) return;
  try {
    sshLogs = await inv('ssh_logs_get');
    sshRenderLogs();
  } catch (e) { await uiAlert('获取登录日志失败：' + e); }
}

function sshRenderLogs() {
  const tbody = $('#ssh-log-tbody');
  const list = sshLogs.slice().reverse(); // 最新在前
  tbody.innerHTML = list.map(l => `<tr>
    <td>${esc(l.time)}</td>
    <td>${esc(l.user || '--')}</td>
    <td class="dock-mono">${esc(l.ip || '--')}</td>
    <td>${esc(l.method || '--')}</td>
    <td>${l.ok ? '<span class="fw-act allow">成功</span>' : '<span class="fw-act deny">失败</span>'}</td>
  </tr>`).join('');
  $('#ssh-log-empty').hidden = list.length > 0;
  $('#ssh-log-hint').textContent = list.length ? `共 ${list.length} 条（最近在前）` : '';
}

function sshB64Pair(name, pass) {
  const bytes = new TextEncoder().encode(`${name}:${pass}`);
  let bin = '';
  bytes.forEach(b => { bin += String.fromCharCode(b); });
  return btoa(bin);
}

function sshPassStrengthOk(p) {
  return p.length >= 8 && /[a-zA-Z]/.test(p) && /[0-9]/.test(p);
}

async function sshSaveConfig(patch, tip) {
  const inv = T();
  if (!inv) return false;
  try {
    await inv('ssh_config_save', patch);
    if (tip) await uiAlert(tip);
    return true;
  } catch (e) { await uiAlert('保存失败：' + e); return false; }
}

function bindSshEvents() {
  // SSH 服务开关
  $('#ssh-svc-switch').addEventListener('change', async () => {
    const on = $('#ssh-svc-switch').checked;
    if (on) {
      if (!await uiConfirm('确定启动 SSH 服务吗？')) { $('#ssh-svc-switch').checked = false; return; }
    } else {
      if (!await uiConfirm('⚠️ 确定停止 SSH 服务吗？停止后面板将无法连接服务器（面板所有功能都依赖 SSH），请谨慎操作！')) { $('#ssh-svc-switch').checked = true; return; }
    }
    try {
      await T()('ssh_service_set', { enable: on });
      await uiAlert(on ? 'SSH 服务已启动' : 'SSH 服务已停止');
      sshLoadStatus();
    } catch (e) { $('#ssh-svc-switch').checked = !on; await uiAlert('操作失败：' + e); }
  });
  // 密码登录开关
  $('#ssh-pw-auth').addEventListener('change', async () => {
    const on = $('#ssh-pw-auth').checked;
    if (!on && $('#ssh-key-auth').checked === false && !await uiConfirm('密码登录与密钥登录将同时关闭，你可能无法登录服务器！确定继续？')) {
      $('#ssh-pw-auth').checked = true; return;
    }
    if (await sshSaveConfig({ passwordAuth: on })) { await uiAlert('SSH 配置已保存并生效'); sshLoadStatus(); }
    else $('#ssh-pw-auth').checked = !on;
  });
  // 密钥登录开关
  $('#ssh-key-auth').addEventListener('change', async () => {
    const on = $('#ssh-key-auth').checked;
    if (await sshSaveConfig({ pubkeyAuth: on })) { await uiAlert('SSH 配置已保存并生效'); sshLoadStatus(); }
    else $('#ssh-key-auth').checked = !on;
  });
  // 端口
  $('#ssh-port-refresh').addEventListener('click', sshLoadStatus);
  $('#ssh-port-save').addEventListener('click', async () => {
    const port = $('#ssh-port').value.trim();
    if (!/^\d{1,5}$/.test(port) || +port < 1 || +port > 65535) { await uiAlert('端口范围 1-65535'); return; }
    if (!await uiConfirm(`确定将 SSH 端口修改为 ${port} 吗？\n\n修改后请同步更新面板服务器配置里的连接端口，否则面板将无法连接！`)) return;
    if (await sshSaveConfig({ port: +port })) { await uiAlert(`端口已修改为 ${port}，请更新面板连接配置中的端口`); sshLoadStatus(); }
  });
  // Root 登录策略
  $('#ssh-root-login').addEventListener('change', async () => {
    const v = $('#ssh-root-login').value;
    if (v === 'no' && !await uiConfirm('确定禁止 Root 登录吗？请确认已有其他可登录账号，否则会失联！')) {
      $('#ssh-root-login').value = sshSt?.rootLogin || 'without-password'; return;
    }
    if (await sshSaveConfig({ rootLogin: v })) { await uiAlert('SSH 配置已保存并生效'); sshLoadStatus(); }
    else $('#ssh-root-login').value = sshSt?.rootLogin || 'yes';
  });
  // Root 密码重置
  $('#ssh-root-pass-reset').addEventListener('click', async () => {
    const p = $('#ssh-root-pass').value;
    if (!p) { await uiAlert('请输入新密码'); return; }
    if (!sshPassStrengthOk(p)) { await uiAlert('密码强度不足：至少 8 位，需包含字母和数字'); return; }
    if (!await uiConfirm('确定重置 Root 密码吗？新密码立即生效，请牢记。')) return;
    try {
      await T()('ssh_root_password_set', { passwordB64: sshB64Pair('root', p) });
      $('#ssh-root-pass').value = '';
      await uiAlert('Root 密码已重置');
    } catch (e) { await uiAlert('重置失败：' + e); }
  });
  // Root 密钥
  $('#ssh-key-view').addEventListener('click', async () => {
    try {
      const key = await T()('ssh_root_key_read');
      $('#ssh-key-text').value = key || '';
      $('#ssh-key-modal').hidden = false;
    } catch (e) { await uiAlert('读取密钥失败：' + e); }
  });
  $('#ssh-key-copy').addEventListener('click', async () => {
    try { await navigator.clipboard.writeText($('#ssh-key-text').value); await uiAlert('已复制到剪贴板'); }
    catch (e) { await uiAlert('复制失败：' + e); }
  });
  $('#ssh-key-download').addEventListener('click', () => {
    const blob = new Blob([$('#ssh-key-text').value || ''], { type: 'text/plain' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url; a.download = 'authorized_keys.txt'; a.click();
    URL.revokeObjectURL(url);
  });
  // fail2ban（与 fail2ban 页联动的 SSH 防攻击 jail）
  $('#ssh-f2b-switch').addEventListener('change', async () => {
    const on = $('#ssh-f2b-switch').checked;
    const inv = T();
    if (!inv) return;
    if (on) {
      if (!await uiConfirm('开启 SSH 防攻击防护？首次开启将自动安装 fail2ban 软件包（约十几秒）。')) { $('#ssh-f2b-switch').checked = false; return; }
      try {
        const cfg = await inv('f2b_jail_read', { name: 'sshd' });
        await inv('f2b_jail_set', {
          name: 'sshd', port: cfg.port || 'ssh', logpath: cfg.logpath || '',
          maxretry: +cfg.maxretry || 5, findtime: +cfg.findtime || 600, bantime: +cfg.bantime || 600,
          enable: true,
        });
        await uiAlert('SSH 防攻击防护已开启');
        sshLoad(); // 以服务端实际状态刷新开关
      } catch (e) { $('#ssh-f2b-switch').checked = false; await uiAlert('开启失败：' + e); }
    } else {
      if (!await uiConfirm('关闭 SSH 防攻击防护？服务器将不再自动封禁 SSH 暴力破解 IP。')) { $('#ssh-f2b-switch').checked = true; return; }
      try {
        await inv('f2b_jail_set', { name: 'sshd', port: 'ssh', logpath: '', maxretry: 5, findtime: 600, bantime: 600, enable: false });
        await uiAlert('SSH 防攻击防护已关闭');
      } catch (e) { await uiAlert('关闭失败：' + e); }
    }
  });
  $('#ssh-f2b-config').addEventListener('click', () => f2bOpenCfg('sshd', 'ssh'));
  $('#ssh-f2b-logs').addEventListener('click', f2bShowLogs);
  // 账号管理
  $('#ssh-user-add').addEventListener('click', () => {
    $('#ssh-user-name').value = ''; $('#ssh-user-pass').value = '';
    $('#ssh-user-modal').hidden = false;
  });
  $('#ssh-user-save').addEventListener('click', async () => {
    const inv = T();
    if (!inv) return;
    const name = $('#ssh-user-name').value.trim(), pass = $('#ssh-user-pass').value;
    if (!/^[a-zA-Z_][a-zA-Z0-9._-]{0,31}$/.test(name)) { await uiAlert('用户名格式不正确：字母或下划线开头，仅含字母/数字/./-/_'); return; }
    if (pass.length < 6) { await uiAlert('密码长度至少 6 位'); return; }
    try {
      await inv('ssh_account_add', { name, passwordB64: sshB64Pair(name, pass), shell: $('#ssh-user-shell').value });
      $('#ssh-user-modal').hidden = true;
      await uiAlert(`用户 ${name} 已创建`);
      sshLoadUsers();
    } catch (e) { await uiAlert('创建失败：' + e); }
  });
  $('#ssh-user-refresh').addEventListener('click', sshLoadUsers);
  $('#ssh-user-tbody').addEventListener('click', async (e) => {
    const b = e.target.closest('button[data-u-op]');
    if (!b) return;
    const { uOp: action, name } = b.dataset;
    const inv = T();
    if (!inv) return;
    if (action === 'setpass') {
      const p = await uiPrompt(`为用户 ${name} 设置新密码（至少6位）`);
      if (p === null) return;
      if (p.length < 6) { await uiAlert('密码长度至少 6 位'); return; }
      try { await inv('ssh_account_action', { name, action: 'setpass', passwordB64: sshB64Pair(name, p) }); await uiAlert('密码已修改'); }
      catch (err) { await uiAlert('修改失败：' + err); }
    } else if (action === 'lock' || action === 'unlock') {
      if (!await uiConfirm(`确定${action === 'lock' ? '锁定' : '解锁'}用户 ${name} 吗？`)) return;
      try { await inv('ssh_account_action', { name, action }); await uiAlert('操作成功'); sshLoadUsers(); }
      catch (err) { await uiAlert('操作失败：' + err); }
    } else if (action === 'del') {
      if (!await uiConfirm(`确定删除用户 ${name} 吗？其家目录将被一并删除！`)) return;
      try { await inv('ssh_account_action', { name, action: 'del' }); await uiAlert('用户已删除'); sshLoadUsers(); }
      catch (err) { await uiAlert('删除失败：' + err); }
    }
  });
  // 登录日志
  $('#ssh-log-refresh').addEventListener('click', sshLoadLogs);
}

// ================================================================ fail2ban 防攻击

const F2B_PRESETS = [
  { name: 'sshd', label: 'SSH 防攻击', desc: '防止 SSH 密码暴力破解（与 SSH管理 页的“SSH安全防护”联动）', port: 'ssh', logpath: '' },
  { name: 'nginx-http-auth', label: 'Nginx 认证防护', desc: 'Nginx 基本认证（401）暴力破解防护', port: 'http,https', logpath: '/var/log/nginx/*error.log' },
  { name: 'vsftpd', label: 'FTP 防护', desc: 'FTP 登录暴力破解防护', port: 'ftp,ftp-data', logpath: '/var/log/vsftpd.log' },
  { name: 'mysqld-auth', label: 'MySQL 防爆破', desc: 'MySQL 远程登录认证失败防护', port: 'mysql', logpath: '/var/log/mysql/error.log' },
  { name: 'redis', label: 'Redis 防护', desc: 'Redis 认证失败防护（需已设置 requirepass）', port: '6379', logpath: '/var/log/redis/redis-server.log' },
  { name: 'postfix', label: 'SMTP 防护', desc: '邮件发送服务认证暴力破解防护', port: 'smtp,465,submission', logpath: '/var/log/mail.log' },
  { name: 'dovecot', label: '收信服务防护', desc: 'IMAP/POP3 登录暴力破解防护', port: 'pop3,pop3s,imap,imaps,submission', logpath: '/var/log/mail.log' },
];
let f2bOv = null;
let f2bCfgTarget = null;   // 正在配置的 jail
let f2bCfgBack = null;     // 保存后刷新来源页：'ssh' / null

function loadF2bPage() {
  const inv = T();
  if (!inv) return;
  inv('f2b_overview').then(ov => { f2bOv = ov; f2bRender(); }).catch(e => {
    $('#f2b-state').textContent = '加载失败：' + e;
  });
}

function f2bRender() {
  if (!f2bOv) return;
  const ov = f2bOv;
  $('#f2b-switch').checked = ov.installed && ov.active;
  const badge = $('#f2b-badge');
  badge.hidden = !(ov.installed && ov.active);
  $('#f2b-state').textContent = !ov.installed
    ? '服务器未安装 fail2ban，开启任一防护将自动安装'
    : (ov.active ? '服务运行中' : '服务未运行');

  const wrap = $('#f2b-jails');
  wrap.innerHTML = F2B_PRESETS.map(p => {
    const j = (ov.jails || []).find(x => x.name === p.name);
    const on = ov.active && j && j.enabled;
    return `<div class="f2b-jail">
      <div class="f2b-jail-info">
        <b>${p.label}</b>
        <span class="f2b-desc">${p.desc}</span>
        <span class="f2b-meta">filter: ${p.name}${p.port ? ' · 端口: ' + p.port : ''}</span>
      </div>
      <div class="f2b-jail-state">${on
        ? `<span class="fw-act allow">防护中</span><span class="f2b-banned-n">封禁 <i>${j ? j.banned : 0}</i> 个 IP</span>`
        : '<span class="fw-act other">未开启</span>'}</div>
      <div class="f2b-jail-ops">
        <input type="checkbox" class="lp-switch" data-f2b-jail="${p.name}" ${on ? 'checked' : ''} />
        <button class="btn small" data-f2b-cfg="${p.name}">配置</button>
        <button class="btn small" data-f2b-ban="${p.name}">封禁列表</button>
      </div>
    </div>`;
  }).join('');
}

function f2bShowLogs() {
  const inv = T();
  if (!inv) return;
  inv('ssh_f2b_logs').then(txt => {
    $('#ssh-f2b-log-text').textContent = txt || '暂无日志';
    $('#ssh-f2b-log-modal').hidden = false;
  }).catch(e => uiAlert('获取日志失败：' + e));
}

async function f2bToggleJail(name, on) {
  const inv = T();
  if (!inv) return;
  const preset = F2B_PRESETS.find(p => p.name === name);
  try {
    if (on) {
      if (!await uiConfirm(`开启「${preset.label}」？${name === 'sshd' ? '' : '请确认对应服务已安装且日志路径正确，否则 jail 可能启动失败。'}`)) {
        f2bRender(); return;
      }
      const cfg = await inv('f2b_jail_read', { name });
      await inv('f2b_jail_set', {
        name, port: cfg.port || preset.port, logpath: cfg.logpath || preset.logpath,
        maxretry: +cfg.maxretry || 5, findtime: +cfg.findtime || 600, bantime: +cfg.bantime || 600,
        enable: true,
      });
      await uiAlert(`「${preset.label}」已开启`);
    } else {
      if (!await uiConfirm(`关闭「${preset.label}」？`)) { f2bRender(); return; }
      await inv('f2b_jail_set', { name, port: '', logpath: '', maxretry: 5, findtime: 600, bantime: 600, enable: false });
      await uiAlert(`「${preset.label}」已关闭`);
    }
  } catch (e) { await uiAlert('操作失败：' + e); f2bRender(); }
  loadF2bPage();
  if (f2bCfgBack === 'ssh' || name === 'sshd') sshLoad();
}

function f2bOpenCfg(name, back) {
  const inv = T();
  if (!inv) return;
  const preset = F2B_PRESETS.find(p => p.name === name);
  f2bCfgTarget = name;
  f2bCfgBack = back || null;
  inv('f2b_jail_read', { name }).then(cfg => {
    $('#f2b-cfg-title').textContent = `${preset.label} 配置（fail2ban jail：${name}）`;
    $('#f2b-cfg-port').value = cfg.port || preset.port || '';
    $('#f2b-cfg-logpath').value = cfg.logpath || preset.logpath || '';
    $('#f2b-cfg-maxretry').value = cfg.maxretry || '5';
    $('#f2b-cfg-findtime').value = cfg.findtime || '600';
    $('#f2b-cfg-bantime').value = cfg.bantime || '600';
    $('#f2b-cfg-modal').hidden = false;
  }).catch(e => uiAlert('读取配置失败：' + e));
}

async function f2bSaveCfg() {
  const inv = T();
  if (!inv) return;
  const name = f2bCfgTarget;
  if (!name) return;
  const port = $('#f2b-cfg-port').value.trim();
  const logpath = $('#f2b-cfg-logpath').value.trim();
  const maxretry = +$('#f2b-cfg-maxretry').value, findtime = +$('#f2b-cfg-findtime').value, bantime = +$('#f2b-cfg-bantime').value;
  if (!(maxretry >= 1 && maxretry <= 100 && findtime >= 10 && bantime >= 10)) { await uiAlert('参数范围不正确'); return; }
  try {
    await inv('f2b_jail_set', { name, port, logpath, maxretry, findtime, bantime, enable: true });
    $('#f2b-cfg-modal').hidden = true;
    await uiAlert('配置已保存并生效');
    loadF2bPage();
    if (f2bCfgBack === 'ssh') { $('#ssh-f2b-switch').checked = true; }
    if (name === 'sshd') sshLoad();
  } catch (e) { await uiAlert('保存失败：' + e); }
}

async function f2bShowBanned(name) {
  const inv = T();
  if (!inv) return;
  const preset = F2B_PRESETS.find(p => p.name === name);
  try {
    const ips = await inv('f2b_banned', { name });
    $('#f2b-ban-title').textContent = `${preset.label} 封禁列表（${ips.length} 个）`;
    const list = $('#f2b-ban-list');
    list.innerHTML = ips.map(ip =>
      `<div class="f2b-ban-item"><span class="dock-mono">${esc(ip)}</span><button class="btn small" data-f2b-unban="${esc(ip)}">解封</button></div>`
    ).join('');
    $('#f2b-ban-empty').hidden = ips.length > 0;
    $('#f2b-ban-modal').hidden = false;
  } catch (e) { await uiAlert('获取封禁列表失败：' + e); }
}

function bindF2bEvents() {
  // 服务总开关
  $('#f2b-switch').addEventListener('change', async () => {
    const on = $('#f2b-switch').checked;
    const inv = T();
    if (!inv) return;
    if (!on && !await uiConfirm('确定停止 fail2ban 服务吗？所有防护将同时失效！')) { $('#f2b-switch').checked = true; return; }
    try {
      await inv('f2b_service_set', { enable: on });
      await uiAlert(on ? 'fail2ban 服务已启动' : 'fail2ban 服务已停止');
    } catch (e) { await uiAlert('操作失败：' + e); }
    loadF2bPage();
  });
  $('#f2b-refresh').addEventListener('click', loadF2bPage);
  $('#f2b-logs').addEventListener('click', f2bShowLogs);
  // jail 行操作（委托）
  $('#f2b-jails').addEventListener('change', (e) => {
    const sw = e.target.closest('input[data-f2b-jail]');
    if (sw) f2bToggleJail(sw.dataset.f2bJail, sw.checked);
  });
  $('#f2b-jails').addEventListener('click', (e) => {
    const cfg = e.target.closest('button[data-f2b-cfg]');
    if (cfg) { f2bOpenCfg(cfg.dataset.f2bCfg); return; }
    const ban = e.target.closest('button[data-f2b-ban]');
    if (ban) f2bShowBanned(ban.dataset.f2bBan);
  });
  $('#f2b-cfg-save').addEventListener('click', f2bSaveCfg);
  // 封禁列表解封（委托）
  $('#f2b-ban-list').addEventListener('click', async (e) => {
    const b = e.target.closest('button[data-f2b-unban]');
    if (!b) return;
    const ip = b.dataset.f2bUnban;
    if (!await uiConfirm(`确定解封 ${ip} 吗？`)) return;
    try {
      // 当前弹窗对应的 jail
      const title = $('#f2b-ban-title').textContent;
      const preset = F2B_PRESETS.find(p => title.includes(p.label));
      await T()('f2b_unban', { name: preset ? preset.name : 'sshd', ip });
      await uiAlert(`${ip} 已解封`);
      f2bShowBanned(preset ? preset.name : 'sshd');
      loadF2bPage();
    } catch (err) { await uiAlert('解封失败：' + err); }
  });
}

// ================================================================ 文件管理
let fileTabs = [];          // [{ path, hist: [], hi }]
let fileTabIdx = 0;
let fileEntries = [];       // 当前目录条目（或搜索结果）
let fileSearchMode = false;
let fileSortKey = 'name', fileSortDir = 1;
let filePage = 1, filePageSize = 500;
let fileSel = new Set();
let fileView = 'list';
let fileEditPath = null;

const fileLabel = (p) => p === '/' ? '根目录' : (p.split('/').filter(Boolean).pop() || '/');
const fmtFileSize = (b) => b >= 1073741824 ? (b / 1073741824).toFixed(2) + ' GB'
  : b >= 1048576 ? (b / 1048576).toFixed(2) + ' MB'
  : b >= 1024 ? (b / 1024).toFixed(1) + ' KB' : b + ' B';

function b64Utf8(s) {
  const bytes = new TextEncoder().encode(s);
  let bin = '';
  const CH = 0x8000;
  for (let i = 0; i < bytes.length; i += CH) {
    bin += String.fromCharCode.apply(null, bytes.subarray(i, i + CH));
  }
  return btoa(bin);
}

function loadFilePage() {
  if (!fileTabs.length) fileTabs = [{ path: '/', hist: ['/'], hi: 0 }];
  fileTabIdx = Math.max(0, Math.min(fileTabIdx, fileTabs.length - 1));
  fileOpen(fileTabs[fileTabIdx].path, false);
}

async function fileOpen(path, push = true) {
  const inv = T();
  if (!inv) return;
  const tab = fileTabs[fileTabIdx];
  try {
    const list = await inv('file_list', { path });
    if (push) {
      tab.hist = tab.hist.slice(0, tab.hi + 1);
      tab.hist.push(path);
      tab.hi = tab.hist.length - 1;
    }
    tab.path = path;
    fileEntries = list;
    fileSearchMode = false;
    fileSel.clear();
    filePage = 1;
    $('#file-search').value = '';
    $('#file-search-clear').hidden = true;
    fileRenderAll();
    fileLoadDisk(path);
  } catch (e) { await uiAlert('打开目录失败：' + e); }
}

function fileReload() {
  return fileOpen(fileTabs[fileTabIdx].path, false);
}

function fileRenderAll() {
  const tab = fileTabs[fileTabIdx];
  fileRenderTabs();
  fileRenderCrumb(tab.path);
  fileRenderList();
  $('#file-back').disabled = tab.hi <= 0;
  $('#file-view-list').classList.toggle('primary', fileView === 'list');
  $('#file-view-grid').classList.toggle('primary', fileView === 'grid');
  $('#file-table').hidden = fileView !== 'list';
  $('#file-grid').hidden = fileView !== 'grid';
}

function fileRenderTabs() {
  const wrap = $('#file-tabs');
  wrap.innerHTML = fileTabs.map((t, i) => `
    <div class="file-tab${i === fileTabIdx ? ' active' : ''}" data-ftab="${i}">
      <svg><use href="#i-folder"/></svg><span>${esc(fileLabel(t.path))}</span>
      ${fileTabs.length > 1 ? `<button class="file-tab-x" data-ftabx="${i}">×</button>` : ''}
    </div>`).join('') + '<button class="file-tab-add" data-ftabadd="1">＋</button>';
}

function fileRenderCrumb(path) {
  const segs = path === '/' ? [] : path.split('/').filter(Boolean);
  let html = `<span class="file-crumb-item${segs.length ? '' : ' cur'}" data-fpath="/">根目录</span>`;
  let acc = '';
  segs.forEach((s, i) => {
    acc += '/' + s;
    html += `<svg class="file-crumb-sep"><use href="#i-chevron"/></svg>` +
      `<span class="file-crumb-item${i === segs.length - 1 ? ' cur' : ''}" data-fpath="${esc(acc)}">${esc(s)}</span>`;
  });
  $('#file-crumb').innerHTML = html;
}

function fileVisible() {
  let list = fileEntries.slice();
  const q = $('#file-search').value.trim().toLowerCase();
  if (q && !fileSearchMode) list = list.filter(e => e.name.toLowerCase().includes(q));
  list.sort((a, b) => {
    const da = a.kind === 'dir' ? 0 : 1, db = b.kind === 'dir' ? 0 : 1;
    if (da !== db) return da - db;
    let r = 0;
    if (fileSortKey === 'size') r = (a.size || 0) - (b.size || 0);
    else if (fileSortKey === 'mtime') r = (a.mtime || '').localeCompare(b.mtime || '');
    else r = a.name.toLowerCase().localeCompare(b.name.toLowerCase());
    return r * fileSortDir;
  });
  return list;
}

function fileRenderList() {
  const all = fileVisible();
  const pages = Math.max(1, Math.ceil(all.length / filePageSize));
  if (filePage > pages) filePage = pages;
  const start = (filePage - 1) * filePageSize;
  const items = all.slice(start, start + filePageSize);
  const tbody = $('#file-tbody');
  tbody.innerHTML = items.map(e => {
    const isDir = e.kind === 'dir';
    const icon = isDir ? 'i-folder' : e.kind === 'link' ? 'i-link' : 'i-file';
    const cls = isDir ? 'dir' : e.kind === 'link' ? 'link' : 'file';
    const sizeHtml = isDir
      ? `<button class="file-calc" data-fcalc="${esc(e.path)}">计算</button>`
      : fmtFileSize(e.size || 0);
    const ops = [];
    if (isDir) {
      ops.push(`<button class="btn small" data-fopen="${esc(e.path)}">打开</button>`);
      ops.push(`<button class="btn small" data-fdla="${esc(e.path)}">下载</button>`);
    } else {
      ops.push(`<button class="btn small" data-fdl="${esc(e.path)}">下载</button>`);
      ops.push(`<button class="btn small" data-fed="${esc(e.path)}">编辑</button>`);
    }
    ops.push(`<button class="btn small" data-fren="${esc(e.path)}" data-fname="${esc(e.name)}">重命名</button>`);
    ops.push(`<button class="btn small" data-fdel="${esc(e.path)}">删除</button>`);
    return `<tr class="file-row${fileSel.has(e.path) ? ' sel' : ''}" data-fpath="${esc(e.path)}">
      <td><input type="checkbox" data-fchk="${esc(e.path)}" ${fileSel.has(e.path) ? 'checked' : ''} /></td>
      <td><div class="file-name-cell">
        <svg class="${cls}"><use href="#${icon}"/></svg>
        <span class="file-name" data-fopen="${esc(e.path)}">${esc(e.name)}</span>
        ${e.link ? `<span class="file-linkto">→ ${esc(e.link)}</span>` : ''}
      </div></td>
      <td class="dock-mono">${esc(e.mode)}/${esc(e.owner)}</td>
      <td>${sizeHtml}</td>
      <td class="dock-mono">${esc(e.mtime)}</td>
      <td class="file-note">${e.link ? '→ ' + esc(e.link) : ''}</td>
      <td class="dock-ops">${ops.join('')}</td>
    </tr>`;
  }).join('');
  $('#file-empty').hidden = items.length > 0;
  $('#file-empty-text').textContent = fileSearchMode ? '没有匹配的结果' : '目录为空';
  fileRenderGrid(items);
  fileRenderFoot(all, pages);
}

function fileRenderGrid(items) {
  const grid = $('#file-grid');
  grid.innerHTML = items.map(e => {
    const isDir = e.kind === 'dir';
    const icon = isDir ? 'i-folder' : e.kind === 'link' ? 'i-link' : 'i-file';
    const cls = isDir ? 'dir' : e.kind === 'link' ? 'link' : 'file';
    return `<div class="file-tile${fileSel.has(e.path) ? ' sel' : ''}" data-fpath="${esc(e.path)}" title="${esc(e.name)}">
      <svg class="${cls}"><use href="#${icon}"/></svg>
      <span>${esc(e.name)}</span>
      <i>${isDir ? '目录' : fmtFileSize(e.size || 0)}</i>
    </div>`;
  }).join('');
}

function fileRenderFoot(all, pages) {
  const list = all || fileVisible();
  const dirs = list.filter(e => e.kind === 'dir').length;
  const files = list.filter(e => e.kind !== 'dir');
  const bytes = files.reduce((s, e) => s + (e.size || 0), 0);
  $('#file-stat').textContent = `共 ${dirs} 个目录，${files.length} 个文件`
    + (bytes ? '，文件大小 ' + fmtFileSize(bytes) : '');
  fileRenderPager(pages || Math.max(1, Math.ceil(list.length / filePageSize)));
  $('#file-total').textContent = `共 ${list.length} 条`;
}

function fileRenderPager(pages) {
  let html = '<button class="dock-pg" data-fpg="prev">‹</button>';
  let s = Math.max(1, filePage - 2);
  const e = Math.min(pages, s + 4);
  s = Math.max(1, Math.min(s, e - 4));
  for (let i = s; i <= e; i++) {
    html += `<button class="dock-pg${i === filePage ? ' active' : ''}" data-fpg="${i}">${i}</button>`;
  }
  html += '<button class="dock-pg" data-fpg="next">›</button>';
  $('#file-pager').innerHTML = html;
}

function fileLoadDisk(path) {
  const inv = T(true);
  if (!inv) return;
  inv('file_disk_info', { path }).then(v => {
    const a = (v || '').split(/\s+/);
    $('#file-disk').textContent = a.length >= 2 ? `已用 ${a[1]} / 共 ${a[0]}` : '';
  }).catch(() => { $('#file-disk').textContent = ''; });
}

function fileSyncChkAll() {
  const rows = [...document.querySelectorAll('#file-tbody input[data-fchk]')];
  $('#file-chk-all').checked = rows.length > 0 && rows.every(r => r.checked);
}

async function fileDelPaths(paths, names) {
  if (!paths.length) { await uiAlert('请先勾选要删除的文件或目录'); return; }
  const tip = names.slice(0, 12).join('\n') + (names.length > 12 ? `\n...（共 ${names.length} 项）` : '');
  if (!await uiConfirm(`确定删除以下 ${paths.length} 项吗？此操作不可恢复！\n\n${tip}`)) return;
  const inv = T();
  if (!inv) return;
  try {
    const msg = await inv('file_delete', { paths });
    fileSel.clear();
    await fileReload();
    await uiAlert(msg);
  } catch (e) { await uiAlert('删除失败：' + e); }
}

async function fileRename(path, oldName) {
  const n = await uiPrompt(`将「${oldName}」重命名为：`, oldName);
  if (n == null || !n.trim() || n.trim() === oldName) return;
  try {
    await T()('file_rename', { path, newName: n.trim() });
    await fileReload();
  } catch (e) { await uiAlert('重命名失败：' + e); }
}

async function fileCreate(kind) {
  const label = kind === 'dir' ? '目录' : '文件';
  const n = await uiPrompt(`请输入新建${label}名称：`, '');
  if (n == null || !n.trim()) return;
  const inv = T();
  if (!inv) return;
  try {
    await inv(kind === 'dir' ? 'file_mkdir' : 'file_newfile', { dir: fileTabs[fileTabIdx].path, name: n.trim() });
    await fileReload();
  } catch (e) { await uiAlert(`创建${label}失败：` + e); }
}

function saveB64File(b64, name) {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  const url = URL.createObjectURL(new Blob([bytes]));
  const a = document.createElement('a');
  a.href = url;
  a.download = name || 'download';
  a.click();
  URL.revokeObjectURL(url);
}

async function fileDownload(path) {
  const inv = T();
  if (!inv) return;
  try {
    saveB64File(await inv('file_download', { path }), path.split('/').pop() || 'download');
  } catch (e) { await uiAlert('下载失败：' + e); }
}

/// 下载若干项：单个普通文件直接下载，其余（目录/多项）打包成 tar.gz
async function fileDownloadPaths(paths) {
  const inv = T();
  if (!inv || !paths.length) return;
  try {
    if (paths.length === 1) {
      const ent = fileEntries.find(e => e.path === paths[0]);
      if (!ent || ent.kind !== 'dir') { await fileDownload(paths[0]); return; }
    }
    const res = await inv('file_download_archive', { paths });
    saveB64File(res.data, res.name);
  } catch (e) { await uiAlert('下载失败：' + e); }
}

async function fileEdit(path) {
  const inv = T();
  if (!inv) return;
  try {
    const txt = await inv('file_read_text', { path });
    fileEditPath = path;
    $('#fs-edit-title').textContent = '编辑文件 · ' + path;
    $('#fs-edit-text').value = txt;
    $('#fs-edit-hint').textContent = `${txt.length} 字符（Ctrl+S 保存）`;
    $('#fs-edit-modal').hidden = false;
  } catch (e) { await uiAlert('打开文件失败：' + e); }
}

async function fileEditSave() {
  if (!fileEditPath) return;
  const inv = T();
  if (!inv) return;
  try {
    await inv('file_write_text', { path: fileEditPath, contentB64: b64Utf8($('#fs-edit-text').value) });
    $('#fs-edit-modal').hidden = true;
    await uiAlert('已保存');
    fileReload();
  } catch (e) { await uiAlert('保存失败：' + e); }
}

function fileReadAsB64(file) {
  return new Promise((res, rej) => {
    const r = new FileReader();
    r.onload = () => { const s = String(r.result); res(s.slice(s.indexOf(',') + 1)); };
    r.onerror = () => rej('读取本地文件失败');
    r.readAsDataURL(file);
  });
}

async function fileUploadFiles(files, withPath) {
  const inv = T();
  if (!inv || !files.length) return;
  const dir = fileTabs[fileTabIdx].path;
  let ok = 0;
  const errs = [];
  for (const f of files) {
    try {
      if (f.size > 10 * 1024 * 1024) { errs.push(`${f.name}：超过 10MB`); continue; }
      const rel = withPath && f.webkitRelativePath ? f.webkitRelativePath : f.name;
      await inv('file_upload', { dir, rel, contentB64: await fileReadAsB64(f) });
      ok++;
    } catch (e) { errs.push(`${f.webkitRelativePath || f.name}：${e}`); }
  }
  await fileReload();
  await uiAlert(`上传完成：成功 ${ok} 个${errs.length ? '\n失败：\n' + errs.join('\n') : ''}`);
}

async function fileSearch() {
  const q = $('#file-search').value.trim();
  if (!q) { await fileReload(); return; }
  if (!$('#file-search-sub').checked) {
    filePage = 1;
    fileRenderList();
    return;
  }
  const inv = T();
  if (!inv) return;
  try {
    fileEntries = await inv('file_search', { path: fileTabs[fileTabIdx].path, query: q });
    fileSearchMode = true;
    fileSel.clear();
    filePage = 1;
    $('#file-search-clear').hidden = false;
    fileRenderList();
  } catch (e) { await uiAlert('搜索失败：' + e); }
}

async function fileCalc(path, btn) {
  const inv = T();
  if (!inv) return;
  const old = btn.textContent;
  btn.textContent = '…';
  btn.disabled = true;
  try {
    const v = await inv('file_dir_size', { path });
    btn.replaceWith(document.createTextNode(v));
  } catch (e) {
    btn.textContent = old;
    btn.disabled = false;
    await uiAlert('计算失败：' + e);
  }
}

async function fileTransfer(cut) {
  if (!fileSel.size) { await uiAlert('请先勾选要操作的文件或目录'); return; }
  const dest = await uiPrompt(`将选中的 ${fileSel.size} 项${cut ? '移动' : '复制'}到目录（绝对路径）：`, fileTabs[fileTabIdx].path);
  if (dest == null) return;
  if (!dest.trim().startsWith('/')) { await uiAlert('请输入以 / 开头的绝对路径'); return; }
  const inv = T();
  if (!inv) return;
  const items = [...fileSel];
  let ok = 0;
  const errs = [];
  for (const p of items) {
    try { await inv('file_transfer', { path: p, destDir: dest.trim(), cut }); ok++; }
    catch (e) { errs.push(`${p.split('/').pop()}：${e}`); }
  }
  fileSel.clear();
  await fileReload();
  await uiAlert(`完成：成功 ${ok} 项${errs.length ? '\n失败：\n' + errs.join('\n') : ''}`);
}

async function fileChmodDlg() {
  const items = [...fileSel];
  if (items.length !== 1) { await uiAlert('请勾选 1 个文件或目录后再修改权限'); return; }
  const path = items[0];
  const ent = fileEntries.find(e => e.path === path);
  const old = ent ? ent.mode : '644';
  const m = await uiPrompt(`修改「${fileLabel(path)}」的权限（八进制）：`, old);
  if (m == null || !m.trim()) return;
  try {
    await T()('file_chmod', { path, mode: m.trim() });
    await fileReload();
  } catch (e) { await uiAlert('修改权限失败：' + e); }
}

async function fileSumDir() {
  const inv = T();
  if (!inv) return;
  try {
    const v = await inv('file_dir_size', { path: fileTabs[fileTabIdx].path });
    await uiAlert(`当前目录占用：${v}`);
  } catch (e) { await uiAlert('计算失败：' + e); }
}

function fileCloseMenus() {
  $('#file-new-menu').hidden = true;
  $('#file-more-menu').hidden = true;
  $('#file-up-menu').hidden = true;
}

function bindFileEvents() {
  // 标签栏
  $('#file-tabs').addEventListener('click', (e) => {
    const x = e.target.closest('button[data-ftabx]');
    if (x) {
      const i = +x.dataset.ftabx;
      fileTabs.splice(i, 1);
      if (fileTabIdx >= fileTabs.length) fileTabIdx = fileTabs.length - 1;
      else if (i < fileTabIdx) fileTabIdx--;
      fileOpen(fileTabs[fileTabIdx].path, false);
      return;
    }
    if (e.target.closest('button[data-ftabadd]')) {
      fileTabs.push({ path: '/', hist: ['/'], hi: 0 });
      fileTabIdx = fileTabs.length - 1;
      fileOpen('/', false);
      return;
    }
    const t = e.target.closest('div[data-ftab]');
    if (t && +t.dataset.ftab !== fileTabIdx) {
      fileTabIdx = +t.dataset.ftab;
      fileOpen(fileTabs[fileTabIdx].path, false);
    }
  });
  // 面包屑
  $('#file-crumb').addEventListener('click', (e) => {
    const s = e.target.closest('[data-fpath]');
    if (s) fileOpen(s.dataset.fpath, true);
  });
  $('#file-back').addEventListener('click', () => {
    const t = fileTabs[fileTabIdx];
    if (t.hi <= 0) return;
    t.hi--;
    fileOpen(t.hist[t.hi], false);
  });
  $('#file-refresh').addEventListener('click', () => fileReload());

  // 新建 / 更多 菜单
  $('#file-new').addEventListener('click', (e) => {
    e.stopPropagation();
    const show = $('#file-new-menu').hidden;
    fileCloseMenus();
    $('#file-new-menu').hidden = !show;
  });
  $('#file-new-menu').addEventListener('click', (e) => {
    const d = e.target.closest('[data-file-new]');
    if (!d) return;
    fileCloseMenus();
    fileCreate(d.dataset.fileNew);
  });
  $('#file-more').addEventListener('click', (e) => {
    e.stopPropagation();
    const show = $('#file-more-menu').hidden;
    fileCloseMenus();
    $('#file-more-menu').hidden = !show;
  });
  $('#file-more-menu').addEventListener('click', (e) => {
    const d = e.target.closest('[data-file-more]');
    if (!d) return;
    fileCloseMenus();
    const op = d.dataset.fileMore;
    if (op === 'copy') fileTransfer(false);
    else if (op === 'move') fileTransfer(true);
    else if (op === 'chmod') fileChmodDlg();
    else if (op === 'sum') fileSumDir();
  });
  document.addEventListener('click', fileCloseMenus);

  // 上传（文件 / 目录，目录会保留子目录结构）
  $('#file-upload').addEventListener('click', (e) => {
    e.stopPropagation();
    const show = $('#file-up-menu').hidden;
    fileCloseMenus();
    $('#file-up-menu').hidden = !show;
  });
  $('#file-up-menu').addEventListener('click', (e) => {
    const d = e.target.closest('[data-file-up]');
    if (!d) return;
    fileCloseMenus();
    $(d.dataset.fileUp === 'dir' ? '#file-up-dir-input' : '#file-up-input').click();
  });
  $('#file-up-input').addEventListener('change', async (e) => {
    const files = [...e.target.files];
    e.target.value = '';
    await fileUploadFiles(files, false);
  });
  $('#file-up-dir-input').addEventListener('change', async (e) => {
    const files = [...e.target.files];
    e.target.value = '';
    await fileUploadFiles(files, true);
  });

  // 下载（选中项：目录或多项自动打包 tar.gz）
  $('#file-download').addEventListener('click', async () => {
    const sel = [...fileSel];
    if (!sel.length) {
      const cur = fileTabs[fileTabIdx].path;
      if (!await uiConfirm(`未勾选项目，是否打包下载当前目录「${fileLabel(cur)}」？`)) return;
      fileDownloadPaths([cur]);
      return;
    }
    fileDownloadPaths(sel);
  });

  // 删除选中
  $('#file-del').addEventListener('click', () => {
    const items = [...fileSel];
    fileDelPaths(items, items.map(p => p.split('/').pop()));
  });

  // 搜索
  $('#file-search-btn').addEventListener('click', fileSearch);
  $('#file-search-clear').addEventListener('click', () => fileReload());
  $('#file-search').addEventListener('keydown', (e) => { if (e.key === 'Enter') fileSearch(); });
  $('#file-search').addEventListener('input', () => {
    if (fileSearchMode) return;
    filePage = 1;
    fileRenderList();
  });

  // 全选
  $('#file-chk-all').addEventListener('change', () => {
    const on = $('#file-chk-all').checked;
    document.querySelectorAll('#file-tbody input[data-fchk]').forEach(r => {
      r.checked = on;
      const p = r.dataset.fchk;
      if (on) fileSel.add(p); else fileSel.delete(p);
      const tr = r.closest('tr');
      if (tr) tr.classList.toggle('sel', on);
    });
  });

  // 表格操作委托
  $('#file-tbody').addEventListener('click', (e) => {
    const calc = e.target.closest('button[data-fcalc]');
    if (calc) { e.stopPropagation(); fileCalc(calc.dataset.fcalc, calc); return; }
    const dl = e.target.closest('button[data-fdl]');
    if (dl) { e.stopPropagation(); fileDownload(dl.dataset.fdl); return; }
    const dla = e.target.closest('button[data-fdla]');
    if (dla) { e.stopPropagation(); fileDownloadPaths([dla.dataset.fdla]); return; }
    const ed = e.target.closest('button[data-fed]');
    if (ed) { e.stopPropagation(); fileEdit(ed.dataset.fed); return; }
    const ren = e.target.closest('button[data-fren]');
    if (ren) { e.stopPropagation(); fileRename(ren.dataset.fren, ren.dataset.fname); return; }
    const del = e.target.closest('button[data-fdel]');
    if (del) {
      e.stopPropagation();
      fileDelPaths([del.dataset.fdel], [del.dataset.fdel.split('/').pop()]);
      return;
    }
    const op = e.target.closest('[data-fopen]');
    if (op) {
      e.stopPropagation();
      const p = op.dataset.fopen;
      const ent = fileEntries.find(x => x.path === p);
      if (ent && ent.kind === 'dir') fileOpen(p, true);
      else fileEdit(p);
    }
  });
  $('#file-tbody').addEventListener('change', (e) => {
    const c = e.target.closest('input[data-fchk]');
    if (!c) return;
    const p = c.dataset.fchk;
    if (c.checked) fileSel.add(p); else fileSel.delete(p);
    const tr = c.closest('tr');
    if (tr) tr.classList.toggle('sel', c.checked);
    fileSyncChkAll();
  });

  // 网格视图
  $('#file-grid').addEventListener('click', (e) => {
    const t = e.target.closest('[data-fpath]');
    if (!t) return;
    const p = t.dataset.fpath;
    const ent = fileEntries.find(x => x.path === p);
    if (ent && ent.kind === 'dir') { fileOpen(p, true); return; }
    const on = !fileSel.has(p);
    if (on) fileSel.add(p); else fileSel.delete(p);
    t.classList.toggle('sel', on);
  });

  // 排序
  document.querySelectorAll('#file-table th[data-fsort]').forEach(th => {
    th.addEventListener('click', () => {
      const k = th.dataset.fsort;
      if (fileSortKey === k) fileSortDir = -fileSortDir;
      else { fileSortKey = k; fileSortDir = 1; }
      document.querySelectorAll('#file-table th[data-fsort]').forEach(x => x.classList.remove('sorted-asc', 'sorted-desc'));
      th.classList.add(fileSortDir > 0 ? 'sorted-asc' : 'sorted-desc');
      filePage = 1;
      fileRenderList();
    });
  });

  // 分页 / 每页条数
  $('#file-pager').addEventListener('click', (e) => {
    const b = e.target.closest('.dock-pg');
    if (!b) return;
    const pages = Math.max(1, Math.ceil(fileVisible().length / filePageSize));
    const v = b.dataset.fpg;
    if (v === 'prev') filePage = Math.max(1, filePage - 1);
    else if (v === 'next') filePage = Math.min(pages, filePage + 1);
    else filePage = Math.max(1, Math.min(pages, +v));
    fileRenderList();
  });
  $('#file-page-size').addEventListener('change', () => {
    filePageSize = +$('#file-page-size').value;
    filePage = 1;
    fileRenderList();
  });

  // 视图切换
  $('#file-view-list').addEventListener('click', () => { fileView = 'list'; fileRenderAll(); });
  $('#file-view-grid').addEventListener('click', () => { fileView = 'grid'; fileRenderAll(); });

  // 编辑弹窗
  $('#fs-edit-save').addEventListener('click', fileEditSave);
  $('#fs-edit-text').addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key === 's') { e.preventDefault(); fileEditSave(); }
  });
}

// ================================================================ 日志中心
let logTab = 'web';
let logSites = [];
let logWebText = '', logSshText = '', logSysText = '';

function loadLogPage() {
  if (logTab === 'web') logLoadSites();
  else if (logTab === 'ssh') logLoadSsh();
  else logLoadSys();
}

function logSwitchTab(t) {
  logTab = t;
  document.querySelectorAll('#log-subnav button').forEach(b => b.classList.toggle('active', b.dataset.logtab === t));
  $('#log-web-card').hidden = t !== 'web';
  $('#log-ssh-card').hidden = t !== 'ssh';
  $('#log-sys-card').hidden = t !== 'sys';
  loadLogPage();
}

async function logLoadSites() {
  const inv = T();
  if (!inv) return;
  $('#log-web-text').textContent = '加载中...';
  try {
    logSites = await inv('web_log_sites');
    const sel = $('#log-site');
    if (!logSites.length) {
      sel.innerHTML = '<option value="">（暂无网站日志）</option>';
      $('#log-web-text').textContent = '未找到网站日志文件（/Lpanel/log/*.log 或 nginx logs/*.log）';
      $('#log-path').textContent = '';
      $('#log-web-stat').textContent = '';
      return;
    }
    const cur = sel.value;
    sel.innerHTML = logSites.map(s => `<option value="${esc(s.site)}">${esc(s.site)}</option>`).join('');
    if (cur && logSites.some(s => s.site === cur)) sel.value = cur;
    logLoadWeb();
  } catch (e) {
    $('#log-web-text').textContent = '读取网站日志列表失败：' + e;
  }
}

function logCurrentPath() {
  const site = $('#log-site').value;
  const kind = $('#log-kind').value;
  const s = logSites.find(x => x.site === site);
  if (!s) return null;
  return {
    path: kind === 'access' ? s.access : s.error,
    size: kind === 'access' ? s.accessSize : s.errorSize,
  };
}

async function logLoadWeb() {
  const inv = T();
  if (!inv) return;
  const cur = logCurrentPath();
  if (!cur || !cur.path) {
    $('#log-web-text').textContent = '该站点暂无此类日志文件';
    $('#log-path').textContent = '';
    $('#log-web-stat').textContent = '';
    return;
  }
  $('#log-path').textContent = `${cur.path}（${fmtFileSize(cur.size || 0)}）`;
  $('#log-web-text').textContent = '加载中...';
  try {
    logWebText = await inv('web_log_get', {
      path: cur.path,
      from: $('#log-from').value,
      to: $('#log-to').value,
      keyword: $('#log-kw').value,
      lines: +$('#log-lines').value,
    });
    const rows = logWebText.trim() ? logWebText.trim().split('\n') : [];
    $('#log-web-text').textContent = rows.length ? logWebText : '没有匹配的日志内容';
    $('#log-web-text').scrollTop = $('#log-web-text').scrollHeight;
    $('#log-web-stat').textContent = `显示 ${rows.length} 行`;
  } catch (e) {
    $('#log-web-text').textContent = '读取失败：' + e;
  }
}

let logSshRaw = [];

async function logLoadSsh() {
  const inv = T();
  if (!inv) return;
  $('#log-ssh-text').textContent = '加载中...';
  try {
    logSshRaw = await inv('ssh_logs_get');
    logRenderSsh();
  } catch (e) {
    $('#log-ssh-text').textContent = '读取失败：' + e;
  }
}

function logRenderSsh() {
  const res = $('#log-ssh-result').value;
  const kw = $('#log-ssh-kw').value.trim().toLowerCase();
  let rows = logSshRaw.slice().reverse();
  if (res === 'ok') rows = rows.filter(r => r.ok);
  else if (res === 'fail') rows = rows.filter(r => !r.ok);
  if (kw) rows = rows.filter(r => `${r.user} ${r.ip} ${r.method} ${r.time}`.toLowerCase().includes(kw));
  logSshText = rows.map(r =>
    `${r.time}  ${r.ok ? '成功' : '失败'}  ${(r.user || '-')}@${(r.ip || '-')}  方式:${(r.method || '-')}`
  ).join('\n');
  $('#log-ssh-text').textContent = logSshText || '暂无登录记录';
  $('#log-ssh-stat').textContent = `共 ${rows.length} 条（最近 7 天）`;
}

async function logLoadSys() {
  const inv = T();
  if (!inv) return;
  const src = $('#log-src').value;
  $('#log-sys-date-wrap').hidden = src !== 'sys';
  $('#log-sys-text').textContent = '加载中...';
  try {
    if (src === 'op') {
      logSysText = await inv('op_log_get', { keyword: $('#log-sys-kw').value, lines: 1000 });
      $('#log-sys-stat').textContent = '面板操作审计（增删改类操作自动记录）';
    } else {
      logSysText = await inv('sys_log_get', {
        from: $('#log-sys-from').value,
        to: $('#log-sys-to').value,
        keyword: $('#log-sys-kw').value,
        lines: 1000,
      });
      $('#log-sys-stat').textContent = '系统 journalctl 日志';
    }
    $('#log-sys-text').textContent = logSysText.trim() || '暂无日志';
    $('#log-sys-text').scrollTop = $('#log-sys-text').scrollHeight;
  } catch (e) {
    $('#log-sys-text').textContent = '读取失败：' + e;
  }
}

function logExport(text, name) {
  const blob = new Blob([text || ''], { type: 'text/plain;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url; a.download = name; a.click();
  URL.revokeObjectURL(url);
}

function bindLogEvents() {
  $('#log-subnav').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-logtab]');
    if (b) logSwitchTab(b.dataset.logtab);
  });
  // 网站日志
  $('#log-site').addEventListener('change', logLoadWeb);
  $('#log-kind').addEventListener('change', logLoadWeb);
  $('#log-lines').addEventListener('change', logLoadWeb);
  $('#log-search').addEventListener('click', logLoadWeb);
  $('#log-kw').addEventListener('keydown', (e) => { if (e.key === 'Enter') logLoadWeb(); });
  $('#log-web-refresh').addEventListener('click', logLoadSites);
  $('#log-web-export').addEventListener('click', () => {
    const site = $('#log-site').value || 'web';
    logExport(logWebText, `${site}.${$('#log-kind').value}.log`);
  });
  $('#log-web-clear').addEventListener('click', async () => {
    const cur = logCurrentPath();
    if (!cur || !cur.path) { await uiAlert('没有可清空的日志文件'); return; }
    if (!await uiConfirm(`确定清空日志吗？\n\n${cur.path}\n\n清空后不可恢复！`)) return;
    try {
      await T()('web_log_clear', { path: cur.path });
      await uiAlert('日志已清空');
      logLoadSites();
    } catch (e) { await uiAlert('清空失败：' + e); }
  });

  // SSH 登录日志
  $('#log-ssh-refresh').addEventListener('click', logLoadSsh);
  $('#log-ssh-result').addEventListener('change', logRenderSsh);
  $('#log-ssh-kw').addEventListener('keydown', (e) => { if (e.key === 'Enter') logRenderSsh(); });
  $('#log-ssh-kw').addEventListener('input', logRenderSsh);
  $('#log-ssh-export').addEventListener('click', () => logExport(logSshText, 'ssh_login.log'));

  // 系统操作日志
  $('#log-src').addEventListener('change', logLoadSys);
  $('#log-sys-search').addEventListener('click', logLoadSys);
  $('#log-sys-kw').addEventListener('keydown', (e) => { if (e.key === 'Enter') logLoadSys(); });
  $('#log-sys-export').addEventListener('click', () => {
    logExport(logSysText, $('#log-src').value === 'op' ? 'panel_ops.log' : 'system.log');
  });
}

// ================================================================ 终端（xterm + SSH PTY，复用当前登录）
let termTabs = [];   // { id, label, term, fit, el, ro, closed }
let termIdx = 0;
let termEventsBound = false;

const rawInvoke = () => window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
const b64Bytes = (u8) => {
  let bin = '';
  for (let i = 0; i < u8.length; i += 0x8000) {
    bin += String.fromCharCode.apply(null, u8.subarray(i, i + 0x8000));
  }
  return btoa(bin);
};

function termBindTermEvents() {
  if (termEventsBound || !window.__TAURI__ || !window.__TAURI__.event) return;
  termEventsBound = true;
  window.__TAURI__.event.listen('term-data', (e) => {
    const p = e.payload || {};
    const t = termTabs.find(x => x.id === p.id);
    if (!t || t.closed) return;
    const bin = atob(p.data || '');
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    t.term.write(bytes);
  });
  window.__TAURI__.event.listen('term-close', (e) => {
    const t = termTabs.find(x => x.id === ((e.payload || {}).id));
    if (!t) return;
    t.closed = true;
    t.term.writeln('\r\n\x1b[33m[会话已结束，可关闭此标签]\x1b[0m');
  });
}

function loadTermPage() {
  termBindTermEvents();
  if (!window.Terminal) {
    $('#term-empty').hidden = false;
    $('#term-empty').textContent = '终端组件未加载（需要桌面应用环境）';
    return;
  }
  if (!termTabs.length) termCreate();
  else termFocus(termIdx);
  termRenderTabs();
}

function termRenderTabs() {
  const wrap = $('#term-tabs');
  wrap.innerHTML = termTabs.map((t, i) => `
    <div class="term-tab${i === termIdx ? ' active' : ''}" data-ttab="${i}">
      <span>${esc(t.label)}</span>
      <button class="term-tab-x" data-ttabx="${i}">×</button>
    </div>`).join('') + '<button class="term-tab-add" data-ttabadd="1">＋</button>';
}

function termFocus(i) {
  if (!termTabs.length) return;
  termIdx = Math.max(0, Math.min(i, termTabs.length - 1));
  termTabs.forEach((t, k) => { t.el.hidden = k !== termIdx; });
  const t = termTabs[termIdx];
  termRenderTabs();
  if (!t) return;
  requestAnimationFrame(() => {
    try { t.fit.fit(); } catch (_) {}
    t.term.focus();
    const inv = rawInvoke();
    if (inv) inv('term_resize', { id: t.id, cols: t.term.cols, rows: t.term.rows }).catch(() => {});
  });
}

function termCreate() {
  const inv = rawInvoke();
  if (!inv) {
    $('#term-empty').hidden = false;
    $('#term-empty').textContent = '需要桌面应用环境才能打开终端';
    return;
  }
  const s = currentServer();
  const label = s ? `${displayName(s)}` : '本地服务器';
  const id = 'term_' + Date.now().toString(36) + Math.random().toString(36).slice(2, 5);

  const pane = el('div', 'term-pane');
  $('#term-body').appendChild(pane);
  $('#term-empty').hidden = true;

  const term = new window.Terminal({
    cursorBlink: true,
    fontSize: 13,
    fontFamily: 'Consolas, "Courier New", monospace',
    scrollback: 8000,
    theme: { background: '#000000', foreground: '#e6e6e6', cursor: '#ffffff', selectionBackground: '#3a3f45' },
  });
  const fit = new window.FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(pane);

  const tab = { id, label, term, fit, el: pane, ro: null, closed: false };
  termTabs.push(tab);
  termIdx = termTabs.length - 1;
  termRenderTabs();
  termTabs.forEach((t, k) => { t.el.hidden = k !== termIdx; });

  requestAnimationFrame(() => {
    try { fit.fit(); } catch (_) {}
    term.focus();
    T()('term_open', { id, cols: term.cols || 80, rows: term.rows || 24 }).catch((e) => {
      tab.closed = true;
      term.writeln('\r\n\x1b[31m打开终端失败：' + e + '\x1b[0m');
    });
  });

  // 键盘输入（静默发送，不触发全局遮罩）
  term.onData((d) => {
    if (tab.closed) return;
    rawInvoke()('term_write', { id, data: b64Utf8(d) }).catch(() => {});
  });

  // 尺寸变化
  if (window.ResizeObserver) {
    tab.ro = new ResizeObserver(() => {
      if (tab.closed || termTabs[termIdx] !== tab) return;
      try { fit.fit(); } catch (_) {}
      rawInvoke()('term_resize', { id, cols: term.cols, rows: term.rows }).catch(() => {});
    });
    tab.ro.observe(pane);
  }
}

async function termCloseTab(i) {
  const t = termTabs[i];
  if (!t) return;
  if (!await uiConfirm(`关闭终端「${t.label}」？正在运行的命令会被终止。`)) return;
  t.closed = true;
  if (t.ro) { try { t.ro.disconnect(); } catch (_) {} }
  const inv = rawInvoke();
  if (inv) inv('term_close', { id: t.id }).catch(() => {});
  try { t.term.dispose(); } catch (_) {}
  t.el.remove();
  termTabs.splice(i, 1);
  if (!termTabs.length) {
    $('#term-empty').hidden = false;
    $('#term-empty').textContent = '点击下方「新建终端」开始，直接复用当前 SSH 登录账户';
    termRenderTabs();
    return;
  }
  termFocus(Math.min(i, termTabs.length - 1));
}

function bindTermEvents() {
  $('#term-new').addEventListener('click', () => {
    if (document.querySelector('#page-terminal').hidden) document.querySelector('#nav-menu .nav-item[data-key="terminal"]')?.click();
    termCreate();
  });
  $('#term-tabs').addEventListener('click', (e) => {
    const x = e.target.closest('button[data-ttabx]');
    if (x) { termCloseTab(+x.dataset.ttabx); return; }
    if (e.target.closest('button[data-ttabadd]')) { termCreate(); return; }
    const t = e.target.closest('div[data-ttab]');
    if (t) termFocus(+t.dataset.ttab);
  });
  window.addEventListener('resize', () => {
    const t = termTabs[termIdx];
    if (!t || t.closed || document.querySelector('#page-terminal').hidden) return;
    try { t.fit.fit(); } catch (_) {}
  });
}

// ================================================================ 软件源管理
const REPO_MIRRORS = [
  { id: 'tuna', name: '清华大学 TUNA', url: 'mirrors.tuna.tsinghua.edu.cn' },
  { id: 'aliyun', name: '阿里云', url: 'mirrors.aliyun.com' },
  { id: 'ustc', name: '中科大 USTC', url: 'mirrors.ustc.edu.cn' },
  { id: 'tencent', name: '腾讯云', url: 'mirrors.cloud.tencent.com' },
  { id: 'huawei', name: '华为云', url: 'repo.huaweicloud.com' },
  { id: '163', name: '网易 163', url: 'mirrors.163.com', aptOnly: true },
];
let repoInfoData = null;
let repoSel = 'tuna';

function loadRepo() {
  const inv = T();
  if (!inv) return;
  $('#repo-info').textContent = '加载中...';
  inv('repo_info').then(info => {
    repoInfoData = info;
    repoRender();
  }).catch(e => {
    $('#repo-info').innerHTML = `<span class="repo-err">读取软件源信息失败：${esc(String(e))}</span>`;
    $('#repo-mirrors').innerHTML = '';
  });
}

function repoRender() {
  const info = repoInfoData;
  if (!info) return;
  const famName = info.family === 'apt' ? 'apt（Debian 系）' : info.family === 'yum' ? 'yum/dnf（RHEL 系）' : '未知';
  const files = (info.files || []).map(f => esc(f)).join('、') || '--';
  $('#repo-info').innerHTML = [
    `<span>系统：<b>${esc(info.distroName || info.distro || '--')}</b></span>`,
    `<span>架构：<b>${esc(info.arch || '--')}</b></span>`,
    `<span>包管理：<b>${famName}</b></span>`,
    info.codename ? `<span>版本代号：<b>${esc(info.codename)}</b></span>` : '',
    `<span>当前源：<b class="dock-mono">${esc(info.mirrorHost || '默认/未识别')}</b></span>`,
    `<span>备份：<b>${info.backup ? esc(info.backup) : '未备份'}</b></span>`,
    `<span>配置文件：<span class="dock-mono">${files}</span></span>`,
    info.supported ? '' : `<span class="repo-err">${esc(info.msg || '不支持自动换源')}</span>`,
  ].filter(Boolean).join('');

  const grid = $('#repo-mirrors');
  grid.innerHTML = REPO_MIRRORS.map(m => {
    const aptOnly = m.aptOnly && info.family !== 'apt';
    const cur = info.mirrorHost && info.mirrorHost.includes(m.url.split('/')[0]);
    return `<div class="repo-mirror${repoSel === m.id ? ' sel' : ''}${aptOnly || !info.supported ? ' dis' : ''}" data-rmirror="${m.id}">
      <b>${esc(m.name)}${cur ? '<span class="repo-cur">当前源</span>' : ''}</b>
      <span>${esc(m.url)}</span>
    </div>`;
  }).join('');
}

async function repoApply() {
  const inv = T();
  if (!inv) return;
  if (!repoInfoData || !repoInfoData.supported) { await uiAlert('当前系统不支持自动换源'); return; }
  const m = REPO_MIRRORS.find(x => x.id === repoSel);
  if (!m) return;
  if (m.aptOnly && repoInfoData.family !== 'apt') { await uiAlert('该镜像仅支持 Debian/Ubuntu 系'); return; }
  if (!await uiConfirm(`确定把软件源切换为「${m.name}」吗？\n\n将保留原有配置结构（含第三方仓库），仅替换镜像域名；原配置会自动备份，可随时点「恢复系统默认源」还原。`)) return;
  try {
    const msg = await inv('repo_apply', { mirror: repoSel });
    await loadRepo();
    await uiAlert(msg);
  } catch (e) { await uiAlert('切换失败：' + e); }
}

async function repoRestore() {
  const inv = T();
  if (!inv) return;
  if (!repoInfoData || !repoInfoData.backup) { await uiAlert('还没有备份记录，无法恢复'); return; }
  if (!await uiConfirm(`确定恢复系统默认软件源吗？\n\n将还原到备份（${repoInfoData.backup}）时的配置。`)) return;
  try {
    const msg = await inv('repo_restore');
    await loadRepo();
    await uiAlert(msg);
  } catch (e) { await uiAlert('恢复失败：' + e); }
}

async function repoUpdateCache() {
  const inv = T();
  if (!inv) return;
  if (!await uiConfirm('刷新软件源缓存？\n\n将执行 apt-get update 或 dnf/yum makecache，可能需要几十秒到几分钟。')) return;
  const out = $('#repo-out');
  out.hidden = false;
  out.textContent = '正在刷新缓存，请耐心等待...';
  try {
    const text = await inv('repo_update_cache');
    out.textContent = text || '刷新完成（无输出）';
    $('#repo-stat').textContent = '缓存刷新完成 ' + new Date().toLocaleTimeString();
  } catch (e) {
    out.textContent = '刷新失败：' + e;
    $('#repo-stat').textContent = '';
  }
}

// ================================================================ 计划任务 / 脚本库
let taskTab = 'task';
let taskItems = [], scriptItems = [];
let taskPage = 1, taskPageSize = 20, scriptPage = 1, scriptPageSize = 20;
let taskSel = new Set();
let scriptSel = new Set();
let taskEditId = '';
let taskEditCreated = '';
let scriptEditId = '';
let scriptEditCreated = '';
let scriptCat = '全部';
let jobLogKind = 'task', jobLogId = '', jobLogPage = 1, jobLogItems = [];

const SCRIPT_CATS = ['服务管理', '进程监控', '告警通知', '负载监控', '网站监控', '其它', '自定义'];

function loadTaskPage() {
  if (taskTab === 'task') taskLoadTasks();
  else taskLoadScripts();
}

function taskSwitchTab(t) {
  taskTab = t;
  document.querySelectorAll('#task-subnav button').forEach(b => b.classList.toggle('active', b.dataset.tasktab === t));
  $('#task-list-card').hidden = t !== 'task';
  $('#script-list-card').hidden = t !== 'script';
  loadTaskPage();
}

function taskPagerHtml(container, page, pages, attr) {
  container.innerHTML = '';
  let html = `<button class="dock-pg" data-${attr}="prev">‹</button>`;
  let s = Math.max(1, page - 2);
  const e = Math.min(pages, s + 4);
  s = Math.max(1, Math.min(s, e - 4));
  for (let i = s; i <= e; i++) html += `<button class="dock-pg${i === page ? ' active' : ''}" data-${attr}="${i}">${i}</button>`;
  html += `<button class="dock-pg" data-${attr}="next">›</button>`;
  container.innerHTML = html;
}

async function taskLoadTasks() {
  const inv = T();
  if (!inv) return;
  try {
    taskItems = await inv('jobs_list', { kind: 'task' });
    // 分类筛选下拉
    const cats = [...new Set(taskItems.map(t => t.category || '默认分类'))];
    const cur = $('#task-cat-filter').value;
    $('#task-cat-filter').innerHTML = '<option value="">全部分类</option>' +
      cats.map(c => `<option value="${esc(c)}">${esc(c)}</option>`).join('');
    if (cur && cats.includes(cur)) $('#task-cat-filter').value = cur;
    taskRender();
  } catch (e) {
    $('#task-empty').hidden = false;
    await uiAlert('读取计划任务失败：' + e);
  }
}

function taskVisible() {
  const cat = $('#task-cat-filter').value;
  const kw = $('#task-search').value.trim().toLowerCase();
  return taskItems.filter(t => {
    if (cat && (t.category || '默认分类') !== cat) return false;
    if (kw && !(t.name || '').toLowerCase().includes(kw)) return false;
    return true;
  });
}

function taskRender() {
  const all = taskVisible();
  const pages = Math.max(1, Math.ceil(all.length / taskPageSize));
  if (taskPage > pages) taskPage = pages;
  const items = all.slice((taskPage - 1) * taskPageSize, taskPage * taskPageSize);
  $('#task-tbody').innerHTML = items.map(t => {
    const ok = t.lastCode === '0';
    const hasRun = t.lastRun && t.lastRun !== '--';
    return `<tr data-tid="${esc(t.id)}">
      <td><input type="checkbox" data-tchk="${esc(t.id)}" ${taskSel.has(t.id) ? 'checked' : ''} /></td>
      <td><span class="task-name" data-tedit="${esc(t.id)}">${esc(t.name)}</span></td>
      <td class="task-cat">${esc(t.category || '默认分类')}</td>
      <td><span class="${t.enabled ? 'task-on' : 'task-off'}" data-ttoggle="${esc(t.id)}" style="cursor:pointer">${t.enabled ? '正常 ●' : '暂停 ○'}</span></td>
      <td>${esc(t.periodText || t.cron || '')}</td>
      <td class="dock-mono">${hasRun ? esc(t.lastRun) : '--'}</td>
      <td>${hasRun ? (ok ? '<span class="job-ok">成功</span>' : `<span class="job-fail">失败(${esc(t.lastCode)})</span>`) : '--'}</td>
      <td class="dock-ops">
        <button class="btn small" data-trun="${esc(t.id)}">执行</button>
        <button class="btn small" data-tedit="${esc(t.id)}">编辑</button>
        <button class="btn small" data-tlog="${esc(t.id)}">日志</button>
        <button class="btn small" data-tcopy="${esc(t.id)}">复制</button>
        <button class="btn small" data-tdel="${esc(t.id)}">删除</button>
      </td>
    </tr>`;
  }).join('');
  $('#task-empty').hidden = items.length > 0;
  $('#task-total').textContent = `共 ${all.length} 条`;
  taskPagerHtml($('#task-pager'), taskPage, pages, 'tpg');
  $('#task-chk-all').checked = items.length > 0 && items.every(t => taskSel.has(t.id));
}

async function taskLoadScripts() {
  const inv = T();
  if (!inv) return;
  try {
    scriptItems = await inv('jobs_list', { kind: 'script' });
    scriptRenderCats();
    scriptRender();
  } catch (e) { await uiAlert('读取脚本库失败：' + e); }
}

function scriptRenderCats() {
  const wrap = $('#script-cats');
  const cats = ['全部', ...SCRIPT_CATS];
  wrap.innerHTML = cats.map(c => `<button class="${c === scriptCat ? 'active' : ''}" data-scat="${esc(c)}">${esc(c)}</button>`).join('');
}

function scriptVisible() {
  const kw = $('#script-search').value.trim().toLowerCase();
  return scriptItems.filter(s => {
    if (scriptCat !== '全部' && (s.category || '') !== scriptCat) return false;
    if (kw && !(s.name || '').toLowerCase().includes(kw)) return false;
    return true;
  });
}

function scriptRender() {
  const all = scriptVisible();
  const pages = Math.max(1, Math.ceil(all.length / scriptPageSize));
  if (scriptPage > pages) scriptPage = pages;
  const items = all.slice((scriptPage - 1) * scriptPageSize, scriptPage * scriptPageSize);
  $('#script-tbody').innerHTML = items.map(s => `<tr data-sid="${esc(s.id)}">
    <td><span class="task-name" data-sedit="${esc(s.id)}">${esc(s.name)}</span></td>
    <td>${esc(s.scriptType)}</td>
    <td>${esc(s.rettype || 'string')}</td>
    <td class="task-cat">${esc(s.note || '')}</td>
    <td class="dock-mono">${esc(s.created || '--')}</td>
    <td class="dock-mono">${s.lastRun ? esc(s.lastRun) : '--'}</td>
    <td class="dock-ops">
      <button class="btn small" data-srun="${esc(s.id)}">执行</button>
      <button class="btn small" data-sedit="${esc(s.id)}">编辑</button>
      <button class="btn small" data-slog="${esc(s.id)}">日志</button>
      <button class="btn small" data-sdel="${esc(s.id)}">删除</button>
    </td>
  </tr>`).join('');
  $('#script-empty').hidden = items.length > 0;
  $('#script-total').textContent = `共 ${all.length} 条`;
  taskPagerHtml($('#script-pager'), scriptPage, pages, 'spg');
}

// ---- 周期 <-> cron
const WEEK_CN = ['一', '二', '三', '四', '五', '六', '日'];

function taskCronFromUi() {
  const mode = $('#task-period').value;
  const n = Math.max(1, Math.min(59, +$('#task-period-n').value || 1));
  const hh = Math.max(0, Math.min(23, +$('#task-hour').value || 0));
  const mm = Math.max(0, Math.min(59, +$('#task-min').value || 0));
  const pad = (x) => String(x).padStart(2, '0');
  if (mode === 'nmin') return { cron: `*/${n} * * * *`, text: `每隔 ${n} 分钟执行一次` };
  if (mode === 'nhour') return { cron: `${mm} */${n} * * *`, text: `每隔 ${n} 小时执行一次（第 ${mm} 分）` };
  if (mode === 'weekly') return { cron: `${mm} ${hh} * * ${n % 7}`, text: `每周${WEEK_CN[(n % 7 + 6) % 7]} ${pad(hh)}:${pad(mm)} 执行一次` };
  if (mode === 'monthly') return { cron: `${mm} ${hh} ${n} * *`, text: `每月 ${n} 日 ${pad(hh)}:${pad(mm)} 执行一次` };
  if (mode === 'nday') return { cron: `${mm} ${hh} */${n} * *`, text: `每隔 ${n} 天 ${pad(hh)}:${pad(mm)} 执行一次` };
  return { cron: `${mm} ${hh} * * *`, text: `每天 ${pad(hh)}:${pad(mm)} 执行一次` };
}

function taskUiFromCron(cron) {
  const f = (cron || '').split(/\s+/);
  if (f.length !== 5) return;
  const [mi, hh, dom, , dow] = f;
  if (/^\*\/\d+$/.test(mi)) { $('#task-period').value = 'nmin'; $('#task-period-n').value = mi.slice(2); }
  else if (/^\*\/\d+$/.test(hh)) { $('#task-period').value = 'nhour'; $('#task-period-n').value = hh.slice(2); $('#task-min').value = mi; }
  else if (dow !== '*') { $('#task-period').value = 'weekly'; $('#task-period-n').value = (Number(dow) % 7) || 7; $('#task-hour').value = hh; $('#task-min').value = mi; }
  else if (/^\*\/\d+$/.test(dom)) { $('#task-period').value = 'nday'; $('#task-period-n').value = dom.slice(2); $('#task-hour').value = hh; $('#task-min').value = mi; }
  else if (dom !== '*' && !isNaN(+dom)) { $('#task-period').value = 'monthly'; $('#task-period-n').value = dom; $('#task-hour').value = hh; $('#task-min').value = mi; }
  else { $('#task-period').value = 'daily'; $('#task-hour').value = hh; $('#task-min').value = mi; }
  taskUpdatePeriodHint();
}

function taskUpdatePeriodHint() {
  const mode = $('#task-period').value;
  const unit = { daily: '', nday: '天', weekly: '周（1-7）', monthly: '日', nhour: '小时', nmin: '分钟' }[mode];
  $('#task-period-unit').textContent = unit;
  $('#task-period-unit-wrap').hidden = !unit;
  $('#task-hour').hidden = mode === 'nmin';
  $('#task-min').hidden = mode === 'nmin';
  $('#task-period-text').textContent = taskCronFromUi().text;
}

async function taskOpenModal(item) {
  const inv = T();
  if (!inv) return;
  taskEditId = item ? item.id : '';
  taskEditCreated = item ? (item.created || '') : '';
  $('#task-modal-title').textContent = item ? '编辑计划任务' : '添加计划任务';
  $('#task-type').value = item ? item.scriptType : 'shell';
  $('#task-name').value = item ? item.name : '';
  $('#task-user').value = item ? (item.user || 'root') : 'root';
  $('#task-lock').checked = item ? !!item.lock : true;
  $('#task-hour').value = '1';
  $('#task-min').value = '30';
  $('#task-period-n').value = '1';
  $('#task-period').value = 'daily';
  $('#task-content').value = '';
  $('#task-modal').hidden = false;
  if (item) {
    taskUiFromCron(item.cron);
    try { $('#task-content').value = await inv('job_content', { id: item.id, kind: 'task' }); } catch (_) {}
  }
  taskUpdatePeriodHint();
}

async function taskSave() {
  const inv = T();
  if (!inv) return;
  const name = $('#task-name').value.trim();
  if (!name) { await uiAlert('请填写任务名称'); return; }
  const content = $('#task-content').value;
  if (!content.trim()) { await uiAlert('请填写脚本内容'); return; }
  const p = taskCronFromUi();
  const meta = {
    id: taskEditId, name, kind: 'task', category: '默认分类',
    scriptType: $('#task-type').value, user: $('#task-user').value.trim() || 'root',
    cron: p.cron, periodText: p.text, enabled: true, lock: $('#task-lock').checked,
    rettype: 'string', note: '', created: taskEditCreated,
  };
  try {
    await inv('job_save', { meta, content });
    $('#task-modal').hidden = true;
    await taskLoadTasks();
    await uiAlert('已保存');
  } catch (e) { await uiAlert('保存失败：' + e); }
}

async function scriptOpenModal(item) {
  const inv = T();
  if (!inv) return;
  scriptEditId = item ? item.id : '';
  scriptEditCreated = item ? (item.created || '') : '';
  $('#script-modal-title').textContent = item ? '编辑脚本' : '创建脚本';
  $('#script-name').value = item ? item.name : '';
  $('#script-type').value = item ? item.scriptType : 'shell';
  $('#script-rettype').value = item ? (item.rettype || 'string') : 'string';
  $('#script-note').value = item ? (item.note || '') : '';
  $('#script-content').value = item ? '' : '';
  $('#script-modal').hidden = false;
  if (item) {
    try { $('#script-content').value = await inv('job_content', { id: item.id, kind: 'script' }); } catch (_) {}
  }
}

async function scriptSave() {
  const inv = T();
  if (!inv) return;
  const name = $('#script-name').value.trim();
  if (!name) { await uiAlert('请填写脚本名称'); return; }
  const content = $('#script-content').value;
  if (!content.trim()) { await uiAlert('请填写脚本内容'); return; }
  const meta = {
    id: scriptEditId, name, kind: 'script', category: scriptCat === '全部' ? '其它' : scriptCat,
    scriptType: $('#script-type').value, user: 'root', cron: '', periodText: '',
    enabled: true, lock: true, rettype: $('#script-rettype').value.trim() || 'string',
    note: $('#script-note').value.trim(), created: scriptEditCreated,
  };
  try {
    await inv('job_save', { meta, content });
    $('#script-modal').hidden = true;
    await taskLoadScripts();
    await uiAlert('已保存');
  } catch (e) { await uiAlert('保存失败：' + e); }
}

async function jobRunNow(id, kind) {
  const inv = T();
  if (!inv) return;
  try {
    await inv('job_run', { id, kind });
    if (kind === 'task') await taskLoadTasks(); else await taskLoadScripts();
    jobOpenLogs(id, kind);
  } catch (e) { await uiAlert('执行失败：' + e); }
}

async function jobOpenLogs(id, kind) {
  const inv = T();
  if (!inv) return;
  jobLogKind = kind; jobLogId = id; jobLogPage = 1;
  $('#job-log-modal').hidden = false;
  $('#job-log-title').textContent = `执行日志${kind === 'script' ? '（脚本）' : ''}`;
  try {
    jobLogItems = await inv('job_logs', { id, kind });
    jobRenderLogs();
  } catch (e) { await uiAlert('读取日志失败：' + e); }
}

function jobRenderLogs() {
  const per = 10;
  const pages = Math.max(1, Math.ceil(jobLogItems.length / per));
  if (jobLogPage > pages) jobLogPage = pages;
  const items = jobLogItems.slice((jobLogPage - 1) * per, jobLogPage * per);
  $('#job-log-tbody').innerHTML = items.map(l => {
    const ok = l.code === '0';
    const out = (l.output || '').trim();
    return `<tr>
      <td class="dock-mono">${esc(l.time)}</td>
      <td>${esc(l.dur)}</td>
      <td>${ok ? '<span class="job-ok">成功</span>' : `<span class="job-fail">失败(${esc(l.code)})</span>`}</td>
      <td><pre class="job-log-out">${esc(out || '（无输出）')}</pre></td>
    </tr>`;
  }).join('');
  $('#job-log-empty').hidden = items.length > 0;
  taskPagerHtml($('#job-log-pager'), jobLogPage, pages, 'jlp');
}

async function jobToggleTask(id, enable) {
  try {
    await T()('job_toggle', { id, kind: 'task', enable });
    await taskLoadTasks();
  } catch (e) { await uiAlert('操作失败：' + e); }
}

async function jobDelete(id, kind, name) {
  if (!await uiConfirm(`确定删除「${name}」吗？相关日志和定时任务会一起删除，不可恢复。`)) return;
  try {
    await T()('job_delete', { id, kind });
    if (kind === 'task') await taskLoadTasks(); else await taskLoadScripts();
  } catch (e) { await uiAlert('删除失败：' + e); }
}

async function jobDuplicate(id) {
  const inv = T();
  if (!inv) return;
  const item = taskItems.find(t => t.id === id);
  if (!item) return;
  try {
    const content = await inv('job_content', { id, kind: 'task' });
    const meta = Object.assign({}, item, { id: '', name: item.name + ' 副本', created: '' });
    delete meta.lastRun; delete meta.lastDur; delete meta.lastCode;
    await inv('job_save', { meta, content });
    await taskLoadTasks();
  } catch (e) { await uiAlert('复制失败：' + e); }
}

function bindTaskEvents() {
  $('#task-subnav').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-tasktab]');
    if (b) taskSwitchTab(b.dataset.tasktab);
  });

  // 计划任务
  $('#task-add').addEventListener('click', () => taskOpenModal(null));
  $('#task-refresh').addEventListener('click', taskLoadTasks);
  $('#task-search').addEventListener('input', () => { taskPage = 1; taskRender(); });
  $('#task-cat-filter').addEventListener('change', () => { taskPage = 1; taskRender(); });
  $('#task-page-size').addEventListener('change', () => { taskPageSize = +$('#task-page-size').value; taskPage = 1; taskRender(); });
  $('#task-pager').addEventListener('click', (e) => {
    const b = e.target.closest('.dock-pg');
    if (!b) return;
    const pages = Math.max(1, Math.ceil(taskVisible().length / taskPageSize));
    const v = b.dataset.tpg;
    if (v === 'prev') taskPage = Math.max(1, taskPage - 1);
    else if (v === 'next') taskPage = Math.min(pages, taskPage + 1);
    else taskPage = Math.max(1, Math.min(pages, +v));
    taskRender();
  });
  $('#task-chk-all').addEventListener('change', () => {
    const on = $('#task-chk-all').checked;
    document.querySelectorAll('#task-tbody input[data-tchk]').forEach(c => {
      c.checked = on;
      if (on) taskSel.add(c.dataset.tchk); else taskSel.delete(c.dataset.tchk);
    });
  });
  $('#task-tbody').addEventListener('change', (e) => {
    const c = e.target.closest('input[data-tchk]');
    if (!c) return;
    if (c.checked) taskSel.add(c.dataset.tchk); else taskSel.delete(c.dataset.tchk);
  });
  $('#task-tbody').addEventListener('click', async (e) => {
    const t = e.target.closest('[data-ttoggle]');
    if (t) {
      const item = taskItems.find(x => x.id === t.dataset.ttoggle);
      if (item) jobToggleTask(item.id, !item.enabled);
      return;
    }
    const ed = e.target.closest('[data-tedit]');
    if (ed) { taskOpenModal(taskItems.find(x => x.id === ed.dataset.tedit)); return; }
    const run = e.target.closest('[data-trun]');
    if (run) { jobRunNow(run.dataset.trun, 'task'); return; }
    const log = e.target.closest('[data-tlog]');
    if (log) { jobOpenLogs(log.dataset.tlog, 'task'); return; }
    const copy = e.target.closest('[data-tcopy]');
    if (copy) { jobDuplicate(copy.dataset.tcopy); return; }
    const del = e.target.closest('[data-tdel]');
    if (del) {
      const item = taskItems.find(x => x.id === del.dataset.tdel);
      jobDelete(del.dataset.tdel, 'task', item ? item.name : del.dataset.tdel);
    }
  });
  $('#task-batch-run').addEventListener('click', async () => {
    const op = $('#task-batch-op').value;
    if (!op) { await uiAlert('请选择批量操作'); return; }
    const ids = [...taskSel];
    if (!ids.length) { await uiAlert('请先勾选任务'); return; }
    if (op === 'del') {
      if (!await uiConfirm(`确定删除选中的 ${ids.length} 个任务吗？不可恢复。`)) return;
    }
    let ok = 0;
    for (const id of ids) {
      try {
        if (op === 'del') await T()('job_delete', { id, kind: 'task' });
        else if (op === 'enable') await T()('job_toggle', { id, kind: 'task', enable: true });
        else await T()('job_toggle', { id, kind: 'task', enable: false });
        ok++;
      } catch (_) {}
    }
    taskSel.clear();
    await taskLoadTasks();
    await uiAlert(`批量操作完成：成功 ${ok} 个`);
  });
  $('#task-save').addEventListener('click', taskSave);
  ['#task-period', '#task-period-n', '#task-hour', '#task-min'].forEach(sel => {
    $(sel).addEventListener('change', taskUpdatePeriodHint);
    $(sel).addEventListener('input', taskUpdatePeriodHint);
  });
  $('#task-pick-script').addEventListener('click', async () => {
    const inv = T();
    if (!inv) return;
    try {
      if (!scriptItems.length) scriptItems = await inv('jobs_list', { kind: 'script' });
      if (!scriptItems.length) { await uiAlert('脚本库还是空的，请先到「脚本库」创建'); return; }
      const names = scriptItems.map(s => s.name);
      const pick = await uiPrompt(`输入要引用的脚本名称（可用：${names.join('、')}）：`, names[0]);
      if (!pick) return;
      const s = scriptItems.find(x => x.name === pick.trim());
      if (!s) { await uiAlert('未找到该脚本'); return; }
      $('#task-type').value = s.scriptType;
      $('#task-content').value = await inv('job_content', { id: s.id, kind: 'script' });
    } catch (e) { await uiAlert('选择脚本失败：' + e); }
  });

  // 脚本库
  $('#script-add').addEventListener('click', () => scriptOpenModal(null));
  $('#script-seed').addEventListener('click', async () => {
    const inv = T();
    if (!inv) return;
    if (!await uiConfirm('导入常用服务脚本？\n\n包含：Nginx / MySQL / Redis / PHP / Docker 启停与状态、负载与磁盘检查、网站与 SSL 检测、日志与临时文件清理、网站备份。已存在的脚本不会覆盖。')) return;
    try {
      const msg = await inv('script_seed');
      await taskLoadScripts();
      await uiAlert(msg);
    } catch (e) { await uiAlert('导入失败：' + e); }
  });
  $('#script-refresh').addEventListener('click', taskLoadScripts);
  $('#script-search').addEventListener('input', () => { scriptPage = 1; scriptRender(); });
  $('#script-cats').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-scat]');
    if (!b) return;
    scriptCat = b.dataset.scat;
    scriptPage = 1;
    scriptRenderCats();
    scriptRender();
  });
  $('#script-pager').addEventListener('click', (e) => {
    const b = e.target.closest('.dock-pg');
    if (!b) return;
    const pages = Math.max(1, Math.ceil(scriptVisible().length / scriptPageSize));
    const v = b.dataset.spg;
    if (v === 'prev') scriptPage = Math.max(1, scriptPage - 1);
    else if (v === 'next') scriptPage = Math.min(pages, scriptPage + 1);
    else scriptPage = Math.max(1, Math.min(pages, +v));
    scriptRender();
  });
  $('#script-tbody').addEventListener('click', (e) => {
    const ed = e.target.closest('[data-sedit]');
    if (ed) { scriptOpenModal(scriptItems.find(x => x.id === ed.dataset.sedit)); return; }
    const run = e.target.closest('[data-srun]');
    if (run) { jobRunNow(run.dataset.srun, 'script'); return; }
    const log = e.target.closest('[data-slog]');
    if (log) { jobOpenLogs(log.dataset.slog, 'script'); return; }
    const del = e.target.closest('[data-sdel]');
    if (del) {
      const item = scriptItems.find(x => x.id === del.dataset.sdel);
      jobDelete(del.dataset.sdel, 'script', item ? item.name : del.dataset.sdel);
    }
  });
  $('#script-save').addEventListener('click', scriptSave);

  // 日志弹窗分页
  $('#job-log-pager').addEventListener('click', (e) => {
    const b = e.target.closest('.dock-pg');
    if (!b) return;
    const pages = Math.max(1, Math.ceil(jobLogItems.length / 10));
    const v = b.dataset.jlp;
    if (v === 'prev') jobLogPage = Math.max(1, jobLogPage - 1);
    else if (v === 'next') jobLogPage = Math.min(pages, jobLogPage + 1);
    else jobLogPage = Math.max(1, Math.min(pages, +v));
    jobRenderLogs();
  });
}

// ================================================================ 容器详情弹窗（子页渲染）
let ctnName = '', ctnData = null;
let ctnTab = 'status', ctnTimer = null, ctnSamples = [], ctnLogsSince = 72;
const CTN_TABS = [['status', '容器状态'], ['detail', '容器详情'], ['mounts', '数据存储卷'], ['monitor', '实时监控'], ['logs', '容器日志']];

function ctnStopMonitor() { if (ctnTimer) { clearInterval(ctnTimer); ctnTimer = null; } }

function ctnRender() {
  ctnStopMonitor();
  $('#ctn-side').innerHTML = CTN_TABS.map(([k, l]) => `<div class="${k === ctnTab ? 'active' : ''}" data-ctab="${k}">${l}</div>`).join('');
  if (ctnTab === 'status') ctnRenderStatus();
  else if (ctnTab === 'detail') ctnRenderDetail();
  else if (ctnTab === 'mounts') ctnRenderMounts();
  else if (ctnTab === 'monitor') ctnRenderMonitorShell();
  else if (ctnTab === 'logs') { ctnRenderLogsShell(); ctnLoadLogs(); }
}

function ctnPills(arr) { return (arr || []).length ? arr.map(p => `<span class="ctn-pill">${esc(p)}</span>`).join(' ') : '--'; }

// docker inspect 返回带时区偏移的 RFC3339（UTC），转浏览器本地时区显示
function ctnFmtTime(iso) {
  const d = new Date(iso || '');
  if (isNaN(d.getTime())) return iso || '--';
  const p = n => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

function ctnUptime(started) {
  const t = new Date(started || '').getTime();
  if (!t) return '--';
  const ms = Date.now() - t;
  if (ms < 0) return '--';
  const m = Math.floor(ms / 60000);
  if (m < 1) return '刚刚';
  const h = Math.floor(m / 60), d = Math.floor(h / 24);
  if (d > 0) return `${d}天${h % 24}小时${m % 60}分钟`;
  if (h > 0) return `${h}小时${m % 60}分钟`;
  return `${m}分钟`;
}

function ctnRenderStatus() {
  const d = ctnData;
  const st = d.status === 'running' ? '<span class="job-ok">运行中 ▶</span>'
    : d.status === 'paused' ? '<span class="task-off">已暂停 ❚❚</span>' : '<span class="task-off">已停止 ❚❚</span>';
  const btns = d.status === 'running'
    ? '<button class="btn small" data-cact="stop">停止</button><button class="btn small" data-cact="restart">重启</button>'
    : '<button class="btn small primary" data-cact="start">启动</button>';
  const rows = [
    ['容器编排', d.compose ? `${esc(d.compose)}（该容器来自编排，如需管理请前往 Docker 页「容器编排」界面）` : '--'],
    ['容器名称', esc(d.name)],
    ['容器ID', `<span class="dock-mono">${esc(d.id)}</span>`],
    ['使用的镜像', esc(d.imageRepo)],
    ['运行时间', d.status === 'running' ? esc(ctnUptime(d.started)) : '--'],
    ['创建时间', esc(d.created)],
    ['启动时间', esc(d.started)],
    ['端口', ctnPills(d.ports)],
    ['IP', d.ip ? `<span class="ctn-pill">${esc(d.ip)}</span>` : '--'],
    ['IPV6', esc(d.ipv6 || '--')],
  ];
  $('#ctn-main').innerHTML = `<div class="ctn-base">当前状态：${st}</div>
    <div class="ctn-btns">${btns}</div>
    <table class="ctn-tb">${rows.map(([k, v]) => `<tr><td>${k}</td><td>${v}</td></tr>`).join('')}</table>`;
}

function ctnRenderDetail() {
  const d = ctnData;
  const envRows = (d.env || []).map(e => {
    const i = e.indexOf('=');
    const k = i > 0 ? e.slice(0, i) : e;
    const v = i > 0 ? e.slice(i + 1) : '';
    return `<tr><td class="env-k">${esc(k)}</td><td>${esc(v)}</td></tr>`;
  }).join('');
  $('#ctn-main').innerHTML = `
    <table class="ctn-tb">
      <tr><td>镜像</td><td class="dock-mono">${esc(d.imageSha)}</td></tr>
      <tr><td>端口配置</td><td>${ctnPills(d.ports)}</td></tr>
      <tr><td>CMD</td><td>${esc(d.cmd || '--')}</td></tr>
      <tr><td>ENTRYPOINT</td><td>${esc(d.entrypoint || '--')}</td></tr>
    </table>
    <div class="ctn-sub">ENV</div>
    <table class="ctn-tb env-tb">${envRows || '<tr><td>--</td></tr>'}</table>`;
}

function ctnRenderMounts() {
  const ms = ctnData.mounts || [];
  $('#ctn-main').innerHTML = ms.length
    ? `<table class="dock-table"><thead><tr><th style="width:55%">数据卷</th><th>容器目录</th></tr></thead>
       <tbody>${ms.map(([src, dst]) => `<tr><td class="dock-mono" title="${esc(src)}">${esc(src)}</td><td>${esc(dst)}</td></tr>`).join('')}</tbody></table>`
    : '<div class="fw-empty">该容器未挂载数据卷</div>';
}

function ctnRenderMonitorShell() {
  $('#ctn-main').innerHTML = `
    <div class="ctn-base" id="ctn-mon-base">正在采样...</div>
    <div class="ctn-charts">
      <div class="ctn-ch"><div class="t">CPU (%)</div><svg id="ctn-ch-cpu" class="mon-svg" viewBox="0 0 300 150"></svg></div>
      <div class="ctn-ch"><div class="t">内存（MB）</div><svg id="ctn-ch-mem" class="mon-svg" viewBox="0 0 300 150"></svg></div>
      <div class="ctn-ch"><div class="t">磁盘IO（KB/s）</div><svg id="ctn-ch-disk" class="mon-svg" viewBox="0 0 300 150"></svg></div>
      <div class="ctn-ch"><div class="t">网络IO（KB/s）</div><svg id="ctn-ch-net" class="mon-svg" viewBox="0 0 300 150"></svg></div>
    </div>`;
  ctnSamples = [];
  ctnTimer = setInterval(ctnMonitorTick, 5000);
  ctnMonitorTick();
}

async function ctnMonitorTick() {
  const inv = T(true);
  if (!inv || !ctnName || ctnTab !== 'monitor' || $('#ctn-modal').hidden) { ctnStopMonitor(); return; }
  try {
    const st = await inv('docker_stats_sample', { name: ctnName });
    ctnSamples.push({
      t: Math.floor(Date.now() / 1000),
      cpu: st.cpu, mem: st.memUsed / 1048576, cache: st.cache / 1048576,
      r: st.blkR / 1024, w: st.blkW / 1024, up: st.netUp / 1024, down: st.netDown / 1024,
    });
    if (ctnSamples.length > 60) ctnSamples.shift();
    if (ctnTab !== 'monitor') return;
    const t0 = ctnSamples[0].t, t1 = ctnSamples[ctnSamples.length - 1].t;
    const base = `内存限额：<b>${ctnData.memLimit ? fmtFileSize(ctnData.memLimit) : '无限制'}</b>　流量情况：上行 <b>${MON_FMB(ctnData.netUp)}</b> - 下行 <b>${MON_FMB(ctnData.netDown)}</b>`;
    const baseEl = $('#ctn-mon-base');
    if (baseEl) baseEl.innerHTML = base;
    const cpuFmt = v => (v < 10 ? +v.toFixed(1) : Math.round(v)) + '%';
    const cpuMax = Math.max(5, Math.ceil(Math.max(...ctnSamples.map(x => x.cpu)) * 1.2));
    renderMonSeries('#ctn-ch-cpu', ctnSamples, [{ key: 'cpu', color: MON_COLORS.blue }], { t0, t1, max: cpuMax, fmtY: cpuFmt });
    renderMonSeries('#ctn-ch-mem', ctnSamples, [{ key: 'mem', color: MON_COLORS.blue }, { key: 'cache', color: '#f56c6c' }], { t0, t1, fmtY: v => Math.round(v) });
    renderMonSeries('#ctn-ch-disk', ctnSamples, [{ key: 'r', color: '#e91e63' }, { key: 'w', color: '#26a69a' }], { t0, t1, fmtY: v => Math.round(v) });
    renderMonSeries('#ctn-ch-net', ctnSamples, [{ key: 'up', color: MON_COLORS.orange }, { key: 'down', color: MON_COLORS.blue }], { t0, t1, fmtY: v => Math.round(v) });
  } catch (_) { /* 采样失败静默，下一轮再试 */ }
}

function ctnRenderLogsShell() {
  $('#ctn-main').innerHTML = `
    <div class="task-toolbar">
      <button class="btn small" data-cact="logrefresh">刷新日志</button>
      <button class="btn small" data-cact="logdownload">下载日志</button>
      <button class="btn small" data-cact="logclear">清空日志</button>
      <span class="file-gap"></span>
      <button class="btn small${ctnLogsSince === 72 ? ' primary' : ''}" data-csince="72">最近3天</button>
      <button class="btn small${ctnLogsSince === 168 ? ' primary' : ''}" data-csince="168">最近7天</button>
      <button class="btn small${ctnLogsSince === 0 ? ' primary' : ''}" data-csince="0">全部</button>
      <button class="btn small${![72, 168, 0].includes(ctnLogsSince) ? ' primary' : ''}" data-csince="custom">自定义时间</button>
    </div>
    <pre class="ctn-log-viewer" id="ctn-log-text">加载中...</pre>`;
}

async function ctnLoadLogs() {
  const inv = T();
  if (!inv) return;
  const el = $('#ctn-log-text');
  if (!el) return;
  el.textContent = '加载中...';
  try {
    const t = await inv('docker_logs_text', { container: ctnName, sinceH: ctnLogsSince });
    el.textContent = t.trim() || '暂无日志';
    el.scrollTop = el.scrollHeight;
  } catch (e) { el.textContent = '读取失败：' + e; }
}

async function ctnDownloadLogs() {
  const inv = T();
  if (!inv) return;
  try {
    saveB64File(await inv('docker_logs_download', { container: ctnName, sinceH: ctnLogsSince }), `${ctnName}.log`);
  } catch (e) { await uiAlert('下载失败：' + e); }
}

async function ctnClearLogs() {
  if (!await uiConfirm(`确定清空容器「${ctnName}」的日志吗？此操作不可恢复。`)) return;
  try {
    await T()('docker_logs_clear', { container: ctnName });
    await uiAlert('日志已清空');
    ctnLoadLogs();
  } catch (e) { await uiAlert('清空失败：' + e); }
}

// ---------------------------------------------------------------- 启动
if (localStorage.getItem('lpanel-theme') === 'dark') document.body.classList.add('dark');
renderServerBar();
renderServerList();
renderConnList();
renderNav();
renderCurrent();
bindEvents();
bindDockerEvents();
bindSystemEvents();
bindFileEvents();
bindLogEvents();
bindTermEvents();
bindTaskEvents();
bindF2bEvents();
bindMonitorEvents();
applyView();
// 浏览器预览（非 Tauri）自动连接第一台服务器，便于直接查看仪表盘；打包运行仍从连接页开始
if (!window.__TAURI__ && servers.length) {
  const preferred = servers.find(s => s.id === currentId) || servers[0];
  connectTo(preferred.id);
}
// hash 深链：index.html#site 直接打开网站页
if (location.hash && location.hash.length > 1) {
  const key = location.hash.slice(1);
  const nav = document.querySelector(`#nav-menu .nav-item[data-key="${key}"]`);
  if (nav) nav.click();
}
