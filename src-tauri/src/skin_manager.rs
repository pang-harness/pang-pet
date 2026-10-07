//! 皮肤管理器（P4-1: 可替换 SpriteSheet 宠物形象）
//!
//! 皮肤包格式：
//! ```text
//! pet.json          ← 元数据（id/name/author/version/type + animations 定义）
//! sprites.webp      ← 横向拼接的帧网格（仅 sprite 类型需要）
//! ```
//!
//! 优先级：custom/ > downloaded/ > builtin/
//! 渲染类型：
//! - "css"    — 纯 CSS 绘制（当前默认），pet.json 里每个 animation 指定 CSS class
//! - "sprite" — Sprite Sheet 帧动画，pet.json 里每个 animation 指定帧序列 + 帧率
//! - "image-set" — 每个 reaction 使用独立图片，可附加轻量 CSS 动效
//!
//! 参考 OpenPets 的 pet.json 设计，但引入了 type 字段以支持向后兼容。

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

// 图像尺寸探测（解析 WebP/PNG 头获取宽高，避免引入完整图像 crate）
mod image_probe {
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};

    /// 探测图像宽高（px）。支持 WebP 和 PNG。
    /// 返回 (width, height)。失败返回 None。
    pub fn probe(path: &std::path::Path) -> Option<(u32, u32)> {
        let mut f = File::open(path).ok()?;
        let mut sig = [0u8; 12];
        f.read_exact(&mut sig).ok()?;

        // WebP: "RIFF....WEBP"
        if sig.starts_with(b"RIFF") && &sig[8..12] == b"WEBP" {
            return probe_webp(&mut f);
        }
        // PNG: 89 50 4E 47 0D 0A 1A 0A
        if sig[0] == 0x89 && sig[1..8] == [0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
            return probe_png(&mut f);
        }
        None
    }

    fn probe_webp(f: &mut File) -> Option<(u32, u32)> {
        // RIFF header: offset 12 = chunk size (4 bytes little-endian)
        // chunk "VP8 " / "VP8L" / "VP8X"
        let mut chunk_header = [0u8; 8];
        f.seek(SeekFrom::Start(12)).ok()?;
        f.read_exact(&mut chunk_header).ok()?;

        match &chunk_header[0..4] {
            b"VP8 " => {
                // Lossy payload: 3-byte frame tag + 3-byte start code,
                // followed by 14-bit little-endian width and height.
                let mut buf = [0u8; 4];
                f.seek(SeekFrom::Current(6)).ok()?;
                f.read_exact(&mut buf).ok()?;
                let w = (u32::from(buf[0]) | (u32::from(buf[1]) << 8)) & 0x3FFF;
                let h = (u32::from(buf[2]) | (u32::from(buf[3]) << 8)) & 0x3FFF;
                Some((w, h))
            }
            b"VP8L" => {
                // Lossless payload starts with signature 0x2f. The next
                // 32 bits pack width-1 and height-1 into 14 bits each.
                let mut buf = [0u8; 4];
                f.seek(SeekFrom::Current(1)).ok()?;
                f.read_exact(&mut buf).ok()?;
                let w = 1 + u32::from(buf[0]) + ((u32::from(buf[1]) & 0x3F) << 8);
                let h = 1
                    + (u32::from(buf[1]) >> 6)
                    + (u32::from(buf[2]) << 2)
                    + ((u32::from(buf[3]) & 0x0F) << 10);
                Some((w, h))
            }
            b"VP8X" => {
                // Extended payload: flags + 3 reserved bytes, then 24-bit
                // little-endian canvas width-1 and height-1.
                let mut buf = [0u8; 6];
                f.seek(SeekFrom::Current(4)).ok()?;
                f.read_exact(&mut buf).ok()?;
                let w = 1 + ((buf[0] as u32) | ((buf[1] as u32) << 8) | ((buf[2] as u32) << 16));
                let h = 1 + ((buf[3] as u32) | ((buf[4] as u32) << 8) | ((buf[5] as u32) << 16));
                Some((w, h))
            }
            _ => None,
        }
    }

    fn probe_png(f: &mut File) -> Option<(u32, u32)> {
        // IHDR chunk starts at offset 8; width at offset 16 (4 bytes big-endian), height at 20
        f.seek(SeekFrom::Start(16)).ok()?;
        let mut buf = [0u8; 8];
        f.read_exact(&mut buf).ok()?;
        let w = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let h = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        Some((w, h))
    }
}

// ============================================================================
// 皮肤元数据类型
// ============================================================================

/// 兼容 Pang `type` 字段的字符串或历史数字写法。
fn deserialize_skin_type<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_u64() {
                if i > 0 {
                    return Ok("sprite".to_string());
                }
            }
            Ok("css".to_string())
        }
        _ => Ok("sprite".to_string()),
    }
}

/// 兼容 OpenPets / Pang 的 spritesheet 路径解析
fn deserialize_spritesheet<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::String(s) => {
            // OpenPets 可能带路径前缀如 "assets/spritesheet.webp"
            // （Windows 上制作的皮肤也可能写 "assets\\spritesheet.webp"），
            // Pang 只认文件名，取最后一段
            if let Some(last) = s.rsplit(['/', '\\']).next() {
                Ok(last.to_string())
            } else {
                Ok(s)
            }
        }
        _ => Ok("sprites.webp".to_string()),
    }
}

/// 在皮肤目录里按不区分大小写的方式找 `lower_filename`（已转小写）。
///
/// 只为 Linux 大小写敏感文件系统兼容而存在：macOS 默认不区分大小写，
/// 皮肤作者写出 `Sprites.webp` / `spritesheet.PNG` 也能跑，同一包皮肤
/// 到 Linux 上就会直接丢图。未命中时返回 None，行为与原来一致。
fn scan_ignore_case(dir: &Path, lower_filename: Option<&str>) -> Option<PathBuf> {
    let target = lower_filename?;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        if name == target {
            return Some(path);
        }
    }
    None
}

/// 动画帧序列（sprite 类型）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpriteAnimation {
    /// 帧索引序列，如 [0, 1, 2, 1] 表示循环 3 帧
    pub frames: Vec<u32>,
    /// 帧率（帧/秒），允许小数以准确兼容 OpenPets 的 durationMs。
    pub fps: f64,
    /// 可选：循环模式（默认 loop）
    #[serde(default = "default_loop")]
    pub repeat: String,
}

/// CSS 类型动画配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CssAnimation {
    /// CSS class，如 "idle" / "happy" / "wave"
    pub class: String,
}

/// 独立图片类型动画配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageAnimation {
    /// 相对皮肤目录的图片路径
    pub image: String,
    /// 可选 CSS 动效类
    #[serde(default)]
    pub class: String,
}

fn default_loop() -> String {
    "loop".to_string()
}

/// 单种动画配置：CSS 或 Sprite 二选一
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AnimationConfig {
    Image(ImageAnimation),
    Css(CssAnimation),
    Sprite(SpriteAnimation),
}

#[derive(Debug, Clone, Deserialize)]
struct OpenPetsSourceAnimation {
    row: u32,
    frames: u32,
    fps: f64,
    #[serde(default, rename = "loop")]
    should_loop: Option<bool>,
}

/// 皮肤元数据（pet.json）
///
/// 兼容三种格式：
/// 1. Pang 原生格式 — 完整字段
/// 2. OpenPets 格式 — displayName / spritesheetPath / spriteVersionNumber
/// 3. 精简 sprite 格式 — 只有 id + spritesheet，其余自动探测
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PetSkinJson {
    pub id: String,
    /// Pang: name, OpenPets: displayName
    #[serde(alias = "displayName", default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    /// "css" | "sprite"
    #[serde(
        rename = "type",
        default = "default_skin_type",
        deserialize_with = "deserialize_skin_type"
    )]
    pub skin_type: String,
    /// OpenPets V1 不提供该字段，V2 固定为 2。
    #[serde(
        rename = "spriteVersionNumber",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub sprite_version_number: Option<u32>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,

    // ---- sprite 类型独有字段 ----
    /// 单帧宽度（可自动探测）
    #[serde(default)]
    pub frame_w: Option<u32>,
    /// 单帧高度（可自动探测）
    #[serde(default)]
    pub frame_h: Option<u32>,
    /// 每行帧数（可自动探测）
    #[serde(default)]
    pub frames_per_row: Option<u32>,
    /// sprite sheet 文件名（兼容 OpenPets 的 spritesheetPath）
    #[serde(
        rename = "spritesheet",
        alias = "spritesheetPath",
        default = "default_spritesheet",
        deserialize_with = "deserialize_spritesheet"
    )]
    pub spritesheet: String,

    // ---- 动画映射 ----
    #[serde(default)]
    pub animations: BTreeMap<String, AnimationConfig>,
}

fn default_skin_type() -> String {
    "sprite".to_string()
}

fn default_spritesheet() -> String {
    "sprites.webp".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenPetsSpriteVersion {
    V1,
    V2,
}

impl OpenPetsSpriteVersion {
    fn rows(self) -> u32 {
        match self {
            Self::V1 => 9,
            Self::V2 => 11,
        }
    }
}

/// OpenPets 通过字段名而不是额外的 format 字段标识包格式。
///
/// V1 不带 spriteVersionNumber；V2 必须显式为 2。为兼容早期第三方
/// 导出的包，也接受曾经广泛出现的显式 V1 标记 1。
fn detect_openpets_version(
    value: &serde_json::Value,
) -> Result<Option<OpenPetsSpriteVersion>, String> {
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    let is_openpets = object.contains_key("displayName")
        || object.contains_key("spritesheetPath")
        || object.contains_key("spriteVersionNumber");
    if !is_openpets {
        return Ok(None);
    }

    match object.get("spriteVersionNumber") {
        None => Ok(Some(OpenPetsSpriteVersion::V1)),
        Some(value) if value.as_u64() == Some(1) => Ok(Some(OpenPetsSpriteVersion::V1)),
        Some(value) if value.as_u64() == Some(2) => Ok(Some(OpenPetsSpriteVersion::V2)),
        Some(_) => Err("OpenPets spriteVersionNumber 仅支持 1 或 2".to_string()),
    }
}

/// 无显式 frame_h 时优先识别 Codex Desktop 的 12:13 单帧比例。
///
/// 仅凭整张图的宽高无法可靠推断行数。Codex Desktop 图集固定为
/// 192×208（12:13），因此先验证该比例能否整除图集高度；其他格式
/// 保留原有的方阵回退策略。
fn infer_frame_height(img_h: u32, frame_w: u32, frames_per_row: u32) -> u32 {
    let codex_numerator = frame_w.saturating_mul(13);
    if codex_numerator.is_multiple_of(12) {
        let codex_frame_h = codex_numerator / 12;
        if codex_frame_h > 0 && img_h.is_multiple_of(codex_frame_h) {
            return codex_frame_h;
        }
    }
    img_h / frames_per_row.max(1)
}

fn openpets_source_animation_to_pang(
    source: OpenPetsSourceAnimation,
    version: OpenPetsSpriteVersion,
) -> Option<AnimationConfig> {
    if source.frames == 0 || source.frames > 8 || source.row >= version.rows() {
        return None;
    }
    let first = source.row.checked_mul(8)?;
    let end = first.checked_add(source.frames)?;
    if end > version.rows().checked_mul(8)? {
        return None;
    }

    Some(AnimationConfig::Sprite(SpriteAnimation {
        frames: (first..end).collect(),
        fps: source.fps,
        repeat: if source.should_loop.unwrap_or(true) {
            "loop".to_string()
        } else {
            "once".to_string()
        },
    }))
}

fn parse_openpets_source_animations(
    value: &serde_json::Value,
    version: OpenPetsSpriteVersion,
) -> Option<BTreeMap<String, AnimationConfig>> {
    let animations = value.get("animations")?.as_object()?;
    let mut source_map = BTreeMap::new();
    for (name, raw_animation) in animations {
        let Ok(source) = serde_json::from_value::<OpenPetsSourceAnimation>(raw_animation.clone())
        else {
            continue;
        };
        if let Some(animation) = openpets_source_animation_to_pang(source, version) {
            source_map.insert(name.clone(), animation);
        }
    }
    if source_map.is_empty() {
        return None;
    }

    Some(map_openpets_source_animations(version, source_map))
}

fn map_openpets_source_animations(
    version: OpenPetsSpriteVersion,
    source_map: BTreeMap<String, AnimationConfig>,
) -> BTreeMap<String, AnimationConfig> {
    let fallback = generate_openpets_animations(version);
    let mut mapped = source_map.clone();
    let aliases = [
        ("idle", "idle"),
        ("waving", "waving"),
        ("listening", "waiting"),
        ("sleepy", "waiting"),
        ("thinking", "review"),
        ("speaking", "running"),
        ("walking", "running"),
        ("happy", "jumping"),
        ("success", "jumping"),
        ("error", "failed"),
    ];

    for (reaction, openpets_name) in aliases {
        if mapped.contains_key(reaction) {
            continue;
        }
        if let Some(animation) = source_map
            .get(openpets_name)
            .or_else(|| fallback.get(reaction))
            .cloned()
        {
            mapped.insert(reaction.to_string(), animation);
        }
    }

    mapped
}

type PreparedManifest = (
    Option<OpenPetsSpriteVersion>,
    Option<BTreeMap<String, AnimationConfig>>,
);

fn prepare_manifest_for_pang(value: &mut serde_json::Value) -> Result<PreparedManifest, String> {
    let openpets_version = detect_openpets_version(value)?;
    let openpets_animations =
        openpets_version.and_then(|version| parse_openpets_source_animations(value, version));
    if openpets_version.is_some() {
        if let Some(object) = value.as_object_mut() {
            object.remove("animations");
        }
    }

    Ok((openpets_version, openpets_animations))
}

/// 前端友好的皮肤列表条目
#[derive(Debug, Clone, Serialize)]
pub struct SkinInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub skin_type: String,
    pub author: String,
    pub description: String,
    pub path: String,
    /// "builtin" / "downloaded" / "custom"
    pub source: String,
}

// ============================================================================
// 皮肤管理器
// ============================================================================

pub struct SkinManager {
    pets_root: PathBuf,
}

impl SkinManager {
    /// 创建管理器。`pets_root` 即 `~/.pang-pet/pets/`
    pub fn new(pets_root: PathBuf) -> Self {
        Self { pets_root }
    }

    /// 读取 spritesheet 图片内容并返回 base64 data URL
    ///
    /// 绕过 Tauri v2 asset 协议限制：前端用 convertFileSrc 只能访问
    /// bundle.resources 里的文件，但皮肤在用户数据目录下，
    /// 所以 Rust 侧读取 → base64 → 返回 data URL 是唯一可靠方案。
    pub fn read_spritesheet_data_url(
        &self,
        skin_id: &str,
        filename: &str,
    ) -> Result<String, String> {
        let path = self.find_skin_path(skin_id)?;
        let requested = Path::new(filename);
        if requested.is_absolute()
            || requested
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err("无效的皮肤资源路径".to_string());
        }
        let candidates = [
            path.join(requested),
            path.join("spritesheet.webp"),
            path.join("spritesheet.png"),
            path.join("sprites.webp"),
        ];
        let found = candidates.iter().find(|p| p.exists()).cloned().or_else(|| {
            // Linux 文件系统区分大小写：macOS/Windows 上习惯的
            // "Sprites.webp" 写法在 Linux 上会找不到，这里做一次不区分
            // 大小写的回退扫描。
            let filename = candidates
                .first()
                .and_then(|p| p.file_name())
                .map(|name| name.to_string_lossy().to_lowercase());
            scan_ignore_case(&path, filename.as_deref())
        });
        let Some(img_path) = found else {
            return Err(format!("未找到 spritesheet: {filename}"));
        };
        let bytes = fs::read(&img_path).map_err(|e| format!("读取图片失败: {e}"))?;
        let ext = img_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("webp")
            .to_lowercase();
        let mime = match ext.as_str() {
            "png" => "image/png",
            "webp" => "image/webp",
            "jpg" | "jpeg" => "image/jpeg",
            _ => "image/webp",
        };
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(format!("data:{mime};base64,{b64}"))
    }

    /// 扫描所有可用皮肤，冲突优先级为 custom > downloaded > builtin。
    pub fn list_skins(&self) -> Vec<SkinInfo> {
        let layers = [
            ("custom", self.pets_root.join("custom")),
            ("downloaded", self.pets_root.join("downloaded")),
            ("builtin", self.pets_root.join("builtin")),
        ];

        let mut infos: Vec<SkinInfo> = Vec::new();
        let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

        for (source, dir) in layers.iter() {
            if !dir.exists() {
                continue;
            }
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_dir() {
                        continue;
                    }
                    let pet_json = path.join("pet.json");
                    if !pet_json.exists() {
                        continue;
                    }

                    // 解析 pet.json
                    let content = match fs::read_to_string(&pet_json) {
                        Ok(c) => c,
                        Err(e) => {
                            crate::plog!("[skin] 读取 pet.json 失败 {}: {}", pet_json.display(), e);
                            continue;
                        }
                    };
                    let mut raw_value: serde_json::Value = match serde_json::from_str(&content) {
                        Ok(value) => value,
                        Err(e) => {
                            crate::plog!("[skin] 解析 pet.json 失败 {}: {}", pet_json.display(), e);
                            continue;
                        }
                    };
                    if let Err(e) = prepare_manifest_for_pang(&mut raw_value) {
                        crate::plog!("[skin] 解析 pet.json 失败 {}: {}", pet_json.display(), e);
                        continue;
                    }
                    let skin: PetSkinJson = match serde_json::from_value(raw_value) {
                        Ok(s) => s,
                        Err(e) => {
                            crate::plog!(
                                "[skin] 解析 pet.json 字段失败 {}: {}",
                                pet_json.display(),
                                e
                            );
                            continue;
                        }
                    };

                    // 优先级：后扫描的覆盖先扫描的（custom 最先 → 同 id 不覆盖）
                    if seen_ids.contains(&skin.id) {
                        continue;
                    }
                    seen_ids.insert(skin.id.clone());

                    infos.push(SkinInfo {
                        id: skin.id.clone(),
                        name: skin.name.clone(),
                        version: skin.version.clone(),
                        skin_type: skin.skin_type.clone(),
                        author: skin.author.clone(),
                        description: skin.description.clone(),
                        path: path.to_string_lossy().to_string(),
                        source: source.to_string(),
                    });
                }
            }
        }

        // 排序：builtin 排最前，custom/downloaded 按 id
        infos.sort_by(|a, b| {
            let order = |s: &str| match s {
                "builtin" => 0,
                "downloaded" => 1,
                "custom" => 2,
                _ => 3,
            };
            order(&a.source)
                .cmp(&order(&b.source))
                .then_with(|| a.id.cmp(&b.id))
        });

        infos
    }

    /// 加载某个皮肤的完整 JSON 配置
    ///
    /// 自动补全：
    /// - 皮肤名缺失 → 回退 id
    /// - sprite 类型且缺失 frame_w/h/frames_per_row → 探测 spritesheet 尺寸
    /// - 缺失 animations → 为所有 Pang Reaction 生成默认 sprite 占位帧序列
    pub fn load_skin(&self, skin_id: &str) -> Result<PetSkinJson, String> {
        let path = self.find_skin_path(skin_id)?;
        let pet_json = path.join("pet.json");
        let content =
            fs::read_to_string(&pet_json).map_err(|e| format!("读取 pet.json 失败: {e}"))?;
        let mut raw_value: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| format!("解析 pet.json 失败: {e}"))?;
        let (openpets_version, openpets_animations) = prepare_manifest_for_pang(&mut raw_value)?;
        let skin_raw: PetSkinJson =
            serde_json::from_value(raw_value).map_err(|e| format!("解析皮肤字段失败: {e}"))?;

        Self::finalize_skin(skin_raw, &path, openpets_version, openpets_animations)
    }

    /// 从 state.json 恢复上次选中的皮肤。
    pub fn load_active_skin(&self) -> Result<PetSkinJson, String> {
        let state_file = self
            .pets_root
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("state.json");
        let content =
            fs::read_to_string(&state_file).map_err(|e| format!("读取 state.json 失败: {e}"))?;
        let state: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| format!("解析 state.json 失败: {e}"))?;
        let skin_id = state
            .get("active_skin")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "state.json 缺少 active_skin".to_string())?;
        self.load_skin(skin_id)
    }

    /// 后处理皮肤：补全 name、探测 sprite 尺寸、填充默认 animations
    fn finalize_skin(
        mut skin: PetSkinJson,
        skin_dir: &Path,
        openpets_version: Option<OpenPetsSpriteVersion>,
        openpets_animations: Option<BTreeMap<String, AnimationConfig>>,
    ) -> Result<PetSkinJson, String> {
        // name 回退
        if skin.name.is_empty() {
            skin.name = skin.id.clone();
        }

        let candidates = [
            skin_dir.join(&skin.spritesheet),
            skin_dir.join("spritesheet.webp"),
            skin_dir.join("spritesheet.png"),
            skin_dir.join("sprites.webp"),
        ];
        let image_size = candidates
            .iter()
            .find(|path| path.exists())
            .and_then(|path| image_probe::probe(path));

        if let Some(version) = openpets_version {
            let expected = (192 * 8, 208 * version.rows());
            let actual = image_size
                .ok_or_else(|| format!("OpenPets {:?} 皮肤缺少可识别的 spritesheet", version))?;
            if actual != expected {
                return Err(format!(
                    "OpenPets {:?} spritesheet 尺寸应为 {}x{}，实际为 {}x{}",
                    version, expected.0, expected.1, actual.0, actual.1
                ));
            }

            skin.skin_type = "sprite".to_string();
            skin.sprite_version_number = match version {
                OpenPetsSpriteVersion::V1 => None,
                OpenPetsSpriteVersion::V2 => Some(2),
            };
            skin.frame_w = Some(192);
            skin.frame_h = Some(208);
            skin.frames_per_row = Some(8);
            skin.animations =
                openpets_animations.unwrap_or_else(|| generate_openpets_animations(version));
            return Ok(skin);
        }

        if skin.skin_type == "image-set" {
            if skin.animations.is_empty() {
                return Err("image-set 皮肤必须声明 animations".to_string());
            }
            for animation in skin.animations.values() {
                let AnimationConfig::Image(image) = animation else {
                    return Err("image-set 动画必须声明 image".to_string());
                };
                let relative = Path::new(&image.image);
                if relative.is_absolute()
                    || relative
                        .components()
                        .any(|part| !matches!(part, std::path::Component::Normal(_)))
                    || !skin_dir.join(relative).is_file()
                {
                    return Err(format!("image-set 资源不存在或路径不安全: {}", image.image));
                }
            }
            skin.frame_w.get_or_insert(192);
            skin.frame_h.get_or_insert(208);
            return Ok(skin);
        }

        // sprite 类型：探测缺失的尺寸字段
        if skin.skin_type == "sprite"
            && (skin.frame_w.is_none() || skin.frame_h.is_none() || skin.frames_per_row.is_none())
        {
            if let Some((img_w, img_h)) = image_size {
                let fpr = skin.frames_per_row.unwrap_or(8);
                let frame_w = skin.frame_w.unwrap_or(img_w / fpr);
                let frame_h = skin
                    .frame_h
                    .unwrap_or_else(|| infer_frame_height(img_h, frame_w, fpr));
                skin.frame_w = Some(frame_w);
                skin.frame_h = Some(frame_h);
                skin.frames_per_row = Some(fpr);
            }
        }

        // Pang 原生 sprite 未声明动画时保持可见，不猜测第三方图集布局。
        if skin.animations.is_empty() {
            skin.animations = generate_static_fallback_animations();
        }

        // name 二次兜底（某些 OpenPets 格式 name 字段有但为空）
        if skin.name.is_empty() {
            skin.name = skin.id.clone();
        }

        Ok(skin)
    }

    /// 找到皮肤所在目录
    fn find_skin_path(&self, skin_id: &str) -> Result<PathBuf, String> {
        if skin_id.is_empty()
            || !skin_id
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
        {
            return Err("无效的皮肤 ID".to_string());
        }
        let candidates = [
            self.pets_root.join("custom").join(skin_id),
            self.pets_root.join("downloaded").join(skin_id),
            self.pets_root.join("builtin").join(skin_id),
        ];
        for dir in candidates {
            if dir.join("pet.json").exists() {
                return Ok(dir);
            }
        }
        Err(format!("未找到皮肤: {skin_id}"))
    }

    /// 皮肤是否已安装到本机（custom/downloaded/builtin 任一来源命中）。
    pub fn has_skin(&self, skin_id: &str) -> bool {
        self.find_skin_path(skin_id).is_ok()
    }

    /// 将选中的皮肤持久化到 state.json（供前端启动时恢复）。
    ///
    /// 本地切换入口：同时打上「当前毫秒时间戳」，供桌宠配置云端同步比较。
    pub fn save_active_skin(&self, skin_id: &str) -> Result<(), String> {
        self.save_active_skin_impl(skin_id, crate::pang_pet_home::now_ms())
    }

    /// 云端同步入口：把合并结果里的皮肤偏好连同其时间戳一起落盘，
    /// 保证双方按同一份配置收敛（时间戳不能被「现在」覆盖）。
    pub fn save_active_skin_synced(&self, skin_id: &str, updated_at: u64) -> Result<(), String> {
        self.save_active_skin_impl(skin_id, updated_at)
    }

    fn save_active_skin_impl(&self, skin_id: &str, updated_at: u64) -> Result<(), String> {
        // 保存前确认皮肤存在，避免启动时持久回退。
        if self.find_skin_path(skin_id).is_err() {
            return Err(format!("皮肤不存在: {skin_id}"));
        }
        let state_dir = self.pets_root.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(state_dir).map_err(|e| format!("创建皮肤状态目录失败: {e}"))?;
        let state_file = state_dir.join("state.json");

        // 仅更新 active_skin，保留 state.json 中其他用户设置。
        let mut state: serde_json::Value = if state_file.exists() {
            fs::read_to_string(&state_file)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| serde_json::json!({}))
        } else {
            serde_json::json!({})
        };

        state["active_skin"] = serde_json::json!(skin_id);
        state["active_skin_updated_at"] = serde_json::json!(updated_at);
        let content = serde_json::to_string_pretty(&state)
            .map_err(|e| format!("序列化 state.json 失败: {e}"))?;

        // 同目录临时文件 + persist，确保崩溃时不会留下半份 JSON。
        let mut temp = tempfile::NamedTempFile::new_in(state_dir)
            .map_err(|e| format!("创建 state.json 临时文件失败: {e}"))?;
        temp.write_all(content.as_bytes())
            .map_err(|e| format!("写入 state.json 临时文件失败: {e}"))?;
        temp.as_file_mut()
            .sync_all()
            .map_err(|e| format!("同步 state.json 临时文件失败: {e}"))?;
        temp.persist(&state_file)
            .map_err(|e| format!("替换 state.json 失败: {}", e.error))?;
        Ok(())
    }
}

// ============================================================================
// 默认皮肤保证（fallback）
// ============================================================================

/// 获取默认 CSS 皮肤的完整 JSON（保证可用，不依赖磁盘文件）
pub fn default_css_skin_json() -> PetSkinJson {
    serde_json::from_str::<PetSkinJson>(include_str!("default_skin.json")).unwrap_or_else(|_| {
        PetSkinJson {
            id: "default".into(),
            name: "蓝胖子".into(),
            version: "1.0.0".into(),
            skin_type: "css".into(),
            sprite_version_number: None,
            author: "Pang".into(),
            description: "默认 CSS 绘制".into(),
            frame_w: None,
            frame_h: None,
            frames_per_row: None,
            spritesheet: "sprites.webp".into(),
            animations: BTreeMap::new(),
        }
    })
}

/// 按 OpenPets 官方行布局生成 Pang reaction 映射。
///
/// `duration_ms` 是整段动画时长，因此 fps = 帧数 / 动画秒数。
/// V2 在末尾增加 gaze 行，但前九行动画与 V1 完全一致。
fn generate_openpets_animations(
    _version: OpenPetsSpriteVersion,
) -> BTreeMap<String, AnimationConfig> {
    let mut map = BTreeMap::new();
    let animation = |row: u32, frame_count: u32, duration_ms: u32| {
        let first = row * 8;
        AnimationConfig::Sprite(SpriteAnimation {
            frames: (first..first + frame_count).collect(),
            fps: f64::from(frame_count) * 1000.0 / f64::from(duration_ms),
            repeat: "loop".to_string(),
        })
    };

    let idle = animation(0, 6, 5500);
    let waving = animation(3, 4, 700);
    let jumping = animation(4, 5, 840);
    let failed = animation(5, 8, 1220);
    let waiting = animation(6, 6, 1010);
    let running = animation(7, 6, 820);
    let review = animation(8, 6, 1030);

    map.insert("idle".into(), idle);
    map.insert("waving".into(), waving);
    map.insert("listening".into(), waiting.clone());
    map.insert("sleepy".into(), waiting);
    map.insert("thinking".into(), review);
    map.insert("speaking".into(), running.clone());
    map.insert("walking".into(), running);
    map.insert("happy".into(), jumping.clone());
    map.insert("success".into(), jumping);
    map.insert("error".into(), failed);
    map
}

/// 未声明布局的 Pang sprite 皮肤只显示首帧，避免误猜网格产生空帧闪烁。
fn generate_static_fallback_animations() -> BTreeMap<String, AnimationConfig> {
    [
        "idle",
        "waving",
        "listening",
        "sleepy",
        "thinking",
        "speaking",
        "happy",
        "success",
        "error",
    ]
    .into_iter()
    .map(|reaction| {
        (
            reaction.to_string(),
            AnimationConfig::Sprite(SpriteAnimation {
                frames: vec![0],
                fps: 1.0,
                repeat: "loop".to_string(),
            }),
        )
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_vp8l(path: &Path, width: u32, height: u32) {
        let mut bytes = Vec::from(&b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0"[..]);
        let dimensions = (width - 1) | ((height - 1) << 14);
        bytes.push(0x2f);
        bytes.extend_from_slice(&dimensions.to_le_bytes());
        fs::write(path, bytes).unwrap();
    }

    fn sprite(animation: &AnimationConfig) -> &SpriteAnimation {
        let AnimationConfig::Sprite(animation) = animation else {
            panic!("动画必须是 sprite 类型");
        };
        animation
    }

    #[test]
    fn infers_codex_desktop_frame_height() {
        assert_eq!(infer_frame_height(1872, 192, 8), 208);
    }

    /// pet.json 里的 spritesheet 允许带目录前缀，且必须同时兼容
    /// POSIX 与 Windows 两种分隔符（后者在只切 `/` 时会整个当文件名）。
    #[test]
    fn spritesheet_takes_file_name_from_both_separators() {
        let parse = |path: &str| {
            serde_json::from_value::<PetSkinJson>(serde_json::json!({
                "id": "s",
                "type": "sprite",
                "spritesheet": path
            }))
            .unwrap()
            .spritesheet
        };

        assert_eq!(parse("assets/spritesheet.webp"), "spritesheet.webp");
        assert_eq!(parse("assets\\Spritesheet.webp"), "Spritesheet.webp");
        assert_eq!(parse("sprites.webp"), "sprites.webp");
    }

    /// Linux 文件系统区分大小写：皮肤包实际叫 `Sprites.Webp` 时，
    /// 按 `sprites.webp` 也应回退命中（macOS/Windows 上不会丢）。
    #[test]
    fn scan_ignore_case_finds_differently_cased_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Sprites.Webp"), b"x").unwrap();
        fs::write(dir.path().join("notes.txt"), b"x").unwrap();

        let found = scan_ignore_case(dir.path(), Some("sprites.webp")).unwrap();
        assert_eq!(found.file_name().unwrap().to_string_lossy(), "Sprites.Webp");
        assert!(scan_ignore_case(dir.path(), Some("missing.webp")).is_none());
    }

    #[test]
    fn probes_vp8l_dimensions_from_spec_offsets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spritesheet.webp");
        write_vp8l(&path, 1536, 1872);

        assert_eq!(image_probe::probe(&path), Some((1536, 1872)));
    }

    #[test]
    fn openpets_animations_follow_official_rows_without_padding() {
        let animations = generate_openpets_animations(OpenPetsSpriteVersion::V1);
        assert_eq!(sprite(&animations["idle"]).frames, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(sprite(&animations["waving"]).frames, vec![24, 25, 26, 27]);
        assert_eq!(
            sprite(&animations["thinking"]).frames,
            vec![64, 65, 66, 67, 68, 69]
        );
        for animation in animations.values() {
            let animation = sprite(animation);
            assert!(animation.frames.iter().all(|frame| {
                !matches!(frame, 6 | 7 | 28..=31 | 37..=39 | 54..=55 | 62..=63 | 70..=71)
            }));
        }
    }

    #[test]
    fn detects_openpets_v1_and_v2_manifests() {
        let v1 = serde_json::json!({
            "id": "v1",
            "displayName": "V1",
            "spritesheetPath": "spritesheet.webp"
        });
        let v2 = serde_json::json!({
            "id": "v2",
            "displayName": "V2",
            "spriteVersionNumber": 2,
            "spritesheetPath": "spritesheet.webp"
        });

        assert_eq!(
            detect_openpets_version(&v1).unwrap(),
            Some(OpenPetsSpriteVersion::V1)
        );
        assert_eq!(
            detect_openpets_version(&v2).unwrap(),
            Some(OpenPetsSpriteVersion::V2)
        );
    }

    #[test]
    fn loads_openpets_v2_with_official_grid() {
        let dir = tempfile::tempdir().unwrap();
        let pets_root = dir.path().join("pets");
        let skin_dir = pets_root.join("downloaded").join("v2");
        fs::create_dir_all(&skin_dir).unwrap();
        fs::write(
            skin_dir.join("pet.json"),
            r#"{
                "id":"v2",
                "displayName":"V2",
                "spriteVersionNumber":2,
                "spritesheetPath":"spritesheet.webp"
            }"#,
        )
        .unwrap();
        write_vp8l(&skin_dir.join("spritesheet.webp"), 1536, 2288);

        let skin = SkinManager::new(pets_root).load_skin("v2").unwrap();
        assert_eq!(skin.sprite_version_number, Some(2));
        assert_eq!(skin.frame_w, Some(192));
        assert_eq!(skin.frame_h, Some(208));
        assert_eq!(skin.frames_per_row, Some(8));
        assert_eq!(
            sprite(&skin.animations["thinking"]).frames,
            vec![64, 65, 66, 67, 68, 69]
        );
    }

    #[test]
    fn loads_openpets_v1_with_source_animation_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let pets_root = dir.path().join("pets");
        let skin_dir = pets_root.join("custom").join("tom-lizard");
        fs::create_dir_all(&skin_dir).unwrap();
        fs::write(
            skin_dir.join("pet.json"),
            r#"{
                "id":"tom-lizard",
                "displayName":"Tom Lizard",
                "description":"A cheerful green clay-toy lizard pet.",
                "spritesheetPath":"spritesheet.webp",
                "frame":{"width":192,"height":208},
                "sheet":{"columns":8,"rows":9,"width":1536,"height":1872},
                "defaultScale":0.8,
                "animations":{
                    "idle":{"row":0,"frames":6,"fps":6,"loop":true},
                    "running-right":{"row":1,"frames":8,"fps":10,"loop":true},
                    "running-left":{"row":2,"frames":8,"fps":10,"loop":true},
                    "waving":{"row":3,"frames":4,"fps":8,"loop":false},
                    "jumping":{"row":4,"frames":5,"fps":10,"loop":false},
                    "failed":{"row":5,"frames":8,"fps":8,"loop":false},
                    "waiting":{"row":6,"frames":6,"fps":6,"loop":true},
                    "running":{"row":7,"frames":6,"fps":10,"loop":true},
                    "review":{"row":8,"frames":6,"fps":6,"loop":false}
                }
            }"#,
        )
        .unwrap();
        write_vp8l(&skin_dir.join("spritesheet.webp"), 1536, 1872);

        let manager = SkinManager::new(pets_root);
        assert_eq!(manager.list_skins()[0].id, "tom-lizard");

        let skin = manager.load_skin("tom-lizard").unwrap();
        assert_eq!(skin.name, "Tom Lizard");
        assert_eq!(skin.sprite_version_number, None);
        assert_eq!(skin.frame_w, Some(192));
        assert_eq!(skin.frame_h, Some(208));
        assert_eq!(skin.frames_per_row, Some(8));
        assert_eq!(
            sprite(&skin.animations["idle"]).frames,
            vec![0, 1, 2, 3, 4, 5]
        );
        assert_eq!(
            sprite(&skin.animations["waving"]).frames,
            vec![24, 25, 26, 27]
        );
        assert_eq!(sprite(&skin.animations["waving"]).fps, 8.0);
        assert_eq!(sprite(&skin.animations["waving"]).repeat, "once");
        assert_eq!(
            sprite(&skin.animations["walking"]).frames,
            vec![56, 57, 58, 59, 60, 61]
        );
        assert_eq!(sprite(&skin.animations["walking"]).fps, 10.0);
        assert_eq!(
            sprite(&skin.animations["thinking"]).frames,
            vec![64, 65, 66, 67, 68, 69]
        );
        assert_eq!(sprite(&skin.animations["thinking"]).repeat, "once");
        assert_eq!(
            sprite(&skin.animations["running-right"]).frames,
            vec![8, 9, 10, 11, 12, 13, 14, 15]
        );
    }

    #[test]
    fn loads_image_set_from_downloaded() {
        let dir = tempfile::tempdir().unwrap();
        let pets_root = dir.path().join("pets");
        let skin_dir = pets_root.join("downloaded").join("image-pet");
        fs::create_dir_all(skin_dir.join("assets")).unwrap();
        fs::write(skin_dir.join("assets/front.png"), b"image").unwrap();
        fs::write(
            skin_dir.join("pet.json"),
            r#"{
                "id":"image-pet",
                "name":"Image Pet",
                "type":"image-set",
                "animations":{"idle":{"image":"assets/front.png","class":"image-breathe"}}
            }"#,
        )
        .unwrap();

        let manager = SkinManager::new(pets_root);
        let skin = manager.load_skin("image-pet").unwrap();
        assert_eq!(skin.skin_type, "image-set");
        assert_eq!(skin.frame_w, Some(192));
        assert_eq!(skin.frame_h, Some(208));
        assert!(matches!(
            &skin.animations["idle"],
            AnimationConfig::Image(image) if image.image == "assets/front.png"
        ));
        assert_eq!(manager.list_skins()[0].source, "downloaded");
    }

    #[test]
    fn persists_and_restores_active_skin_without_losing_other_state() {
        let dir = tempfile::tempdir().unwrap();
        let pets_root = dir.path().join("pets");
        let skin_dir = pets_root.join("builtin").join("default");
        fs::create_dir_all(&skin_dir).unwrap();
        fs::write(
            skin_dir.join("pet.json"),
            r#"{"id":"default","name":"蓝胖子","type":"css"}"#,
        )
        .unwrap();
        fs::write(dir.path().join("state.json"), r#"{"scale":1.25}"#).unwrap();

        let manager = SkinManager::new(pets_root);
        manager.save_active_skin("default").unwrap();

        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("state.json")).unwrap())
                .unwrap();
        assert_eq!(state["active_skin"], "default");
        assert_eq!(state["scale"], 1.25);
        assert_eq!(manager.load_active_skin().unwrap().id, "default");
    }
}
