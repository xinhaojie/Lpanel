# Lpanel

运行于客户机的服务器管理面板：客户机通过 SSH 连接服务器执行命令、采集状态，服务器侧**无需安装任何 Agent**。技术栈为 Rust + Tauri 2，前端为原生 HTML/CSS/JS。

## 方案

```
客户机 (Lpanel)  --SSH-->  服务器 (OpenSSH)
   UI 渲染                   执行命令 / 读取 /proc
   Rust 后端                 无额外程序
```

- 优点：服务器零部署；复用系统 SSH 权限体系；天然支持多服务器
- 约束：每次操作走 SSH，需管理密钥与命令白名单；批量采集要控制并发与超时

## 当前进度

- [x] 首页仪表盘 UI（负载 / CPU / 内存 / 磁盘环形卡片、概览、流量曲线、软件列表）
- [x] Tauri 工程骨架，包名/标识统一为 `lpanel`
- [ ] SSH 连接层（russh）与服务器管理
- [ ] 各栏目页面（网站 / 数据库 / 文件 / 终端等）

## 开发

```bash
npm install          # 安装 Tauri CLI
cd src-tauri
cargo build --release
```

前端为纯静态资源，`ui/` 直接由 Tauri 嵌入。

产物：`src-tauri/target/release/lpanel.exe`
