// Lpanel - 运行于客户机的 SSH 远程服务器管理面板
// 前端：ui/（纯 HTML/CSS/JS）；后端通过 Tauri command 与前端通信。
// 仪表盘数据全部通过 SSH 在服务器上执行命令采集，服务器侧无需安装 Agent。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use russh::client::{self, Config, Handle, Handler};
use russh::keys::{decode_secret_key, load_secret_key, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect};
use serde::{Deserialize, Serialize};
use tauri::State;
use tauri::Emitter;
use tokio::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// 配置文件经 SSH 传输用 base64，避免引号/$/换行被 shell 解释
fn b64_encode(s: &str) -> String { base64::engine::general_purpose::STANDARD.encode(s) }

type SshHandle = Handle<SshClient>;

struct SshClient;

impl Handler for SshClient {
    type Error = russh::Error;
    async fn check_server_key(&mut self, _key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        // 简易实现：接受任意主机密钥；后续可接入 known_hosts 校验
        Ok(true)
    }
}

/// 全局应用状态：当前 SSH 会话 + 上次网络流量采样（用于计算实时速率）
struct AppState {
    session: Mutex<Option<SshHandle>>,
    // 上次采样：(时刻, 每网卡累计收/发字节)
    net_sample: Mutex<Option<(Instant, HashMap<String, (u64, u64)>)>>,
    // 上次采样：(时刻, 每磁盘累计读/写扇区)
    io_sample: Mutex<Option<(Instant, HashMap<String, (u64, u64)>)>>,
    // 终端会话：前端终端 id → 通道写半边（复用当前 SSH 登录，无需二次认证）
    terms: Mutex<HashMap<String, russh::ChannelWriteHalf<client::Msg>>>,
}

// ---------------------------------------------------------------- 数据结构

#[derive(Clone, Serialize)]
struct DiskInfo {
    path: String,
    pct: u32,
    used: String,
    total: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct IfaceInfo {
    name: String,
    rx: f64,
    tx: f64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DiskIoInfo {
    name: String,
    read: f64,
    write: f64,
}

#[derive(Clone, Serialize)]
struct ServiceInfo {
    name: String,
    on: bool,
}

/// 首页仪表盘状态，字段序列化为 camelCase 与前端对齐
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SystemStatus {
    host: String,
    os: String,
    kernel: String,
    arch: String,
    ip: String,
    public_ip: String,
    iface: String,
    mac: String,
    load: u32,
    cpu: u32,
    cpu_cores: u32,
    mem_pct: u32,
    mem_used: String,
    mem_total: String,
    disk_pct: u32,
    disks: Vec<DiskInfo>,
    uptime: String,
    load_avg: String,
    processes: u32,
    threads: u32,
    tcp_conns: u32,
    login_users: u32,
    time: String,
    rx: f64,
    tx: f64,
    tx_total: String,
    rx_total: String,
    io_read: f64,
    io_write: f64,
    ifaces: Vec<IfaceInfo>,
    disk_ios: Vec<DiskIoInfo>,
    services: Vec<ServiceInfo>,
}

// ---------------------------------------------------------------- SSH 服务器配置

/// 认证方式：password=密码，key=私钥（可带口令 passphrase）
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum AuthMethod {
    Password,
    Key,
}

#[derive(Clone, Deserialize, Serialize)]
struct ServerConfig {
    id: String,
    host: String,
    #[serde(default = "default_port", deserialize_with = "deserialize_port")]
    port: u16,
    user: String,
    auth: AuthMethod,
    #[serde(default)]
    secret: String,
    /// 私钥来源：content=粘贴的 PEM 文本，path=本地文件路径
    #[serde(default = "default_key_source")]
    key_source: String,
    #[serde(default)]
    key_content: String,
    #[serde(default)]
    key_path: String,
    #[serde(default)]
    passphrase: String,
    #[serde(default)]
    note: String,
}

fn default_key_source() -> String { "content".into() }
fn default_port() -> u16 { 22 }

/// 端口兼容字符串（表单/localStorage 传来的 "22"）与数字两种形式
fn deserialize_port<'de, D>(deserializer: D) -> Result<u16, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum PortValue {
        Num(u16),
        Str(String),
    }
    match PortValue::deserialize(deserializer)? {
        PortValue::Num(n) => Ok(n),
        PortValue::Str(s) => s.trim().parse::<u16>().map_err(serde::de::Error::custom),
    }
}

// ---------------------------------------------------------------- SSH 会话管理

async fn close_session(state: &AppState) {
    for (_, ch) in state.terms.lock().await.drain() {
        let _ = ch.eof().await;
        let _ = ch.close().await;
    }
    if let Some(handle) = state.session.lock().await.take() {
        let _ = handle.disconnect(Disconnect::ByApplication, "", "English").await;
    }
    *state.net_sample.lock().await = None;
    *state.io_sample.lock().await = None;
}

/// 连接服务器：建立 SSH 会话并完成密码 / 私钥认证；切换服务器时先断开旧会话
#[tauri::command]
async fn connect_server(server: ServerConfig, state: State<'_, AppState>) -> Result<String, String> {
    close_session(state.inner()).await;

    let config = Arc::new(Config::default());
    let mut handle = client::connect(config, (server.host.as_str(), server.port), SshClient)
        .await
        .map_err(|e| format!("SSH 连接失败 {}:{} —— {}", server.host, server.port, e))?;

    let auth_result = match server.auth {
        AuthMethod::Password => handle
            .authenticate_password(&server.user, &server.secret)
            .await
            .map_err(|e| format!("密码认证失败 —— {}", e))?,
        AuthMethod::Key => {
            let passphrase = if server.passphrase.is_empty() { None } else { Some(server.passphrase.as_str()) };
            let key = if server.key_source == "path" {
                load_secret_key(&server.key_path, passphrase)
                    .map_err(|e| format!("读取私钥文件失败 —— {}", e))?
            } else {
                decode_secret_key(&server.key_content, passphrase)
                    .map_err(|e| format!("解析私钥失败 —— {}", e))?
            };
            let hash = handle
                .best_supported_rsa_hash()
                .await
                .map_err(|e| format!("查询 RSA 哈希算法失败 —— {}", e))?
                .flatten();
            handle
                .authenticate_publickey(&server.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await
                .map_err(|e| format!("私钥认证失败 —— {}", e))?
        }
    };

    if !auth_result.success() {
        return Err("SSH 认证失败：用户名、密码或私钥不正确".into());
    }
    *state.session.lock().await = Some(handle);
    Ok(format!("已连接 {}@{}:{}", server.user, server.host, server.port))
}

#[tauri::command]
async fn disconnect_server(state: State<'_, AppState>) -> Result<String, String> {
    close_session(state.inner()).await;
    Ok("已断开连接".into())
}

/// 重启服务器：延迟 1 秒下发 reboot，让当前 SSH 命令先返回，随后终端/会话随系统关闭
#[tauri::command]
async fn server_reboot(state: State<'_, AppState>) -> Result<String, String> {
    run_ok(state.inner(), r#"
( sleep 1; reboot 2>/dev/null || shutdown -r now 2>/dev/null || systemctl reboot ) >/dev/null 2>&1 &
echo __LP_OK__"#).await?;
    Ok("重启命令已下发".into())
}

/// 在当前 SSH 会话上执行一条命令，返回 stdout
async fn exec_remote(state: &AppState, command: &str) -> Result<String, String> {
    let mut guard = state.session.lock().await;
    let handle = guard.as_mut().ok_or_else(|| "尚未连接服务器".to_string())?;
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|e| format!("打开 SSH 通道失败 —— {}", e))?;
    channel
        .exec(true, command)
        .await
        .map_err(|e| format!("执行命令失败 —— {}", e))?;

    let mut stdout = Vec::new();
    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
            // stderr 合并进输出：nginx -v / nginx -t 等工具把结果写到 stderr
            ChannelMsg::ExtendedData { data, .. } => stdout.extend_from_slice(&data),
            _ => {}
        }
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

#[tauri::command]
async fn ssh_exec(command: String, state: State<'_, AppState>) -> Result<String, String> {
    exec_remote(state.inner(), &command).await
}

// ================================================================ 终端（PTY，复用当前 SSH 登录，无需二次认证）

#[derive(Serialize, Clone)]
struct TermMsg { id: String, data: String }

/// 打开一个交互终端：在当前已登录的 SSH 会话上开 PTY 通道并起 shell
#[tauri::command]
async fn term_open(id: String, cols: u32, rows: u32, app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let channel = {
        let mut guard = state.session.lock().await;
        let handle = guard.as_mut().ok_or_else(|| "尚未连接服务器".to_string())?;
        handle.channel_open_session().await.map_err(|e| format!("打开终端通道失败 —— {}", e))?
    };
    let (mut read_half, write_half) = channel.split();
    write_half
        .request_pty(true, "xterm-256color", cols.max(20), rows.max(5), 0, 0, &[])
        .await
        .map_err(|e| format!("申请 PTY 失败 —— {}", e))?;
    write_half.request_shell(true).await.map_err(|e| format!("启动 shell 失败 —— {}", e))?;

    state.terms.lock().await.insert(id.clone(), write_half);

    // 读取任务：合并小包（16ms 或 32KB 触发一次推送），避免高频事件拖垮前端
    tauri::async_runtime::spawn(async move {
        let id = id;
        let mut buf: Vec<u8> = Vec::new();
        loop {
            match tokio::time::timeout(std::time::Duration::from_millis(16), read_half.wait()).await {
                Ok(Some(ChannelMsg::Data { data })) | Ok(Some(ChannelMsg::ExtendedData { data, .. })) => {
                    buf.extend_from_slice(&data[..]);
                    if buf.len() >= 32768 {
                        let _ = app.emit("term-data", TermMsg { id: id.clone(), data: STANDARD.encode(&buf[..]) });
                        buf.clear();
                    }
                }
                Ok(Some(ChannelMsg::Close)) | Ok(None) => break,
                Ok(Some(_)) => {}
                Err(_) => {
                    if !buf.is_empty() {
                        let _ = app.emit("term-data", TermMsg { id: id.clone(), data: STANDARD.encode(&buf[..]) });
                        buf.clear();
                    }
                }
            }
        }
        if !buf.is_empty() {
            let _ = app.emit("term-data", TermMsg { id: id.clone(), data: STANDARD.encode(&buf[..]) });
        }
        let _ = app.emit("term-close", TermMsg { id, data: String::new() });
    });
    Ok(())
}

/// 向终端发送按键数据（base64 编码的原始字节）
#[tauri::command]
async fn term_write(id: String, data: String, state: State<'_, AppState>) -> Result<(), String> {
    let bytes = STANDARD.decode(data.trim()).map_err(|_| "终端数据编码错误".to_string())?;
    let map = state.terms.lock().await;
    if let Some(ch) = map.get(&id) {
        ch.data(&bytes[..]).await.map_err(|e| format!("终端写入失败 —— {}", e))?;
    }
    Ok(())
}

/// 调整终端窗口大小
#[tauri::command]
async fn term_resize(id: String, cols: u32, rows: u32, state: State<'_, AppState>) -> Result<(), String> {
    let map = state.terms.lock().await;
    if let Some(ch) = map.get(&id) {
        let _ = ch.window_change(cols.max(20), rows.max(5), 0, 0).await;
    }
    Ok(())
}

/// 关闭终端
#[tauri::command]
async fn term_close(id: String, state: State<'_, AppState>) -> Result<(), String> {
    let ch = state.terms.lock().await.remove(&id);
    if let Some(ch) = ch {
        let _ = ch.eof().await;
        let _ = ch.close().await;
    }
    Ok(())
}

// ---------------------------------------------------------------- 状态采集

/// 一次 SSH 执行采集全部指标，用标记分段，避免多次开通道
const STATUS_SCRIPT: &str = r#"
echo __LPANEL_HOST__; hostname 2>/dev/null
echo __LPANEL_OS__; grep PRETTY_NAME /etc/os-release 2>/dev/null | cut -d= -f2 | tr -d '"'
echo __LPANEL_KERNEL__; uname -r 2>/dev/null
echo __LPANEL_ARCH__; uname -m 2>/dev/null
echo __LPANEL_IP__; hostname -I 2>/dev/null | awk '{print $1}'
echo __LPANEL_IFACE__; ip -o -4 route show to default 2>/dev/null | awk '{print $5}'
echo __LPANEL_MAC__; ip -o link show 2>/dev/null | grep -o 'link/ether [^ ]*' | head -1 | awk '{print $2}'
echo __LPANEL_UPTIME__; cat /proc/uptime 2>/dev/null | awk '{print $1}'
echo __LPANEL_LOADAVG__; cut -d' ' -f1-3 /proc/loadavg 2>/dev/null
echo __LPANEL_CPUCORES__; nproc 2>/dev/null
echo __LPANEL_CPU__; read c a b cc d e f g h i j </proc/stat; sleep 0.2; read c a2 b2 cc2 d2 e2 f2 g2 h2 i2 j2 </proc/stat; pi=$((d+e)); ni=$((d2+e2)); pt=$((a+b+cc+d+e+f+g+h+i)); nt=$((a2+b2+cc2+d2+e2+f2+g2+h2+i2)); if [ $nt -gt $pt ]; then echo $(( (nt-pt-(ni-pi))*100/(nt-pt) )); else echo 0; fi
echo __LPANEL_MEM__; awk '/^MemTotal:/{t=$2} /^MemAvailable:/{a=$2} /^MemFree:/{f=$2} /^Buffers:/{b=$2} /^Cached:/{cc=$2} END{if(!a)a=f+b+cc; printf "%d,%d", int(t/1024), int((t-a)/1024)}' /proc/meminfo 2>/dev/null
echo __LPANEL_DISK__; df -P -k 2>/dev/null | awk 'NR>1 {dev=$1; if (dev !~ /^\/dev\// || dev ~ /\/dev\/loop/ || dev ~ /docker/ || $6 ~ /^\/boot(\/|$)/) next; printf "%s,%.0f,%.0f\n", $6, $3, $2}'
echo __LPANEL_PROC__; ps -e --no-headers 2>/dev/null | wc -l
echo __LPANEL_THREAD__; ps -eLf --no-headers 2>/dev/null | wc -l
echo __LPANEL_TCP__; { ss -ant 2>/dev/null | grep -c ESTAB || true; } | head -1
echo __LPANEL_USERS__; who 2>/dev/null | wc -l
echo __LPANEL_TIME__; date '+%Y-%m-%d %H:%M:%S %Z' 2>/dev/null
echo __LPANEL_NET__; awk 'NR>2 {gsub(":","",$1); print $1","$2","$10}' /proc/net/dev 2>/dev/null | while IFS=, read n r t; do if [ "$n" = "lo" ] || [ -d /sys/class/net/$n/device ]; then echo "$n,$r,$t"; fi; done
echo __LPANEL_IO__; awk '$3 !~ /^(loop|ram)/ {print $3","$6","$10}' /proc/diskstats 2>/dev/null
echo __LPANEL_SERVICES__
lp_svc() {
  label=$1; shift
  st=off
  for u in "$@"; do
    # 只认 systemctl 单元状态 + 精确进程名；不能用 pgrep -f：脚本自身的命令行含服务名会误匹配
    if [ "$(systemctl is-active "$u" 2>/dev/null)" = "active" ] || pgrep -x "$u" >/dev/null 2>&1; then
      st=on; break
    fi
  done
  echo "$label:$st"
}
lp_svc ssh sshd ssh dropbear
lp_svc nginx nginx openresty
lp_svc docker dockerd containerd docker
lp_svc firewall firewalld ufw
lp_svc fail2ban fail2ban-server fail2ban sshguard denyhosts
echo __LPANEL_PUBLICIP__; timeout 2 curl -s https://api.ipify.org 2>/dev/null || echo "--"
echo __LPANEL_END__
"#;

fn section<'a>(out: &'a str, tag: &str) -> &'a str {
    let marker = format!("__LPANEL_{}__", tag);
    let Some(pos) = out.find(&marker) else { return ""; };
    let rest = &out[pos + marker.len()..];
    let end = rest.find("__LPANEL_").unwrap_or(rest.len());
    rest[..end].trim()
}

fn as_u32(s: &str) -> u32 { s.trim().parse().unwrap_or(0) }
fn as_u64(s: &str) -> u64 { s.trim().parse().unwrap_or(0) }
fn as_f64(s: &str) -> f64 { s.trim().parse().unwrap_or(0.0) }

fn fmt_size(kb: f64) -> String {
    if kb >= 1024.0 * 1024.0 { format!("{:.1}GB", kb / 1024.0 / 1024.0) }
    else if kb >= 1024.0 { format!("{:.1}MB", kb / 1024.0) }
    else { format!("{:.0}KB", kb) }
}

fn fmt_uptime(sec: f64) -> String {
    let sec = sec as u64;
    let d = sec / 86400;
    let h = (sec % 86400) / 3600;
    let m = (sec % 3600) / 60;
    if d > 0 { format!("{} 天 {} 小时 {} 分", d, h, m) }
    else { format!("{} 小时 {} 分", h, m) }
}

fn service_display_name(name: &str) -> &'static str {
    match name {
        "ssh" => "SSH 服务 (sshd/dropbear)",
        "nginx" => "Web 服务 (nginx)",
        "mysql" => "数据库 (mysqld)",
        "docker" => "Docker 引擎",
        "firewall" => "防火墙 (firewalld)",
        "fail2ban" => "登录防护 (fail2ban)",
        _ => "其他服务",
    }
}

/// 首页仪表盘状态：通过 SSH 在服务器上执行 STATUS_SCRIPT 采集
#[tauri::command]
async fn system_status(state: State<'_, AppState>) -> Result<SystemStatus, String> {
    let out = exec_remote(state.inner(), STATUS_SCRIPT).await?;

    let cpu_cores = as_u32(section(&out, "CPUCORES")).max(1);
    let cpu = as_u32(section(&out, "CPU")).min(100);

    // 负载：1 分钟负载值相对 CPU 核心数折算为百分比，同时保留原始 1/5/15 分钟值
    let loadavg_raw = section(&out, "LOADAVG");
    let load1 = as_f64(loadavg_raw.split_whitespace().next().unwrap_or("0"));
    let load = ((load1 / cpu_cores as f64) * 100.0) as u32;

    // 内存：total / used（MB）
    let mem_raw = section(&out, "MEM");
    let mut mem_it = mem_raw.split(',');
    let mem_total_mb = as_f64(mem_it.next().unwrap_or("0"));
    let mem_used_mb = as_f64(mem_it.next().unwrap_or("0"));
    let mem_pct = if mem_total_mb > 0.0 { (mem_used_mb / mem_total_mb * 100.0) as u32 } else { 0 };

    // 磁盘挂载点：脚本输出 path,已用KB,总量KB；格式化与占比在后端统一处理
    let mut disks = Vec::new();
    let mut disk_used_kb = 0.0f64;
    let mut disk_total_kb = 0.0f64;
    for line in section(&out, "DISK").lines() {
        let parts: Vec<&str> = line.split(',').collect();
        if parts.len() >= 3 {
            let used_kb = as_f64(parts[1]);
            let total_kb = as_f64(parts[2]);
            let pct = if total_kb > 0.0 { (used_kb / total_kb * 100.0) as u32 } else { 0 };
            disk_used_kb += used_kb;
            disk_total_kb += total_kb;
            disks.push(DiskInfo {
                path: parts[0].to_string(),
                pct,
                used: fmt_size(used_kb),
                total: fmt_size(total_kb),
            });
        }
    }
    // 磁盘环显示所有物理磁盘的合计占用比例
    let disk_pct = if disk_total_kb > 0.0 {
        (disk_used_kb / disk_total_kb * 100.0) as u32
    } else { 0 };

    // 每网卡累计收发字节（name -> (rx, tx)），lo 也保留供下拉选择
    let mut net_now: HashMap<String, (u64, u64)> = HashMap::new();
    for line in section(&out, "NET").lines() {
        let parts: Vec<&str> = line.split(',').collect();
        if parts.len() >= 3 {
            net_now.insert(parts[0].trim().to_string(), (as_u64(parts[1]), as_u64(parts[2])));
        }
    }
    // 两次采样求每网卡实时速率（KB/s），排除 lo 后求和作为全部网卡速率
    let now = Instant::now();
    let mut sample = state.net_sample.lock().await;
    let prev_net = sample.clone();
    *sample = Some((now, net_now.clone()));
    drop(sample);
    let mut ifaces = Vec::new();
    let mut rx = 0.0f64;
    let mut tx = 0.0f64;
    let prev_map = prev_net.as_ref().map(|(_, m)| m);
    for (name, (r, t)) in &net_now {
        let (pr, pt) = prev_map.and_then(|m| m.get(name)).copied().unwrap_or((*r, *t));
        // 速率按采样间隔归一化；首帧无历史时为 0
        let (rate_r, rate_t) = if let Some((prev, _)) = prev_net.as_ref() {
            let dt = now.duration_since(*prev).as_secs_f64();
            if dt > 0.0 {
                ((r.saturating_sub(pr)) as f64 / dt / 1024.0, (t.saturating_sub(pt)) as f64 / dt / 1024.0)
            } else { (0.0, 0.0) }
        } else { (0.0, 0.0) };
        if name != "lo" { rx += rate_r; tx += rate_t; }
        ifaces.push(IfaceInfo { name: name.clone(), rx: rate_r, tx: rate_t });
    }
    ifaces.sort_by(|a, b| a.name.cmp(&b.name));
    let total_rx_bytes: u64 = net_now.iter().filter(|(n, _)| n.as_str() != "lo").map(|(_, v)| v.0).sum();
    let total_tx_bytes: u64 = net_now.iter().filter(|(n, _)| n.as_str() != "lo").map(|(_, v)| v.1).sum();

    // 每磁盘累计读写扇区（name -> (read, write)）
    let mut io_now: HashMap<String, (u64, u64)> = HashMap::new();
    for line in section(&out, "IO").lines() {
        let parts: Vec<&str> = line.split(',').collect();
        if parts.len() >= 3 {
            io_now.insert(parts[0].trim().to_string(), (as_u64(parts[1]), as_u64(parts[2])));
        }
    }
    let now_io = Instant::now();
    let mut io_sample = state.io_sample.lock().await;
    let prev_io = io_sample.clone();
    *io_sample = Some((now_io, io_now.clone()));
    drop(io_sample);
    let mut disk_ios = Vec::new();
    let mut io_read = 0.0f64;
    let mut io_write = 0.0f64;
    let prev_io_map = prev_io.as_ref().map(|(_, m)| m);
    for (name, (r, w)) in &io_now {
        let (pr, pw) = prev_io_map.and_then(|m| m.get(name)).copied().unwrap_or((*r, *w));
        let (rr, ww) = if let Some((prev, _)) = prev_io.as_ref() {
            let dt = now_io.duration_since(*prev).as_secs_f64();
            if dt > 0.0 {
                ((r.saturating_sub(pr)) as f64 * 0.5 / dt, (w.saturating_sub(pw)) as f64 * 0.5 / dt)
            } else { (0.0, 0.0) }
        } else { (0.0, 0.0) };
        io_read += rr; io_write += ww;
        disk_ios.push(DiskIoInfo { name: name.clone(), read: rr, write: ww });
    }
    disk_ios.sort_by(|a, b| a.name.cmp(&b.name));

    // 服务运行状态
    let mut services = Vec::new();
    for line in section(&out, "SERVICES").lines() {
        if let Some((name, status)) = line.split_once(':') {
            services.push(ServiceInfo {
                name: service_display_name(name.trim()).to_string(),
                on: status.trim() == "on",
            });
        }
    }

    Ok(SystemStatus {
        host: section(&out, "HOST").to_string(),
        os: section(&out, "OS").to_string(),
        kernel: section(&out, "KERNEL").to_string(),
        arch: section(&out, "ARCH").to_string(),
        ip: section(&out, "IP").to_string(),
        public_ip: section(&out, "PUBLICIP").to_string(),
        iface: section(&out, "IFACE").to_string(),
        mac: section(&out, "MAC").to_string(),
        load,
        cpu,
        cpu_cores,
        mem_pct,
        mem_used: format!("{:.1}", mem_used_mb / 1024.0),
        mem_total: format!("{:.1}", mem_total_mb / 1024.0),
        disk_pct,
        disks,
        uptime: fmt_uptime(as_f64(section(&out, "UPTIME"))),
        load_avg: loadavg_raw.split_whitespace().collect::<Vec<_>>().join(", "),
        processes: as_u32(section(&out, "PROC")),
        threads: as_u32(section(&out, "THREAD")),
        tcp_conns: as_u32(section(&out, "TCP")),
        login_users: as_u32(section(&out, "USERS")),
        time: section(&out, "TIME").to_string(),
        rx,
        tx,
        tx_total: fmt_size(total_tx_bytes as f64 / 1024.0),
        rx_total: fmt_size(total_rx_bytes as f64 / 1024.0),
        io_read,
        io_write,
        ifaces,
        disk_ios,
        services,
    })
}

// ---------------------------------------------------------------- Nginx / 网站管理
// nginx 独立安装到 /Lpanel/nginx（源码编译，不依赖系统包管理器），与系统自带 nginx 互不影响。
// 由 systemd 服务 lpanel-nginx.service 管理启停并设置开机自启（无 systemd 时回退直接管理二进制）。
// 路径设计（参考宝塔）：站点数据 /Lpanel/wwwroot/<站点>/，nginx 程序/配置/日志全在独立目录。
// 站点配置写入 /Lpanel/nginx/conf/conf.d/，每个站点一个独立 server 块，
// 同 IP 同端口的请求由 nginx 按 server_name（HTTP Host 头 / HTTPS SNI）路由到正确的站点。

const LP_ROOT: &str = "/Lpanel";
const LP_LOG_DIR: &str = "/Lpanel/log";
const WWW_ROOT: &str = "/Lpanel/wwwroot";
const NGX_PREFIX: &str = "/Lpanel/nginx";
const NGX_VHOST_DIR: &str = "/Lpanel/nginx/conf/conf.d";
const NGX_INSTALL_LOG: &str = "/Lpanel/nginx/nginx-install.log";

/// 校验站点名：仅字母/数字/下划线/连字符，防止路径注入
fn valid_site_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok { Ok(()) } else { Err("项目名称只能包含字母、数字、下划线、连字符（1~64 位）".into()) }
}

/// 校验域名列表：每行一个。自动剥离协议、路径与端口。
/// nginx 的 server_name 只接受主机名，端口由 listen 指令控制；
/// 若把 "example.com:80" 原样写入 server_name，该站点将永远匹配不到请求。
fn valid_domains(domains: &str) -> Result<Vec<String>, String> {
    let mut list = Vec::new();
    for raw in domains.lines() {
        let mut d = raw.trim().to_ascii_lowercase();
        if d.is_empty() { continue; }
        // 容忍从浏览器直接粘贴的完整 URL
        if let Some(rest) = d.strip_prefix("https://").or_else(|| d.strip_prefix("http://")) {
            d = rest.to_string();
        }
        if let Some(i) = d.find(|c| c == '/' || c == '?' || c == '#') { d.truncate(i); }
        d = d.trim_end_matches('.').to_string();
        // IPv6 方括号整体保留；域名/IPv4 剥掉尾部 ":端口"；裸 IPv6（含多个冒号）不动
        if d.starts_with('[') {
            if let Some(i) = d.rfind(']') { d.truncate(i + 1); }
        } else if d.matches(':').count() < 2 {
            if let Some(i) = d.rfind(':') { d.truncate(i); }
        }
        if d.is_empty() { continue; }
        let ok = d.len() <= 253 && d.chars().all(|c| c.is_ascii_alphanumeric() || " .:-[]*_".contains(c));
        if !ok { return Err(format!("域名格式不合法：{}", d)); }
        if !list.contains(&d) { list.push(d); }
    }
    if list.is_empty() { Err("请至少填写一个域名".into()) } else { Ok(list) }
}

/// 校验反向代理目标：URL（http/https）或 UNIX socket 路径
fn valid_target(target: &str) -> Result<(), String> {
    let ok = (target.starts_with("http://") || target.starts_with("https://"))
        && target.len() <= 500
        && target.chars().all(|c| c.is_ascii_alphanumeric() || ":/._-[]%?=&~".contains(c))
        || (target.starts_with('/') && target.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c)));
    if ok { Ok(()) } else { Err("目标格式不合法：应为 http:// 或 https:// 开头的 URL，或 / 开头的 UNIX socket 路径".into()) }
}

/// 校验发送域名（Host 头）：$http_host/$host 这类 nginx 变量或普通域名
fn valid_host_header(host: &str) -> Result<(), String> {
    let ok = !host.is_empty() && host.len() <= 253
        && host.chars().all(|c| c.is_ascii_alphanumeric() || " .:_-[]*$".contains(c));
    if ok { Ok(()) } else { Err("发送域名格式不合法（如 $http_host 或 example.com）".into()) }
}

/// 清洗备注：去换行与管道符（会破坏列表解析）
fn clean_note(note: &str) -> String {
    note.replace(['\n', '\r', '|', '#'], " ").trim().to_string()
}

/// 执行脚本并校验成功标记；失败时把服务器输出作为错误信息返回
async fn run_ok(state: &AppState, script: &str) -> Result<String, String> {
    let out = exec_remote(state, script).await?;
    match out.find("__LP_OK__") {
        Some(i) => Ok(out[..i].trim_end().to_string()),
        None => Err(if out.trim().is_empty() {
            "命令执行失败（服务器无输出）".into()
        } else {
            out.trim().to_string()
        }),
    }
}

/// 取结束标记 __LP_END__ 之前的内容。
/// 注意：脚本用 `echo __LP_END__` 输出，标记后面还跟着换行，trim_end_matches 匹配不到结尾，删不掉标记。
fn before_end_marker(out: &str) -> String {
    match out.find("__LP_END__") {
        Some(i) => out[..i].trim_end().to_string(),
        None => out.trim().to_string(),
    }
}

/// nginx 相关操作共用的重载脚本：配置校验通过才重载（走 systemd 服务）；未运行时仅保存（启动后生效）
fn reload_script() -> &'static str {
    r#"if ! /Lpanel/nginx/sbin/nginx -t >/dev/null 2>&1; then echo 'nginx 配置校验失败：'; /Lpanel/nginx/sbin/nginx -t 2>&1; exit 1; fi
if [ -f /etc/systemd/system/lpanel-nginx.service ] && command -v systemctl >/dev/null 2>&1; then
  systemctl reload lpanel-nginx >/dev/null 2>&1 && echo __LP_OK__ || { echo __LP_OK__; echo '（nginx 未在运行，配置已保存，启动后生效）'; }
else
  /Lpanel/nginx/sbin/nginx -s reload >/dev/null 2>&1 && echo __LP_OK__ || { echo __LP_OK__; echo '（nginx 未在运行，配置已保存，启动后生效）'; }
fi"#
}

/// systemd 服务单元内容（nginx 主进程由 systemd 托管，实现开机自启与标准启停）
const NGX_UNIT_CONF: &str = r#"[Unit]
Description=Lpanel Nginx (standalone)
After=network.target

[Service]
Type=forking
PIDFile=/Lpanel/nginx/logs/nginx.pid
ExecStart=/Lpanel/nginx/sbin/nginx
ExecReload=/Lpanel/nginx/sbin/nginx -s reload
ExecStop=/Lpanel/nginx/sbin/nginx -s quit
Restart=on-failure

[Install]
WantedBy=multi-user.target
"#;

#[derive(Serialize)]
struct NginxInfo {
    installed: bool,        // Lpanel 独立版 nginx 已安装（二进制存在）
    version: String,        // 独立版版本号
    running: bool,          // 独立版进程在运行
    sys_nginx: bool,        // 服务器上存在其他 nginx 进程（可能占用 80/443 端口）
    vhost_dir: String,
    main_conf: String,
}

#[tauri::command]
async fn nginx_info(state: State<'_, AppState>) -> Result<NginxInfo, String> {
    let out = exec_remote(state.inner(), r#"
ours=0; other=0
# systemd 服务为准；无 systemd 时用 pidfile 兜底
if [ -f /etc/systemd/system/lpanel-nginx.service ] && command -v systemctl >/dev/null 2>&1; then
  [ "$(systemctl is-active lpanel-nginx 2>/dev/null)" = "active" ] && ours=1
fi
if [ "$ours" -eq 0 ] && [ -f /Lpanel/nginx/logs/nginx.pid ] && kill -0 "$(cat /Lpanel/nginx/logs/nginx.pid 2>/dev/null)" 2>/dev/null; then ours=1; fi
for p in $(pgrep -x nginx 2>/dev/null); do
  case "$(readlink /proc/$p/exe 2>/dev/null)" in
    /Lpanel/nginx/sbin/nginx) ours=1;;
    *) [ -n "$(readlink /proc/$p/exe 2>/dev/null)" ] && other=1;;
  esac
done
echo "__LP_INST__; $([ -x /Lpanel/nginx/sbin/nginx ] && echo yes || echo no)"
echo "__LP_VER__; $(/Lpanel/nginx/sbin/nginx -v 2>&1 | head -1)"
echo "__LP_RUN__; $ours $other"
"#).await?;

    let mut info = NginxInfo {
        installed: false,
        version: String::new(),
        running: false,
        sys_nginx: false,
        vhost_dir: NGX_VHOST_DIR.to_string(),
        main_conf: format!("{}/conf/nginx.conf", NGX_PREFIX),
    };
    for part in out.split("__LP_") {
        let Some((key, val)) = part.split_once(';') else { continue };
        let val = val.trim();
        match key {
            "INST__" if val == "yes" => info.installed = true,
            "VER__" => info.version = val.trim_start_matches("nginx version: nginx/").to_string(),
            "RUN__" => {
                // "1 0" = 独立版在跑；第二位 1 表示存在其他 nginx（如系统包安装的）
                let mut it = val.split_whitespace();
                info.running = it.next() == Some("1");
                info.sys_nginx = it.next() == Some("1");
            }
            _ => {}
        }
    }
    Ok(info)
}

#[tauri::command]
async fn nginx_service(action: String, state: State<'_, AppState>) -> Result<String, String> {
    if !["start", "stop", "restart", "reload"].contains(&action.as_str()) {
        return Err("不支持的操作".into());
    }
    // 有 systemd 就全部交给系统服务（开机自启）；无 systemd 时回退直接管理二进制
    let script = match action.as_str() {
        "start" => r#"
B=/Lpanel/nginx/sbin/nginx
[ -x "$B" ] || { echo "Lpanel nginx 未安装"; exit 1; }
if [ -f /etc/systemd/system/lpanel-nginx.service ] && command -v systemctl >/dev/null 2>&1; then
  out=$(systemctl start lpanel-nginx 2>&1) && { echo __LP_OK__; exit 0; }
  echo "$out"; echo '提示：若提示端口被占用，可能是系统自带 nginx 正在运行，请先停止它（systemctl stop nginx）'; exit 1
fi
if [ -f /Lpanel/nginx/logs/nginx.pid ] && kill -0 "$(cat /Lpanel/nginx/logs/nginx.pid 2>/dev/null)" 2>/dev/null; then
  echo __LP_OK__; echo 'nginx 已在运行'; exit 0
fi
out=$("$B" 2>&1)
if [ $? -eq 0 ]; then echo __LP_OK__; else echo "$out"; exit 1; fi
"#,
        "stop" => r#"
B=/Lpanel/nginx/sbin/nginx
[ -x "$B" ] || { echo "Lpanel nginx 未安装"; exit 1; }
if [ -f /etc/systemd/system/lpanel-nginx.service ] && command -v systemctl >/dev/null 2>&1; then
  systemctl stop lpanel-nginx >/dev/null 2>&1 && { echo __LP_OK__; exit 0; }
  echo '停止失败'; exit 1
fi
if [ -f /Lpanel/nginx/logs/nginx.pid ]; then
  pid=$(cat /Lpanel/nginx/logs/nginx.pid 2>/dev/null)
  "$B" -s quit >/dev/null 2>&1
  i=0
  while [ "$i" -lt 10 ] && [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; do sleep 1; i=$((i+1)); done
else
  pkill -f "/Lpanel/[n]ginx/sbin/nginx" 2>/dev/null
fi
echo __LP_OK__
"#,
        "restart" => r#"
B=/Lpanel/nginx/sbin/nginx
[ -x "$B" ] || { echo "Lpanel nginx 未安装"; exit 1; }
if [ -f /etc/systemd/system/lpanel-nginx.service ] && command -v systemctl >/dev/null 2>&1; then
  out=$(systemctl restart lpanel-nginx 2>&1) && { echo __LP_OK__; exit 0; }
  echo "$out"; exit 1
fi
if [ -f /Lpanel/nginx/logs/nginx.pid ]; then
  pid=$(cat /Lpanel/nginx/logs/nginx.pid 2>/dev/null)
  "$B" -s quit >/dev/null 2>&1
  i=0
  while [ "$i" -lt 10 ] && [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; do sleep 1; i=$((i+1)); done
else
  pkill -f "/Lpanel/[n]ginx/sbin/nginx" 2>/dev/null; sleep 1
fi
out=$("$B" 2>&1)
if [ $? -eq 0 ]; then echo __LP_OK__; else echo "$out"; exit 1; fi
"#,
        _ => r#" // reload
B=/Lpanel/nginx/sbin/nginx
[ -x "$B" ] || { echo "Lpanel nginx 未安装"; exit 1; }
"$B" -t >/dev/null 2>&1 || { echo 'nginx 配置校验失败：'; "$B" -t 2>&1; exit 1; }
if [ -f /etc/systemd/system/lpanel-nginx.service ] && command -v systemctl >/dev/null 2>&1; then
  systemctl reload lpanel-nginx >/dev/null 2>&1 && { echo __LP_OK__; exit 0; }
  echo '重载失败'; exit 1
fi
if [ -f /Lpanel/nginx/logs/nginx.pid ] && kill -0 "$(cat /Lpanel/nginx/logs/nginx.pid 2>/dev/null)" 2>/dev/null; then
  "$B" -s reload >/dev/null 2>&1 && echo __LP_OK__ || { echo '重载失败'; exit 1; }
else
  echo __LP_OK__; echo 'nginx 未在运行，配置校验通过，启动后生效'
fi
"#,
    };
    run_ok(state.inner(), script).await?;
    Ok(format!("nginx {} 完成", action))
}

/// Lpanel 独立 nginx 主配置模板（首次安装写入；升级时保留用户配置）
const NGX_MAIN_CONF: &str = r#"# Lpanel 独立 Nginx 主配置（安装目录 /Lpanel/nginx）
worker_processes  auto;
error_log  logs/error.log notice;
pid        logs/nginx.pid;

events {
    worker_connections  10240;
}

http {
    include       mime.types;
    default_type  application/octet-stream;
    sendfile      on;
    tcp_nopush    on;
    keepalive_timeout  65;
    server_tokens off;
    client_max_body_size 50m;

    # WebSocket 升级支持（代理 Connection 头用）
    map $http_upgrade $connection_upgrade {
        default upgrade;
        ''      close;
    }

    # 反向代理服务端缓存（keys_zone=cache_one，站点配置里 proxy_cache cache_one 引用）
    proxy_cache_path /Lpanel/nginx/proxy_cache levels=1:2 keys_zone=cache_one:20m max_size=1g inactive=7d use_temp_path=off;

    # 各站点配置（每站点一个文件，由 Lpanel 管理）
    include conf.d/*.conf;
}
"#;

/// 默认兜底站点：未匹配任何域名的请求返回 404，避免落到第一个站点上（多站点隔离）
const NGX_DEFAULT_CONF: &str = r#"# Lpanel 默认兜底站点（勿删）：未匹配域名的请求返回 404
# 443 兜底使用 ssl_reject_handshake 直接拒绝握手，避免未部署 SSL 的站点
# 通过 https 访问时命中第一个开启 SSL 的站点造成证书/内容泄露
server {
    listen 80 default_server;
    listen [::]:80 default_server;
    listen 443 ssl default_server;
    listen [::]:443 ssl default_server;
    ssl_reject_handshake on;
    server_name _;
    return 404;
}
"#;

/// 生成独立安装脚本（源码编译，写入 $V 后由 nginx_install 经 base64 传到服务器后台执行）
fn install_script(version: &str) -> String {
    format!(
        r#"#!/bin/sh
# Lpanel 独立 nginx 安装/升级脚本（版本 {v}）
V='{v}'
P=/Lpanel/nginx
fail() {{ echo "安装失败：$*"; echo LP_INSTALL_FAIL; exit 1; }}

echo "[1/7] 安装编译依赖（gcc/make/PCRE2/zlib/OpenSSL/curl）"
DEPLOG="$P/nginx-deps.log"
if command -v apt-get >/dev/null 2>&1; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update > "$DEPLOG" 2>&1 || {{ tail -10 "$DEPLOG"; fail "apt 源更新失败，详见 $DEPLOG"; }}
  apt-get install -y gcc make libpcre2-dev zlib1g-dev libssl-dev ca-certificates curl >> "$DEPLOG" 2>&1 \
    || {{ tail -15 "$DEPLOG"; fail "依赖安装失败，详见 $DEPLOG"; }}
  echo "  已通过 apt 安装 gcc/make/PCRE2/zlib/OpenSSL"
elif command -v dnf >/dev/null 2>&1; then
  dnf install -y gcc make pcre2-devel zlib-devel openssl-devel ca-certificates curl > "$DEPLOG" 2>&1 \
    || {{ tail -15 "$DEPLOG"; fail "依赖安装失败，详见 $DEPLOG"; }}
  echo "  已通过 dnf 安装编译依赖"
elif command -v yum >/dev/null 2>&1; then
  yum install -y gcc make pcre2-devel zlib-devel openssl-devel ca-certificates curl > "$DEPLOG" 2>&1 \
    || {{ tail -15 "$DEPLOG"; fail "依赖安装失败，详见 $DEPLOG"; }}
  echo "  已通过 yum 安装编译依赖"
elif command -v apk >/dev/null 2>&1; then
  apk add --no-cache build-base pcre2-dev zlib-dev openssl-dev ca-certificates curl > "$DEPLOG" 2>&1 \
    || {{ tail -15 "$DEPLOG"; fail "依赖安装失败，详见 $DEPLOG"; }}
  echo "  已通过 apk 安装编译依赖"
else
  echo "  未识别包管理器，沿用服务器已有的编译环境"
fi
command -v gcc >/dev/null 2>&1 || fail "未找到 gcc，依赖安装后仍不可用，请手动安装编译器"
command -v make >/dev/null 2>&1 || fail "未找到 make，依赖安装后仍不可用，请手动安装 make"
command -v curl >/dev/null 2>&1 || command -v wget >/dev/null 2>&1 || fail "未找到 curl 或 wget，无法下载源码"

echo "[2/7] 下载 nginx-$V 源码"
mkdir -p "$P/src"
TARBALL="$P/src/nginx-$V.tar.gz"
if command -v curl >/dev/null 2>&1; then
  curl -fsSL --connect-timeout 15 "https://nginx.org/download/nginx-$V.tar.gz" -o "$TARBALL" || fail "下载失败，请检查服务器外网连通性或版本号是否正确"
else
  wget -q -T 15 "https://nginx.org/download/nginx-$V.tar.gz" -O "$TARBALL" || fail "下载失败，请检查服务器外网连通性或版本号是否正确"
fi

echo "[3/7] 解压源码"
rm -rf "$P/src/nginx-$V"
tar -xzf "$TARBALL" -C "$P/src" || fail "解压失败"
[ -d "$P/src/nginx-$V" ] || fail "源码目录不存在"

echo "[4/7] 检测可选组件"
CONF_EXTRA="--with-http_stub_status_module --with-http_sub_module"
if [ -f /usr/include/pcre2.h ] || [ -f /usr/include/pcre2/pcre2.h ] || command -v pcre2-config >/dev/null 2>&1 || [ -f /usr/include/pcre.h ] || command -v pcre-config >/dev/null 2>&1; then
  echo "  已检测到 PCRE，启用 rewrite 模块"
else
  CONF_EXTRA="$CONF_EXTRA --without-http_rewrite_module"
  echo "  未检测到 PCRE 开发头文件，禁用 rewrite 模块"
fi
if [ -f /usr/include/zlib.h ]; then
  echo "  已检测到 zlib，启用 gzip 压缩"
else
  CONF_EXTRA="$CONF_EXTRA --without-http_gzip_module"
  echo "  未检测到 zlib 开发头文件，禁用 gzip 模块"
fi
if [ -f /usr/include/openssl/ssl.h ]; then
  CONF_EXTRA="$CONF_EXTRA --with-http_ssl_module --with-http_v2_module"
  echo "  已检测到 OpenSSL，启用 HTTPS 支持"
else
  echo "  未检测到 OpenSSL 开发头文件，禁用 HTTPS 模块"
fi

echo "[5/7] 配置编译参数"
if [ -d "$P/conf" ]; then
  rm -rf "$P/conf.lpanelbak"
  cp -a "$P/conf" "$P/conf.lpanelbak" || fail "备份旧配置失败"
  echo "  已备份旧配置到 $P/conf.lpanelbak"
fi
cd "$P/src/nginx-$V" || fail "进入源码目录失败"
if ! ./configure --prefix=$P $CONF_EXTRA > "$P/nginx-configure.log" 2>&1; then
  tail -20 "$P/nginx-configure.log"
  fail "configure 失败，详见 $P/nginx-configure.log"
fi

echo "[6/7] 编译安装（可能需要几分钟，取决于服务器性能）"
if ! make -j"$(nproc 2>/dev/null || echo 2)" > "$P/nginx-build.log" 2>&1; then
  tail -25 "$P/nginx-build.log"
  fail "编译失败，详见 $P/nginx-build.log"
fi
if ! make install > "$P/nginx-install2.log" 2>&1; then
  tail -25 "$P/nginx-install2.log"
  fail "make install 失败，详见 $P/nginx-install2.log"
fi

echo "[7/7] 写入 Lpanel 配置并注册 systemd 服务"
mkdir -p "$P/conf/conf.d" "$P/logs" /Lpanel/log
if [ -f "$P/conf.lpanelbak/nginx.conf" ]; then
  cp -a "$P/conf.lpanelbak/nginx.conf" "$P/conf/nginx.conf"
  echo "  已保留原有主配置"
else
  printf '%s' '{MAIN_CONF_B64}' | base64 -d > "$P/conf/nginx.conf"
fi
if [ -d "$P/conf.lpanelbak/conf.d" ]; then
  cp -a "$P/conf.lpanelbak/conf.d/." "$P/conf/conf.d/"
  echo "  已保留原有站点配置"
fi
rm -rf "$P/conf.lpanelbak"
if [ ! -f "$P/conf/conf.d/000_default.conf" ]; then
  printf '%s' '{DEFAULT_CONF_B64}' | base64 -d > "$P/conf/conf.d/000_default.conf"
fi
if ! "$P/sbin/nginx" -t >/dev/null 2>&1; then
  echo "配置校验失败："
  "$P/sbin/nginx" -t 2>&1
  echo LP_INSTALL_FAIL
  exit 1
fi
# 注册 systemd 服务：开机自启，之后启停由 systemctl 统一管理
if command -v systemctl >/dev/null 2>&1 && [ -d /etc/systemd/system ]; then
  printf '%s' '{UNIT_B64}' | base64 -d > /etc/systemd/system/lpanel-nginx.service
  systemctl daemon-reload >/dev/null 2>&1
  systemctl enable lpanel-nginx >/dev/null 2>&1 && echo "  已注册 systemd 服务并设为开机自启（lpanel-nginx.service）"
  # 升级场景：旧服务正在跑时平滑重载新二进制；首次安装保持停止，由用户在面板点启动
  if systemctl is-active lpanel-nginx >/dev/null 2>&1; then
    systemctl reload lpanel-nginx >/dev/null 2>&1 || systemctl restart lpanel-nginx >/dev/null 2>&1
    echo "  检测到旧服务正在运行，已平滑切换到新版本"
  fi
else
  echo "  未检测到 systemd，跳过服务注册（启停将直接管理 nginx 进程，不会开机自启）"
fi
echo "安装完成：$P（版本 $V）"
echo LP_INSTALL_OK
"#,
        v = version,
        MAIN_CONF_B64 = b64_encode(NGX_MAIN_CONF),
        DEFAULT_CONF_B64 = b64_encode(NGX_DEFAULT_CONF),
        UNIT_B64 = b64_encode(NGX_UNIT_CONF),
    )
}

#[tauri::command]
async fn nginx_latest_version(state: State<'_, AppState>) -> Result<String, String> {
    let out = exec_remote(state.inner(), r#"
PAGE=$( (curl -fsSL --max-time 6 https://nginx.org/en/download.html 2>/dev/null || wget -qO- -T 6 https://nginx.org/en/download.html 2>/dev/null) )
V=$(printf '%s' "$PAGE" | sed -n '/Stable version/,/Legacy version/p' | grep -o 'nginx-[0-9][0-9.]*\.tar\.gz' | head -1 | sed 's/^nginx-//; s/\.tar\.gz$//')
echo "LPVER=$V"
"#).await?;
    let v = out
        .lines()
        .find_map(|l| l.strip_prefix("LPVER="))
        .unwrap_or("")
        .trim()
        .to_string();
    if v.is_empty() {
        Err("未能获取最新稳定版版本号（服务器可能无法访问 nginx.org），可手动输入版本号".into())
    } else {
        Ok(v)
    }
}

/// 启动后台安装：脚本写到服务器上用 nohup 执行，进度通过 nginx_install_status 轮询日志获取
#[tauri::command]
async fn nginx_install(version: String, state: State<'_, AppState>) -> Result<String, String> {
    let v = version.trim().to_string();
    let ok = !v.is_empty() && v.len() <= 20 && v.chars().all(|c| c.is_ascii_digit() || c == '.');
    if !ok {
        return Err("版本号格式不合法（如 1.28.0）".into());
    }
    // 已有安装任务在跑则拒绝重复启动（[n] 技巧防止 pgrep 匹配到执行 shell 自身）
    let busy = exec_remote(state.inner(),
        "pgrep -f '/Lpanel/[n]ginx/nginx-install.sh' >/dev/null 2>&1 && echo yes || echo no").await?;
    if busy.trim() == "yes" {
        return Err("已有一项安装任务正在进行，请等待其完成".into());
    }
    let script = install_script(&v);
    let b64 = b64_encode(&script);
    // 第一步（前台）：建独立目录、写脚本文件、清空日志，确保落盘成功（echo __LP_OK__ 供 run_ok 校验）
    let write = format!(
        "mkdir -p /Lpanel/nginx && printf '%s' '{b}' | base64 -d > /Lpanel/nginx/nginx-install.sh && [ -s /Lpanel/nginx/nginx-install.sh ] && : > '{log}' && echo __LP_OK__",
        b = b64,
        log = NGX_INSTALL_LOG
    );
    run_ok(state.inner(), &write).await?;
    // 第二步：nohup 单独后台化（& 只作用于 nohup 一条命令），stdin 接 /dev/null 脱离 SSH 通道；
    // 等 1 秒后确认进程真的存在，否则把日志带回给前端
    let launch = format!(
        r#"nohup sh /Lpanel/nginx/nginx-install.sh </dev/null >> '{log}' 2>&1 &
sleep 1
if pgrep -f '/Lpanel/[n]ginx/nginx-install.sh' >/dev/null 2>&1; then
  echo __LP_OK__
else
  echo "安装进程未能启动，日志内容："
  tail -c 2000 '{log}' 2>/dev/null
  exit 1
fi"#,
        log = NGX_INSTALL_LOG
    );
    run_ok(state.inner(), &launch).await?;
    Ok("安装任务已启动".into())
}

/// 查询后台安装进度：running=脚本进程存在；done 时看日志末尾标记判断成败
#[derive(Serialize)]
struct InstallStatus {
    running: bool,
    success: bool,
    log_tail: String,
}

#[tauri::command]
async fn nginx_install_status(state: State<'_, AppState>) -> Result<InstallStatus, String> {
    let out = exec_remote(state.inner(), r#"
RUN=$(pgrep -f '/Lpanel/[n]ginx/nginx-install.sh' >/dev/null 2>&1 && echo yes || echo no)
LOG=$(tail -c 4000 /Lpanel/nginx/nginx-install.log 2>/dev/null)
echo "__LP_RUN__; $RUN"
echo "__LP_LOG__"
printf '%s' "$LOG"
"#).await?;
    let mut running = false;
    let mut log_tail = String::new();
    for part in out.split("__LP_") {
        let Some((key, val)) = part.split_once(';') else {
            // __LP_LOG__ 之后的整段是日志内容
            if part.starts_with("LOG__") { log_tail = part[5..].trim().to_string(); }
            continue;
        };
        match key {
            "RUN__" => running = val.trim() == "yes",
            _ => {}
        }
    }
    // 安装脚本用独立的 LP_INSTALL_OK/FAIL 标记（不能叫 __LP_*__，否则会被上面的 split 切碎）
    let success = log_tail.contains("LP_INSTALL_OK") && !log_tail.contains("LP_INSTALL_FAIL");
    // 把脚本自身的成功/失败标记从展示文本中清理掉
    let mut log_tail = log_tail
        .replace("LP_INSTALL_OK", if running { "" } else { "✅ 安装成功" })
        .replace("LP_INSTALL_FAIL", if running { "" } else { "❌ 安装失败" })
        .trim().to_string();
    // 进程没了但日志是空的：大概率是后台任务被 SSH 会话关闭杀死，给用户明确提示而不是"执行中..."
    if !running && log_tail.is_empty() {
        log_tail = "安装进程已退出且没有日志输出（后台任务可能被服务器提前终止）。请重新点击安装重试。".into();
    }
    Ok(InstallStatus { running, success, log_tail })
}

#[tauri::command]
async fn nginx_uninstall(state: State<'_, AppState>) -> Result<String, String> {
    let script = r#"
B=/Lpanel/nginx/sbin/nginx
if [ -f /etc/systemd/system/lpanel-nginx.service ] && command -v systemctl >/dev/null 2>&1; then
  systemctl stop lpanel-nginx >/dev/null 2>&1
  systemctl disable lpanel-nginx >/dev/null 2>&1
  rm -f /etc/systemd/system/lpanel-nginx.service
  systemctl daemon-reload >/dev/null 2>&1
else
  if [ -f /Lpanel/nginx/logs/nginx.pid ]; then
    pid=$(cat /Lpanel/nginx/logs/nginx.pid 2>/dev/null)
    "$B" -s quit >/dev/null 2>&1
    i=0
    while [ "$i" -lt 10 ] && [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; do sleep 1; i=$((i+1)); done
  fi
  pkill -f "/Lpanel/[n]ginx/sbin/nginx" 2>/dev/null
fi
if [ -d /Lpanel/nginx/conf ] && [ ! -d /Lpanel/nginx-conf-backup ]; then
  cp -a /Lpanel/nginx/conf /Lpanel/nginx-conf-backup
  echo "已备份配置到 /Lpanel/nginx-conf-backup"
fi
rm -rf /Lpanel/nginx
echo __LP_OK__
"#;
    run_ok(state.inner(), script).await?;
    Ok("nginx 已卸载（配置备份在 /Lpanel/nginx-conf-backup，/Lpanel/wwwroot 站点文件保留）".into())
}

/// 站点安全规则（参考宝塔默认站点模板裁剪，适配纯静态/无 PHP 的独立 nginx）。
/// 放在 server 块内、location / 之前；正则 location 优先于前缀 location，故能拦截敏感路径。
const SITE_SECURITY: &str = r#"    # ---- Lpanel 安全规则 ----
    # 隐藏文件与版本控制目录：禁止外部访问（.git/.env/.svn/.htaccess 等）
    location ~ /\.(?!well-known) {
        deny all;
    }
    # 证书验证目录例外放行；但禁止在其中放脚本/源码
    location ~ ^/\.well-known/.*\.(php|jsp|py|js|css|lua|sh|sql|bak|zip|tar|gz|rar|7z)$ {
        deny all;
    }
    # 常见备份、数据库、日志、源码包：一律 404，避免被下载
    location ~* \.(sql|sqlite|db|bak|old|orig|save|swp|zip|tar|tgz|gz|bz2|xz|rar|7z|log|ini|env|sh|py|jsp|asp|aspx)$ {
        return 404;
    }
    # 站内 404 页面：internal 禁止直接访问
    error_page 404 /404.html;
    location = /404.html {
        internal;
    }
    # 基础安全响应头
    add_header X-Content-Type-Options "nosniff" always;
    add_header X-Frame-Options "SAMEORIGIN" always;
    add_header Referrer-Policy "strict-origin-when-cross-origin" always;
"#;

/// 站点停用页：nginx return 的字符串用单引号包裹，HTML 内部只使用双引号
const SITE_STOPPED_PAGE: &str = r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>网站已经停止访问</title><style>body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#f6f8f7;color:#333;font-family:-apple-system,"Segoe UI","Microsoft YaHei",sans-serif}.box{text-align:center;padding:32px}h1{font-size:26px;color:#20a53a;margin:0 0 12px}p{font-size:14px;color:#888;margin:0}</style></head><body><div class="box"><h1>网站已经停止访问</h1><p>该站点已被管理员停止，请稍后再试。</p></div></body></html>"#;
const STOP_MARK_BEGIN: &str = "# LPANEL-STOP-BEGIN";
const STOP_MARK_END: &str = "# LPANEL-STOP-END";

/// 切换站点启停状态：只改元标记与停止块，保留用户在「配置文件」里的自定义内容
fn apply_site_status(conf: &str, running: bool) -> Result<String, String> {
    let mut lines: Vec<String> = conf.lines().map(|s| s.to_string()).collect();
    let status = if running { "running" } else { "stopped" };

    let mut meta_found = false;
    for line in lines.iter_mut() {
        if line.starts_with("# LPANEL-SITE ") {
            meta_found = true;
            if line.split_whitespace().any(|seg| seg.starts_with("status=")) {
                *line = line.split_whitespace()
                    .map(|seg| if seg.starts_with("status=") { status.to_string() } else { seg.to_string() })
                    .collect::<Vec<_>>().join(" ");
            } else {
                line.push_str(" status=");
                line.push_str(status);
            }
            break;
        }
    }
    if !meta_found { return Err("站点配置缺少 LPANEL-SITE 元标记，无法识别状态".into()); }

    // 先清除旧停止块，保证反复切换幂等（兼容手工编辑过的配置）
    while let Some(start) = lines.iter().position(|l| l.trim_start().starts_with(STOP_MARK_BEGIN)) {
        let end = lines[start + 1..].iter()
            .position(|l| l.trim_start().starts_with(STOP_MARK_END))
            .map(|i| start + 1 + i)
            .unwrap_or(start);
        lines.drain(start..=end);
    }

    if !running {
        let server_idx = lines.iter().position(|l| l.trim_start().starts_with("server {"))
            .ok_or("站点配置缺少 server 块")?;
        let at = server_idx + 1;
        lines.insert(at, STOP_MARK_BEGIN.to_string());
        lines.insert(at + 1, format!("    return 503 '{}';", SITE_STOPPED_PAGE));
        lines.insert(at + 2, STOP_MARK_END.to_string());
    }
    Ok(format!("{}\n", lines.join("\n")))
}

/// 生成站点 conf 内容（含 LPANEL-SITE 元标记），domains 已校验
fn site_conf(name: &str, kind: &str, domains: &[String], target: &str, host: &str, note: &str) -> String {
    let domains = domains.join(" ");
    let log = format!("{}/{}.access.log; error_log {}/{}.error.log;", LP_LOG_DIR, name, LP_LOG_DIR, name);
    if kind == "proxy" {
        format!(
            "# LPANEL-SITE name={n} status=running type=proxy target={t} note={note}\nserver {{\n    listen 80;\n    listen [::]:80;\n    server_name {d};\n\n{sec}\n    location / {{\n        proxy_pass {t};\n        proxy_set_header Host {h};\n        proxy_set_header X-Real-IP $remote_addr;\n        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n        proxy_set_header X-Forwarded-Proto $scheme;\n        proxy_http_version 1.1;\n        proxy_set_header Upgrade $http_upgrade;\n        proxy_set_header Connection \"upgrade\";\n    }}\n\n    access_log {log}\n}}\n",
            n = name, t = target, note = note, d = domains, h = host, log = log, sec = SITE_SECURITY
        )
    } else {
        format!(
            "# LPANEL-SITE name={n} status=running type=html target=- note={note}\nserver {{\n    listen 80;\n    listen [::]:80;\n    server_name {d};\n    root {r}/{n};\n    index index.html index.htm default.html default.htm;\n\n{sec}\n    location / {{\n        try_files $uri $uri/ =404;\n    }}\n\n    access_log {log}\n}}\n",
            n = name, note = note, d = domains, r = WWW_ROOT, log = log, sec = SITE_SECURITY
        )
    }
}

/// 写站点 conf（base64 传输）并重载 nginx
async fn write_site_conf_and_reload(state: &AppState, vdir: &str, name: &str, conf: &str) -> Result<(), String> {
    let path = format!("{}/lpanel_{}.conf", vdir, name);
    let script = format!(
        "mkdir -p '{v}' '{lp}/log' && printf '%s' '{b}' | base64 -d > '{p}' && {reload}",
        v = vdir, lp = LP_ROOT, b = b64_encode(conf), p = path, reload = reload_script()
    );
    run_ok(state, &script).await?;
    Ok(())
}

/// 校验独立版 nginx 已安装并返回 vhost 目录，未安装时报错
async fn need_vhost_dir(state: &AppState) -> Result<String, String> {
    let out = exec_remote(state, "[ -x /Lpanel/nginx/sbin/nginx ] && echo ok || echo no").await?;
    if out.trim() == "ok" {
        Ok(NGX_VHOST_DIR.to_string())
    } else {
        Err("Lpanel nginx 未安装，请先在网站页安装".into())
    }
}

#[derive(Serialize)]
struct SiteInfo {
    name: String,
    kind: String,      // html | proxy
    domains: Vec<String>,
    root: String,
    target: String,
    note: String,
    mtime: String,
    running: bool,     // 站点自身启停状态（与 nginx 服务状态独立）
    ssl: String,       // 已部署的证书名（空 = 未部署）
    https_only: bool,  // 强制 HTTPS
}

#[tauri::command]
async fn sites_list(state: State<'_, AppState>) -> Result<Vec<SiteInfo>, String> {
    let vdir = need_vhost_dir(state.inner()).await?;
    let script = format!(
        "for f in {v}/lpanel_*.conf; do if [ -f \"$f\" ]; then echo \"__LP_FILE__ $(basename \"$f\") $(date -r \"$f\" '+%Y-%m-%d %H:%M' 2>/dev/null)\"; cat \"$f\"; echo \"__LP_END__\"; fi; done; echo __LP_OK__",
        v = vdir
    );
    let out = exec_remote(state.inner(), &script).await?;
    if !out.contains("__LP_OK__") {
        return Err(if out.trim().is_empty() { "读取站点列表失败".into() } else { out.trim().to_string() });
    }

    let mut sites = Vec::new();
    for block in out.split("__LP_FILE__ ").skip(1) {
        let Some((header, body)) = block.split_once('\n') else { continue };
        let mut head = header.split_whitespace();
        let file = head.next().unwrap_or("");
        let mtime = head.next().unwrap_or("--");
        let name = file.strip_prefix("lpanel_").unwrap_or(file).strip_suffix(".conf").unwrap_or(file).to_string();

        let mut kind = "html".to_string();
        let mut target = String::new();
        let mut note = String::new();
        let mut running = true; // 旧配置没有 status 字段，按运行中处理
        let mut ssl = String::new();
        let mut https_only = false;
        let mut domains = Vec::new();
        for line in body.lines() {
            if let Some(meta) = line.strip_prefix("# LPANEL-SITE ") {
                for seg in meta.split_whitespace() {
                    if let Some(v) = seg.strip_prefix("type=") { kind = v.to_string(); }
                    if let Some(v) = seg.strip_prefix("target=") { if v != "-" { target = v.to_string(); } }
                    if let Some(v) = seg.strip_prefix("status=") { running = v != "stopped"; }
                    if let Some(v) = seg.strip_prefix("ssl=") { if v != "-" { ssl = v.to_string(); } }
                    if let Some(v) = seg.strip_prefix("https=") { https_only = v == "on"; }
                }
                if let Some(i) = meta.find("note=") { note = meta[i + 5..].to_string(); }
            } else if line.trim_start().starts_with("server_name") {
                domains = line
                    .trim()
                    .trim_end_matches(';')
                    .split_whitespace()
                    .skip(1)
                    .map(|s| s.to_string())
                    .collect();
            }
        }
        let root = if kind == "html" { format!("{}/{}", WWW_ROOT, name) } else { String::new() };
        // 旧配置无 ssl= 元标记时，回退检测 LPANEL-SSL 标记块
        if ssl.is_empty() && body.contains("# LPANEL-SSL-BEGIN") { ssl = "?".to_string(); }
        sites.push(SiteInfo { name, kind, domains, root, target, note, mtime: mtime.to_string(), running, ssl, https_only });
    }
    Ok(sites)
}

/// HTML 项目占位首页
const SITE_INDEX_HTML: &str = r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>网站创建成功</title>
<style>
  body { font-family: -apple-system, "Segoe UI", sans-serif; display: flex; align-items: center; justify-content: center; min-height: 100vh; margin: 0; background: #f6f8f7; color: #333; }
  .box { text-align: center; }
  h1 { color: #20a53a; font-size: 28px; }
  p { color: #888; }
</style>
</head>
<body>
  <div class="box">
    <h1>网站创建成功</h1>
    <p>这是 Lpanel 生成的默认页面，请上传你的网站内容到对应目录。</p>
  </div>
</body>
</html>
"#;

#[tauri::command]
async fn site_add_html(
    name: String,
    domains: String,
    note: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_site_name(&name)?;
    let domains = valid_domains(&domains)?;
    let note = clean_note(&note);
    let vdir = need_vhost_dir(state.inner()).await?;
    let conf = site_conf(&name, "html", &domains, "", "", &note);
    let root = format!("{}/{}", WWW_ROOT, name);
    let index_b64 = b64_encode(SITE_INDEX_HTML);
    let conf_b64 = b64_encode(&conf);
    let conf_path = format!("{}/lpanel_{}.conf", vdir, name);
    let script = format!(
        "mkdir -p '{v}' '{lp}/log' '{root}' && printf '%s' '{c}' | base64 -d > '{p}' && if [ ! -f '{root}/index.html' ]; then printf '%s' '{i}' | base64 -d > '{root}/index.html'; fi && {reload}",
        v = vdir, lp = LP_ROOT, root = root, c = conf_b64, p = conf_path, i = index_b64, reload = reload_script()
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("HTML 项目 {} 创建成功，根目录 {}", name, root))
}

#[tauri::command]
async fn site_add_proxy(
    name: String,
    domains: String,
    target: String,
    host_header: String,
    note: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_site_name(&name)?;
    let domains = valid_domains(&domains)?;
    valid_target(&target)?;
    valid_host_header(&host_header)?;
    let note = clean_note(&note);
    let vdir = need_vhost_dir(state.inner()).await?;
    let conf = site_conf(&name, "proxy", &domains, &target, &host_header, &note);
    write_site_conf_and_reload(state.inner(), &vdir, &name, &conf).await?;
    Ok(format!("反向代理 {} 创建成功 → {}", name, target))
}

#[tauri::command]
async fn site_delete(
    name: String,
    remove_root: bool,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_site_name(&name)?;
    let vdir = need_vhost_dir(state.inner()).await?;
    let root_cmd = if remove_root {
        format!(" && rm -rf '{}/{}/'", WWW_ROOT, name)
    } else {
        String::new()
    };
    let script = format!(
        "rm -f '{v}/lpanel_{n}.conf' '{v}/lpanel_{n}.proxy.json'{root_cmd} && {reload}",
        v = vdir, n = name, root_cmd = root_cmd, reload = reload_script()
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("站点 {} 已删除{}", name, if remove_root { "（含根目录）" } else { "" }))
}

/// 设置站点运行/停止状态。停用后访问显示「网站已经停止访问」，配置保留，随时可恢复
#[tauri::command]
async fn site_set_status(
    name: String,
    running: bool,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_site_name(&name)?;
    let vdir = need_vhost_dir(state.inner()).await?;
    let path = format!("{}/lpanel_{}.conf", vdir, name);
    let out = exec_remote(
        state.inner(),
        &format!("cat '{p}' 2>/dev/null || echo __LP_MISSING__", p = path),
    ).await?;
    if out.contains("__LP_MISSING__") {
        return Err(format!("站点 {} 的配置文件不存在", name));
    }
    let conf = apply_site_status(&out, running)?;
    // 先备份，nginx -t 失败立即还原，避免错误配置把整个 nginx 带挂
    let script = format!(
        "cp -f '{p}' '{p}.lpanel-status-bak' && printf '%s' '{b}' | base64 -d > '{p}' && if ! /Lpanel/nginx/sbin/nginx -t >/dev/null 2>&1; then cp -f '{p}.lpanel-status-bak' '{p}'; echo 'nginx 配置校验失败，已还原原配置'; /Lpanel/nginx/sbin/nginx -t 2>&1 | tail -3; exit 1; fi && {reload}",
        p = path, b = b64_encode(&conf), reload = reload_script()
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("站点 {} 已{}", name, if running { "启用" } else { "停用" }))
}

// ---------------------------------------------------------------- SSL 证书夹与站点部署
// 证书存 /Lpanel/ssl/<名称>.pem/.key；部署通过 LPANEL-SSL 标记块注入站点 conf，
// 与启停、反向代理的标记段互不干扰。

const SSL_DIR: &str = "/Lpanel/ssl";
const SSL_MARK_BEGIN: &str = "# LPANEL-SSL-BEGIN";
const SSL_MARK_END: &str = "# LPANEL-SSL-END";

/// 证书名称校验（避免路径与 shell 注入）；允许点号以支持用域名作证书名（ACME 签发）
fn valid_cert_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty() && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
        && !name.starts_with('.') && !name.ends_with('.');
    if ok { Ok(()) } else { Err("证书名称只能包含字母、数字、下划线、连字符、点号（1~64 位，不以点开头/结尾）".into()) }
}

fn ssl_paths(name: &str) -> (String, String) {
    (format!("{}/{}.pem", SSL_DIR, name), format!("{}/{}.key", SSL_DIR, name))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CertInfo {
    name: String,
    domains: Vec<String>,  // SAN 列表（无 SAN 时取 CN）
    issuer: String,
    not_before: String,
    not_after: String,
    left_days: i64,        // 距到期天数（向上取整），已过期为 0
    expired: bool,         // 服务器端计算，避免客户端时钟/日期解析差异
}

#[tauri::command]
async fn ssl_cert_list(state: State<'_, AppState>) -> Result<Vec<CertInfo>, String> {
    let script = format!(
        r#"mkdir -p '{d}'
now=$(date +%s)
for f in '{d}'/*.pem; do
  [ -e "$f" ] || continue
  n=$(basename "$f" .pem)
  if ! openssl x509 -in "$f" -noout >/dev/null 2>&1; then echo "__LP_CERT__; $n;;;;;0"; continue; fi
  st=$(openssl x509 -in "$f" -noout -startdate 2>/dev/null | cut -d= -f2-)
  en=$(openssl x509 -in "$f" -noout -enddate 2>/dev/null | cut -d= -f2-)
  is=$(openssl x509 -in "$f" -noout -issuer 2>/dev/null | sed -n 's/.*CN *= *\\([^,]*\\).*/\\1/p')
  dn=$(openssl x509 -in "$f" -noout -ext subjectAltName 2>/dev/null | tr ',\\t' '\\n\\n' | sed -n 's/ *DNS://p' | tr '\\n' ' ')
  [ -z "$dn" ] && dn=$(openssl x509 -in "$f" -noout -subject 2>/dev/null | sed -n 's/.*CN *= *\\([^,]*\\).*/\\1/p')
  ep=$(date -d "$en" +%s 2>/dev/null || echo 0)
  echo "__LP_CERT__; $n; $st; $en; $is; $dn; $ep"
done
echo __LP_OK__"#,
        d = SSL_DIR
    );
    let out = exec_remote(state.inner(), &script).await?;
    if !out.contains("__LP_OK__") { return Err("读取证书列表失败".into()); }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let mut list = Vec::new();
    for line in out.lines() {
        let Some(rest) = line.strip_prefix("__LP_CERT__; ") else { continue };
        // 6 个字段：名称;起始;到期;颁发者;域名;到期epoch（无效 pem 时 epoch 为 0）
        let segs: Vec<&str> = rest.splitn(7, ';').map(|s| s.trim()).collect();
        if segs.len() < 6 { continue; }
        let ep: i64 = segs[5].parse().unwrap_or(0);
        let invalid = ep == 0;
        let expired = ep > 0 && ep <= now;
        let left_days = if ep <= now { 0 } else { ((ep - now) + 86399) / 86400 };
        list.push(CertInfo {
            name: segs[0].to_string(),
            domains: segs[4].split_whitespace().map(|s| s.to_string()).collect(),
            issuer: if invalid { "pem 无效".to_string() } else { segs[3].to_string() },
            not_before: segs[1].to_string(),
            not_after: segs[2].to_string(),
            left_days,
            expired,
        });
    }
    Ok(list)
}

#[tauri::command]
async fn ssl_cert_add(
    name: String,
    cert_pem: String,
    key_pem: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_cert_name(&name)?;
    if !cert_pem.contains("-----BEGIN CERTIFICATE-----") { return Err("证书(PEM)内容无效：缺少 BEGIN CERTIFICATE".into()); }
    if !key_pem.contains("PRIVATE KEY") { return Err("私钥(KEY)内容无效".into()); }
    let (pem, key) = ssl_paths(&name);
    let script = format!(
        r#"mkdir -p '{d}' && printf '%s' '{kb}' | base64 -d > /tmp/lpanel-ssl-k && printf '%s' '{cb}' | base64 -d > /tmp/lpanel-ssl-c && \
openssl x509 -in /tmp/lpanel-ssl-c -noout >/dev/null 2>&1 || {{ rm -f /tmp/lpanel-ssl-c /tmp/lpanel-ssl-k; echo '证书(PEM)格式无效'; exit 1; }} && \
openssl pkey -in /tmp/lpanel-ssl-k -noout >/dev/null 2>&1 || {{ rm -f /tmp/lpanel-ssl-c /tmp/lpanel-ssl-k; echo '私钥(KEY)格式无效'; exit 1; }} && \
a=$(openssl x509 -in /tmp/lpanel-ssl-c -pubkey -noout 2>/dev/null | openssl md5 | awk '{{print $NF}}') && \
b=$(openssl pkey -in /tmp/lpanel-ssl-k -pubout 2>/dev/null | openssl md5 | awk '{{print $NF}}') && \
[ -n "$a" ] && [ "$a" = "$b" ] || {{ rm -f /tmp/lpanel-ssl-c /tmp/lpanel-ssl-k; echo '私钥与证书不匹配'; exit 1; }} && \
mv -f /tmp/lpanel-ssl-c '{pem}' && mv -f /tmp/lpanel-ssl-k '{key}' && rm -f /tmp/lpanel-ssl-c /tmp/lpanel-ssl-k && echo __LP_OK__"#,
        d = SSL_DIR, kb = b64_encode(&key_pem), cb = b64_encode(&cert_pem), pem = pem, key = key
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("证书 {} 已保存到证书夹", name))
}

#[tauri::command]
async fn ssl_cert_delete(names: Vec<String>, state: State<'_, AppState>) -> Result<String, String> {
    if names.is_empty() { return Err("请选择要删除的证书".into()); }
    if names.len() > 50 { return Err("一次最多删除 50 个证书".into()); }
    for n in &names { valid_cert_name(n)?; }
    let vdir = need_vhost_dir(state.inner()).await?;
    // 单脚本批量处理：被站点引用的跳过（避免 nginx 起不来），其余删除并清理 acme.sh 续签记录
    let script = format!(
        r#"printf '%s' '{b}' | base64 -d | while IFS= read -r n; do
  [ -z "$n" ] && continue
  if grep -qsF '{d}/'"$n"'.pem' '{v}'/*.conf 2>/dev/null; then
    echo "__LP_SKIP__; $n"
  else
    rm -f '{d}/'"$n"'.pem' '{d}/'"$n"'.key'
    if [ -f /Lpanel/acme/acme.sh ]; then /Lpanel/acme/acme.sh --remove --home /Lpanel/acme -d "$n" >/dev/null 2>&1; fi
    echo "__LP_DEL__; $n"
  fi
done
echo __LP_OK__"#,
        b = b64_encode(&names.join("\n")), d = SSL_DIR, v = vdir
    );
    let out = exec_remote(state.inner(), &script).await?;
    if !out.contains("__LP_OK__") { return Err("删除证书失败".into()); }
    let mut deleted = Vec::new();
    let mut skipped = Vec::new();
    for line in out.lines() {
        if let Some(n) = line.strip_prefix("__LP_DEL__; ") { deleted.push(n.trim().to_string()); }
        if let Some(n) = line.strip_prefix("__LP_SKIP__; ") { skipped.push(n.trim().to_string()); }
    }
    if deleted.is_empty() {
        return Err(format!("没有证书被删除：{} 均被站点引用，请先在站点 SSL 设置里关闭 SSL", skipped.join("、")));
    }
    let mut msg = format!("已删除 {} 个证书", deleted.len());
    if !skipped.is_empty() {
        msg.push_str(&format!("；{} 个正被站点使用已跳过：{}", skipped.len(), skipped.join("、")));
    }
    Ok(msg)
}

/// 读取证书内容（供前端粘贴回显与下载），用标记分段
#[tauri::command]
async fn ssl_cert_read(name: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_cert_name(&name)?;
    let (pem, key) = ssl_paths(&name);
    let script = format!(
        "[ -f '{pem}' ] || {{ echo '证书不存在'; exit 1; }}; echo __LP_PEM__; cat '{pem}'; echo __LP_KEY__; cat '{key}'; echo __LP_END__",
        pem = pem, key = key
    );
    let out = exec_remote(state.inner(), &script).await?;
    if !out.contains("__LP_END__") { return Err(out.trim().to_string()); }
    Ok(out)
}

/// 生成站点 SSL 标记块（443 监听 + 证书路径 + 可选强制 HTTPS 跳转）
fn ssl_block(cert: &str, https_only: bool) -> String {
    let (pem, key) = ssl_paths(cert);
    let mut s = format!("{}\n", SSL_MARK_BEGIN);
    s.push_str("    listen 443 ssl;\n");
    s.push_str("    listen [::]:443 ssl;\n");
    s.push_str(&format!("    ssl_certificate {};\n", pem));
    s.push_str(&format!("    ssl_certificate_key {};\n", key));
    s.push_str("    ssl_protocols TLSv1.2 TLSv1.3;\n");
    s.push_str("    ssl_ciphers HIGH:!aNULL:!MD5;\n");
    s.push_str("    ssl_prefer_server_ciphers on;\n");
    s.push_str("    ssl_session_cache shared:SSL:10m;\n");
    s.push_str("    ssl_session_timeout 10m;\n");
    if https_only {
        s.push_str("    if ($scheme = http) { return 301 https://$host$request_uri; }\n");
    }
    s.push_str(SSL_MARK_END);
    s
}

/// 更新 LPANEL-SITE 元标记里的单个 token（存在则替换，否则追加）
fn set_meta_token(line: &str, key: &str, value: &str) -> String {
    let prefix = format!("{}=", key);
    let updated: Vec<String> = line.split_whitespace()
        .map(|seg| if seg.starts_with(&prefix) { format!("{}{}", prefix, value) } else { seg.to_string() })
        .collect();
    let mut out = updated.join(" ");
    if !line.split_whitespace().any(|seg| seg.starts_with(&prefix)) {
        out.push(' ');
        out.push_str(&prefix);
        out.push_str(value);
    }
    out
}

/// 应用 SSL 变更到站点 conf：cert 为 None 表示关闭 SSL（移除标记块）
fn apply_ssl(conf: &str, cert: Option<&str>, https_only: bool) -> Result<String, String> {
    let mut lines: Vec<String> = conf.lines().map(|s| s.to_string()).collect();

    // 元标记：ssl=/https=
    let meta_val = cert.unwrap_or("-");
    let mut meta_found = false;
    for line in lines.iter_mut() {
        if line.starts_with("# LPANEL-SITE ") {
            meta_found = true;
            *line = set_meta_token(line, "ssl", meta_val);
            *line = set_meta_token(line, "https", if https_only { "on" } else { "off" });
            break;
        }
    }
    if !meta_found { return Err("站点配置缺少 LPANEL-SITE 元标记，无法识别".into()); }

    // 清除旧 SSL 块（幂等）
    while let Some(start) = lines.iter().position(|l| l.trim_start().starts_with(SSL_MARK_BEGIN)) {
        let end = lines[start + 1..].iter()
            .position(|l| l.trim_start().starts_with(SSL_MARK_END))
            .map(|i| start + 1 + i)
            .unwrap_or(start);
        lines.drain(start..=end);
    }

    // 部署：插到 server { 之后
    if let Some(cert) = cert {
        let pos = lines.iter().position(|l| l.trim_start().starts_with("server {"))
            .ok_or("站点配置中找不到 server 块")?;
        let block: Vec<String> = ssl_block(cert, https_only).lines().map(|s| s.to_string()).collect();
        lines.splice(pos + 1..pos + 1, block);
    }
    Ok(lines.join("\n") + "\n")
}

/// 读取站点 conf（返回路径与内容），供 SSL 部署复用
async fn fetch_site_conf(state: &AppState, name: &str) -> Result<(String, String), String> {
    let vdir = need_vhost_dir(state).await?;
    let path = format!("{}/lpanel_{}.conf", vdir, name);
    let out = exec_remote(state, &format!("cat '{p}' 2>/dev/null || echo __LP_MISSING__", p = path)).await?;
    if out.contains("__LP_MISSING__") { return Err(format!("站点 {} 的配置文件不存在", name)); }
    Ok((path, out))
}

/// 写回站点 conf：备份 -> 写入 -> nginx -t 失败还原 -> reload
async fn write_site_conf_checked(state: &AppState, path: &str, conf: &str) -> Result<(), String> {
    let script = format!(
        "cp -f '{p}' '{p}.lpanel-ssl-bak' && printf '%s' '{b}' | base64 -d > '{p}' && if ! /Lpanel/nginx/sbin/nginx -t >/dev/null 2>&1; then cp -f '{p}.lpanel-ssl-bak' '{p}'; echo 'nginx 配置校验失败，已还原原配置'; /Lpanel/nginx/sbin/nginx -t 2>&1 | tail -3; exit 1; fi && {reload}",
        p = path, b = b64_encode(conf), reload = reload_script()
    );
    run_ok(state, &script).await?;
    Ok(())
}

#[tauri::command]
async fn site_ssl_deploy(
    name: String,
    cert_name: String,
    force_https: bool,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_site_name(&name)?;
    valid_cert_name(&cert_name)?;
    let (pem, key) = ssl_paths(&cert_name);
    let check = exec_remote(
        state.inner(),
        &format!("[ -f '{pem}' ] && [ -f '{key}' ] && echo ok || echo missing", pem = pem, key = key),
    ).await?;
    if !check.contains("ok") { return Err(format!("证书 {} 不存在于证书夹", cert_name)); }
    let (path, conf) = fetch_site_conf(state.inner(), &name).await?;
    let new = apply_ssl(&conf, Some(&cert_name), force_https)?;
    write_site_conf_checked(state.inner(), &path, &new).await?;
    Ok(format!("证书 {} 已部署到站点 {}{}", cert_name, name,
        if force_https { "（强制 HTTPS）" } else { "" }))
}

#[tauri::command]
async fn site_ssl_close(name: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_site_name(&name)?;
    let (path, conf) = fetch_site_conf(state.inner(), &name).await?;
    let new = apply_ssl(&conf, None, false)?;
    write_site_conf_checked(state.inner(), &path, &new).await?;
    Ok(format!("站点 {} 已关闭 SSL", name))
}

// ---------- ACME 免费证书申请（acme.sh + Let's Encrypt） ----------
// acme.sh 装在 /Lpanel/acme，签发任务脚本后台执行，进度走 acme-issue.log 轮询；
// --install-cert 落盘到 /Lpanel/ssl 并注册 reloadcmd，acme.sh 自带的 cron 在到期前
// 自动续签（续签后按记录的路径重新写证书并 reload nginx）。

const ACME_HOME: &str = "/Lpanel/acme";
const ACME_TASK: &str = "/Lpanel/acme/issue-cert.sh";
const ACME_LOG: &str = "/Lpanel/ssl/acme-issue.log";
const ACME_MARK_BEGIN: &str = "# LPANEL-ACME-BEGIN";
const ACME_MARK_END: &str = "# LPANEL-ACME-END";
const ACME_TASK_PGREP: &str = "/Lpanel/[a]cme/issue-cert.sh";

/// ACME 域名校验：普通域名（HTTP 验证不支持泛域名与特殊字符）
fn valid_acme_domain(d: &str) -> Result<(), String> {
    let ok = !d.is_empty() && d.len() <= 253
        && d.chars().all(|c| c.is_ascii_alphanumeric() || " .-_".contains(c))
        && !d.starts_with('.') && !d.ends_with('.') && !d.contains("..")
        && d.contains('.');
    if ok { Ok(()) } else { Err(format!("域名格式不合法：{}（需如 example.com）", d)) }
}

/// 代理站点没有本地 root，注入 /.well-known/acme-challenge 的 location 指到站点 webroot；
/// HTML 站点根目录本身就能服务挑战文件，无需注入。幂等。
fn apply_acme_location(conf: &str, site: &str) -> String {
    if conf.contains(ACME_MARK_BEGIN) { return conf.to_string(); }
    let proxy = conf.lines().any(|l| {
        l.starts_with("# LPANEL-SITE ") && l.split_whitespace().any(|s| s == "type=proxy")
    });
    if !proxy { return conf.to_string(); }
    let Some(pos) = conf.lines().position(|l| l.trim_start().starts_with("server {")) else {
        return conf.to_string();
    };
    let block = format!(
        "{}\n    location ^~ /.well-known/acme-challenge/ {{\n        root {}/{};\n        try_files $uri =404;\n    }}\n{}\n",
        ACME_MARK_BEGIN, WWW_ROOT, site, ACME_MARK_END
    );
    let mut lines: Vec<String> = conf.lines().map(|s| s.to_string()).collect();
    let block: Vec<String> = block.lines().map(|s| s.to_string()).collect();
    lines.splice(pos + 1..pos + 1, block);
    lines.join("\n") + "\n"
}

/// 生成签发任务脚本：装 acme.sh → --issue（webroot 验证）→ --install-cert 到证书夹
fn acme_issue_script(site: &str, domains: &[String], email: &str) -> String {
    let ds: String = domains.iter().map(|d| format!("-d {} ", d)).collect();
    let ds_display = domains.join(" ");
    let email_install = if email.is_empty() { String::new() }
        else { format!(" --accountemail {}", email) };
    let email_update = if email.is_empty() { String::new() }
        else { format!(" && $A --home {} --updateaccount --accountemail {} >/dev/null 2>&1", ACME_HOME, email) };
    format!(
        r#"#!/bin/sh
A={acme}/acme.sh
ROOT={www}/{site}
CERT_NAME={main}
mkdir -p "$ROOT" {ssl_dir}
if [ ! -f "$A" ]; then
  echo "[1/3] 安装 acme.sh（自带定时任务，到期前自动续签）..."
  T=$(mktemp -d)
  curl -sL https://github.com/acmesh-official/acme.sh/archive/master.tar.gz | tar xz -C "$T" || {{ echo LP_ISSUE_FAIL; echo "下载 acme.sh 失败：检查服务器能否访问 github"; exit 1; }}
  cd "$T"/*acme.sh* && ./acme.sh --install --home {acme}{email_install} >/dev/null || {{ echo LP_ISSUE_FAIL; echo "acme.sh 安装失败"; exit 1; }}
  cd / && rm -rf "$T"
else
  echo "[1/3] acme.sh 已安装"{email_update}
fi
echo "[2/3] 申请证书（HTTP 文件验证，域名：{ds_display}）..."
"$A" --issue --home {acme} {ds}-w "$ROOT" --server letsencrypt || {{ echo LP_ISSUE_FAIL; exit 1; }}
echo "[3/3] 保存到证书夹 {ssl_dir} 并注册自动续签..."
"$A" --install-cert --home {acme} -d "$CERT_NAME" \
  --fullchain-file "{ssl_dir}/$CERT_NAME.pem" \
  --key-file "{ssl_dir}/$CERT_NAME.key" \
  --reloadcmd "systemctl reload lpanel-nginx >/dev/null 2>&1 || {ngx}/sbin/nginx -s reload >/dev/null 2>&1" || {{ echo LP_ISSUE_FAIL; exit 1; }}
echo LP_ISSUE_OK"#,
        acme = ACME_HOME, www = WWW_ROOT, site = site,
        main = domains[0], ds = ds, ds_display = ds_display,
        ssl_dir = SSL_DIR, email_install = email_install, email_update = email_update,
        ngx = "/Lpanel/nginx"
    )
}

#[tauri::command]
async fn ssl_cert_issue(
    site: String,
    domains: String,
    email: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_site_name(&site)?;
    let list = valid_domains(&domains)?;
    for d in &list {
        valid_acme_domain(d)?;
        if d.contains('*') { return Err("泛域名（*.xxx.com）需要 DNS 验证，暂不支持，请使用普通域名".into()); }
    }
    if list.len() > 5 { return Err("一次最多申请 5 个域名（第一个为主域名，即证书名称）".into()); }
    let email = email.trim().to_string();
    if !email.is_empty()
        && (!email.contains('@') || email.len() > 100 || email.chars().any(|c| !c.is_ascii_graphic()))
    {
        return Err("邮箱格式不合法".into());
    }
    // 已有任务在跑则拒绝重复启动
    let busy = exec_remote(state.inner(),
        &format!("pgrep -f '{p}' >/dev/null 2>&1 && echo yes || echo no", p = ACME_TASK_PGREP)).await?;
    if busy.trim() == "yes" { return Err("已有一项证书申请/续签任务正在进行，请等待其完成".into()); }
    // 代理站点注入 ACME 挑战 location（幂等，带 nginx -t 校验回滚）
    let (path, conf) = fetch_site_conf(state.inner(), &site).await?;
    let new_conf = apply_acme_location(&conf, &site);
    if new_conf != conf {
        write_site_conf_checked(state.inner(), &path, &new_conf).await?;
    }
    // 写任务脚本（前台落盘）+ nohup 后台执行（复用 nginx 安装的两步模式）
    let script = acme_issue_script(&site, &list, &email);
    let b64 = b64_encode(&script);
    let write = format!(
        "mkdir -p {a} {ssl_dir} && printf '%s' '{b}' | base64 -d > '{task}' && [ -s '{task}' ] && : > '{log}' && echo __LP_OK__",
        a = ACME_HOME, ssl_dir = SSL_DIR, b = b64, task = ACME_TASK, log = ACME_LOG
    );
    run_ok(state.inner(), &write).await?;
    let launch = format!(
        r#"nohup sh '{task}' </dev/null >> '{log}' 2>&1 &
sleep 1
if pgrep -f '{p}' >/dev/null 2>&1; then
  echo __LP_OK__
else
  echo "申请任务未能启动，日志内容："
  tail -c 2000 '{log}' 2>/dev/null
  exit 1
fi"#,
        task = ACME_TASK, log = ACME_LOG, p = ACME_TASK_PGREP
    );
    run_ok(state.inner(), &launch).await?;
    Ok("证书申请任务已启动".into())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AcmeEntry {
    main_domain: String,
    ca: String,
    created: String,
    renew: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AcmeStatus {
    installed: bool,       // acme.sh 是否已安装
    cron_ok: bool,         // 续签定时任务是否已注册
    running: bool,         // 是否有申请/续签任务进行中
    success: bool,
    log_tail: String,
    entries: Vec<AcmeEntry>, // 续签记录列表
}

#[tauri::command]
async fn ssl_acme_status(state: State<'_, AppState>) -> Result<AcmeStatus, String> {
    let out = exec_remote(state.inner(), &format!(r#"
A={acme}/acme.sh
echo "__LP_INST__; $([ -f "$A" ] && echo yes || echo no)"
echo "__LP_CRON__; $(crontab -l 2>/dev/null | grep -q '{pgrep_home}' && echo yes || echo no)"
pgrep -f '{pgrep_task}' >/dev/null 2>&1 && echo "__LP_RUN__; yes" || echo "__LP_RUN__; no"
echo "__LP_LOG__"
tail -c 4000 {log} 2>/dev/null
echo "__LP_LIST__"
[ -f "$A" ] && "$A" --list --home {acme} 2>/dev/null
echo __LP_DONE__"#,
        acme = ACME_HOME, log = ACME_LOG,
        pgrep_home = "/Lpanel/[a]cme", pgrep_task = ACME_TASK_PGREP)).await?;
    let mut installed = false;
    let mut cron_ok = false;
    let mut running = false;
    let mut log_tail = String::new();
    let mut entries_str = String::new();
    for part in out.split("__LP_") {
        if let Some((key, val)) = part.split_once(';') {
            match key {
                "INST__" => installed = val.trim() == "yes",
                "CRON__" => cron_ok = val.trim() == "yes",
                "RUN__" => running = val.trim() == "yes",
                _ => {}
            }
            continue;
        }
        if part.starts_with("LOG__") { log_tail = part[5..].trim().to_string(); }
        else if part.starts_with("LIST__") { entries_str = part[6..].trim().to_string(); }
    }
    let success = log_tail.contains("LP_ISSUE_OK") && !log_tail.contains("LP_ISSUE_FAIL");
    let log_tail = log_tail
        .replace("LP_ISSUE_OK", if running { "" } else { "✅ 签发成功" })
        .replace("LP_ISSUE_FAIL", if running { "" } else { "❌ 签发失败" });
    // 首行为表头，列位置动态定位（不同版本 acme.sh 列数可能不同，如 Profile 列）
    let mut entries = Vec::new();
    let mut lines = entries_str.lines();
    if let Some(header) = lines.next() {
        let cols: Vec<&str> = header.split_whitespace().collect();
        let idx = |name: &str| cols.iter().position(|c| *c == name).unwrap_or(usize::MAX);
        let (i_main, i_ca, i_cr, i_re) = (idx("Main_Domain"), idx("CA"), idx("Created"), idx("Renew"));
        for line in lines {
            let f: Vec<&str> = line.split_whitespace().collect();
            let need = i_main.max(i_ca).max(i_cr).max(i_re);
            if need == usize::MAX || f.len() <= need { continue; }
            entries.push(AcmeEntry {
                main_domain: f[i_main].to_string(),
                ca: f[i_ca].to_string(),
                created: f[i_cr].to_string(),
                renew: f[i_re].to_string(),
            });
        }
    }
    Ok(AcmeStatus { installed, cron_ok, running, success, log_tail, entries })
}

/// 立即续签（--force 强制重签；acme.sh 会按签发时记录的路径重写证书并 reload nginx）
#[tauri::command]
async fn ssl_acme_renew(main_domain: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_acme_domain(&main_domain)?;
    let busy = exec_remote(state.inner(),
        &format!("pgrep -f '{p}' >/dev/null 2>&1 && echo yes || echo no", p = ACME_TASK_PGREP)).await?;
    if busy.trim() == "yes" { return Err("已有一项证书申请/续签任务正在进行，请等待其完成".into()); }
    let script = format!(
        r#"#!/bin/sh
/Lpanel/acme/acme.sh --renew --home {acme} -d {d} --force || {{ echo LP_ISSUE_FAIL; exit 1; }}
echo LP_ISSUE_OK"#,
        acme = ACME_HOME, d = main_domain
    );
    let b64 = b64_encode(&script);
    let write = format!(
        "mkdir -p {a} {ssl_dir} && printf '%s' '{b}' | base64 -d > '{task}' && : > '{log}' && echo __LP_OK__",
        a = ACME_HOME, ssl_dir = SSL_DIR, b = b64, task = ACME_TASK, log = ACME_LOG
    );
    run_ok(state.inner(), &write).await?;
    let launch = format!(
        r#"nohup sh '{task}' </dev/null >> '{log}' 2>&1 &
sleep 1
if pgrep -f '{p}' >/dev/null 2>&1; then echo __LP_OK__
else echo "续签任务未能启动，日志内容："; tail -c 2000 '{log}' 2>/dev/null; exit 1; fi"#,
        task = ACME_TASK, log = ACME_LOG, p = ACME_TASK_PGREP
    );
    run_ok(state.inner(), &launch).await?;
    Ok("续签任务已启动".into())
}

// ---------------------------------------------------------------- HTML 站点的路径级反向代理
// 与「反向代理站点」（整站代理）不同：这里给 HTML 站点增加 /api/ 这类路径转发规则。
// 规则元数据存独立 JSON，nginx location 块通过标记段注入站点 conf，避免手工解析用户配置。

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")] // Tauri 只转换顶层参数名，嵌套结构体字段需显式 camelCase 与前端对齐
struct ProxyReplace {
    from: String,
    to: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ProxyRule {
    name: String,
    enabled: bool,
    cache: bool,
    advanced: bool,
    cache_minutes: u32,
    path: String,
    target: String,
    host: String,
    replacements: Vec<ProxyReplace>,
}

const PROXY_MARK_BEGIN: &str = "# LPANEL-PROXY-BEGIN";
const PROXY_MARK_END: &str = "# LPANEL-PROXY-END";

fn proxy_json_path(name: &str) -> String {
    format!("{}/lpanel_{}.proxy.json", NGX_VHOST_DIR, name)
}

/// 代理目录：必须以 / 开头，只允许 URL 安全字符，禁止 .. 与 //
fn valid_proxy_path(path: &str) -> Result<(), String> {
    let ok = path.starts_with('/')
        && path.len() <= 200
        && path.chars().all(|c| c.is_ascii_alphanumeric() || "/._~-%".contains(c))
        && !path.contains("..")
        && !path.contains("//");
    if ok { Ok(()) } else { Err(format!("代理目录不合法：{}（需以 / 开头，如 /api/）", path)) }
}

/// nginx 单引号字符串转义
fn ngx_quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

fn proxy_rule_conf(rule: &ProxyRule) -> String {
    if !rule.enabled { return String::new(); }
    let mut s = String::new();
    let prefix = if rule.advanced { "^~ " } else { "" };
    s.push_str(&format!("    # LPANEL-PROXY-RULE {}\n", rule.name));
    s.push_str(&format!("    location {}{} {{\n", prefix, rule.path));
    s.push_str(&format!("        proxy_pass {};\n", rule.target));
    s.push_str(&format!("        proxy_set_header Host {};\n", rule.host));
    s.push_str("        proxy_set_header X-Real-IP $remote_addr;\n");
    s.push_str("        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n");
    s.push_str("        proxy_set_header REMOTE-HOST $remote_addr;\n");
    s.push_str("        proxy_http_version 1.1;\n");
    s.push_str("        proxy_set_header Upgrade $http_upgrade;\n");
    s.push_str("        proxy_set_header Connection $connection_upgrade;\n");
    s.push_str("        proxy_connect_timeout 30s;\n");
    s.push_str("        proxy_send_timeout 60s;\n");
    s.push_str("        proxy_read_timeout 60s;\n");
    if rule.cache {
        // 参考 BT 模板：服务端缓存 + 静态资源浏览器缓存
        s.push_str("        add_header X-Cache $upstream_cache_status always;\n");
        s.push_str("        proxy_ignore_headers Set-Cookie Cache-Control Expires;\n");
        s.push_str("        proxy_cache cache_one;\n");
        s.push_str("        proxy_cache_key $host$uri$is_args$args;\n");
        s.push_str(&format!("        proxy_cache_valid 200 304 301 302 {}m;\n", rule.cache_minutes));
        s.push_str("        if ($uri ~* \"\\.(gif|png|jpg|jpeg|css|js|woff|woff2)$\") {\n");
        s.push_str(&format!("            expires {}m;\n", rule.cache_minutes));
        s.push_str("        }\n");
    }
    let reps: Vec<&ProxyReplace> = rule.replacements.iter().filter(|r| !r.from.is_empty()).collect();
    if !reps.is_empty() {
        for r in reps {
            s.push_str(&format!("        sub_filter '{}' '{}';\n", ngx_quote(&r.from), ngx_quote(&r.to)));
        }
        s.push_str("        sub_filter_once off;\n");
        s.push_str("        sub_filter_types text/html text/css application/xml application/javascript;\n");
    }
    s.push_str("    }\n");
    s
}

fn proxy_block(rules: &[ProxyRule]) -> String {
    let mut s = format!("{}\n", PROXY_MARK_BEGIN);
    for r in rules { s.push_str(&proxy_rule_conf(r)); }
    s.push_str(PROXY_MARK_END);
    s
}

/// 覆盖站点 conf 中的代理标记段；没有标记段时插到 access_log 之前
fn apply_proxy_block(conf: &str, block: &str) -> Result<String, String> {
    let lines: Vec<String> = conf.lines().map(|s| s.to_string()).collect();
    let mut out: Vec<String> = Vec::new();
    if let Some(start) = lines.iter().position(|l| l.trim() == PROXY_MARK_BEGIN) {
        let end = lines[start + 1..].iter()
            .position(|l| l.trim() == PROXY_MARK_END)
            .map(|i| start + 1 + i)
            .unwrap_or(start);
        out.extend_from_slice(&lines[..start]);
        out.extend(block.lines().map(|l| l.to_string()));
        out.extend_from_slice(&lines[end + 1..]);
    } else {
        let at = lines.iter().position(|l| l.trim_start().starts_with("access_log"))
            .or_else(|| lines.iter().rposition(|l| l.trim() == "}"))
            .ok_or("站点配置缺少插入位置")?;
        out.extend_from_slice(&lines[..at]);
        out.extend(block.lines().map(|l| l.to_string()));
        out.push(String::new());
        out.extend_from_slice(&lines[at..]);
    }
    Ok(format!("{}\n", out.join("\n")))
}

fn validate_proxy_rules(rules: &[ProxyRule]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    let mut paths = std::collections::HashSet::new();
    for r in rules {
        if !valid_site_name(&r.name).is_ok() { return Err(format!("代理名称不合法：{}（字母数字下划线连字符，1~64 位）", r.name)); }
        if !names.insert(r.name.as_str()) { return Err(format!("代理名称重复：{}", r.name)); }
        valid_proxy_path(&r.path)?;
        if !paths.insert(r.path.as_str()) { return Err(format!("代理目录重复：{}", r.path)); }
        valid_target(&r.target)?;
        valid_host_header(&r.host)?;
        if r.cache_minutes > 1440 { return Err("缓存时间不能超过 1440 分钟".into()); }
        if r.replacements.len() > 3 { return Err("内容替换最多 3 条".into()); }
        for rep in &r.replacements {
            if rep.from.len() > 200 || rep.to.len() > 200 { return Err("内容替换文本过长（每条最多 200 字符）".into()); }
        }
    }
    Ok(())
}

#[tauri::command]
async fn site_proxy_list(name: String, state: State<'_, AppState>) -> Result<Vec<ProxyRule>, String> {
    valid_site_name(&name)?;
    need_vhost_dir(state.inner()).await?;
    let p = proxy_json_path(&name);
    let out = exec_remote(state.inner(), &format!("cat '{p}' 2>/dev/null || echo __LP_EMPTY__", p = p)).await?;
    if out.contains("__LP_EMPTY__") || out.trim().is_empty() { return Ok(Vec::new()); }
    serde_json::from_str(&out).map_err(|e| format!("代理规则读取失败：{}", e))
}

#[tauri::command]
async fn site_proxy_save(
    name: String,
    rules: Vec<ProxyRule>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_site_name(&name)?;
    validate_proxy_rules(&rules)?;
    // 内容替换依赖 http_sub_module，当前独立版 nginx 未编译时给出明确指引而不是 nginx -t 报错
    if rules.iter().any(|r| r.enabled && r.replacements.iter().any(|x| !x.from.is_empty())) {
        let v = exec_remote(state.inner(), "/Lpanel/nginx/sbin/nginx -V 2>&1").await?;
        if !v.contains("--with-http_sub_module") {
            return Err("当前 nginx 未编译 sub_filter 模块，内容替换不可用；请在网站页执行「升级」重装 nginx 后重试，或先清空内容替换".into());
        }
    }
    let vdir = need_vhost_dir(state.inner()).await?;
    let conf_path = format!("{}/lpanel_{}.conf", vdir, name);
    let json_path = proxy_json_path(&name);
    let out = exec_remote(
        state.inner(),
        &format!("cat '{p}' 2>/dev/null || echo __LP_MISSING__", p = conf_path),
    ).await?;
    if out.contains("__LP_MISSING__") { return Err(format!("站点 {} 的配置文件不存在", name)); }
    let new_conf = apply_proxy_block(&out, &proxy_block(&rules))?;
    let json = serde_json::to_string_pretty(&rules).map_err(|e| format!("代理规则序列化失败：{}", e))?;
    // 备份原 conf 与 json；nginx -t 失败立刻回滚，避免影响其它站点
    let script = format!(
        "HAD=no; [ -f '{j}' ] && {{ HAD=yes; cp -f '{j}' '{j}.bak'; }}; cp -f '{c}' '{c}.lpanel-proxy-bak' && printf '%s' '{jb}' | base64 -d > '{j}' && printf '%s' '{cb}' | base64 -d > '{c}' && if ! /Lpanel/nginx/sbin/nginx -t >/dev/null 2>&1; then cp -f '{c}.lpanel-proxy-bak' '{c}'; if [ \"$HAD\" = yes ]; then cp -f '{j}.bak' '{j}'; else rm -f '{j}'; fi; echo 'nginx 配置校验失败，已还原原配置'; /Lpanel/nginx/sbin/nginx -t 2>&1 | tail -3; exit 1; fi && {reload}",
        j = json_path, c = conf_path,
        jb = b64_encode(&json), cb = b64_encode(&new_conf),
        reload = reload_script()
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("已保存 {} 条反向代理规则（{} 条启用）", rules.len(), rules.iter().filter(|r| r.enabled).count()))
}

/// 在 conf 代理标记段内定位指定规则块：返回 (标记行后内容起始, 内容结束) 行索引
fn locate_proxy_rule(lines: &[String], rule_name: &str) -> Result<(usize, usize), String> {
    valid_site_name(rule_name).map_err(|_| "规则名不合法".to_string())?;
    let mark = format!("# LPANEL-PROXY-RULE {}", rule_name);
    let start = lines.iter().position(|l| l.trim() == mark)
        .ok_or_else(|| format!("规则 {} 在配置中不存在或已停用", rule_name))?;
    let end = lines[start + 1..].iter()
        .position(|l| {
            let t = l.trim();
            t.starts_with("# LPANEL-PROXY-RULE ") || t == PROXY_MARK_END
        })
        .map(|i| start + 1 + i)
        .unwrap_or(lines.len());
    Ok((start + 1, end))
}

#[tauri::command]
async fn site_proxy_rule_conf(
    name: String,
    rule_name: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_site_name(&name)?;
    let vdir = need_vhost_dir(state.inner()).await?;
    let conf_path = format!("{}/lpanel_{}.conf", vdir, name);
    let out = exec_remote(
        state.inner(),
        &format!("cat '{p}' 2>/dev/null || echo __LP_MISSING__", p = conf_path),
    ).await?;
    if out.contains("__LP_MISSING__") { return Err(format!("站点 {} 的配置文件不存在", name)); }
    let lines: Vec<String> = out.lines().map(|s| s.to_string()).collect();
    let (s, e) = locate_proxy_rule(&lines, &rule_name)?;
    Ok(lines[s..e].join("\n"))
}

/// 直接编辑单条规则生成的 location 块；nginx -t 失败回滚。
/// 注意：此后在规则列表里保存会重新生成并覆盖手工编辑
#[tauri::command]
async fn site_proxy_save_rule_conf(
    name: String,
    rule_name: String,
    content: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    valid_site_name(&name)?;
    let vdir = need_vhost_dir(state.inner()).await?;
    let conf_path = format!("{}/lpanel_{}.conf", vdir, name);
    let out = exec_remote(
        state.inner(),
        &format!("cat '{p}' 2>/dev/null || echo __LP_MISSING__", p = conf_path),
    ).await?;
    if out.contains("__LP_MISSING__") { return Err(format!("站点 {} 的配置文件不存在", name)); }
    let lines: Vec<String> = out.lines().map(|s| s.to_string()).collect();
    let (s, e) = locate_proxy_rule(&lines, &rule_name)?;
    let mut new_lines: Vec<String> = lines[..s].to_vec(); // 含规则标记行
    new_lines.extend(content.lines().map(|l| l.to_string()));
    new_lines.extend_from_slice(&lines[e..]);
    let new_conf = format!("{}\n", new_lines.join("\n"));
    let script = format!(
        "cp -f '{c}' '{c}.lpanel-proxy-bak' && printf '%s' '{b}' | base64 -d > '{c}' && if ! /Lpanel/nginx/sbin/nginx -t >/dev/null 2>&1; then cp -f '{c}.lpanel-proxy-bak' '{c}'; echo 'nginx 配置校验失败，已还原原配置'; /Lpanel/nginx/sbin/nginx -t 2>&1 | tail -3; exit 1; fi && {reload}",
        c = conf_path, b = b64_encode(&new_conf), reload = reload_script()
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("规则 {} 的配置已保存并重载 nginx", rule_name))
}

#[tauri::command]
async fn read_site_conf(name: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_site_name(&name)?;
    let vdir = need_vhost_dir(state.inner()).await?;
    let out = exec_remote(state.inner(), &format!("cat '{}/lpanel_{}.conf' 2>/dev/null || echo __LP_MISSING__", vdir, name)).await?;
    if out.contains("__LP_MISSING__") {
        return Err(format!("站点 {} 的配置文件不存在", name));
    }
    Ok(out)
}

#[tauri::command]
async fn write_site_conf(name: String, content: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_site_name(&name)?;
    let vdir = need_vhost_dir(state.inner()).await?;
    let conf_path = format!("{}/lpanel_{}.conf", vdir, name);
    let script = format!(
        "printf '%s' '{b}' | base64 -d > '{p}' && {reload}",
        b = b64_encode(&content), p = conf_path, reload = reload_script()
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("站点 {} 配置已保存并重载 nginx", name))
}

#[tauri::command]
async fn read_main_conf(state: State<'_, AppState>) -> Result<String, String> {
    let path = format!("{}/conf/nginx.conf", NGX_PREFIX);
    let out = exec_remote(state.inner(),
        &format!("cat '{p}' 2>/dev/null || echo __LP_MISSING__", p = path)).await?;
    if out.contains("__LP_MISSING__") {
        return Err(format!("主配置 {} 不存在", path));
    }
    Ok(format!("{}\n{}", path, out))
}

#[tauri::command]
async fn write_main_conf(content: String, state: State<'_, AppState>) -> Result<String, String> {
    let path = format!("{}/conf/nginx.conf", NGX_PREFIX);
    let script = format!(
        "cp '{p}' '{p}.lpanel-bak' && printf '%s' '{b}' | base64 -d > '{p}' && {reload} || {{ cp '{p}.lpanel-bak' '{p}' 2>/dev/null; exit 1; }}",
        p = path, b = b64_encode(&content), reload = reload_script()
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("主配置 {} 已保存（原文件备份为 {}.lpanel-bak）", path, path))
}

#[tauri::command]
async fn site_set_domains(name: String, domains: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_site_name(&name)?;
    let domains = valid_domains(&domains)?;
    let vdir = need_vhost_dir(state.inner()).await?;
    let new_line = format!("    server_name {};", domains.join(" "));
    // awk 把第一个 server_name 行替换为新域名行（nl 中的空格安全：不含引号/反斜杠）
    let script = format!(
        "f='{v}/lpanel_{n}.conf'; if [ ! -f \"$f\" ]; then echo '站点配置不存在'; exit 1; fi; awk -v nl='{nl}' '{{ if (!d && $0 ~ /^ *server_name /) {{ print nl; d=1 }} else print }}' \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\" && {reload}",
        v = vdir, n = name, nl = new_line, reload = reload_script()
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("站点 {} 的域名已更新", name))
}

// ---------------------------------------------------------------- 网站文件管理

/// shell 单引号包裹：任意字符（含中文/空格/单引号）都安全，规避命令注入
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// 校验站点内相对路径：禁止绝对路径、`..` 穿越、控制字符；允许中文/空格等常规文件名
fn safe_rel(rel: &str, allow_empty: bool) -> Result<String, String> {
    let r = rel.trim();
    if r.is_empty() {
        if allow_empty { return Ok(String::new()); }
        return Err("路径不能为空".into());
    }
    if r.starts_with('/') || r.split('/').any(|p| p == ".." || p.is_empty()) {
        return Err("路径不合法：禁止绝对路径、越级目录或连续斜杠".into());
    }
    if r.chars().any(|c| c.is_control()) {
        return Err("路径不合法：含控制字符".into());
    }
    Ok(r.to_string())
}

/// 站点文件条目（前端按 camelCase 接收）
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileEntry {
    name: String,
    is_dir: bool,
    size: u64,
    mtime: String,
}

/// 列出网站目录下的一级文件/文件夹。文件名用 base64 输出，避免特殊字符破坏分段解析
#[tauri::command]
async fn site_files_list(site: String, rel: String, state: State<'_, AppState>) -> Result<Vec<FileEntry>, String> {
    valid_site_name(&site)?;
    let rel = safe_rel(&rel, true)?;
    let dir = if rel.is_empty() { format!("{}/{}", WWW_ROOT, site) } else { format!("{}/{}/{}", WWW_ROOT, site, rel) };
    let script = format!(
        "d={q}; [ -d \"$d\" ] || {{ echo '目录不存在'; exit 1; }}; \
         for f in \"$d\"/* \"$d\"/.[!.]* \"$d\"/..?*; do \
           [ -e \"$f\" ] || continue; \
           n=$(basename \"$f\"); \
           [ \"$n\" = . ] || [ \"$n\" = .. ] && continue; \
           if [ -d \"$f\" ]; then t=d; s=0; else t=f; s=$(stat -c %s \"$f\" 2>/dev/null || echo 0); fi; \
           m=$(date -r \"$f\" '+%F %T' 2>/dev/null); \
           printf '%s\\t%s\\t%s\\t%s\\n' \"$t\" \"$s\" \"$m\" \"$(printf '%s' \"$n\" | base64 | tr -d '\\n')\"; \
         done; echo __LP_OK__",
        q = shell_quote(&dir)
    );
    let out = exec_remote(state.inner(), &script).await?;
    let body = match out.find("__LP_OK__") {
        Some(i) => &out[..i],
        None => return Err(if out.trim().is_empty() { "读取目录失败".into() } else { out.trim().to_string() }),
    };
    let mut list = Vec::new();
    for line in body.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 4 { continue; }
        let name = match STANDARD.decode(parts[3]) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(_) => continue,
        };
        list.push(FileEntry {
            name,
            is_dir: parts[0] == "d",
            size: parts[1].parse().unwrap_or(0),
            mtime: parts[2].to_string(),
        });
    }
    list.sort_by(|a, b| {
        if a.is_dir != b.is_dir { b.is_dir.cmp(&a.is_dir) } else { a.name.cmp(&b.name) }
    });
    Ok(list)
}

/// 上传文件（内容 base64，前端 FileReader 传入）。heredoc 走 stdin，避开 argv 长度限制
#[tauri::command]
async fn site_file_upload(site: String, rel: String, name: String, content_b64: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_site_name(&site)?;
    let rel = safe_rel(&rel, true)?;
    let name = safe_rel(&name, false)?;
    if name.contains('/') { return Err("文件名不能包含路径分隔符".into()); }
    let clean = content_b64.replace(['\n', '\r'], "");
    if clean.len() > 14_000_000 { return Err("文件过大（上限约 10MB）".into()); }
    if STANDARD.decode(&clean).is_err() { return Err("文件内容编码无效".into()); }
    let dir = if rel.is_empty() { format!("{}/{}", WWW_ROOT, site) } else { format!("{}/{}/{}", WWW_ROOT, site, rel) };
    let path = format!("{}/{}", dir, name);
    let script = format!(
        "mkdir -p {d} && base64 -d > {p} <<'LPB64'\n{b}\nLPB64\n[ -f {p} ] && echo __LP_OK__",
        d = shell_quote(&dir), p = shell_quote(&path), b = clean
    );
    run_ok(state.inner(), &script).await?;
    Ok(format!("已上传 {}", name))
}

/// 下载文件：返回 base64 内容，前端解码为 Blob 保存到本地
#[tauri::command]
async fn site_file_download(site: String, rel: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_site_name(&site)?;
    let rel = safe_rel(&rel, false)?;
    let path = format!("{}/{}/{}", WWW_ROOT, site, rel);
    let script = format!(
        "[ -f {p} ] || {{ echo '文件不存在'; exit 1; }}; base64 {p} | tr -d '\\n'; echo __LP_OK__",
        p = shell_quote(&path)
    );
    let out = exec_remote(state.inner(), &script).await?;
    let i = out.find("__LP_OK__").ok_or_else(|| "下载文件失败".to_string())?;
    let b64 = out[..i].trim().to_string();
    if b64.len() > 14_000_000 { return Err("文件过大（上限约 10MB）".into()); }
    Ok(b64)
}

/// 读取文本文件（用于在线编辑配置/代码）
#[tauri::command]
async fn site_file_read_text(site: String, rel: String, state: State<'_, AppState>) -> Result<String, String> {
    let b64 = site_file_download(site, rel, state).await?;
    let bytes = STANDARD.decode(&b64).map_err(|e| format!("文件解码失败：{}", e))?;
    String::from_utf8(bytes).map_err(|_| "文件不是 UTF-8 文本，无法在线编辑，请下载后修改".into())
}

/// 删除文件或目录（禁止删除站点根目录本身）
#[tauri::command]
async fn site_file_delete(site: String, rel: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_site_name(&site)?;
    let rel = safe_rel(&rel, false)?;
    let path = format!("{}/{}/{}", WWW_ROOT, site, rel);
    let script = format!("rm -rf {p} && echo __LP_OK__", p = shell_quote(&path));
    run_ok(state.inner(), &script).await?;
    Ok(format!("已删除 {}", rel))
}

/// 新建目录
#[tauri::command]
async fn site_file_mkdir(site: String, rel: String, name: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_site_name(&site)?;
    let rel = safe_rel(&rel, true)?;
    let name = safe_rel(&name, false)?;
    if name.contains('/') { return Err("目录名不能包含路径分隔符".into()); }
    let dir = if rel.is_empty() { format!("{}/{}", WWW_ROOT, site) } else { format!("{}/{}/{}", WWW_ROOT, site, rel) };
    let path = format!("{}/{}", dir, name);
    let script = format!("mkdir -p {p} && echo __LP_OK__", p = shell_quote(&path));
    run_ok(state.inner(), &script).await?;
    Ok(format!("已创建目录 {}", name))
}

// ================================================================ Docker 管理
// 通过 SSH 调用服务器上的 docker CLI 采集，JSON 输出（--format '{{json .}}'）在 Rust 侧解析。
// 不依赖 docker API socket，与面板其他功能保持同一套采集方式。

/// 容器名：docker 自动生成的名字是 [a-zA-Z0-9][a-zA-Z0-9_.-]+，用户命名的合法字符相同
fn valid_docker_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty() && name.len() <= 128
        && name.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false)
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if ok { Ok(()) } else { Err("容器/网络/卷名称不合法".into()) }
}

/// 镜像引用或短 ID：允许 字母数字 与 : / . _ -
fn valid_docker_ref(r#ref: &str) -> Result<(), String> {
    let ok = !r#ref.is_empty() && r#ref.len() <= 256
        && r#ref.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '/' | '.' | '_' | '-'));
    if ok { Ok(()) } else { Err("镜像引用不合法".into()) }
}

/// 把 "12.3%" 之类解析为数值，失败返回 0
fn pct_parse(s: &str) -> f64 {
    s.trim().trim_end_matches('%').parse().unwrap_or(0.0)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerContainer {
    name: String,
    id: String,      // 12 位短 ID
    image: String,
    state: String,   // running / exited / paused / ...
    status: String,  // Up 2 hours (healthy) 等
    created: String, // 创建时间（截取到秒）
    ports: String,   // docker ps 的 Ports 原始串（"0.0.0.0:8088->80/tcp, :::8088->80/tcp"）
    cpu: String,     // "2.5%"
    cpu_pct: f64,
    mem_usage: String, // "13.79 MB"
    mem_limit: String, // "3.42 GB"
    mem_pct: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerOverview {
    docker_ok: bool,
    error: String,       // docker 未安装/不可用时的提示
    version: String,     // docker server 版本
    containers_running: u32,
    containers_total: u32,
    images_total: u32,
    images_size: String,
    networks_total: u32,
    volumes_total: u32,
    volumes_size: String,
    compose_total: u32,
    registries_total: u32,
    registries: Vec<String>,
    containers: Vec<DockerContainer>,
}

/// 资源概览 + 容器列表（一次 SSH 采集；docker stats --no-stream 约需 1~2 秒）
#[tauri::command]
async fn docker_overview(state: State<'_, AppState>) -> Result<DockerOverview, String> {
    let script = r#"
if ! command -v docker >/dev/null 2>&1; then echo __LP_NO__; exit 0; fi
echo "__LP_VER__ $(docker version --format '{{.Server.Version}}' 2>/dev/null)"
echo "__LP_PS__"
docker ps -a --format '{{json .}}' 2>/dev/null
echo "__LP_STATS__"
docker stats --no-stream --format '{{json .}}' 2>/dev/null
echo "__LP_DF__"
docker system df --format '{{json .}}' 2>/dev/null
echo "__LP_COMPOSE__"
docker compose ls --format json 2>/dev/null
echo "__LP_NET__"
docker network ls --format '{{json .}}' 2>/dev/null
echo "__LP_VOL__"
docker volume ls --format '{{json .}}' 2>/dev/null
echo "__LP_REG__"
cat ~/.docker/config.json 2>/dev/null
echo "__LP_END__""#;

    let out = exec_remote(state.inner(), script).await?;
    let mut ov = DockerOverview {
        docker_ok: false, error: String::new(), version: String::new(),
        containers_running: 0, containers_total: 0, images_total: 0,
        images_size: "0B".into(), networks_total: 0, volumes_total: 0,
        volumes_size: "0B".into(), compose_total: 0, registries_total: 0,
        registries: Vec::new(), containers: Vec::new(),
    };
    if out.trim() == "__LP_NO__" {
        ov.error = "服务器未安装 Docker，可在「设置」中查看详情".into();
        return Ok(ov);
    }
    ov.docker_ok = true;

    // 分段
    let mut ver = String::new();
    let mut ps = String::new();
    let mut stats = String::new();
    let mut df = String::new();
    let mut compose = String::new();
    let mut net = String::new();
    let mut vol = String::new();
    let mut reg = String::new();
    let mut cur = &mut ps; // 数据行都紧跟在各自标记行之后，初始指向 ps 只是占位
    for line in out.lines() {
        match line {
            s if s.starts_with("__LP_VER__") => ver = s[10..].trim().to_string(),
            "__LP_PS__" => cur = &mut ps,
            "__LP_STATS__" => cur = &mut stats,
            "__LP_DF__" => cur = &mut df,
            "__LP_COMPOSE__" => cur = &mut compose,
            "__LP_NET__" => cur = &mut net,
            "__LP_VOL__" => cur = &mut vol,
            "__LP_REG__" => cur = &mut reg,
            "__LP_END__" => break,
            _ => { cur.push_str(line); cur.push('\n'); }
        }
    }
    ov.version = ver;

    // 容器列表（ps）
    struct Stat { cpu: String, mem_usage: String, mem_pct: f64 }
    let mut stats_map = std::collections::HashMap::new();
    for line in stats.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { continue };
        let name = v["Name"].as_str().unwrap_or("").to_string();
        if name.is_empty() { continue; }
        stats_map.insert(name, Stat {
            cpu: v["CPUPerc"].as_str().unwrap_or("0%").to_string(),
            mem_usage: v["MemUsage"].as_str().unwrap_or("--").to_string(),
            mem_pct: pct_parse(v["MemPerc"].as_str().unwrap_or("0")),
        });
    }
    // MemUsage 形如 "13.79 MiB / 3.42 GiB"，拆成使用/上限
    let mem_split = |s: &str| -> (String, String) {
        match s.split_once('/') {
            Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
            None => (s.trim().to_string(), String::new()),
        }
    };
    for line in ps.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { continue };
        let name = v["Names"].as_str().unwrap_or("").to_string();
        if name.is_empty() { continue; }
        let state = v["State"].as_str().unwrap_or("").to_string();
        if state == "running" { ov.containers_running += 1; }
        let st = stats_map.get(&name);
        let (mu, ml) = match st {
            Some(s) => mem_split(&s.mem_usage),
            None => ("--".into(), String::new()),
        };
        ov.containers.push(DockerContainer {
            name: name.clone(),
            id: v["ID"].as_str().unwrap_or("").to_string(),
            image: v["Image"].as_str().unwrap_or("--").to_string(),
            created: v["CreatedAt"].as_str().unwrap_or("").chars().take(19).collect(),
            state: state.clone(),
            status: v["Status"].as_str().unwrap_or("").to_string(),
            ports: v["Ports"].as_str().unwrap_or("").to_string(),
            cpu: st.map(|s| s.cpu.clone()).unwrap_or_else(|| "--".into()),
            cpu_pct: st.map(|s| pct_parse(&s.cpu)).unwrap_or(0.0),
            mem_usage: mu,
            mem_limit: ml,
            mem_pct: st.map(|s| s.mem_pct).unwrap_or(0.0),
        });
    }
    ov.containers_total = ov.containers.len() as u32;

    // docker system df：Images / Containers / Local Volumes / Build Cache
    for line in df.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { continue };
        let kind = v["Type"].as_str().unwrap_or("");
        match kind {
            "Images" => {
                ov.images_total = v["TotalCount"].as_str().unwrap_or("0").trim().parse().unwrap_or(0);
                ov.images_size = v["Size"].as_str().unwrap_or("0B").to_string();
            }
            "Local Volumes" => {
                ov.volumes_size = v["Size"].as_str().unwrap_or("0B").to_string();
            }
            _ => {}
        }
    }

    // compose 项目（json 数组或每行一个对象，兼容两种输出）
    let parse_comp = |s: &str| -> u32 {
        let t = s.trim();
        if t.is_empty() { return 0; }
        if let Ok(serde_json::Value::Array(a)) = serde_json::from_str::<serde_json::Value>(t) { return a.len() as u32; }
        t.lines().filter(|l| serde_json::from_str::<serde_json::Value>(l.trim()).is_ok()).count() as u32
    };
    ov.compose_total = parse_comp(&compose);

    for line in net.lines() {
        if serde_json::from_str::<serde_json::Value>(line.trim()).is_ok() { ov.networks_total += 1; }
    }
    for line in vol.lines() {
        if serde_json::from_str::<serde_json::Value>(line.trim()).is_ok() { ov.volumes_total += 1; }
    }
    if ov.volumes_total == 0 { ov.volumes_size = "0B".into(); }

    // 镜像仓库：~/.docker/config.json 的 auths 键
    if let Ok(cfg) = serde_json::from_str::<serde_json::Value>(reg.trim()) {
        if let Some(obj) = cfg["auths"].as_object() {
            ov.registries = obj.keys().cloned().collect();
            ov.registries_total = ov.registries.len() as u32;
        }
    }
    Ok(ov)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerImageItem {
    repo: String,
    tag: String,
    id: String,
    created: String,
    size: String,
    used_by: Vec<String>, // 正在使用该镜像的容器名（仅运行中的容器）
}

/// 本地镜像列表（附带每个镜像被哪些运行中容器使用）
#[tauri::command]
async fn docker_image_list(state: State<'_, AppState>) -> Result<Vec<DockerImageItem>, String> {
    let script = r#"
docker images --format '{{json .}}' 2>/dev/null
echo "__LP_USE__"
docker ps --format '{{.Image}}|{{.Names}}' 2>/dev/null
echo __LP_END__"#;
    let out = exec_remote(state.inner(), script).await?;
    let mut used: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let mut section = 0u8; // 0=images json, 1=usage
    for line in out.lines() {
        match line.trim() {
            "__LP_USE__" => { section = 1; continue; }
            "__LP_END__" => break,
            _ => {}
        }
        if section == 1 {
            if let Some((img, name)) = line.trim().split_once('|') {
                used.entry(img.to_string()).or_default().push(name.to_string());
            }
        }
    }
    let mut list = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("__LP_") { continue; }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let repo = v["Repository"].as_str().unwrap_or("--").to_string();
        let tag = v["Tag"].as_str().unwrap_or("--").to_string();
        // 运行容器引用的是完整镜像名（repo:tag；<none> 镜像按 ID 引用情况不常见，忽略）
        let full = format!("{}:{}", repo, tag);
        list.push(DockerImageItem {
            used_by: used.get(&full).cloned().unwrap_or_default(),
            repo, tag,
            id: v["ID"].as_str().unwrap_or("").to_string(),
            created: v["CreatedAt"].as_str().unwrap_or("").to_string(),
            size: v["Size"].as_str().unwrap_or("").to_string(),
        });
    }
    Ok(list)
}

/// 从仓库拉取镜像（name 可带 tag，如 nginx:latest；不带 tag 默认 latest）
#[tauri::command]
async fn docker_image_pull(image: String, state: State<'_, AppState>) -> Result<String, String> {
    let image = image.trim().to_string();
    if image.is_empty() { return Err("请输入镜像名".into()); }
    // 拆 name:tag（注意镜像名里可能带 registry 端口 192.168.1.5:5000/img，取最后一个冒号后无斜杠才是 tag）
    let (name, tag) = match image.rsplit_once(':') {
        Some((n, t)) if !t.contains('/') => (n, t),
        _ => (image.as_str(), "latest"),
    };
    valid_docker_ref(name)?;
    valid_docker_ref(tag)?;
    let full = format!("{}:{}", name, tag);
    let out = exec_remote(state.inner(), &format!(
        "docker pull {} 2>&1 | tail -c 4000; echo __LP_END__",
        shell_quote(&full)
    )).await?;
    let body = before_end_marker(&out);
    if !body.contains("Pull complete") && !body.contains("Image is up to date") && !body.contains("Downloaded newer") {
        return Err(format!("拉取失败：{}", body));
    }
    Ok(format!("镜像 {} 拉取成功", full))
}

/// 容器操作：start / stop / restart / rm
#[tauri::command]
async fn docker_container_action(container: String, action: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&container)?;
    let cmd = match action.as_str() {
        "start" => "docker start",
        "stop" => "docker stop",
        "restart" => "docker restart",
        "rm" => "docker rm -f",
        _ => return Err("不支持的操作".into()),
    };
    let script = format!("{} {} && echo __LP_OK__", cmd, shell_quote(&container));
    run_ok(state.inner(), &script).await?;
    Ok(match action.as_str() {
        "start" => format!("容器 {} 已启动", container),
        "stop" => format!("容器 {} 已停止", container),
        "restart" => format!("容器 {} 已重启", container),
        _ => format!("容器 {} 已删除", container),
    })
}

/// 容器日志（tail 行数限制 1~2000）
#[tauri::command]
async fn docker_container_logs(container: String, tail: u32, state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&container)?;
    let n = tail.clamp(1, 2000);
    let script = format!(
        "docker logs --tail {n} {c} 2>&1 | tail -c 200000; echo __LP_END__",
        c = shell_quote(&container)
    );
    let out = exec_remote(state.inner(), &script).await?;
    Ok(before_end_marker(&out))
}

// ================================================================ 容器详情弹窗（状态/详情/存储卷/实时监控/日志）

/// docker stats / inspect 里的容量字符串（12.5MiB / 3.42GB）→ 字节
fn parse_docker_bytes(x: &str) -> u64 {
    let t = x.trim();
    let i = t.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(t.len());
    let v: f64 = t[..i].parse().unwrap_or(0.0);
    let mult = match t[i..].trim() {
        "B" | "b" => 1.0,
        "KiB" | "kB" | "KB" => 1024.0,
        "MiB" | "MB" => 1048576.0,
        "GiB" | "GB" => 1073741824.0,
        "TiB" | "TB" => 1099511627776.0,
        _ => 1.0,
    };
    (v * mult) as u64
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CtnDetail {
    name: String,
    id: String,
    status: String,
    compose: String,
    image_repo: String,
    image_sha: String,
    created: String,
    started: String,
    ports: Vec<String>,
    ip: String,
    ipv6: String,
    mounts: Vec<(String, String)>,
    cmd: String,
    entrypoint: String,
    env: Vec<String>,
    mem_limit: u64,
    net_up: u64,
    net_down: u64,
    log_path: String,
}

/// 容器完整信息（docker inspect + stats 累计流量）
#[tauri::command]
async fn docker_detail(name: String, state: State<'_, AppState>) -> Result<CtnDetail, String> {
    valid_docker_name(&name)?;
    let c = shell_quote(&name);
    let out = exec_remote(state.inner(), &format!(r#"
docker inspect --format '{{{{json .}}}}' {c} 2>/dev/null | head -c 262144
echo
docker stats --no-stream --format '{{{{.NetIO}}}}' {c} 2>/dev/null | head -n1
echo __LP_END__"#, c = c)).await?;
    let text = before_end_marker(&out);
    let mut lines = text.lines();
    let json_line = lines.next().unwrap_or("");
    let netio = lines.next().unwrap_or("");
    let v: serde_json::Value = serde_json::from_str(json_line.trim())
        .map_err(|e| format!("解析容器信息失败 —— {}", e))?;
    let gs = |ptr: &str| v.pointer(ptr).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let ga = |ptr: &str| v.pointer(ptr).and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>()).unwrap_or_default();
    let id_full = gs("/Id");
    let id12: String = id_full.chars().take(12).collect();
    // IP：主字段为空时取第一个自定义网络
    let mut ip = gs("/NetworkSettings/IPAddress");
    if ip.is_empty() {
        if let Some(nets) = v.pointer("/NetworkSettings/Networks").and_then(|x| x.as_object()) {
            for (_, net) in nets {
                if let Some(x) = net.get("IPAddress").and_then(|x| x.as_str()) {
                    if !x.is_empty() { ip = x.to_string(); break; }
                }
            }
        }
    }
    let mut ports: Vec<String> = Vec::new();
    if let Some(pmap) = v.pointer("/NetworkSettings/Ports").and_then(|x| x.as_object()) {
        for (k, arr) in pmap {
            if let Some(list) = arr.as_array() {
                for e in list {
                    let host = e.get("HostPort").and_then(|x| x.as_str()).unwrap_or("");
                    if !host.is_empty() {
                        let (cport, proto) = k.split_once('/').unwrap_or((k, "tcp"));
                        ports.push(format!("{}-->{}", host, format!("{}/{}", cport, proto)));
                    }
                }
            }
        }
    }
    ports.sort();
    let mut mounts: Vec<(String, String)> = Vec::new();
    if let Some(arr) = v.pointer("/Mounts").and_then(|x| x.as_array()) {
        for m in arr {
            let dst = m.get("Destination").and_then(|x| x.as_str()).unwrap_or("");
            let src = m.get("Source").and_then(|x| x.as_str()).unwrap_or("");
            let src = if src.is_empty() {
                format!("匿名卷 {}", m.get("Name").and_then(|x| x.as_str()).unwrap_or(""))
            } else { src.to_string() };
            mounts.push((src, dst.to_string()));
        }
    }
    let compose = v.pointer("/Config/Labels/com.docker.compose.project")
        .and_then(|x| x.as_str()).unwrap_or("").to_string();
    let netio = netio.trim();
    let (up, down) = match netio.split_once(" / ") {
        Some((a, b)) => (parse_docker_bytes(a), parse_docker_bytes(b)),
        _ => (0, 0),
    };
    Ok(CtnDetail {
        name: name.clone(),
        id: id12,
        status: gs("/State/Status"),
        compose,
        image_repo: gs("/Config/Image"),
        image_sha: gs("/Image"),
        created: gs("/Created"),
        started: gs("/State/StartedAt"),
        ports, ip, ipv6: gs("/NetworkSettings/GlobalIPv6Address"), mounts,
        cmd: ga("/Config/Cmd").join(" "),
        entrypoint: ga("/Config/Entrypoint").join(" "),
        env: ga("/Config/Env").into_iter().map(String::from).collect(),
        mem_limit: v.pointer("/HostConfig/Memory").and_then(|x| x.as_u64()).unwrap_or(0),
        net_up: up, net_down: down,
        log_path: gs("/LogPath"),
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CtnStats { cpu: f64, mem_used: u64, mem_limit: u64, cache: u64, net_up: u64, net_down: u64, blk_r: u64, blk_w: u64 }

/// 实时监控采样：docker stats + cgroup 缓存
#[tauri::command]
async fn docker_stats_sample(name: String, state: State<'_, AppState>) -> Result<CtnStats, String> {
    valid_docker_name(&name)?;
    let c = shell_quote(&name);
    let out = exec_remote(state.inner(), &format!(r#"
docker stats --no-stream --format '{{{{.CPUPerc}}}}|{{{{.MemUsage}}}}|{{{{.NetIO}}}}|{{{{.BlockIO}}}}' {c} 2>/dev/null | head -n1
cid=$(docker inspect --format '{{{{.Id}}}}' {c} 2>/dev/null)
cache=0
for p in "/sys/fs/cgroup/system.slice/docker-$cid.scope/memory.stat" "/sys/fs/cgroup/memory/docker/$cid/memory.stat"; do
  if [ -f "$p" ]; then cache=$(awk '$1=="file"||$1=="inactive_file"{{s+=$2}}END{{print s+0}}' "$p" 2>/dev/null); break; fi
done
echo "CACHE|$cache"
echo __LP_END__"#, c = c)).await?;
    let text = before_end_marker(&out);
    let mut stats_line = "";
    let mut cache = 0u64;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("CACHE|") { cache = v.trim().parse().unwrap_or(0); }
        else if line.contains('|') && stats_line.is_empty() { stats_line = line; }
    }
    let f: Vec<&str> = stats_line.split('|').collect();
    if f.len() < 4 { return Err("容器未运行或 stats 不可用".into()); }
    let cpu = f[0].trim().trim_end_matches('%').parse().unwrap_or(0.0);
    let mem: Vec<&str> = f[1].split(" / ").collect();
    let mem_used = parse_docker_bytes(mem.first().copied().unwrap_or("0"));
    let mem_limit = parse_docker_bytes(mem.get(1).copied().unwrap_or("0"));
    let net: Vec<&str> = f[2].split(" / ").collect();
    let blk: Vec<&str> = f[3].split(" / ").collect();
    Ok(CtnStats {
        cpu, mem_used, mem_limit, cache,
        net_up: parse_docker_bytes(net.first().copied().unwrap_or("0")),
        net_down: parse_docker_bytes(net.get(1).copied().unwrap_or("0")),
        blk_r: parse_docker_bytes(blk.first().copied().unwrap_or("0")),
        blk_w: parse_docker_bytes(blk.get(1).copied().unwrap_or("0")),
    })
}

/// 容器日志文本（sinceH：0=全部）
#[tauri::command]
async fn docker_logs_text(container: String, since_h: u32, state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&container)?;
    let since = if since_h == 0 { String::new() } else { format!("--since {}h ", since_h) };
    let script = format!(
        "docker logs {s}--tail 4000 {c} 2>&1 | tail -c 300000; echo __LP_END__",
        s = since, c = shell_quote(&container)
    );
    let out = exec_remote(state.inner(), &script).await?;
    Ok(before_end_marker(&out))
}

/// 清空容器日志（截断 json-log 文件）
#[tauri::command]
async fn docker_logs_clear(container: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&container)?;
    let c = shell_quote(&container);
    run_ok(state.inner(), &format!(r#"
lp=$(docker inspect --format '{{{{.LogPath}}}}' {c} 2>/dev/null)
[ -n "$lp" ] && [ -f "$lp" ] && : > "$lp" && echo __LP_OK__ || echo "清空失败（日志驱动可能不是 json-file）""#, c = c)).await?;
    Ok("日志已清空".into())
}

/// 下载容器日志（base64，上限 20MB）
#[tauri::command]
async fn docker_logs_download(container: String, since_h: u32, state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&container)?;
    let since = if since_h == 0 { String::new() } else { format!("--since {}h ", since_h) };
    let script = format!(
        "docker logs {s}{c} 2>&1 | head -c 20971520 | base64 | tr -d '\\n'; echo __LP_END__",
        s = since, c = shell_quote(&container)
    );
    let out = exec_remote(state.inner(), &script).await?;
    let i = out.find("__LP_END__").ok_or("读取日志失败")?;
    Ok(out[..i].trim().to_string())
}

/// 删除镜像（按短 ID）
#[tauri::command]
async fn docker_image_delete(id: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_ref(&id)?;
    run_ok(state.inner(), &format!("docker rmi -f {} && echo __LP_OK__", shell_quote(&id))).await?;
    Ok("镜像已删除".into())
}

/// 清理未使用镜像（dangling）
#[tauri::command]
async fn docker_image_prune(state: State<'_, AppState>) -> Result<String, String> {
    let out = exec_remote(state.inner(),
        "docker image prune -f 2>&1 | tail -n 2; echo __LP_END__").await?;
    Ok(before_end_marker(&out))
}

/// compose 编排文件路径校验：绝对路径、无注入字符、必须 .yml/.yaml
fn valid_compose_path(p: &str) -> Result<(), String> {
    let ok = p.starts_with('/') && p.len() <= 512
        && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ' '))
        && !p.contains("..")
        && (p.ends_with(".yml") || p.ends_with(".yaml"));
    if ok { Ok(()) } else { Err("编排文件路径不合法（须为服务器上 / 开头的 .yml/.yaml 文件）".into()) }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ComposeContainer { name: String, id: String, state: String, ports: String }

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ComposeDetail {
    name: String,
    config_file: String,
    containers: Vec<ComposeContainer>,
    logs: String,   // 编排日志（docker compose logs --tail）
    yaml: String,   // 编排文件内容
    env: String,    // 同目录 .env 内容（无则为空）
    env_exists: bool,
}

/// 编排项目详情：容器列表 + 编排日志 + 配置文件内容
#[tauri::command]
async fn docker_compose_detail(name: String, config_file: String, state: State<'_, AppState>) -> Result<ComposeDetail, String> {
    valid_docker_name(&name)?;
    valid_compose_path(&config_file)?;
    let f = shell_quote(config_file.trim());
    let env_path = config_file.trim().rsplit_once('/').map(|(d, _)| format!("{}/.env", d)).unwrap_or_default();
    let script = format!(r#"
echo "__LP_PS__"
docker ps -a --format '{{{{json .}}}}' 2>/dev/null | grep -E 'com[.]docker[.]compose[.]project={name}(,|")'
echo "__LP_LOG__"
docker compose -f {f} -p {name} logs --tail 200 2>&1 | tail -c 60000
echo "__LP_YAML__"
cat {f} 2>/dev/null
echo "__LP_ENV__"
cat {env} 2>/dev/null || echo __LP_NOENV__
echo __LP_END__"#,
        f = f, name = shell_quote(&name), env = shell_quote(&env_path));
    let out = exec_remote(state.inner(), &script).await?;
    let mut d = ComposeDetail {
        name, config_file: config_file.trim().to_string(),
        containers: Vec::new(), logs: String::new(), yaml: String::new(),
        env: String::new(), env_exists: false,
    };
    let (mut sec_ps, mut sec_log, mut sec_yaml, mut sec_env) =
        (String::new(), String::new(), String::new(), String::new());
    let mut cur = &mut sec_ps;
    for line in out.lines() {
        match line {
            "__LP_PS__" => cur = &mut sec_ps,
            "__LP_LOG__" => cur = &mut sec_log,
            "__LP_YAML__" => cur = &mut sec_yaml,
            "__LP_ENV__" => cur = &mut sec_env,
            "__LP_END__" => break,
            _ => { cur.push_str(line); cur.push('\n'); }
        }
    }
    // 容器列表（compose 项目下的容器，取 Labels 过滤）
    for line in sec_ps.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { continue };
        d.containers.push(ComposeContainer {
            name: v["Names"].as_str().unwrap_or("").to_string(),
            id: v["ID"].as_str().unwrap_or("").to_string(),
            state: v["State"].as_str().unwrap_or("").to_string(),
            ports: v["Ports"].as_str().unwrap_or("").to_string(),
        });
    }
    d.logs = sec_log.trim_end().to_string();
    d.yaml = sec_yaml.trim_end_matches('\n').to_string();
    let env_trim = sec_env.trim();
    if env_trim == "__LP_NOENV__" { d.env_exists = false; } else { d.env_exists = true; d.env = sec_env.trim_end_matches('\n').to_string(); }
    Ok(d)
}

/// 编排配置保存：写回 compose 文件与 .env（b64 传输）；不自动重启，需手动重启/重建生效
#[tauri::command]
async fn docker_compose_save(name: String, config_file: String, yaml_b64: String, env_b64: String,
                             state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&name)?;
    valid_compose_path(&config_file)?;
    if STANDARD.decode(&yaml_b64).is_err() { return Err("编排内容编码错误".into()); }
    let f = shell_quote(config_file.trim());
    let env_path = config_file.trim().rsplit_once('/').map(|(d, _)| format!("{}/.env", d)).unwrap_or_default();
    // 先备份原文件
    let mut script = format!(
        "cp {f} {f}.lpanel-bak 2>/dev/null; echo {yaml_b64} | base64 -d > {f} || {{ echo '写入编排文件失败'; exit 1; }}",
        f = f, yaml_b64 = yaml_b64
    );
    if !env_b64.is_empty() {
        script.push_str(&format!(" && echo {env_b64} | base64 -d > {e}", env_b64 = env_b64, e = shell_quote(&env_path)));
    }
    script.push_str(" && echo __LP_OK__");
    run_ok(state.inner(), &script).await?;
    Ok("编排配置已保存（重启/重建后生效）".into())
}

/// 编排生命周期：stop / restart / up(重建) / down(删除)
#[tauri::command]
async fn docker_compose_action(name: String, config_file: String, action: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&name)?;
    valid_compose_path(&config_file)?;
    let base = format!("docker compose -f {f} -p {n}", f = shell_quote(config_file.trim()), n = shell_quote(&name));
    let (cmd, okmsg) = match action.as_str() {
        "stop" => (format!("{} stop", base), format!("编排 {} 已停止", name)),
        "restart" => (format!("{} restart", base), format!("编排 {} 已重启", name)),
        "up" => (format!("{} up -d --force-recreate", base), format!("编排 {} 已重建", name)),
        "down" => (format!("{} down", base), format!("编排 {} 已删除（容器与网络已清理，卷保留）", name)),
        _ => return Err("不支持的操作".into()),
    };
    // compose 输出较长，取尾部判断成败
    let script = format!("{} 2>&1 | tail -c 4000; echo __LP_OK_END__", cmd);
    let out = exec_remote(state.inner(), &script).await?;
    let body = out.trim_end_matches("__LP_OK_END__").trim().to_string();
    if body.contains("error") || body.contains("Error") || body.contains("failed") {
        return Err(format!("操作失败：{}", body));
    }
    Ok(okmsg)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerComposeItem { name: String, status: String, config_files: String }

/// 容器编排（compose 项目）列表
#[tauri::command]
async fn docker_compose_list(state: State<'_, AppState>) -> Result<Vec<DockerComposeItem>, String> {
    let out = exec_remote(state.inner(),
        "docker compose ls --format json 2>/dev/null; echo __LP_END__").await?;
    let mut list = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line == "__LP_END__" || line.is_empty() { continue; }
        // 兼容每行一个对象 / 整体一个数组两种输出
        if line.starts_with('[') {
            if let Ok(serde_json::Value::Array(a)) = serde_json::from_str::<serde_json::Value>(line) {
                for it in a {
                    list.push(DockerComposeItem {
                        name: it["Name"].as_str().unwrap_or("--").to_string(),
                        status: it["Status"].as_str().unwrap_or("").to_string(),
                        config_files: it["ConfigFiles"].as_str().unwrap_or("").to_string(),
                    });
                }
                continue;
            }
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        list.push(DockerComposeItem {
            name: v["Name"].as_str().unwrap_or("--").to_string(),
            status: v["Status"].as_str().unwrap_or("").to_string(),
            config_files: v["ConfigFiles"].as_str().unwrap_or("").to_string(),
        });
    }
    Ok(list)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerNetworkItem {
    name: String,
    driver: String,
    scope: String,
    created: String, // 创建时间（截取到秒）
    subnet: String,  // ipv4 网络号（CIDR）
    gateway: String, // ipv4 网关
}

/// 网络列表（inspect 附带子网/网关/创建时间）
#[tauri::command]
async fn docker_network_list(state: State<'_, AppState>) -> Result<Vec<DockerNetworkItem>, String> {
    // ls -q | xargs inspect：每行一个 JSON 对象
    let out = exec_remote(state.inner(), r#"
docker network ls -q 2>/dev/null | xargs -r docker network inspect --format '{{json .}}' 2>/dev/null
echo __LP_END__"#).await?;
    let mut list = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line == "__LP_END__" || line.is_empty() { continue; }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let (mut subnet, mut gateway) = (String::new(), String::new());
        if let Some(cfg) = v["IPAM"]["Config"].as_array() {
            if let Some(c) = cfg.first() {
                subnet = c["Subnet"].as_str().unwrap_or("").to_string();
                gateway = c["Gateway"].as_str().unwrap_or("").to_string();
            }
        }
        list.push(DockerNetworkItem {
            name: v["Name"].as_str().unwrap_or("").to_string(),
            driver: v["Driver"].as_str().unwrap_or("").to_string(),
            scope: v["Scope"].as_str().unwrap_or("").to_string(),
            created: v["Created"].as_str().unwrap_or("").chars().take(19).collect(),
            subnet, gateway,
        });
    }
    Ok(list)
}

/// 创建网络（driver 目前支持 bridge/macvlan 透传；subnet/gateway 可选）
#[tauri::command]
async fn docker_network_add(name: String, driver: String, subnet: String, gateway: String,
                            state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&name)?;
    let valid_ip = |s: &str, what: &str| -> Result<(), String> {
        let ok = s.is_empty() || (s.len() <= 32 && s.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '/'));
        if ok { Ok(()) } else { Err(format!("{}格式不合法", what)) }
    };
    valid_ip(&subnet, "网段")?;
    valid_ip(&gateway, "网关")?;
    let driver = if driver.is_empty() { "bridge".to_string() } else {
        if driver != "bridge" && driver != "macvlan" && driver != "overlay" { return Err("驱动仅支持 bridge/macvlan/overlay".into()); }
        driver
    };
    let mut cmd = format!("docker network create -d {}", shell_quote(&driver));
    if !subnet.is_empty() { cmd.push_str(&format!(" --subnet {}", shell_quote(&subnet))); }
    if !gateway.is_empty() { cmd.push_str(&format!(" --gateway {}", shell_quote(&gateway))); }
    cmd.push_str(&format!(" {} && echo __LP_OK__", shell_quote(&name)));
    run_ok(state.inner(), &cmd).await?;
    Ok(format!("网络 {} 已创建", name))
}

/// 清理未使用的网络
#[tauri::command]
async fn docker_network_prune(state: State<'_, AppState>) -> Result<String, String> {
    let out = exec_remote(state.inner(),
        "docker network prune -f 2>&1 | tail -n 2; echo __LP_END__").await?;
    Ok(before_end_marker(&out))
}

/// 删除网络（bridge/host/none 内置网络不可删）
#[tauri::command]
async fn docker_network_delete(name: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&name)?;
    if matches!(name.as_str(), "bridge" | "host" | "none") {
        return Err("内置网络不可删除".into());
    }
    run_ok(state.inner(), &format!("docker network rm {} && echo __LP_OK__", shell_quote(&name))).await?;
    Ok(format!("网络 {} 已删除", name))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerVolumeItem {
    name: String,
    driver: String,
    mountpoint: String,      // 挂载点（服务器路径）
    created: String,         // 创建时间（截取到秒）
    labels: String,          // 标签（k=v 逗号串）
    used_by: Vec<String>,    // 使用该卷的容器（含已停止）
}

/// 存储卷列表（inspect 附带挂载点/创建时间/标签；docker ps -a 的 Mounts 关联所属容器）
#[tauri::command]
async fn docker_volume_list(state: State<'_, AppState>) -> Result<Vec<DockerVolumeItem>, String> {
    let script = r#"
docker volume ls -q 2>/dev/null | xargs -r docker volume inspect --format '{{json .}}' 2>/dev/null
echo "__LP_USE__"
docker ps -a --format '{{json .}}' 2>/dev/null
echo __LP_END__"#;
    let out = exec_remote(state.inner(), script).await?;
    // 卷名 -> 容器名
    let mut used: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let mut sec = 0u8;
    for line in out.lines() {
        match line.trim() {
            "__LP_USE__" => { sec = 1; continue; }
            "__LP_END__" => break,
            _ => {}
        }
        if sec == 1 {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { continue };
            let cname = v["Names"].as_str().unwrap_or("");
            if let Some(ms) = v["Mounts"].as_array() {
                for m in ms {
                    if m["Type"].as_str() == Some("volume") {
                        if let Some(vn) = m["Name"].as_str() {
                            used.entry(vn.to_string()).or_default().push(cname.to_string());
                        }
                    }
                }
            }
        }
    }
    let mut list = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("__LP_") { continue; }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let labels = v["Labels"].as_object()
            .map(|o| o.iter().map(|(k, val)| format!("{}={}", k, val.as_str().unwrap_or(""))).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        list.push(DockerVolumeItem {
            name: v["Name"].as_str().unwrap_or("").to_string(),
            driver: v["Driver"].as_str().unwrap_or("").to_string(),
            mountpoint: v["Mountpoint"].as_str().unwrap_or("").to_string(),
            created: v["CreatedAt"].as_str().unwrap_or("").chars().take(19).collect(),
            labels,
            used_by: used.get(v["Name"].as_str().unwrap_or("")).cloned().unwrap_or_default(),
        });
    }
    Ok(list)
}

/// 创建存储卷（名称留空由 Docker 随机生成，返回实际卷名）
#[tauri::command]
async fn docker_volume_add(name: String, driver: String, state: State<'_, AppState>) -> Result<String, String> {
    let name = name.trim().to_string();
    if !name.is_empty() { valid_docker_name(&name)?; }
    let driver = if driver.trim().is_empty() { "local".to_string() } else {
        let d = driver.trim().to_string();
        if d != "local" { return Err("目前仅支持 local 驱动".into()); }
        d
    };
    let out = run_ok(state.inner(), &format!(
        "docker volume create -d {} {} && echo __LP_OK__",
        shell_quote(&driver), shell_quote(&name)
    )).await?;
    let vol = out.trim().to_string();
    Ok(format!("存储卷 {} 已创建", vol))
}

/// 清理未使用的存储卷
#[tauri::command]
async fn docker_volume_prune(state: State<'_, AppState>) -> Result<String, String> {
    let out = exec_remote(state.inner(),
        "docker volume prune -f 2>&1 | tail -n 2; echo __LP_END__").await?;
    Ok(before_end_marker(&out))
}

/// 删除存储卷
#[tauri::command]
async fn docker_volume_delete(name: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_docker_name(&name)?;
    run_ok(state.inner(), &format!("docker volume rm {} && echo __LP_OK__", shell_quote(&name))).await?;
    Ok(format!("存储卷 {} 已删除", name))
}

/// 设置页数据：/etc/docker/daemon.json 配置 + 系统信息，一次采集
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerSettings {
    installed: bool,
    daemon_raw: String,       // daemon.json 原文（配置文件编辑器）
    mirrors: Vec<String>,     // registry-mirrors 加速地址
    log_max_size: String,     // 日志切割 max-size
    log_max_file: String,     // 日志切割 max-file
    ipv6: bool,
    iptables: bool,
    live_restore: bool,
    cgroup_driver: String,    // cgroupfs / systemd / 空
    proxy_enabled: bool,
    proxy_http: String,
    proxy_https: String,
    proxy_no: String,
    fixed_cidr_v6: String,
    compose_path: String,
    compose_version: String,
    service_active: bool,
    // 系统信息（底部信息表）
    hostname: String,
    os_version: String,
    arch: String,
    kernel: String,
    cpu_cores: String,
    mem_size: String,
    docker_version: String,
    sock_path: String,
    data_root: String,
}

/// 设置页：读取 /etc/docker/daemon.json + 主机信息（一次 SSH 采集）
#[tauri::command]
async fn docker_settings_read(state: State<'_, AppState>) -> Result<DockerSettings, String> {
    let script = r#"
if ! command -v docker >/dev/null 2>&1; then echo "__LP_INST__ 0"; echo __LP_END__; exit 0; fi
echo "__LP_INST__ 1"
echo "__LP_DAEMON__"
base64 -w 0 /etc/docker/daemon.json 2>/dev/null
echo
echo "__LP_ACT__ $(systemctl is-active docker 2>/dev/null || echo unknown)"
if command -v docker-compose >/dev/null 2>&1; then echo "__LP_CMP__ $(command -v docker-compose)"
else echo "__LP_CMP__ docker compose（内置插件）"; fi
echo "__LP_CMPV__ $(docker compose version --short 2>/dev/null || docker-compose version --short 2>/dev/null)"
echo "__LP_HOST__ $(hostname)"
. /etc/os-release 2>/dev/null; echo "__LP_OS__ ${PRETTY_NAME:-unknown}"
echo "__LP_ARCH__ $(uname -m)"
echo "__LP_KERN__ $(uname -r)"
echo "__LP_CPU__ $(nproc 2>/dev/null)"
echo "__LP_MEM__ $(free -b 2>/dev/null | awk '/MemTotal/{printf "%.2f GB", $2/1073741824}')"
echo "__LP_VER__ $(docker version --format '{{.Server.Version}}' 2>/dev/null)"
echo "__LP_SOCK__ $(docker context inspect --format '{{.Endpoints.docker.Host}}' default 2>/dev/null || echo unix:///var/run/docker.sock)"
echo "__LP_ROOT__ $(docker info --format '{{.DockerRootDir}}' 2>/dev/null)"
echo __LP_END__"#;
    let out = exec_remote(state.inner(), script).await?;
    let mut s = DockerSettings {
        installed: false, daemon_raw: String::new(), mirrors: Vec::new(),
        log_max_size: String::new(), log_max_file: String::new(),
        ipv6: false, iptables: true, live_restore: false, cgroup_driver: String::new(),
        proxy_enabled: false, proxy_http: String::new(), proxy_https: String::new(), proxy_no: String::new(),
        fixed_cidr_v6: String::new(), compose_path: String::new(), compose_version: String::new(),
        service_active: false, hostname: String::new(), os_version: String::new(),
        arch: String::new(), kernel: String::new(), cpu_cores: String::new(), mem_size: String::new(),
        docker_version: String::new(), sock_path: String::new(), data_root: String::new(),
    };
    let mut daemon_b64 = String::new();
    let mut in_daemon = false;
    for line in out.lines() {
        let line = line.trim();
        if line == "__LP_END__" { break; }
        if line == "__LP_DAEMON__" { in_daemon = true; continue; }
        if let Some(v) = line.strip_prefix("__LP_INST__ ") { s.installed = v.trim() == "1"; }
        else if let Some(v) = line.strip_prefix("__LP_ACT__ ") { s.service_active = v.trim() == "active"; }
        else if let Some(v) = line.strip_prefix("__LP_CMP__ ") { s.compose_path = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_CMPV__ ") { s.compose_version = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_HOST__ ") { s.hostname = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_OS__ ") { s.os_version = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_ARCH__ ") { s.arch = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_KERN__ ") { s.kernel = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_CPU__ ") { s.cpu_cores = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_MEM__ ") { s.mem_size = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_VER__ ") { s.docker_version = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_SOCK__ ") { s.sock_path = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_ROOT__ ") { s.data_root = v.trim().to_string(); }
        else if in_daemon && !line.is_empty() {
            // base64 -w 0 输出末尾无换行，后续标记可能粘在同一行；base64 字母表不含 '_'，按 __LP_ 截断即可
            let seg = match line.find("__LP_") { Some(i) => &line[..i], None => line };
            if !seg.is_empty() { daemon_b64.push_str(seg); }
        }
    }
    if !daemon_b64.trim().is_empty() {
        if let Ok(bytes) = STANDARD.decode(daemon_b64.trim()) {
            let raw = String::from_utf8_lossy(&bytes).to_string();
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                s.mirrors = v.get("registry-mirrors").and_then(|x| x.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                s.log_max_size = v["log-opts"]["max-size"].as_str().unwrap_or("")
                    .trim_matches('"').to_string();
                s.log_max_file = v["log-opts"]["max-file"].as_str()
                    .map(|x| x.trim_matches('"').to_string())
                    .or_else(|| v["log-opts"]["max-file"].as_u64().map(|n| n.to_string()))
                    .unwrap_or_default();
                s.ipv6 = v["ipv6"].as_bool().unwrap_or(false);
                s.iptables = v["iptables"].as_bool().unwrap_or(true);
                s.live_restore = v["live-restore"].as_bool().unwrap_or(false);
                if let Some(opts) = v["exec-opts"].as_array() {
                    for o in opts.iter().filter_map(|x| x.as_str()) {
                        if let Some(d) = o.strip_prefix("native.cgroupdriver=") { s.cgroup_driver = d.to_string(); }
                    }
                }
                s.proxy_http = v["proxies"]["http-proxy"].as_str().unwrap_or("").to_string();
                s.proxy_https = v["proxies"]["https-proxy"].as_str().unwrap_or("").to_string();
                s.proxy_no = v["proxies"]["no-proxy"].as_str().unwrap_or("").to_string();
                s.proxy_enabled = !s.proxy_http.is_empty() || !s.proxy_https.is_empty();
                s.fixed_cidr_v6 = v["fixed-cidr-v6"].as_str().unwrap_or("").to_string();
            }
            s.daemon_raw = raw;
        }
    }
    Ok(s)
}

/// daemon.json 结构化补丁（保留未涉及的自定义键）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DaemonPatch {
    mirrors: Vec<String>,
    log_max_size: String,
    log_max_file: String,
    ipv6: bool,
    iptables: bool,
    live_restore: bool,
    cgroup_driver: String,
    proxy_enabled: bool,
    proxy_http: String,
    proxy_https: String,
    proxy_no: String,
    fixed_cidr_v6: String,
}

fn daemon_obj(root: &mut serde_json::Value) -> Result<&mut serde_json::Map<String, serde_json::Value>, String> {
    if !root.is_object() { return Err("daemon.json 顶层不是 JSON 对象，请用配置文件编辑器手工修正".into()); }
    Ok(root.as_object_mut().unwrap())
}

/// 设置页：合并保存 daemon.json（改前自动备份 daemon.json.lpanel-bak，需重启 docker 生效）
#[tauri::command]
async fn docker_settings_save(patch: DaemonPatch, state: State<'_, AppState>) -> Result<String, String> {
    // 读现有配置（echo 输出带换行，标记后还有 \n，trim_end_matches 删不掉——必须按 find 截断）
    let cur_raw = exec_remote(state.inner(),
        "base64 -w 0 /etc/docker/daemon.json 2>/dev/null; echo __LP_END__").await?;
    let cur_b64 = match cur_raw.find("__LP_END__") {
        Some(i) => cur_raw[..i].trim().to_string(),
        None => cur_raw.trim().to_string(),
    };
    let mut root: serde_json::Value = if cur_b64.is_empty() {
        serde_json::json!({})
    } else {
        let bytes = STANDARD.decode(&cur_b64).map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| format!("现有 daemon.json 解析失败，请先在配置文件编辑器中修正：{}", e))?
    };
    // 加速地址
    let mut mirrors = Vec::new();
    for m in &patch.mirrors {
        let m = m.trim().trim_end_matches('/').to_string();
        if m.is_empty() { continue; }
        if !m.starts_with("http://") && !m.starts_with("https://") {
            return Err(format!("加速地址需以 http(s):// 开头：{}", m));
        }
        mirrors.push(m);
    }
    let obj = daemon_obj(&mut root)?;
    if mirrors.is_empty() { obj.remove("registry-mirrors"); }
    else { obj.insert("registry-mirrors".into(), serde_json::json!(mirrors)); }
    // 日志切割
    if !patch.log_max_size.is_empty() || !patch.log_max_file.is_empty() {
        obj.insert("log-driver".into(), serde_json::json!("json-file"));
        let mut lo = serde_json::Map::new();
        if !patch.log_max_size.is_empty() { lo.insert("max-size".into(), serde_json::json!(patch.log_max_size.trim())); }
        if !patch.log_max_file.is_empty() { lo.insert("max-file".into(), serde_json::json!(patch.log_max_file.trim())); }
        obj.insert("log-opts".into(), serde_json::Value::Object(lo));
    } else { obj.remove("log-driver"); obj.remove("log-opts"); }
    // ipv6 / fixed-cidr-v6 / iptables / live-restore
    if patch.ipv6 { obj.insert("ipv6".into(), serde_json::json!(true)); } else { obj.remove("ipv6"); }
    let cidr = patch.fixed_cidr_v6.trim();
    if cidr.is_empty() { obj.remove("fixed-cidr-v6"); }
    else {
        if !cidr.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '/') {
            return Err(format!("ipv6 子网格式不合法：{}", cidr));
        }
        obj.insert("fixed-cidr-v6".into(), serde_json::json!(cidr));
    }
    obj.insert("iptables".into(), serde_json::json!(patch.iptables));
    if patch.live_restore { obj.insert("live-restore".into(), serde_json::json!(true)); } else { obj.remove("live-restore"); }
    // cgroup driver
    let cg = patch.cgroup_driver.trim().to_string();
    match cg.as_str() {
        "cgroupfs" | "systemd" => {
            if !obj.contains_key("exec-opts") { obj.insert("exec-opts".into(), serde_json::json!([])); }
            if let Some(arr) = obj.get_mut("exec-opts").and_then(|v| v.as_array_mut()) {
                arr.retain(|x| !x.as_str().map(|s| s.starts_with("native.cgroupdriver=")).unwrap_or(false));
                arr.push(serde_json::json!(format!("native.cgroupdriver={}", cg)));
            }
        }
        _ => {
            if let Some(arr) = obj.get_mut("exec-opts").and_then(|v| v.as_array_mut()) {
                arr.retain(|x| !x.as_str().map(|s| s.starts_with("native.cgroupdriver=")).unwrap_or(false));
            }
        }
    }
    // 代理
    if patch.proxy_enabled {
        let mut pr = serde_json::Map::new();
        if !patch.proxy_http.trim().is_empty() { pr.insert("http-proxy".into(), serde_json::json!(patch.proxy_http.trim())); }
        if !patch.proxy_https.trim().is_empty() { pr.insert("https-proxy".into(), serde_json::json!(patch.proxy_https.trim())); }
        if !patch.proxy_no.trim().is_empty() { pr.insert("no-proxy".into(), serde_json::json!(patch.proxy_no.trim())); }
        obj.insert("proxies".into(), serde_json::Value::Object(pr));
    } else { obj.remove("proxies"); }

    let new_text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    write_daemon_file(&new_text, state.inner()).await?;
    Ok("配置已保存".into())
}

/// 写 /etc/docker/daemon.json（base64 传输，写前备份 .lpanel-bak）
async fn write_daemon_file(text: &str, state: &AppState) -> Result<(), String> {
    let b = b64_encode(text);
    run_ok(state, &format!(
        "mkdir -p /etc/docker\n[ -f /etc/docker/daemon.json ] && cp -a /etc/docker/daemon.json /etc/docker/daemon.json.lpanel-bak\nprintf '%s' '{}' | base64 -d > /etc/docker/daemon.json\n[ -s /etc/docker/daemon.json ] && echo __LP_OK__", b
    )).await.map(|_| ())
}

/// 配置文件编辑器：整文件保存 daemon.json（Rust 侧先校验 JSON 合法性）
#[tauri::command]
async fn docker_daemon_save(raw_b64: String, state: State<'_, AppState>) -> Result<String, String> {
    let bytes = STANDARD.decode(raw_b64.trim()).map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "配置文件不是合法 UTF-8".to_string())?;
    serde_json::from_str::<serde_json::Value>(&text).map_err(|e| format!("JSON 格式错误：{}", e))?;
    write_daemon_file(&text, state.inner()).await?;
    Ok("daemon.json 已保存（重启 Docker 后生效）".into())
}

/// 私有仓库地址列表：存 /Lpanel/docker.reg.json
#[tauri::command]
async fn docker_private_reg_get(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let out = exec_remote(state.inner(),
        "cat /Lpanel/docker.reg.json 2>/dev/null; echo __LP_END__").await?;
    let raw = before_end_marker(&out);
    if raw.is_empty() { return Ok(Vec::new()); }
    match serde_json::from_str::<Vec<String>>(&raw) {
        Ok(list) => Ok(list),
        Err(_) => Ok(Vec::new()),
    }
}

/// 校验仓库地址（允许 http(s):// 前缀或缺省，只留 host[:port][/path]）
fn valid_registry_addr(addr: &str) -> Result<String, String> {
    let a = addr.trim().trim_end_matches('/');
    let bare = a.strip_prefix("https://").or_else(|| a.strip_prefix("http://")).unwrap_or(a);
    if bare.is_empty() || !bare.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '/' | '-' | '_')) {
        return Err(format!("仓库地址不合法：{}", addr));
    }
    Ok(bare.to_string())
}

#[tauri::command]
async fn docker_private_reg_save(list: Vec<String>, state: State<'_, AppState>) -> Result<String, String> {
    let mut cleaned = Vec::new();
    for a in &list {
        let a = a.trim();
        if a.is_empty() { continue; }
        cleaned.push(valid_registry_addr(a)?);
    }
    let b = b64_encode(&serde_json::to_string(&cleaned).map_err(|e| e.to_string())?);
    run_ok(state.inner(), &format!(
        "mkdir -p /Lpanel && printf '%s' '{}' | base64 -d > /Lpanel/docker.reg.json && echo __LP_OK__", b
    )).await?;
    Ok(format!("已保存 {} 个私有仓库地址", cleaned.len()))
}

/// 卸载 Docker（停止并 disable 服务、apt/yum 卸载软件包；保留 /var/lib/docker 数据目录）
#[tauri::command]
async fn docker_uninstall(state: State<'_, AppState>) -> Result<String, String> {
    let script = r#"
systemctl stop docker docker.socket containerd 2>/dev/null
systemctl disable docker containerd 2>/dev/null
if command -v apt-get >/dev/null 2>&1; then
  DEBIAN_FRONTEND=noninteractive apt-get -y purge docker-ce docker-ce-cli containerd.io docker-compose-plugin docker-compose 2>&1 | tail -n 3
elif command -v yum >/dev/null 2>&1; then
  yum -y remove docker-ce docker-ce-cli containerd.io docker-compose-plugin 2>&1 | tail -n 3
fi
if command -v docker >/dev/null 2>&1; then echo "__LP_RES__ docker 命令仍存在，请手动检查"
else echo "__LP_RES__ 卸载完成（/var/lib/docker 数据目录已保留）"; fi"#;
    let out = exec_remote(state.inner(), script).await?;
    Ok(out.trim().to_string())
}

/// 清理已停止的容器（docker container prune）
#[tauri::command]
async fn docker_container_prune(state: State<'_, AppState>) -> Result<String, String> {
    let out = exec_remote(state.inner(),
        "docker container prune -f 2>&1 | tail -n 2; echo __LP_END__").await?;
    Ok(before_end_marker(&out))
}

/// docker 服务操作：start / stop / restart
#[tauri::command]
async fn docker_service(action: String, state: State<'_, AppState>) -> Result<String, String> {
    let cmd = match action.as_str() {
        "start" => "systemctl start docker",
        "stop" => "systemctl stop docker",
        "restart" => "systemctl restart docker",
        _ => return Err("不支持的操作".into()),
    };
    run_ok(state.inner(), &format!("{} && echo __LP_OK__", cmd)).await?;
    Ok(format!("docker 服务已{}", match action.as_str() {
        "start" => "启动", "stop" => "停止", _ => "重启",
    }))
}

// ---------------------------------------------------------------- 系统监控日志
// 采集脚本（POSIX sh，cron 每分钟触发；只读 /proc，零依赖，随系统重启自动恢复）
// 数据按天存 CSV：ts|l1|l5|l15|cpu|mem|rkb|wkb|riops|wiops|upkb|downkb
const MON_SCRIPT: &str = r#"#!/bin/sh
# LPANEL-MON-V2
D=/Lpanel/monitor
mkdir -p "$D"
DAYS=$(cat "$D/days" 2>/dev/null)
case "$DAYS" in ''|*[!0-9]*) DAYS=30;; esac
[ "$DAYS" -ge 1 ] || DAYS=30
find "$D" -maxdepth 1 -name '2???-??-??.csv' -mtime +"$DAYS" -delete 2>/dev/null

NOW=$(date +%s)
set -- $(cat /proc/loadavg 2>/dev/null); L1=$1; L5=$2; L15=$3
set -- $(head -n 1 /proc/stat)
T=$(( $2+$3+$4+$5+$6+$7+$8+$9 )); I=$(( $5+$6 ))
MEM_T=$(awk '/^MemTotal:/{print $2}' /proc/meminfo)
MEM_A=$(awk '/^MemAvailable:/{print $2}' /proc/meminfo)
case "$MEM_A" in ''|*[!0-9]*) MEM_A=0;; esac
[ "$MEM_A" -eq 0 ] && MEM_A=$(awk '/^MemFree:/{f=$2}/^Buffers:/{b=$2}/^Cached:/{c=$2}END{print f+b+c}' /proc/meminfo)
set -- $(awk '$3 ~ /^(sd[a-z]+|vd[a-z]+|hd[a-z]+|xvd[a-z]+|nvme[0-9]+n[0-9]+)$/ {r+=$4; rs+=$6; w+=$8; ws+=$10} END{print r+0, rs+0, w+0, ws+0}' /proc/diskstats)
RIO=$1; RS=$2; WIO=$3; WS=$4
set -- $(awk '{ idx = index($0, ":"); if (idx > 0) { name = substr($0, 1, idx-1); gsub(/ /, "", name); if (name != "lo") { n = split(substr($0, idx+1), b, " "); rx += b[1]; tx += b[9] } } } END{print rx+0, tx+0}' /proc/net/dev)
RX=$1; TX=$2

PREV=$(cat "$D/state" 2>/dev/null)
set -- $PREV
if [ "$#" -ge 9 ]; then
  IT=$(( NOW - $1 ))
  DT=$(( T - $2 )); DI=$(( I - $3 ))
  DRS=$(( RS - $4 )); DWS=$(( WS - $5 ))
  DRIO=$(( RIO - $6 )); DWIO=$(( WIO - $7 ))
  DRX=$(( RX - $8 )); DTX=$(( TX - $9 ))
  [ "$IT" -ge 5 ] && [ "$IT" -le 3600 ] \
    && [ "$DT" -ge 0 ] && [ "$DI" -ge 0 ] \
    && [ "$DRS" -ge 0 ] && [ "$DWS" -ge 0 ] && [ "$DRIO" -ge 0 ] && [ "$DWIO" -ge 0 ] \
    && [ "$DRX" -ge 0 ] && [ "$DTX" -ge 0 ] && {
    LINE=$(awk -v now="$NOW" -v it="$IT" -v dt="$DT" -v di="$DI" \
      -v drs="$DRS" -v dws="$DWS" -v drio="$DRIO" -v dwio="$DWIO" -v drx="$DRX" -v dtx="$DTX" \
      -v l1="$L1" -v l5="$L5" -v l15="$L15" -v mt="$MEM_T" -v ma="$MEM_A" 'BEGIN{
      dtn = dt > 0 ? dt : 1
      cpu = (dt - di) * 100.0 / dtn
      if (cpu < 0) cpu = 0; if (cpu > 100) cpu = 100
      mem = mt > 0 ? (mt - ma) * 100.0 / mt : 0
      if (mem < 0) mem = 0; if (mem > 100) mem = 100
      printf "%d|%.2f|%.2f|%.2f|%.1f|%.1f|%.1f|%.1f|%.2f|%.2f|%.1f|%.1f", now, l1, l5, l15, cpu, mem, drs/2.0/it, dws/2.0/it, drio/it, dwio/it, dtx/1.0/it, drx/1.0/it
    }')
    echo "$LINE" >> "$D/$(date +%Y-%m-%d).csv"
    # ---- 进程快照：CPU/内存/磁盘IO 各取前5（合并去重），供图表悬浮详情 ----
    ps -eo pid,user,pcpu,rss,comm,args --no-headers 2>/dev/null | awk '{
      for (i = 1; i <= NF; i++) gsub(/\|/, "", $i)
      s = ""
      for (i = 6; i <= NF && i <= 12; i++) s = s $i " "
      printf "%s|%s|%s|%s|%s|%s\n", $1, $2, $3, $4, $5, substr(s, 1, 90)
    }' > "$D/ps_now"
    grep -H -e '^read_bytes' -e '^write_bytes' /proc/[0-9]*/io 2>/dev/null | awk -F':' '{ n = split($1, a, "/"); pid = a[3]; if ($2 == "read_bytes") r[pid] = $3 + 0; else w[pid] = $3 + 0 } END { for (p in r) printf "%s|%d|%d\n", p, r[p], w[p] + 0 }' > "$D/io_now"
    if [ -f "$D/iostate" ]; then
      awk -F'|' -v isf="$D/iostate" 'FILENAME == isf { pr[$1] = $2; pw[$1] = $3; next } { d = $2 - pr[$1]; e = $3 - pw[$1]; if (d < 0) d = 0; if (e < 0) e = 0; printf "%s|%d|%d\n", $1, int(d / it), int(e / it) }' "$D/iostate" "$D/io_now" > "$D/io_rate"
    else
      : > "$D/io_rate"
    fi
    mv "$D/io_now" "$D/iostate"
    {
      sort -t'|' -k3 -rn "$D/ps_now" | head -n 5 | awk -F'|' '{ printf "c|%s|%s|%s|%s|%s|%s\n", $1, $2, $3, $4, $5, $6 }'
      sort -t'|' -k4 -rn "$D/ps_now" | head -n 5 | awk -F'|' '{ printf "m|%s|%s|%s|%s|%s|%s\n", $1, $2, $3, $4, $5, $6 }'
      awk -F'|' -v iof="$D/io_rate" 'FILENAME == iof { r[$1] = $2; w[$1] = $3; next } { u[$1] = $2; c[$1] = $3; m[$1] = $4; nm[$1] = $5; ag[$1] = $6; pids[++n] = $1 } END { for (i = 1; i <= n; i++) { pid = pids[i]; if ((pid in r) && r[pid] + w[pid] > 0) printf "d|%s|%s|%s|%s|%s|%s|%d|%d\n", pid, u[pid], c[pid], m[pid], nm[pid], ag[pid], r[pid], w[pid] } }' "$D/io_rate" "$D/ps_now" | sort -t'|' -k8 -rn | head -n 5
    } | awk -F'|' -v now="$NOW" -v iof="$D/io_rate" 'FILENAME == iof { io[$1] = $2; iow[$1] = $3; next } { pid = $2; tag = $1; if (!(pid in seen)) { ord[++n] = pid; f[pid,3] = $3; f[pid,4] = $4; f[pid,5] = $5; f[pid,6] = $6; f[pid,7] = $7 } if (index(seen[pid], tag) == 0) seen[pid] = seen[pid] tag; if (NF >= 9) { rr[pid] = $8; ww[pid] = $9 } } END { for (k = 1; k <= n; k++) { pid = ord[k]; r = (pid in rr) ? rr[pid] : io[pid] + 0; w = (pid in ww) ? ww[pid] : iow[pid] + 0; printf "P|%s|%s|%s|%s|%s|%s|%s|%d|%d|%s\n", now, pid, f[pid,3], f[pid,4], f[pid,5], f[pid,6], f[pid,7], r, w, seen[pid] } }' "$D/io_rate" - >> "$D/$(date +%Y-%m-%d).csv"
  }
fi
echo "$NOW $T $I $RS $WS $RIO $WIO $RX $TX" > "$D/state"
"#;

/// 日期字符串校验：YYYY-MM-DD
fn valid_date_str(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b.iter().enumerate().all(|(i, c)| match i { 4 | 7 => *c == b'-', _ => c.is_ascii_digit() })
}

/// 监控状态
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MonStatus {
    installed: bool, // 采集脚本已安装
    enabled: bool,   // cron 任务存在
    days: u32,
    size_mb: u64,
    today_lines: u64,
}

#[tauri::command]
async fn monitor_status(state: State<'_, AppState>) -> Result<MonStatus, String> {
    let out = exec_remote(state.inner(), r#"
echo "__LP_INST__ $([ -f /Lpanel/monitor/collect.sh ] && echo 1 || echo 0)"
if crontab -l 2>/dev/null | grep -q LPANEL-MONITOR; then echo "__LP_ENA__ 1"; else echo "__LP_ENA__ 0"; fi
echo "__LP_DAYS__ $(cat /Lpanel/monitor/days 2>/dev/null)"
echo "__LP_SIZE__ $(du -sm /Lpanel/monitor 2>/dev/null | awk '{print $1}')"
echo "__LP_LINES__ $(wc -l < /Lpanel/monitor/$(date +%Y-%m-%d).csv 2>/dev/null)"
echo "__LP_VER__ $(grep -q 'LPANEL-MON-V2' /Lpanel/monitor/collect.sh 2>/dev/null && echo 1 || echo 0)"
echo __LP_END__"#).await?;
    // 旧版采集脚本静默升级到带进程快照的 V2
    if out.contains("__LP_VER__ 0") && out.contains("__LP_INST__ 1") {
        let b = b64_encode(MON_SCRIPT);
        let _ = run_ok(state.inner(), &format!(
            "printf '%s' '{b}' | base64 -d > /Lpanel/monitor/collect.sh && chmod 755 /Lpanel/monitor/collect.sh && echo __LP_OK__"
        )).await;
    }    let mut s = MonStatus { installed: false, enabled: false, days: 30, size_mb: 0, today_lines: 0 };
    for line in before_end_marker(&out).lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("__LP_INST__ ") { s.installed = v.trim() == "1"; }
        else if let Some(v) = line.strip_prefix("__LP_ENA__ ") { s.enabled = v.trim() == "1"; }
        else if let Some(v) = line.strip_prefix("__LP_DAYS__ ") {
            if let Ok(d) = v.trim().parse::<u32>() { if d > 0 { s.days = d; } }
        }
        else if let Some(v) = line.strip_prefix("__LP_SIZE__ ") {
            if let Ok(d) = v.trim().parse::<u64>() { s.size_mb = d; }
        }
        else if let Some(v) = line.strip_prefix("__LP_LINES__ ") {
            if let Ok(d) = v.trim().parse::<u64>() { s.today_lines = d; }
        }
    }
    Ok(s)
}

/// 开启监控：安装采集脚本 + 写入 cron 任务（每分钟），随系统重启自动恢复
#[tauri::command]
async fn monitor_enable(days: u32, state: State<'_, AppState>) -> Result<String, String> {
    let days = days.clamp(1, 3650);
    let b = b64_encode(MON_SCRIPT);
    run_ok(state.inner(), &format!(
        "mkdir -p /Lpanel/monitor\nprintf '%s' '{b}' | base64 -d > /Lpanel/monitor/collect.sh && chmod 755 /Lpanel/monitor/collect.sh\necho {days} > /Lpanel/monitor/days\n(crontab -l 2>/dev/null | grep -v LPANEL-MONITOR; echo '* * * * * /Lpanel/monitor/collect.sh >/dev/null 2>&1 #LPANEL-MONITOR') | crontab -\nif crontab -l 2>/dev/null | grep -q LPANEL-MONITOR; then echo __LP_OK__; else echo 'cron 写入失败'; fi"
    )).await?;
    Ok(format!("监控已开启：每分钟采集一次，数据保留 {} 天；cron 任务常驻，系统重启后自动恢复采集", days))
}

/// 停止监控：移除 cron 任务（已采集数据保留）
#[tauri::command]
async fn monitor_disable(state: State<'_, AppState>) -> Result<String, String> {
    run_ok(state.inner(), r#"
(crontab -l 2>/dev/null | grep -v LPANEL-MONITOR) | crontab -
if crontab -l 2>/dev/null | grep -q LPANEL-MONITOR; then echo '移除失败'
else echo __LP_OK__; fi"#).await?;
    Ok("监控已停止，采集任务已取消（已采集的数据保留）".into())
}

/// 修改保存天数
#[tauri::command]
async fn monitor_set_days(days: u32, state: State<'_, AppState>) -> Result<String, String> {
    let days = days.clamp(1, 3650);
    run_ok(state.inner(), &format!(
        "mkdir -p /Lpanel/monitor && echo {days} > /Lpanel/monitor/days && echo __LP_OK__"
    )).await?;
    Ok(format!("保存天数已改为 {} 天，超出期限的日志会在下次采集时自动清理", days))
}

/// 清空监控记录（保留采集脚本与状态）
#[tauri::command]
async fn monitor_clear(state: State<'_, AppState>) -> Result<String, String> {
    run_ok(state.inner(),
        "mkdir -p /Lpanel/monitor && rm -f /Lpanel/monitor/2????-??-??.csv && echo __LP_OK__").await?;
    Ok("监控记录已清空".into())
}

/// 查询指定日期（YYYY-MM-DD 列表）的监控数据
#[tauri::command]
async fn monitor_query(dates: Vec<String>, state: State<'_, AppState>) -> Result<String, String> {
    let files: Vec<String> = dates.iter()
        .map(|d| d.trim())
        .filter(|d| valid_date_str(d))
        .map(|d| format!("/Lpanel/monitor/{}.csv", d))
        .collect();
    if files.is_empty() { return Ok(String::new()); }
    let out = exec_remote(state.inner(), &format!(
        "for f in {}; do [ -f \"$f\" ] && cat \"$f\"; done 2>/dev/null\necho __LP_END__",
        files.join(" ")
    )).await?;
    Ok(before_end_marker(&out))
}

// ================================================================ 系统防火墙（ufw）

fn valid_fw_port(p: &str) -> bool {
    // 单端口或范围 8000:8010
    let parts: Vec<&str> = p.split(':').collect();
    if parts.is_empty() || parts.len() > 2 { return false; }
    parts.iter().all(|s| {
        !s.is_empty() && s.len() <= 5 && s.chars().all(|c| c.is_ascii_digit())
            && s.parse::<u32>().map(|n| (1..=65535).contains(&n)).unwrap_or(false)
    })
}

fn valid_fw_source(s: &str) -> bool {
    // IPv4/IPv6/CIDR/主机名（仅限安全字符集，长度受限）
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c|
        c.is_ascii_alphanumeric() || c == '.' || c == ':' || c == '/' || c == '-' || c == '_')
}

fn valid_fw_comment(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && !s.chars().any(|c|
        matches!(c, '\'' | '"' | '\\' | '$' | '`' | ';' | '|' | '&' | '<' | '>' | '\n' | '\r'))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FwRule {
    num: u32,        // ufw status numbered 的序号（删除用）
    spec: String,    // to 字段原文，如 80/tcp、Anywhere、192.168.1.5
    protocol: String,// tcp / udp / any
    port: String,    // 端口（无端口则为空 = 整机规则）
    action: String,  // allow / deny / reject / limit
    direction: String, // IN / OUT / FWD
    source: String,  // 来源
    comment: String, // 备注
    is_v6: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FwStatus {
    installed: bool,
    enabled: bool,
    ping_blocked: bool,
    rules: Vec<FwRule>,
}

/// 防火墙状态 + 规则列表（ufw status numbered）
#[tauri::command]
async fn fw_status(state: State<'_, AppState>) -> Result<FwStatus, String> {
    let script = r#"
if ! command -v ufw >/dev/null 2>&1; then echo __LP_NO__; exit 0; fi
echo "__LP_ENA__ $(ufw status 2>/dev/null | awk 'NR==1{print $2}')"
if grep -qs 'echo-request -j DROP' /etc/ufw/before.rules; then echo "__LP_PING__ 1"; else echo "__LP_PING__ 0"; fi
echo "__LP_RULES__"
ufw status numbered 2>/dev/null
echo __LP_END__"#;
    let out = exec_remote(state.inner(), script).await?;
    let body = before_end_marker(&out);
    if body.trim() == "__LP_NO__" {
        return Ok(FwStatus { installed: false, enabled: false, ping_blocked: false, rules: Vec::new() });
    }
    let mut st = FwStatus { installed: true, enabled: false, ping_blocked: false, rules: Vec::new() };
    let mut rules_part = String::new();
    for line in body.lines() {
        if let Some(v) = line.strip_prefix("__LP_ENA__ ") { st.enabled = v.trim() == "active"; }
        else if let Some(v) = line.strip_prefix("__LP_PING__ ") { st.ping_blocked = v.trim() == "1"; }
        else if line.trim() == "__LP_RULES__" { rules_part.clear(); }
        else { rules_part.push_str(line); rules_part.push('\n'); }
    }
    // 解析规则："[ 1] 80/tcp  ALLOW IN  Anywhere  # 备注"
    //         "[ 2] 80/tcp (v6)" / "Anywhere on eth0" / "(log)" 标记等
    for line in rules_part.lines() {
        let s = line.trim();
        if !s.starts_with('[') { continue; }
        let Some(rb) = s.find(']') else { continue };
        let Ok(num) = s[1..rb].trim().parse::<u32>() else { continue };
        let mut rest = s[rb + 1..].trim().to_string();
        // 尾部 "# 备注"（v6/log 标记可能在备注前后都出现）
        let comment = match rest.find('#') {
            Some(i) => { let c = rest[i + 1..].trim().to_string(); rest = rest[..i].trim().to_string(); c }
            None => String::new(),
        };
        // 逐 token 剥掉 (v6) / (log) / (log,rate) 等括号标记——v6 行的标记可能出现在
        // 行中（"22/tcp (v6) ALLOW IN Anywhere (v6)"），不能只剥行尾
        let mut is_v6 = false;
        let toks: Vec<&str> = rest.split_whitespace().filter(|t| {
            if t.starts_with('(') && t.ends_with(')') && t.len() >= 3 {
                let tag = &t[1..t.len() - 1];
                if tag.split(',').all(|p| matches!(p, "v6" | "log" | "rate" | "ipset")) {
                    if tag.contains("v6") { is_v6 = true; }
                    return false;
                }
            }
            true
        }).collect();
        // 找到 ALLOW/DENY/REJECT/LIMIT 动作 token 位置
        let Some(ai) = toks.iter().position(|t| {
            matches!(t.to_ascii_uppercase().as_str(), "ALLOW" | "DENY" | "REJECT" | "LIMIT")
        }) else { continue };
        if ai == 0 { continue; }
        let action_raw = toks[ai].to_ascii_lowercase();
        // to 字段：动作前所有 token；带网卡时形如 "Anywhere on eth0"，剥掉 "on <网卡>"
        let mut spec_toks: Vec<&str> = toks[..ai].to_vec();
        if spec_toks.len() >= 2 && spec_toks[spec_toks.len() - 2] == "on" {
            spec_toks.pop();
            spec_toks.pop();
        }
        let to = spec_toks.join(" ");
        let (direction, source) = if toks.len() > ai + 1 && matches!(toks[ai + 1], "IN" | "OUT" | "FWD") {
            (toks[ai + 1].to_string(), toks[ai + 2..].join(" "))
        } else {
            ("ALL".into(), toks[ai + 1..].join(" "))
        };
        let (protocol, port) = match to.split_once('/') {
            Some((p, proto)) if proto == "tcp" || proto == "udp" => (proto.to_string(), p.to_string()),
            _ => ("any".into(), if !to.is_empty() && to.chars().all(|c| c.is_ascii_digit()) { to.clone() } else { String::new() }),
        };
        st.rules.push(FwRule {
            num, spec: to, protocol, port,
            action: match action_raw.as_str() { "allow" | "deny" | "reject" | "limit" => action_raw, _ => "other".into() },
            direction, source, comment, is_v6,
        });
    }
    Ok(st)
}

/// 防火墙开关：ufw enable / disable
#[tauri::command]
async fn fw_set_enable(enable: bool, state: State<'_, AppState>) -> Result<String, String> {
    let cmd = if enable {
        "ufw --force enable && echo __LP_OK__"
    } else {
        "ufw disable && echo __LP_OK__"
    };
    run_ok(state.inner(), cmd).await
}

/// 禁 ping：改 /etc/ufw/before.rules 的 echo-request 规则并 reload
/// 注意：IPv4 段用 --icmp-type，IPv6 段用 --icmpv6-type，两者都含 "echo-request" 关键字；
/// 按行匹配（/echo-request/）一次性覆盖 v4+v6。防火墙未开启时规则不会载入内核，只写文件。
#[tauri::command]
async fn fw_set_ping(block: bool, state: State<'_, AppState>) -> Result<String, String> {
    let sed = if block {
        r#"sed -i '/echo-request/s/-j ACCEPT/-j DROP/' /etc/ufw/before.rules"#
    } else {
        r#"sed -i '/echo-request/s/-j DROP/-j ACCEPT/' /etc/ufw/before.rules"#
    };
    let out = run_ok(state.inner(), &format!(r#"
if [ ! -f /etc/ufw/before.rules ]; then echo "未找到 /etc/ufw/before.rules"; exit 1; fi
{}
if ufw status 2>/dev/null | grep -q 'Status: active'; then
  ufw reload >/dev/null || {{ echo 'ufw reload 失败'; exit 1; }}
  echo __LP_OK__
else
  echo "已写入配置（防火墙未开启，开启防火墙后生效）__LP_OK__"
fi"#, sed)).await?;
    Ok(out)
}

/// 添加规则（对齐宝塔：端口支持多值逗号分隔与 90-99 范围；端口留空 + 来源 = 纯 IP 规则；方向入站/出站）
#[tauri::command]
async fn fw_rule_add(
    action: String, port: String, proto: String, source: String, direction: String, comment: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let action = action.trim().to_string();
    if !matches!(action.as_str(), "allow" | "deny" | "limit") {
        return Err("策略仅支持 allow / deny / limit".into());
    }
    let direction = if direction.trim().is_empty() { "in".to_string() } else { direction.trim().to_string() };
    if !matches!(direction.as_str(), "in" | "out") { return Err("方向仅支持入站/出站".into()); }
    let source = source.trim().to_string();
    if !source.is_empty() && !valid_fw_source(&source) { return Err("来源 IP/网段格式不正确".into()); }
    if action == "limit" && (direction == "out" || !source.is_empty()) {
        return Err("\"限制\"策略仅支持入站且不指定来源的规则".into());
    }
    let proto = proto.trim().to_string();
    if !proto.is_empty() && proto != "tcp" && proto != "udp" { return Err("协议仅支持 tcp / udp".into()); }
    let comment = comment.trim().to_string();
    if !comment.is_empty() && !valid_fw_comment(&comment) { return Err("备注含有不允许的字符".into()); }

    // 端口：逗号分隔多值，90-99 范围转 ufw 的 90:99
    let mut ports: Vec<String> = Vec::new();
    for p in port.split(',') {
        let p = p.trim();
        if p.is_empty() { continue; }
        let p = p.replace('-', ":");
        if !valid_fw_port(&p) { return Err(format!("端口 {} 格式不正确（支持 80、8000:8010）", p)); }
        ports.push(p);
    }
    if ports.len() > 20 { return Err("一次最多添加 20 个端口".into()); }
    if ports.is_empty() && source.is_empty() { return Err("端口与来源至少填一项".into()); }

    let dir_flag = if direction == "out" { " out" } else { "" };
    let with_comment = |c: String| -> String {
        if comment.is_empty() { c } else { c + &format!(" comment {}", shell_quote(&comment)) }
    };
    let mut cmds: Vec<String> = Vec::new();
    if ports.is_empty() {
        // 纯 IP 规则：ufw deny from 1.2.3.4 / ufw deny out from 1.2.3.4
        cmds.push(with_comment(format!("ufw {}{} from {}", action, dir_flag, shell_quote(&source))));
    } else {
        for p in &ports {
            let c = if source.is_empty() {
                if proto.is_empty() {
                    format!("ufw {}{} {}", action, dir_flag, p)
                } else {
                    format!("ufw {}{} {}/{}", action, dir_flag, p, proto)
                }
            } else {
                format!("ufw {}{} from {} to any port {}", action, dir_flag, shell_quote(&source), p)
                    + &if proto.is_empty() { String::new() } else { format!(" proto {}", proto) }
            };
            cmds.push(with_comment(c));
        }
    }
    run_ok(state.inner(), &format!("{} && echo __LP_OK__", cmds.join(" && "))).await?;
    Ok(format!("已添加 {} 条规则", cmds.len()))
}

/// 删除规则（按 numbered 序号，倒序删除避免序号位移）
#[tauri::command]
async fn fw_rule_delete(nums: Vec<u32>, state: State<'_, AppState>) -> Result<String, String> {
    let mut nums = nums;
    nums.retain(|n| *n > 0 && *n <= 1000);
    nums.sort_unstable_by(|a, b| b.cmp(a));
    nums.dedup();
    if nums.is_empty() { return Err("未选择要删除的规则".into()); }
    let list = nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" ");
    run_ok(state.inner(), &format!(
        "for n in {}; do yes | ufw delete \"$n\" >/dev/null 2>&1 || {{ echo \"删除规则 $n 失败\"; exit 1; }}; done; echo __LP_OK__",
        list
    )).await
}

// ================================================================ SSH 管理

/// 登录日志条目
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SshLogEntry { time: String, user: String, ip: String, method: String, ok: bool }

/// 按天统计
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SshDayStat { date: String, succ: u32, fail: u32 }

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SshStatus {
    installed: bool,
    svc: String,          // ssh / sshd
    active: String,       // active / inactive / ...
    enabled: String,      // enabled / disabled / ...
    port: u16,
    password_auth: bool,
    pubkey_auth: bool,
    root_login: String,   // yes / without-password / no
    days: Vec<SshDayStat>,
    succ_total: u32,
    fail_total: u32,
}

/// 解析 sshd 登录日志行（journalctl 或 syslog 格式），返回条目列表（按时间正序）
fn parse_ssh_log_lines(text: &str) -> Vec<SshLogEntry> {
    const MONTHS: [(&str, u32); 12] = [
        ("Jan", 1), ("Feb", 2), ("Mar", 3), ("Apr", 4), ("May", 5), ("Jun", 6),
        ("Jul", 7), ("Aug", 8), ("Sep", 9), ("Oct", 10), ("Nov", 11), ("Dec", 12),
    ];
    // syslog 格式日志无年份，用当前年份近似（7 天窗口内仅跨年时有误差）
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let year = 1970 + now / 31_556_952;
    let mut out = Vec::new();
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() { continue; }
        // 提取日期、时刻与剩余部分
        let (date, tod, after_date) = if s.len() > 25 && s.as_bytes()[4] == b'-' {
            (s[..10].to_string(), s[11..19].to_string(), &s[11..])  // ISO: 2026-12-07T10:00:00+08:00 host ...
        } else {
            let mut month = 0u32; let mut day = 0u32;
            for (name, num) in MONTHS {
                if s.starts_with(name) {
                    month = num;
                    day = s[name.len()..].trim_start()
                        .split(' ').next().and_then(|x| x.parse().ok()).unwrap_or(0);
                    break;
                }
            }
            if month == 0 || day == 0 { continue; }
            let tk: Vec<&str> = s.split_whitespace().collect();
            let tod = if tk.len() >= 3 { tk[2].to_string() } else { String::new() };  // Mon DD HH:MM:SS
            (format!("{:04}-{:02}-{:02}", year, month, day), tod, after_syslog_head(s))
        };
        let ts = if tod.is_empty() { date.clone() } else { format!("{} {}", date, tod) };
        // 取 sshd[...] / sshd-session[...]: 之后的消息（OpenSSH 9.8+ 标识为 sshd-session）
        let Some(p) = after_date.find("sshd") else { continue };
        let after = &after_date[p..];
        let Some(q) = after.find("]: ") else { continue };
        let msg = after[q + 3..].trim();
        let entry = if let Some(r) = msg.strip_prefix("Accepted ") {
            let method = r.split_whitespace().next().unwrap_or("").to_string();
            let (user, ip) = parse_for_from(msg);
            Some(SshLogEntry { time: ts, user, ip, method, ok: true })
        } else if msg.starts_with("Failed password for") || msg.starts_with("Invalid user") {
            let method = msg.split_whitespace().nth(1).unwrap_or("").to_string();
            let (user, ip) = parse_for_from(msg);
            Some(SshLogEntry { time: ts, user, ip, method, ok: false })
        } else { None };
        if let Some(e) = entry { out.push(e); }
    }
    out
}

fn after_syslog_head(s: &str) -> &str {
    // 跳过 "Mon DD HH:MM:SS " 头部（15 字符），剩下 host sshd[...]: ...
    s.get(15..).unwrap_or("")
}

fn parse_for_from(msg: &str) -> (String, String) {
    let mut user = String::new();
    let mut ip = String::new();
    let mut t = msg.split_whitespace().peekable();
    while let Some(w) = t.next() {
        if w == "for" {
            if t.peek() == Some(&"invalid") { t.next(); t.next(); }
            if let Some(u) = t.next() { user = u.to_string(); }
        }
        if w == "from" { if let Some(i) = t.next() { ip = i.to_string(); } }
    }
    (user, ip)
}

/// SSH 登录记录扫描脚本：
/// 1) journald（全量按 sshd 行过滤，兼容 OpenSSH 9.8+ 的 sshd-session 标识）
/// 2) 常见日志文件（auth.log/secure/messages/syslog）
/// 3) last / lastb 兜底——journald 非持久化时重启会清空日志，但 wtmp/btmp 仍保留
const SSH_LOG_SCAN_SH: &str = r#"
{
  if command -v journalctl >/dev/null 2>&1; then journalctl --since "7 days ago" --no-pager 2>/dev/null; fi
  cat /var/log/auth.log /var/log/auth.log.1 /var/log/secure /var/log/secure.1 /var/log/messages /var/log/syslog 2>/dev/null
} | grep -E "sshd(-session)?\[[0-9]+\]: (Accepted|Failed password|Invalid user)" | tail -n 3000
echo __LP_LAST__
LC_ALL=C last -F -n 200 2>/dev/null
echo __LP_LASTB__
LC_ALL=C lastb -F -n 200 2>/dev/null
"#;

const MONTH_NAMES: [(&str, u32); 12] = [
    ("Jan", 1), ("Feb", 2), ("Mar", 3), ("Apr", 4), ("May", 5), ("Jun", 6),
    ("Jul", 7), ("Aug", 8), ("Sep", 9), ("Oct", 10), ("Nov", 11), ("Dec", 12),
];

fn month_no(name: &str) -> Option<u32> {
    MONTH_NAMES.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

fn is_weekday(s: &str) -> bool {
    matches!(s, "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun")
}

/// 解析 `last -F` / `lastb -F` 输出（LC_ALL=C）：
/// user  tty  host  [Www] Mon DD HH:MM:SS YYYY ...
fn parse_last_lines(text: &str, failed: bool) -> Vec<SshLogEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with("wtmp begins") || s.starts_with("btmp begins") { continue; }
        let tk: Vec<&str> = s.split_whitespace().collect();
        if tk.len() < 6 { continue; }
        let user = tk[0];
        if matches!(user, "reboot" | "shutdown" | "wtmp" | "btmp") { continue; }
        let tty = tk[1];
        if tty.starts_with("system") { continue; }
        // 本机控制台登录或无主机名：tk[2] 直接是星期/月份
        let has_host = !is_weekday(tk[2]) && month_no(tk[2]).is_none();
        let host = if has_host { tk[2] } else { "" };
        // SSH 相关：pts 会话 / lastb 的 ssh:notty / 有来源 IP；过滤纯本地 tty 登录
        if tty.starts_with("tty") && host.is_empty() { continue; }
        let start = if has_host { 3 } else { 2 };
        let mut mi = None;
        for (k, tok) in tk.iter().enumerate().skip(start).take(4) {
            if month_no(tok).is_some() { mi = Some(k); break; }
        }
        let Some(mi) = mi else { continue };
        let month = month_no(tk[mi]).unwrap_or(1);
        let day: u32 = tk.get(mi + 1).and_then(|x| x.parse().ok()).unwrap_or(0);
        let tod = tk.get(mi + 2).copied().unwrap_or("00:00:00").to_string();
        let year: u32 = tk.get(mi + 3).and_then(|x| x.parse().ok()).unwrap_or(1970);
        if day == 0 { continue; }
        out.push(SshLogEntry {
            time: format!("{:04}-{:02}-{:02} {}", year, month, day, tod),
            user: user.to_string(),
            ip: host.to_string(),
            method: String::new(),
            ok: !failed,
        });
    }
    out
}

/// 解析扫描脚本输出：优先 sshd 日志；为空则回退 last/lastb（按时间正序）
fn ssh_entries_from_scan(text: &str) -> Vec<SshLogEntry> {
    let (main_txt, rest) = match text.find("__LP_LAST__") {
        Some(i) => (&text[..i], &text[i + "__LP_LAST__".len()..]),
        None => (text, ""),
    };
    let mut entries = parse_ssh_log_lines(main_txt);
    if entries.is_empty() && !rest.is_empty() {
        let (last_txt, lastb_txt) = match rest.find("__LP_LASTB__") {
            Some(j) => (&rest[..j], &rest[j + "__LP_LASTB__".len()..]),
            None => (rest, ""),
        };
        entries = parse_last_lines(last_txt, false);
        entries.extend(parse_last_lines(lastb_txt, true));
    }
    entries.sort_by(|a, b| a.time.cmp(&b.time));
    entries
}

/// SSH 状态 + 登录统计
#[tauri::command]
async fn ssh_status(state: State<'_, AppState>) -> Result<SshStatus, String> {
    let mut script = String::from(r#"
if ! command -v sshd >/dev/null 2>&1 && [ ! -x /usr/sbin/sshd ]; then echo __LP_NO__; exit 0; fi
SVC=ssh; systemctl is-active ssh >/dev/null 2>&1 || SVC=sshd
echo "__LP_SVC__ $SVC"
echo "__LP_ACT__ $(systemctl is-active "$SVC" 2>/dev/null || echo unknown)"
echo "__LP_ENA__ $(systemctl is-enabled "$SVC" 2>/dev/null || echo unknown)"
SSHD_BIN=$(command -v sshd || echo /usr/sbin/sshd)
"$SSHD_BIN" -T 2>/dev/null | grep -E '^(port|passwordauthentication|pubkeyauthentication|permitrootlogin) '
echo "__LP_LOG__"
"#);
    script.push_str(SSH_LOG_SCAN_SH);
    script.push_str("echo __LP_END__");
    let out = exec_remote(state.inner(), &script).await?;
    if out.trim() == "__LP_NO__" {
        return Ok(SshStatus { installed: false, svc: String::new(), active: String::new(), enabled: String::new(),
            port: 22, password_auth: true, pubkey_auth: true, root_login: "yes".into(), days: Vec::new(), succ_total: 0, fail_total: 0 });
    }
    let mut st = SshStatus { installed: true, svc: "ssh".into(), active: "unknown".into(), enabled: "unknown".into(),
        port: 22, password_auth: true, pubkey_auth: true, root_login: "yes".into(), days: Vec::new(), succ_total: 0, fail_total: 0 };
    let mut log_part = String::new();
    let mut in_log = false;
    for line in out.lines() {
        if let Some(v) = line.strip_prefix("__LP_SVC__ ") { st.svc = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_ACT__ ") { st.active = v.trim().to_string(); }
        else if let Some(v) = line.strip_prefix("__LP_ENA__ ") { st.enabled = v.trim().to_string(); }
        else if line.trim() == "__LP_LOG__" { in_log = true; }
        else if line.trim() == "__LP_END__" { break; }
        else if in_log { log_part.push_str(line); log_part.push('\n'); }
        else {
            let l = line.trim().to_ascii_lowercase();
            if let Some(v) = l.strip_prefix("port ") { st.port = v.trim().parse().unwrap_or(22); }
            else if let Some(v) = l.strip_prefix("passwordauthentication ") { st.password_auth = v.trim() == "yes"; }
            else if let Some(v) = l.strip_prefix("pubkeyauthentication ") { st.pubkey_auth = v.trim() == "yes"; }
            else if let Some(v) = l.strip_prefix("permitrootlogin ") { st.root_login = v.trim().to_string(); }
        }
    }
    let entries = ssh_entries_from_scan(&log_part);
    let mut map: std::collections::BTreeMap<String, (u32, u32)> = std::collections::BTreeMap::new();
    for e in &entries {
        let day = e.time.get(..10).unwrap_or(&e.time).to_string();
        let c = map.entry(day).or_insert((0, 0));
        if e.ok { c.0 += 1; st.succ_total += 1; } else { c.1 += 1; st.fail_total += 1; }
    }
    st.days = map.into_iter().map(|(date, (succ, fail))| SshDayStat { date, succ, fail }).collect();
    Ok(st)
}

/// SSH 登录日志（最近条目，正序）
#[tauri::command]
async fn ssh_logs_get(state: State<'_, AppState>) -> Result<Vec<SshLogEntry>, String> {
    let script = format!("{}\necho __LP_END__", SSH_LOG_SCAN_SH);
    let out = exec_remote(state.inner(), &script).await?;
    Ok(ssh_entries_from_scan(&before_end_marker(&out)))
}

/// SSH 服务启停（enable: systemctl enable --now / disable --now）
#[tauri::command]
async fn ssh_service_set(enable: bool, state: State<'_, AppState>) -> Result<String, String> {
    let cmd = if enable { "systemctl enable --now {svc}" } else { "systemctl disable --now {svc}" };
    run_ok(state.inner(), &format!(
        "SVC=ssh; systemctl is-active ssh >/dev/null 2>&1 || SVC=sshd; {c} >/dev/null 2>&1 && echo __LP_OK__ || echo 操作失败",
        c = cmd.replace("{svc}", "$SVC")
    )).await
}

/// 修改 sshd 配置（端口/密码登录/密钥登录/Root 登录），改前备份、改后 sshd -t 校验再 reload
#[tauri::command]
async fn ssh_config_save(
    port: Option<u16>, password_auth: Option<bool>, pubkey_auth: Option<bool>,
    root_login: Option<String>, state: State<'_, AppState>,
) -> Result<String, String> {
    let mut sets: Vec<(String, String)> = Vec::new();
    if let Some(p) = port {
        if p == 0 { return Err("端口范围 1-65535".into()); }
        sets.push(("Port".into(), p.to_string()));
    }
    if let Some(b) = password_auth { sets.push(("PasswordAuthentication".into(), if b { "yes" } else { "no" }.into())); }
    if let Some(b) = pubkey_auth { sets.push(("PubkeyAuthentication".into(), if b { "yes" } else { "no" }.into())); }
    if let Some(r) = root_login {
        let r = r.trim().to_string();
        if !matches!(r.as_str(), "yes" | "without-password" | "no") { return Err("Root 登录策略取值不合法".into()); }
        sets.push(("PermitRootLogin".into(), r));
    }
    if sets.is_empty() { return Ok("没有需要修改的配置".into()); }
    let mut script = String::from("cp /etc/ssh/sshd_config /etc/ssh/sshd_config.lpanel-bak 2>/dev/null\n");
    for (k, v) in &sets {
        // 主配置：替换已有行（含注释行），否则追加
        script += &format!("sed -i -E 's/^\\s*#?\\s*{k}\\s+.*/{k} {v}/I' /etc/ssh/sshd_config\n");
        script += &format!("grep -qiE '^\\s*{k}\\s' /etc/ssh/sshd_config || echo '{k} {v}' >> /etc/ssh/sshd_config\n");
    }
    // sshd_config.d 片段优先级更高（Include 在文件头），注释掉冲突键
    script += "sed -i -E 's/^\\s*(Port|PasswordAuthentication|PubkeyAuthentication|PermitRootLogin)\\s/# \\1 /' /etc/ssh/sshd_config.d/*.conf 2>/dev/null\n";
    script += r#"
SSHD_BIN=$(command -v sshd || echo /usr/sbin/sshd)
if ! "$SSHD_BIN" -t 2>/dev/null; then
  cp /etc/ssh/sshd_config.lpanel-bak /etc/ssh/sshd_config 2>/dev/null
  echo "__LP_ERR__sshd 配置校验失败，已回滚原配置"
  exit 0
fi
systemctl reload ssh 2>/dev/null || systemctl reload sshd 2>/dev/null || systemctl restart ssh 2>/dev/null || systemctl restart sshd 2>/dev/null
echo "__LP_OK__配置已保存并生效""#;
    let out = exec_remote(state.inner(), &script).await?;
    if let Some(i) = out.find("__LP_ERR__") {
        return Err(out[i + 10..].lines().next().unwrap_or("保存失败").to_string());
    }
    if !out.contains("__LP_OK__") { return Err("保存失败：服务器未确认生效".into()); }
    Ok("SSH 配置已保存并生效".into())
}

/// 重置 Root 密码（password_b64 为 "root:密码" 的 base64）
#[tauri::command]
async fn ssh_root_password_set(password_b64: String, state: State<'_, AppState>) -> Result<String, String> {
    use base64::Engine;
    let decoded = base64::engine::general_purpose::STANDARD.decode(password_b64.trim())
        .map_err(|_| "密码数据解码失败".to_string())?;
    let pair = String::from_utf8(decoded).map_err(|_| "密码数据格式错误".to_string())?;
    if !pair.starts_with("root:") { return Err("数据格式错误".into()); }
    let pass = &pair[5..];
    if pass.len() < 6 { return Err("密码长度至少 6 位".into()); }
    if pass.chars().any(|c| c.is_whitespace()) { return Err("密码不能包含空格/换行等空白字符".into()); }
    if !pass.is_ascii() { return Err("密码请使用 ASCII 可见字符".into()); }
    run_ok(state.inner(), &format!(
        "echo {} | base64 -d | chpasswd && echo __LP_OK__", password_b64.trim()
    )).await?;
    Ok("Root 密码已重置".into())
}

/// 读取 Root 公钥（authorized_keys）
#[tauri::command]
async fn ssh_root_key_read(state: State<'_, AppState>) -> Result<String, String> {
    let out = exec_remote(state.inner(),
        "base64 /root/.ssh/authorized_keys 2>/dev/null | tr -d '\\n'; echo __LP_OK__").await?;
    let i = out.find("__LP_OK__").ok_or("读取失败")?;
    let b64 = out[..i].trim().to_string();
    if b64.is_empty() { return Ok(String::new()); }
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD.decode(&b64).map_err(|_| "解码失败".to_string())?;
    String::from_utf8(raw).map_err(|_| "编码错误".to_string())
}

/// SSH 系统账号列表（shell 可登录的账号 + root），含锁定状态
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SshAccount { name: String, uid: u32, home: String, shell: String, locked: bool }

#[tauri::command]
async fn ssh_accounts_list(state: State<'_, AppState>) -> Result<Vec<SshAccount>, String> {
    let out = exec_remote(state.inner(), r#"
base64 /etc/passwd 2>/dev/null | tr -d '\n'; echo __LP_P__
base64 /etc/shadow 2>/dev/null | tr -d '\n'; echo __LP_S__
echo __LP_END__"#).await?;
    let get = |m: &str, end: &str| -> String {
        let s = match out.find(m) { Some(i) => &out[i + m.len()..], None => return String::new() };
        match s.find(end) { Some(j) => s[..j].to_string(), None => String::new() }
    };
    use base64::Engine;
    let dec = |b: &str| -> String {
        base64::engine::general_purpose::STANDARD.decode(b.trim())
            .ok().and_then(|r| String::from_utf8(r).ok()).unwrap_or_default()
    };
    let passwd = dec(&get("__LP_P__", "__LP_S__"));
    let shadow = dec(&get("__LP_S__", "__LP_END__"));
    let locked: std::collections::HashSet<&str> = shadow.lines()
        .filter(|l| l.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.') && (l.contains(":!") || l.contains(":!*") || l.contains(":*!")))
        .filter_map(|l| l.split(':').next()).collect();
    let mut list = Vec::new();
    for line in passwd.lines() {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() < 7 { continue; }
        let uid: u32 = f[2].parse().unwrap_or(0);
        let shell = f[6].to_string();
        let login_shell = !shell.ends_with("false") && !shell.ends_with("nologin");
        if !(uid == 0 || (uid >= 1000 && uid < 65534) || login_shell) { continue; }
        list.push(SshAccount {
            name: f[0].to_string(), uid,
            home: f[5].to_string(), shell,
            locked: locked.contains(f[0]) || f[1] == "*",
        });
    }
    list.sort_by_key(|a| a.uid);
    Ok(list)
}

/// 账号操作：lock / unlock / del / setpass（password_b64 为 "user:密码"）
#[tauri::command]
async fn ssh_account_action(
    name: String, action: String, password_b64: Option<String>, state: State<'_, AppState>,
) -> Result<String, String> {
    valid_docker_name(&name).map_err(|_| "用户名格式不正确".to_string())?;
    match action.as_str() {
        "lock" => run_ok(state.inner(), &format!("usermod -L {} && echo __LP_OK__", shell_quote(&name))).await.map(|_| format!("用户 {} 已锁定", name)),
        "unlock" => run_ok(state.inner(), &format!("usermod -U {} && echo __LP_OK__", shell_quote(&name))).await.map(|_| format!("用户 {} 已解锁", name)),
        "del" => {
            if name == "root" { return Err("不能删除 root 账号".into()); }
            run_ok(state.inner(), &format!(
                "[ \"$(id -u {n})\" -ge 1000 ] && userdel -r {n} && echo __LP_OK__ || echo 该账号为系统账号，不允许删除",
                n = shell_quote(&name)
            )).await
        }
        "setpass" => {
            let b64 = password_b64.ok_or("缺少密码数据")?;
            use base64::Engine;
            let pair = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b64.trim())
                .map_err(|_| "数据解码失败".to_string())?).map_err(|_| "数据格式错误".to_string())?;
            if !pair.starts_with(&format!("{}:", name)) { return Err("数据格式错误".into()); }
            let pass = &pair[name.len() + 1..];
            if pass.len() < 6 { return Err("密码长度至少 6 位".into()); }
            if pass.chars().any(|c| c.is_whitespace()) || !pass.is_ascii() { return Err("密码请使用无空白的 ASCII 字符".into()); }
            run_ok(state.inner(), &format!("echo {} | base64 -d | chpasswd && echo __LP_OK__", b64.trim())).await?;
            Ok(format!("用户 {} 密码已修改", name))
        }
        _ => Err("不支持的操作".into()),
    }
}

/// 添加用户
#[tauri::command]
async fn ssh_account_add(
    name: String, password_b64: String, shell: String, state: State<'_, AppState>,
) -> Result<String, String> {
    valid_docker_name(&name).map_err(|_| "用户名格式不正确（字母开头，字母/数字/./-/_）".to_string())?;
    let shell = shell.trim().to_string();
    if !shell.is_empty() && !shell.starts_with('/') { return Err("Shell 路径不合法".into()); }
    use base64::Engine;
    let pair = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(password_b64.trim())
        .map_err(|_| "数据解码失败".to_string())?).map_err(|_| "数据格式错误".to_string())?;
    if !pair.starts_with(&format!("{}:", name)) { return Err("数据格式错误".into()); }
    let pass = &pair[name.len() + 1..];
    if pass.len() < 6 { return Err("密码长度至少 6 位".into()); }
    if pass.chars().any(|c| c.is_whitespace()) || !pass.is_ascii() { return Err("密码请使用无空白的 ASCII 字符".into()); }
    run_ok(state.inner(), &format!(
        "id {n} >/dev/null 2>&1 && echo 用户已存在 && exit 1; useradd -m {s} {n} && echo {b} | base64 -d | chpasswd && echo __LP_OK__",
        n = shell_quote(&name),
        s = if shell.is_empty() { String::new() } else { format!("-s {}", shell_quote(&shell)) },
        b = password_b64.trim()
    )).await?;
    Ok(format!("用户 {} 已创建", name))
}

// ================================================================ 文件管理

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FsEntry {
    name: String,
    path: String,
    kind: String,   // dir / file / link / other
    size: u64,
    mtime: String,  // YYYY-MM-DD HH:MM
    mode: String,   // 755
    owner: String,
    link: String,   // 符号链接目标
}

/// 绝对路径校验（禁止控制字符、超长），返回去掉尾部 / 的规范值
fn valid_abs_path(p: &str) -> Result<String, String> {
    let s = p.trim();
    if !s.starts_with('/') { return Err("路径必须以 / 开头".into()); }
    if s.len() > 1024 || s.chars().any(|c| c.is_control()) { return Err("路径不合法".into()); }
    Ok(if s == "/" { "/".to_string() } else { s.trim_end_matches('/').to_string() })
}

fn valid_file_name(n: &str) -> Result<String, String> {
    let name = n.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains('\t')
        || name.split('/').count() > 1 || name.chars().any(|c| c.is_control())
    {
        return Err("名称不合法：不能为空、不能含 / 或控制字符".into());
    }
    Ok(name.to_string())
}

fn join_path(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{}", name) } else { format!("{}/{}", dir, name) }
}

/// 解析 find -printf '%P\036%y\036%s\036时间\036模式\036所有者\036链接目标' 输出
fn parse_file_entries(text: &str, base: &str) -> Vec<FsEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with("__LP_") { continue; }
        let f: Vec<&str> = line.split('\u{1e}').collect();
        if f.len() < 7 { continue; }
        let rel = f[0];
        if rel.is_empty() || rel == "." { continue; }
        let name = rel.rsplit('/').next().unwrap_or(rel).to_string();
        let kind = match f[1] { "d" => "dir", "f" => "file", "l" => "link", _ => "other" };
        out.push(FsEntry {
            name,
            path: if base == "/" { format!("/{}", rel) } else { format!("{}/{}", base, rel) },
            kind: kind.to_string(),
            size: f[2].parse().unwrap_or(0),
            mtime: f[3].to_string(),
            mode: f[4].to_string(),
            owner: f[5].to_string(),
            link: f[6].to_string(),
        });
    }
    out.sort_by(|a, b| {
        let da = a.kind == "dir"; let db = b.kind == "dir";
        db.cmp(&da).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// 列出目录内容（含隐藏文件）
#[tauri::command]
async fn file_list(path: String, state: State<'_, AppState>) -> Result<Vec<FsEntry>, String> {
    let p = valid_abs_path(&path)?;
    let script = format!(r#"
cd {q} 2>/dev/null || {{ echo "__LP_ERR__目录不存在或没有访问权限"; exit 0; }}
find . -mindepth 1 -maxdepth 1 -printf '%P\036%y\036%s\036%TY-%Tm-%Td %TH:%TM\036%m\036%u\036%l\n' 2>/dev/null
echo __LP_END__"#, q = shell_quote(&p));
    let out = exec_remote(state.inner(), &script).await?;
    if let Some(i) = out.find("__LP_ERR__") {
        return Err(out[i + 10..].lines().next().unwrap_or("读取目录失败").to_string());
    }
    Ok(parse_file_entries(&before_end_marker(&out), &p))
}

/// 递归搜索（最多 6 层，结果上限 800 条）
#[tauri::command]
async fn file_search(path: String, query: String, state: State<'_, AppState>) -> Result<Vec<FsEntry>, String> {
    let p = valid_abs_path(&path)?;
    let q = query.trim();
    if q.is_empty() { return Err("请输入搜索关键字".into()); }
    if q.chars().any(|c| c.is_control()) || q.len() > 200 { return Err("关键字不合法".into()); }
    let script = format!(r#"
cd {q2} 2>/dev/null || {{ echo "__LP_ERR__目录不存在或没有访问权限"; exit 0; }}
find . -mindepth 1 -maxdepth 6 -iname {pat} -printf '%P\036%y\036%s\036%TY-%Tm-%Td %TH:%TM\036%m\036%u\036%l\n' 2>/dev/null | head -n 800
echo __LP_END__"#, q2 = shell_quote(&p), pat = shell_quote(&format!("*{}*", q)));
    let out = exec_remote(state.inner(), &script).await?;
    if let Some(i) = out.find("__LP_ERR__") {
        return Err(out[i + 10..].lines().next().unwrap_or("搜索失败").to_string());
    }
    Ok(parse_file_entries(&before_end_marker(&out), &p))
}

/// 新建目录
#[tauri::command]
async fn file_mkdir(dir: String, name: String, state: State<'_, AppState>) -> Result<String, String> {
    let d = valid_abs_path(&dir)?;
    let n = valid_file_name(&name)?;
    let target = join_path(&d, &n);
    run_ok(state.inner(), &format!(
        "[ -e {t} ] && {{ echo '已存在同名文件或目录'; exit 1; }}; mkdir -- {t} 2>/dev/null && echo __LP_OK__ || echo '创建目录失败（无权限？）'",
        t = shell_quote(&target)
    )).await?;
    Ok(format!("目录「{}」已创建", n))
}

/// 新建空文件
#[tauri::command]
async fn file_newfile(dir: String, name: String, state: State<'_, AppState>) -> Result<String, String> {
    let d = valid_abs_path(&dir)?;
    let n = valid_file_name(&name)?;
    let target = join_path(&d, &n);
    run_ok(state.inner(), &format!(
        "[ -e {t} ] && {{ echo '已存在同名文件或目录'; exit 1; }}; touch -- {t} 2>/dev/null && echo __LP_OK__ || echo '创建文件失败（无权限？）'",
        t = shell_quote(&target)
    )).await?;
    Ok(format!("文件「{}」已创建", n))
}

/// 重命名（仅同目录改名）
#[tauri::command]
async fn file_rename(path: String, new_name: String, state: State<'_, AppState>) -> Result<String, String> {
    let src = valid_abs_path(&path)?;
    if src == "/" { return Err("不能重命名根目录".into()); }
    let n = valid_file_name(&new_name)?;
    let parent = src.rsplit_once('/').map(|(a, _)| if a.is_empty() { "/" } else { a }).unwrap_or("/");
    let dst = join_path(parent, &n);
    run_ok(state.inner(), &format!(
        "[ -e {d} ] && {{ echo '目标名称已存在'; exit 1; }}; mv -- {s} {d} 2>/dev/null && echo __LP_OK__ || echo '重命名失败（无权限？）'",
        s = shell_quote(&src), d = shell_quote(&dst)
    )).await?;
    Ok(format!("已重命名为「{}」", n))
}

/// 批量删除
#[tauri::command]
async fn file_delete(paths: Vec<String>, state: State<'_, AppState>) -> Result<String, String> {
    if paths.is_empty() { return Err("未选择要删除的内容".into()); }
    let mut list = Vec::new();
    for p in &paths {
        let v = valid_abs_path(p)?;
        if v == "/" { return Err("不能删除根目录".into()); }
        list.push(shell_quote(&v));
    }
    run_ok(state.inner(), &format!(
        "for f in {l}; do rm -rf -- \"$f\" 2>/dev/null || {{ echo \"删除 $f 失败（无权限？）\"; exit 1; }}; done; echo __LP_OK__",
        l = list.join(" ")
    )).await?;
    Ok(format!("已删除 {} 项", paths.len()))
}

/// 复制 / 移动到目标目录（dest_dir 必须已存在）
#[tauri::command]
async fn file_transfer(path: String, dest_dir: String, cut: bool, state: State<'_, AppState>) -> Result<String, String> {
    let src = valid_abs_path(&path)?;
    let dd = valid_abs_path(&dest_dir)?;
    if src == "/" { return Err("不能操作根目录".into()); }
    if dd == src { return Err("目标目录不能是自身".into()); }
    let name = src.rsplit('/').next().unwrap_or("");
    if name.is_empty() { return Err("源路径不合法".into()); }
    let target = join_path(&dd, name);
    if target == src { return Err("目标位置与源相同".into()); }
    run_ok(state.inner(), &format!(
        "[ -d {dd} ] || {{ echo '目标目录不存在'; exit 1; }}; [ -e {t} ] && {{ echo '目标目录已有同名项'; exit 1; }}; {cmd} -- {s} {t} 2>/dev/null && echo __LP_OK__ || echo '操作失败（无权限？）'",
        dd = shell_quote(&dd), t = shell_quote(&target), s = shell_quote(&src),
        cmd = if cut { "mv" } else { "cp -a" }
    )).await?;
    Ok(format!("已{}到 {}", if cut { "移动" } else { "复制" }, dd))
}

/// 下载文件（base64，上限 50MB）
#[tauri::command]
async fn file_download(path: String, state: State<'_, AppState>) -> Result<String, String> {
    let p = valid_abs_path(&path)?;
    let script = format!(
        "[ -f {q} ] || {{ echo '不是普通文件'; exit 1; }}; sz=$(stat -c %s {q} 2>/dev/null || echo 0); \
         [ \"$sz\" -le 52428800 ] || {{ echo '文件超过 50MB，请用终端或 SFTP 下载'; exit 1; }}; \
         base64 {q} | tr -d '\\n'; echo __LP_OK__",
        q = shell_quote(&p)
    );
    let out = exec_remote(state.inner(), &script).await?;
    let i = out.find("__LP_OK__").ok_or_else(|| out.trim().to_string())?;
    Ok(out[..i].trim().to_string())
}

/// 上传文件（内容 base64，上限约 10MB）
#[tauri::command]
async fn file_upload(dir: String, rel: String, content_b64: String, state: State<'_, AppState>) -> Result<String, String> {
    let d = valid_abs_path(&dir)?;
    // rel 支持子目录（上传目录时形如 "网站/html/index.html"），逐段校验
    let rel = rel.replace('\\', "/");
    let segs: Vec<&str> = rel.split('/').filter(|x| !x.is_empty()).collect();
    if segs.is_empty() { return Err("上传路径不能为空".into()); }
    if segs.iter().any(|x| *x == "." || *x == ".." || x.chars().any(|c| c.is_control()) || x.len() > 255) {
        return Err("上传路径不合法".into());
    }
    let rel_clean = segs.join("/");
    let clean = content_b64.replace(['\n', '\r'], "");
    if clean.len() > 14_000_000 { return Err("文件过大（上限约 10MB）".into()); }
    if STANDARD.decode(&clean).is_err() { return Err("文件内容编码无效".into()); }
    let target = join_path(&d, &rel_clean);
    run_ok(state.inner(), &format!(
        "mkdir -p -- \"$(dirname -- {t})\" && base64 -d > {t} <<'LPB64'\n{b}\nLPB64\n[ -f {t} ] && echo __LP_OK__",
        t = shell_quote(&target), b = clean
    )).await?;
    Ok(format!("已上传 {}", rel_clean))
}

/// 打包下载结果
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveFile { name: String, data: String }

/// 打包下载多个文件/目录（tar.gz，base64，上限 50MB）
#[tauri::command]
async fn file_download_archive(paths: Vec<String>, state: State<'_, AppState>) -> Result<ArchiveFile, String> {
    if paths.is_empty() { return Err("未选择要下载的内容".into()); }
    let mut rels = Vec::new();
    for p in &paths {
        let v = valid_abs_path(p)?;
        if v == "/" { return Err("不能打包下载根目录".into()); }
        rels.push(shell_quote(v.trim_start_matches('/')));
    }
    let script = format!(r#"
tmp=$(mktemp /tmp/lp-dl-XXXXXX.tar.gz 2>/dev/null || echo /tmp/lp-dl-$$.tar.gz)
tar -czf "$tmp" -C / -- {l} 2>/dev/null || {{ rm -f "$tmp"; echo "打包失败（无权限？）"; exit 1; }}
sz=$(stat -c %s "$tmp" 2>/dev/null || echo 0)
if [ "$sz" -gt 52428800 ]; then rm -f "$tmp"; echo "打包后超过 50MB，请用终端或 SFTP 下载"; exit 1; fi
echo "__LP_NAME__lp_files_$(date +%Y%m%d_%H%M%S).tar.gz"
cat "$tmp" | base64 | tr -d '
'
rm -f "$tmp"
echo __LP_OK__"#, l = rels.join(" "));
    let out = exec_remote(state.inner(), &script).await?;
    let i = out.find("__LP_NAME__").ok_or_else(|| out.trim().to_string())?;
    let rest = &out[i + "__LP_NAME__".len()..];
    let nl = rest.find('\n').unwrap_or(0);
    let name = rest[..nl].trim().to_string();
    let body = &rest[nl + 1..];
    let j = body.find("__LP_OK__").ok_or_else(|| body.trim().to_string())?;
    Ok(ArchiveFile { name, data: body[..j].trim().to_string() })
}

/// 读取文本文件（UTF-8，上限 2MB）
#[tauri::command]
async fn file_read_text(path: String, state: State<'_, AppState>) -> Result<String, String> {
    let p = valid_abs_path(&path)?;
    let script = format!(
        "[ -f {q} ] || {{ echo '不是普通文件'; exit 1; }}; sz=$(stat -c %s {q} 2>/dev/null || echo 0); \
         [ \"$sz\" -le 2097152 ] || {{ echo '文件超过 2MB，请用下载功能'; exit 1; }}; \
         head -c 2097152 {q} | base64 | tr -d '\\n'; echo __LP_OK__",
        q = shell_quote(&p)
    );
    let out = exec_remote(state.inner(), &script).await?;
    let i = out.find("__LP_OK__").ok_or_else(|| out.trim().to_string())?;
    let b64 = out[..i].trim();
    let raw = STANDARD.decode(b64).map_err(|_| "解码失败".to_string())?;
    String::from_utf8(raw).map_err(|_| "该文件不是 UTF-8 文本，无法在线编辑".to_string())
}

/// 保存文本文件
#[tauri::command]
async fn file_write_text(path: String, content_b64: String, state: State<'_, AppState>) -> Result<String, String> {
    let p = valid_abs_path(&path)?;
    let clean = content_b64.replace(['\n', '\r'], "");
    if clean.len() > 6_000_000 { return Err("内容过大".into()); }
    if STANDARD.decode(&clean).is_err() { return Err("内容编码无效".into()); }
    run_ok(state.inner(), &format!(
        "base64 -d > {q} <<'LPB64'\n{b}\nLPB64\necho __LP_OK__",
        q = shell_quote(&p), b = clean
    )).await?;
    Ok("已保存".into())
}

/// 计算目录占用（du -sh）
#[tauri::command]
async fn file_dir_size(path: String, state: State<'_, AppState>) -> Result<String, String> {
    let p = valid_abs_path(&path)?;
    let out = exec_remote(state.inner(), &format!(
        "du -sh -- {q} 2>/dev/null | cut -f1; echo __LP_END__", q = shell_quote(&p)
    )).await?;
    let v = before_end_marker(&out).trim().to_string();
    Ok(if v.is_empty() { "-".into() } else { v })
}

/// 磁盘占用信息（size/used/avail）
#[tauri::command]
async fn file_disk_info(path: String, state: State<'_, AppState>) -> Result<String, String> {
    let p = valid_abs_path(&path)?;
    let out = exec_remote(state.inner(), &format!(
        "df -h --output=size,used,avail {q} 2>/dev/null | tail -n 1; echo __LP_END__", q = shell_quote(&p)
    )).await?;
    Ok(before_end_marker(&out).split_whitespace().collect::<Vec<_>>().join(" "))
}

/// 修改权限（八进制）
#[tauri::command]
async fn file_chmod(path: String, mode: String, state: State<'_, AppState>) -> Result<String, String> {
    let p = valid_abs_path(&path)?;
    let m = mode.trim();
    if !(3..=4).contains(&m.len()) || !m.chars().all(|c| c.is_ascii_digit()) {
        return Err("权限必须是 3-4 位八进制数字，如 755".into());
    }
    run_ok(state.inner(), &format!(
        "chmod {m} -- {q} 2>/dev/null && echo __LP_OK__ || echo '修改权限失败（无权限？）'",
        m = m, q = shell_quote(&p)
    )).await?;
    Ok(format!("权限已改为 {}", m))
}

// ================================================================ 计划任务 / 脚本库

const JOBS_ROOT: &str = "/var/lib/lpanel";

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
struct JobMeta {
    id: String,
    name: String,
    kind: String,        // task | script
    category: String,
    script_type: String, // shell | python
    user: String,
    cron: String,
    period_text: String,
    enabled: bool,
    lock: bool,
    rettype: String,
    note: String,
    created: String,
}

impl Default for JobMeta {
    fn default() -> Self {
        JobMeta {
            id: String::new(), name: String::new(), kind: "task".into(), category: "默认分类".into(),
            script_type: "shell".into(), user: "root".into(), cron: String::new(),
            period_text: String::new(), enabled: true, lock: true, rettype: "string".into(),
            note: String::new(), created: String::new(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JobItem {
    #[serde(flatten)]
    meta: JobMeta,
    last_run: String,
    last_dur: String,
    last_code: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct JobLog {
    time: String,
    dur: String,
    code: String,
    output: String,
}

/// 任务执行器：统一写日志、进程锁、按扩展名选解释器
const JOB_RUNNER_SH: &str = r#"#!/bin/sh
# Lpanel 任务执行器  run.sh <kind> <id>
kind="$1"; id="$2"
base=/var/lib/lpanel
dir="$base/${kind}s"
log="$base/logs/$kind-$id.log"
mkdir -p "$base/logs" "$base/locks"
script=""
for f in "$dir/$id.sh" "$dir/$id.py"; do
  if [ -f "$f" ]; then script="$f"; break; fi
done
[ -n "$script" ] || exit 0
case "$script" in
  *.py) interp=$(command -v python3 2>/dev/null || command -v python 2>/dev/null || echo python3) ;;
  *) interp=/bin/sh ;;
esac
run_job() {
  t0=$(date +%s)
  start=$(date '+%Y-%m-%d %H:%M:%S')
  out=$("$interp" "$script" 2>&1)
  code=$?
  dur=$(( $(date +%s) - t0 ))
  {
    printf '@@LP@@%s|%ss|%s\n' "$start" "$dur" "$code"
    printf '%s\n' "$out"
  } >> "$log"
  tail -n 4000 "$log" > "$log.tmp" 2>/dev/null && mv "$log.tmp" "$log"
}
if [ -f "$dir/$id.lock" ]; then
  exec 9>"$base/locks/$kind-$id.lock"
  flock -n 9 || exit 0
fi
cd "${HOME:-/}" 2>/dev/null || cd / 2>/dev/null || true
run_job
"#;

fn valid_job_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 40 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err("任务 ID 不合法".into());
    }
    Ok(())
}

fn valid_cron(expr: &str) -> Result<(), String> {
    let f: Vec<&str> = expr.split_whitespace().collect();
    if f.len() != 5 { return Err("执行周期不合法".into()); }
    if !f.iter().all(|x| x.chars().all(|c| c.is_ascii_digit() || matches!(c, '*' | '/' | ',' | '-'))) {
        return Err("执行周期不合法".into());
    }
    Ok(())
}

/// 生成任务 JSON + 脚本文件 + cron 注册（kind=task 且 enabled 时）
async fn job_write(state: &AppState, meta: &JobMeta, content: &str) -> Result<(), String> {
    let kind = if meta.kind == "script" { "script" } else { "task" };
    let ext = if meta.script_type == "python" { "py" } else { "sh" };
    let json = serde_json::to_string_pretty(meta).map_err(|e| format!("序列化失败 —— {}", e))?;
    let jb = STANDARD.encode(json.as_bytes());
    let cb = STANDARD.encode(content.as_bytes());

    // cron 行
    let cron_file = format!("/etc/cron.d/lpanel-{}-{}", kind, meta.id);
    let cron_block = if kind == "task" && meta.enabled {
        format!(
            "SHELL=/bin/sh\nPATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\n{} {} /bin/sh {}/bin/run.sh task {}\n",
            meta.cron, meta.user, JOBS_ROOT, meta.id
        )
    } else { String::new() };
    let cron_b64 = STANDARD.encode(cron_block.as_bytes());

    let script = format!(r#"
set -e
mkdir -p {root}/{k}s {root}/logs {root}/locks {root}/bin 2>/dev/null
echo {runner} | base64 -d > {root}/bin/run.sh
chmod 755 {root}/bin/run.sh
echo {jb} | base64 -d > {root}/{k}s/{id}.json
echo {cb} | base64 -d > {root}/{k}s/{id}.{ext}
chmod 755 {root}/{k}s/{id}.{ext}
if [ -f {root}/{k}s/{id}.lock ]; then :; else :; fi
if [ "{k}" = "task" ]; then
  if [ -n "{cronb}" ]; then
    echo {cron_b64} | base64 -d > {cron_file}
    chmod 644 {cron_file}
  else
    rm -f {cron_file}
  fi
fi
echo __LP_OK__
"#,
        root = JOBS_ROOT, k = kind, id = meta.id, ext = ext,
        cb = cb, jb = jb, cron_file = cron_file,
        cronb = if cron_block.is_empty() { "" } else { "1" },
        cron_b64 = cron_b64,
        runner = STANDARD.encode(JOB_RUNNER_SH.as_bytes()));
    run_ok(state, &script).await?;
    Ok(())
}

/// 任务/脚本列表（含上次执行信息）
#[tauri::command]
async fn jobs_list(kind: String, state: State<'_, AppState>) -> Result<Vec<JobItem>, String> {
    let kind = if kind == "script" { "script" } else { "task" };
    let script = format!(r#"
base={root}
d="$base/{k}s"; l="$base/logs"
mkdir -p "$d" "$l" 2>/dev/null
for f in "$d"/*.json; do
  [ -f "$f" ] || continue
  id=$(basename "$f" .json)
  echo "__LP_ID__$id"
  base64 "$f" | tr -d '\n'; echo
  echo "__LP_LAST__$(grep -h '^@@LP@@' "$l/{k}-$id.log" 2>/dev/null | tail -1)"
done
echo __LP_END__"#, root = JOBS_ROOT, k = kind);
    let out = exec_remote(state.inner(), &script).await?;
    let mut items: Vec<JobItem> = Vec::new();
    let text = before_end_marker(&out);
    let mut cur_id = String::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if let Some(id) = line.strip_prefix("__LP_ID__") { cur_id = id.trim().to_string(); continue; }
        if let Some(last) = line.strip_prefix("__LP_LAST__") {
            let mut parts = last.split('|');
            let time = parts.next().unwrap_or("").trim_start_matches("@@LP@@").to_string();
            let dur = parts.next().unwrap_or("").to_string();
            let code = parts.next().unwrap_or("").to_string();
            if let Some(it) = items.last_mut() {
                it.last_run = time; it.last_dur = dur; it.last_code = code;
            }
            continue;
        }
        if line.trim().is_empty() { continue; }
        if let Ok(raw) = STANDARD.decode(line.trim()) {
            if let Ok(txt) = String::from_utf8(raw) {
                if let Ok(mut meta) = serde_json::from_str::<JobMeta>(txt.trim()) {
                    if meta.id.is_empty() { meta.id = cur_id.clone(); }
                    items.push(JobItem { meta, last_run: String::new(), last_dur: String::new(), last_code: String::new() });
                }
            }
        }
    }
    items.sort_by(|a, b| b.meta.created.cmp(&a.meta.created));
    Ok(items)
}

/// 新建 / 保存任务或脚本
#[tauri::command]
async fn job_save(mut meta: JobMeta, content: String, state: State<'_, AppState>) -> Result<String, String> {
    meta.kind = if meta.kind == "script" { "script".into() } else { "task".into() };
    meta.script_type = if meta.script_type == "python" { "python".into() } else { "shell".into() };
    let name = meta.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(|c| c.is_control()) {
        return Err("任务名称不能为空且不超过 64 字".into());
    }
    meta.name = name;
    if meta.id.trim().is_empty() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        meta.id = format!("j{:x}{:03x}", now.as_secs(), now.subsec_millis());
    }
    valid_job_id(&meta.id)?;
    if meta.created.trim().is_empty() {
        let out = exec_remote(state.inner(), "date '+%Y-%m-%d %H:%M:%S'; echo __LP_END__").await?;
        meta.created = before_end_marker(&out).trim().to_string();
    }
    if meta.kind == "task" {
        valid_cron(&meta.cron)?;
        if meta.user.trim().is_empty() { meta.user = "root".into(); }
        if !meta.user.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err("执行用户不合法".into());
        }
    }
    if meta.category.trim().is_empty() { meta.category = "默认分类".into(); }
    if content.len() > 400_000 { return Err("脚本内容过大（上限 400KB）".into()); }

    job_write(state.inner(), &meta, &content).await?;
    Ok(meta.id)
}

/// 启用 / 停用任务（同步 cron 文件）
#[tauri::command]
async fn job_toggle(id: String, kind: String, enable: bool, state: State<'_, AppState>) -> Result<String, String> {
    valid_job_id(&id)?;
    let kind = if kind == "script" { "script" } else { "task" };
    // 读 JSON → 改 enabled → 重写（cron 一并重建）
    let out = exec_remote(state.inner(), &format!(
        "base64 {root}/{k}s/{id}.json 2>/dev/null | tr -d '\\n'; echo __LP_END__", root = JOBS_ROOT, k = kind, id = id
    )).await?;
    let b64 = before_end_marker(&out).trim().to_string();
    let raw = STANDARD.decode(&b64).map_err(|_| "读取任务失败".to_string())?;
    let txt = String::from_utf8(raw).map_err(|_| "任务数据损坏".to_string())?;
    let mut meta: JobMeta = serde_json::from_str(txt.trim()).map_err(|_| "任务数据损坏".to_string())?;
    meta.enabled = enable;
    let content_out = exec_remote(state.inner(), &format!(
        "base64 {root}/{k}s/{id}.sh 2>/dev/null || base64 {root}/{k}s/{id}.py 2>/dev/null; echo __LP_END__",
        root = JOBS_ROOT, k = kind, id = id
    )).await?;
    let cb64 = before_end_marker(&content_out).trim().replace('\n', "");
    let content = STANDARD.decode(&cb64).ok().and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
    if content.trim().is_empty() { return Err("读取脚本内容失败，已取消操作".into()); }
    job_write(state.inner(), &meta, &content).await?;
    Ok(if enable { "已启用".into() } else { "已停用".into() })
}

/// 删除任务/脚本（含 cron、日志、锁文件）
#[tauri::command]
async fn job_delete(id: String, kind: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_job_id(&id)?;
    let kind = if kind == "script" { "script" } else { "task" };
    run_ok(state.inner(), &format!(r#"
rm -f {root}/{k}s/{id}.json {root}/{k}s/{id}.sh {root}/{k}s/{id}.py {root}/{k}s/{id}.lock
rm -f {root}/logs/{k}-{id}.log {root}/locks/{k}-{id}.lock /etc/cron.d/lpanel-{k}-{id}
echo __LP_OK__"#, root = JOBS_ROOT, k = kind, id = id)).await?;
    Ok("已删除".into())
}

/// 读取任务/脚本内容（编辑用）
#[tauri::command]
async fn job_content(id: String, kind: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_job_id(&id)?;
    let kind = if kind == "script" { "script" } else { "task" };
    let out = exec_remote(state.inner(), &format!(
        "base64 {root}/{k}s/{id}.sh 2>/dev/null || base64 {root}/{k}s/{id}.py 2>/dev/null; echo __LP_END__",
        root = JOBS_ROOT, k = kind, id = id
    )).await?;
    let b64 = before_end_marker(&out).trim().replace('\n', "");
    if b64.is_empty() { return Ok(String::new()); }
    let raw = STANDARD.decode(&b64).map_err(|_| "读取失败".to_string())?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// 常用服务脚本预设：(id, 名称, 分类, 备注, 内容)
const SEED_SCRIPTS: &[(&str, &str, &str, &str, &str)] = &[
    ("seed-nginx-restart", "重启Nginx", "服务管理", "重启 Nginx 服务", r#"if systemctl list-unit-files 2>/dev/null | grep -q '^nginx'; then
  systemctl restart nginx
else
  /Lpanel/nginx/sbin/nginx -s reload 2>/dev/null || nginx -s reload
fi
echo done"#),
    ("seed-nginx-start", "启动Nginx", "服务管理", "启动 Nginx 服务", r#"systemctl start nginx 2>/dev/null || /Lpanel/nginx/sbin/nginx 2>/dev/null || nginx
echo done"#),
    ("seed-nginx-stop", "停止Nginx", "服务管理", "停止 Nginx 服务", r#"systemctl stop nginx 2>/dev/null || { /Lpanel/nginx/sbin/nginx -s stop 2>/dev/null || nginx -s stop 2>/dev/null; }
echo done"#),
    ("seed-nginx-reload", "重载Nginx配置", "服务管理", "不中断连接重载配置", r#"systemctl reload nginx 2>/dev/null || /Lpanel/nginx/sbin/nginx -s reload 2>/dev/null || nginx -s reload 2>/dev/null
echo done"#),
    ("seed-nginx-status", "获取Nginx状态", "服务管理", "输出 active 表示运行中", r#"st=$(systemctl is-active nginx 2>/dev/null)
[ -z "$st" ] || [ "$st" = "unknown" ] && { pgrep -x nginx >/dev/null 2>&1 && st=active || st=stopped; }
echo "$st""#),
    ("seed-mysql-restart", "重启MySQL", "服务管理", "重启 MySQL/MariaDB 服务", r#"for s in mysql mysqld mariadb; do
  [ "$(systemctl is-active "$s" 2>/dev/null)" = "active" ] && { systemctl restart "$s"; echo "done($s)"; exit 0; }
done
systemctl restart mysql 2>/dev/null || systemctl restart mysqld 2>/dev/null || service mysql restart 2>/dev/null
echo done"#),
    ("seed-mysql-start", "启动MySQL", "服务管理", "启动 MySQL/MariaDB", r#"for s in mysql mysqld mariadb; do systemctl start "$s" 2>/dev/null && { echo "done($s)"; exit 0; }; done
echo "未找到 MySQL 服务""#),
    ("seed-mysql-stop", "停止MySQL", "服务管理", "停止 MySQL/MariaDB", r#"for s in mysql mysqld mariadb; do [ "$(systemctl is-active "$s" 2>/dev/null)" = "active" ] && { systemctl stop "$s"; echo "done($s)"; exit 0; }; done
echo done"#),
    ("seed-mysql-status", "获取MySQL状态", "服务管理", "输出 running/stopped", r#"for s in mysql mysqld mariadb; do
  [ "$(systemctl is-active "$s" 2>/dev/null)" = "active" ] && { echo "running($s)"; exit 0; }
done
echo stopped"#),
    ("seed-redis-restart", "重启Redis", "服务管理", "重启 Redis 服务", r#"for s in redis redis-server; do systemctl restart "$s" 2>/dev/null && { echo "done($s)"; exit 0; }; done
echo "未找到 Redis 服务""#),
    ("seed-redis-status", "获取Redis状态", "服务管理", "输出 running/stopped", r#"for s in redis redis-server; do
  [ "$(systemctl is-active "$s" 2>/dev/null)" = "active" ] && { echo "running($s)"; exit 0; }
done
echo stopped"#),
    ("seed-php-restart", "重启PHP服务", "服务管理", "自动识别 php-fpm 单元名", r#"u=$(systemctl list-units --type=service --no-legend 'php*' 2>/dev/null | awk '{print $1}' | grep -i fpm | head -n1)
if [ -n "$u" ]; then systemctl restart "$u"; echo "done($u)"; else echo "未找到 PHP-FPM 服务"; fi"#),
    ("seed-php-status", "获取PHP服务状态", "服务管理", "输出 running/stopped", r#"u=$(systemctl list-units --type=service --no-legend 'php*' 2>/dev/null | awk '{print $1}' | grep -i fpm | head -n1)
if [ -z "$u" ]; then echo "未找到 PHP-FPM 服务"; exit 0; fi
st=$(systemctl is-active "$u" 2>/dev/null)
[ "$st" = "active" ] && echo "running($u)" || echo "stopped($u)""#),
    ("seed-docker-restart", "重启Docker", "服务管理", "重启 Docker 服务", "systemctl restart docker\necho done"),
    ("seed-docker-status", "获取Docker状态", "服务管理", "输出 running/stopped", r#"st=$(systemctl is-active docker 2>/dev/null)
echo "$st""#),
    ("seed-load-check", "系统负载检查", "负载监控", "输出 1/5/15 分钟平均负载", "uptime\necho done"),
    ("seed-mem-check", "内存使用率检查", "负载监控", "内存超过 90% 时需关注", r#"free -m | awk '/^Mem:/{printf "内存使用率 %.1f%%（已用 %dMB / 共 %dMB）\n", $3/$2*100, $3, $2}'
echo done"#),
    ("seed-disk-check", "磁盘使用率检查", "负载监控", "列出使用率 >=80% 的分区", r#"df -hP | awk 'NR>1 && $5+0>=80 {print $6" 使用率 "$5}'
echo done"#),
    ("seed-web-http-check", "检测网站HTTP状态", "网站监控", "默认检测 http://127.0.0.1/，可编辑 URL", r#"URL=${1:-http://127.0.0.1/}
out=$(curl -s -o /dev/null -w '%{http_code} %{time_total}s' -m 10 "$URL")
echo "$URL -> $out"
echo done"#),
    ("seed-ssl-expire", "检测SSL证书到期", "网站监控", "默认 example.com，可编辑域名", r#"DOMAIN=${1:-example.com}
end=$(echo | openssl s_client -servername "$DOMAIN" -connect "$DOMAIN:443" 2>/dev/null | openssl x509 -noout -enddate 2>/dev/null | cut -d= -f2)
if [ -z "$end" ]; then echo "无法获取证书（域名未部署 SSL？）"; exit 1; fi
echo "$DOMAIN 证书到期: $end"
echo done"#),
    ("seed-clear-logs", "清理系统日志", "其它", "清理 7 天前的归档日志", r#"journalctl --vacuum-time=7d 2>/dev/null | tail -1
find /var/log -type f \( -name '*.gz' -o -name '*.1' \) -mtime +7 -delete 2>/dev/null
echo done"#),
    ("seed-clear-tmp", "清理临时文件", "其它", "删除 /tmp 下 7 天未访问的文件", "find /tmp -mindepth 1 -mtime +7 -exec rm -rf {} + 2>/dev/null\necho done"),
    ("seed-backup-www", "备份网站目录", "其它", "打包到 /Lpanel/backup", r#"src=/Lpanel/wwwroot
[ -d "$src" ] || src=/www/wwwroot
[ -d "$src" ] || { echo "未找到网站目录"; exit 1; }
dst=/Lpanel/backup
mkdir -p "$dst"
tar -czf "$dst/wwwroot_$(date +%F_%H%M).tar.gz" "$src" 2>/dev/null && echo done || echo failed"#),
];

/// 导入常用服务脚本（幂等：已存在的不覆盖）
#[tauri::command]
async fn script_seed(state: State<'_, AppState>) -> Result<String, String> {
    let out = exec_remote(state.inner(), "date '+%Y-%m-%d %H:%M:%S'; echo __LP_END__").await?;
    let now = before_end_marker(&out).trim().to_string();
    let mut script = String::from("mkdir -p /var/lib/lpanel/scripts /var/lib/lpanel/logs /var/lib/lpanel/bin\n");
    script += &format!(
        "echo {} | base64 -d > /var/lib/lpanel/bin/run.sh\nchmod 755 /var/lib/lpanel/bin/run.sh\n",
        STANDARD.encode(JOB_RUNNER_SH.as_bytes())
    );
    let mut n = 0;
    for (id, name, cat, note, content) in SEED_SCRIPTS {
        let meta = JobMeta {
            id: id.to_string(), name: name.to_string(), kind: "script".into(), category: cat.to_string(),
            script_type: "shell".into(), user: "root".into(), cron: String::new(), period_text: String::new(),
            enabled: true, lock: true, rettype: "string".into(), note: note.to_string(), created: now.clone(),
        };
        let json = serde_json::to_string_pretty(&meta).unwrap_or_default();
        let jb = STANDARD.encode(json.as_bytes());
        let cb = STANDARD.encode(content.as_bytes());
        script += &format!(
            "[ -f /var/lib/lpanel/scripts/{id}.json ] || {{ echo {jb} | base64 -d > /var/lib/lpanel/scripts/{id}.json; echo {cb} | base64 -d > /var/lib/lpanel/scripts/{id}.sh; chmod 755 /var/lib/lpanel/scripts/{id}.sh; }}\n",
            id = id, jb = jb, cb = cb
        );
        n += 1;
    }
    script += "echo __LP_OK__";
    run_ok(state.inner(), &script).await?;
    Ok(format!("已导入常用服务脚本（共 {} 个，已存在的不覆盖）", n))
}

/// 立即执行一次，返回本次执行结果
#[tauri::command]
async fn job_run(id: String, kind: String, state: State<'_, AppState>) -> Result<JobLog, String> {
    valid_job_id(&id)?;
    let kind = if kind == "script" { "script" } else { "task" };
    run_ok(state.inner(), &format!(r#"
/bin/sh {root}/bin/run.sh {k} {id} >/dev/null 2>&1
grep -h '^@@LP@@' {root}/logs/{k}-{id}.log 2>/dev/null | tail -1; echo __LP_OK__"#,
        root = JOBS_ROOT, k = kind, id = id)).await?;
    let logs = job_logs_inner(state.inner(), &id, &kind).await?;
    logs.into_iter().next().ok_or_else(|| "执行完成，但未取到输出".to_string())
}

async fn job_logs_inner(state: &AppState, id: &str, kind: &str) -> Result<Vec<JobLog>, String> {
    let out = exec_remote(state, &format!(
        "tail -n 6000 {root}/logs/{k}-{id}.log 2>/dev/null | base64 | tr -d '\\n'; echo __LP_END__",
        root = JOBS_ROOT, k = kind, id = id
    )).await?;
    let b64 = before_end_marker(&out).trim().replace('\n', "");
    let mut entries: Vec<JobLog> = Vec::new();
    if let Ok(raw) = STANDARD.decode(&b64) {
        if let Ok(txt) = String::from_utf8(raw) {
            for line in txt.lines() {
                if let Some(rest) = line.strip_prefix("@@LP@@") {
                    let mut p = rest.split('|');
                    entries.push(JobLog {
                        time: p.next().unwrap_or("").to_string(),
                        dur: p.next().unwrap_or("").to_string(),
                        code: p.next().unwrap_or("").to_string(),
                        output: String::new(),
                    });
                } else if let Some(last) = entries.last_mut() {
                    last.output.push_str(line);
                    last.output.push('\n');
                }
            }
        }
    }
    entries.reverse();   // 最新在前
    Ok(entries)
}

/// 执行日志（最新在前）
#[tauri::command]
async fn job_logs(id: String, kind: String, state: State<'_, AppState>) -> Result<Vec<JobLog>, String> {
    valid_job_id(&id)?;
    let kind = if kind == "script" { "script" } else { "task" };
    job_logs_inner(state.inner(), &id, &kind).await
}

// ================================================================ 软件源管理（系统页二级页）

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RepoInfo {
    family: String,      // apt / yum / unknown
    distro: String,
    distro_name: String,
    version: String,
    codename: String,
    arch: String,
    mirror_host: String, // 当前使用的源域名
    files: Vec<String>,  // 配置文件 (名称|大小)
    backup: String,      // 最近一次备份时间（无则空）
    supported: bool,
    msg: String,
}

/// 可选镜像（163 仅 Debian/Ubuntu 系）
const REPO_MIRRORS: &[(&str, &str)] = &[
    ("tuna", "清华大学 TUNA"), ("aliyun", "阿里云"), ("ustc", "中科大 USTC"),
    ("tencent", "腾讯云"), ("huawei", "华为云"), ("163", "网易 163"),
];

async fn os_facts(state: &AppState) -> Result<(String, String, String, String, String), String> {
    let out = exec_remote(state, r#"
. /etc/os-release 2>/dev/null
printf '%s\n' "__I__ ${ID:-}"
printf '%s\n' "__P__ ${PRETTY_NAME:-}"
printf '%s\n' "__V__ ${VERSION_ID:-}"
printf '%s\n' "__C__ ${VERSION_CODENAME:-}"
printf '%s\n' "__A__ $(uname -m)"
echo __LP_END__"#).await?;
    let (mut id, mut pretty, mut ver, mut cn, mut arch) = (String::new(), String::new(), String::new(), String::new(), String::new());
    for line in before_end_marker(&out).lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("__I__ ") { id = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__P__ ") { pretty = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__V__ ") { ver = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__C__ ") { cn = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__A__ ") { arch = v.trim().to_string(); }
    }
    Ok((id, pretty, ver, cn, arch))
}

/// 生成对应发行版 + 镜像的源配置内容；返回 (内容, 是否 apt 系)
fn build_repo_content(mirror: &str, id: &str, ver: &str, cn: &str, arch: &str, pretty: &str) -> Result<(String, bool), String> {
    let host = match mirror {
        "tuna" => "https://mirrors.tuna.tsinghua.edu.cn",
        "aliyun" => "https://mirrors.aliyun.com",
        "ustc" => "https://mirrors.ustc.edu.cn",
        "tencent" => "https://mirrors.cloud.tencent.com",
        "huawei" => "https://repo.huaweicloud.com",
        "163" => "https://mirrors.163.com",
        _ => return Err("不支持的镜像".into()),
    };
    let apt_ids = ["debian", "ubuntu", "kali", "deepin", "uos", "linuxmint", "neon"];
    if apt_ids.contains(&id) {
        if cn.is_empty() { return Err(format!("{} 未识别到版本代号（VERSION_CODENAME 为空），无法自动生成源", id)); }
        if id == "debian" {
            // 仓库在 {host}/debian，security 在 {host}/debian-security
            let fw = if ver.starts_with("12") || ver.starts_with("13") { " non-free-firmware" } else { "" };
            let c = format!(
                "deb {b}/debian/ {cn} main contrib non-free{fw}\ndeb {b}/debian/ {cn}-updates main contrib non-free{fw}\ndeb {b}/debian-security/ {cn}-security main contrib non-free{fw}\n",
                b = host, cn = cn, fw = fw
            );
            return Ok((c, true));
        }
        if id == "ubuntu" {
            let sub = if arch == "aarch64" || arch == "arm64" { "ubuntu-ports" } else { "ubuntu" };
            let comps = "main restricted universe multiverse";
            let c = format!(
                "deb {b}/{sub}/ {cn} {comps}\ndeb {b}/{sub}/ {cn}-updates {comps}\ndeb {b}/{sub}/ {cn}-backports {comps}\ndeb {b}/{sub}/ {cn}-security {comps}\n",
                b = host, sub = sub, cn = cn, comps = comps
            );
            return Ok((c, true));
        }
        return Err(format!("{} 暂不支持自动换源，请手动修改", id));
    }
    let yum_ids = ["centos", "rocky", "almalinux", "fedora", "openeuler", "anolis", "ol", "kylin"];
    if yum_ids.contains(&id) {
        let is_stream = pretty.contains("Stream");
        let sub = if is_stream { "centos-stream" } else { match id {
            "rocky" => "rocky", "almalinux" => "almalinux", "fedora" => "fedora",
            "openeuler" => "openeuler", "centos" => "centos-vault", _ => "",
        } };
        if sub.is_empty() { return Err(format!("{} 暂不支持自动换源", id)); }
        if id == "centos" && !is_stream && !matches!(mirror, "tuna" | "aliyun") {
            return Err("CentOS 7/8 已停止维护，仅清华/阿里云提供历史归档源".into());
        }
        // RHEL 本身走订阅，不能直接换成社区镜像
        // 各发行版的仓库集合
        let repos: Vec<(String, String)>; // (名称, 相对路径)
        let key;
        if id == "rocky" {
            repos = vec![
                ("baseos".into(), "$releasever/BaseOS/$basearch/os/".into()),
                ("appstream".into(), "$releasever/AppStream/$basearch/os/".into()),
                ("crb".into(), "$releasever/CRB/$basearch/os/".into()),
                ("extras".into(), "$releasever/extras/$basearch/os/".into()),
            ];
            key = format!("{}/RPM-GPG-KEY-rockyofficial", host);
        } else if id == "almalinux" {
            repos = vec![
                ("baseos".into(), "$releasever/BaseOS/$basearch/os/".into()),
                ("appstream".into(), "$releasever/AppStream/$basearch/os/".into()),
                ("crb".into(), "$releasever/CRB/$basearch/os/".into()),
                ("extras".into(), "$releasever/extras/$basearch/os/".into()),
            ];
            key = format!("{}/RPM-GPG-KEY-AlmaLinux", host);
        } else if is_stream {
            repos = vec![
                ("baseos".into(), "${releasever}-stream/BaseOS/$basearch/os/".into()),
                ("appstream".into(), "${releasever}-stream/AppStream/$basearch/os/".into()),
                ("crb".into(), "${releasever}-stream/CRB/$basearch/os/".into()),
            ];
            key = format!("{}/RPM-GPG-KEY-CentOS-Official", host);
        } else if id == "centos" {
            let dir = if ver.starts_with("7") { "7.9.2009" } else if ver.starts_with("8") { "8.5.2008" } else {
                return Err(format!("CentOS {} 无对应的历史归档源", ver));
            };
            repos = vec![
                ("base".into(), format!("{}/os/$basearch/", dir)),
                ("updates".into(), format!("{}/updates/$basearch/", dir)),
                ("extras".into(), format!("{}/extras/$basearch/", dir)),
            ];
            key = format!("{}/RPM-GPG-KEY-CentOS-7", host);
        } else if id == "fedora" {
            repos = vec![
                ("fedora".into(), "releases/$releasever/Everything/$basearch/os/".into()),
                ("updates".into(), "updates/$releasever/Everything/$basearch/".into()),
            ];
            key = "file:///etc/pki/rpm-gpg/RPM-GPG-KEY-fedora-$releasever-primary".into();
        } else if id == "openeuler" {
            repos = vec![
                ("OS".into(), "openEuler-$releasever/OS/$basearch/".into()),
                ("everything".into(), "openEuler-$releasever/everything/$basearch/".into()),
                ("update".into(), "openEuler-$releasever/update/$basearch/".into()),
                ("EPOL".into(), "openEuler-$releasever/EPOL/main/$basearch/".into()),
            ];
            key = "file:///etc/pki/rpm-gpg/RPM-GPG-KEY-openEuler".into();
        } else {
            return Err(format!("{} 暂不支持自动换源（可手动修改 repo 文件）", id));
        }
        let mut c = String::new();
        for (name, path) in &repos {
            c += &format!(
                "[lpanel-{name}]\nname={name}\nbaseurl={base}/{path}\nenabled=1\ngpgcheck=1\ngpgkey={key}\n\n",
                name = name, base = host, path = path, key = key
            );
        }
        return Ok((c, false));
    }
    Err(format!("{} 暂不支持自动换源", id))
}

/// 读取当前软件源信息
#[tauri::command]
async fn repo_info(state: State<'_, AppState>) -> Result<RepoInfo, String> {
    let out = exec_remote(state.inner(), r#"
. /etc/os-release 2>/dev/null
printf '%s\n' "__I__ ${ID:-}"
printf '%s\n' "__P__ ${PRETTY_NAME:-}"
printf '%s\n' "__V__ ${VERSION_ID:-}"
printf '%s\n' "__C__ ${VERSION_CODENAME:-}"
printf '%s\n' "__A__ $(uname -m)"
u=$(grep -hE '^(deb |URIs:|baseurl=)' /etc/apt/sources.list /etc/apt/sources.list.d/* /etc/yum.repos.d/*.repo 2>/dev/null | grep -oE 'https?://[^ /]+' | head -n1)
echo "__LP_URL__ ${u:-}"
for f in /etc/apt/sources.list /etc/apt/sources.list.d/* /etc/yum.repos.d/*.repo; do
  [ -f "$f" ] && echo "__LP_FILE__ $(basename "$f")|$(stat -c %s "$f" 2>/dev/null)"
done
b=$(ls -1dt /var/lib/lpanel/repo-backup/* 2>/dev/null | head -n1)
echo "__LP_BK__ $(basename "$b" 2>/dev/null)"
echo __LP_END__"#).await?;
    let (mut id, mut pretty, mut ver, mut cn, mut arch) = (String::new(), String::new(), String::new(), String::new(), String::new());
    let (mut url, mut backup) = (String::new(), String::new());
    let mut files: Vec<String> = Vec::new();
    for line in before_end_marker(&out).lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("__I__ ") { id = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__P__ ") { pretty = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__V__ ") { ver = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__C__ ") { cn = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__A__ ") { arch = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__LP_URL__ ") { url = v.trim().to_string(); }
        else if let Some(v) = t.strip_prefix("__LP_FILE__ ") { files.push(v.trim().to_string()); }
        else if let Some(v) = t.strip_prefix("__LP_BK__ ") { backup = v.trim().to_string(); }
    }
    let family: String = if matches!(id.as_str(), "debian" | "ubuntu" | "kali" | "deepin" | "uos" | "linuxmint" | "neon") { "apt".into() }
        else if matches!(id.as_str(), "centos" | "rocky" | "almalinux" | "fedora" | "openeuler" | "anolis" | "ol" | "kylin") { "yum".into() }
        else { "unknown".into() };
    let mirror_host = url.replace("https://", "").replace("http://", "");
    let (supported, msg) = if id.is_empty() {
        (false, "未识别到系统发行版（缺少 /etc/os-release）".into())
    } else if family == "unknown" {
        (false, format!("{} 暂不支持自动换源", id))
    } else if family == "apt" && cn.is_empty() {
        (false, "未识别到版本代号（VERSION_CODENAME 为空）".into())
    } else {
        (true, String::new())
    };
    Ok(RepoInfo { family, distro: id, distro_name: pretty, version: ver, codename: cn, arch,
        mirror_host, files, backup, supported, msg })
}

/// 切换软件源：先备份原配置，再写入新源
#[tauri::command]
async fn repo_apply(mirror: String, state: State<'_, AppState>) -> Result<String, String> {
    let mname = REPO_MIRRORS.iter().find(|(x, _)| *x == mirror).map(|(_, n)| *n).unwrap_or("镜像");
    let (id, pretty, ver, cn, arch) = os_facts(state.inner()).await?;
    if id.is_empty() { return Err("无法识别系统发行版".into()); }
    let (content, is_apt) = build_repo_content(&mirror, &id, &ver, &cn, &arch, &pretty)?;
    use base64::Engine as _;
    let cb = STANDARD.encode(content.as_bytes());
    let script = if is_apt {
        // sed 换域名优先：保留原有文件结构（deb822/第三方仓库/各版本 security 命名都兼容），
        // 已知系统源域名全部换成目标镜像后才算成功；识别不出时回退到整文件替换。
        let mh = match mirror.as_str() {
            "tuna" => "mirrors.tuna.tsinghua.edu.cn",
            "aliyun" => "mirrors.aliyun.com",
            "ustc" => "mirrors.ustc.edu.cn",
            "tencent" => "mirrors.cloud.tencent.com",
            "huawei" => "repo.huaweicloud.com",
            "163" => "mirrors.163.com",
            _ => return Err("不支持的镜像".into()),
        };
        let dom = r"(mirrors\.tuna\.tsinghua\.edu\.cn|mirrors\.ustc\.edu\.cn|mirrors\.cloud\.tencent\.com|mirrors\.163\.com|mirrors\.aliyun\.com)";
        let hw = r"(repo|mirrors)\.huaweicloud\.com";
        let pats: Vec<(String, &str)> = vec![
            (r"repo\.huaweicloud\.com-security".to_string(), "debian-security"),
            (r"security\.debian\.org/debian-security".to_string(), "debian-security"),
            (r"deb\.debian\.org/debian-security".to_string(), "debian-security"),
            (format!(r"{hw}/debian-security"), "debian-security"),
            (format!(r"{dom}/debian-security"), "debian-security"),
            (r"security\.ubuntu\.com/ubuntu".to_string(), "ubuntu"),
            (r"(cn\.)?archive\.ubuntu\.com/ubuntu".to_string(), "ubuntu"),
            (r"ports\.ubuntu\.com/ubuntu-ports".to_string(), "ubuntu-ports"),
            (format!(r"{hw}/ubuntu-ports"), "ubuntu-ports"),
            (format!(r"{dom}/ubuntu-ports"), "ubuntu-ports"),
            (format!(r"{dom}/debian"), "debian"),
            (r"deb\.debian\.org/debian".to_string(), "debian"),
            (r"(ftp[0-9]*|httpredir)\.debian\.org/debian".to_string(), "debian"),
            (format!(r"{hw}/debian"), "debian"),
            (format!(r"{dom}/ubuntu"), "ubuntu"),
            (format!(r"{hw}/ubuntu"), "ubuntu"),
        ];
        let mut sed = String::new();
        for (pat, sub) in &pats {
            sed += &format!("s#https?://{}#https://{}/{}#g\n", pat, mh, sub);
        }
        let osre = r"(deb\.debian\.org|security\.debian\.org|archive\.ubuntu\.com|security\.ubuntu\.com|cn\.archive\.ubuntu\.com|ports\.ubuntu\.com|(repo|mirrors)\.huaweicloud\.com|mirrors\.tuna\.tsinghua\.edu\.cn|mirrors\.ustc\.edu\.cn|mirrors\.cloud\.tencent\.com|mirrors\.163\.com|mirrors\.aliyun\.com)";
        format!(r#"
ts=$(date +%Y%m%d%H%M%S)
bk=/var/lib/lpanel/repo-backup/apt-$ts
mkdir -p "$bk" /etc/apt/sources.list.d
[ -f /etc/apt/sources.list ] && cp -a /etc/apt/sources.list "$bk/"
[ -d /etc/apt/sources.list.d ] && cp -a /etc/apt/sources.list.d "$bk/" 2>/dev/null
cat > /tmp/.lpanel-sed <<'XEOF'
{sed}
XEOF
for f in /etc/apt/sources.list /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources; do
  case "$f" in *.lpanel-bak) continue;; esac
  [ -f "$f" ] && sed -i -E -f /tmp/.lpanel-sed "$f"
done
rm -f /tmp/.lpanel-sed
left=$(grep -rhE '^(deb |URIs:)' /etc/apt/sources.list /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources 2>/dev/null | grep -oE 'https?://{osre}[^ /]*' | grep -vF 'https://{mh}/' | sort -u | head -n1)
if [ -z "$left" ] && grep -rqF 'https://{mh}/' /etc/apt/sources.list /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources 2>/dev/null; then
  echo __LP_OK__
else
  for f in /etc/apt/sources.list.d/*; do case "$f" in *.lpanel-bak) continue;; esac; [ -f "$f" ] && mv "$f" "$f.lpanel-bak"; done
  echo {cb} | base64 -d > /etc/apt/sources.list
  echo __LP_OK__
fi"#, sed = sed, cb = cb, mh = mh, osre = osre)
    } else { format!(r#"
ts=$(date +%Y%m%d%H%M%S)
bk=/var/lib/lpanel/repo-backup/yum-$ts
mkdir -p "$bk"
for f in /etc/yum.repos.d/*.repo; do [ -f "$f" ] && cp -a "$f" "$bk/"; done
rm -f /etc/yum.repos.d/*.repo
echo {cb} | base64 -d > /etc/yum.repos.d/lpanel-mirror.repo
echo __LP_OK__"#, cb = cb) };
    run_ok(state.inner(), &script).await?;
    Ok(format!("软件源已切换为「{}」，可点击「刷新软件源缓存」验证是否生效", mname))
}

/// 恢复系统默认源（从最近一次备份还原）
#[tauri::command]
async fn repo_restore(state: State<'_, AppState>) -> Result<String, String> {
    run_ok(state.inner(), r#"
latest=$(ls -1dt /var/lib/lpanel/repo-backup/* 2>/dev/null | head -n1)
if [ -z "$latest" ]; then echo "没有可恢复的备份"; exit 1; fi
if [ -d "$latest/sources.list.d" ]; then
  for f in /etc/apt/sources.list.d/*; do [ -f "$f" ] && rm -f "$f"; done
  cp -a "$latest"/sources.list.d/. /etc/apt/sources.list.d/ 2>/dev/null
  [ -f "$latest/sources.list" ] && cp -a "$latest/sources.list" /etc/apt/sources.list
else
  cp -a "$latest"/*.repo /etc/yum.repos.d/ 2>/dev/null
fi
echo __LP_OK__"#).await?;
    Ok("已恢复系统默认软件源".into())
}

/// 刷新软件源缓存（apt-get update / dnf makecache）
#[tauri::command]
async fn repo_update_cache(state: State<'_, AppState>) -> Result<String, String> {
    let out = exec_remote(state.inner(), r#"
export DEBIAN_FRONTEND=noninteractive
if command -v apt-get >/dev/null 2>&1; then
  apt-get update 2>&1 | tail -n 15
elif command -v dnf >/dev/null 2>&1; then
  dnf clean all >/dev/null 2>&1; dnf makecache 2>&1 | tail -n 15
else
  yum clean all >/dev/null 2>&1; yum makecache 2>&1 | tail -n 15
fi
echo __LP_END__"#).await?;
    let text = before_end_marker(&out).trim().to_string();
    Ok(if text.is_empty() { "缓存刷新完成（无输出）".into() } else { text })
}

// ================================================================ 日志中心

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WebLogSite {
    site: String,
    access: String,
    error: String,
    access_size: u64,
    error_size: u64,
}

/// 网站日志文件列表（按站点聚合 access/error），含全局 nginx 日志
#[tauri::command]
async fn web_log_sites(state: State<'_, AppState>) -> Result<Vec<WebLogSite>, String> {
    let script = r#"
for f in /Lpanel/log/*.log /Lpanel/nginx/logs/access.log /Lpanel/nginx/logs/error.log; do
  [ -f "$f" ] || continue
  echo "$f|$(stat -c %s "$f" 2>/dev/null || echo 0)"
done
echo __LP_END__"#;
    let out = exec_remote(state.inner(), script).await?;
    use std::collections::BTreeMap;
    let mut map: BTreeMap<String, WebLogSite> = BTreeMap::new();
    for line in before_end_marker(&out).lines() {
        let mut t = line.trim().split('|');
        let (Some(path), Some(size)) = (t.next(), t.next()) else { continue };
        let fname = path.rsplit('/').next().unwrap_or(path);
        let size: u64 = size.trim().parse().unwrap_or(0);
        let (site, is_access) = if let Some(s) = fname.strip_suffix(".access.log") {
            (s.to_string(), true)
        } else if let Some(s) = fname.strip_suffix(".error.log") {
            (s.to_string(), false)
        } else if fname == "access.log" || fname == "error.log" {
            ("（全局 nginx）".to_string(), fname == "access.log")
        } else { continue };
        let e = map.entry(site.clone()).or_insert_with(|| WebLogSite {
            site, access: String::new(), error: String::new(), access_size: 0, error_size: 0,
        });
        if is_access { e.access = path.to_string(); e.access_size = size; }
        else { e.error = path.to_string(); e.error_size = size; }
    }
    // 把全局日志放最后
    let mut v: Vec<WebLogSite> = map.into_values().filter(|x| !x.access.is_empty() || !x.error.is_empty()).collect();
    v.sort_by(|a, b| a.site.cmp(&b.site));
    Ok(v)
}

/// 校验日志路径（只允许面板/系统常见日志目录，且必须是 .log 结尾）
fn valid_log_path(p: &str) -> Result<String, String> {
    let s = valid_abs_path(p)?;
    if !s.ends_with(".log") { return Err("不是日志文件".into()); }
    if !(s.starts_with("/Lpanel/") || s.starts_with("/var/log/") || s.starts_with("/www/wwwlogs/") || s.starts_with("/www/wwwlogs")) {
        return Err("只支持面板/系统日志目录下的 .log 文件".into());
    }
    Ok(s)
}

const MON3: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn next_day(y: u32, m: u32, d: u32) -> (u32, u32, u32) {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dm = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if d < dm[(m - 1) as usize] { (y, m, d + 1) }
    else if m < 12 { (y, m + 1, 1) }
    else { (y + 1, 1, 1) }
}

fn parse_ymd(s: &str) -> Option<(u32, u32, u32)> {
    let p: Vec<&str> = s.trim().split('-').collect();
    if p.len() != 3 { return None; }
    let y = p[0].parse().ok()?; let m = p[1].parse::<u32>().ok()?; let d = p[2].parse::<u32>().ok()?;
    if !(1970..=2100).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) { return None; }
    Some((y, m, d))
}

/// 生成日志日期过滤正则（同时兼容 access 的 dd/Mon/yyyy 与 error 的 yyyy/mm/dd）
fn log_date_pattern(from: &str, to: &str) -> Result<Option<String>, String> {
    if from.trim().is_empty() && to.trim().is_empty() { return Ok(None); }
    let (mut y, mut m, mut d) = parse_ymd(if from.trim().is_empty() { to } else { from })
        .ok_or("日期格式应为 YYYY-MM-DD")?;
    let end = parse_ymd(if to.trim().is_empty() { from } else { to })
        .ok_or("日期格式应为 YYYY-MM-DD")?;
    let (ey, em, ed) = end;
    if (y, m, d) > end { return Err("开始日期不能晚于结束日期".into()); }
    let mut parts = Vec::new();
    let mut guard = 0;
    loop {
        parts.push(format!("{:02}/{}/{}", d, MON3[(m - 1) as usize], y));
        parts.push(format!("{:04}/{:02}/{:02}", y, m, d));
        guard += 1;
        if guard > 31 { return Err("日期范围不要超过 31 天".into()); }
        if (y, m, d) == (ey, em, ed) { break; }
        let n = next_day(y, m, d);
        y = n.0; m = n.1; d = n.2;
    }
    Ok(Some(parts.join("|")))
}

/// 读取网站日志尾部（可按日期范围、关键词过滤）
#[tauri::command]
async fn web_log_get(
    path: String, from: String, to: String, keyword: String, lines: u32,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let p = valid_log_path(&path)?;
    let n = lines.clamp(50, 5000);
    let mut pipes = String::new();
    if let Some(pat) = log_date_pattern(&from, &to)? {
        pipes += &format!(" | grep -E {} ", shell_quote(&pat));
    }
    let kw = keyword.trim();
    if !kw.is_empty() {
        if kw.chars().any(|c| c.is_control()) || kw.len() > 200 { return Err("关键词不合法".into()); }
        pipes += &format!(" | grep -i -- {} ", shell_quote(kw));
    }
    let script = format!(
        "[ -f {q} ] || {{ echo '日志文件不存在'; exit 1; }}; tail -n 30000 {q} {pipes} | tail -n {n}; echo __LP_END__",
        q = shell_quote(&p), pipes = pipes, n = n
    );
    let out = exec_remote(state.inner(), &script).await?;
    Ok(before_end_marker(&out))
}

/// 清空网站日志（截断）
#[tauri::command]
async fn web_log_clear(path: String, state: State<'_, AppState>) -> Result<String, String> {
    let p = valid_log_path(&path)?;
    run_ok(state.inner(), &format!(
        ": > {q} 2>/dev/null && echo __LP_OK__ || echo '清空失败（无权限？）'", q = shell_quote(&p)
    )).await?;
    Ok("日志已清空".into())
}

/// 面板操作审计日志：追加一行（不记录命令参数，避免密码等敏感信息入日志）
#[tauri::command]
async fn op_log_add(action: String, state: State<'_, AppState>) -> Result<(), String> {
    let a: String = action.chars().filter(|c| *c != '\n' && *c != '\r').take(200).collect();
    if a.trim().is_empty() { return Ok(()); }
    run_ok(state.inner(), &format!(r#"
mkdir -p /var/log/lpanel
printf '%s %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" {a} >> /var/log/lpanel/ops.log 2>/dev/null
echo __LP_OK__"#, a = shell_quote(&a))).await?;
    Ok(())
}

/// 读取面板操作日志尾部
#[tauri::command]
async fn op_log_get(keyword: String, lines: u32, state: State<'_, AppState>) -> Result<String, String> {
    let n = lines.clamp(50, 5000);
    let mut pipes = String::new();
    let kw = keyword.trim();
    if !kw.is_empty() {
        if kw.chars().any(|c| c.is_control()) || kw.len() > 200 { return Err("关键词不合法".into()); }
        pipes = format!(" | grep -i -- {} ", shell_quote(kw));
    }
    let script = format!(
        "F=/var/log/lpanel/ops.log; [ -f \"$F\" ] || {{ echo '暂无操作记录（执行面板操作后自动生成）'; exit 0; }}; tail -n {n} \"$F\"{pipes}| tail -n {n}; echo __LP_END__",
        n = n, pipes = pipes
    );
    let out = exec_remote(state.inner(), &script).await?;
    Ok(before_end_marker(&out))
}

/// 系统日志（journalctl，可按时间/关键词过滤）
#[tauri::command]
async fn sys_log_get(
    from: String, to: String, keyword: String, lines: u32,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let n = lines.clamp(50, 3000);
    let mut args = String::new();
    if !from.trim().is_empty() {
        parse_ymd(&from).ok_or("日期格式应为 YYYY-MM-DD")?;
        args += &format!(" --since {} ", shell_quote(&format!("{} 00:00:00", from.trim())));
    }
    if !to.trim().is_empty() {
        parse_ymd(&to).ok_or("日期格式应为 YYYY-MM-DD")?;
        args += &format!(" --until {} ", shell_quote(&format!("{} 23:59:59", to.trim())));
    }
    let kw = keyword.trim();
    let grep = if kw.is_empty() { String::new() } else {
        if kw.chars().any(|c| c.is_control()) || kw.len() > 200 { return Err("关键词不合法".into()); }
        format!(" | grep -i -- {} ", shell_quote(kw))
    };
    let script = format!(r#"
command -v journalctl >/dev/null 2>&1 || {{ echo '系统未使用 journald，请查看 /var/log/messages'; exit 0; }}
journalctl{args} --no-pager 2>/dev/null | tail -n 20000{grep}| tail -n {n}
echo __LP_END__"#, args = args, grep = grep, n = n);
    let out = exec_remote(state.inner(), &script).await?;
    Ok(before_end_marker(&out))
}

// ---- fail2ban（通用防攻击，SSHD 等各服务 jail 共用） ----

/// 允许部署的 jail 白名单（同时作为 fail2ban filter 名，均随 fail2ban 自带）
const F2B_JAILS: &[&str] = &[
    "sshd", "nginx-http-auth", "vsftpd", "mysqld-auth", "redis", "postfix", "dovecot",
];

fn valid_f2b_jail(name: &str) -> Result<(), String> {
    if F2B_JAILS.contains(&name) { Ok(()) }
    else { Err("不支持的防护服务".into()) }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct F2bJail { name: String, enabled: bool, banned: u32 }

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct F2bOverview { installed: bool, active: bool, jails: Vec<F2bJail> }

/// fail2ban 总览：服务状态 + 白名单各 jail 的开启状态与封禁数
#[tauri::command]
async fn f2b_overview(state: State<'_, AppState>) -> Result<F2bOverview, String> {
    // 注意：fail2ban 0.11+ 的 `fail2ban-client status` 输出带树形前缀（"`- Jail list:"），
    // 不能锚定行首；`Currently banned:` 带冒号，sed 必须一起匹配。
    let script = r#"
if ! command -v fail2ban-client >/dev/null 2>&1; then echo __LP_NO__; exit 0; fi
echo "__LP_ACT__ $(systemctl is-active fail2ban 2>/dev/null)"
JL=$(fail2ban-client status 2>/dev/null | sed -n 's/.*Jail list:[[:space:]]*//p')
for j in $(echo "$JL" | tr ',' ' '); do
  B=$(fail2ban-client status "$j" 2>/dev/null | sed -n 's/.*Currently banned:[[:space:]]*//p')
  echo "__LP_J__ $j ${B:-0}"
done
echo __LP_END__"#;
    let out = exec_remote(state.inner(), script).await?;
    if out.trim() == "__LP_NO__" {
        return Ok(F2bOverview { installed: false, active: false, jails: F2B_JAILS.iter()
            .map(|n| F2bJail { name: n.to_string(), enabled: false, banned: 0 }).collect() });
    }
    let mut ov = F2bOverview { installed: true, active: false, jails: F2B_JAILS.iter()
        .map(|n| F2bJail { name: n.to_string(), enabled: false, banned: 0 }).collect() };
    for line in out.lines() {
        let l = line.trim();
        if let Some(v) = l.strip_prefix("__LP_ACT__ ") { ov.active = v.trim() == "active"; }
        else if let Some(v) = l.strip_prefix("__LP_J__ ") {
            let mut t = v.split_whitespace();
            let (Some(name), Some(b)) = (t.next(), t.next()) else { continue };
            if let Some(j) = ov.jails.iter_mut().find(|x| x.name == name) {
                j.enabled = true; j.banned = b.parse().unwrap_or(0);
            }
        }
        else if l == "__LP_END__" { break; }
    }
    Ok(ov)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct F2bJailCfg { name: String, port: String, logpath: String, maxretry: String, findtime: String, bantime: String }

/// 读取某个 jail 的 Lpanel 配置（jail.d/lpanel-<name>.local），不存在时返回默认值
#[tauri::command]
async fn f2b_jail_read(name: String, state: State<'_, AppState>) -> Result<F2bJailCfg, String> {
    valid_f2b_jail(&name)?;
    let out = exec_remote(state.inner(), &format!(
        "base64 /etc/fail2ban/jail.d/lpanel-{}.local 2>/dev/null; echo __LP_OK__", name
    )).await?;
    let mut cfg = F2bJailCfg {
        name: name.clone(),
        port: if name == "sshd" { "ssh".into() } else { String::new() },
        logpath: String::new(),
        maxretry: "5".into(), findtime: "600".into(), bantime: "600".into(),
    };
    let i = out.find("__LP_OK__").ok_or("读取失败")?;
    let b64 = out[..i].trim().to_string();
    if !b64.is_empty() {
        use base64::Engine;
        if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&b64) {
            if let Ok(text) = String::from_utf8(raw) {
                for line in text.lines() {
                    let l = line.trim();
                    if let Some(v) = l.strip_prefix("port ") { cfg.port = v.trim().to_string(); }
                    else if let Some(v) = l.strip_prefix("logpath ") { cfg.logpath = v.trim().to_string(); }
                    else if let Some(v) = l.strip_prefix("maxretry ") { cfg.maxretry = v.trim().to_string(); }
                    else if let Some(v) = l.strip_prefix("findtime ") { cfg.findtime = v.trim().to_string(); }
                    else if let Some(v) = l.strip_prefix("bantime ") { cfg.bantime = v.trim().to_string(); }
                }
            }
        }
    }
    Ok(cfg)
}

/// 部署/关闭一个防护 jail：写 /etc/fail2ban/jail.d/lpanel-<name>.local 并 reload。
/// name 必须在白名单内，port/logpath 来自前端预设可编辑。
#[tauri::command]
async fn f2b_jail_set(
    name: String, port: String, logpath: String, maxretry: u32, findtime: u32, bantime: u32,
    enable: bool, state: State<'_, AppState>,
) -> Result<String, String> {
    valid_f2b_jail(&name)?;
    if !(1..=100).contains(&maxretry) || !(10..=86400).contains(&findtime) || !(10..=604800).contains(&bantime) {
        return Err("参数范围不正确（maxretry 1-100，findtime/bantime ≥10 秒）".into());
    }
    let port = port.trim().to_string();
    let logpath = logpath.trim().to_string();
    if !port.is_empty() && !port.chars().all(|c| c.is_ascii_alphanumeric() || c == ',' || c == '-' || c == '_') {
        return Err("端口格式不正确".into());
    }
    if !logpath.is_empty() && (!logpath.starts_with('/')
        || !logpath.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '*' | '-' | '_' | ':')))
    {
        return Err("日志路径只能包含字母/数字/./-/_/*/:，且必须以 / 开头".into());
    }
    let jail = if enable {
        let mut s = format!("[{}]\nenabled = true\nfilter = {}\n", name, name);
        if !port.is_empty() { s += &format!("port = {}\n", port); }
        if name == "sshd" && logpath.is_empty() {
            s += "backend = systemd\n";   // journald 系统直接读 systemd 日志
        } else if !logpath.is_empty() {
            s += &format!("logpath = {}\n", logpath);
        }
        s += &format!("maxretry = {}\nfindtime = {}\nbantime = {}\n", maxretry, findtime, bantime);
        s
    } else {
        format!("[{}]\nenabled = false\n", name)
    };
    use base64::Engine;
    let jb = base64::engine::general_purpose::STANDARD.encode(jail.as_bytes());
    run_ok(state.inner(), &format!(r#"
command -v fail2ban-client >/dev/null 2>&1 || {{ apt-get install -y fail2ban >/dev/null 2>&1 || yum install -y fail2ban >/dev/null 2>&1 || dnf install -y fail2ban >/dev/null 2>&1 || {{ echo "fail2ban 安装失败，请手动安装"; exit 1; }}; }}
mkdir -p /etc/fail2ban/jail.d
if [ "{en}" = "1" ] && [ -n "{logpath}" ]; then
  ls {logpath} >/dev/null 2>&1 || {{ echo "未找到日志文件 {logpath}
请确认对应服务已安装并已产生日志，或在「配置」中填写正确的日志路径"; exit 1; }}
fi
echo {jb} | base64 -d > /etc/fail2ban/jail.d/lpanel-{raw}.local
systemctl enable fail2ban >/dev/null 2>&1
if systemctl is-active --quiet fail2ban; then
  fail2ban-client reload >/dev/null 2>&1
else
  systemctl restart fail2ban >/dev/null 2>&1
  sleep 2
fi
if [ "{en}" = "1" ]; then
  sleep 1
  if fail2ban-client status {raw} >/dev/null 2>&1; then
    echo __LP_OK__
  else
    echo "「{raw}」jail 未能启动，原因如下："
    echo "--- 配置检查 ---"
    fail2ban-client -t 2>&1 | tail -n 8
    echo "--- 服务日志 ---"
    journalctl -u fail2ban -n 10 --no-pager 2>/dev/null | tail -n 10 || tail -n 10 /var/log/fail2ban.log 2>/dev/null
    echo "--- 提示 ---"
    echo "sshd 以外的服务需先安装并产生日志；日志路径可在「配置」里修改。"
    exit 1
  fi
else
  echo __LP_OK__
fi"#, jb = jb, raw = &name, en = if enable { "1" } else { "0" }, logpath = logpath)).await?;
    Ok(if enable { format!("{} 防护已开启", name) } else { format!("{} 防护已关闭", name) })
}

/// 某 jail 当前封禁的 IP 列表
#[tauri::command]
async fn f2b_banned(name: String, state: State<'_, AppState>) -> Result<Vec<String>, String> {
    valid_f2b_jail(&name)?;
    let out = exec_remote(state.inner(), &format!(
        "fail2ban-client status {} 2>/dev/null; echo __LP_END__", shell_quote(&name)
    )).await?;
    let text = before_end_marker(&out);
    for line in text.lines() {
        if let Some(i) = line.find("Banned IP list:") {
            return Ok(line[i + 15..].split_whitespace().map(|s| s.to_string()).collect());
        }
    }
    Ok(Vec::new())
}

/// 解封 IP
#[tauri::command]
async fn f2b_unban(name: String, ip: String, state: State<'_, AppState>) -> Result<String, String> {
    valid_f2b_jail(&name)?;
    if !ip.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == ':') {
        return Err("IP 格式不正确".into());
    }
    run_ok(state.inner(), &format!(
        "fail2ban-client set {} unbanip {} && echo __LP_OK__",
        shell_quote(&name), shell_quote(&ip)
    )).await?;
    Ok(format!("{} 已解封", ip))
}

/// fail2ban 服务总开关（enable --now / disable --now）
#[tauri::command]
async fn f2b_service_set(enable: bool, state: State<'_, AppState>) -> Result<String, String> {
    if enable {
        run_ok(state.inner(), r#"
command -v fail2ban-client >/dev/null 2>&1 || { apt-get install -y fail2ban >/dev/null 2>&1 || yum install -y fail2ban >/dev/null 2>&1 || dnf install -y fail2ban >/dev/null 2>&1 || { echo "fail2ban 安装失败，请手动安装"; exit 1; }; }
systemctl enable --now fail2ban >/dev/null 2>&1
sleep 1
systemctl is-active fail2ban >/dev/null 2>&1 && echo __LP_OK__ || { echo "fail2ban 服务未能启动"; exit 1; }"#).await?;
        Ok("fail2ban 服务已启动".into())
    } else {
        run_ok(state.inner(), "systemctl disable --now fail2ban >/dev/null 2>&1; echo __LP_OK__").await?;
        Ok("fail2ban 服务已停止".into())
    }
}

/// fail2ban 日志尾部
#[tauri::command]
async fn ssh_f2b_logs(state: State<'_, AppState>) -> Result<String, String> {
    let out = exec_remote(state.inner(),
        "tail -n 120 /var/log/fail2ban.log 2>/dev/null; echo __LP_END__").await?;
    Ok(before_end_marker(&out))
}

fn main() {
    tauri::Builder::default()
        .manage(AppState {
            session: Mutex::new(None),
            net_sample: Mutex::new(None),
            io_sample: Mutex::new(None),
            terms: Mutex::new(HashMap::new()),
        })
        .invoke_handler(tauri::generate_handler![
            system_status,
            server_reboot,
            ssh_exec,
            connect_server,
            disconnect_server,
            nginx_info,
            nginx_service,
            nginx_install,
            nginx_install_status,
            nginx_latest_version,
            nginx_uninstall,
            sites_list,
            site_add_html,
            site_add_proxy,
            site_delete,
            site_set_status,
            site_ssl_deploy,
            site_ssl_close,
            ssl_acme_status,
            ssl_cert_issue,
            ssl_acme_renew,
            ssl_cert_list,
            ssl_cert_add,
            ssl_cert_delete,
            ssl_cert_read,
            site_proxy_list,
            site_proxy_save,
            site_proxy_rule_conf,
            site_proxy_save_rule_conf,
            site_set_domains,
            read_site_conf,
            write_site_conf,
            read_main_conf,
            write_main_conf,
            site_files_list,
            site_file_upload,
            site_file_download,
            site_file_read_text,
            site_file_delete,
            site_file_mkdir,
            docker_detail, docker_stats_sample, docker_logs_text, docker_logs_clear, docker_logs_download,
            docker_overview,
            docker_image_list,
            docker_container_action,
            docker_container_logs,
            docker_container_prune,
            docker_image_delete,
            docker_image_pull,
            docker_image_prune,
            docker_compose_list,
            docker_compose_detail,
            docker_compose_save,
            docker_compose_action,
            docker_network_list,
            docker_network_add,
            docker_network_prune,
            docker_network_delete,
            docker_volume_list,
            docker_volume_add,
            docker_volume_prune,
            docker_volume_delete,
            docker_settings_read,
            docker_settings_save,
            docker_daemon_save,
            docker_private_reg_get,
            docker_private_reg_save,
            docker_uninstall,
            monitor_status,
            monitor_enable,
            monitor_disable,
            monitor_set_days,
            monitor_clear,
            monitor_query,
            ssh_status, ssh_logs_get, ssh_service_set, ssh_config_save, ssh_root_password_set, ssh_root_key_read,
            ssh_accounts_list, ssh_account_action, ssh_account_add,
            f2b_overview, f2b_jail_read, f2b_jail_set, f2b_banned, f2b_unban, f2b_service_set, ssh_f2b_logs,
            file_list, file_search, file_mkdir, file_newfile, file_rename, file_delete,
            file_transfer, file_download, file_download_archive, file_upload, file_read_text, file_write_text,
            jobs_list, job_save, job_toggle, job_delete, job_run, job_logs, job_content, script_seed,
            term_open, term_write, term_resize, term_close,
            file_dir_size, file_disk_info, file_chmod,
            repo_info, repo_apply, repo_restore, repo_update_cache,
            web_log_sites, web_log_get, web_log_clear, op_log_add, op_log_get, sys_log_get,
            fw_status,
            fw_set_enable,
            fw_set_ping,
            fw_rule_add,
            fw_rule_delete,
            docker_service
        ])
        .run(tauri::generate_context!())
        .expect("Lpanel 启动失败");
}
