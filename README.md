# Pang Pet（蓝胖子）

当前版本：**0.1.6**

> 本仓库原为 Pang 主仓的 `pet/` 子目录，2026-11-18 拆分为独立仓库维护，Git 提交历史已保留。

## 功能特性

### 桌宠交互

- **缩放控制**：右键菜单支持 0.5x / 0.75x / 1x / 1.25x 四档动画播放速度调节。
- **水平翻转**：一键镜像翻转宠物朝向。
- **漫游模式**：开启后宠物在桌面上自主行走（落地、停留、行走三段式运动引擎），遇屏幕边缘自动折返；拖拽或对话时自动暂停。
- **开机自启动**：可在「设置 → 基础」中开关，登录桌面后自动拉起桌宠（Windows、macOS、Linux）。
- **皮肤切换**：右键菜单内建皮肤子菜单，列出已安装皮肤并标示当前选中项。

### 语音与 AI

- **离线唤醒**：基于 Sherpa-ONNX 本地关键词识别（KWS），无需联网即可语音唤醒桌宠，支持自定义唤醒词与灵敏度。
- **语音对话**：集成 Sherpa-ONNX 流式语音识别（STT），本地语音转文字后，通过 ACP 协议连接本机 `traecli acp serve` 驱动 AI Agent 实时对话。

### 数据传输

- **传送门**：基于 LocalSend v2 协议扫描同网设备，支持文件与文本消息收发，无需数据线或第三方中转。
- **折跃门**：将文件编码为二维码、彩色码或音频频谱，实现完全离线、无网络、无蓝牙的跨设备数据传输。

## 皮肤使用说明

将下载的皮肤放置到以下目录中（`~` 表示当前用户的主目录）：

```text
~/.pang-pet/pets/downloaded
```

如果目录不存在，可在终端执行以下命令创建：

```bash
mkdir -p ~/.pang-pet/pets/downloaded
```

目前提供四个皮肤：

- 蓝胖子（默认）
- QQ
- GPT娘
- DS大肥鱼

## 编译与预览

以下命令在本仓库根目录执行。请先安装 Node.js、npm 和 Rust；macOS 编译还需要 Xcode Command Line Tools（可运行 `xcode-select --install` 安装）。

首次使用先安装前端依赖：

```bash
cd /你的项目路径/pang-pet
npm install
```

### 桌面应用开发预览

启动完整的 Tauri 桌面应用，支持前端热更新：

```bash
npm run tauri -- dev
```

如果提示找不到 `cargo`，请确认已安装 Rust，并在当前终端补充路径后重试：

```bash
export PATH="$HOME/.cargo/bin:$PATH"
```

也可以直接一条命令启动（含路径与 PATH）：

```bash
cd /你的项目路径/pang-pet && PATH="$HOME/.cargo/bin:$PATH" npm run tauri dev
```

### 编译与打包

构建前端、编译 Rust 并生成桌面安装包：

```bash
npm run tauri -- build
```

需要详细构建日志时：

```bash
npm run tauri -- build --verbose
```

macOS 默认构建产物位于：

- Apple Silicon 安装包：`src-tauri/target/release/bundle/dmg/Pang Pet_0.1.5_aarch64.dmg`

### 构建速度与产物体积

- **需要 Rust 1.90 以上**：该版本起 Linux 上 rustc 默认改用自带的 rust-lld 链接器，增量构建的链接耗时显著降低。
- **开发构建默认不带完整调试信息**：`Cargo.toml` 的 `[profile.dev]` 设为 `debug = "line-tables-only"`，`libtauri_app_lib.so` 由 406MB 降至 122MB，同时保留 panic 回溯的行号。需要完整符号调试时临时覆盖，不必改文件：

  ```bash
  cargo build --config 'profile.dev.debug="full"'
  ```

- **链接器进一步加速（可选）**：Linux 已默认 rust-lld，无需任何配置；macOS 需 `brew install llvm`、Windows 需安装 LLVM，然后在 `src-tauri/.cargo/config.toml` 里取消对应平台的注释。该文件默认全部为注释，不会改变任何平台的构建行为。

### 浏览器预览

启动前端开发服务器：

```bash
npm run dev
```

仅编译前端并预览构建结果：

```bash
npm run build
npm run preview
```

浏览器访问地址以终端输出为准。浏览器预览适合查看前端页面；依赖 Tauri 原生接口的功能需使用桌面应用开发预览。

## 开发与测试

### 单元测试

前端单元测试使用 Vitest，覆盖核心逻辑与状态机：

```bash
npm run test          # 运行全部测试
npm run test -- --watch # watch 模式，文件变更自动重跑
```

### 代码检查与构建验证

```bash
npm run check          # 功能窗口注册一致性 + 版本号一致性检查
npm run build          # tsc 类型检查 + check + vite 构建
```

### 仅 Rust 侧单独验证（需 Rust 工具链）：

```bash
cd src-tauri
cargo check --lib      # 语法与 CI 一致，只检查库代码（不依赖系统依赖）
cargo test --lib     # 运行 Rust 单元测试（需要模型文件与音频设备）
```

### Linux 上缺少 Tauri 系统依赖（webkit2gtk 等）时，可用 `cargo check --lib` 做语法级检查，跳过依赖 GTK 的模块。

Linux 上直接运行 Rust 端（仅库逻辑，不启动 Tauri 窗口）：

```bash
export PATH="$HOME/.cargo/bin:$PATH" && cd src-tauri && cargo run
```

### 常用开发命令速查

| 目的 | 命令 |
|------|------|
| 桌面应用开发（热更新） | `npm run tauri -- dev` |
| 仅前端预览 | `npm run dev` |
| 前端构建验证 | `npm run build` |
| 单元测试 | `npm run test` |
| 打包发布 | `npm run tauri -- build` |
| Rust 语法检查 | `cd src-tauri && cargo check --lib` |

如果提示找不到 `cargo`，请先确认已安装 Rust，并在当前终端补充 PATH：

```bash
export PATH="$HOME/.cargo/bin:$PATH"
```

## 版本记录

### 0.1.6

- 本地模型目录改为 `<模型ID>/<版本>/` 分层结构，并新增 `manifest.json` 统一记录版本与文件清单。
- 已下载的模型不再因目录调整而重复下载，升级后直接复用现有模型。
- 模型路径统一走清单解析，缺失时回退到旧目录名，兼容历史安装。

### 0.1.5

- TTS 改用持久化音频输出流，消除句间音量跌落，播放更连贯且更省资源。
- 录音按钮点击即反馈，不再因后端收尾而感觉失灵；快速连点能正确切换。
- 语音识别过滤纯语气词（如「嗯/啊/哦」），不再误触发回复。
- ACP 授权卡片修复：支持字符串授权 ID，授权弹窗能正常弹出与回传。
- 新增开机自启动开关（设置 → 基础），兼容 Windows、macOS、Linux。

### 0.1.4

- 前端目录重构：`src/` 平铺文件归类至 `core/` 与 `hooks/`，仅保留入口文件。
- TTS 流水线并行合成，消除句间停顿。
- 桌宠文件拖拽支持，首期支持皮肤包 ZIP 自动安装。
- Agent 审批模式选择器改为工具栏下拉菜单，优化空间利用率。
- 权限授权弹窗 UI 美化，支持"本次放行/始终允许/拒绝"三级选项。
- macOS 缩放菜单竞态修复。

### 0.1.2

- 无托盘环境（GNOME 等）右键菜单兜底：设置、退出与已开启的实验功能入口。
- Linux 音频采集改用 pw-record 后端，新增启动电平诊断与静音态零电平告警。
- 全套应用图标重新生成，补齐 icon.ico / icon.icns 支持 Windows NSIS 打包。
- Terminal 终端面板：支持在桌宠界面内打开终端，执行常用命令。

### 0.1.1

- 版本号升级，同步构建信息。

### 0.1.0

- 当前版本，提供蓝胖子（默认）、QQ、GPT娘、DS大肥鱼四个皮肤。
- 下载皮肤放置目录：`~/.pang-pet/pets/downloaded`。

版本号需要同步的位置：`package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`，以及本文件第 3 行的「当前版本」。发布新版本时需同步更新上述配置及版本记录、安装包文件名，并更新相应锁文件。

## macOS 安装提示（未签名公证版本）

当前 DMG 为 adhoc 签名，通过网络传输到其他 Mac 后，双击可能提示“已损坏，应该将它移到废纸篓”或“无法验证开发者”。将应用拖入“应用程序”目录后，在终端执行以下命令解除 Gatekeeper 拦截：

```bash
xattr -cr "/Applications/Pang Pet.app"
```

然后重新打开应用即可。该方式仅适用于 Apple Silicon（arm64）机型；正式对外分发请配置 Developer ID 签名与公证。
