mod acp_client;
mod audio_service;
mod function_window;
mod lan_transfer;
mod logging;
mod model_manager;
mod model_manifest;
mod pang_pet_home;
mod pet_motion_engine;
pub mod platform_compat;
mod prompt_template;
mod skin_manager;
mod stt;
mod tts;
mod wakeword;
mod wakeword_settings;

use acp_client::{AcpAgentConfig, AcpCancelHandle, AcpEvent, AcpSession, PermissionDecision};
use audio_service::{AudioInputService, AudioState};
use pet_motion_engine::PetMotionEngine;
use skin_manager::{PetSkinJson, SkinInfo, SkinManager};
use stt::OnlineSttService;
use tokio::sync::mpsc;
use tts::TtsService;
use wakeword::WakewordService;

/// Windows always_on_top 守护线程句柄
/// 作为 Tauri 管理状态持有，确保线程在应用生命周期内运行
#[allow(dead_code)]
struct TopmostWatchdog(std::sync::Arc<std::sync::atomic::AtomicBool>);

/// STT 懒加载容器：启动不加载模型，首次进入录音时才构建 OnlineSttService。
///
/// 流式识别（~167MB）+ 纠错（~239MB）合计约 400MB，懒加载可显著缩短启动时间。
/// 若核心模型尚未下载完成，首次初始化会失败并打日志，不影响其他功能。
struct LazyOnlineStt {
    inner: std::sync::Mutex<Option<OnlineSttService>>,
    streaming_model_dir: String,
    refinement_model_dir: String,
    voice_activity_cb: Option<stt::VoiceActivityCallback>,
}

impl LazyOnlineStt {
    fn new(
        streaming_model_dir: String,
        refinement_model_dir: String,
        voice_activity_cb: Option<stt::VoiceActivityCallback>,
    ) -> Self {
        Self {
            inner: std::sync::Mutex::new(None),
            streaming_model_dir,
            refinement_model_dir,
            voice_activity_cb,
        }
    }

    /// 若尚未初始化则构建一次；返回是否就绪。
    fn ensure(&self, app: &tauri::AppHandle) -> bool {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        if guard.is_some() {
            return true;
        }
        // 后台尚未发布完整模型时，不要逐音频帧调用原生识别器加载半成品。
        if !model_manager::models_ready_group(model_manager::ModelGroup::Core) {
            return false;
        }
        match OnlineSttService::new(
            app.clone(),
            &self.streaming_model_dir,
            &self.refinement_model_dir,
            self.voice_activity_cb.clone(),
        ) {
            Ok(service) => {
                *guard = Some(service);
                true
            }
            Err(e) => {
                crate::plog!("[Pang] STT 服务懒加载失败: {}", e);
                false
            }
        }
    }

    fn process_audio(&self, samples: &[f32], sample_rate: u32) {
        if let Ok(guard) = self.inner.lock() {
            if let Some(service) = guard.as_ref() {
                service.process_audio(samples, sample_rate);
            }
        }
    }

    fn finish(&self) {
        if let Ok(guard) = self.inner.lock() {
            if let Some(service) = guard.as_ref() {
                service.finish();
            }
        }
    }

    fn reset(&self) {
        if let Ok(guard) = self.inner.lock() {
            if let Some(service) = guard.as_ref() {
                service.reset();
            }
        }
    }
}

#[derive(serde::Serialize)]
struct PlatformInfo {
    os: &'static str,
    display_backend: String,
}

use anyhow::{anyhow, Result};
#[cfg(not(target_os = "linux"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(not(target_os = "linux"))]
use cpal::SampleFormat;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tauri::{
    menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, WebviewWindow,
};
use tauri_plugin_autostart::ManagerExt;

#[tauri::command]
fn start_stt(
    app: tauri::AppHandle,
    audio_service: tauri::State<'_, AudioInputService>,
    stt_service: tauri::State<'_, LazyOnlineStt>,
    tts_service: tauri::State<'_, TtsService>,
) -> Result<(), String> {
    tts_service.cancel();
    audio_service.set_muted(false);
    if !stt_service.ensure(&app) {
        return Err("语音识别模型尚未就绪，请等待后台下载完成后重试".into());
    }
    audio_service.set_state(AudioState::Listening);
    Ok(())
}

#[tauri::command]
async fn stop_stt(app: tauri::AppHandle, discard: Option<bool>) -> Result<(), String> {
    // 模型收尾与音频锁等待可能耗时，不能占用 WebView 所在线程。
    tauri::async_runtime::spawn_blocking(move || {
        let audio_service = app.state::<AudioInputService>();
        let stt_service = app.state::<LazyOnlineStt>();
        if discard.unwrap_or(false) {
            // 关闭/清空只丢弃录音，不做离线精修，也不发出 stt-final 自动发送。
            if audio_service.get_state() == AudioState::Listening {
                audio_service.set_state(AudioState::Sleeping);
            }
            stt_service.reset();
        } else if audio_service.get_state() == AudioState::Listening {
            audio_service.set_state(AudioState::Processing);
            stt_service.finish();
            audio_service.set_state(AudioState::Sleeping);
        }
    })
    .await
    .map_err(|error| error.to_string())
}

// 移除 set_speaking

#[tauri::command]
fn get_audio_state(audio_service: tauri::State<AudioInputService>) -> AudioState {
    audio_service.get_state()
}

#[tauri::command]
fn set_muted(
    audio_service: tauri::State<AudioInputService>,
    stt_service: tauri::State<LazyOnlineStt>,
    muted: bool,
) -> Result<(), String> {
    if muted {
        // 静音：结束当前识别并进入 Muted，音频环在 Muted 下不处理唤醒词与识别
        if audio_service.get_state() == AudioState::Listening {
            stt_service.finish();
        }
        audio_service.set_muted(true);
        // 暂停音频采集流，真正释放麦克风占用
        audio_service.set_mic_active(false);
    } else {
        audio_service.set_muted(false);
        // 恢复采集，重新启用麦克风
        audio_service.set_mic_active(true);
    }
    Ok(())
}

/// 查询当前是否开启了开机自启动。
#[tauri::command]
fn get_autostart(app: tauri::AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

/// 开启 / 关闭开机自启动。
#[tauri::command]
fn set_autostart(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let autolaunch = app.autolaunch();
    if enabled {
        autolaunch.enable().map_err(|e| e.to_string())
    } else {
        autolaunch.disable().map_err(|e| e.to_string())
    }
}

/// 切换主窗口的 OS 级点击穿透（借鉴 OpenPets 的 setIgnoreMouseEvents）
/// 开启后：宠物以外的透明区域完全穿透鼠标到下方应用
#[tauri::command]
fn set_ignore_cursor_events(app: tauri::AppHandle, ignore: bool) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        win.set_ignore_cursor_events(ignore)
            .map_err(|e| format!("set_ignore_cursor_events 失败: {e}"))
    } else {
        Err("main 窗口不存在".into())
    }
}

/// 前端就绪后显示主窗口，并同步托盘菜单显隐文案。
///
/// 主窗口初始隐藏（tauri.conf.json visible:false），避免 Linux WebKitGTK
/// 首帧渲染前露出 GTK 黑底（启动黑闪）。显示动作收归此命令：show 的同时
/// 刷新托盘菜单，否则菜单按启动时的隐藏状态固化为「显示宠物」，用户点击
/// 反而会把桌宠藏起来。
#[tauri::command]
fn show_main_window(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        win.show().map_err(|e| format!("显示主窗口失败: {e}"))?;
        refresh_tray_menu(&app);
        // 桌面宠物窗口已就绪：从程序坞切到菜单栏驻留，Dock 不再显示。
        switch_to_menu_bar_app(&app);
        Ok(())
    } else {
        Err("main 窗口不存在".into())
    }
}

/// macOS：将应用从 Dock 模式切换为菜单栏驻留（无 Dock 图标，仅托盘）。
/// 仅在 macOS 上生效，其他平台无操作。
pub(crate) fn switch_to_menu_bar_app(app: &tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    {
        use tauri::ActivationPolicy;
        if let Err(e) = app.set_activation_policy(ActivationPolicy::Accessory) {
            crate::plog!("[Pang] 切换菜单栏驻留失败: {e}");
        }
    }
    let _ = app; // 非 macOS 平台忽略
}

/// 启用/停用宠物物理运动（重力漫游）
#[tauri::command]
fn toggle_pet_motion(engine: tauri::State<PetMotionEngine>) -> Result<bool, String> {
    let next = !engine.is_enabled();
    engine.set_enabled(next);
    Ok(next)
}

/// 查询运动引擎是否已启用
#[tauri::command]
fn get_pet_motion_enabled(engine: tauri::State<PetMotionEngine>) -> bool {
    engine.is_enabled()
}

/// 用户拖拽或业务交互期间暂停漫游，释放后从窗口实时位置重新接管。
#[tauri::command]
fn set_pet_motion_paused(engine: tauri::State<PetMotionEngine>, paused: bool) {
    engine.set_paused(paused);
}

/// Agent 正在听写、思考或播报时暂停自主漫游。
#[tauri::command]
fn set_pet_motion_busy(engine: tauri::State<PetMotionEngine>, busy: bool) {
    engine.set_busy(busy);
}

/// 返回当前平台信息（供前端 UI 显示兼容性提示）
#[tauri::command]
fn get_platform_info() -> PlatformInfo {
    PlatformInfo {
        os: platform_compat::platform_tag(),
        display_backend: platform_compat::linux_display_backend().to_string(),
    }
}

// ============================================================================
// 音频控制（TTS / 假说话）
// ============================================================================

/// TTS 播放是否被阻断：功能未启用 或 喇叭静音。
fn tts_blocked(home: &pang_pet_home::PangPetHome, audio_service: &AudioInputService) -> bool {
    !home.tts_enabled() || audio_service.is_speaker_muted()
}

#[tauri::command]
fn play_tts(
    app: tauri::AppHandle,
    text: String,
    tts_service: tauri::State<'_, TtsService>,
    audio_service: tauri::State<'_, AudioInputService>,
    home: tauri::State<'_, pang_pet_home::PangPetHome>,
) -> Result<(), String> {
    if tts_blocked(&home, &audio_service) {
        return Ok(());
    }
    audio_service.set_state(AudioState::Speaking);
    // 播报前清空 STT 内部缓冲与识别流，防止之前残留的音频在播报后被误识别
    if let Some(stt) = app.try_state::<LazyOnlineStt>() {
        stt.reset();
    }
    // 整段播报：开启一轮会话，入队全文；worker 异步合成播放，不阻塞 Tauri 命令线程
    tts_service.begin_stream();
    tts_service
        .enqueue(&text)
        .map_err(|e| format!("TTS 入队失败: {e}"))?;
    tts_service.end_stream();
    Ok(())
}

/// 流式播放开始：清空旧队列，建立新会话。配合 ACP 流式 token 分片。
#[tauri::command]
fn tts_begin_stream(
    app: tauri::AppHandle,
    tts_service: tauri::State<'_, TtsService>,
    audio_service: tauri::State<'_, AudioInputService>,
    home: tauri::State<'_, pang_pet_home::PangPetHome>,
) -> Result<(), String> {
    if tts_blocked(&home, &audio_service) {
        return Ok(());
    }
    audio_service.set_state(AudioState::Speaking);
    if let Some(stt) = app.try_state::<LazyOnlineStt>() {
        stt.reset();
    }
    tts_service.begin_stream();
    Ok(())
}

/// 流式播放追加一段文本（通常是前端按句切分后的一个句子）。
#[tauri::command]
fn play_tts_chunk(
    text: String,
    tts_service: tauri::State<'_, TtsService>,
    audio_service: tauri::State<'_, AudioInputService>,
    home: tauri::State<'_, pang_pet_home::PangPetHome>,
) -> Result<(), String> {
    if tts_blocked(&home, &audio_service) {
        return Ok(());
    }
    tts_service
        .enqueue(&text)
        .map_err(|e| format!("TTS 分片入队失败: {e}"))
}

/// 结束流式会话。实际 Cooldown 由 worker 在队列排空后通过 on_idle 回调触发。
#[tauri::command]
fn tts_end_stream(tts_service: tauri::State<'_, TtsService>) {
    tts_service.end_stream();
}

#[tauri::command]
fn cancel_tts(
    audio_service: tauri::State<'_, AudioInputService>,
    tts_service: tauri::State<'_, TtsService>,
) {
    tts_service.cancel();
    // 手动打断 TTS 后也标记播报结束，进入 Listening 时扬声器尾奏
    // 会被静默保护期丢弃，避免被误识别成新的指令（自对话）。
    audio_service.mark_tts_finished();
}

/// 查询当前使用的 TTS 引擎（"matcha" / "melo" / "piper"）。
#[tauri::command]
fn get_tts_engine(tts_service: tauri::State<'_, TtsService>) -> String {
    tts_service.current_engine().as_str().to_string()
}

/// 查询最近一次 TTS 合成/播放的结构化结果（引擎/采样率/时长/状态/错误码）。
/// 尚未播放过时返回 `Idle` 状态的占位结果。
#[tauri::command]
fn get_tts_last_result(tts_service: tauri::State<'_, TtsService>) -> tts::TtsPlayResult {
    tts_service.last_result()
}

/// 喇叭静音：关闭后停止当前 TTS 播放，后续所有 TTS/音效输出均被阻断。
#[tauri::command]
fn set_speaker_muted(
    audio_service: tauri::State<AudioInputService>,
    tts_service: tauri::State<'_, TtsService>,
    muted: bool,
) {
    audio_service.set_speaker_muted(muted);
    if muted {
        tts_service.cancel();
    }
}

/// 查询喇叭静音状态。
#[tauri::command]
fn is_speaker_muted(audio_service: tauri::State<AudioInputService>) -> bool {
    audio_service.is_speaker_muted()
}

/// 查询 TTS 功能是否已启用（持久化在 state.json，默认关）。
#[tauri::command]
fn get_tts_enabled(home: tauri::State<'_, pang_pet_home::PangPetHome>) -> bool {
    home.tts_enabled()
}

/// 启用/禁用 TTS 功能并持久化。
#[tauri::command]
fn set_tts_enabled(
    home: tauri::State<'_, pang_pet_home::PangPetHome>,
    tts_service: tauri::State<'_, TtsService>,
    enabled: bool,
) -> Result<(), String> {
    home.set_tts_enabled(enabled)?;
    if !enabled {
        tts_service.cancel();
    }
    Ok(())
}

/// 切换 TTS 引擎并重新加载对应模型。非法引擎名或加载失败时返回错误。
#[tauri::command]
fn set_tts_engine(
    app: tauri::AppHandle,
    engine: String,
    tts_service: tauri::State<'_, TtsService>,
) -> Result<String, String> {
    let engine = tts::TtsEngine::from_str(&engine)
        .ok_or_else(|| format!("不支持的 TTS 引擎: {engine}（可选 matcha / melo / piper）"))?;
    tts_service.cancel();
    let model_root = model_manager::models_dir();
    tts_service
        .load_engine(&model_root, engine)
        .map_err(|e| format!("加载 TTS 引擎失败: {e}"))?;
    // 加载成功后再持久化，确保下次启动沿用同一引擎
    if let Some(home) = app.try_state::<pang_pet_home::PangPetHome>() {
        home.set_tts_engine_state(engine.as_str())?;
    }
    Ok(engine.as_str().to_string())
}

// ============================================================================
// P4-1: 皮肤管理 Tauri 命令
// ============================================================================

/// 列出所有可用皮肤（前端右键菜单皮肤选择用）
#[tauri::command]
fn list_skins(manager: tauri::State<SkinManager>) -> Vec<SkinInfo> {
    manager.list_skins()
}

/// 加载指定皮肤的完整 JSON（前端初始化时调用）
/// 找不到时返回默认 CSS 皮肤，保证永远有可用皮肤
#[tauri::command]
fn load_skin(manager: tauri::State<SkinManager>, skin_id: Option<String>) -> PetSkinJson {
    let loaded = match skin_id {
        Some(target) => manager.load_skin(&target),
        None => manager.load_active_skin(),
    };
    match loaded {
        Ok(s) => s,
        Err(_) => skin_manager::default_css_skin_json(),
    }
}

/// 切换当前皮肤（持久化到 state.json）
#[tauri::command]
fn set_active_skin(
    manager: tauri::State<SkinManager>,
    skin_id: String,
) -> Result<PetSkinJson, String> {
    let skin = manager.load_skin(&skin_id)?;
    manager.save_active_skin(&skin_id)?;
    Ok(skin)
}

/// 读取皮肤 spritesheet 作为 base64 data URL
/// 绕过 Tauri asset 协议限制，确保任意路径的皮肤图片都能在 Webview 中显示
#[tauri::command]
fn read_skin_spritesheet(
    manager: tauri::State<SkinManager>,
    skin_id: String,
    filename: Option<String>,
) -> Result<String, String> {
    let fname = filename.unwrap_or_else(|| "spritesheet.webp".to_string());
    manager.read_spritesheet_data_url(&skin_id, &fname)
}

/// 检查启动所需的最小模型集合（仅唤醒模型）是否就绪。
///
/// 启动只看这一项；其余模型由后台自愈线程异步下载，不阻塞启动。
#[tauri::command]
async fn check_models_ready() -> bool {
    tauri::async_runtime::spawn_blocking(model_manager::startup_models_ready)
        .await
        .unwrap_or(false)
}

/// 列出全部模型及其就绪状态（按分组返回，供前端渲染下载面板）。
#[tauri::command]
async fn list_models() -> Vec<model_manager::ModelStatus> {
    tauri::async_runtime::spawn_blocking(model_manager::list_models)
        .await
        .unwrap_or_default()
}

/// 异步等待指定分组下载完成，阻塞网络/磁盘操作只在工作线程执行。
///
/// `group` 为 `None` 时下载全部；传 `"startup"` / `"core"` / `"tts"` / `"optional"`
/// 时只下载对应分组。首次引导只下 `startup`，其余分组由后台自愈补齐。
/// 通过 `model-download-progress` 事件汇报进度。
#[tauri::command]
async fn download_models(app: tauri::AppHandle, group: Option<String>) -> Result<(), String> {
    let target = match group.as_deref() {
        None => None,
        Some("startup") => Some(model_manager::ModelGroup::Startup),
        Some("core") => Some(model_manager::ModelGroup::Core),
        Some("tts") => Some(model_manager::ModelGroup::Tts),
        Some("optional") => Some(model_manager::ModelGroup::Optional),
        Some(other) => return Err(format!("未知模型分组: {other}")),
    };
    tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<()> {
        let _lock = model_manager::wait_download_lock()?;
        model_manager::ensure_models_group(&app, target)?;
        if target.is_none() || target == Some(model_manager::ModelGroup::Startup) {
            activate_wakeword_service(&app)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))
}

/// 按用户选择下载 TTS 模型；不加载引擎，失败时仍可重试同一选择。
#[tauri::command]
async fn download_tts_models(app: tauri::AppHandle, engine: String) -> Result<(), String> {
    let engine =
        tts::TtsEngine::from_str(&engine).ok_or_else(|| format!("不支持的 TTS 引擎: {engine}"))?;
    tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<()> {
        let _lock = model_manager::wait_download_lock()?;
        model_manager::ensure_tts_models(&app, engine)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))
}

/// 切换指定模型的活跃版本。
#[tauri::command]
fn switch_model_version(model_id: String, revision: String) -> Result<(), String> {
    let root = model_manager::models_dir();
    let mut manifest =
        crate::model_manifest::load_manifest(&root).map_err(|e| format!("{e:#}"))?;
    crate::model_manifest::switch_version(&mut manifest, &model_id, &revision)
        .map_err(|e| format!("{e:#}"))?;
    // 记录清单变更时间
    manifest.updated_at = chrono::Utc::now().to_rfc3339();
    crate::model_manifest::save_manifest(&root, &manifest)
        .map_err(|e| format!("{e:#}"))
}

/// 获取指定模型的版本列表。
#[tauri::command]
fn get_model_versions(
    model_id: String,
) -> Result<Vec<crate::model_manifest::ModelRevisionInfo>, String> {
    let root = model_manager::models_dir();
    crate::model_manifest::get_model_revisions(&root, &model_id)
        .map_err(|e| format!("{e:#}"))
}

/// 首次下载 KWS 后直接启用唤醒服务，避免下载完成重启打断安装引导。
fn activate_wakeword_service(app: &tauri::AppHandle) -> anyhow::Result<()> {
    let settings = app.state::<wakeword_settings::WakewordSettings>();
    let _guard = settings
        .lock
        .lock()
        .map_err(|_| anyhow!("唤醒词设置锁异常"))?;
    if app.try_state::<WakewordService>().is_none() {
        let config = settings.load()?;
        let keywords =
            wakeword_settings::keyword_line(&config.phrase, config.score, config.threshold)?;
        let root = model_manager::models_dir();
        let dir = model_manager::resolve_model_path(
            &root,
            "sherpa-onnx-kws-zipformer-zh-en-3M",
            "sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20",
        )
        .ok_or_else(|| anyhow!("KWS 模型目录不存在"))?;
        wakeword_settings::validate_tokens(&keywords, &dir.join("tokens.txt"))?;
        let service = WakewordService::new(
            app.clone(),
            &dir.to_string_lossy(),
            &keywords,
            config.score,
            config.threshold,
        )?;
        app.manage(service);
    }
    app.state::<Arc<AtomicBool>>()
        .store(true, std::sync::atomic::Ordering::Release);
    Ok(())
}

/// 下载完成后重启应用，使语音服务重新初始化
#[tauri::command]
fn restart_app(app: tauri::AppHandle) {
    // 短暂延迟后重启，确保前端能先看到完成提示
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        app.restart();
    });
}

/// 退出应用。
///
/// GNOME 等无托盘环境下没有「退出」菜单项，桌宠右键菜单用此命令兜底，
/// 避免用户只能 kill 进程。
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

/// 当前桌面环境是否支持系统托盘；前端据此决定是否提示右键菜单兜底。
#[tauri::command]
fn tray_supported() -> bool {
    platform_compat::tray_supported()
}

// ============================================================================
// ACP（Agent Client Protocol）桌宠直连模式
// 桌宠 Rust 侧 spawn traecli acp serve 子进程，不依赖 Python Server
// ============================================================================

use std::sync::Mutex;

struct ActiveAcpSession {
    run_id: u64,
    cancel_handle: AcpCancelHandle,
}

#[derive(Clone)]
struct ActivePermissionChannel {
    run_id: u64,
    tx: mpsc::UnboundedSender<PermissionDecision>,
}

struct AcpRuntime {
    next_run_id: u64,
    active_run_id: Option<u64>,
    session: Option<ActiveAcpSession>,
}

/// ACP 运行状态。运行编号与会话由同一把锁保护，避免旧任务误清理新会话。
struct AcpState {
    runtime: Mutex<AcpRuntime>,
    /// 当前任务的权限决策通道发送端（每次 acp_run 刷新）。
    /// `acp_permission_respond` 命令把用户决策灌入此通道，
    /// 由流式读取任务按 request_id 匹配后写回 Agent。
    permission_tx: Mutex<Option<ActivePermissionChannel>>,
}

impl AcpState {
    fn new() -> Self {
        Self {
            runtime: Mutex::new(AcpRuntime {
                next_run_id: 0,
                active_run_id: None,
                session: None,
            }),
            permission_tx: Mutex::new(None),
        }
    }

    /// 记录当前任务的权限决策发送端（供 acp_permission_respond 使用）。
    fn set_permission_tx(&self, run_id: u64, tx: mpsc::UnboundedSender<PermissionDecision>) {
        if let Ok(mut holder) = self.permission_tx.lock() {
            *holder = Some(ActivePermissionChannel { run_id, tx });
        }
    }

    fn send_permission_decision(&self, decision: PermissionDecision) -> Result<(), String> {
        let active = self
            .permission_tx
            .lock()
            .map_err(|e| format!("权限通道状态不可用: {e}"))?
            .clone()
            .ok_or_else(|| "当前没有进行中的 ACP 任务".to_string())?;
        let is_active = self
            .runtime
            .lock()
            .map(|runtime| runtime.active_run_id == Some(active.run_id))
            .unwrap_or(false);
        if !is_active {
            return Err("当前没有进行中的 ACP 任务".to_string());
        }
        active
            .tx
            .send(decision)
            .map_err(|_| "权限通道已关闭".to_string())
    }

    fn is_active(&self, run_id: u64) -> bool {
        self.runtime
            .lock()
            .map(|runtime| runtime.active_run_id == Some(run_id))
            .unwrap_or(false)
    }

    fn begin_run(&self) -> Result<(u64, Option<ActiveAcpSession>), String> {
        let mut runtime = self.runtime.lock().map_err(|error| error.to_string())?;
        runtime.next_run_id += 1;
        let run_id = runtime.next_run_id;
        runtime.active_run_id = Some(run_id);
        Ok((run_id, runtime.session.take()))
    }

    fn finish_run(&self, run_id: u64) {
        if let Ok(mut runtime) = self.runtime.lock() {
            if runtime.active_run_id == Some(run_id) {
                runtime.active_run_id = None;
                if runtime.session.as_ref().map(|active| active.run_id) == Some(run_id) {
                    runtime.session = None;
                }
            }
        }
        if let Ok(mut holder) = self.permission_tx.lock() {
            if holder.as_ref().map(|active| active.run_id) == Some(run_id) {
                *holder = None;
            }
        }
    }
}

/// 检查 traecli/traex 是否可用
#[tauri::command]
fn acp_check_agent() -> bool {
    let available = AcpAgentConfig::default().is_available();
    eprintln!("[Pang] ACP agent 检测: available={available}");
    available
}

/// 语音播报约束（模板不可用时的回落文案，与 acp_task.md 保持一致）
const FALLBACK_REPLY_RULE: &str = "这是语音聊天场景。直接回答用户问题，优先使用一句简短自然的话。\
仅在确有必要时补充少量内容。输出纯文本，不要使用表情、Markdown、标题、列表、序号、括号、引号或其他装饰符号。\
只使用逗号和句号断句。";

/// 拼装发往 Agent 的任务提示词
///
/// 模板 `~/.pang-pet/prompts/acp_task.md` 由用户/AI 维护，可用变量
/// `pet_name` / `personalization` / `task`，条件块 `{{#if personalization}}`。
/// 模板不可读或语法非法时回落到内置 `format!` 拼接——话术是产品底线，
/// 不能因为一个可编辑文件坏了就让 Agent 收不到任务。
fn build_acp_task_prompt(
    template: &str,
    pet_name: &str,
    personalization: &str,
    task: &str,
) -> String {
    let vars = prompt_template::vars_from(&[
        ("pet_name", pet_name),
        ("personalization", personalization),
        ("task", task),
    ]);
    match prompt_template::try_render(template, &vars) {
        Some(text) if text.contains(task) => text,
        Some(_) => {
            crate::plog!("[ACP] acp_task.md 渲染结果丢失任务正文，回落内置拼接");
            fallback_acp_task_prompt(pet_name, personalization, task)
        }
        None => {
            crate::plog!("[ACP] acp_task.md 语法非法，回落内置拼接");
            fallback_acp_task_prompt(pet_name, personalization, task)
        }
    }
}

/// 内置拼接：与历史 `format!` 行为逐字一致，作为模板链路的兜底
fn fallback_acp_task_prompt(pet_name: &str, personalization: &str, task: &str) -> String {
    if personalization.is_empty() {
        format!(
            "你的名字是：{}\n\n【回复要求】\n{}\n\n【任务】\n{}",
            pet_name, FALLBACK_REPLY_RULE, task
        )
    } else {
        format!(
            "你的名字是：{}\n\n【用户偏好，完成任务时请遵循】\n{}\n\n【回复要求】\n{}\n\n【任务】\n{}",
            pet_name, personalization, FALLBACK_REPLY_RULE, task
        )
    }
}

/// 发起 ACP 任务（立即返回，流式事件通过 Tauri event 推送）
/// 事件名：acp:token / acp:tool-call / acp:plan / acp:final / acp:error / acp:cancelled
#[tauri::command]
async fn acp_run(
    app: tauri::AppHandle,
    state: tauri::State<'_, AcpState>,
    task: String,
    cwd: Option<String>,
) -> Result<u64, String> {
    let config = AcpAgentConfig::default();
    if !config.is_available() {
        return Err("未找到 traecli 或 traex。请安装 TRAE CLI：https://docs.trae.cn".into());
    }

    let work_dir = cwd.unwrap_or_else(|| {
        app.try_state::<pang_pet_home::PangPetHome>()
            .map(|home| home.work_dir().to_string_lossy().to_string())
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| ".".to_string())
            })
    });

    // 任务提示词来自可编辑模板 ~/.pang-pet/prompts/acp_task.md（见 prompt_template）：
    // 宠物名 / 个性化文本 / 任务三段由模板拼装，模板缺失或语法非法时回落到内置拼接，
    // 保证话术永远发得出去。
    let (pet_name, personalization, template) = app
        .try_state::<pang_pet_home::PangPetHome>()
        .map(|home| {
            (
                home.pet_name(),
                home.personalization(),
                home.acp_task_prompt(),
            )
        })
        .unwrap_or_else(|| {
            (
                pang_pet_home::DEFAULT_PET_NAME.to_string(),
                String::new(),
                pang_pet_home::DEFAULT_ACP_TASK_PROMPT.to_string(),
            )
        });
    let task = build_acp_task_prompt(&template, &pet_name, &personalization, &task);

    // 新请求接管运行权，并在锁内取出旧会话，防止旧任务随后误清理新会话。
    let (run_id, previous_session) = state.begin_run()?;
    if let Some(previous) = previous_session {
        crate::plog!(
            "[ACP] run_id={} 接管任务，取消旧 run_id={}",
            run_id,
            previous.run_id
        );
        previous.cancel_handle.cancel();
    }

    // 后台执行
    let app_clone = app.clone();
    tokio::spawn(async move {
        let result = run_acp_task(&app_clone, &config, &work_dir, &task, run_id).await;

        // 仅当前任务仍持有运行权时才清理，避免旧任务结束后误杀新会话。
        if let Some(state) = app_clone.try_state::<AcpState>() {
            state.finish_run(run_id);
        }

        if let Err(e) = result {
            let _ = app_clone.emit(
                "acp:error",
                serde_json::json!({ "run_id": run_id, "message": e }),
            );
        }
    });

    Ok(run_id)
}

/// 取消正在运行的 ACP 任务
#[tauri::command]
fn acp_cancel(state: tauri::State<'_, AcpState>, run_id: u64) -> Result<(), String> {
    let session = {
        let mut runtime = state.runtime.lock().map_err(|e| e.to_string())?;
        if runtime.active_run_id != Some(run_id) {
            return Ok(());
        }
        runtime.active_run_id = None;
        runtime
            .session
            .take()
            .filter(|active| active.run_id == run_id)
    };
    if let Some(active) = session {
        active.cancel_handle.cancel();
    }
    Ok(())
}

/// 回传用户对某个 ACP 权限请求的决策。`option_id` 为空表示拒绝/取消。
#[tauri::command]
fn acp_permission_respond(
    state: tauri::State<'_, AcpState>,
    request_id: serde_json::Value,
    option_id: Option<String>,
) -> Result<(), String> {
    state.send_permission_decision(PermissionDecision {
        request_id,
        option_id,
    })
}

/// 内部：执行完整的 ACP 任务流程
async fn run_acp_task(
    app: &tauri::AppHandle,
    config: &AcpAgentConfig,
    cwd: &str,
    task: &str,
    run_id: u64,
) -> Result<(), String> {
    crate::plog!("[ACP] run_acp_task 启动 run_id={}", run_id);

    // 1. 启动子进程
    let mut session = AcpSession::start(config.clone())
        .await
        .map_err(|e| format!("启动 Agent 失败: {e}"))?;
    crate::plog!("[ACP] 子进程已启动");
    let cancel_handle = session.cancel_handle();
    if let Some(state) = app.try_state::<AcpState>() {
        let mut runtime = state.runtime.lock().map_err(|e| e.to_string())?;
        if runtime.active_run_id == Some(run_id) {
            runtime.session = Some(ActiveAcpSession {
                run_id,
                cancel_handle,
            });
        } else {
            drop(runtime);
            crate::plog!("[ACP] run_id={} 在子进程启动后已被取消", run_id);
            let _ = app.emit("acp:cancelled", serde_json::json!({ "run_id": run_id }));
            return Ok(());
        }
    } else {
        return Err("ACP 状态不可用".into());
    }
    if !acp_run_is_active(app, run_id) {
        crate::plog!("[ACP] run_id={} 在子进程启动后已被取消", run_id);
        let _ = app.emit("acp:cancelled", serde_json::json!({ "run_id": run_id }));
        return Ok(());
    }

    // 2. 握手
    if let Err(error) = session.initialize().await {
        if !acp_run_is_active(app, run_id) {
            let _ = app.emit("acp:cancelled", serde_json::json!({ "run_id": run_id }));
            return Ok(());
        }
        return Err(format!("initialize 失败: {error}"));
    }
    crate::plog!("[ACP] initialize 完成");
    if !acp_run_is_active(app, run_id) {
        crate::plog!("[ACP] run_id={} 在 initialize 后已被取消", run_id);
        let _ = app.emit("acp:cancelled", serde_json::json!({ "run_id": run_id }));
        return Ok(());
    }

    // 3. 创建会话
    if let Err(error) = session.new_session(cwd).await {
        if !acp_run_is_active(app, run_id) {
            let _ = app.emit("acp:cancelled", serde_json::json!({ "run_id": run_id }));
            return Ok(());
        }
        return Err(format!("session/new 失败: {error}"));
    }
    crate::plog!("[ACP] session/new 完成");
    if !acp_run_is_active(app, run_id) {
        crate::plog!("[ACP] run_id={} 在 session/new 后已被取消", run_id);
        let _ = app.emit("acp:cancelled", serde_json::json!({ "run_id": run_id }));
        return Ok(());
    }

    // 握手完成，通知前端
    let _ = app.emit("acp:started", serde_json::json!({ "run_id": run_id }));

    // 4. 发起任务。为本次运行新建权限决策通道：把写回端交给流式读取任务，
    //    发送端挂在 AcpState 供 acp_permission_respond 命令使用。
    let (permission_tx, permission_rx) = mpsc::unbounded_channel::<PermissionDecision>();
    if let Some(state) = app.try_state::<AcpState>() {
        state.set_permission_tx(run_id, permission_tx);
    }
    let mut rx = session
        .prompt(task, permission_rx)
        .await
        .map_err(|e| format!("session/prompt 失败: {e}"))?;
    crate::plog!("[ACP] prompt sent, 等待事件流...");

    if !acp_run_is_active(app, run_id) {
        crate::plog!("[ACP] run_id={} 在 prompt 后已被取消", run_id);
        let _ = app.emit("acp:cancelled", serde_json::json!({ "run_id": run_id }));
        return Ok(());
    }

    // 5. 转发流式事件到前端；session 留在当前任务中维持子进程生命周期。
    while let Some(event) = rx.recv().await {
        match event {
            AcpEvent::Token { content } => {
                let _ = app.emit(
                    "acp:token",
                    serde_json::json!({ "run_id": run_id, "text": content }),
                );
            }
            AcpEvent::Thought { content } => {
                let _ = app.emit(
                    "acp:thought",
                    serde_json::json!({ "run_id": run_id, "text": content }),
                );
            }
            AcpEvent::ToolCall {
                id,
                title,
                kind,
                status,
                raw_input,
            } => {
                let _ = app.emit(
                    "acp:tool-call",
                    serde_json::json!({
                        "run_id": run_id, "id": id, "title": title,
                        "kind": kind, "status": status, "raw_input": raw_input
                    }),
                );
            }
            AcpEvent::ToolCallUpdate {
                id,
                title,
                status,
                content,
                raw_input,
            } => {
                let _ = app.emit(
                    "acp:tool-call-update",
                    serde_json::json!({
                        "run_id": run_id, "id": id, "title": title,
                        "status": status, "content": content, "raw_input": raw_input
                    }),
                );
            }
            AcpEvent::Plan { entries } => {
                let _ = app.emit(
                    "acp:plan",
                    serde_json::json!({ "run_id": run_id, "entries": entries }),
                );
            }
            AcpEvent::PermissionRequest {
                request_id,
                title,
                options,
            } => {
                let _ = app.emit(
                    "acp:permission",
                    serde_json::json!({
                        "run_id": run_id,
                        "request_id": request_id.clone(),
                        "title": title,
                        "options": options,
                    }),
                );
            }
            AcpEvent::FileWrite { path } => {
                let _ = app.emit(
                    "acp:file-write",
                    serde_json::json!({ "run_id": run_id, "path": path }),
                );
            }
            AcpEvent::Usage { used, size } => {
                let _ = app.emit(
                    "acp:usage",
                    serde_json::json!({ "run_id": run_id, "used": used, "size": size }),
                );
            }
            AcpEvent::Final {
                text,
                thought,
                stop_reason,
                agent,
                cwd,
                tool_calls,
            } => {
                let _ = app.emit(
                    "acp:final",
                    serde_json::json!({
                        "run_id": run_id,
                        "text": text,
                        "thought": thought,
                        "stop_reason": stop_reason,
                        "agent": agent,
                        "cwd": cwd,
                        "tool_calls": tool_calls,
                    }),
                );
                return Ok(());
            }
            AcpEvent::Error { message } => {
                // 只返回 Err：由 acp_run 的外层闭包统一 emit acp:error，
                // 避免同一错误推送给前端两次（第二次因 prev=null 被丢弃）。
                return Err(message);
            }
            AcpEvent::Cancelled => {
                let _ = app.emit("acp:cancelled", serde_json::json!({ "run_id": run_id }));
                return Ok(());
            }
        }
    }

    // channel 关闭但没收到 Final
    let _ = app.emit(
        "acp:error",
        serde_json::json!({ "run_id": run_id, "message": "连接意外断开" }),
    );
    Err("连接意外断开".into())
}

fn acp_run_is_active(app: &tauri::AppHandle, run_id: u64) -> bool {
    app.try_state::<AcpState>()
        .map(|state| state.is_active(run_id))
        .unwrap_or(false)
}

#[cfg(test)]
mod acp_state_tests {
    use super::AcpState;
    use crate::acp_client::PermissionDecision;
    use tokio::sync::mpsc;

    #[test]
    fn stale_run_cannot_clear_new_active_run() {
        let state = AcpState::new();
        let (old_run, _) = state.begin_run().expect("创建旧任务");
        let (new_run, _) = state.begin_run().expect("创建新任务");

        state.finish_run(old_run);
        assert!(state.is_active(new_run));

        state.finish_run(new_run);
        assert!(!state.is_active(new_run));
    }

    #[test]
    fn finish_run_clears_only_matching_permission_channel() {
        let state = AcpState::new();
        let (old_run, _) = state.begin_run().expect("创建旧任务");
        let (old_tx, _old_rx) = mpsc::unbounded_channel::<PermissionDecision>();
        state.set_permission_tx(old_run, old_tx);

        let (new_run, _) = state.begin_run().expect("创建新任务");
        let (new_tx, _new_rx) = mpsc::unbounded_channel::<PermissionDecision>();
        state.set_permission_tx(new_run, new_tx);

        state.finish_run(old_run);
        assert!(
            state
                .permission_tx
                .lock()
                .expect("读取权限通道")
                .as_ref()
                .is_some_and(|active| active.run_id == new_run),
            "旧任务结束时不应误清新任务的权限通道"
        );

        state.finish_run(new_run);
        assert!(
            state.permission_tx.lock().expect("读取权限通道").is_none(),
            "当前任务结束后应清空权限通道"
        );
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            get_autostart,
            set_autostart,
            play_tts,
            cancel_tts,
            get_tts_engine,
            get_tts_last_result,
            set_tts_engine,
            tts_begin_stream,
            play_tts_chunk,
            tts_end_stream,
            set_speaker_muted,
            is_speaker_muted,
            get_tts_enabled,
            set_tts_enabled,
            start_stt,
            stop_stt,
            get_audio_state,
            set_muted,
            set_ignore_cursor_events,
            show_main_window,
            toggle_pet_motion,
            get_pet_motion_enabled,
            set_pet_motion_paused,
            set_pet_motion_busy,
            get_platform_info,
            list_skins,
            load_skin,
            set_active_skin,
            read_skin_spritesheet,
            check_models_ready,
            download_models,
            download_tts_models,
            list_models,
            switch_model_version,
            get_model_versions,
            wakeword_settings::get_wakeword_config,
            wakeword_settings::set_wakeword_config,
            open_function_window,
            restart_app,
            quit_app,
            tray_supported,
            lan_transfer::lan_discover,
            lan_transfer::lan_start_receiver,
            lan_transfer::lan_stop_receiver,
            lan_transfer::lan_get_status,
            lan_transfer::lan_send_file,
            lan_transfer::lan_send_text,
            lan_transfer::lan_set_save_dir,
            lan_transfer::lan_set_signaling_server,
            lan_transfer::lan_set_auto_accept,
            lan_transfer::lan_respond_request,
            pang_pet_home::get_pang_pet_home,
            pang_pet_home::get_pet_name,
            pang_pet_home::set_pet_name,
            pang_pet_home::get_chat_config,
            pang_pet_home::set_chat_config,
            pang_pet_home::get_beta_features,
            pang_pet_home::set_beta_feature,
            pang_pet_home::get_personalization,
            pang_pet_home::set_personalization,
            pang_pet_home::get_pet_config,
            pang_pet_home::apply_pet_config,
            pang_pet_home::is_pet_onboarded,
            pang_pet_home::finish_pet_onboarding,
            pang_pet_home::get_seen_feature_reminders,
            pang_pet_home::mark_feature_reminder_seen,
            acp_check_agent,
            acp_run,
            acp_cancel,
            acp_permission_respond
        ])
        .setup(|app| {
            // ------ ~/.pang-pet/ 本地数据目录（先建目录，模型与日志都落在这里） ------
            let pang_pet_home = pang_pet_home::PangPetHome::init();
            logging::init(&pang_pet_home.logs_dir());
            crate::plog!("[Pang] 桌宠本地目录: {}", pang_pet_home.root().display());

            // ------ 模型目录解析（先做旧版 app_data_dir 一次性迁移） ------
            model_manager::migrate_legacy_models_dir(app.handle());
            let model_root = model_manager::models_dir();

            // 首次安装：桌宠先隐藏，避免在引导完成前抢占屏幕焦点
            let needs_onboarding = !pang_pet_home.is_onboarded();

            // ------ 皮肤管理器 ------
            let pang_pet_root = pang_pet_home.root().clone();
            let lan_alias = pang_pet_home.lan_alias();
            let skin_manager = SkinManager::new(pang_pet_home.pets_dir());
            app.manage(pang_pet_home);
            app.manage(skin_manager);

            let kws_model_dir = model_manager::resolve_model_path(
                &model_root,
                "sherpa-onnx-kws-zipformer-zh-en-3M",
                "sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20",
            )
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
            let ww_settings = wakeword_settings::WakewordSettings::new(
                &pang_pet_root,
                wakeword_settings::DEFAULT_USER_ID,
            );
            let ww_config = ww_settings.load().unwrap_or_default();
            let keywords = wakeword_settings::keyword_line(
                &ww_config.phrase,
                ww_config.score,
                ww_config.threshold,
            );
            let (ww_score, ww_threshold) = (ww_config.score, ww_config.threshold);
            app.manage(ww_settings);
            let streaming_model_dir = model_manager::resolve_model_path(
                &model_root,
                "sherpa-onnx-streaming-zipformer-zh-int8",
                "sherpa-onnx-streaming-zipformer-zh-int8-2025-06-30",
            )
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
            let refinement_model_dir = model_manager::resolve_model_path(
                &model_root,
                "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8",
                "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17",
            )
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

            // ------ 初始化音频状态服务（无论模型是否就绪都创建） ------
            let audio_service = AudioInputService::new(app.handle().clone());

            // ------ 启动只校验唤醒模型（KWS），避免读取数百 MB 做哈希 ------
            let startup_ready = model_manager::startup_models_ready();
            crate::plog!("[Pang] 启动模型（KWS）就绪: {}", startup_ready);
            // 标记当前唤醒链路是否可用；STT/TTS 懒加载，不依赖此标记。
            let models_ready_flag = Arc::new(AtomicBool::new(startup_ready));

            // ------ 唤醒词服务：仅 KWS 就绪时启动（~5MB，启动秒开） ------
            let wakeword_service = if startup_ready {
                match &keywords {
                    Ok(kws) => WakewordService::new(
                        app.handle().clone(),
                        &kws_model_dir,
                        kws,
                        ww_score,
                        ww_threshold,
                    )
                    .map_err(|e| crate::plog!("[Pang] 唤醒词服务初始化失败: {}", e))
                    .ok(),
                    Err(e) => {
                        crate::plog!("[Pang] 唤醒词配置解析失败: {}", e);
                        None
                    }
                }
            } else {
                crate::plog!("[Pang] 唤醒模型未就绪，唤醒词服务未启动。请下载模型。");
                None
            };

            // STT 语音活动回调：检测到说话时通知音频服务重置空闲计时器
            let voice_activity_cb = {
                let audio_service = audio_service.clone();
                Arc::new(move || {
                    audio_service.notify_voice_activity();
                }) as Arc<dyn Fn() + Send + Sync>
            };

            // ------ STT：懒加载容器，启动不加载（~400MB），首次录音时构建 ------
            let lazy_stt = LazyOnlineStt::new(
                streaming_model_dir,
                refinement_model_dir,
                Some(voice_activity_cb),
            );

            // ------ TTS：只绑定模型目录与引擎偏好，不加载（~300MB+），首次播报时构建 ------
            let tts_service = TtsService::new();
            tts_service.bind_models_dir(&model_root);
            // 读回上次持久化的 TTS 引擎；失败时回退默认引擎
            let saved = app
                .try_state::<pang_pet_home::PangPetHome>()
                .map(|home| home.tts_engine(tts::TtsEngine::default().as_str()))
                .unwrap_or_else(|| tts::TtsEngine::default().as_str().to_string());
            let engine = tts::TtsEngine::from_str(&saved).unwrap_or_default();
            tts_service.set_engine(engine);
            // 流式队列排空时触发 Cooldown：旧实现在 play_tts 后台线程 join 后调用 enter_cooldown，
            // 新实现把这一步交给 worker 的 on_idle 回调。
            let audio_for_idle = audio_service.clone();
            tts_service.set_on_idle(move || {
                audio_for_idle.enter_cooldown();
            });

            app.manage(audio_service);
            app.manage(tts_service);
            app.manage(lazy_stt);
            if let Some(ws) = wakeword_service {
                app.manage(ws);
            }
            app.manage(models_ready_flag.clone());

            // ------ 宠物运动引擎 ------
            let motion_engine = PetMotionEngine::new(
                app.handle().clone(),
                "main",
                tauri::PhysicalSize::new(200u32, 240u32),
                pang_pet_root.join("state.json"),
            );
            app.manage(motion_engine);

            // ------ 传送门状态 ------
            let lan_state = lan_transfer::LanTransferState::new(app.handle(), lan_alias);
            app.manage(lan_state);

            // ------ ACP 桌宠直连状态 ------
            app.manage(AcpState::new());

            // ------ Windows always_on_top 守护 ------
            let topmost_watchdog =
                platform_compat::start_topmost_watchdog(app.handle().clone(), "main");
            app.manage(TopmostWatchdog(topmost_watchdog));

            // ------ 音频采集线程 ------
            let app_handle = app.handle().clone();
            let mrf = models_ready_flag.clone();
            std::thread::spawn(move || {
                if let Err(e) = start_audio_capture(app_handle, mrf) {
                    crate::plog!("[Pang] 音频采集失败: {}", e);
                }
            });

            // ------ 后台自愈：仅补齐 Core 识别模型，TTS 由用户选择下载 ------
            // 首次安装只引导下载 KWS，其余识别模型在此后台下载，
            // 完成后发射 `models-ready` 事件，前端可据此刷新状态，无需重启。
            // KWS 就绪后才开始；失败最多重试 10 轮，每轮间隔 30s。
            let selfheal_app = app.handle().clone();
            std::thread::spawn(move || {
                const MAX_ATTEMPTS: usize = 10;
                // 等待引导下载 KWS，不能提前占锁让数百 MB 下载挡住唤醒模型。
                while !model_manager::startup_models_ready() {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                let groups = [model_manager::ModelGroup::Core];
                let mut permanent_failure = [false; 1];
                for attempt in 1..=MAX_ATTEMPTS {
                    // 首轮延后启动，避开启动期的 KWS 校验与引导下载抢资源；
                    // 后续轮次作为失败重试的等待间隔。
                    std::thread::sleep(std::time::Duration::from_secs(if attempt == 1 { 2 } else { 30 }));

                    let core_ready =
                        model_manager::models_ready_group(model_manager::ModelGroup::Core);
                    if core_ready {
                        crate::plog!("[model] Core 模型已就绪，无需后台补齐");
                        return;
                    }

                    // 轮次之间释放锁，允许用户发起 TTS 模型下载。
                    for (index, group) in groups.iter().enumerate() {
                        if permanent_failure[index] || model_manager::models_ready_group(*group) {
                            continue;
                        }
                        let result = model_manager::wait_download_lock().and_then(|_lock| {
                            model_manager::ensure_models_group(&selfheal_app, Some(*group))
                        });
                        if let Err(error) = result {
                            permanent_failure[index] = !model_manager::download_error_retryable(&error);
                            crate::plog!("[model] 后台补齐 {group:?} 失败（第 {attempt}/{MAX_ATTEMPTS} 轮）: {error:#}");
                        }
                    }
                    if groups.iter().all(|g| model_manager::models_ready_group(*g)) {
                        let _ = selfheal_app.emit("models-ready", true);
                        return;
                    }
                    if groups.iter().enumerate().all(|(i, g)| {
                        permanent_failure[i] || model_manager::models_ready_group(*g)
                    }) {
                        break;
                    }
                }
                crate::plog!("[model] 后台补齐停止，部分模型未就绪；可手动重试或重启后继续");
            });

            // ------ 托盘菜单 ------
            setup_tray(app)?;

            // ------ 主窗口启动显示兜底 ------
            // 主窗口初始隐藏（visible:false），由前端就绪后 show，避免 Linux
            // WebKitGTK 首帧渲染前露出 GTK 黑底。若前端异常（脚本错误等）
            // 未能 show，5 秒后在此兜底显示，避免桌宠永远不可见。
            if !needs_onboarding {
                let main_win = app.get_webview_window("main");
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    if let Some(win) = main_win {
                        if let Ok(false) = win.is_visible() {
                            if win.show().is_ok() {
                                let app_handle = win.app_handle();
                                refresh_tray_menu(&app_handle);
                                switch_to_menu_bar_app(&app_handle);
                            }
                            crate::plog!("[Pang] 主窗口前端就绪超时，已兜底显示");
                        }
                    }
                });
            }

            // ------ 首次安装引导：隐藏桌宠并直达设置页 ------
            // 设置页内按「基础/唤醒词 → 唤醒模型下载 → Server 地址」分步引导，
            // 完成后由前端调用 finish_pet_onboarding 重新显示桌宠。
            if needs_onboarding {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
                if let Err(error) =
                    show_function_window(app.handle(), function_window::onboarding())
                {
                    crate::plog!("[Pang] 打开引导设置窗口失败: {error}");
                    // 引导窗口打不开时也要把桌宠放出来，避免用户看不到任何界面
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.show();
                    }
                }
            }

            // ------ macOS: 桌宠不参与“显示桌面”和 Space 切换 ------
            #[cfg(target_os = "macos")]
            {
                use objc2::msg_send;
                use objc2::runtime::AnyObject;

                if let Some(win) = app.get_webview_window("main") {
                    if let Ok(ns_window) = win.ns_window() {
                        let ns_obj: &AnyObject = unsafe { &*(ns_window as *const AnyObject) };
                        unsafe {
                            // NSPanel 默认在应用失焦时隐藏。
                            let _: () = msg_send![ns_obj, setHidesOnDeactivate: false];

                            // “点按墙纸以显示桌面”属于 Mission Control 行为，
                            // 仅关闭 hidesOnDeactivate 无法阻止窗口被移开。
                            // Stationary 让桌宠保持原位，FullScreenAuxiliary 允许其
                            // 出现在全屏 Space；同时清除互斥的默认行为。
                            const MANAGED: usize = 1 << 2;
                            const TRANSIENT: usize = 1 << 3;
                            const STATIONARY: usize = 1 << 4;
                            const FULL_SCREEN_PRIMARY: usize = 1 << 7;
                            const FULL_SCREEN_AUXILIARY: usize = 1 << 8;
                            const FULL_SCREEN_NONE: usize = 1 << 9;

                            let mut behavior: usize = msg_send![ns_obj, collectionBehavior];
                            behavior &=
                                !(MANAGED | TRANSIENT | FULL_SCREEN_PRIMARY | FULL_SCREEN_NONE);
                            behavior |= STATIONARY | FULL_SCREEN_AUXILIARY;
                            let _: () = msg_send![ns_obj, setCollectionBehavior: behavior];
                        }
                    }
                }
            }

            crate::plog!(
                "[Pang] 启动完成，语音模型就绪: {}",
                models_ready_flag.load(std::sync::atomic::Ordering::Relaxed)
            );
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

/// 采集后端的静音控制：macOS 用 cpal 流 play/pause；Linux 用 pw-record
/// 子进程重建（静音杀进程释放麦克风，取消静音重新拉起）。
enum MuteCtl {
    #[cfg(not(target_os = "linux"))]
    Cpal(cpal::Stream),
    #[cfg(target_os = "linux")]
    PwRecord {
        child: Option<std::process::Child>,
        tx: std::sync::mpsc::Sender<Vec<f32>>,
    },
}

impl MuteCtl {
    fn set_active(&mut self, active: bool) -> Result<()> {
        match self {
            #[cfg(not(target_os = "linux"))]
            MuteCtl::Cpal(s) => {
                if active {
                    s.play()?;
                } else {
                    s.pause()?;
                }
                Ok(())
            }
            #[cfg(target_os = "linux")]
            MuteCtl::PwRecord { child, tx } => {
                if let Some(mut c) = child.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                if active {
                    *child = Some(spawn_pw_record(tx.clone())?);
                }
                Ok(())
            }
        }
    }
}

/// Linux 采集源：cpal 的 ALSA 组合在本环境实测异常（F32 全零、I16 饥饿零，
/// 与 arecord/pw-record 同配置满速有数据矛盾），唤醒链路因此长期静音。
/// 改用 pipewire 原生 pw-record 子进程采集（s16le 单声道 48k），
/// sherpa 的 accept_waveform 自带重采样，不依赖采集速率。
#[cfg(target_os = "linux")]
fn spawn_pw_record(audio_tx: std::sync::mpsc::Sender<Vec<f32>>) -> Result<std::process::Child> {
    use std::io::Read;
    let mut child = std::process::Command::new("pw-record")
        .args(["--raw", "--format=s16", "--rate=48000", "--channels=1", "-"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| anyhow!("pw-record 启动失败（需安装 pipewire-utils）: {e}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("pw-record stdout 不可用"))?;
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut pending: Vec<f32> = Vec::with_capacity(4096);
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for chunk in buf[..n].chunks_exact(2) {
                        pending.push(i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0);
                    }
                    while pending.len() >= 1024 {
                        let out: Vec<f32> = pending.drain(..1024).collect();
                        if audio_tx.send(out).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    });
    Ok(child)
}

/// 打开采集源，返回 (样本接收端, 静音控制器, 采样率, 描述日志)。
fn open_capture_source() -> Result<(std::sync::mpsc::Receiver<Vec<f32>>, MuteCtl, u32, String)> {
    let (audio_tx, audio_rx) = std::sync::mpsc::channel::<Vec<f32>>();

    #[cfg(target_os = "linux")]
    {
        let child = spawn_pw_record(audio_tx.clone())?;
        let ctl = MuteCtl::PwRecord {
            child: Some(child),
            tx: audio_tx,
        };
        Ok((
            audio_rx,
            ctl,
            48000,
            "backend=pw-record, format=s16le, rate=48000, channels=1".to_string(),
        ))
    }

    #[cfg(not(target_os = "linux"))]
    {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| anyhow!("No input device available"))?;

        // 部分 ALSA 组合下 float32 采集返回全零，优先选 I16 格式；
        // 原生 F32 平台（macOS）找不到 I16 时回退默认配置，行为不变。
        let supported_config = device
            .default_input_config()
            .map_err(|e| anyhow!("Failed to get default input config: {}", e))?;
        let supported_config = device
            .supported_input_configs()
            .ok()
            .and_then(|mut cfgs| {
                cfgs.find(|c| c.sample_format() == SampleFormat::I16)
                    .map(|range| {
                        let default_rate = supported_config.sample_rate();
                        let rate = range
                            .min_sample_rate()
                            .max(default_rate)
                            .min(range.max_sample_rate());
                        range.with_sample_rate(rate)
                    })
            })
            .unwrap_or(supported_config);

        let channels = supported_config.channels();
        let sample_format = supported_config.sample_format();
        let config = supported_config.config();
        let sample_rate = supported_config.sample_rate().0;
        let device_name = device.name().unwrap_or_else(|_| "unknown".to_string());
        let desc = format!(
            "backend=cpal, device={device_name}, format={sample_format:?}, rate={sample_rate}, channels={channels}"
        );

        let stream = match sample_format {
            SampleFormat::F32 => device.build_input_stream::<f32, _, _>(
                &config,
                move |data, _| {
                    let mono = convert_to_mono_f32(data, channels, |&s| s);
                    let _ = audio_tx.send(mono);
                },
                |err| crate::plog!("Audio stream error: {}", err),
                None,
            )?,
            SampleFormat::I16 => device.build_input_stream::<i16, _, _>(
                &config,
                move |data, _| {
                    let mono = convert_to_mono_f32(data, channels, |&s| s as f32 / 32768.0);
                    let _ = audio_tx.send(mono);
                },
                |err| crate::plog!("Audio stream error: {}", err),
                None,
            )?,
            SampleFormat::U16 => device.build_input_stream::<u16, _, _>(
                &config,
                move |data, _| {
                    let mono =
                        convert_to_mono_f32(data, channels, |&s| (s as f32 - 32768.0) / 32768.0);
                    let _ = audio_tx.send(mono);
                },
                |err| crate::plog!("Audio stream error: {}", err),
                None,
            )?,
            _ => return Err(anyhow!("Unsupported sample format")),
        };

        stream.play()?;
        Ok((audio_rx, MuteCtl::Cpal(stream), sample_rate, desc))
    }
}

fn start_audio_capture(app: tauri::AppHandle, models_ready: Arc<AtomicBool>) -> Result<()> {
    let (audio_rx, mut mute_ctl, sample_rate, capture_desc) = open_capture_source()?;
    crate::plog!("[Pang] 麦克风采集已启动: {capture_desc}");

    let audio_service = app.state::<AudioInputService>();
    let stt_service = app.try_state::<LazyOnlineStt>();

    // 启动电平诊断：启动后前 3 秒每秒记录一次输入电平，证明音频确实到达处理环。
    // 之后仅在唤醒监听中发现持续零电平时告警（系统侧静音/路由到无源端口）。
    let diag_started = std::time::Instant::now();
    let mut diag_last_log = std::time::Instant::now();
    let mut zero_warn_last = std::time::Instant::now();

    // 处理音频分发
    let mut mic_active = true;
    loop {
        // 依据静音标识同步采集源：静音时停采（释放麦克风），取消静音时恢复
        let should_be_active = audio_service.mic_active();
        if should_be_active != mic_active {
            if let Err(e) = mute_ctl.set_active(should_be_active) {
                crate::plog!("[Pang] 切换采集状态失败: {e}");
            }
            mic_active = should_be_active;
        }

        match audio_rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(samples) => {
                if !mic_active {
                    // 静音期间麦克风已暂停，丢弃不应到达的残留数据
                    continue;
                }
                // 启动后前 3 秒：每秒记录一次输入电平（数据为零也能被看见）
                if diag_started.elapsed() < std::time::Duration::from_secs(3)
                    && diag_last_log.elapsed() >= std::time::Duration::from_secs(1)
                {
                    diag_last_log = std::time::Instant::now();
                    crate::plog!(
                        "[Pang] 采集电平诊断: rms={:.0}（启动后 {:.0}s）",
                        rms_of(&samples),
                        diag_started.elapsed().as_secs_f32()
                    );
                }
                // 模型未就绪时跳过所有语音处理
                if !models_ready.load(std::sync::atomic::Ordering::Relaxed) {
                    continue;
                }
                let current_state = audio_service.get_state();

                match current_state {
                    AudioState::Sleeping => {
                        // 唤醒监听中持续零电平说明系统侧采集异常（应用本身无报错）
                        if rms_of(&samples) == 0.0
                            && zero_warn_last.elapsed() >= std::time::Duration::from_secs(30)
                        {
                            zero_warn_last = std::time::Instant::now();
                            crate::plog!(
                                "[Pang] 警告: 唤醒监听中持续收到零电平音频，请检查系统麦克风输入设备与端口"
                            );
                        }
                        // 首次下载后服务会动态注册，不能缓存启动时的 None。
                        if let Some(ws) = app.try_state::<WakewordService>() {
                            if let Some(_keyword) = ws.process_audio(&samples, sample_rate) {
                                // 发现唤醒词，先重置 KWS 状态，然后切到 WakeDetected
                                ws.reset();
                                audio_service.set_state(AudioState::WakeDetected);

                                // 聊天配置：开启后唤醒自动弹出语音对话窗口
                                let auto_open = app
                                    .try_state::<pang_pet_home::PangPetHome>()
                                    .map(|home| home.chat_auto_open())
                                    .unwrap_or(true);
                                if auto_open {
                                    if let Err(error) =
                                        show_function_window(&app, function_window::pet_default())
                                    {
                                        crate::plog!("[Pang] 唤醒后自动打开聊天窗口失败: {error}");
                                    }
                                }

                                // 窗口显示/聚焦后再切到 Listening，确保：
                                // - 隐藏窗口：focus→resume 先解挂，audio-state-changed 后到不丢失
                                // - 可见窗口：已解挂，正常接收
                                audio_service.set_state(AudioState::Listening);
                            }
                        }
                    }
                    AudioState::Listening => {
                        // 后 TTS 静默保护期内丢弃音频，防止扬声器余音被误识别
                        if audio_service.in_post_tts_silence_guard() {
                            continue;
                        }
                        if let Some(stt) = &stt_service {
                            // 唤醒后直接进入 Listening 时也需懒加载 STT。
                            stt.ensure(&app);
                            stt.process_audio(&samples, sample_rate);
                        }
                    }
                    _ => {
                        // WakeDetected, Speaking, Processing, Cooldown 期间不处理音频
                    }
                }
            }
            // 超时正常：说明目前没有新增的音频数据（例如静音暂停了采集流），继续轮询等待
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            // 发送端已断开（采集流被销毁）：退出分发循环
            Err(_) => break,
        }
    }

    Ok(())
}

/// 采集诊断用：一段单声道采样的均方根电平（0 表示全程静音）。
fn rms_of(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    (sum / samples.len() as f32).sqrt()
}

fn convert_to_mono_f32<T, F>(data: &[T], channels: u16, to_f32: F) -> Vec<f32>
where
    F: Fn(&T) -> f32,
{
    if channels == 1 {
        return data.iter().map(to_f32).collect();
    }
    data.chunks(channels as usize)
        .map(|chunk| {
            let sum: f32 = chunk.iter().map(&to_f32).sum();
            sum / channels as f32
        })
        .collect()
}

/// 实验功能窗口的 state.json 开关键：注册表中 `beta: true` 的窗口
/// 在打开前校验对应开关，未开启时拒绝并通知主窗口提示用户。
fn beta_state_key(entry: &function_window::FunctionWindow) -> Option<String> {
    entry
        .beta
        .then(|| format!("beta_{}", entry.label.replace('-', "_")))
}

/// 所有功能窗口的创建入口；逻辑尺寸由 Tauri 按显示器 DPI 换算。
///
/// 标签、标题、Hash 路由与尺寸统一取自 [`function_window`] 注册表，
/// 注册表中不存在或在 `capabilities` 中缺权限的窗口会在打开时报错。
fn show_function_window(app: &tauri::AppHandle, label: &str) -> Result<()> {
    // 历史标签（如 wakeword-settings）由注册表解析为当前标签
    let entry =
        function_window::canonical(label).ok_or_else(|| anyhow!("未知功能窗口: {label}"))?;
    // 实验功能拦截：未在设置页开启时拒绝打开，并通知主窗口提示用户
    if let Some(beta_key) = beta_state_key(entry) {
        let home = app.state::<pang_pet_home::PangPetHome>();
        if !home.beta_feature(&beta_key) {
            let _ = app.emit_to(
                "main",
                "beta-feature-blocked",
                serde_json::json!({ "title": entry.title }),
            );
            return Err(anyhow!("实验功能未开启: {}", entry.title));
        }
    }
    let label = entry.label.as_str();
    let size = entry.size.as_ref().unwrap_or(function_window::size());
    let win = if let Some(win) = app.get_webview_window(label) {
        win
    } else {
        WebviewWindow::builder(
            app,
            label,
            tauri::WebviewUrl::App(format!("#{}", entry.hash).into()),
        )
        .title(format!("蓝胖子 · {}", entry.title))
        .inner_size(size.width, size.height)
        .min_inner_size(size.min_width, size.min_height)
        .decorations(false)
        .transparent(true)
        .resizable(true)
        .shadow(true)
        .always_on_top(false)
        // macOS 未聚焦窗口的第一次点击也交给语音页，避免关闭必须点两次。
        .accept_first_mouse(entry.close == function_window::CloseBehavior::StopRecording)
        .visible(false)
        .build()?
    };
    // 使用实际物理尺寸定位，避免高 DPI 下混用逻辑坐标造成越界。
    if let Some(main) = app.get_webview_window("main") {
        let pos = main.outer_position()?;
        let main_size = main.outer_size()?;
        let size = win.outer_size()?;
        if let Some(monitor) = main.current_monitor()? {
            let origin = monitor.position();
            let max_x = origin.x + (monitor.size().width as i32 - size.width as i32).max(0);
            let max_y = origin.y + (monitor.size().height as i32 - size.height as i32).max(0);
            let left = pos.x - size.width as i32 - 8;
            let x = if left >= origin.x {
                left
            } else {
                pos.x + main_size.width as i32 + 8
            };
            win.set_position(tauri::PhysicalPosition::new(
                x.clamp(origin.x, max_x),
                pos.y.clamp(origin.y, max_y),
            ))?;
        } else {
            win.center()?;
        }
    } else {
        win.center()?;
    }
    win.show()?;
    win.set_focus()?;
    // 复用的 WebView 不会重新挂载；定向通知当前窗口完成显示后的布局恢复。
    win.emit_to(label, "function-window-shown", ())?;
    Ok(())
}

#[tauri::command]
async fn open_function_window(app: tauri::AppHandle, label: String) -> Result<(), String> {
    show_function_window(&app, &label).map_err(|error| error.to_string())
}

// 辅助函数：设置托盘菜单
/// 构建托盘菜单；beta 功能未开启时从「更多」中隐藏对应入口，
/// 「更多」内全部隐藏时整个子菜单不创建。
///
/// 返回菜单本体与「点击穿透」「显示/隐藏宠物」菜单项实例（事件回调用于更新文本）。
fn build_tray_menu(
    app: &tauri::AppHandle,
) -> tauri::Result<(Menu<tauri::Wry>, MenuItem<tauri::Wry>, MenuItem<tauri::Wry>)> {
    let home = app.state::<pang_pet_home::PangPetHome>();
    // 功能窗口入口全部由注册表生成：新增页面只改 function-windows.json
    // tray 为 null 的窗口（如二维码）只允许程序打开，不进菜单。
    let root_items: Vec<MenuItem<tauri::Wry>> = function_window::tray_root()
        .filter_map(|entry| entry.tray.as_ref().map(|tray| (entry, tray)))
        .map(|(entry, tray)| {
            MenuItem::with_id(
                app,
                function_window::tray_id(entry),
                tray.text.as_str(),
                true,
                None::<&str>,
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    // 「更多」：group=more 的功能窗口；实验功能未开启时隐藏对应入口
    let more_items: Vec<MenuItem<tauri::Wry>> = function_window::tray_more()
        .filter_map(|entry| entry.tray.as_ref().map(|tray| (entry, tray)))
        .filter(|(entry, _)| {
            !entry.beta || home.beta_feature(&beta_state_key(entry).unwrap_or_default())
        })
        .map(|(entry, tray)| {
            MenuItem::with_id(
                app,
                function_window::tray_id(entry),
                tray.text.as_str(),
                true,
                None::<&str>,
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let clickthrough_item = MenuItem::with_id(app, "clickthrough", "点击穿透", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    // 显示/隐藏合并为一个切换菜单项，初始根据窗口可见性设置文本
    let main_visible = app
        .get_webview_window("main")
        .map(|w| w.is_visible().unwrap_or(true))
        .unwrap_or(true);
    let toggle_visible_item = MenuItem::with_id(
        app,
        "toggle-visible",
        if main_visible {
            "隐藏宠物"
        } else {
            "显示宠物"
        },
        true,
        None::<&str>,
    )?;
    let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;

    // 「更多」子菜单：仅当存在可见的实验功能入口时才创建
    let more_submenu: Option<Submenu<tauri::Wry>> = if !more_items.is_empty() {
        let more_refs: Vec<&dyn IsMenuItem<tauri::Wry>> = more_items
            .iter()
            .map(|item| item as &dyn IsMenuItem<tauri::Wry>)
            .collect();
        Some(Submenu::with_items(app, "更多", true, &more_refs)?)
    } else {
        None
    };

    let mut items: Vec<&dyn IsMenuItem<tauri::Wry>> = Vec::new();
    for item in &root_items {
        items.push(item);
    }
    if let Some(submenu) = &more_submenu {
        items.push(submenu);
    }
    items.push(&separator);
    items.push(&clickthrough_item);
    items.push(&toggle_visible_item);
    items.push(&quit_item);

    let menu = Menu::with_items(app, &items)?;
    Ok((menu, clickthrough_item, toggle_visible_item))
}

/// 托盘菜单中需要动态修改文本的菜单项。
///
/// 菜单被 [`refresh_tray_menu`] 重建后，`set_menu` 会替换整棵菜单，
/// 旧 `MenuItem` 实例会脱离菜单——若事件闭包仍持有旧实例，`set_text`
/// 的修改将不可见。因此把当前实例放入 Tauri managed state，
/// 重建成功后同步更新，闭包每次都从 state 取最新实例。
struct TrayMenuItems {
    clickthrough: std::sync::Mutex<Option<MenuItem<tauri::Wry>>>,
    toggle_visible: std::sync::Mutex<Option<MenuItem<tauri::Wry>>>,
}

/// 实验功能开关变化后重建托盘菜单（隐藏/显示「更多」内的入口）。
pub(crate) fn refresh_tray_menu(app: &tauri::AppHandle) {
    if let Some(tray) = app.tray_by_id("pang-pet-tray") {
        match build_tray_menu(app) {
            Ok((menu, clickthrough_item, toggle_visible_item)) => {
                if let Err(error) = tray.set_menu(Some(menu)) {
                    crate::plog!("[Pang] 刷新托盘菜单失败: {error}");
                } else {
                    // 同步动态文本菜单项引用，保证点击穿透/显隐切换的 set_text 仍作用于当前菜单
                    if let Ok(mut slot) = app.state::<TrayMenuItems>().clickthrough.lock() {
                        *slot = Some(clickthrough_item);
                    }
                    if let Ok(mut slot) = app.state::<TrayMenuItems>().toggle_visible.lock() {
                        *slot = Some(toggle_visible_item);
                    }
                }
            }
            Err(error) => crate::plog!("[Pang] 重建托盘菜单失败: {error}"),
        }
    }
}

fn setup_tray(app: &mut tauri::App) -> Result<()> {
    // 首次启动不立即隐藏 Dock 图标（ActivationPolicy::Accessory），
    // 改为保持 Regular 模式让用户能从程序坞感知应用已启动。
    // 切换逻辑收归 show_main_window（前端就绪后）与兜底定时器（超时后）。

    let (menu, clickthrough_item, toggle_visible_item) = build_tray_menu(app.handle())?;

    // 全局：是否已开启点击穿透
    let is_click_through = Arc::new(std::sync::Mutex::new(false));
    // 菜单项当前实例进入 managed state：菜单重建后由 refresh_tray_menu 更新
    app.manage(TrayMenuItems {
        clickthrough: std::sync::Mutex::new(Some(clickthrough_item.clone())),
        toggle_visible: std::sync::Mutex::new(Some(toggle_visible_item.clone())),
    });

    let _tray = TrayIconBuilder::with_id("pang-pet-tray")
        .tooltip("Pang Pet 蓝胖子桌宠")
        // 托盘用纯白透明底小脸；macOS 上按模板图渲染，系统会自动适配明暗菜单栏
        .icon(tauri::include_image!("icons/tray-icon-44.png"))
        .icon_as_template(true)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event({
            let is_ct = Arc::clone(&is_click_through);
            move |app, event| {
                // 功能窗口入口：id 形如 fn:<label>，标签由注册表反查
                let label = function_window::label_from_tray_id(event.id().as_ref());
                match label {
                    Some(label) => {
                        if let Err(error) = show_function_window(app, label) {
                            crate::plog!("[Pang] 打开窗口失败: {error}");
                        }
                    }
                    None => match event.id().as_ref() {
                        "clickthrough" => {
                            let mut ct = is_ct.lock().unwrap();
                            *ct = !*ct;
                            let ignore = *ct;
                            // 更新菜单项文本标识状态（取当前菜单中的实例，菜单重建后已由 state 同步）
                            let label = if ignore {
                                "点击穿透 (开)"
                            } else {
                                "点击穿透"
                            };
                            if let Ok(slot) = app.state::<TrayMenuItems>().clickthrough.lock() {
                                if let Some(item) = slot.as_ref() {
                                    let _ = item.set_text(label);
                                }
                            }
                            if let Some(win) = app.get_webview_window("main") {
                                let _ = win.set_ignore_cursor_events(ignore);
                            }
                        }
                        "toggle-visible" => {
                            if let Some(win) = app.get_webview_window("main") {
                                if let Ok(visible) = win.is_visible() {
                                    if visible {
                                        let _ = win.hide();
                                        if let Ok(slot) =
                                            app.state::<TrayMenuItems>().toggle_visible.lock()
                                        {
                                            if let Some(item) = slot.as_ref() {
                                                let _ = item.set_text("显示宠物");
                                            }
                                        }
                                    } else {
                                        let _ = win.show();
                                        let _ = win.set_always_on_top(true);
                                        if let Ok(slot) =
                                            app.state::<TrayMenuItems>().toggle_visible.lock()
                                        {
                                            if let Some(item) = slot.as_ref() {
                                                let _ = item.set_text("隐藏宠物");
                                            }
                                        }
                                        // 如果开启了点击穿透，恢复穿透状态
                                        if *is_ct.lock().unwrap() {
                                            let _ = win.set_ignore_cursor_events(true);
                                        }
                                    }
                                }
                            }
                        }
                        "quit" => {
                            app.exit(0);
                        }
                        _ => {}
                    },
                }
            }
        })
        .on_tray_icon_event({
            let is_ct = Arc::clone(&is_click_through);
            move |tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    let app = tray.app_handle();
                    if let Some(win) = app.get_webview_window("main") {
                        // 托盘左键只负责唤回桌宠，避免误触时把可见窗口隐藏。
                        let _ = win.show();
                        let _ = win.set_always_on_top(true);
                        if let Ok(slot) = app.state::<TrayMenuItems>().toggle_visible.lock() {
                            if let Some(item) = slot.as_ref() {
                                let _ = item.set_text("隐藏宠物");
                            }
                        }
                        if *is_ct.lock().unwrap() {
                            let _ = win.set_ignore_cursor_events(true);
                        }
                    }
                }
            }
        })
        .build(app)?;

    // 启动自检：托盘是否真的落到系统菜单栏。macOS 上第三方图标可能被用户/系统
    // 隐藏，日志能区分「没创建」与「创建了但看不见」。
    crate::plog!(
        "[Pang] 托盘已创建: {}",
        app.tray_by_id("pang-pet-tray").is_some()
    );

    // GNOME 等桌面不渲染 SNI 托盘图标：托盘对象创建成功也看不见，
    // 日志说明兜底入口与托盘恢复方法（前端同时会提示用户）。
    if !platform_compat::tray_supported() {
        crate::plog!(
            "[Pang] 当前桌面环境不显示系统托盘图标；桌宠右键菜单已提供退出/设置兜底，安装 gnome-shell-extension-appindicator 可恢复托盘"
        );
    }

    Ok(())
}

#[cfg(test)]
mod acp_prompt_tests {
    use super::{
        build_acp_task_prompt, fallback_acp_task_prompt, pang_pet_home::DEFAULT_ACP_TASK_PROMPT,
        prompt_template,
    };

    /// 母本模板必须语法合法，且渲染结果与内置拼接逐字一致
    ///
    /// 这是模板化的核心不变量：用户不碰文件时，行为与改造前的 `format!` 完全相同。
    /// 一旦有人改母本却没同步回落文案，这条测试就会红。
    #[test]
    fn builtin_template_matches_fallback_output() {
        for personalization in ["", "喜欢简短回答"] {
            let rendered = build_acp_task_prompt(
                DEFAULT_ACP_TASK_PROMPT,
                "蓝胖子",
                personalization,
                "帮我看看今天的日程",
            );
            let expected =
                fallback_acp_task_prompt("蓝胖子", personalization, "帮我看看今天的日程");
            assert_eq!(
                rendered, expected,
                "母本模板渲染结果应与内置拼接一致（personalization={personalization:?}）"
            );
        }
    }

    /// 模板里出现的占位符必须都受渲染器支持，不能有拼错的变量名
    #[test]
    fn builtin_template_only_uses_supported_syntax() {
        let vars = prompt_template::vars_from(&[
            ("pet_name", "蓝胖子"),
            ("personalization", ""),
            ("task", "任务"),
            ("unknown_var", "x"),
        ]);
        let rendered = prompt_template::render(DEFAULT_ACP_TASK_PROMPT, &vars);
        assert!(
            !rendered.contains("{{"),
            "渲染后仍残留未识别的占位符: {rendered}"
        );
    }

    #[test]
    fn custom_personalization_reaches_the_prompt() {
        let out = build_acp_task_prompt(
            DEFAULT_ACP_TASK_PROMPT,
            "小胖",
            "回答时多用短句",
            "今天天气如何",
        );
        assert!(out.contains("你的名字是：小胖"), "宠物名应注入");
        assert!(out.contains("回答时多用短句"), "个性化文本应注入");
        assert!(out.contains("今天天气如何"), "任务应注入");
    }

    #[test]
    fn broken_template_falls_back_without_losing_the_task() {
        // 语法坏掉的几种典型：if 块没闭合、变量名不是标识符（正文里的 JSON 误入）
        for broken in [
            "开头\n{{#if personalization}}{{ personalization }}\n{{ task }}",
            "开头\n{{ {\"a\":1} }}\n{{ task }}",
            "开头\n{{/if}}\n{{ task }}",
        ] {
            let out = build_acp_task_prompt(broken, "蓝胖子", "", "重要任务");
            assert_eq!(
                out,
                fallback_acp_task_prompt("蓝胖子", "", "重要任务"),
                "坏模板应回落到内置拼接: {broken:?}"
            );
            assert!(out.contains("重要任务"), "回落也不能丢任务");
        }
    }

    /// 用户把 {{ task }} 整段删掉时不能把空提示词发给 Agent
    #[test]
    fn template_dropping_task_falls_back() {
        let out = build_acp_task_prompt("你叫 {{ pet_name }}。", "蓝胖子", "", "跑腿任务");
        assert_eq!(out, fallback_acp_task_prompt("蓝胖子", "", "跑腿任务"));
    }

    /// 任务正文含 JSON / 代码时不能被模板语法误伤
    #[test]
    fn task_with_braces_and_markup_survives() {
        let task = r#"改这个函数：fn main() { let m = {"a": 1}; println!("{}", m); }"#;
        let out = build_acp_task_prompt(DEFAULT_ACP_TASK_PROMPT, "蓝胖子", "", task);
        assert!(out.contains(task), "任务正文应原样送达");
    }
}
