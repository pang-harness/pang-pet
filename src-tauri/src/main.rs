// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Linux：Wayland 检测 → 强制 X11（必须在 Tauri 启动前设置环境变量）
    tauri_app_lib::platform_compat::ensure_x11_on_linux();

    tauri_app_lib::run()
}
