# AGENTS.md — Pang Pet（蓝胖子桌宠，独立仓库）

面向 AI 编码代理的项目说明。功能说明见 [README.md](./README.md)，视觉规范见 [DESIGN.md](./DESIGN.md)。
本仓库原为 Pang 主仓的 `pet/` 子目录，2026-11-18 拆分为独立仓库维护，历史提交已保留。

项目中文名 **蓝胖子**，英文名 **Pang**。代码标识符用英文，界面文案用中文。禁止出现 `Jarvis`。
桌宠固定会话统一称 **「与{桌宠名称}对话」**（本桌宠名为蓝胖子 → 「与蓝胖子对话」）。

## 定位

Pang 桌面桌宠：React + TypeScript + Vite 前端 + Tauri（Rust）壳。包含三类界面：
桌宠本体（透明小窗）、功能窗口（语音聊天 / 设置 / 模型下载 / 折跃门 / 传送门 / 二维码等）、
多窗口共享组件。前端通过 RPC（`src/shared/rpc.ts`）与 Rust 侧通信，业务数据来自本机 Pang Server（默认 `http://localhost:5000`）。

## 命令（在仓库根目录执行）

```bash
npm run dev            # Vite 开发服务器
npm run build          # tsc 类型检查 + 窗口清单检查 + vite build（类型错误会中断）
npm run test           # vitest 单元测试
npm run check          # 功能窗口清单 + 版本号一致性检查
npm run tauri dev      # 桌面端开发（需 Rust 工具链）
```

## 视觉规范（写界面必读）

- **先读 [DESIGN.md](./DESIGN.md)**：令牌速查、窗口外框、通用组件（`.pang-*`）、页面前缀约定、新页面 checklist。
- 令牌定义处：`src/components/theme.css`（`--p-*`，唯一色值来源）与 `src/components/pang-ui.css`（`.pang-window` 内的 `--pang-*` 转接层）。
- 硬约束：颜色只写 `var(--p-*)` / `var(--pang-*)`，**页面 CSS 不出现字面色值**；文本只用四级令牌；语义色配套 `*-soft / *-border / *-ring` 使用。

## 编码约定

- 每个功能窗口 = 一个组件（`src/components/<Name>.tsx`）+ 同名 CSS（`<Name>.css`）；类名带页面缩写前缀（如 `vc-`、`settings-`），通用控件复用 `.pang-*`。
- 桌宠本体样式在 `src/App.css`（`.pet-*`）；功能窗口样式不进 `App.css`。
- 变更记录统一写仓库根 `docs/`，命名 `YYYYMMDD_HHmm_变更主题.md`，内容含变更背景、修改文件、核心改动、验证结果。

## 版本号同步规范

发布新版本时，以下 5 处版本号必须同步为同一值，缺一不可：

1. `package.json` → `version`
2. `src-tauri/tauri.conf.json` → `version`（安装包文件名的真实来源）
3. `src-tauri/Cargo.toml` → `version`
4. `src-tauri/Cargo.lock` → `name = "pet"` 的 `version`（跑一次 `cargo build` 自动更新）
5. `README.md` → 第 3 行「当前版本：**x.y.z**」，并在「版本记录」中补充新版本条目

`npm run check`（`npm run build` 的前置步骤）会自动校验上述一致性，不一致时构建中断。

### 版本更新亮点提示同步

- 文件：`src/core/featureReminders.ts` → `FEATURE_REMINDERS` 数组
- 每条亮点的 `version` 字段必须与实际发布版本一致，不得标错版本号
- 新版本中用户可感知的功能变更，应在数组末尾追加对应亮点条目（内部重构不添加）
- 亮点 id 用 `YYYY-MM-DD-短描述` 格式，发布后不可复用
- 每条亮点建议 2-3 条短句 bullets，标题不超过 12 字
- 机制：亮点按发布顺序逐条弹出，用户点过「知道了」后写入 localStorage 水位，不再重复打扰

## 跨平台兼容规范

- 所有代码变更必须兼容 Windows、macOS、Linux 三端。
- 涉及平台差异的逻辑需通过 `src-tauri/src/platform_compat.rs` 统一管理，避免在业务代码中散落 `#[cfg(target_os = ...)]`。
- 新增 Tauri API 使用时，需确认该 API 在三个目标平台上均受支持；若某平台不支持，需提供 fallback 方案。
- UI 组件需在三端均保持一致的交互体验，平台特有的行为（如 macOS 菜单栏、Windows 系统托盘）需做适配处理。

## 提交约定

提交信息使用中文，避免英文。
