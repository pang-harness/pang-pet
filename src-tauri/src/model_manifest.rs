// manifest.json 版本清单管理模块
// 管理 ~/.pang-pet/sherpa-models/manifest.json 和 ~/.pang/models/manifest.json
//
// 职责：
// - 加载 / 原子保存 manifest.json
// - 通过 manifest 的 active 字段解析模型路径（替代硬编码 dir_name）
// - 注册新版本、切换活跃版本、清理旧版本

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::model_manager::ModelGroup;

// ---------------------------------------------------------------------------
// 数据结构
// ---------------------------------------------------------------------------

/// 版本清单根结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub models: HashMap<String, ModelEntry>,
    #[serde(default)]
    pub mirrors: Vec<MirrorRef>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            schema_version: 1,
            updated_at: String::new(),
            models: HashMap::new(),
            mirrors: Vec::new(),
        }
    }
}

/// 单个模型的清单条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    pub name: String,
    pub group: ModelGroup,
    pub source: ModelSource,
    pub active: String,
    #[serde(default)]
    pub revisions: HashMap<String, Revision>,
}

/// 模型下载来源
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSource {
    pub url: String,
    #[serde(rename = "type")]
    pub source_type: String,
    #[serde(default)]
    pub release_tag: String,
}

/// 单个版本的具体信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Revision {
    pub pang_revision: u32,
    #[serde(default)]
    pub upstream_version: String,
    #[serde(default)]
    pub downloaded_at: String,
    #[serde(default)]
    pub archive_sha256: Option<String>,
    pub files: Vec<FileEntry>,
    #[serde(default)]
    pub compatibility: Compatibility,
    pub status: String,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub pinned: bool,
}

/// 版本内的文件条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// 兼容性声明
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Compatibility {
    #[serde(default)]
    pub pang_pet_min: String,
    #[serde(default)]
    pub pang_server_min: String,
    #[serde(default)]
    pub sherpa_onnx_min: String,
    #[serde(default)]
    pub notes: String,
}

/// 镜像引用：声明可从另一个 manifest 目录复用模型
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorRef {
    pub path: String,
    pub models: Vec<String>,
}

// ---------------------------------------------------------------------------
// 公共 API
// ---------------------------------------------------------------------------

/// 加载 manifest.json；不存在时返回空清单。
pub fn load_manifest(root: &Path) -> Result<Manifest> {
    let manifest_path = root.join("manifest.json");
    if !manifest_path.exists() {
        return Ok(Manifest::default());
    }
    let content = fs::read_to_string(&manifest_path)
        .with_context(|| format!("读取 manifest 失败: {}", manifest_path.display()))?;
    let manifest: Manifest = serde_json::from_str(&content)
        .with_context(|| format!("解析 manifest 失败: {}", manifest_path.display()))?;
    Ok(manifest)
}

/// 原子保存 manifest.json（tempfile + rename）。
pub fn save_manifest(root: &Path, manifest: &Manifest) -> Result<()> {
    fs::create_dir_all(root).context("创建模型目录失败")?;
    let manifest_path = root.join("manifest.json");
    let mut tmp = tempfile::NamedTempFile::new_in(root)
        .context("创建临时 manifest 文件失败")?;
    let json = serde_json::to_vec_pretty(manifest)
        .context("序列化 manifest 失败")?;
    std::io::Write::write_all(&mut tmp, &json)
        .context("写入临时 manifest 失败")?;
    tmp.persist(&manifest_path)
        .map_err(|e| anyhow!("持久化 manifest 失败: {}", e.error))?;
    Ok(())
}

/// 获取指定模型的活跃版本完整路径。
/// 返回 `<root>/<model_id>/<active_revision>/`
pub fn get_active_path(root: &Path, model_id: &str) -> Option<PathBuf> {
    let manifest = load_manifest(root).ok()?;
    let entry = manifest.models.get(model_id)?;
    let active = &entry.active;
    if active.is_empty() {
        return None;
    }
    let path = root.join(model_id).join(active);
    if path.is_dir() {
        Some(path)
    } else {
        None
    }
}

/// 获取指定模型 + 活跃版本的路径（不检查目录是否存在）。
pub fn get_active_path_unchecked(root: &Path, model_id: &str) -> Option<PathBuf> {
    let manifest = load_manifest(root).ok()?;
    let entry = manifest.models.get(model_id)?;
    if entry.active.is_empty() {
        return None;
    }
    Some(root.join(model_id).join(&entry.active))
}

/// 获取指定模型某个版本的路径。
pub fn get_model_revision_path(root: &Path, model_id: &str, revision: &str) -> PathBuf {
    root.join(model_id).join(revision)
}

/// 检查模型是否已存在且验证通过（读 manifest.verified 字段）。
pub fn is_model_ready(root: &Path, model_id: &str) -> bool {
    let Ok(manifest) = load_manifest(root) else {
        return false;
    };
    let Some(entry) = manifest.models.get(model_id) else {
        return false;
    };
    let Some(revision) = entry.revisions.get(&entry.active) else {
        return false;
    };
    revision.verified
}

/// 注册新版本：
/// - 将旧 active 状态改为 "retained"
/// - 新版本状态设为 "active"，verified = true
/// - 更新 model.active 字段
/// - 清理超出保留上限的旧版本
pub fn register_revision(
    _root: &Path,
    manifest: &mut Manifest,
    model_id: &str,
    revision: Revision,
) -> Result<()> {
    let entry = manifest
        .models
        .entry(model_id.to_string())
        .or_insert_with(|| {
            // 不应该走到这里，调用方应确保 model entry 已存在
            let name = crate::model_manager::catalog_model_name(model_id)
                .unwrap_or(model_id)
                .to_string();
            ModelEntry {
                name,
                group: ModelGroup::Optional,
                source: ModelSource {
                    url: String::new(),
                    source_type: "github-release".to_string(),
                    release_tag: String::new(),
                },
                active: String::new(),
                revisions: HashMap::new(),
            }
        });

    let version = format!(
        "{}-r{}",
        revision.upstream_version, revision.pang_revision
    );

    // 旧 active → retained
    if !entry.active.is_empty() {
        if let Some(old) = entry.revisions.get_mut(&entry.active) {
            if old.status == "active" {
                old.status = "retained".to_string();
            }
        }
    }

    // 注册新版本
    entry.active = version.clone();
    entry.revisions.insert(version, revision);

    Ok(())
}

/// 切换活跃版本。
pub fn switch_version(manifest: &mut Manifest, model_id: &str, revision: &str) -> Result<()> {
    let entry = manifest
        .models
        .get_mut(model_id)
        .ok_or_else(|| anyhow!("模型 {} 不在清单中", model_id))?;

    let target = entry
        .revisions
        .get(revision)
        .ok_or_else(|| anyhow!("版本 {} 不在模型 {} 中", revision, model_id))?;

    if target.status == "pending" {
        return Err(anyhow!("无法切换到下载中的版本 {}", revision));
    }

    // 旧 active → retained
    if !entry.active.is_empty() {
        if let Some(old) = entry.revisions.get_mut(&entry.active) {
            if old.status == "active" {
                old.status = "retained".to_string();
            }
        }
    }

    // 新版本 → active
    if let Some(new) = entry.revisions.get_mut(revision) {
        new.status = "active".to_string();
    }
    entry.active = revision.to_string();

    Ok(())
}

/// 清理超出保留上限（每模型最多 3 个 revision）的旧版本。
/// 删除其目录和 manifest 条目。active 和 pinned 版本不删。
pub fn cleanup_retained(root: &Path, manifest: &mut Manifest, model_id: &str) -> Result<()> {
    const MAX_REVISIONS: usize = 3;

    let Some(entry) = manifest.models.get_mut(model_id) else {
        return Ok(());
    };

    // 收集可清理的 retained 版本（非 active、非 pinned）
    let active = entry.active.clone();
    let pinned_count = entry.revisions.values().filter(|r| r.pinned).count();
    let mut candidates: Vec<(String, String)> = entry
        .revisions
        .iter()
        .filter(|(ver, rev)| {
            **ver != active && rev.status == "retained" && !rev.pinned
        })
        .map(|(ver, rev)| (ver.clone(), rev.downloaded_at.clone()))
        .collect();

    // 总版本数 = active(1) + retained + pinned
    let total = 1 + candidates.len() + pinned_count;
    if total <= MAX_REVISIONS {
        return Ok(());
    }

    // 按下载时间排序，删除最旧的
    candidates.sort_by(|a, b| a.1.cmp(&b.1));
    let to_remove = total - MAX_REVISIONS;

    for (ver, _) in candidates.iter().take(to_remove) {
        let dir = root.join(model_id).join(ver);
        if dir.exists() {
            fs::remove_dir_all(&dir)
                .unwrap_or_else(|e| crate::plog!("[manifest] 清理旧版本目录失败 {}: {}", dir.display(), e));
        }
        entry.revisions.remove(ver);
    }

    Ok(())
}

/// 列出所有模型的状态（从 manifest 中读取）。
pub fn list_models_from_manifest(root: &Path) -> Vec<crate::model_manager::ModelStatus> {
    let manifest = match load_manifest(root) {
        Ok(m) => m,
        Err(_) => return Vec::new(),
    };
    manifest
        .models
        .iter()
        .map(|(model_id, entry)| {
            let ready = if let Some(rev) = entry.revisions.get(&entry.active) {
                rev.verified
            } else {
                false
            };
            let size_bytes: u64 = entry
                .revisions
                .get(&entry.active)
                .map(|rev| rev.files.iter().map(|f| f.size).sum())
                .unwrap_or(0);
            crate::model_manager::ModelStatus {
                name: entry.name.clone(),
                group: entry.group,
                model_id: model_id.clone(),
                active_version: entry.active.clone(),
                ready,
                size_bytes,
            }
        })
        .collect()
}

/// 获取指定模型的版本列表。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRevisionInfo {
    pub revision: String,
    pub upstream_version: String,
    pub downloaded_at: String,
    pub status: String,
    pub verified: bool,
    pub pinned: bool,
}

pub fn get_model_revisions(root: &Path, model_id: &str) -> Result<Vec<ModelRevisionInfo>> {
    let manifest = load_manifest(root)?;
    let entry = manifest
        .models
        .get(model_id)
        .ok_or_else(|| anyhow!("模型 {} 不在清单中", model_id))?;

    Ok(entry
        .revisions
        .iter()
        .map(|(ver, rev)| ModelRevisionInfo {
            revision: ver.clone(),
            upstream_version: rev.upstream_version.clone(),
            downloaded_at: rev.downloaded_at.clone(),
            status: rev.status.clone(),
            verified: rev.verified,
            pinned: rev.pinned,
        })
        .collect())
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sherpa-models");
        fs::create_dir_all(&root).unwrap();
        (dir, root)
    }

    fn make_revision(status: &str, downloaded_at: &str) -> Revision {
        Revision {
            pang_revision: 1,
            upstream_version: "upstream".to_string(),
            downloaded_at: downloaded_at.to_string(),
            archive_sha256: None,
            files: vec![FileEntry {
                path: "model.onnx".to_string(),
                size: 100,
                sha256: "abc".to_string(),
            }],
            compatibility: Compatibility::default(),
            status: status.to_string(),
            verified: true,
            pinned: false,
        }
    }

    #[test]
    fn empty_root_gives_default_manifest() {
        let (_dir, root) = temp_root();
        let manifest = load_manifest(&root).unwrap();
        assert_eq!(manifest.schema_version, 1);
        assert!(manifest.models.is_empty());
    }

    #[test]
    fn save_and_load_roundtrip() {
        let (_dir, root) = temp_root();
        let mut manifest = Manifest::default();
        manifest.updated_at = "2026-01-01T00:00:00Z".to_string();

        save_manifest(&root, &manifest).unwrap();
        let loaded = load_manifest(&root).unwrap();

        assert_eq!(loaded.schema_version, 1);
        assert_eq!(loaded.updated_at, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn register_revision_makes_old_active_retained() {
        let (_dir, root) = temp_root();
        let mut manifest = Manifest::default();

        // 手动建一个 model entry
        manifest.models.insert(
            "test-model".to_string(),
            ModelEntry {
                name: "测试模型".to_string(),
                group: ModelGroup::Optional,
                source: ModelSource {
                    url: "https://example.com".to_string(),
                    source_type: "github-release".to_string(),
                    release_tag: "v1".to_string(),
                },
                active: "upstream-r1".to_string(),
                revisions: {
                    let mut m = HashMap::new();
                    m.insert("upstream-r1".to_string(), make_revision("active", "2026-01-01"));
                    m
                },
            },
        );

        // 注册新版本
        let rev2 = Revision {
            pang_revision: 2,
            upstream_version: "upstream".to_string(),
            downloaded_at: "2026-02-01".to_string(),
            ..make_revision("active", "2026-02-01")
        };
        register_revision(&root, &mut manifest, "test-model", rev2).unwrap();

        let entry = &manifest.models["test-model"];
        assert_eq!(entry.active, "upstream-r2");
        assert_eq!(entry.revisions["upstream-r1"].status, "retained");
        assert_eq!(entry.revisions["upstream-r2"].status, "active");
    }

    #[test]
    fn switch_version_updates_active() {
        let (_dir, root) = temp_root();
        let mut manifest = Manifest::default();
        manifest.models.insert(
            "test-model".to_string(),
            ModelEntry {
                name: "测试".to_string(),
                group: ModelGroup::Optional,
                source: ModelSource {
                    url: String::new(),
                    source_type: "github-release".to_string(),
                    release_tag: String::new(),
                },
                active: "upstream-r2".to_string(),
                revisions: {
                    let mut m = HashMap::new();
                    m.insert("upstream-r1".to_string(), make_revision("retained", "2026-01-01"));
                    m.insert("upstream-r2".to_string(), make_revision("active", "2026-02-01"));
                    m
                },
            },
        );

        switch_version(&mut manifest, "test-model", "upstream-r1").unwrap();

        let entry = &manifest.models["test-model"];
        assert_eq!(entry.active, "upstream-r1");
        assert_eq!(entry.revisions["upstream-r1"].status, "active");
        assert_eq!(entry.revisions["upstream-r2"].status, "retained");
    }

    #[test]
    fn switch_version_rejects_pending() {
        let (_dir, root) = temp_root();
        let mut manifest = Manifest::default();
        manifest.models.insert(
            "test-model".to_string(),
            ModelEntry {
                name: "测试".to_string(),
                group: ModelGroup::Optional,
                source: ModelSource {
                    url: String::new(),
                    source_type: "github-release".to_string(),
                    release_tag: String::new(),
                },
                active: "upstream-r1".to_string(),
                revisions: {
                    let mut m = HashMap::new();
                    m.insert("upstream-r1".to_string(), make_revision("active", "2026-01-01"));
                    m.insert(
                        "upstream-r2".to_string(),
                        {
                            let mut rev = make_revision("pending", "2026-02-01");
                            rev.verified = false;
                            rev
                        },
                    );
                    m
                },
            },
        );

        let result = switch_version(&mut manifest, "test-model", "upstream-r2");
        assert!(result.is_err());
    }

    #[test]
    fn cleanup_removes_oldest_retained() {
        let (_dir, root) = temp_root();
        let mut manifest = Manifest::default();

        // 创建 5 个版本，1 active + 4 retained
        let model_dir = root.join("test-model");
        let revisions: Vec<(String, Revision)> = (1..=5)
            .map(|i| {
                let ver = format!("upstream-r{}", i);
                let status = if i == 5 { "active" } else { "retained" };
                let rev = make_revision(status, &format!("2026-0{}-01", i));
                // 创建对应的空目录
                let rev_dir = model_dir.join(&ver);
                fs::create_dir_all(&rev_dir).unwrap();
                (ver, rev)
            })
            .collect();

        let mut rev_map: HashMap<String, Revision> = revisions.into_iter().collect();
        let active = "upstream-r5".to_string();

        manifest.models.insert(
            "test-model".to_string(),
            ModelEntry {
                name: "测试".to_string(),
                group: ModelGroup::Optional,
                source: ModelSource {
                    url: String::new(),
                    source_type: "github-release".to_string(),
                    release_tag: String::new(),
                },
                active: active.clone(),
                revisions: rev_map.clone(),
            },
        );

        cleanup_retained(&root, &mut manifest, "test-model").unwrap();

        let entry = &manifest.models["test-model"];
        // 保留 3 个：active (r5) + 2 个最新的 retained (r4, r3)
        assert_eq!(entry.revisions.len(), 3);
        assert!(entry.revisions.contains_key("upstream-r5")); // active
        assert!(!entry.revisions.contains_key("upstream-r1")); // 最旧，应被删除
        assert!(!entry.revisions.contains_key("upstream-r2")); // 第二旧，应被删除
    }

    #[test]
    fn get_active_path_returns_correct() {
        let (_dir, root) = temp_root();
        let model_dir = root.join("test-model").join("upstream-r1");
        fs::create_dir_all(&model_dir).unwrap();

        let manifest = Manifest {
            schema_version: 1,
            updated_at: String::new(),
            models: {
                let mut m = HashMap::new();
                m.insert(
                    "test-model".to_string(),
                    ModelEntry {
                        name: "测试".to_string(),
                        group: ModelGroup::Optional,
                        source: ModelSource {
                            url: String::new(),
                            source_type: "github-release".to_string(),
                            release_tag: String::new(),
                        },
                        active: "upstream-r1".to_string(),
                        revisions: {
                            let mut r = HashMap::new();
                            r.insert("upstream-r1".to_string(), make_revision("active", "2026-01-01"));
                            r
                        },
                    },
                );
                m
            },
            mirrors: Vec::new(),
        };
        save_manifest(&root, &manifest).unwrap();

        let path = get_active_path(&root, "test-model").unwrap();
        assert!(path.ends_with("test-model/upstream-r1"));
    }

    #[test]
    fn pinned_revision_not_cleaned() {
        let (_dir, root) = temp_root();
        let mut manifest = Manifest::default();
        let model_dir = root.join("test-model");

        let mut rev_map = HashMap::new();
        for i in 1..=5 {
            let ver = format!("upstream-r{}", i);
            let status = if i == 5 { "active" } else { "retained" };
            let mut rev = make_revision(status, &format!("2026-0{}-01", i));
            if i == 1 {
                rev.pinned = true; // r1 被钉住，不应被清理
            }
            let rev_dir = model_dir.join(&ver);
            fs::create_dir_all(&rev_dir).unwrap();
            rev_map.insert(ver, rev);
        }

        manifest.models.insert(
            "test-model".to_string(),
            ModelEntry {
                name: "测试".to_string(),
                group: ModelGroup::Optional,
                source: ModelSource {
                    url: String::new(),
                    source_type: "github-release".to_string(),
                    release_tag: String::new(),
                },
                active: "upstream-r5".to_string(),
                revisions: rev_map,
            },
        );

        cleanup_retained(&root, &mut manifest, "test-model").unwrap();

        let entry = &manifest.models["test-model"];
        assert!(entry.revisions.contains_key("upstream-r1")); // pinned, 应保留
        assert_eq!(entry.revisions.len(), 3); // r5(active) + r1(pinned) + 1 retained
    }
}