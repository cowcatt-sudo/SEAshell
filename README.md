# SEAshell

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Latest Release](https://img.shields.io/github/v/release/cowcatt-sudo/SEAshell)](https://github.com/cowcatt-sudo/SEAshell/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64-0078D6.svg)](https://github.com/cowcatt-sudo/SEAshell/releases/latest)

> A FinalShell-style desktop SSH / SFTP client built for [Teleport](https://goteleport.com/) clusters, powered by **Rust + Tauri 2 + russh + React + xterm.js**.

![SEAshell 主界面](docs/screenshots/main.png)

**SEAshell** 是一个面向 Teleport 集群的 FinalShell 风格 Windows 桌面 SSH 客户端。它基于单进程 Rust（`russh` + `russh-sftp`）与 Tauri 2 构建，复用单条 SSH 连接同时驱动多标签终端、实时系统监控面板与 SFTP 文件管理，界面紧凑高效，适合多节点日常运维。

---

## 功能特性

- **Teleport 零信任无缝接入**：
  - 自动读取 `tsh status` 与 `~/.tsh/` OpenSSH 用户证书，支持多 login 切换与按节点记忆；
  - 严格基于 `~/.tsh/known_hosts` 集群 CA 校验主机证书（有效期 + principals），绝不降级放行；
  - 支持 `TELEPORT_TLS_ROUTING_CONN_UPGRADE=true`（适配七层负载均衡反代）。
- **高密度节点树**：
  - 自动拉取 `tsh ls` 静态标签与动态标签（`cmd_labels` 中的主 IP/端口与绑定 IP 段）；
  - 模糊搜索（节点名 / IP / IP 段 / 标签）、标签芯片筛选、星标、手动分组、新增节点高亮；
  - 节点名永不截断，超长 IP 段悬停横向滚动展示，右键一键复制 IP。
- **多标签 SSH 终端（xterm.js）**：
  - Tauri 2 原生二进制通道流式推流，10,000 行回滚、WebGL 渲染、选中即复制、右键粘贴、`Ctrl+Shift+F` 搜索；
  - 指数退避自动重连（2/4/8/16/32 秒，最多 5 次）并自动恢复终端会话，证书过期时停止重试并引导续期。
- **右侧系统监控面板 & 系统详情页**：
  - 单条合并 `exec` 命令每 2 秒采集，仅对当前激活标签页生效，切走即停；
  - 进程 Top 内嵌比例条（点击表头切换按内存/CPU 排序）、120 点网卡柱状面积图、120 点 2 秒延迟柱状图、磁盘使用率预警（>80% 黄色 / >90% 红色）；
  - 完整只读「系统详情」页（OS / 内核 / CPU 型号与 8 项占用拆解 / 内存交换 / 全网卡 / 全挂载点）。
- **底部快捷命令面板**：
  - 分类与命令按钮拖拽排序、变量替换（`{ip}` `{hostname}` `{user}` `{uuid}`）、单会话/全部/勾选会话批量发送、危险命令强制二次确认、JSON 导入/导出、`Ctrl+Shift+P` 命令速搜。
- **底部 SFTP 文件管理面板**：
  - 单连接复用唯一 `SftpSession`（远端禁用 SFTP 时自动降级为 `exec` 模式）；
  - 左侧懒加载目录树 + 右侧可排序多选文件表、路径历史、拖拽上传、64KB 流式传输队列（并发上限 3，支持取消与断传清理）；
  - 双击文本文件（<2MB）直接用内置 CodeMirror 6 编辑器打开并 `Ctrl+S` 保存回传、可视化 `chmod` 权限框、右键在终端 `cd` 到目录。

---

## 下载

前往 [GitHub Releases](https://github.com/cowcatt-sudo/SEAshell/releases/latest) 下载最新的 Windows x64 NSIS 安装包。

---

## 前置条件

- **操作系统**：Windows 10 / 11（64 位），已安装 Microsoft Edge WebView2 Runtime
- **Teleport 客户端**：已安装 [Teleport Connect](https://goteleport.com/download/)（默认自动探测 `C:\Program Files\Teleport Connect\resources\bin\tsh.exe`，也支持 `PATH` 中的 `tsh`）并完成 `tsh login`

---

## 从源码构建

### 环境要求

- **Rust**：1.89+（`russh 0.66` 使用 Rust 2024 edition；Windows 需 Visual Studio C++ Build Tools）
- **Node.js**：20+
- 加密后端已锁定为纯 Rust/预编译 `ring`，**不需要** OpenSSL、CMake 或 NASM。

### 开发与打包命令

```powershell
# 1. 安装前端依赖
npm install

# 2. 启动开发模式（热更新）
npx tauri dev

# 3. 打包 Windows NSIS 安装包
npx tauri build
```

打包产物位于 `target/release/bundle/nsis/`。

### 运行核心单元测试

```powershell
cargo test -p tshell-core --lib
```

---

## 关于 `patches/russh` 本地补丁

根 `Cargo.toml` 通过 `[patch.crates-io]` 使用了仓库内的 `patches/russh`（基于 `russh 0.66.2`，保留原 Apache-2.0 许可证）：

- **原因**：Teleport 服务端每 5 分钟发送一条携带 8 字节 payload 的 `keepalive@openssh.com` 全局请求（符合 RFC 4254 §4），而上游 `russh 0.66.2` 在 `src/client/encrypted.rs` 中对 `keepalive` 错误执行了 `ensure_end(&r)?`，会抛出 `SshEncoding(TrailingData { remaining: 8 })` 导致连接每 5 分钟中断一次。
- **改动**：仅移除 `patches/russh/src/client/encrypted.rs` 中处理 `keepalive` 的两处 `ensure_end(&r)?`，与 OpenSSH 行为保持一致。详见 [patches/russh/README.md](patches/russh/README.md)。

---

## 致谢

- [russh](https://github.com/warp-tech/russh) & [russh-sftp](https://github.com/AspectUnk/russh-sftp)
- [Tauri](https://tauri.app/) & [xterm.js](https://xtermjs.org/) & [CodeMirror 6](https://codemirror.net/)
- 界面布局与交互设计灵感来自 **FinalShell**

---

## 许可证

本项目采用 [MIT License](LICENSE) 开源；`patches/russh` 沿用上游 Apache-2.0 许可证。
