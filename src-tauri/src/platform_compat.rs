//! 跨平台兼容性处理
//!
//! 借鉴 OpenPets 在 Electron 上的跨平台踩坑经验，针对 Tauri v2 的差异做适配。
//!
//! ## Linux
//! - Wayland 不允许客户端定位/堆叠窗口 → 强制 XWayland
//! - 部分 WM（平铺/轻量）不支持透明窗口 → 运行时检测降级
//! - GNOME 默认无托盘区 → 检测后由桌宠右键菜单兜底（退出/设置）
//!
//! ## Windows
//! - 全屏应用（游戏/PPT）会剥离 HWND_TOPMOST → 周期性重新断言
//! - 透明窗口需 WS_EX_LAYERED 扩展样式 → Tauri v2 已知差异
//! - set_ignore_cursor_events 行为与 macOS 不同 → 需 WS_EX_TRANSPARENT
//!
//! ## macOS
//! - 窗口/置顶/透明均为原生支持，本模块无额外处理
//!
//! ## 全平台
//! - 用户主目录 / 数据根目录解析见 `user_home_dir`、`pang_server_home_dir`

// 下方部分导入仅在特定平台的 #[cfg] 块中使用，非目标平台会触发 unused 警告
use std::path::PathBuf;
#[allow(unused_imports)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[allow(unused_imports)]
use std::time::Duration;
#[allow(unused_imports)]
use tauri::Manager;

// ============================================================================
// 全平台：用户主目录与数据根目录
// ============================================================================

/// 用户主目录。
///
/// 语义刻意对齐服务端 Python 的 `os.path.expanduser("~")`：
///
/// - Windows：优先 `%USERPROFILE%`，其次 `%HOME%`。Python 的 ntpath 实现
///   就是 USERPROFILE 优先；而 Git Bash / MSYS 会把 `HOME` 指到 msys 的
///   home（如 `C:\msys64\home\xxx`），若这边优先 `HOME`，桌宠的
///   `~/.pang-pet` 就会和服务端的 `~/.pang` 落到两个不同的用户目录下。
/// - macOS / Linux：`$HOME`。
///
/// 都取不到时返回 `None`（服务化启动、CI 等无 HOME 场景），由调用方兜底。
pub fn user_home_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let home = env_path("USERPROFILE").or_else(|| env_path("HOME"));
    #[cfg(not(target_os = "windows"))]
    let home = env_path("HOME");

    home.filter(|path| path.is_absolute())
}

/// 读取环境变量里的一个路径；空字符串视为未设置。
fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|value| !value.as_os_str().is_empty())
}

/// 桌宠本地数据根目录 `~/.pang-pet/`。
///
/// 优先级：`PANG_PET_HOME` 环境变量 → 用户主目录下的 `.pang-pet` →
/// 系统临时目录下的 `.pang-pet`（兜底，保证不落到进程 CWD 上——
/// Windows 从资源管理器启动时 CWD 是 exe 所在目录，往往不可写）。
pub fn pang_pet_home_dir() -> PathBuf {
    if let Some(override_dir) = env_path("PANG_PET_HOME") {
        return override_dir;
    }
    match user_home_dir() {
        Some(home) => home.join(".pang-pet"),
        None => std::env::temp_dir().join(".pang-pet"),
    }
}

/// 服务端（Python）数据根目录 `~/.pang/`，桌宠从这里读取服务端皮肤。
///
/// 优先级与服务端 `robot/constants.py` 完全一致：`PANG_HOME` →
/// `用户主目录/.pang`，避免两端各算各的路径。
pub fn pang_server_home_dir() -> PathBuf {
    if let Some(override_dir) = env_path("PANG_HOME") {
        return override_dir;
    }
    match user_home_dir() {
        Some(home) => home.join(".pang"),
        None => std::env::temp_dir().join(".pang"),
    }
}

// ============================================================================
// Linux: Wayland → X11
// ============================================================================

/// 在 Tauri Builder 启动前调用。
///
/// 检测 `$XDG_SESSION_TYPE`，若为 `wayland` 则设置 `GDK_BACKEND=x11`。
/// 用户可通过 `PANG_ALLOW_WAYLAND=1` 跳过此覆盖，保留原生 Wayland 用于测试。
///
/// 背景：Wayland 协议不允许客户端请求窗口位置变更，
/// Tauri 的 `window.set_position()` 将静默失效，
/// 宠物无法移动、VoiceChat 无法定位到主窗口旁。
pub fn ensure_x11_on_linux() {
    #[cfg(target_os = "linux")]
    {
        if std::env::var("PANG_ALLOW_WAYLAND").is_ok() {
            eprintln!("[pang] PANG_ALLOW_WAYLAND is set, keeping native Wayland");
            return;
        }
        let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
        if session == "wayland" {
            std::env::set_var("GDK_BACKEND", "x11");
            eprintln!("[pang] Wayland detected → forcing GDK_BACKEND=x11 (XWayland)");
            eprintln!("[pang] Set PANG_ALLOW_WAYLAND=1 env var to skip this override");
        }
    }
    // non-Linux: no-op
}

// ============================================================================
// Windows: HWND_TOPMOST 周期性重新断言
// ============================================================================

/// 启动一个后台线程，周期性（每 1 秒）重新断言主窗口的 `always_on_top`。
///
/// 背景：当其他应用进入全屏（游戏、幻灯片放映）时，
/// Windows Shell 会静默剥离 `HWND_TOPMOST` 属性。
/// 通过「先关后开」确保 Win32 标志真正刷新，避免 API 层缓存短路。
///
/// 借鉴 OpenPets 的做法：
/// <https://github.com/OpenPetsHQ/openpets/blob/main/src/main/display.ts>
///
/// 返回 `Arc<AtomicBool>`：设为 `false` 可终止后台线程。
#[cfg(target_os = "windows")]
pub fn start_topmost_watchdog(app: tauri::AppHandle, window_label: &str) -> Arc<AtomicBool> {
    let running = Arc::new(AtomicBool::new(true));
    let running_clone = Arc::clone(&running);
    let label = window_label.to_string();

    std::thread::spawn(move || {
        while running_clone.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(1));

            let Some(win) = app.get_webview_window(&label) else {
                break; // 窗口已关闭
            };

            // 仅窗口可见时才需要重新断言
            if !win.is_visible().unwrap_or(false) {
                continue;
            }

            // 先关后开 — 强制刷新 Win32 标志
            let _ = win.set_always_on_top(false);
            let _ = win.set_always_on_top(true);
        }
    });

    running
}

/// macOS / Linux 桩：返回一个空句柄
#[cfg(not(target_os = "windows"))]
pub fn start_topmost_watchdog(_app: tauri::AppHandle, _window_label: &str) -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

// ============================================================================
// 共享：平台标识导出（供前端使用）
// ============================================================================

/// 返回当前平台标识，供前端在 UI 中显示兼容性提示
pub fn platform_tag() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

/// 返回当前 Linux 显示后端（若非 Linux 返回空字符串）
pub fn linux_display_backend() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        if std::env::var("GDK_BACKEND").unwrap_or_default() == "x11" {
            return "x11";
        }
        if std::env::var("WAYLAND_DISPLAY").is_ok() {
            return "wayland";
        }
        "unknown"
    }
    #[cfg(not(target_os = "linux"))]
    {
        ""
    }
}

// ============================================================================
// Linux: 托盘可用性检测
// ============================================================================

/// 当前桌面环境是否支持系统托盘（SNI / StatusNotifierItem）。
///
/// Linux 桌面对托盘协议的支持差异很大：
/// - KDE / XFCE / MATE / Cinnamon / LXQt / Deepin / UKUI 原生支持；
/// - GNOME（Debian 默认桌面）没有托盘区，需安装
///   `gnome-shell-extension-appindicator` 扩展；Ubuntu / Pop!_OS 预装并启用；
/// - 平铺 WM（i3 / sway / Hyprland）取决于状态栏（waybar 等支持 SNI），
///   且 `XDG_CURRENT_DESKTOP` 通常为空——无法判断时按支持处理，避免误报。
///
/// 可用 `PANG_TRAY=0` / `PANG_TRAY=1` 强制覆盖检测结果。
pub fn tray_supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        match std::env::var("PANG_TRAY").as_deref() {
            Ok("0") => return false,
            Ok("1") => return true,
            _ => {}
        }
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
        return tray_supported_for_desktop(desktop.as_deref());
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// 按桌面环境名判断托盘支持；拆成纯函数便于单测。
///
/// `XDG_CURRENT_DESKTOP` 是冒号分隔的复合值（如 `ubuntu:GNOME`），
/// 任一分量命中即可。已知不渲染 SNI 图标的只有未装扩展的 GNOME 系。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn tray_supported_for_desktop(desktop: Option<&str>) -> bool {
    let Some(desktop) = desktop else {
        return true; // 未知环境（多为平铺 WM）按支持处理，避免误报
    };
    let has = |name: &str| {
        desktop
            .split(':')
            .any(|part| part.eq_ignore_ascii_case(name))
    };
    !(has("GNOME") && !has("ubuntu") && !has("pop"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 数据根目录必须是绝对路径：相对路径会跟着进程 CWD 漂移，
    /// 而 Windows 从资源管理器启动时 CWD 是 exe 所在目录（通常不可写）。
    #[test]
    fn data_roots_are_absolute() {
        assert!(
            pang_pet_home_dir().is_absolute(),
            "~/.pang-pet 解析结果不是绝对路径"
        );
        assert!(
            pang_server_home_dir().is_absolute(),
            "~/.pang 解析结果不是绝对路径"
        );
    }

    /// 空环境变量等同于未设置：Windows 上 `%HOME%` 常为空字符串，
    /// 直接拿来拼路径会得到 `.pang-pet` 这种相对路径。
    #[test]
    fn empty_env_var_is_treated_as_unset() {
        assert_eq!(env_path("PANG_TEST_VARIABLE_THAT_IS_NOT_SET"), None);
        if let Some(home) = user_home_dir() {
            assert!(home.is_absolute());
        }
    }

    /// Debian 等未装 AppIndicator 扩展的 GNOME 系桌面默认没有托盘区，
    /// 必须识别为不支持，前端才能提示右键菜单兜底。
    #[test]
    fn tray_detection_by_desktop_name() {
        let cases: &[(&str, bool)] = &[
            ("GNOME", false),
            ("gnome", false),
            ("GNOME-Flashback:GNOME", false),
            ("ubuntu:GNOME", true),  // Ubuntu 预装并启用 AppIndicator 扩展
            ("pop:GNOME", true),     // Pop!_OS 同上
            ("KDE", true),
            ("XFCE", true),
            ("LXQt", true),
            ("GNOME:KDE", false),    // GNOME 分量在列且无 Ubuntu/Pop 例外
        ];
        for (desktop, expected) in cases {
            assert_eq!(
                tray_supported_for_desktop(Some(desktop)),
                *expected,
                "桌面环境 {desktop} 的托盘判定错误"
            );
        }
        // 平铺 WM 等未声明桌面环境：按支持处理，避免对 waybar 用户误报
        assert!(tray_supported_for_desktop(None));
        assert!(tray_supported_for_desktop(Some("")));
    }
}
