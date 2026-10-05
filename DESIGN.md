# DESIGN.md — pet 桌宠视觉规范

> 面向 AI 与人类开发者的**视觉规范**：桌宠（含全部功能窗口）新页面、新组件应当长什么样、怎么写。
> 工程约定（构建、窗口管理、RPC 契约）见 [README.md](./README.md)。
> 令牌的**定义处**：
> - 全局令牌 [src/components/theme.css](./src/components/theme.css)（`--p-*`，本文件是其"用法说明书"）
> - 功能窗口组件层 [src/components/pang-ui.css](./src/components/pang-ui.css)（`.pang-window` 作用域内的 `--pang-*` 与通用组件）
> - 窗口外框 [src/components/WindowFrame.css](./src/components/WindowFrame.css)
>
> 编写/修改界面时：**先读本文件 + 三个令牌文件，再动手**。

---

## 1. 设计原则

1. **品牌蓝 + 冷灰**。强调色统一取自品牌蓝色阶 `--p-blue-*`（主强调 `--p-accent = #2563eb`），中性色偏冷（`--p-gray-*`）与蓝同族。桌宠本体、功能窗口、设置页共享同一套令牌。
2. **三层语义表面**：`--p-surface`（浮层/弹窗）→ `--p-canvas`（窗口底）→ `--p-fill`（卡片/区块底），hover/active 用 `--p-fill-hover` / `--p-fill-active` 加深。
3. **文本只分三级**：`--p-text` / `--p-text-secondary` / `--p-text-muted`（另有 `--p-text-disabled`）。不要再造第四级灰——页面里曾并存 7 种灰，是明确教训。
4. **一切走令牌**：HEX / rgba 只允许出现在 `theme.css`；页面 CSS 一律 `var()`。改主题 = 改一个文件。
5. **语义色可放心用于小字**：success / danger / warning 主色均按白底对比度 ≥ 4.5:1 校准。

## 2. 令牌速查（`theme.css`，当前仅浅色）

### 2.1 品牌蓝色阶（与桌宠本体同源）

| 变量 | 取值 | 用途 |
| --- | --- | --- |
| `--p-blue-50` | `#eff5ff` | 强调淡底（`--p-accent-soft`） |
| `--p-blue-100` | `#dbe8fe` | 淡底 hover / `--p-accent-border` |
| `--p-blue-200` | `#bfd7fe` | 强调描边、禁用 |
| `--p-blue-500` | `#3b82f6` | 色阶基准 |
| `--p-blue-600` | `#2563eb` | **`--p-accent` 主强调** |
| `--p-blue-700` / `--p-blue-800` | `#1d4ed8` / `#1e3fa8` | accent-hover / accent-active |

### 2.2 中性灰阶与语义表面

| 变量 | 取值 | 用途 |
| --- | --- | --- |
| `--p-gray-0` | `#ffffff` | `--p-surface`（浮层/弹窗底） |
| `--p-gray-25` | `#fbfcfe` | `--p-surface-subtle` |
| `--p-gray-50` | `#f6f8fb` | `--p-canvas`（窗口底、标题栏底） |
| `--p-gray-100` | `#eef1f6` | `--p-fill`（卡片/区块底） |
| `--p-gray-200` | `#e3e8ef` | `--p-fill-hover`、`--p-line` |
| `--p-gray-300` | `#d2d9e3` | `--p-fill-active`、`--p-line-strong` |
| `--p-gray-400` | `#858e9c` | `--p-text-disabled`（3.3:1，禁用可读下限） |
| `--p-gray-600` | `#6b7280` | `--p-text-muted`（4.8:1） |
| `--p-gray-700` | `#5b6474` | `--p-text-secondary`（6.0:1） |
| `--p-gray-800` | `#3a4250` | 反深色块（品牌标记、提示气泡底） |
| `--p-gray-900` | `#1f242c` | **`--p-text` 主文本**（15.6:1） |

### 2.3 语义色（均带 soft / border / ring 配套）

| 语义 | 主色 | soft 淡底 | border | ring |
| --- | --- | --- | --- | --- |
| 成功 | `--p-success #0f7a52` | `--p-success-soft #e7f5ef` | `--p-success-border #b3ddc8` | rgba(15,122,82,.16) |
| 危险 | `--p-danger #b3261e` | `--p-danger-soft #fdecea` | `--p-danger-border #f3c4bf` | rgba(179,38,30,.16) |
| 警告 | `--p-warning #8a5a00` | `--p-warning-soft #fdf4e3` | `--p-warning-border #f0dcae` | rgba(138,90,0,.16) |

用法：文字用主色；淡底/状态徽章用 `*-soft`；描边用 `*-border`；聚焦光圈用 `*-ring`。**不要用 opacity 伪造淡底**。

### 2.4 形状 / 阴影 / 动效 / 字体

| 项 | 变量 | 取值 |
| --- | --- | --- |
| 圆角（五档） | `--p-radius-xs/sm/md/lg/pill` | `6 / 8 / 10 / 14 / 999px` |
| 阴影（四级） | `--p-shadow-xs/sm/md/lg` | `0 1px 2px` / `0 2px 8px` / `0 6px 20px` / `0 18px 48px`（rgba(31,36,44,α)） |
| 悬浮小块 | `--p-shadow-chip` | `0 1px 3px rgba(31,36,44,.24)` |
| 动效 | `--p-ease` | `cubic-bezier(.4,0,.2,1)` |
| 时长 | `--p-dur-fast/dur/dur-slow` | `120 / 160 / 240ms` |
| 字体 | `--p-font` | system-ui 栈（`-apple-system…PingFang SC…`） |
| 等宽 | `--p-font-mono` | `"SF Mono", Monaco, monospace` |

> 当前**无暗色主题、无字号缩放**：字号是固定 px（页面 14px 基准）。未来若要加暗色或缩放，改动只进 `theme.css`，页面 CSS 不动。

## 3. 窗口与外框（`WindowFrame.css`）

所有功能窗口共用 `.pang-window` 外框：

- 结构：`58px` 标题栏（`.pang-window-header`，`--p-gray-50` 底 + 底部描边）+ 内容区（`.pang-window-content`，各页面自行负责滚动）。
- 外框本体：`--p-surface` 底、`1px var(--p-line)` 描边、`--p-radius-lg (14px)` 圆角、`--p-shadow-sm`（扁平化：不再用更重阴影）。
- 标题栏按钮（`.pang-window-button`）：`34×34px` 方形、透明底、hover 变 `--p-fill-hover`；`--window-*` 是兼容层（= `--p-*` 转接），新代码优先直接写 `--p-*` 或 `--pang-*`。

新功能窗口：在 `WindowFrame` 内写页面，页面根元素用 `flex:1; min-height:0` 撑满内容区。

## 4. 通用组件（`pang-ui.css`，作用域 `.pang-window`）

`--pang-*` 是 `theme.css → 组件` 的语义转接层（`--pang-surface / --pang-text / --pang-accent / --pang-danger / --pang-radius-* / --pang-shadow-* / --pang-gap: 12px / --pang-pad: 16px` 等），**功能窗口页面一律引用 `--pang-*`**。

| 组件 | 类名 | 要点 |
| --- | --- | --- |
| 分组卡片 | `.pang-section` | `--pang-soft` 底 + `1px --pang-line` + `--pang-radius-lg` + `padding: 14px` |
| 分组标题 | `.pang-section-header` | 14px / 600 / `--pang-text`，图标 + 标题 + 尾部操作 |
| 页面标题 | `.pang-title` | 18px / 600 |
| 说明文字 | `.pang-desc` / `.pang-help` | `--pang-muted`，13px |
| 按钮 | `.pang-btn` | `padding: 8px 14px`、`min-height: 34px`、`--pang-radius`、13px/500；hover `--pang-strong-soft`、active `--pang-active-soft` |
| 主按钮 | `.pang-btn.primary` | 实底 `--pang-accent` + 白字，hover/active 用 accent-hover/active |
| 危险按钮 | `.pang-btn.danger` | `--pang-danger` 语义 |
| 禁用态 | 各组件 | `opacity: .5; cursor: default` |

## 5. 页面命名与 CSS 前缀（重要约定）

每个功能窗口一个组件 + 同名 CSS 文件，类名**带页面缩写前缀**，避免跨页冲突：

| 前缀 | 页面/组件 | 示例 |
| --- | --- | --- |
| `.vc-` | 语音聊天 VoiceChat | `.vc-title`、`.vc-composer`、`.vc-status` |
| `.settings-` | 设置 Settings | `.settings-nav`、`.settings-content` |
| `.tool-` | ToolCard | `.tool-card` |
| `.bb-` | 折跃门 BarrierBreak | `.bb-*` |
| `.md-` | 模型下载 ModelDownload | `.md-*` |
| `.agent-` | AgentTrace | `.agent-*` |
| `.lan-` | 局域网传输 LANTransfer | `.lan-*` |
| `.feature-` | FeatureReminder | `.feature-*` |
| `.qr-` | QrDisplay | `.qr-*` |
| `.pet-` | 桌宠本体（App.css） | `.pet-stage`、`.pet-bubble-slot` |

新页面规则：`src/components/<Name>.tsx` + `<Name>.css`，根类用 `<缩写>-window`（如 `vc-window`），内部元素全部用同一前缀。通用控件（按钮、section）直接用 `pang-*`，不要重复造。

## 6. 桌宠本体（`App.css`）

- 窗口背景透明，`html/body/#root` 均 `background: transparent`、`overflow: hidden`；`user-select: none`。
- 容器 `.pet-container` 默认 `pointer-events: none`，只有 `.pet` 与 `.pet-toolbar` 恢复 `auto`。
- 宠物缩放由 `--pet-scale`（默认 1）控制，尺寸用 `calc(Npx * var(--pet-scale))`，不要写死像素。
- 气泡 `.pet-bubble-slot`：独立占位（高 48px），出现/消失不挤动宠物。

## 7. 代码硬规则（视觉相关）

1. **颜色只写 `var(--p-*)` 或 `var(--pang-*)`**：页面 CSS 不出现 hex / rgba / 色名；HEX 只允许存在于 `theme.css`。
2. 文本只用 `--p-text / --p-text-secondary / --p-text-muted / --p-text-disabled`，不新造灰阶。
3. 语义状态：文字用主色，淡底用 `*-soft`，描边用 `*-border`，聚焦用 `*-ring`；不要 opacity 伪造淡底，不用 `brightness()` 滤镜改语义色。
4. 圆角用 `--p-radius-*` 五档；动效用 `--p-dur-*` + `--p-ease`；阴影用 `--p-shadow-*`。
5. 聚焦可见性：`outline: 2px solid var(--p-accent)`（`focus-visible`），不要全局 `outline: none`。
6. 点击目标 ≥ 32px（功能窗口紧凑场景）；禁用态 `opacity: .5`。
7. 字号固定 px（页面 14px 基准，标题 18px，辅助 13px，状态 11px），不引外部字体。

## 8. 新页面 / 新组件自检清单

- [ ] 颜色全部 `var(--p-*)` / `var(--pang-*)`，无字面色值
- [ ] 页面根是 `.pang-window` 内容区内的 flex 容器（`flex:1; min-height:0`）
- [ ] 标题栏由 WindowFrame 提供，页面不重复造标题栏
- [ ] 通用控件复用 `.pang-*`（按钮/分组/标题/说明），未发明新风格
- [ ] 类名带页面前缀（`<缩写>-*`），未与其它页面冲突
- [ ] 文本只用四级令牌，未新造灰
- [ ] hover / active / disabled / focus-visible 状态齐全
- [ ] 语义色配套 soft/border/ring 使用，无 opacity 淡底
- [ ] 动效时长用 `--p-dur-*`，未随手写 `200ms` 等散值
- [ ] 桌宠本体样式进 `App.css`（`.pet-*`），功能窗口样式进组件 CSS

## 9. 维护说明

- 令牌新增/改值：只改 `src/components/theme.css`（全局）与 `pang-ui.css`（组件转接层），页面 CSS 不动。
- 本规范与代码不一致时，以 `theme.css` / `pang-ui.css` 与现有组件实测为准，并回填更新本文件。
- 视觉类变更记录照旧写仓库根 `docs/`。
