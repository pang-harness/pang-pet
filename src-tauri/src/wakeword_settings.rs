//! 桌面端唤醒词偏好：中文转模型 token、原子落盘和运行时替换。
//!
//! 实现用户级别隔离：每个用户的唤醒词配置独立存储，
//! 路径为 `{base_dir}/wakewords/{user_id}.json`。

use anyhow::{bail, Context, Result};
use pinyin::ToPinyin;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, Manager};

use crate::{model_manager, wakeword::WakewordService};

/// 未登录时的默认用户 ID
pub const DEFAULT_USER_ID: &str = "__default__";

#[derive(Clone, Serialize, Deserialize)]
pub struct WakewordConfig {
    pub phrase: String,
    /// 唤醒敏感度（默认 1.5），值越小越敏感
    #[serde(default = "default_score")]
    pub score: f64,
    /// 唤醒置信度阈值（默认 0.35），小于此值忽略
    #[serde(default = "default_threshold")]
    pub threshold: f64,
    /// 所属用户 ID
    #[serde(default = "default_user_id")]
    pub user_id: String,
    /// 最后修改时间（毫秒时间戳；0 = 从未显式设置）。
    /// 供「桌宠配置云端同步」做字段级比较：谁新谁赢。
    #[serde(default)]
    pub updated_at: u64,
}

fn default_score() -> f64 {
    1.5
}
fn default_threshold() -> f64 {
    0.35
}
fn default_user_id() -> String {
    DEFAULT_USER_ID.into()
}

impl Default for WakewordConfig {
    fn default() -> Self {
        Self {
            phrase: "你好蓝胖子".into(),
            score: 1.5,
            threshold: 0.35,
            user_id: DEFAULT_USER_ID.into(),
            updated_at: 0,
        }
    }
}

/// 锁覆盖读取、准备识别器及提交，防止两个设置窗口交错保存。
pub struct WakewordSettings {
    path: PathBuf,
    user_id: String,
    pub lock: Mutex<()>,
}

impl WakewordSettings {
    /// 创建用户隔离的唤醒词配置管理器
    ///
    /// * `base_dir` — 数据根目录（如 `~/.pang-pet/`）
    /// * `user_id` — 用户标识（如 `zhangsan` 或 `__default__`）
    pub fn new(base_dir: &Path, user_id: &str) -> Self {
        let wakewords_dir = base_dir.join("wakewords");
        let path = wakewords_dir.join(format!("{user_id}.json"));
        Self {
            path,
            user_id: user_id.to_string(),
            lock: Mutex::new(()),
        }
    }

    pub fn load(&self) -> Result<WakewordConfig> {
        match fs::read_to_string(&self.path) {
            Ok(text) => Ok(serde_json::from_str(&text).context("唤醒词配置格式错误")?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(WakewordConfig {
                phrase: "你好蓝胖子".into(),
                score: 1.5,
                threshold: 0.35,
                user_id: self.user_id.clone(),
                updated_at: 0,
            }),
            Err(error) => Err(error).context("读取唤醒词配置失败"),
        }
    }

    /// 查询当前绑定的用户 ID
    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    fn save(&self, config: &WakewordConfig) -> Result<()> {
        let parent = self.path.parent().context("唤醒词配置目录无效")?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(&serde_json::to_vec_pretty(config)?)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&self.path).context("保存唤醒词配置失败")?;
        Ok(())
    }
}

/// 模型使用带声调的声母/韵母 token；zh/ch/sh 必须先于单字符声母匹配。
///
/// `score` — 唤醒敏感度，值越小越容易触发（推荐 0.5 ~ 3.0）
/// `threshold` — 置信度阈值，低于此值的结果会被忽略（推荐 0.1 ~ 0.8）
pub fn keyword_line(phrase: &str, score: f64, threshold: f64) -> Result<String> {
    // 默认称呼沿用现有模型配置的读音，避免字典将"子"转为轻声后改变唤醒效果。
    if phrase == "你好蓝胖子" {
        return Ok(format!(
            "n ǐ h ǎo l án p àng z ǐ :{score:.1} #{threshold:.2} @你好蓝胖子\n"
        ));
    }
    let count = phrase.chars().count();
    if !(2..=12).contains(&count) {
        bail!("请输入 2～12 个汉字");
    }
    let mut tokens = Vec::new();
    for ch in phrase.chars() {
        if !('\u{3400}'..='\u{9fff}').contains(&ch) {
            bail!("目前仅支持中文汉字，不含空格、数字或标点");
        }
        let syllable = ch
            .to_pinyin()
            .context("该汉字暂不支持转换拼音")?
            .with_tone();
        let initial = [
            "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x",
            "r", "z", "c", "s", "y", "w",
        ]
        .into_iter()
        .find(|initial| syllable.starts_with(initial));
        match initial {
            Some(initial) if syllable.len() > initial.len() => {
                tokens.push(initial.to_string());
                tokens.push(syllable[initial.len()..].to_string());
            }
            _ => tokens.push(syllable.to_string()),
        }
    }
    Ok(format!(
        "{} :{:.1} #{:.2} @{}\n",
        tokens.join(" "),
        score,
        threshold,
        phrase
    ))
}

/// 在进入 Sherpa 原生代码前检查词表，避免不支持的音节导致原生错误。
pub fn validate_tokens(line: &str, tokens_path: &std::path::Path) -> Result<()> {
    let text = fs::read_to_string(tokens_path).context("无法读取唤醒模型词表")?;
    let vocabulary: std::collections::HashSet<_> = text
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    for token in line
        .split_whitespace()
        .take_while(|token| !token.starts_with(':'))
    {
        if !vocabulary.contains(token) {
            bail!("当前模型不支持音节 {token}，请换一个唤醒词");
        }
    }
    Ok(())
}

#[tauri::command]
pub fn get_wakeword_config(
    settings: tauri::State<WakewordSettings>,
) -> Result<WakewordConfig, String> {
    let _guard = settings.lock.lock().map_err(|e| e.to_string())?;
    settings.load().map_err(|e| e.to_string())
}

#[derive(Serialize, Clone)]
pub struct SaveResult {
    config: WakewordConfig,
    active: bool,
}

/// 校验并提交一份唤醒词配置：准备新识别器 → 落盘 → 替换运行中的识别器。
///
/// 「本地设置」与「云端同步」两个入口共用；任何一步失败都保留旧文件与旧识别器。
/// `config.updated_at` 由调用方决定：本地修改打「当前毫秒时间戳」，
/// 云端同步则沿用合并结果里的时间戳（保证双方收敛到同一份配置）。
pub fn commit_wakeword_config(
    app: &AppHandle,
    config: &WakewordConfig,
) -> Result<SaveResult> {
    let settings = app.state::<WakewordSettings>();
    let _guard = settings
        .lock
        .lock()
        .map_err(|_| anyhow::anyhow!("唤醒词设置锁异常"))?;
    let line = keyword_line(&config.phrase, config.score, config.threshold)?;
    let tokens = model_manager::models_dir()
        .join("sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20/tokens.txt");
    if tokens.exists() {
        validate_tokens(&line, &tokens)?;
    }
    let service = app.try_state::<WakewordService>();
    if let Some(service) = &service {
        service.replace_keywords(&line, || settings.save(config))?;
    } else {
        settings.save(config)?;
    }
    Ok(SaveResult {
        config: config.clone(),
        active: service.is_some(),
    })
}

/// 先准备新识别器，再落盘并替换；失败时保留旧文件及旧识别器。
/// 本地修改入口：写入时打当前时间戳，供云端同步比较。
#[tauri::command]
pub async fn set_wakeword_config(
    app: AppHandle,
    phrase: String,
    score: Option<f64>,
    threshold: Option<f64>,
) -> Result<SaveResult, String> {
    let config = WakewordConfig {
        phrase: phrase.trim().to_string(),
        score: score.unwrap_or(1.5),
        threshold: threshold.unwrap_or(0.35),
        user_id: app.state::<WakewordSettings>().user_id().to_string(),
        updated_at: crate::pang_pet_home::now_ms(),
    };
    tauri::async_runtime::spawn_blocking(move || commit_wakeword_config(&app, &config))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_default_and_rejects_invalid_input() {
        assert_eq!(
            keyword_line("你好蓝胖子", 1.5, 0.35).unwrap(),
            "n ǐ h ǎo l án p àng z ǐ :1.5 #0.35 @你好蓝胖子\n"
        );
        assert_eq!(
            keyword_line("你好蓝胖子", 2.0, 0.5).unwrap(),
            "n ǐ h ǎo l án p àng z ǐ :2.0 #0.50 @你好蓝胖子\n"
        );
        assert!(keyword_line("蓝", 1.5, 0.35).is_err());
        assert!(keyword_line("你好@蓝胖子", 1.5, 0.35).is_err());
        assert!(keyword_line("hello", 1.5, 0.35).is_err());
        assert!(keyword_line(&"蓝".repeat(13), 1.5, 0.35).is_err());
    }

    #[test]
    fn persists_and_restores_without_corrupting_existing_config() {
        let dir = tempfile::tempdir().unwrap();
        let settings = WakewordSettings::new(dir.path(), "test_user");
        assert_eq!(settings.load().unwrap().phrase, "你好蓝胖子");
        settings
            .save(&WakewordConfig {
                phrase: "小小蓝胖".into(),
                score: 1.5,
                threshold: 0.35,
                user_id: "test_user".into(),
                updated_at: 0,
            })
            .unwrap();
        assert_eq!(settings.load().unwrap().phrase, "小小蓝胖");
        assert!(keyword_line("bad@input", 1.5, 0.35).is_err());
        assert_eq!(settings.load().unwrap().phrase, "小小蓝胖");
        settings
            .save(&WakewordConfig {
                phrase: "你好蓝胖子".into(),
                score: 1.5,
                threshold: 0.35,
                user_id: "test_user".into(),
                updated_at: 0,
            })
            .unwrap();
        assert_eq!(settings.load().unwrap().phrase, "你好蓝胖子");
        let path = dir.path().join("wakewords").join("test_user.json");
        fs::write(&path, "{broken").unwrap();
        assert!(settings.load().is_err());
    }

    #[test]
    fn rejects_phonemes_missing_from_model_vocabulary() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens.txt");
        fs::write(&tokens, "n 0\nǐ 1\nh 2\nǎo 3\n").unwrap();
        assert!(validate_tokens(&keyword_line("你好", 1.5, 0.35).unwrap(), &tokens).is_ok());
        assert!(validate_tokens(&keyword_line("蓝胖", 1.5, 0.35).unwrap(), &tokens).is_err());
    }
}
