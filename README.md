<div align="center">

<h1>Welcome to SEAshell 🐚</h1>

<p>
  <img src="docs/screenshots/main.png" alt="SEAshell 主界面" width="900" />
</p>

<p>
  <a href="https://github.com/cowcatt-sudo/SEAshell/releases/latest">
    <img src="https://img.shields.io/github/v/release/cowcatt-sudo/SEAshell?style=flat-square&label=release" alt="Release" />
  </a>
  <a href="https://github.com/cowcatt-sudo/SEAshell/releases">
    <img src="https://img.shields.io/github/downloads/cowcatt-sudo/SEAshell/total?style=flat-square" alt="Downloads" />
  </a>
  <a href="https://github.com/cowcatt-sudo/SEAshell/releases/latest">
    <img src="https://img.shields.io/badge/platform-Windows%20x64-0078D6?style=flat-square" alt="Platform Windows x64" />
  </a>
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20Tauri%202-orange?style=flat-square" alt="Built with Rust + Tauri 2" />
  <a href="LICENSE">
    <img src="https://img.shields.io/github/license/cowcatt-sudo/SEAshell?style=flat-square" alt="License" />
  </a>
  <a href="https://github.com/cowcatt-sudo/SEAshell/stargazers">
    <img src="https://img.shields.io/github/stars/cowcatt-sudo/SEAshell?style=flat-square" alt="Stars" />
  </a>
</p>

<p>
  <strong>一款面向 Teleport 集群的 FinalShell 风格 SSH / SFTP 桌面客户端</strong>
</p>

<p>
  <a href="https://github.com/cowcatt-sudo/SEAshell/releases/latest">📥 下载安装包</a>
  &nbsp;•&nbsp;
  <a href="#-快速开始">📖 使用说明</a>
  &nbsp;•&nbsp;
  <a href="#-从源码构建">🛠️ 从源码构建</a>
  &nbsp;•&nbsp;
  <a href="https://github.com/cowcatt-sudo/SEAshell/issues/new/choose">🐛 反馈问题</a>
  &nbsp;•&nbsp;
  <a href="https://github.com/cowcatt-sudo/SEAshell">⭐ Star 支持</a>
</p>

<p>
  <em>A FinalShell-style desktop SSH / SFTP client for Teleport clusters, built with Rust + Tauri 2 + russh.</em>
</p>

</div>

> 💡 SEAshell 不保存任何密码或私钥，所有认证全部复用本机 `tsh login` 生成的 Teleport 证书。

## ✨ 功能特性

| 模块 | 能力 | 说明 |
| --- | --- | --- |
| 🌐 节点树 | 搜索、筛选、分组与星标 | 解析 `tsh ls` 静态标签与 `cmd_labels` 主 IP / 绑定 IP 段，节点名完整显示，超长 IP 悬停横向滚动，右键复制 IP |
| 🖥️ 多标签终端 | xterm.js + 二进制流通道 | 支持 WebGL 渲染、10,000 行回滚、选中即复制、右键粘贴、`Ctrl+Shift+F` 搜索，以及指数退避自动重连与会话恢复 |
| 📊 监控面板 | 实时系统信息与详情页 | 单条合并 `exec` 每 2 秒采集当前激活标签页，提供进程比例条、120 点网卡/延迟柱状图、磁盘预警与完整「系统详情」页 |
| ⚡ 快捷命令 | 分类管理与批量发送 | 支持拖拽排序、`{ip}` `{hostname}` `{user}` `{uuid}` 变量替换、多会话批量发送、危险命令二次确认、JSON 导入导出与 `Ctrl+Shift+P` 速搜 |
| 📁 SFTP 文件 | 目录树、流式传输与在线编辑 | 单连接复用 `SftpSession`（禁用时自动降级 `exec`），支持路径历史、拖拽上传、64KB 流式队列、双击 `<2MB` 文件用 CodeMirror 6 编辑并保存、可视化 `chmod` 与终端 `cd` |
| 🔐 Teleport 接入 | 原生 OpenSSH 证书认证 | 自动读取 `tsh status` 与 `~/.tsh/` 证书，按 `~/.tsh/known_hosts` 集群 CA 校验主机证书（有效期与 principals），默认注入 `TELEPORT_TLS_ROUTING_CONN_UPGRADE=true` |

## 🚀 快速开始

1. 安装 [Teleport Connect](https://goteleport.com/download/) 并完成登录：
   ```powershell
   tsh login --proxy=<你的集群地址>
   ```
2. 前往 [Releases](https://github.com/cowcatt-sudo/SEAshell/releases/latest) 下载并运行最新 Windows NSIS 安装包。
3. 启动 SEAshell，双击左侧节点即可打开 SSH 终端、实时监控与 SFTP 文件管理。

**系统要求**

| 组件 | 要求 |
| --- | --- |
| 操作系统 | Windows 10 / 11（64 位） |
| 运行时 | Microsoft Edge WebView2 Runtime（Windows 11 默认内置） |
| Teleport 客户端 | Teleport Connect（自动探测内置 `tsh.exe`，也支持 `PATH` 中的 `tsh`） |

## 🛠️ 从源码构建

**环境要求**

| 工具 | 最低版本 | 说明 |
| --- | --- | --- |
| Rust | 1.89+ | `russh 0.66` 使用 Rust 2024 edition；加密后端锁定为 `ring`，无需 OpenSSL / CMake / NASM |
| Node.js | 20+ | 构建 React + TypeScript 前端 |
| VS Build Tools | 2022（C++ 桌面开发） | Windows MSVC 链接器 |

```powershell
# 1. 安装前端依赖
npm install

# 2. 启动开发模式（热更新）
npx tauri dev

# 3. 打包 Windows NSIS 安装包（产物位于 target/release/bundle/nsis/）
npx tauri build

# 4. 运行核心库单元测试
cargo test -p tshell-core --lib
```

## 🧩 关于 russh 本地补丁

根 `Cargo.toml` 通过 `[patch.crates-io]` 引入仓库内的 `patches/russh`（基于 `russh 0.66.2`，保留上游 Apache-2.0 许可证）：

| 项目 | 说明 |
| --- | --- |
| **原因** | Teleport 服务端每 5 分钟发送携带 8 字节 payload 的 `keepalive@openssh.com` 全局请求（符合 RFC 4254 §4），上游 `russh 0.66.2` 调用了 `ensure_end(&r)?`，会报 `SshEncoding(TrailingData { remaining: 8 })` 并中断连接 |
| **改动** | 仅移除 `patches/russh/src/client/encrypted.rs` 中处理 `keepalive` 的两处 `ensure_end(&r)?` 检查，与 OpenSSH 行为保持一致 |
| **影响** | 仅放宽 `keepalive` 请求的尾部数据校验，不影响密钥交换、证书校验与加解密路径，详见 [patches/russh/README.md](patches/russh/README.md) |

## ❓ 常见问题

**Q：启动后左侧节点列表为空怎么办？**
A：通常是因为本机尚未执行 `tsh login` 或证书已过期。直接点击顶栏左侧的红色状态胶囊，即可拉起浏览器完成 Teleport 登录并自动刷新节点列表。

**Q：为什么连接节点仍然依赖本机 `tsh`？**
A：SEAshell 复用 `tsh proxy ssh` 建立隧道（并注入 `TELEPORT_TLS_ROUTING_CONN_UPGRADE=true`），可天然兼容 Teleport 的反连隧道（Tunnel）、TLS Routing、L7 负载均衡与跳板架构，而 SSH 会话多路复用、监控和 SFTP 全部在进程内由 `russh` 完成。

**Q：Windows 安装时提示「未知发布者」怎么办？**
A：个人开源项目目前未购买代码签名证书，SmartScreen 可能会弹出提示。可在对应版本的 [Release 页面](https://github.com/cowcatt-sudo/SEAshell/releases/latest) 核对安装包 SHA256 校验值，或直接从源码自行构建。

## 🗺️ 路线图

- [x] Teleport 节点树（动态标签、IP 滚动、搜索/筛选/分组/星标）
- [x] 多标签 SSH 终端（xterm.js 二进制通道、自动重连与会话恢复）
- [x] 右侧实时监控面板与「系统详情」视图
- [x] 底部快捷命令面板（变量替换、批量发送、`Ctrl+Shift+P` 速搜）
- [x] 底部 SFTP 文件管理（流式传输、降级模式、CodeMirror 6 在线编辑）
- [ ] macOS / Linux 跨平台支持
- [ ] 会话录制与回放
- [ ] 多 Teleport 集群快速切换
- [ ] 主题与深色模式

## 🙏 致谢

- [russh](https://github.com/warp-tech/russh) & [russh-sftp](https://github.com/AspectUnk/russh-sftp)
- [Tauri](https://tauri.app/) & [xterm.js](https://xtermjs.org/) & [CodeMirror 6](https://codemirror.net/)
- 界面布局与交互参考了 **FinalShell**

## 📄 许可证

本项目采用 [MIT License](LICENSE) 开源；`patches/russh` 保留上游 [Apache-2.0 License](patches/russh/LICENSE)。

<p align="center">Made with ❤️ for Teleport users</p>
