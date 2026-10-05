# AGENTS.md — pet 桌宠

面向 AI 编码代理的项目说明。人类向功能说明见 [README.md](./README.md)；仓库级约定见根目录 `AGENTS.md` 与 `docs/`。

项目中文名 **蓝胖子**，英文名 **Pang**。代码标识符用英文，界面文案用中文。禁止出现 `Jarvis`。

## 定位

Pang 桌面桌宠：React + TypeScript + Vite 前端 + Tauri（Rust）壳。包含三类界面：
桌宠本体（透明小窗）、功能窗口（语音聊天 / 设置 / 模型下载 / 折跃门 / 传送门 / 二维码等）、
多窗口共享组件。前端通过 RPC（`src/shared/rpc.ts`）与 Rust 侧通信，业务数据来自本机 Server（默认 `http://localhost:5000`）。

## 命令（在 `pet/` 目录下执行）

```bash
npm run dev            # Vite 开发服务器
npm run build          # tsc 类型检查 + 窗口清单检查 + vite build（类型错误会中断）
npm run test           # vitest 单元测试
npm run check          # 功能窗口清单一致性检查
npm run tauri dev      # 桌面端开发（需 Rust 工具链）
```

## 视觉规范（写界面必读）

- **先读 [DESIGN.md](./DESIGN.md)**：令牌速查、窗口外框、通用组件（`.pang-*`）、页面前缀约定、新页面 checklist。
- 令牌定义处：`src/components/theme.css`（`--p-*`，唯一色值来源）与 `src/components/pang-ui.css`（`.pang-window` 内的 `--pang-*` 转接层）。
- 硬约束：颜色只写 `var(--p-*)` / `var(--pang-*)`，**页面 CSS 不出现字面色值**；文本只用四级令牌；语义色配套 `*-soft / *-border / *-ring` 使用。

## 编码约定

- 每个功能窗口 = 一个组件（`src/components/<Name>.tsx`）+ 同名 CSS（`<Name>.css`）；类名带页面缩写前缀（如 `vc-`、`settings-`），通用控件复用 `.pang-*`。
- 桌宠本体样式在 `src/App.css`（`.pet-*`）；功能窗口样式不进 `App.css`。
- 变更记录统一写仓库根 `docs/`，不在本目录新增架构文档。
