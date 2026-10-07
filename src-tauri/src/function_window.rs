//! 功能窗口注册表
//!
//! 与前端 [`src/functionWindows.ts`](../../src/functionWindows.ts) 共用同一份
//! `function-windows.json`：窗口标签、标题、Hash 路由、托盘入口集中在 JSON 里，
//! 新增功能页面只改这一处，窗口创建与托盘菜单自动生效。
//!
//! 一致性由 `npm run check`（`scripts/check-function-windows.mjs`）保证：
//! 注册表中的标签与别名必须出现在 `capabilities/default.json` 的 windows 中，
//! 且所需权限不得缺失。

use serde::Deserialize;
use std::sync::OnceLock;

const REGISTRY_JSON: &str = include_str!("../../function-windows.json");

/// 托盘菜单事件 id 前缀；窗口创建入口据此反查标签。
pub const TRAY_ID_PREFIX: &str = "fn:";

/// 关闭窗口时的业务收尾方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseBehavior {
    /// 仅隐藏窗口，不做额外收尾。
    Hide,
    /// 结束录音后再隐藏。
    StopRecording,
    /// 隐藏窗口，后台接收/传输继续运行。
    KeepTransfer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrayGroup {
    /// 托盘一级菜单。
    Root,
    /// 托盘“更多”子菜单。
    More,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TrayEntry {
    pub group: TrayGroup,
    pub text: String,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct WindowSize {
    pub width: f64,
    pub height: f64,
    #[serde(rename = "minWidth")]
    pub min_width: f64,
    #[serde(rename = "minHeight")]
    pub min_height: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FunctionWindow {
    /// 窗口标签，同时决定 Hash 路由。
    pub label: String,
    /// 标题栏展示名；窗口标题为「蓝胖子 · title」。
    pub title: String,
    /// Hash 路由，与 label 一致（由一致性检查保证）。
    pub hash: String,
    /// 历史标签，打开时重定向到 label。
    #[serde(default)]
    pub aliases: Vec<String>,
    /// 托盘入口；为 None 表示该窗口只能由程序打开（如二维码窗口），不进托盘菜单。
    #[serde(default)]
    pub tray: Option<TrayEntry>,
    /// 是否出现在桌宠右键菜单（由前端消费，Rust 侧仅解析）。
    #[serde(rename = "contextMenu")]
    #[allow(dead_code)]
    pub context_menu: bool,
    /// 实验功能：未在设置页开启时拒绝打开窗口（托盘入口点击会被拦截）。
    #[serde(default)]
    pub beta: bool,
    /// 关闭时的业务收尾（由前端消费，Rust 侧仅解析）。
    #[allow(dead_code)]
    pub close: CloseBehavior,

    // ======== 布局 ========
    /// 窗口尺寸覆盖；为 None 时使用全局默认 size。
    #[serde(default)]
    pub size: Option<WindowSize>,
}

#[derive(Debug, Deserialize)]
struct Registry {
    size: WindowSize,
    /// 首次安装引导使用的窗口标签。
    onboarding: String,
    /// 双击桌宠/语音唤醒自动弹出的默认窗口标签（与前端 petDefault 同源）。
    #[serde(rename = "petDefault")]
    pet_default: String,
    windows: Vec<FunctionWindow>,
}

static REGISTRY: OnceLock<Registry> = OnceLock::new();

fn registry() -> &'static Registry {
    REGISTRY.get_or_init(|| {
        serde_json::from_str(REGISTRY_JSON)
            .expect("function-windows.json 解析失败：请检查字段是否完整")
    })
}

/// 全部已注册窗口，顺序即托盘与右键菜单的展示顺序。
pub fn all() -> &'static [FunctionWindow] {
    &registry().windows
}

/// 功能窗口统一尺寸（逻辑像素）。
pub fn size() -> &'static WindowSize {
    &registry().size
}

/// 首次安装引导使用的窗口标签。
pub fn onboarding() -> &'static str {
    &registry().onboarding
}

/// 语音唤醒/双击桌宠自动弹出的默认窗口标签。
pub fn pet_default() -> &'static str {
    &registry().pet_default
}

/// 按标签查找；历史别名同样命中。
pub fn resolve(label: &str) -> Option<&'static FunctionWindow> {
    all()
        .iter()
        .find(|entry| entry.label == label || entry.aliases.iter().any(|alias| alias == label))
}

/// 窗口创建入口：解析标签（含别名）并返回注册项。
pub fn canonical(label: &str) -> Option<&'static FunctionWindow> {
    resolve(label)
}

/// 托盘菜单 id。
pub fn tray_id(entry: &FunctionWindow) -> String {
    format!("{TRAY_ID_PREFIX}{}", entry.label)
}

/// 由托盘菜单 id 反查窗口标签。
pub fn label_from_tray_id(id: &str) -> Option<&'static str> {
    let label = id.strip_prefix(TRAY_ID_PREFIX)?;
    resolve(label).map(|entry| entry.label.as_str())
}

/// 托盘一级菜单中的功能窗口。
pub fn tray_root() -> impl Iterator<Item = &'static FunctionWindow> {
    all().iter().filter(|entry| {
        entry
            .tray
            .as_ref()
            .is_some_and(|tray| tray.group == TrayGroup::Root)
    })
}

/// 托盘“更多”子菜单中的功能窗口。
pub fn tray_more() -> impl Iterator<Item = &'static FunctionWindow> {
    all().iter().filter(|entry| {
        entry
            .tray
            .as_ref()
            .is_some_and(|tray| tray.group == TrayGroup::More)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_parses() {
        let entries = all();
        assert!(!entries.is_empty(), "注册表不能为空");
        for entry in entries {
            assert!(!entry.label.is_empty());
            assert!(!entry.title.is_empty(), "窗口 {} 缺少 title", entry.label);
            if let Some(tray) = entry.tray.as_ref() {
                assert!(
                    !tray.text.is_empty(),
                    "窗口 {} 声明了托盘入口但缺少文案",
                    entry.label
                );
            }
        }
    }

    #[test]
    fn programmatic_window_has_no_tray_entry() {
        // 二维码窗口由 BarrierBreak 通过 open_function_window 打开，
        // 托盘里出现一个空文案入口会误导用户，因此注册表用 tray: null 表达。
        let qr = resolve("qr-display").expect("二维码窗口必须登记");
        assert!(qr.tray.is_none(), "二维码窗口不应出现在托盘菜单");
        assert!(
            !qr.title.is_empty(),
            "无托盘入口的窗口同样需要标题，否则原生标题栏会显示为空"
        );
    }

    #[test]
    fn tray_groups_only_contain_declared_entries() {
        let root: Vec<_> = tray_root().map(|entry| entry.label.as_str()).collect();
        let more: Vec<_> = tray_more().map(|entry| entry.label.as_str()).collect();
        assert!(!root.is_empty(), "托盘一级菜单不能为空");
        for label in root.iter().chain(more.iter()) {
            let entry = resolve(label).expect("托盘项必须来自注册表");
            assert!(entry.tray.is_some(), "托盘项 {label} 缺少 tray 定义");
        }
        for entry in all() {
            let in_tray =
                root.contains(&entry.label.as_str()) || more.contains(&entry.label.as_str());
            assert_eq!(
                in_tray,
                entry.tray.is_some(),
                "窗口 {} 的托盘归属与 tray 定义不一致",
                entry.label
            );
        }
    }

    #[test]
    fn hash_matches_label() {
        for entry in all() {
            assert_eq!(entry.hash, entry.label, "Hash 路由必须与窗口标签一致");
        }
    }

    #[test]
    fn labels_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for entry in all() {
            assert!(
                seen.insert(entry.label.as_str()),
                "重复窗口标签: {}",
                entry.label
            );
            for alias in &entry.aliases {
                assert!(seen.insert(alias.as_str()), "别名与已有标签冲突: {alias}");
            }
        }
    }

    #[test]
    fn resolves_known_label_and_alias() {
        assert!(resolve("voice-chat").is_some());
        // wakeword-settings 是 settings 的历史别名
        let settings = resolve("wakeword-settings").expect("别名应解析到 settings");
        assert_eq!(settings.label, "settings");
        assert!(resolve("not-a-window").is_none());
    }

    #[test]
    fn tray_id_round_trip() {
        for entry in all() {
            let id = tray_id(entry);
            assert_eq!(label_from_tray_id(&id), Some(entry.label.as_str()));
        }
        assert_eq!(label_from_tray_id("voice"), None);
    }

    #[test]
    fn onboarding_window_is_registered() {
        assert!(
            resolve(onboarding()).is_some(),
            "引导窗口必须在注册表中登记"
        );
    }

    #[test]
    fn pet_default_window_is_registered() {
        assert_eq!(pet_default(), "voice-chat");
        assert!(
            resolve(pet_default()).is_some(),
            "唤醒/双击默认窗口必须在注册表中登记"
        );
    }

    #[test]
    fn default_size_is_positive() {
        let size = size();
        assert!(size.width > 0.0 && size.height > 0.0);
        assert!(size.min_width > 0.0 && size.min_height > 0.0);
    }
}
