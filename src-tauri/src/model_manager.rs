// 离线模型下载与校验模块
// 负责从 Sherpa-ONNX GitHub Releases 下载模型文件到 ~/.pang-pet/sherpa-models/

use crate::pang_pet_home::PangPetHome;
use anyhow::{anyhow, Context, Result};
use bzip2::read::BzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tar::Archive;
use tauri::{AppHandle, Emitter, Manager};

// ---------------------------------------------------------------------------
// 前端事件负载
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadProgress {
    pub model_name: String,
    pub index: usize,
    pub total: usize,
    pub status: String, // "downloading" | "extracting" | "verifying" | "done" | "error"
    pub progress: f64,  // 0.0 ~ 1.0
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// 模型清单
// ---------------------------------------------------------------------------

/// 模型分组：决定下载优先级与启动校验范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelGroup {
    /// 启动必需：仅关键词唤醒模型（KWS），首次引导下载的唯一必选项。
    Startup,
    /// 核心语音链路：流式识别 + 纠错，首次引导后台异步下载。
    Core,
    /// TTS 默认引擎（MeloTTS），首次引导后台异步下载。
    Tts,
    /// 备选 TTS（Matcha + Vocos），不默认后台下载，仅手动触发。
    Optional,
}

struct ModelInfo {
    /// 展示名称
    name: &'static str,
    /// 分组：决定下载时机与启动校验范围
    group: ModelGroup,
    /// GitHub Release 下载地址
    url: &'static str,
    /// 解压后的子目录名（相对 models_dir）
    dir_name: &'static str,
    /// 固定版本官方文件的名称、字节数、SHA256；不能仅凭存在判断就绪。
    required_files: &'static [(&'static str, u64, &'static str)],
    /// SHA256（可选，不填则跳过校验）
    sha256: Option<&'static str>,
}

/// 代码内置的模型目录（轻量版，不含 URL/SHA256）。
/// URL 和文件清单由 manifest.json 管理，首次下载时从 MODELS 读取。
struct ModelCatalogEntry {
    model_id: &'static str,
    name: &'static str,
    group: ModelGroup,
    /// 期望的版本号（格式: <上游版本>-r<Pang修订号>）
    expected_version: &'static str,
    /// 该模型要求的桌宠最低版本
    min_pang_pet_version: &'static str,
}

/// 语音链路所需的全部 Sherpa-ONNX 模型目录。
const CATALOG: &[ModelCatalogEntry] = &[
    ModelCatalogEntry {
        model_id: "sherpa-onnx-kws-zipformer-zh-en-3M",
        name: "关键词唤醒模型",
        group: ModelGroup::Startup,
        expected_version: "2025-12-20-r1",
        min_pang_pet_version: "0.1.0",
    },
    ModelCatalogEntry {
        model_id: "sherpa-onnx-streaming-zipformer-zh-int8",
        name: "流式语音识别模型",
        group: ModelGroup::Core,
        expected_version: "2025-06-30-r1",
        min_pang_pet_version: "0.1.0",
    },
    ModelCatalogEntry {
        model_id: "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8",
        name: "语音纠错模型",
        group: ModelGroup::Core,
        expected_version: "2024-07-17-r1",
        min_pang_pet_version: "0.1.0",
    },
    ModelCatalogEntry {
        model_id: "matcha-icefall-zh-baker",
        name: "TTS 语音生成模型 (Matcha)",
        group: ModelGroup::Optional,
        expected_version: "upstream-r1",
        min_pang_pet_version: "0.1.0",
    },
    ModelCatalogEntry {
        model_id: "vits-melo-tts-zh_en",
        name: "TTS 语音生成模型 (MeloTTS·中英混读)",
        group: ModelGroup::Tts,
        expected_version: "upstream-r1",
        min_pang_pet_version: "0.1.0",
    },
    ModelCatalogEntry {
        model_id: "vocos-22khz-univ",
        name: "TTS 声码器 (Vocos)",
        group: ModelGroup::Optional,
        expected_version: "upstream-r1",
        min_pang_pet_version: "0.1.0",
    },
    ModelCatalogEntry {
        model_id: "vits-piper-zh_CN-huayan-medium",
        name: "TTS 语音生成模型 (VITS-Piper·中文男声)",
        group: ModelGroup::Optional,
        expected_version: "upstream-r1",
        min_pang_pet_version: "0.1.0",
    },
];

/// 语音链路所需的全部 Sherpa-ONNX 模型下载信息（URL、SHA256、文件清单）。
/// 用于首次下载：下载成功后将通过 manifest.json 管理，后续不再依赖此数组。
const MODELS: &[ModelInfo] = &[
    ModelInfo {
        name: "关键词唤醒模型",
        group: ModelGroup::Startup,
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20.tar.bz2",
        dir_name: "sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20",
        required_files: &[
            ("tokens.txt", 1928, "2d3f32311f9b692b964da3c90e830258d3e78e013cb0c992dbfb15cd5a1a71b0"),
            ("encoder-epoch-13-avg-2-chunk-16-left-64.int8.onnx", 4599656, "408bbd740838c42d5bf6d1c5b80b3c88b616c7860b92d980328b5b068c76ae48"),
            ("decoder-epoch-13-avg-2-chunk-16-left-64.onnx", 759829, "63a22dd60f40fff082ac3e09afa507f6787da36df76ded2fbe145fa233e22c21"),
            ("joiner-epoch-13-avg-2-chunk-16-left-64.int8.onnx", 86629, "190d4067b4cc20b72a42a1916e69d92052000fb7051a427ebb1bc72a69207dc1"),
        ],
        sha256: None,
    },
    ModelInfo {
        name: "流式语音识别模型",
        group: ModelGroup::Core,
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-zipformer-zh-int8-2025-06-30.tar.bz2",
        dir_name: "sherpa-onnx-streaming-zipformer-zh-int8-2025-06-30",
        required_files: &[
            ("tokens.txt", 20628, "6193c7ea1c96d0d9a1e9652789b40d13a8a913b434a5451e93158f5a09fd6652"),
            ("encoder.int8.onnx", 161141793, "5ac51e27981bb4dab01bb9be4958453ba50c3b61c063ddda0eab23fd3671aa4f"),
            ("decoder.onnx", 5165083, "06522ad63cec0fdf6809f4e1db9bb4f7d710c34582e3b35db62ac60eccafac7e"),
            ("joiner.int8.onnx", 1033416, "b34584dc6f561089e1d747fedebb3765f2caa72c927ef54d7ca55e5ae40a814b"),
        ],
        sha256: None,
    },
    ModelInfo {
        name: "语音纠错模型",
        group: ModelGroup::Core,
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17.tar.bz2",
        dir_name: "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17",
        required_files: &[
            ("tokens.txt", 315894, "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc"),
            ("model.int8.onnx", 239233841, "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51"),
        ],
        sha256: None,
    },
    ModelInfo {
        name: "TTS 语音生成模型 (Matcha)",
        group: ModelGroup::Optional,
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/matcha-icefall-zh-baker.tar.bz2",
        dir_name: "matcha-icefall-zh-baker",
        required_files: &[
            ("model-steps-3.onnx", 75624611, "ef7ebdf5987e16a5836136a51d6f3560ca997ffd33d06a40daab5af92b4b86e5"),
            ("lexicon.txt", 1363705, "38b886d46aefa50da6322a64d72fd595d5f4fae1051adb160d647541b1e0a4a2"),
            ("tokens.txt", 19591, "56209b2bf609d5ac1d66ede6dae7bf5254bd3f8aa24c4a6823713d5b884d87ba"),
            ("phone.fst", 88630, "1ac2b6fa56b1442320c4de7db08353bab8963a2b57f365eebcdd3a2d3562f8d7"),
            ("date.fst", 59154, "eb8aa079ae3cb81d8f4404992f39d61a0cb990947512b5b8d1e54d1f6980e718"),
            ("number.fst", 64482, "743f402181fcfebf76cc2f0546b71fa26476e626fbe4e460fb7b4c3a7a8bd5bd"),
        ],
        sha256: None,
    },
    ModelInfo {
        name: "TTS 语音生成模型 (MeloTTS·中英混读)",
        group: ModelGroup::Tts,
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-melo-tts-zh_en.tar.bz2",
        dir_name: "vits-melo-tts-zh_en",
        required_files: &[
            ("model.onnx", 170429550, "bf30582eb1b012250a35b1a4a80e7dfbcf8485e7bb9de0d95efbbeef0e4ad86d"),
            ("tokens.txt", 655, "d18664a7e12bd7ea1022ddaf951e534e136815016c5a809d6b64156bffb4369d"),
            ("lexicon.txt", 6837671, "7236884b02435ac5d10cf69b4be40a61b45aa676b5300f0e412f185748fee528"),
            ("phone.fst", 88630, "1ac2b6fa56b1442320c4de7db08353bab8963a2b57f365eebcdd3a2d3562f8d7"),
            ("date.fst", 59154, "eb8aa079ae3cb81d8f4404992f39d61a0cb990947512b5b8d1e54d1f6980e718"),
            ("number.fst", 64482, "743f402181fcfebf76cc2f0546b71fa26476e626fbe4e460fb7b4c3a7a8bd5bd"),
            ("new_heteronym.fst", 21974, "ca14b2127e27baa571664e4bb791e143e7425f56a6bc29db08d74f97e6aa4e29"),
            ("dict/jieba.dict.utf8", 5071204, "3043b77068e09c9904f27cad82f12b6ebe9dbdb5aeff3b25e45ab7f9c1122b55"),
            ("dict/hmm_model.utf8", 519739, "f17790586ac86dd048c8adffed052c4bd2b28ed0682972c1275e59040c0589a7"),
            ("dict/idf.utf8", 5998717, "dbd1e03d72b2263cc8d84a4304ed77677eed9e7deaf43a1a5133bbba9733b535"),
            ("dict/stop_words.utf8", 8974, "b788b8a939d2e2fe079abd579ea98f12f9fb84370bfd0dddd81bb9381f7ab42c"),
            ("dict/user.dict.utf8", 49, "495bbf49270408a1234690e1e6a97328f30a482a7a72aa769e8a12e8714b0c62"),
        ],
        sha256: None,
    },
    ModelInfo {
        name: "TTS 声码器 (Vocos)",
        group: ModelGroup::Optional,
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/vocoder-models/vocos-22khz-univ.onnx",
        dir_name: "vocos-22khz-univ",
        required_files: &[
            ("vocos-22khz-univ.onnx", 53884024, "0574a135aa1db2de6e181050db2ec528496cacd4a4701fc5d7faf9f9804c0081"),
        ],
        sha256: None,
    },
    ModelInfo {
        name: "TTS 语音生成模型 (VITS-Piper·中文男声)",
        group: ModelGroup::Optional,
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-zh_CN-huayan-medium.tar.bz2",
        dir_name: "vits-piper-zh_CN-huayan-medium",
        required_files: &[
            ("zh_CN-huayan-medium.onnx", 63201423, "04234ec24907e9efa7e153669e07d4e0cf6d260adc005323aa929386dae53f86"),
            ("tokens.txt", 907, "2619c1a9de1bcf928162f40c583caf39368cfd6b2340c7bcad51dc634411ec36"),
        ],
        sha256: None,
    },
];

// ---------------------------------------------------------------------------
// 公共接口
// ---------------------------------------------------------------------------

/// map dir_name → model_id，供下载后写入 manifest
fn model_id_for_dir(dir_name: &str) -> Option<&'static str> {
    CATALOG.iter().find_map(|c| {
        if dir_name.starts_with(c.model_id) {
            Some(c.model_id)
        } else {
            None
        }
    })
}

/// 根据 dir_name 查找对应的 CATALOG 条目
fn catalog_entry_for_dir(dir_name: &str) -> Option<&'static ModelCatalogEntry> {
    model_id_for_dir(dir_name).and_then(|id| CATALOG.iter().find(|c| c.model_id == id))
}

/// 按 model_id 查展示名称，供 manifest 兜底条目使用。
pub(crate) fn catalog_model_name(model_id: &str) -> Option<&'static str> {
    CATALOG
        .iter()
        .find(|c| c.model_id == model_id)
        .map(|c| c.name)
}

/// 解析 expected_version 为 (upstream_version, pang_revision)
fn parse_expected_version(expected: &str) -> (&str, u32) {
    expected
        .rsplit_once("-r")
        .map(|(upstream, rev)| (upstream, rev.parse::<u32>().unwrap_or(1)))
        .unwrap_or((expected, 1))
}

/// 解析模型目录路径：优先从 manifest 获取活跃版本路径，不存在时回退到旧版 dir_name。
///
/// 兼容存量用户（manifest 未生成或模型尚未注册到 manifest）。
pub fn resolve_model_path(root: &Path, model_id: &str, fallback_dir: &str) -> Option<PathBuf> {
    if let Some(path) = crate::model_manifest::get_active_path(root, model_id) {
        return Some(path);
    }
    let legacy = root.join(fallback_dir);
    if legacy.is_dir() {
        Some(legacy)
    } else {
        None
    }
}

/// 获取模型根目录
///
/// debug 构建：使用 `src-tauri/sherpa-models/`（方便本地开发）
/// release 构建：使用桌宠本地数据目录 `~/.pang-pet/sherpa-models/`
///（与皮肤/状态/日志统一存放，不再用 macOS 的 app_data_dir）
pub fn models_dir() -> PathBuf {
    if cfg!(debug_assertions) {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("sherpa-models")
    } else {
        PangPetHome::resolve_root().join("sherpa-models")
    }
}

/// 一次性迁移：旧版 release 把模型放在 Tauri app_data_dir
/// （macOS：`~/Library/Application Support/com.bytedance.pang-pet/sherpa-models/`；
/// Windows：`%APPDATA%\com.bytedance.pang-pet\`；Linux：`~/.local/share/...`），
/// 新版统一到 `~/.pang-pet/sherpa-models/`，启动时搬运一次。
///
/// 幂等：旧目录不存在、与新目录相同、或新目录已有内容时均不动作。
pub fn migrate_legacy_models_dir(app: &AppHandle) {
    let old = match app.path().app_data_dir() {
        Ok(dir) => dir.join("sherpa-models"),
        Err(_) => return,
    };
    let new = models_dir();
    if !old.is_dir() || old == new || new.exists() {
        return;
    }
    // 优先 rename（同盘瞬时完成）；跨设备失败时退化为递归复制 + 删源
    let moved = fs::rename(&old, &new).or_else(|_| -> std::io::Result<()> {
        copy_dir_all(&old, &new)?;
        fs::remove_dir_all(&old)
    });
    match moved {
        Ok(()) => crate::plog!(
            "[model] 模型目录已迁移: {} -> {}",
            old.display(),
            new.display()
        ),
        Err(e) => crate::plog!("[model] 模型目录迁移失败（将重新下载）: {e}"),
    }
}

/// 递归复制目录（rename 跨设备失败时的兜底）
fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// 检查指定分组的模型是否已就绪（快速路径：优先读就绪标记）。
///
/// 除了首次下载，启动过程不会再对大模型做全量 SHA256。
/// 详情见 [`model_ready_fast`] 与 `.pang-ready` 标记。
pub fn models_ready_group(group: ModelGroup) -> bool {
    let root = models_dir();
    MODELS
        .iter()
        .filter(|m| m.group == group)
        .all(|m| model_ready_fast(&root, m))
}

/// 启动所需的最小模型集合是否就绪（仅 [`ModelGroup::Startup`]）。
///
/// 启动时只检查唤醒模型（约 5MB），避免读取数百 MB 做哈希。
pub fn startup_models_ready() -> bool {
    models_ready_group(ModelGroup::Startup)
}

/// 单个模型在前端的展示状态。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    pub name: String,
    pub group: ModelGroup,
    pub model_id: String,
    pub active_version: String,
    pub ready: bool,
    /// 必填文件累计字节数，前端可据此估算体积。
    pub size_bytes: u64,
}

/// 列出全部模型及其就绪状态（供前端按分组渲染下载面板）。
/// 优先从 manifest.json 读取，找不到则从 MODELS 数组兜底。
pub fn list_models() -> Vec<ModelStatus> {
    let root = models_dir();
    if let Ok(manifest) = crate::model_manifest::load_manifest(&root) {
        if !manifest.models.is_empty() {
            return crate::model_manifest::list_models_from_manifest(&root);
        }
    }
    // 兜底：从 MODELS 数组构建（兼容未生成 manifest 的存量用户）
    MODELS
        .iter()
        .map(|m| {
            let model_id = model_id_for_dir(m.dir_name).unwrap_or(m.dir_name);
            ModelStatus {
                name: m.name.to_string(),
                group: m.group,
                model_id: model_id.to_string(),
                active_version: String::new(),
                ready: model_ready_fast(&root, m),
                size_bytes: m.required_files.iter().map(|(_, size, _)| *size).sum(),
            }
        })
        .collect()
}

/// 同时打开主窗口、设置页或多个应用进程时，只允许一个下载者。
/// 文件句柄存活期间持锁；进程退出也会自动释放，不会遗留“下载中”状态。
pub fn try_download_lock() -> Result<Option<File>> {
    lock_download_dir(&models_dir())
}

fn lock_download_dir(root: &Path) -> Result<Option<File>> {
    fs::create_dir_all(root)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".download.lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(error) => Err(anyhow!("获取模型下载锁失败: {error}")),
    }
}

/// 前台请求必须等待自己实际完成，不能把「别的分组持锁」当作成功。
/// 最长等待 5 分钟，超时后返回错误避免死锁。
pub fn wait_download_lock() -> Result<File> {
    const MAX_WAIT_MS: u64 = 5 * 60 * 1000; // 5分钟超时
    const INTERVAL_MS: u64 = 200;
    let mut waited: u64 = 0;
    loop {
        if let Some(lock) = try_download_lock()? {
            return Ok(lock);
        }
        if waited >= MAX_WAIT_MS {
            return Err(anyhow!(
                "等待下载锁超时（已等待 {} 分钟），请检查是否有其他下载进程卡死",
                MAX_WAIT_MS / 60_000
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(INTERVAL_MS));
        waited += INTERVAL_MS;
    }
}

/// 确保指定分组的模型就绪；`group=None` 时下载全量模型。
///
/// 用于首次引导只下载唤醒模型、或后台只补齐核心语音链路，避免一次性拉全量。
pub fn ensure_models_group(app: &AppHandle, group: Option<ModelGroup>) -> Result<()> {
    ensure_models_matching(app, |model| group.is_none_or(|g| model.group == g))
}

/// 每个引擎的完整依赖；Matcha 必须同时下载声学模型与 Vocos 声码器。
fn tts_model_dirs(engine: crate::tts::TtsEngine) -> &'static [&'static str] {
    use crate::tts::TtsEngine;
    match engine {
        TtsEngine::Melo => &["vits-melo-tts-zh_en"],
        TtsEngine::Matcha => &["matcha-icefall-zh-baker", "vocos-22khz-univ"],
        TtsEngine::Piper => &["vits-piper-zh_CN-huayan-medium"],
    }
}

/// 用户选择哪个引擎，就只处理该引擎的模型，复用下载锁、校验和进度事件。
pub fn ensure_tts_models(app: &AppHandle, engine: crate::tts::TtsEngine) -> Result<()> {
    ensure_models_matching(app, |model| {
        tts_model_dirs(engine).contains(&model.dir_name)
    })
}

fn ensure_models_matching(app: &AppHandle, include: impl Fn(&ModelInfo) -> bool) -> Result<()> {
    let root = models_dir();
    fs::create_dir_all(&root).context("无法创建模型目录")?;

    // 保留全局下标，已有下载面板通过该下标匹配进度。
    let targets: Vec<(usize, &ModelInfo)> = MODELS
        .iter()
        .enumerate()
        .filter(|(_, m)| include(m))
        .collect();

    let total = MODELS.len();
    let mut downloaded_count = 0;
    crate::plog!(
        "[model] 检查 {} 个目标模型: {}",
        targets.len(),
        root.display()
    );
    for (index, model) in &targets {
        if model_ready_fast(&root, model) {
            crate::plog!("[model] 已存在，跳过下载: {}", model.name);
            emit_progress(app, model.name, *index, total, "done", 1.0, None);
            continue;
        }
        downloaded_count += 1;
        if let Err(error) = download_and_extract(app, model, &root, *index, total) {
            emit_progress(
                app,
                model.name,
                *index,
                total,
                "error",
                0.0,
                Some(&format!("{error:#}")),
            );
            return Err(error);
        }
    }
    crate::plog!("[model] 模型检查完成，本次下载 {downloaded_count} 个");

    Ok(())
}

// ---------------------------------------------------------------------------
// 内部实现
// ---------------------------------------------------------------------------

/// 就绪标记文件名，放在各模型目录下。
///
/// 首次下载通过完整 SHA256 校验后写入；后续启动只读该标记并比对文件长度，
/// 避免对数百 MB 的模型反复计算哈希。任何必填文件的长度与清单不一致，
/// 都会被视为标记失效、回退到完整校验。
const READY_MARK: &str = ".pang-ready";

/// 快速判定单个模型是否可用：优先信任 `.pang-ready` 标记，仅比对文件长度。
///
/// 先通过 manifest 检查（已迁移到分层目录的模型），再回退到旧版 dir_name 目录。
/// 标记不存在或长度不符时，回退到 [`model_ready_full`]（长度 + SHA256），
/// 校验通过后顺手补写标记，让下一次启动走快路径。
fn model_ready_fast(root: &Path, model: &ModelInfo) -> bool {
    // 优先检查 manifest 管理的路径
    if let Some(model_id) = model_id_for_dir(model.dir_name) {
        if crate::model_manifest::is_model_ready(root, model_id) {
            return true;
        }
    }

    // 回退到旧版 dir_name 路径
    let dir = root.join(model.dir_name);
    let mark_path = dir.join(READY_MARK);

    // 快路径：标记存在且所有必填文件长度与清单一致 → 就绪。
    if mark_path.is_file() {
        let lengths_match = model.required_files.iter().all(|(name, size, _)| {
            fs::metadata(dir.join(name)).is_ok_and(|meta| meta.is_file() && meta.len() == *size)
        });
        if lengths_match {
            return true;
        }
    }

    // 慢路径：完整校验，通过后写标记。
    if model_ready_full(root, model) {
        let _ = write_ready_mark(&dir, model);
        return true;
    }
    false
}

/// 完整判定：长度 + SHA256。
///
/// 用在首次下载校验、标记失效回退，以及任何要求强校验的场景。
fn model_ready_full(root: &Path, model: &ModelInfo) -> bool {
    let dir = root.join(model.dir_name);
    model.required_files.iter().all(|(name, size, _)| {
        fs::metadata(dir.join(name)).is_ok_and(|meta| meta.is_file() && meta.len() == *size)
    }) && model.required_files.iter().all(|(name, _, expected)| {
        sha256_file(&dir.join(name)).is_ok_and(|actual| actual == *expected)
    })
}

/// 写入就绪标记（失败不影响主流程，下次启动顶多再走一次慢路径）。
fn write_ready_mark(dir: &Path, model: &ModelInfo) -> Result<()> {
    let content = model
        .required_files
        .iter()
        .map(|(name, size, sha)| format!("{name}\t{size}\t{sha}"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(dir.join(READY_MARK), content)?;
    Ok(())
}

/// 下载并解压单个模型（带重试）。
///
/// 下载、SHA256 校验、解压任一环节失败都会整体重试（重新下载），
/// 最多 3 次，指数退避。重试前清理残留的压缩包，避免半成品干扰。
fn download_and_extract(
    app: &AppHandle,
    model: &ModelInfo,
    root: &Path,
    index: usize,
    total: usize,
) -> Result<()> {
    if model_ready_fast(root, model) {
        emit_progress(app, model.name, index, total, "done", 1.0, None);
        return Ok(());
    }

    retry_model_operation(
        || download_and_extract_once(app, model, root, index, total),
        |attempt, error| {
            let message = format!("第 {attempt}/3 次失败，稍后自动重试：{error:#}");
            crate::plog!("[model] {}：{message}", model.name);
            emit_progress(
                app,
                model.name,
                index,
                total,
                "retrying",
                0.0,
                Some(&message),
            );
            std::thread::sleep(std::time::Duration::from_secs(2u64.pow(attempt as u32)));
        },
    )
}

/// 只保留一层完整事务重试，避免网络三次 × 解压三次造成九次重复请求。
fn retry_model_operation<T>(
    mut operation: impl FnMut() -> Result<T>,
    mut on_retry: impl FnMut(usize, &anyhow::Error),
) -> Result<T> {
    for attempt in 1..=3 {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) => {
                if attempt == 3 || !download_error_retryable(&error) {
                    return Err(error);
                }
                on_retry(attempt, &error);
            }
        }
    }
    unreachable!()
}

/// 不依赖错误文案判断：404/鉴权错误立即失败，超时、429、5xx 等允许重试。
pub fn download_error_retryable(error: &anyhow::Error) -> bool {
    if let Some(status) = error
        .downcast_ref::<reqwest::Error>()
        .and_then(|e| e.status())
    {
        return status.is_server_error() || matches!(status.as_u16(), 408 | 429);
    }
    if let Some(error) = error.downcast_ref::<std::io::Error>() {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            return false;
        }
    }
    true
}

/// 单次下载+校验+解压尝试，失败由调用方重试。
fn download_and_extract_once(
    app: &AppHandle,
    model: &ModelInfo,
    root: &Path,
    index: usize,
    total: usize,
) -> Result<()> {
    let is_tarbz2 = model.url.ends_with(".tar.bz2");
    // 下载包放在独立临时目录，单文件模型的包名不能与正式模型目录同名。
    // 失败自动回收半成品，重试不触碰已发布模型。
    let download_dir = tempfile::tempdir_in(root)?;
    let tarball_path = download_dir.path().join("model.download");

    // ---------- 下载 ----------
    emit_progress(app, model.name, index, total, "downloading", 0.0, None);

    download_file(model.url, &tarball_path, |downloaded, total_size| {
        let pct = if total_size > 0 {
            (downloaded as f64 / total_size as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        emit_progress(app, model.name, index, total, "downloading", pct, None);
    })?;

    // ---------- 校验 ----------
    if let Some(expected_sha) = model.sha256 {
        emit_progress(app, model.name, index, total, "verifying", 1.0, None);
        let actual = sha256_file(&tarball_path)?;
        if actual != expected_sha {
            let _ = fs::remove_file(&tarball_path);
            return Err(anyhow!(
                "模型 {} SHA256 校验失败\nexpected: {}\nactual:   {}",
                model.name,
                expected_sha,
                actual
            ));
        }
    }

    // ---------- 解压或部署 ----------
    emit_progress(app, model.name, index, total, "extracting", 1.0, None);

    if is_tarbz2 {
        extract_tarbz2(&tarball_path, root, model)?;
        let _ = fs::remove_file(&tarball_path);
    } else {
        deploy_single_file(&tarball_path, root, model)?;
    }

    // ---------- 注册到 manifest ----------
    let _ = register_downloaded_model(root, model);

    // ---------- 完成 ----------
    emit_progress(app, model.name, index, total, "done", 1.0, None);
    Ok(())
}

/// 下载成功后将模型注册到 manifest.json：
/// - 将文件从旧版 dir_name 目录迁移到 `<model_id>/<revision>/` 分层结构
/// - 写入 manifest 条目并标记 verified
///
/// 不影响下载流程主路径：失败时仅记日志，不中断。
fn register_downloaded_model(root: &Path, model: &ModelInfo) -> Result<()> {
    let Some(catalog) = catalog_entry_for_dir(model.dir_name) else {
        return Ok(());
    };

    let (upstream_version, pang_revision) = parse_expected_version(catalog.expected_version);
    let revision_tag = format!("{}-r{}", upstream_version, pang_revision);

    let files: Vec<crate::model_manifest::FileEntry> = model
        .required_files
        .iter()
        .map(|(name, size, sha)| crate::model_manifest::FileEntry {
            path: name.to_string(),
            size: *size,
            sha256: sha.to_string(),
        })
        .collect();

    let revision = crate::model_manifest::Revision {
        pang_revision,
        upstream_version: upstream_version.to_string(),
        downloaded_at: String::new(),
        archive_sha256: model.sha256.map(|s| s.to_string()),
        files,
        compatibility: crate::model_manifest::Compatibility {
            pang_pet_min: catalog.min_pang_pet_version.to_string(),
            ..Default::default()
        },
        status: "active".to_string(),
        verified: true,
        pinned: false,
    };

    // 迁移文件：旧版 dir_name → <model_id>/<revision>/
    let old_dir = root.join(model.dir_name);
    let new_dir = root.join(catalog.model_id).join(&revision_tag);
    if old_dir.is_dir() && !new_dir.is_dir() {
        if let Some(parent) = new_dir.parent() {
            fs::create_dir_all(parent).ok();
        }
        if fs::rename(&old_dir, &new_dir).is_err() {
            // rename 跨设备失败时退化为递归复制
            if let Err(e) = copy_dir_all(&old_dir, &new_dir) {
                crate::plog!("[model] manifest 注册: 复制模型文件失败 {}: {}", catalog.model_id, e);
                return Ok(());
            }
            let _ = fs::remove_dir_all(&old_dir);
        }
    }

    let mut manifest = crate::model_manifest::load_manifest(root).unwrap_or_default();

    // 确保 model entry 存在
    manifest
        .models
        .entry(catalog.model_id.to_string())
        .or_insert_with(|| crate::model_manifest::ModelEntry {
            name: model.name.to_string(),
            group: model.group,
            source: crate::model_manifest::ModelSource {
                url: model.url.to_string(),
                source_type: "github-release".to_string(),
                release_tag: String::new(),
            },
            active: String::new(),
            revisions: HashMap::new(),
        });

    if let Err(e) = crate::model_manifest::register_revision(
        root,
        &mut manifest,
        catalog.model_id,
        revision,
    ) {
        crate::plog!("[model] manifest 注册失败 {}: {}", catalog.model_id, e);
        return Ok(());
    }

    // 记录清单变更时间
    manifest.updated_at = chrono::Utc::now().to_rfc3339();

    if let Err(e) = crate::model_manifest::save_manifest(root, &manifest) {
        crate::plog!("[model] manifest 保存失败: {}", e);
    }

    Ok(())
}

fn deploy_single_file(source: &Path, dest: &Path, model: &ModelInfo) -> Result<()> {
    let staging = tempfile::tempdir_in(dest)?;
    let staged_model = staging.path().join(model.dir_name);
    fs::create_dir_all(&staged_model)?;

    // 单文件包按清单中的文件名部署。
    if let Some((req_name, _, _)) = model.required_files.first() {
        fs::copy(source, staged_model.join(req_name))?;
    } else {
        return Err(anyhow!("未配置 required_files，无法部署单文件模型"));
    }

    if !model_ready_full(staging.path(), model) {
        return Err(anyhow!("模型 {} 文件长度或 SHA256 校验失败", model.name));
    }

    let inner_dir = dest.join(model.dir_name);
    let backup = staging.path().join("previous");
    let had_previous = inner_dir.exists();
    if had_previous {
        fs::rename(&inner_dir, &backup).context("备份旧模型失败")?;
    }
    if let Err(error) = fs::rename(&staged_model, &inner_dir) {
        if had_previous {
            if let Err(restore_error) = fs::rename(&backup, &inner_dir) {
                let retained = staging.keep();
                return Err(anyhow!(
                    "发布模型失败: {error}；恢复旧模型失败: {restore_error}；备份保留在 {}",
                    retained.join("previous").display()
                ));
            }
        }
        return Err(error).context("发布完整模型失败");
    }
    // 完整校验通过，写入就绪标记，下次启动走快路径。
    let _ = write_ready_mark(&inner_dir, model);
    let _ = fs::remove_file(source);
    Ok(())
}

/// 下载文件并回调进度（字节级）。
///
/// 单次网络传输；重试由包含校验、解压的完整事务统一负责。
fn download_file<F>(url: &str, dest: &Path, on_progress: F) -> Result<()>
where
    F: Fn(u64, u64),
{
    // reqwest 使用 rustls-no-provider；进程内首次创建客户端前显式安装 ring。
    // install_default 是进程级一次性操作，已由其他线程安装时忽略返回错误即可。
    let _ = rustls::crypto::ring::default_provider().install_default();
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("下载路径缺少父目录"))?
        .to_path_buf();
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .context("创建 HTTP 客户端失败")?;

    download_file_once(&client, url, dest, &parent, &on_progress)
}

/// 单次下载尝试：失败由调用方决定是否重试。
fn download_file_once<F>(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    parent: &Path,
    on_progress: &F,
) -> Result<()>
where
    F: Fn(u64, u64),
{
    // 唯一临时文件，错误返回时自动清理；成功后才发布下载包。
    let mut file = tempfile::NamedTempFile::new_in(parent)?;

    let response = client
        .get(url)
        .header("User-Agent", "PangPet/0.1")
        .send()
        .context("模型下载请求失败")?
        .error_for_status()
        .context("模型下载服务返回错误")?;

    let total_size = response.content_length().unwrap_or(0);
    let mut downloaded: u64 = 0;
    let mut reader = response;

    let mut buf = vec![0u8; 128 * 1024]; // 128KB 缓冲
    loop {
        let n = reader.read(&mut buf).context("读取下载数据失败")?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).context("写入下载文件失败")?;
        downloaded += n as u64;
        on_progress(downloaded, total_size);
    }

    if total_size > 0 && downloaded != total_size {
        return Err(anyhow!("下载不完整: {downloaded}/{total_size} 字节"));
    }
    file.flush().context("刷新下载文件失败")?;
    file.as_file().sync_all()?;
    file.persist(dest).context("保存下载文件失败")?;
    Ok(())
}

/// 解压 .tar.bz2 到目标目录
fn extract_tarbz2(tarball: &Path, dest: &Path, model: &ModelInfo) -> Result<()> {
    let file = File::open(tarball).context("打开压缩包失败")?;
    let decoder = BzDecoder::new(file);
    let mut archive = Archive::new(decoder);

    // 解压永远不写正式目录；中断/失败时原模型仍完整，半成品不会被就绪检查发现。
    let staging = tempfile::tempdir_in(dest)?;
    archive
        .unpack(staging.path())
        .context("解压模型压缩包失败")?;
    // tar 结束标记可能早于 bzip2 结束；读到流尾以验证压缩包完整性。
    std::io::copy(&mut archive.into_inner(), &mut std::io::sink())?;
    if !model_ready_full(staging.path(), model) {
        return Err(anyhow!("模型 {} 文件长度或 SHA256 校验失败", model.name));
    }
    let staged_model = staging.path().join(model.dir_name);
    let test_wavs = staged_model.join("test_wavs");
    if test_wavs.is_dir() {
        let _ = fs::remove_dir_all(&test_wavs);
    }

    let inner_dir = dest.join(model.dir_name);
    let backup = staging.path().join("previous");
    let had_previous = inner_dir.exists();
    if had_previous {
        fs::rename(&inner_dir, &backup).context("备份旧模型失败")?;
    }
    if let Err(error) = fs::rename(&staged_model, &inner_dir) {
        if had_previous {
            if let Err(restore_error) = fs::rename(&backup, &inner_dir) {
                // 回滚也失败时保留备份，不能随临时目录析构一起删除旧模型。
                let retained = staging.keep();
                return Err(anyhow!(
                    "发布模型失败: {error}；恢复旧模型失败: {restore_error}；备份保留在 {}",
                    retained.join("previous").display()
                ));
            }
        }
        return Err(error).context("发布完整模型失败");
    }
    // 完整校验通过，写入就绪标记，下次启动走快路径。
    let _ = write_ready_mark(&inner_dir, model);
    Ok(())
}

/// 计算文件 SHA256
fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).context("读取文件计算 SHA256 失败")?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).context("读文件计算 SHA256 失败")?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 发送进度事件到前端
fn emit_progress(
    app: &AppHandle,
    model_name: &str,
    index: usize,
    total: usize,
    status: &str,
    progress: f64,
    error: Option<&str>,
) {
    let payload = ModelDownloadProgress {
        model_name: model_name.to_string(),
        index,
        total,
        status: status.to_string(),
        progress,
        error: error.map(|s| s.to_string()),
    };
    let _ = app.emit("model-download-progress", payload);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tts_download_targets_are_isolated_and_include_dependencies() {
        use crate::tts::TtsEngine;
        for (engine, expected) in [
            (TtsEngine::Melo, vec!["vits-melo-tts-zh_en"]),
            (
                TtsEngine::Matcha,
                vec!["matcha-icefall-zh-baker", "vocos-22khz-univ"],
            ),
            (TtsEngine::Piper, vec!["vits-piper-zh_CN-huayan-medium"]),
        ] {
            let selected: Vec<_> = MODELS
                .iter()
                .filter(|m| tts_model_dirs(engine).contains(&m.dir_name))
                .map(|m| m.dir_name)
                .collect();
            assert_eq!(selected, expected);
        }
    }

    const SAMPLE: ModelInfo = ModelInfo {
        name: "测试模型",
        group: ModelGroup::Optional,
        url: "",
        dir_name: "sample",
        required_files: &[(
            "model.onnx",
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )],
        sha256: None,
    };

    fn write_model(root: &Path, bytes: &[u8]) {
        fs::create_dir_all(root.join(SAMPLE.dir_name)).unwrap();
        fs::write(root.join("sample/model.onnx"), bytes).unwrap();
    }

    fn write_archive(path: &Path, bytes: &[u8]) {
        let encoder = bzip2::write::BzEncoder::new(
            File::create(path).unwrap(),
            bzip2::Compression::default(),
        );
        let mut archive = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_data(&mut header, "sample/model.onnx", bytes)
            .unwrap();
        archive.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn readiness_rejects_missing_truncated_and_equal_size_corrupt_models() {
        let root = tempfile::tempdir().unwrap();
        assert!(!model_ready_full(root.path(), &SAMPLE));
        for bytes in [b"".as_slice(), b"ab", b"abd", b"abcd"] {
            write_model(root.path(), bytes);
            assert!(!model_ready_full(root.path(), &SAMPLE));
        }
        write_model(root.path(), b"abc");
        assert!(model_ready_full(root.path(), &SAMPLE));
    }

    #[test]
    fn invalid_model_archive_preserves_previous_model() {
        let root = tempfile::tempdir().unwrap();
        write_model(root.path(), b"abc");
        let archive = root.path().join("invalid.tar.bz2");
        write_archive(&archive, b"abd");
        assert!(extract_tarbz2(&archive, root.path(), &SAMPLE).is_err());
        assert!(model_ready_full(root.path(), &SAMPLE));
    }

    #[test]
    fn truncated_archive_preserves_previous_model() {
        let root = tempfile::tempdir().unwrap();
        write_model(root.path(), b"abc");
        let archive = root.path().join("truncated.tar.bz2");
        write_archive(&archive, b"abc");
        let file = fs::OpenOptions::new().write(true).open(&archive).unwrap();
        file.set_len(file.metadata().unwrap().len() - 10).unwrap();
        assert!(extract_tarbz2(&archive, root.path(), &SAMPLE).is_err());
        assert!(model_ready_full(root.path(), &SAMPLE));
    }

    #[test]
    fn verified_archive_installs_or_replaces_model() {
        for existing in [false, true] {
            let root = tempfile::tempdir().unwrap();
            if existing {
                write_model(root.path(), b"broken");
            }
            let archive = root.path().join("valid.tar.bz2");
            write_archive(&archive, b"abc");
            extract_tarbz2(&archive, root.path(), &SAMPLE).unwrap();
            assert!(model_ready_full(root.path(), &SAMPLE));
            // 临时解压目录和旧模型备份都已清理。
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn download_lock_excludes_other_writers_and_releases_on_drop() {
        let root = tempfile::tempdir().unwrap();
        let first = lock_download_dir(root.path()).unwrap().unwrap();
        assert!(lock_download_dir(root.path()).unwrap().is_none());
        drop(first);
        assert!(lock_download_dir(root.path()).unwrap().is_some());
    }

    #[test]
    fn single_file_deployment_replaces_only_verified_models() {
        let root = tempfile::tempdir().unwrap();
        write_model(root.path(), b"abc");
        let downloads = tempfile::tempdir_in(root.path()).unwrap();
        let source = downloads.path().join("model.download");
        fs::write(&source, b"abd").unwrap();
        assert!(deploy_single_file(&source, root.path(), &SAMPLE).is_err());
        assert!(model_ready_full(root.path(), &SAMPLE));
        fs::write(&source, b"abc").unwrap();
        deploy_single_file(&source, root.path(), &SAMPLE).unwrap();
        assert!(model_ready_full(root.path(), &SAMPLE));
        assert!(!source.exists());
    }

    #[test]
    fn retries_corrupt_archives_then_publishes_valid_model() {
        let root = tempfile::tempdir().unwrap();
        write_model(root.path(), b"abc");
        let archive = root.path().join("retry.tar.bz2");
        let mut attempts = 0;
        let mut retries = Vec::new();
        retry_model_operation(
            || {
                attempts += 1;
                write_archive(&archive, if attempts < 3 { b"abd" } else { b"abc" });
                extract_tarbz2(&archive, root.path(), &SAMPLE)
            },
            |attempt, _| {
                retries.push(attempt);
                assert!(model_ready_full(root.path(), &SAMPLE));
            },
        )
        .unwrap();
        assert_eq!(attempts, 3);
        assert_eq!(retries, vec![1, 2]);
        assert!(model_ready_full(root.path(), &SAMPLE));
    }

    #[test]
    fn http_retry_policy_and_attempt_limit_use_real_responses() {
        // 本地 HTTP 服务，不依赖公网或真实权重：404 一次即停止，
        // 429/503 后恢复，连续服务错误最多三次，且失败不覆盖旧文件。
        for (statuses, success) in [
            (vec![404], false),
            (vec![429, 503, 200], true),
            (vec![503, 503, 503], false),
        ] {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/model", server.local_addr().unwrap());
            let expected_attempts = statuses.len();
            let handle = std::thread::spawn(move || {
                for status in statuses {
                    let (mut stream, _) = server.accept().unwrap();
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                        .unwrap();
                    let mut request = [0; 4096];
                    stream.read(&mut request).unwrap();
                    write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc").unwrap();
                }
            });
            let root = tempfile::tempdir().unwrap();
            let target = root.path().join("model.download");
            fs::write(&target, b"old").unwrap();
            let mut attempts = 0;
            let result = retry_model_operation(
                || {
                    attempts += 1;
                    download_file(&url, &target, |_, _| {})
                },
                |_, _| {},
            );
            handle.join().unwrap();
            assert_eq!(attempts, expected_attempts);
            assert_eq!(result.is_ok(), success);
            assert_eq!(
                fs::read(&target).unwrap(),
                if success { b"abc" } else { b"old" }
            );
        }
    }

    #[test]
    #[ignore = "需要本地下载的完整模型，手动核验固定版本清单"]
    fn installed_development_models_match_manifest() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("sherpa-models");
        for model in MODELS {
            assert!(model_ready_full(&root, model), "模型不匹配: {}", model.name);
        }
    }
}
