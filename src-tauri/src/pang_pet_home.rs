//! Pang 桌宠本地数据目录管理
//!
//! 独立于服务端 `~/.pang/`，桌面端使用 `~/.pang-pet/`：
//! ```text
//! ~/.pang-pet/            (Windows: %USERPROFILE%\.pang-pet\)
//!   auth.json           ← API Token（Tauri 本地持久化）
//!   config.json         ← 从 Server 拉取的配置缓存
//!   state.json          ← 缩放/翻转/漫游/宠物名称等用户偏好（首次安装自动生成）
//!   prompts/            ← 提示词模板（可编辑，改完即时生效）
//!     acp_task.md       ← 发给 Agent 的任务提示词（见 prompt_template）
//!   sherpa-models/      ← Sherpa-ONNX 离线语音模型（release 构建自动下载到这，见 model_manager）
//!   logs/               ← 运行日志 pet-YYYY-MM-DD.log（按日归档，保留 10 天，见 logging）
//!   pets/
//!     builtin/          ← 内置默认皮肤（跟随安装包）
//!       default/
//!         pet.json      ← 皮肤元数据
//!         sprites.webp  ← 精灵表（未来支持）
//!     downloaded/       ← 从 Server 下载的皮肤缓存
//!     custom/           ← 用户手动放入的自定义皮肤
//! ```
//!
//! 旧版 release 曾把模型放在 Tauri app_data_dir
//! （macOS：`~/Library/Application Support/com.bytedance.pang-pet/sherpa-models/`），
//! 首次启动新版时由 `model_manager::migrate_legacy_models_dir` 一次性搬入本目录。

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use tauri::Emitter;
use tauri::Manager;

/// 默认皮肤元数据（CSS 绘制，非精灵表）
const DEFAULT_PET_JSON: &str = r#"{
  "id": "default",
  "name": "蓝胖子",
  "version": "1.0.0",
  "type": "css",
  "author": "Pang",
  "description": "默认 CSS 绘制的蓝色桌宠",
  "animations": {
    "idle":     { "type": "css", "class": "idle" },
    "happy":    { "type": "css", "class": "happy" },
    "sleepy":   { "type": "css", "class": "sleepy" },
    "waving":   { "type": "css", "class": "wave" },
    "thinking": { "type": "css", "class": "idle" },
    "listening":{ "type": "css", "class": "idle" },
    "speaking": { "type": "css", "class": "happy" },
    "success":  { "type": "css", "class": "happy" },
    "error":    { "type": "css", "class": "idle" }
  }
}"#;

/// 默认宠物名称
pub const DEFAULT_PET_NAME: &str = "蓝胖子";

/// 当前毫秒时间戳（Unix 纪元起），供桌宠配置云端同步做字段级比较。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// ACP 任务提示词母本（`include_str!` 打进二进制，安装包内即有）
///
/// 运行时真正读的是 `~/.pang-pet/prompts/acp_task.md`：不存在时首次自动写入本母本，
/// 之后用户可直接编辑该文件调整话术，改完立即生效（无需重启、无需发版）。
/// 文件损坏或语法非法时回落到内置拼接逻辑（见 lib.rs::build_acp_task_prompt）。
pub const DEFAULT_ACP_TASK_PROMPT: &str = include_str!("../prompts/acp_task.md");

/// ACP 任务提示词模板文件名（放在 ~/.pang-pet/prompts/ 下）
const ACP_TASK_PROMPT_FILE: &str = "acp_task.md";

/// 首次安装时生成的默认 state.json
///
/// 字段分别被以下模块读取：
/// - `active_skin`：SkinManager::load_active_skin() 启动恢复皮肤用
/// - `motion_enabled`：PetMotionEngine::load_enabled() 漫游开关，默认关闭
/// - `pet_name`：宠物名称，设置页与安装引导共用，拼接进 ACP 任务提示词的身份前缀
/// - `personalization`：个性化文本，拼接进 ACP 任务提示词作为用户偏好
/// - `chat_auto_open`：语音唤醒后自动弹出聊天窗口，默认开启
/// - `chat_show_tool_trace`：聊天页显示 ACP 工具调用轨迹，默认开启
/// - `beta_barrier_break` / `beta_lan_transfer`：实验功能开关，默认关闭
/// - `onboarded`：安装引导是否完成；默认 false，首次启动会隐藏桌宠并弹出设置窗口。
///   老版本生成的 state.json 没有这些字段，按默认值/「已完成」处理，不给存量用户补引导。
const DEFAULT_STATE_JSON: &str = r#"{
  "active_skin": "default",
  "motion_enabled": false,
  "pet_name": "蓝胖子",
  "personalization": "",
  "chat_auto_open": true,
  "onboarded": false
}"#;

/// 支持的 TTS 引擎名集合，与 tts::TtsEngine 保持一致。
/// 用于 state.json 中 `tts_engine` 字段的读回与写入校验。
const ALL_TTS_ENGINES: &[&str] = &["matcha", "melo", "piper"];

/// ~/.pang-pet/ 目录管理器
pub struct PangPetHome {
    /// 根目录：~/.pang-pet/
    root: PathBuf,
}

#[derive(Debug, Serialize, Clone)]
pub struct PangPetDirs {
    pub root: String,
    pub auth_file: String,
    pub config_file: String,
    pub state_file: String,
    pub sherpa_models: String,
    pub logs_dir: String,
    pub pets_builtin: String,
    pub pets_downloaded: String,
    pub pets_custom: String,
    pub default_pet_dir: String,
}

impl PangPetHome {
    /// 创建 PangPetHome 实例并确保目录树存在
    pub fn init() -> Self {
        let root = Self::resolve_root();
        let home = Self { root };
        home.ensure_dirs();
        home.ensure_default_pet();
        home.ensure_default_state();
        home.ensure_default_prompt();
        home
    }

    /// 解析 `~/.pang-pet/` 路径
    ///
    /// 具体规则由 [`crate::platform_compat::pang_pet_home_dir`] 统一处理：
    ///
    /// - macOS / Linux：`$HOME/.pang-pet/`
    /// - Windows：`%USERPROFILE%\.pang-pet\`（USERPROFILE 优先于 HOME，
    ///   与服务端 Python `expanduser` 行为对齐）
    /// - 调试/测试：`PANG_PET_HOME` 环境变量可直接指定根目录
    /// - 极端兜底：系统临时目录下的 `.pang-pet`（不用相对路径，
    ///   避免无 HOME 时数据写进进程 CWD）
    pub fn resolve_root() -> PathBuf {
        crate::platform_compat::pang_pet_home_dir()
    }

    /// 创建完整目录树
    fn ensure_dirs(&self) {
        let dirs = [
            &self.root,
            &self.sherpa_models_dir(),
            &self.logs_dir(),
            &self.prompts_dir(),
            &self.work_dir(),
            &self.pets_dir(),
            &self.pets_dir().join("builtin"),
            &self.pets_dir().join("builtin").join("default"),
            &self.pets_dir().join("downloaded"),
            &self.pets_dir().join("custom"),
        ];

        for dir in &dirs {
            if let Err(e) = fs::create_dir_all(dir) {
                crate::plog!("[pang-pet] 创建目录失败 {}: {}", dir.display(), e);
            }
        }
    }

    /// 确保默认皮肤 pet.json 存在
    fn ensure_default_pet(&self) {
        let default_dir = self.pets_dir().join("builtin").join("default");
        let pet_json = default_dir.join("pet.json");

        // 只在文件不存在时写入，避免覆盖用户修改
        if !pet_json.exists() {
            if let Err(e) = fs::write(&pet_json, DEFAULT_PET_JSON) {
                crate::plog!("[pang-pet] 写入默认 pet.json 失败: {}", e);
            }
        }
    }

    /// 确保根目录 state.json 存在（首次安装自动生成）
    fn ensure_default_state(&self) {
        let state_file = self.root.join("state.json");

        // 只在文件不存在时写入；已有 state.json（含用户皮肤/漫游偏好）绝不覆盖
        if !state_file.exists() {
            if let Err(e) = fs::write(&state_file, DEFAULT_STATE_JSON) {
                crate::plog!("[pang-pet] 写入默认 state.json 失败: {}", e);
            }
        }
    }

    /// 根目录
    pub fn root(&self) -> &PathBuf {
        &self.root
    }

    /// pets/ 目录
    pub fn pets_dir(&self) -> PathBuf {
        self.root.join("pets")
    }

    /// sherpa-models/ 目录（离线语音模型，见 model_manager）
    pub fn sherpa_models_dir(&self) -> PathBuf {
        self.root.join("sherpa-models")
    }

    /// logs/ 目录（运行日志，见 logging）
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// prompts/ 目录（可编辑的提示词模板，见 prompt_template）
    pub fn prompts_dir(&self) -> PathBuf {
        self.root.join("prompts")
    }

    /// work/ 目录 — ACP Agent 的临时读写工作区。
    /// 与 prompts/、config 等严格隔离，Agent 在此目录下创建/修改文件，
    /// 不会污染配置与提示词目录。
    pub fn work_dir(&self) -> PathBuf {
        self.root.join("work")
    }

    /// 确保 ~/.pang-pet/prompts/acp_task.md 存在
    ///
    /// 只在文件不存在时写入母本，已有内容绝不覆盖——用户改过的提示词是他的资产。
    fn ensure_default_prompt(&self) {
        let prompt_file = self.prompts_dir().join(ACP_TASK_PROMPT_FILE);
        if prompt_file.exists() {
            return;
        }
        if let Err(e) = fs::write(&prompt_file, DEFAULT_ACP_TASK_PROMPT) {
            crate::plog!("[pang-pet] 写入默认 acp_task.md 失败: {}", e);
        }
    }

    /// 读取 ACP 任务提示词模板；文件缺失时回落到内置母本。
    ///
    /// 注意这里返回的是**模板原文**，不做渲染：渲染在 lib.rs 侧做，
    /// 渲染失败才能干净地回落到内置拼接逻辑。
    pub fn acp_task_prompt(&self) -> String {
        let prompt_file = self.prompts_dir().join(ACP_TASK_PROMPT_FILE);
        match fs::read_to_string(&prompt_file) {
            Ok(text) if !text.trim().is_empty() => text,
            Ok(_) => {
                crate::plog!("[pang-pet] acp_task.md 为空，使用内置母本");
                DEFAULT_ACP_TASK_PROMPT.to_string()
            }
            Err(_) => DEFAULT_ACP_TASK_PROMPT.to_string(),
        }
    }

    /// 读取 state.json；文件缺失或不是 JSON 时按空对象处理。
    fn read_state(&self) -> serde_json::Value {
        fs::read_to_string(self.root.join("state.json"))
            .ok()
            .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
            .unwrap_or_else(|| serde_json::json!({}))
    }

    /// 只改一个字段并整体写回，避免覆盖皮肤/漫游等其他偏好。
    fn patch_state(&self, key: &str, value: serde_json::Value) -> Result<(), String> {
        let mut state = self.read_state();
        state[key] = value;
        let content = serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?;
        let state_file = self.root.join("state.json");
        let directory = state_file
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut temporary =
            tempfile::NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut temporary, &content).map_err(|e| e.to_string())?;
        temporary
            .persist(&state_file)
            .map_err(|e| e.error.to_string())?;
        Ok(())
    }

    /// 安装引导是否完成。
    ///
    /// 仅当 state.json 明确写了 `onboarded: false` 才算未完成，
    /// 存量用户（无该字段）一律视为已完成，不会被补一次引导。
    pub fn is_onboarded(&self) -> bool {
        match self.read_state().get("onboarded") {
            Some(value) => value.as_bool().unwrap_or(true),
            None => true,
        }
    }

    /// 标记安装引导完成并写回 state.json。
    pub fn mark_onboarded(&self) -> Result<(), String> {
        self.patch_state("onboarded", serde_json::json!(true))
    }

    /// 宠物名称；未设置或为空时回退默认名（老版本 state.json 没有该字段）。
    pub fn pet_name(&self) -> String {
        self.read_state()
            .get("pet_name")
            .and_then(|value| value.as_str())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_PET_NAME.to_string())
    }

    /// 局域网广播名称：读取设置中的宠物名；未设置（为空/字段缺失）时使用 “Pang Pet”。
    ///
    /// 区别于 `pet_name()`（为空时回退中文默认名“蓝胖子”），局域网广播希望
    /// 在用户未命名时展示更中性的英文默认名，方便其他设备识别。
    pub fn lan_alias(&self) -> String {
        self.read_state()
            .get("pet_name")
            .and_then(|value| value.as_str())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "Pang Pet".to_string())
    }

    /// 局域网传输配置读取（state.json 持久化，key 前缀 `lan_`）。
    pub fn lan_setting(&self, key: &str) -> Option<serde_json::Value> {
        self.read_state().get(key).cloned()
    }

    /// 局域网传输配置写入（state.json 原子写回，复用 patch_state）。
    pub fn set_lan_setting(&self, key: &str, value: serde_json::Value) -> Result<(), String> {
        self.patch_state(key, value)
    }

    /// 校验并写入宠物名称（去首尾空格后 1～12 个字）。
    /// 本地修改入口：同时打上「当前毫秒时间戳」，供云端同步比较。
    pub fn set_pet_name(&self, name: &str) -> Result<(), String> {
        let trimmed = Self::validate_pet_name(name)?;
        self.patch_state("pet_name", serde_json::json!(trimmed))?;
        self.patch_state("pet_name_updated_at", serde_json::json!(now_ms()))
    }

    /// 云端同步入口：把合并结果里的名称连同其时间戳一起写入，
    /// 保证双方按同一份配置收敛（时间戳不能被「现在」覆盖）。
    pub fn apply_pet_name(&self, name: &str, updated_at: u64) -> Result<(), String> {
        let trimmed = Self::validate_pet_name(name)?;
        self.patch_state("pet_name", serde_json::json!(trimmed))?;
        self.patch_state("pet_name_updated_at", serde_json::json!(updated_at))
    }

    fn validate_pet_name(name: &str) -> Result<String, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("宠物名称不能为空".to_string());
        }
        if trimmed.chars().count() > 12 {
            return Err("宠物名称最多 12 个字".to_string());
        }
        Ok(trimmed.to_string())
    }

    /// 宠物名称的最后修改时间（毫秒；0 = 从未显式设置）。
    pub fn pet_name_updated_at(&self) -> u64 {
        self.read_state()
            .get("pet_name_updated_at")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    }

    /// 当前选中的皮肤 ID（state.json 持久化；缺失时回退 default）。
    pub fn active_skin_id(&self) -> String {
        self.read_state()
            .get("active_skin")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("default")
            .to_string()
    }

    /// 皮肤偏好的最后修改时间（毫秒；0 = 从未显式设置）。
    pub fn active_skin_updated_at(&self) -> u64 {
        self.read_state()
            .get("active_skin_updated_at")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    }

    /// 默认开启；已有明确的 false 保留用户选择，缺失字段才使用默认值。
    pub fn chat_auto_open(&self) -> bool {
        self.read_state()
            .get("chat_auto_open")
            .and_then(|value| value.as_bool())
            .unwrap_or(true)
    }

    /// 个性化文本（多行）；未设置时返回空字符串。
    pub fn personalization(&self) -> String {
        self.read_state()
            .get("personalization")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string()
    }

    /// 保存个性化文本（去首尾空白后最长 500 字，允许存空串表示清除）。
    /// 本地修改入口：同时打上「当前毫秒时间戳」，供云端同步比较。
    pub fn set_personalization(&self, text: &str) -> Result<(), String> {
        let trimmed = Self::validate_personalization(text)?;
        self.patch_state("personalization", serde_json::json!(trimmed))?;
        self.patch_state("personalization_updated_at", serde_json::json!(now_ms()))
    }

    /// 云端同步入口：把合并结果里的个性化文本连同其时间戳一起写入。
    pub fn apply_personalization(&self, text: &str, updated_at: u64) -> Result<(), String> {
        let trimmed = Self::validate_personalization(text)?;
        self.patch_state("personalization", serde_json::json!(trimmed))?;
        self.patch_state("personalization_updated_at", serde_json::json!(updated_at))
    }

    fn validate_personalization(text: &str) -> Result<String, String> {
        let trimmed = text.trim();
        if trimmed.chars().count() > 500 {
            return Err("个性化文本最多 500 字".to_string());
        }
        Ok(trimmed.to_string())
    }

    /// 个性化文本的最后修改时间（毫秒；0 = 从未显式设置）。
    pub fn personalization_updated_at(&self) -> u64 {
        self.read_state()
            .get("personalization_updated_at")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    }

    /// 写入聊天自动弹窗开关。
    pub fn set_chat_auto_open(&self, on: bool) -> Result<(), String> {
        self.patch_state("chat_auto_open", serde_json::json!(on))
    }

    /// 持久化的 TTS 引擎（"kokoro"/"matcha"/"aishell3"/"melo"）；
    /// 老版本 state.json 无该字段或非法时回退 `default`。
    pub fn tts_engine(&self, default: &str) -> String {
        self.read_state()
            .get("tts_engine")
            .and_then(|value| value.as_str())
            .filter(|value| ALL_TTS_ENGINES.contains(value))
            .unwrap_or(default)
            .to_string()
    }

    /// 校验并持久化 TTS 引擎；仅接受支持的引擎名。
    pub fn set_tts_engine_state(&self, engine: &str) -> Result<(), String> {
        if ALL_TTS_ENGINES.contains(&engine) {
            self.patch_state("tts_engine", serde_json::json!(engine))
        } else {
            Err(format!("不支持的 TTS 引擎: {engine}"))
        }
    }

    /// TTS 功能是否已由用户启用（默认关）。
    pub fn tts_enabled(&self) -> bool {
        self.read_state()
            .get("tts_enabled")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    }

    /// 持久化 TTS 开关状态。
    pub fn set_tts_enabled(&self, enabled: bool) -> Result<(), String> {
        self.patch_state("tts_enabled", serde_json::json!(enabled))
    }

    /// 返回所有目录路径（供前端使用）
    pub fn dirs(&self) -> PangPetDirs {
        let root_s = self.root.to_string_lossy().to_string();
        PangPetDirs {
            auth_file: format!("{}/auth.json", root_s),
            config_file: format!("{}/config.json", root_s),
            state_file: format!("{}/state.json", root_s),
            sherpa_models: self.sherpa_models_dir().to_string_lossy().to_string(),
            logs_dir: self.logs_dir().to_string_lossy().to_string(),
            pets_builtin: format!("{}/pets/builtin", root_s),
            pets_downloaded: format!("{}/pets/downloaded", root_s),
            pets_custom: format!("{}/pets/custom", root_s),
            default_pet_dir: format!("{}/pets/builtin/default", root_s),
            root: root_s,
        }
    }
}

// ============================================================================
// Tauri 暴露给前端的命令
// ============================================================================

#[tauri::command]
pub fn get_pang_pet_home(home: tauri::State<PangPetHome>) -> PangPetDirs {
    home.dirs()
}

/// 安装引导是否完成；前端据此决定是否展示分步引导流程。
#[tauri::command]
pub fn is_pet_onboarded(home: tauri::State<PangPetHome>) -> bool {
    home.is_onboarded()
}

/// 读取宠物名称（常规设置与首次安装引导共用）。
#[tauri::command]
pub fn get_pet_name(home: tauri::State<PangPetHome>) -> String {
    home.pet_name()
}

/// 写入宠物名称，广播 `pet-name-changed` 后返回去空格后的生效名称。
/// 聊天窗口等展示方监听该事件即时同步，不依赖窗口聚焦重新拉取。
#[tauri::command]
pub fn set_pet_name(
    app: tauri::AppHandle,
    home: tauri::State<PangPetHome>,
    name: String,
) -> Result<String, String> {
    home.set_pet_name(&name)?;
    let saved = home.pet_name();
    let _ = app.emit("pet-name-changed", saved.clone());
    Ok(saved)
}

/// 聊天配置（供设置页「聊天」分区读写）。
#[derive(Serialize, Clone)]
pub struct ChatConfig {
    pub auto_open: bool,
    /// 聊天页是否显示 ACP 工具调用轨迹；默认开启。
    pub show_tool_trace: bool,
}

#[tauri::command]
pub fn get_chat_config(home: tauri::State<PangPetHome>) -> ChatConfig {
    ChatConfig {
        auto_open: home.chat_auto_open(),
        show_tool_trace: home.chat_show_tool_trace(),
    }
}

#[tauri::command]
pub fn set_chat_config(
    home: tauri::State<PangPetHome>,
    app: tauri::AppHandle,
    auto_open: Option<bool>,
    show_tool_trace: Option<bool>,
) -> Result<ChatConfig, String> {
    if let Some(value) = auto_open {
        home.set_chat_auto_open(value)?;
    }
    if let Some(value) = show_tool_trace {
        home.set_chat_show_tool_trace(value)?;
    }
    let config = ChatConfig {
        auto_open: home.chat_auto_open(),
        show_tool_trace: home.chat_show_tool_trace(),
    };
    let _ = app.emit("chat-config-changed", &config);
    Ok(config)
}

/// 实验功能开关集合（供设置页「Beta」分区读写）。
///
/// 未开启的功能窗口在打开入口会被拒绝，需先在设置中开启。
/// 序列化保持 snake_case，与前端 `rpc.ts` 的 `BetaFeatures` 字段一致。
#[derive(Serialize, Clone)]
pub struct BetaFeatures {
    /// 折跃门：通过屏幕（二维码/色块/音频）传文件。
    pub barrier_break: bool,
    /// 传送门：局域网文件互传（需先连接 Pang Server）。
    pub lan_transfer: bool,
}

impl PangPetHome {
    /// 实验功能开关；未写入 state.json 的字段一律视为关闭。
    pub fn beta_feature(&self, key: &str) -> bool {
        self.read_state()
            .get(key)
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    }

    /// 写入实验功能开关。
    pub fn set_beta_feature(&self, key: &str, on: bool) -> Result<(), String> {
        self.patch_state(key, serde_json::json!(on))
    }

    /// 聊天页工具调用轨迹默认开启；已有明确的 false 保留用户选择。
    pub fn chat_show_tool_trace(&self) -> bool {
        self.read_state()
            .get("chat_show_tool_trace")
            .and_then(|value| value.as_bool())
            .unwrap_or(true)
    }

    /// 写入聊天页工具调用轨迹开关。
    pub fn set_chat_show_tool_trace(&self, on: bool) -> Result<(), String> {
        self.patch_state("chat_show_tool_trace", serde_json::json!(on))
    }

    /// 已读的版本更新亮点 ID 列表（state.json 持久化）。
    ///
    /// 与前端 `featureReminders.ts` 的 `SEEN_REMINDERS_KEY` 对应。
    /// 当 localStorage 不可用时（Tauri WebView 数据被清理等），
    /// 此文件级持久化作为兜底，确保每条亮点只提示一次。
    pub fn seen_feature_reminders(&self) -> Vec<String> {
        self.read_state()
            .get("seen_feature_reminders")
            .and_then(|value| value.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 记录一条版本更新亮点为已读（幂等，不重复写入）。
    ///
    /// 写入 state.json 的 `seen_feature_reminders` 数组；
    /// 最多保留最近 50 条，超出时丢弃最旧的。
    pub fn mark_feature_reminder_seen(&self, id: &str) -> Result<(), String> {
        let mut seen = self.seen_feature_reminders();
        if seen.iter().any(|s| s == id) {
            return Ok(()); // 幂等：已存在则不重复写入
        }
        seen.push(id.to_string());
        const MAX_SEEN: usize = 50;
        if seen.len() > MAX_SEEN {
            seen = seen.split_off(seen.len() - MAX_SEEN);
        }
        self.patch_state("seen_feature_reminders", serde_json::json!(seen))
    }
}

#[tauri::command]
pub fn get_beta_features(home: tauri::State<PangPetHome>) -> BetaFeatures {
    BetaFeatures {
        barrier_break: home.beta_feature("beta_barrier_break"),
        lan_transfer: home.beta_feature("beta_lan_transfer"),
    }
}

/// 开启/关闭实验功能；feature 取 `barrier_break` / `lan_transfer`。
/// 变更后同步重建托盘菜单（隐藏/显示「更多」内入口）。
#[tauri::command]
pub fn set_beta_feature(
    home: tauri::State<PangPetHome>,
    app: tauri::AppHandle,
    feature: String,
    enabled: bool,
) -> Result<BetaFeatures, String> {
    match feature.as_str() {
        "barrier_break" => home.set_beta_feature("beta_barrier_break", enabled)?,
        "lan_transfer" => home.set_beta_feature("beta_lan_transfer", enabled)?,
        _ => return Err(format!("未知实验功能: {feature}")),
    }
    crate::refresh_tray_menu(&app);
    Ok(BetaFeatures {
        barrier_break: home.beta_feature("beta_barrier_break"),
        lan_transfer: home.beta_feature("beta_lan_transfer"),
    })
}

/// 个性化文本（供设置页「基础」分区读写）。
#[tauri::command]
pub fn get_personalization(home: tauri::State<PangPetHome>) -> String {
    home.personalization()
}

/// 保存个性化文本，返回去首尾空白后的生效内容。
#[tauri::command]
pub fn set_personalization(
    home: tauri::State<PangPetHome>,
    text: String,
) -> Result<String, String> {
    home.set_personalization(&text)?;
    Ok(home.personalization())
}

/// 完成安装引导：写入标记并重新显示桌宠主窗口。
#[tauri::command]
pub fn finish_pet_onboarding(
    home: tauri::State<PangPetHome>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    home.mark_onboarded()?;
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.set_always_on_top(true);
    }
    crate::refresh_tray_menu(&app);
    crate::switch_to_menu_bar_app(&app);
    Ok(())
}

// ============================================================================
// 桌宠配置云端同步（get_pet_config / apply_pet_config）
// ============================================================================
//
// 与 Server 的 /api/v1/pet/config 对应：皮肤、名称、唤醒词、个性化四类字段，
// 每字段独立带「毫秒时间戳」，谁新谁赢。桌宠启动/连接时拉取合并，
// 本地修改后推送合并；时间戳由合并结果决定，避免「覆盖对方更新」。
// 数据形状与 server/pet_config.py 保持一致（schema_version + fields）。

/// 配置字段：value + updated_at（毫秒）。
#[derive(Clone, Serialize, Deserialize)]
pub struct PetConfigField<T> {
    pub value: T,
    pub updated_at: u64,
}

/// 桌宠本地配置四字段视图（与 Server 端 schema 一致）。
#[derive(Clone, Serialize)]
pub struct PetConfigFields {
    pub pet_name: PetConfigField<String>,
    pub wakeword: PetConfigField<crate::wakeword_settings::WakewordConfig>,
    pub active_skin: PetConfigField<String>,
    pub personalization: PetConfigField<String>,
}

/// 整份桌宠配置（本地视图）。
#[derive(Clone, Serialize)]
pub struct PetConfig {
    pub schema_version: u32,
    /// 整份配置最后修改时间 = 各字段时间戳最大值。
    pub updated_at: u64,
    pub fields: PetConfigFields,
}

/// 读取本地桌宠配置（含每字段时间戳），供同步引擎与 Server 比较合并。
fn read_pet_config(
    home: &PangPetHome,
    settings: &crate::wakeword_settings::WakewordSettings,
) -> PetConfig {
    let wakeword = settings.load().unwrap_or_default();
    let fields = PetConfigFields {
        pet_name: PetConfigField {
            value: home.pet_name(),
            updated_at: home.pet_name_updated_at(),
        },
        wakeword: PetConfigField {
            value: wakeword.clone(),
            updated_at: wakeword.updated_at,
        },
        active_skin: PetConfigField {
            value: home.active_skin_id(),
            updated_at: home.active_skin_updated_at(),
        },
        personalization: PetConfigField {
            value: home.personalization(),
            updated_at: home.personalization_updated_at(),
        },
    };
    let updated_at = [
        fields.pet_name.updated_at,
        fields.wakeword.updated_at,
        fields.active_skin.updated_at,
        fields.personalization.updated_at,
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    PetConfig {
        schema_version: 1,
        updated_at,
        fields,
    }
}

#[tauri::command]
pub fn get_pet_config(
    home: tauri::State<PangPetHome>,
    settings: tauri::State<crate::wakeword_settings::WakewordSettings>,
) -> PetConfig {
    read_pet_config(&home, &settings)
}

/// 单字段被跳过的原因（例如皮肤未安装、唤醒词校验失败）。
#[derive(Clone, Serialize)]
pub struct PetApplySkipped {
    pub field: String,
    pub reason: String,
}

/// apply_pet_config 的结果：已应用字段、被跳过字段、应用后的本地配置。
#[derive(Clone, Serialize)]
pub struct PetApplyResult {
    pub applied: Vec<String>,
    pub skipped: Vec<PetApplySkipped>,
    pub config: PetConfig,
}

/// 把云端合并结果落盘到本地（只处理传入的字段）。
///
/// - pet_name / personalization：校验后连同时间戳写入 state.json；
/// - active_skin：仅当皮肤已安装到本机时生效（否则跳过，等皮肤就绪后再应用）；
/// - wakeword：复用唤醒词提交流程（校验拼音/词表、替换运行中的识别器）。
///
/// 各字段的时间戳一律取合并结果里的值，不能被打成「现在」——
/// 否则会把 Server 端更新的时间戳冲掉，破坏谁新谁赢的收敛性。
#[tauri::command]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri command parameters are the stable frontend IPC contract"
)]
pub fn apply_pet_config(
    app: tauri::AppHandle,
    home: tauri::State<PangPetHome>,
    settings: tauri::State<crate::wakeword_settings::WakewordSettings>,
    manager: tauri::State<crate::skin_manager::SkinManager>,
    pet_name: Option<PetConfigField<String>>,
    wakeword: Option<PetConfigField<crate::wakeword_settings::WakewordConfig>>,
    active_skin: Option<PetConfigField<String>>,
    personalization: Option<PetConfigField<String>>,
) -> Result<PetApplyResult, String> {
    let mut applied: Vec<String> = Vec::new();
    let mut skipped: Vec<PetApplySkipped> = Vec::new();

    if let Some(field) = pet_name {
        let trimmed = field.value.trim().to_string();
        match home.apply_pet_name(&trimmed, field.updated_at) {
            Ok(()) => {
                applied.push("pet_name".to_string());
                let _ = app.emit("pet-name-changed", trimmed);
            }
            Err(reason) => skipped.push(PetApplySkipped {
                field: "pet_name".into(),
                reason,
            }),
        }
    }

    if let Some(field) = personalization {
        match home.apply_personalization(&field.value, field.updated_at) {
            Ok(()) => applied.push("personalization".to_string()),
            Err(reason) => skipped.push(PetApplySkipped {
                field: "personalization".into(),
                reason,
            }),
        }
    }

    if let Some(field) = active_skin {
        let skin_id = field.value.trim().to_string();
        if manager.has_skin(&skin_id) {
            match manager.save_active_skin_synced(&skin_id, field.updated_at) {
                Ok(()) => {
                    applied.push("active_skin".to_string());
                    let _ = app.emit("pet-skin-changed", skin_id);
                }
                Err(reason) => skipped.push(PetApplySkipped {
                    field: "active_skin".into(),
                    reason,
                }),
            }
        } else {
            skipped.push(PetApplySkipped {
                field: "active_skin".into(),
                reason: "皮肤未安装到本机（云端配置已保存，皮肤就绪后会自动应用）".into(),
            });
        }
    }

    if let Some(field) = wakeword {
        let value = field.value;
        let config = crate::wakeword_settings::WakewordConfig {
            phrase: value.phrase.trim().to_string(),
            score: value.score,
            threshold: value.threshold,
            user_id: settings.user_id().to_string(),
            updated_at: field.updated_at,
        };
        match crate::wakeword_settings::commit_wakeword_config(&app, &config) {
            Ok(_) => applied.push("wakeword".to_string()),
            Err(reason) => skipped.push(PetApplySkipped {
                field: "wakeword".into(),
                reason: reason.to_string(),
            }),
        }
    }

    Ok(PetApplyResult {
        applied,
        skipped,
        config: read_pet_config(&home, &settings),
    })
}

/// 读取已读的版本更新亮点 ID 列表（供前端 featureReminders.ts 使用）。
#[tauri::command]
pub fn get_seen_feature_reminders(home: tauri::State<PangPetHome>) -> Vec<String> {
    home.seen_feature_reminders()
}

/// 记录一条版本更新亮点为已读（幂等）。
#[tauri::command]
pub fn mark_feature_reminder_seen(
    home: tauri::State<PangPetHome>,
    id: String,
) -> Result<(), String> {
    home.mark_feature_reminder_seen(&id)
}

// ============================================================================
// 单元测试：模拟全新安装
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用入口：对指定根目录执行与 init() 相同的引导流程
    fn bootstrap(root: PathBuf) -> PangPetHome {
        let home = PangPetHome { root };
        home.ensure_dirs();
        home.ensure_default_pet();
        home.ensure_default_state();
        home
    }

    #[test]
    fn creates_full_tree_on_first_install() {
        let dir = tempfile::tempdir().unwrap();
        // 全新机器：~/.pang-pet 尚不存在
        let root = dir.path().join(".pang-pet");
        assert!(!root.exists());

        bootstrap(root.clone());

        // 用户列出的目录与文件全部自动生成
        assert!(root.join("pets/builtin/default/pet.json").is_file());
        assert!(root.join("pets/downloaded").is_dir());
        assert!(root.join("state.json").is_file());
        // 文档约定的其余目录
        assert!(root.join("pets/custom").is_dir());
        assert!(root.join("sherpa-models").is_dir());
        assert!(root.join("logs").is_dir());

        // state.json 内容可被两个消费模块解析
        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("state.json")).unwrap()).unwrap();
        assert_eq!(state["active_skin"], "default");
        assert_eq!(state["motion_enabled"], false);
        assert_eq!(state["pet_name"], "蓝胖子");
    }

    #[test]
    fn pet_name_defaults_when_missing_and_validates_input() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        // 老版本 state.json 没有 pet_name 字段 → 回退默认名
        fs::write(&root.join("state.json"), r#"{"active_skin":"default"}"#).unwrap();
        let home = PangPetHome { root: root.clone() };
        assert_eq!(home.pet_name(), DEFAULT_PET_NAME);

        // 写入去首尾空格，且不影响其他偏好
        home.set_pet_name("  胖丁  ").unwrap();
        assert_eq!(home.pet_name(), "胖丁");
        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("state.json")).unwrap()).unwrap();
        assert_eq!(state["active_skin"], "default");

        // 空名与超长名拒绝
        assert!(home.set_pet_name("   ").is_err());
        assert!(home.set_pet_name("一二三四五六七八九十一二三").is_err());
    }

    #[test]
    fn chat_auto_open_defaults_on_and_preserves_explicit_choice() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        let defaults: serde_json::Value = serde_json::from_str(DEFAULT_STATE_JSON).unwrap();
        assert_eq!(defaults["chat_auto_open"], true);
        // 老版本缺失字段时默认开启，明确关闭后仍保持关闭。
        fs::write(&root.join("state.json"), r#"{"active_skin":"default"}"#).unwrap();
        let home = PangPetHome { root: root.clone() };
        assert!(home.chat_auto_open());

        home.set_chat_auto_open(false).unwrap();
        assert!(!home.chat_auto_open());
        home.set_chat_auto_open(true).unwrap();
        assert!(home.chat_auto_open());
        // 不影响其他偏好
        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("state.json")).unwrap()).unwrap();
        assert_eq!(state["active_skin"], "default");
    }

    #[test]
    fn personalization_defaults_empty_and_validates_length() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        // 老版本 state.json 无 personalization → 默认空
        fs::write(&root.join("state.json"), r#"{"active_skin":"default"}"#).unwrap();
        let home = PangPetHome { root };
        assert_eq!(home.personalization(), "");

        // 保存时去首尾空白，多行内容原样保留
        home.set_personalization("  用中文回复\n代码注释也用中文  ")
            .unwrap();
        assert_eq!(home.personalization(), "用中文回复\n代码注释也用中文");
        // 存空串表示清除
        home.set_personalization("").unwrap();
        assert_eq!(home.personalization(), "");
        // 超过 500 字拒绝
        let long = "字".repeat(501);
        assert!(home.set_personalization(&long).is_err());
    }

    #[test]
    fn first_install_requires_onboarding() {
        let dir = tempfile::tempdir().unwrap();
        let home = bootstrap(dir.path().join(".pang-pet"));
        // 全新安装生成的 state.json 明确写了 onboarded:false
        assert!(!home.is_onboarded());
    }

    #[test]
    fn existing_users_skip_onboarding() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        // 老版本 state.json 没有 onboarded 字段
        fs::write(&root.join("state.json"), r#"{"active_skin":"default"}"#).unwrap();
        let home = PangPetHome { root };
        assert!(home.is_onboarded());
    }

    #[test]
    fn mark_onboarded_keeps_other_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("state.json"),
            r#"{"active_skin":"gpt-niang","motion_enabled":true,"onboarded":false}"#,
        )
        .unwrap();

        let home = PangPetHome { root: root.clone() };
        assert!(!home.is_onboarded());
        home.mark_onboarded().unwrap();

        assert!(home.is_onboarded());
        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("state.json")).unwrap()).unwrap();
        // 只改 onboarded，其余偏好原样保留
        assert_eq!(state["active_skin"], "gpt-niang");
        assert_eq!(state["motion_enabled"], true);
    }

    #[test]
    fn never_overwrites_existing_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        // 模拟用户已有的 state.json（如已选 gpt-niang）
        fs::write(
            root.join("state.json"),
            r#"{"active_skin":"gpt-niang","motion_enabled":true}"#,
        )
        .unwrap();

        bootstrap(root.clone());

        // 重复启动引导不得覆盖用户偏好
        let content = fs::read_to_string(root.join("state.json")).unwrap();
        assert!(content.contains("gpt-niang"));
    }

    #[test]
    fn tts_engine_roundtrip_and_invalid_validation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        fs::write(&root.join("state.json"), r#"{"active_skin":"default"}"#).unwrap();
        let home = PangPetHome { root: root.clone() };

        // 老版本 state.json 无 tts_engine → 回退默认
        assert_eq!(home.tts_engine("kokoro"), "kokoro");

        // 合法写入并可读回
        home.set_tts_engine_state("matcha").unwrap();
        assert_eq!(home.tts_engine("kokoro"), "matcha");
        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("state.json")).unwrap()).unwrap();
        assert_eq!(state["tts_engine"], "matcha");

        // 非法引擎名被拒绝且不改写 state
        assert!(home.set_tts_engine_state("xyz").is_err());
        assert_eq!(home.tts_engine("kokoro"), "matcha");
    }

    #[test]
    fn local_changes_stamp_current_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        fs::write(&root.join("state.json"), r#"{"active_skin":"default"}"#).unwrap();
        let home = PangPetHome { root: root.clone() };

        // 未设置过 → 时间戳为 0
        assert_eq!(home.pet_name_updated_at(), 0);
        assert_eq!(home.personalization_updated_at(), 0);
        assert_eq!(home.active_skin_updated_at(), 0);

        home.set_pet_name("小蓝").unwrap();
        home.set_personalization("说话简短").unwrap();
        assert!(home.pet_name_updated_at() > 0);
        assert!(home.personalization_updated_at() > 0);
        // 时间戳会推进，不会倒退
        let first = home.pet_name_updated_at();
        std::thread::sleep(std::time::Duration::from_millis(2));
        home.set_pet_name("小小蓝").unwrap();
        assert!(home.pet_name_updated_at() >= first);
    }

    #[test]
    fn synced_apply_preserves_merged_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        fs::write(&root.join("state.json"), r#"{"active_skin":"default"}"#).unwrap();
        let home = PangPetHome { root: root.clone() };

        // 云端合并结果带时间戳落盘：时间戳必须原样保留（不能被「现在」覆盖）
        home.apply_pet_name("小蓝", 1_234_567).unwrap();
        home.apply_personalization("", 987_654).unwrap();
        assert_eq!(home.pet_name_updated_at(), 1_234_567);
        assert_eq!(home.personalization_updated_at(), 987_654);
        // 值同样落盘
        assert_eq!(home.pet_name(), "小蓝");
        assert_eq!(home.personalization(), "");
        // 非法值仍被拒绝，且不留下脏时间戳
        assert!(home.apply_pet_name("   ", 9).is_err());
        assert_eq!(home.pet_name_updated_at(), 1_234_567);
    }

    #[test]
    fn read_pet_config_reflects_state_and_wakeword() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".pang-pet");
        fs::create_dir_all(&root).unwrap();
        fs::write(&root.join("state.json"), r#"{"active_skin":"gpt-niang"}"#).unwrap();
        let home = PangPetHome { root: root.clone() };
        let settings = crate::wakeword_settings::WakewordSettings::new(&root, "tester");

        let config = read_pet_config(&home, &settings);
        assert_eq!(config.schema_version, 1);
        assert_eq!(config.fields.pet_name.value, DEFAULT_PET_NAME);
        assert_eq!(config.fields.pet_name.updated_at, 0);
        assert_eq!(config.fields.active_skin.value, "gpt-niang");
        assert_eq!(config.fields.wakeword.value.phrase, "你好蓝胖子");
        assert_eq!(config.fields.wakeword.updated_at, 0);
        assert_eq!(config.updated_at, 0);
    }
}
