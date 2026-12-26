<div align="center">

<img src="pinvou3-app/src-tauri/icons/icon.png" alt="Pinvou Agent 图标" width="120" />

# Pinvou Agent

**面向工作、设计与代码的开源桌面 AI Agent 工作台。**

[English](README.md) · [简体中文](README.zh-CN.md) · [日本語](README.ja.md)

[![CI](https://github.com/Pinvou/pinvou-agent/actions/workflows/pr-check.yml/badge.svg)](https://github.com/Pinvou/pinvou-agent/actions/workflows/pr-check.yml)
[![License: MIT](https://img.shields.io/github/license/Pinvou/pinvou-agent)](LICENSE)
[![Version](https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fraw.githubusercontent.com%2FPinvou%2Fpinvou-agent%2Fmain%2Fpinvou3-app%2Fpackage.json&query=%24.version&label=version&color=blue)](pinvou3-app/package.json)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey)](#-快速开始)
[![GitHub Stars](https://img.shields.io/github/stars/Pinvou/pinvou-agent?style=flat)](https://github.com/Pinvou/pinvou-agent/stargazers)

[下载](https://github.com/Pinvou/pinvou-agent/releases) · [官网](https://pinvou.com/) · [QQ 用户群](#-社区与安全) · [问题反馈](https://github.com/Pinvou/pinvou-agent/issues) · [讨论区](https://github.com/Pinvou/pinvou-agent/discussions) · [安全政策](SECURITY.md)

<p align="center">
  <a href="https://pinvou.com/assets/videos/pinvou-agent-feature-update-2026-07.mp4">
    <img src="docs/assets/screenshots/mode-work.webp" alt="Pinvou Agent 工作模式">
  </a>
</p>
<p align="center">
  <a href="https://pinvou.com/assets/videos/pinvou-agent-feature-update-2026-07.mp4"><strong>▶ 观看 90 秒功能演示（中文）</strong></a>
</p>

</div>

Pinvou Agent 不只是一个聊天界面。它把通用工作、视觉设计和代码开发放进同一个桌面应用，让 AI 从“回答问题”进一步走到“**完成任务**”。你可以让它调用工具、处理文件和沉淀知识，也可以通过 ACP 驱动专业代码 Agent，或把一句描述变成可继续编辑的视觉产物。

模型既可以运行在本地，也可以接入任意 OpenAI-compatible 服务；工具、Skills 与连接器按需启用。

## 🧭 一个工作台，三种工作方式

### 💼 工作：让 AI 处理真实任务

结合文件附件、个人知识、专家角色、Skills、MCP 工具和工作流，完成资料整理、公文写作、信息检索、业务分析等任务，并把结果交付为可继续使用的文件，而不只是一段聊天回复。

从桌面工作视图发送新消息时，应用会核对输入框显示的模式与会话模式。无法读取会话模式时，模式控件会提示**模式未确认**。如果消息获准发送前模式已经改变，请查看刷新后的模式再发送。一旦消息获准发送，即使准备期间设置改变，本轮也会使用获准时的模式。代码视图发消息、编辑和重新生成继续沿用各自的发送流程。

Web 发送时仍在受理阶段检查会话的当前权限姿态。绑定模式的后台回复、评审转发和显式确认模式后的队列恢复属于桌面功能。

桌面工作视图无法确认原回合仍在运行时，会把追加文字保存在**未发送的消息**中。桌面宠物发起的回合没有绑定原始模式，文字追问也会进入此处，无法直接插入该回合。取回到草稿后，可确认并重新发送。如果传输超时且结果未知，队列消息会标记为**送达未确认**，不会自动重发，请先核对对话记录再决定是否重发。带附件等需要单独回合的消息仍可排队。若模式变化导致队列暂停，请在模式菜单选择首个可发送消息原先的模式。如果菜单已显示该模式，请再选择一次。会话确认后，队列可按原顺序继续。若要优先发送某条消息，点击它的闪电按钮。此操作可能打断正在进行的回合。

如果会话删除后，原先尚未受理的输入框直接发送请求才失败，应用打开期间可在**未发送的消息**里找回文字。打开要恢复到的会话或新草稿，再选择**放入当前草稿**，也可直接丢弃该项。

在桌面工作视图把审核决定发给 AI 时，若发送立即被拒绝，审核窗口会保留你的决定，方便重试。如果排队的审核消息稍后发送失败，它会留在队列中供重试。

### 🎨 设计：从一句描述到可编辑的视觉产物

用自然语言生成海报和数据可视化产物。生成后可以直接进入编辑模式，选中画面中的元素，调整文案、字体、颜色、尺寸和布局；也可以继续描述要求，让 AI 在当前设计上迭代。

### 💻 代码：把代码 Agent 带进真实项目

通过 [ACP](docs/multi-agent-acp.md) 在同一工作台中使用 **Codex、Claude Code 和 Kimi**。代码 Agent 可以在真实项目目录或隔离的临时工作区中阅读和修改代码、运行命令，并展示计划、工具步骤、权限请求和文件变化；会话与工作区绑定，可在应用重启后继续。

## ✨ 功能特性

### 🎯 从对话到可交付产物

- **多会话管理**与会话标题搜索，历史消息、工具调用和产物随会话持久化
- 支持 **PDF、Office 文档、图片和文本附件**，可拖拽或粘贴导入
- **产物面板**自动收集 AI 创建或修改的文件，集中预览、定位和打开
- **Markdown 产物可直接编辑**，也可选中内容继续让 AI 修改
- **Plan / YOLO 双模式**：复杂任务先确认方案，明确任务可直接执行
- **辅助对话**：任务运行期间旁路提问——每条任务挂独立侧会话，唯一工具是服务端强制的本任务历史只读视图（ADR-0024），与主任务执行上下文隔离

### 🧠 知识与记忆

- **本地知识库**支持文件管理、全文检索与向量检索；同一对话可挂载多个知识库并分别启用、停用或移除，回答保留知识库与文件来源
- **记忆中心**沉淀长期偏好和上下文，并提供候选确认与管理
- **专家卡牌池**可创建、保存和加持不同领域角色
- **Skills、Commands 与工作流**把可复用的方法固化为稳定能力

### 🔌 连接真实业务工具

- **工具商店**统一管理本地 MCP、远程 MCP、CLI 和 API 连接器
- 支持 **OAuth / SSO** 等免手填密钥的授权方式
- 可按需连接**飞书、钉钉、企业微信、腾讯会议、腾讯文档、腾讯 ima、Obsidian**，以及企查查、智慧芽、Canva、高德天气等能力
- **移动端扫码**后可远程查看和控制当前工作区

### 🖥️ 面向实际运行

- **Windows 托盘常驻** — 关闭主窗口后收起到通知区域；点击托盘图标恢复窗口，右键 → 退出可结束应用（[详情](docs/windows-system-tray.md)）
- **全局唤醒快捷键**（默认关闭，`Ctrl/Cmd+Alt+P`）— 在 设置 → 通用 中开启后，窗口在后台时也能按键将其带到前台
- **本地语音输入**，语音模型按需下载
- GPU、内存、磁盘、模型服务与上下文使用情况**集中监控**
- 版本更新通过 GitHub Releases 分发（应用内更新检查暂未启用）
- 会话、设置、知识和运行时扩展统一保存在 `~/.pinvou3/`

> [!NOTE]
> 数据是否离开本机取决于你选择的模型服务和工具。使用本地模型与本地工具时可保持本地闭环；启用云模型、远程 MCP 或第三方连接器时，相关请求会发送给对应服务。

## 📸 界面预览

<table>
  <tr>
    <td width="50%"><img src="docs/assets/screenshots/mode-design.webp" alt="Pinvou Agent 设计模式"></td>
    <td width="50%"><img src="docs/assets/screenshots/mode-code.webp" alt="Pinvou Agent 代码模式"></td>
  </tr>
  <tr>
    <td align="center">设计模式：海报与数据可视化</td>
    <td align="center">代码模式：Codex、Claude Code 与 Kimi</td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/assets/screenshots/tool-store.webp" alt="工具商店"></td>
    <td width="50%"><img src="docs/assets/screenshots/artifacts-preview.webp" alt="产物预览"></td>
  </tr>
  <tr>
    <td align="center">工具与连接器按需扩展</td>
    <td align="center">产物集中预览与交付</td>
  </tr>
</table>

## 🤖 模型接入

Pinvou Agent 支持**本地 vLLM** 和任意 **OpenAI-compatible API**。应用内可保存多个模型配置，为云端配置设置可选显示别名，并在不改变实际请求模型 ID 的情况下于不同会话间快速切换；当前提供本地 vLLM、DeepSeek、Kimi、通义千问、豆包、MiniMax、智谱、MiMo、OpenAI、Anthropic、Gemini、xAI 等配置模板，也可以填写自定义兼容端点。

本地 vLLM 示例：

```bash
export DEEPSEEK_BASE_URL="http://127.0.0.1:8000/v1"
export DEEPSEEK_API_KEY="local-no-auth"
export DEEPSEEK_MODEL="your-model-name"
```

模型地址、模型名和密钥也可以直接在应用设置中管理。对于可信开发网络内的非本机明文 HTTP 端点，开发环境还需显式设置 `DEEPSEEK_ALLOW_INSECURE_HTTP=1`。

## 🚀 快速开始

### 前置条件

- Git（支持 submodule）
- Node.js 与 npm
- Rust toolchain
- [Tauri 2 系统依赖](https://v2.tauri.app/start/prerequisites/)
- 一个可访问的 OpenAI-compatible 模型端点

源码树支持 **Linux、Windows 和 macOS**；Linux 发布包的目标基线为 Ubuntu 22.04 及以上（glibc 2.35+，x86_64 与 arm64；deb 另要求 WebKitGTK 2.40+，已应用标准更新源的 22.04 系统均满足），以及 LoongArch64（新世界：UOS V25 或 deepin 23 及以上，glibc 2.38+）。旧世界（old-world）龙芯系统（UOS V20 龙芯版、Loongnix 20、麒麟 V10 时代）不受支持：缺少 Tauri 2 运行所必需的 webkit2gtk-4.1/libsoup3，且系统 rustc 工具链停留在 1.58 及以下。macOS 发布包为 universal（Apple Silicon + Intel）构建、要求 macOS 11.0+。语音识别引擎可按构建配置打包；文件解析（PDF / Office / OCR / 压缩包等）依赖可选外部工具，可通过 Homebrew、apt 或各工具官网安装（见 `pinvou3-app/INSTALL.md`）。

### 启动应用

```bash
git clone --recursive https://github.com/Pinvou/pinvou-agent.git
cd pinvou-agent/pinvou3-app
npm ci
cd ..
./pinvou3-app/run-dev.sh
```

如果仓库已经克隆但 submodule 尚未拉取：

```bash
git submodule update --init --recursive
```

## 🏗️ 架构

[![Tauri](https://img.shields.io/badge/Tauri-2.0-24C8D8?logo=tauri&logoColor=white)](https://v2.tauri.app/)
[![React](https://img.shields.io/badge/React-19-61DAFB?logo=react&logoColor=white)](https://react.dev/)
[![Vite](https://img.shields.io/badge/Vite-8-646CFF?logo=vite&logoColor=white)](https://vite.dev/)
[![Rust](https://img.shields.io/badge/Rust-stable-DEA584?logo=rust&logoColor=white)](https://www.rust-lang.org/)

```text
React + Vite UI
       ↕ Tauri commands / events
pinvou3-app（桌面编排层）
       ↕ EngineHandle / AgentHarness
CodeWhale（Agent 底座 submodule）
       ├─ OpenAI-compatible 模型服务
       ├─ MCP servers / CLI connectors
       └─ Skills / Commands / Hooks / Compaction
```

模型调用、流式输出、工具循环、Session、MCP client、Skills、Hooks 和 Compaction 由 [CodeWhale](https://github.com/Pinvou/CodeWhale) 底座提供。`pinvou3-app/` 负责桌面 UI、运行时配置、业务编排和系统集成，不重复实现底座能力。

扩展能力时按以下边界落位：

| 需求 | 扩展位置 |
|---|---|
| 增加领域 Agent 或工具组合 | `SKILL.md` |
| 接入外部 API | 独立 MCP server 或连接器 |
| 调整模型行为 | bundle 中的 `instructions.md` |
| 桌面 UI、系统能力或 Engine 配置 | `pinvou3-app/` |
| 修复底座通用问题 | CodeWhale fork，并按 [fork policy](docs/fork-policy.md) 维护 |

## 📁 仓库结构

```text
pinvou3-app/          Tauri 2 + React/Vite 桌面应用
CodeWhale/            Agent 底座 submodule
pinvou-knowledge/     可复用知识库核心与自包含服务器
remote-control-relay/ 扫码远控的可选自托管 relay
pinvou3-app/resources/mcp-servers/
                      独立 MCP 服务
scripts/              测试、守卫、构建与发布脚本
docs/                 架构设计、验证报告与维护文档
```

## 🧪 常用验证

```bash
# 以下命令均从仓库根目录执行
(cd pinvou3-app && npm run lint:ui)
(cd pinvou3-app && npm run build:ui)
(cd pinvou3-app && npm test)

(cd pinvou3-app/src-tauri && cargo test --lib -- --test-threads=1)

./scripts/fork-guard.sh --fast
```

## 🤝 参与贡献

欢迎贡献！提交前请阅读 [贡献指南](CONTRIBUTING.zh-CN.md) 了解流程与 CI 门控；涉及 CodeWhale 底座的改动请遵循 [fork 策略](docs/fork-policy.md) 与 [当前 fork 修改清单](docs/fork-modifications.md)。参与本项目即表示同意遵守 [社区行为准则](CODE_OF_CONDUCT.md)。

## 💬 社区与安全

- 🐧 **QQ 用户交流群：1108909346** — 扫描下方二维码，或在 QQ 中搜索群号加入
- 🐛 [GitHub Issues](https://github.com/Pinvou/pinvou-agent/issues) — 可复现的 bug 与聚焦的功能建议
- 💡 [GitHub Discussions](https://github.com/Pinvou/pinvou-agent/discussions) — 问题与想法交流（社区支持为尽力而为，见 [SUPPORT.md](SUPPORT.md)）
- 🔒 **请勿在公开 Issue 中报告安全漏洞** — 请使用 [SECURITY.md](SECURITY.md) 中的私有渠道，或发送邮件至 `security@pinvou.com`

<p align="center">
  <img src="pinvou3-app/src/assets/community/qq-group-1108909346.png" alt="Pinvou Agent 官方 QQ 用户交流群二维码，群号 1108909346" width="260" />
</p>

## 📖 进一步阅读

- [第三方许可声明](THIRD_PARTY_NOTICES.md)
- [商标使用规则](TRADEMARKS.md)
- [SBOM 说明](docs/sbom.md)
- [工具市场概览](docs/工具市场.md)

## 🔗 友情链接

- [LINUX DO](https://linux.do/)

## ⭐ Star History

<a href="https://www.star-history.com/?repos=pinvou%2Fpinvou-agent&type=date">
 <picture>
   <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=pinvou%2Fpinvou-agent&type=date&theme=dark&sealed_token=k7dkorBV3gOYRbA3ai0hCjYhzSjr1TFHk6Z9Lxdr5i_rhBGio7qlD80ERUfWzofzxF8394-zl1QwsZJEhzGPELvh9_Fm4xXR5Jm4xdEAfAENh8uizuoqey8O1_1aY5b-IZZsqiZjk3VyNn3v8sAgDQmveN9oz2jtOlYmwOYMYZYOhJp8mTouzJQyRCAB" />
   <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=pinvou%2Fpinvou-agent&type=date&sealed_token=k7dkorBV3gOYRbA3ai0hCjYhzSjr1TFHk6Z9Lxdr5i_rhBGio7qlD80ERUfWzofzxF8394-zl1QwsZJEhzGPELvh9_Fm4xXR5Jm4xdEAfAENh8uizuoqey8O1_1aY5b-IZZsqiZjk3VyNn3v8sAgDQmveN9oz2jtOlYmwOYMYZYOhJp8mTouzJQyRCAB" />
   <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=pinvou%2Fpinvou-agent&type=date&sealed_token=k7dkorBV3gOYRbA3ai0hCjYhzSjr1TFHk6Z9Lxdr5i_rhBGio7qlD80ERUfWzofzxF8394-zl1QwsZJEhzGPELvh9_Fm4xXR5Jm4xdEAfAENh8uizuoqey8O1_1aY5b-IZZsqiZjk3VyNn3v8sAgDQmveN9oz2jtOlYmwOYMYZYOhJp8mTouzJQyRCAB" />
 </picture>
</a>

---

<div align="center">

Pinvou Agent 正在持续迭代中，功能状态以 `main` 分支和当前发布版本为准。

**[MIT License](LICENSE)** · 由 Pinvou 团队与社区贡献者用 ❤️ 打造

</div>
