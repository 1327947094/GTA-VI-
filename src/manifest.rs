//! Builds the filtered recognition manifest handed to the unmodified worker.
//!
//! VeyraSub enables the four known GameSub packs — radio, music, NPC and the
//! unified police pack — and drops any unknown ids. Every path is rewritten
//! relative to the raw manifest's directory. The worker's `load_resources`
//! resolves relative paths against *its own* manifest directory, so turning
//! them absolute is what lets the filtered copy live under
//! `runtime/manifests/`.

use crate::bail;
use crate::config::RegionKey;
use crate::error::{Context, Result};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const ALLOWED_IDS: [&str; 4] = ["radio", "music", "npc", "police_unified"];
pub const DEFAULT_RELATIVE_SOURCE: &str = "data/GameSub/.distribution/resources.json";
pub const FILTERED_RELATIVE_OUTPUT: &str = "runtime/manifests/veyrasub-resources.json";

/// Resource fields whose string values are filesystem paths. `config` is only
/// a path when it is a string; as an object it is an inline engine config and
/// must be preserved untouched. `subtitles` maps locale names to paths (or is
/// a single path string in older manifests).
const PATH_FIELDS: [&str; 12] = [
    "database",
    "index",
    "conversations",
    "track_index",
    "templates",
    "spectral_templates",
    "police_metadata",
    "references",
    "police_reset_audio",
    "mission_lyrics",
    "config",
    "subtitles",
];

#[derive(Clone, Debug)]
pub struct FilteredManifest {
    /// Path of the filtered manifest written for the worker.
    pub path: PathBuf,
    /// Raw manifest it was derived from.
    pub source: PathBuf,
    /// Ids of kept entries whose `enabled` is not false.
    pub enabled: Vec<String>,
    /// Ids removed by the filter (unknown resource ids only).
    pub excluded: Vec<String>,
}

impl FilteredManifest {
    pub fn expected_resources(&self) -> u32 {
        self.enabled.len() as u32
    }
}

/// First default raw manifest that exists, trying both the app directory and
/// the installation root (the executable lives in `<root>/bin`). Looking next
/// to the executable matters for `--app-dir` overrides such as test fixtures
/// while the data still lives in the shipped tree.
pub fn default_source(app_dir: &Path) -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = vec![app_dir.to_path_buf()];
    if let Some(parent) = app_dir.parent() {
        roots.push(parent.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                roots.push(parent.to_path_buf());
                if let Some(grandparent) = parent.parent() {
                    roots.push(grandparent.to_path_buf());
                }
            }
        }
    }
    roots
        .into_iter()
        .map(|root| root.join(DEFAULT_RELATIVE_SOURCE))
        .find(|candidate| candidate.is_file())
}

/// Parse, filter and rewrite a raw resource manifest in memory.
/// Returns `(filtered_document, excluded_ids, enabled_ids)`.
pub fn filter_document(document: &Value, base_dir: &Path) -> Result<(Value, Vec<String>, Vec<String>)> {
    filter_document_with_selection(document, base_dir, None)
}

fn filter_document_with_selection(
    document: &Value,
    base_dir: &Path,
    selected: Option<&[RegionKey]>,
) -> Result<(Value, Vec<String>, Vec<String>)> {
    let Some(root) = document.as_object() else {
        bail!("识别资源清单顶层必须是 JSON 对象");
    };
    if document.get("version").and_then(Value::as_i64) != Some(1) {
        bail!("识别资源清单要求 version=1（实际为 {:?}）", root.get("version"));
    }
    let Some(rows) = document.get("resources").and_then(Value::as_array) else {
        bail!("识别资源清单缺少 resources[] 数组");
    };

    let mut kept: Vec<Value> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();
    let mut enabled: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let selected_ids: Option<Vec<&'static str>> =
        selected.map(|keys| keys.iter().map(|key| key.resource_id()).collect());

    for (index, row) in rows.iter().enumerate() {
        let Some(object) = row.as_object() else {
            bail!("识别资源清单 resources[{index}] 必须是对象");
        };
        let Some(id) = object.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
            bail!("识别资源清单 resources[{index}] 缺少非空 id");
        };
        if seen.iter().any(|other| other == id) {
            bail!("识别资源清单中资源 id 重复：{id}");
        }
        seen.push(id.to_string());

        if let Some(flag) = object.get("enabled") {
            if !flag.is_boolean() {
                bail!("识别资源 {id} 的 enabled 必须是布尔值");
            }
        }

        let known = match &selected_ids {
            Some(ids) => ids.contains(&id),
            None => ALLOWED_IDS.contains(&id),
        };
        if !known {
            excluded.push(id.to_string());
            continue;
        }
        // A category-selected manifest only carries enabled resources: the
        // worker's loader is not asked to skip disabled ones, and a disabled
        // category must not keep its resource files open.
        if selected_ids.is_some()
            && !object.get("enabled").and_then(Value::as_bool).unwrap_or(true)
        {
            excluded.push(id.to_string());
            continue;
        }

        let mut cleaned: Map<String, Value> = object.clone();
        for field in PATH_FIELDS {
            let Some(value) = cleaned.get_mut(field) else { continue };
            if field == "config" && !value.is_string() {
                // Inline engine configuration, not a path.
                continue;
            }
            absolutize_paths(value, base_dir);
        }

        let is_enabled = cleaned.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        if is_enabled {
            enabled.push(id.to_string());
        }
        kept.push(Value::Object(cleaned));
    }

    if kept.is_empty() {
        bail!(
            "过滤后的清单没有任何可用资源（需要 {} 中的至少一个）",
            match &selected_ids {
                Some(ids) => ids.join(" / "),
                None => ALLOWED_IDS.join(" / "),
            }
        );
    }
    if enabled.is_empty() {
        bail!(
            "过滤后的清单没有已启用的资源（{} 均为 enabled=false）",
            match &selected_ids {
                Some(ids) => ids.join(" / "),
                None => ALLOWED_IDS.join(" / "),
            }
        );
    }

    let mut output = root.clone();
    output.insert("version".into(), Value::from(1));
    output.insert("resources".into(), Value::Array(kept));
    Ok((Value::Object(output), excluded, enabled))
}

/// Recursively turn relative path strings in a path-bearing field into
/// absolute paths based at the original manifest's directory. Untouched
/// fields (backend, priority, revision, enabled, ...) keep their values.
fn absolutize_paths(value: &mut Value, base_dir: &Path) {
    match value {
        Value::String(text) => {
            if text.trim().is_empty() {
                return;
            }
            let path = Path::new(text);
            if !path.is_absolute() {
                // Rebuild through components so `radio/tracks.sqlite` becomes
                // `...\\radio\\tracks.sqlite` on Windows instead of a mixed
                // separator string.
                let mut full = base_dir.to_path_buf();
                for component in path.components() {
                    match component {
                        Component::CurDir => {}
                        Component::ParentDir => full.push(".."),
                        Component::Normal(part) => full.push(part),
                        other => full.push(other.as_os_str()),
                    }
                }
                *text = full.to_string_lossy().into_owned();
            }
        }
        Value::Array(items) => {
            for item in items {
                absolutize_paths(item, base_dir);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                absolutize_paths(item, base_dir);
            }
        }
        _ => {}
    }
}

/// Directory whose relative paths a raw manifest resolves against: the parent
/// of `.distribution` when the manifest lives in that folder (the GameSub
/// root), otherwise the manifest's own directory.
pub fn resource_base_dir(manifest: &Path) -> Option<PathBuf> {
    let manifest_dir = manifest.parent()?;
    let in_distribution = manifest_dir
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(".distribution"));
    if in_distribution {
        Some(manifest_dir.parent().unwrap_or(manifest_dir).to_path_buf())
    } else {
        Some(manifest_dir.to_path_buf())
    }
}

/// Read `source`, keep radio/music/npc/police_unified with absolute paths and
/// write the result to `output`. The output is written atomically through a
/// sibling temporary file so a worker never sees a half-written manifest.
#[cfg_attr(not(test), allow(dead_code))]
pub fn prepare(source: &Path, output: &Path) -> Result<FilteredManifest> {
    prepare_with(source, output, None)
}

/// Like [`prepare`] but keeps only the categories selected by `enabled_kinds`
/// (for example `[Talk, Npc]` keeps `radio` and `npc`). Resources whose
/// category is unselected, unknown packs, and rows with `enabled: false` are
/// all dropped and reported in `excluded`; at least one selected resource must
/// remain enabled or this returns an error.
pub fn prepare_selected(source: &Path, output: &Path, selected: &[RegionKey]) -> Result<FilteredManifest> {
    prepare_with(source, output, Some(selected))
}

fn prepare_with(source: &Path, output: &Path, selected: Option<&[RegionKey]>) -> Result<FilteredManifest> {
    let source_abs = std::path::absolute(source)
        .with_context(|| format!("无法解析资源清单路径：{}", source.display()))?;
    let text = fs::read_to_string(&source_abs)
        .with_context(|| format!("读取识别资源清单失败：{}", source_abs.display()))?;
    let document: Value = serde_json::from_str(&text)
        .with_context(|| format!("识别资源清单不是有效 JSON：{}", source_abs.display()))?;
    // The GameSub data layout keeps the raw manifest in `.distribution/`
    // while the resources themselves live one level higher in `data/GameSub`
    // (`radio/`, `music/`, `npc/`, `police/`, ...). Relative paths are therefore rooted
    // at `.distribution`'s parent. A manifest kept directly in the resource
    // root (the other upstream layout) uses its own parent.
    let base_dir = resource_base_dir(&source_abs)
        .ok_or_else(|| crate::error::Error::msg(format!("资源清单没有父目录：{}", source_abs.display())))?;
    let (filtered, excluded, enabled) = filter_document_with_selection(&document, &base_dir, selected)?;

    let parent = output
        .parent()
        .ok_or_else(|| crate::error::Error::msg(format!("无效的过滤清单输出路径：{}", output.display())))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("无法创建过滤清单目录：{}", parent.display()))?;
    let body = serde_json::to_string_pretty(&filtered).context("序列化过滤清单失败")? + "\n";
    let tmp = output.with_extension("json.tmp");
    fs::write(&tmp, body.as_bytes())
        .with_context(|| format!("写入过滤清单临时文件失败：{}", tmp.display()))?;
    fs::rename(&tmp, output)
        .with_context(|| format!("替换过滤清单失败：{}", output.display()))?;

    Ok(FilteredManifest {
        path: output.to_path_buf(),
        source: source_abs,
        enabled,
        excluded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "veyrasub-manifest-{tag}-{}-{nanos}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The police row as shipped by the prepared GameSub data. All paths are
    /// relative to the directory holding the raw manifest.
    fn sample_police_row() -> Value {
        json!({
            "id": "police_unified", "enabled": true, "backend": "police_unified",
            "database": "police/unified.sqlite",
            "index": "police/track.index.json", "track_index": "police/track-postings.index.json",
            "templates": "police/dct.templates.json", "spectral_templates": "police/spectral.templates.json",
            "subtitles": {
                "zh-Hans": "police/unified.subtitles.zh-Hans.sqlite",
                "default": "police/unified.subtitles.zh-Hans.sqlite"
            },
            "config": "police/engine.json", "police_metadata": "police/metadata.sqlite"
        })
    }

    fn sample_document() -> Value {
        let mut document = json!({
            "version": 1,
            "generator": "test",
            "resources": [
                {
                    "id": "radio", "enabled": true, "revision": "r1", "backend": "compact", "priority": 30,
                    "database": "radio/tracks.sqlite",
                    "subtitles": {"zh-Hans": "radio/subtitles.zh-Hans.sqlite", "default": "radio/subtitles.zh-Hans.sqlite"},
                    "config": "radio/engine.json",
                    "index": "radio/postings.index.json"
                },
                {
                    "id": "npc", "enabled": true, "revision": "r2", "backend": "compact", "priority": 20,
                    "database": "npc/fingerprints.sqlite",
                    "subtitles": {"zh-Hans": "npc/subtitles.zh-Hans.sqlite", "default": "npc/subtitles.zh-Hans.sqlite"},
                    "config": {"window": 2.5, "label": "npc"},
                    "conversations": "npc/conversations.json",
                    "index": "npc/npc.postings.index.json"
                },
                {
                    "id": "music", "enabled": true, "backend": "compact", "priority": 10,
                    "database": "music/tracks.sqlite",
                    "subtitles": "music/subtitles.zh-Hans.sqlite",
                    "config": {"rate": 22050},
                    "index": "music/postings.index.json"
                }
            ]
        });
        document["resources"].as_array_mut().unwrap().push(sample_police_row());
        document
    }

    #[test]
    fn keeps_all_four_allowed_resources_and_absolute_paths() {
        let base = Path::new(r"D:\data\GameSub\.distribution");
        let (filtered, excluded, enabled) = filter_document(&sample_document(), base).unwrap();
        assert_eq!(filtered["version"], 1);
        assert_eq!(filtered["generator"], "test");
        assert!(excluded.is_empty(), "no known resource id may be dropped: {excluded:?}");
        assert_eq!(enabled, vec!["radio", "npc", "music", "police_unified"]);
        let rows = filtered["resources"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["id"], "radio");
        assert_eq!(rows[0]["database"], r"D:\data\GameSub\.distribution\radio\tracks.sqlite");
        assert_eq!(rows[0]["index"], r"D:\data\GameSub\.distribution\radio\postings.index.json");
        assert_eq!(rows[0]["config"], r"D:\data\GameSub\.distribution\radio\engine.json");
        assert_eq!(rows[0]["subtitles"]["zh-Hans"], r"D:\data\GameSub\.distribution\radio\subtitles.zh-Hans.sqlite");
        // Untouched fields survive.
        assert_eq!(rows[0]["enabled"], true);
        assert_eq!(rows[0]["priority"], 30);
        assert_eq!(rows[0]["revision"], "r1");
        assert_eq!(rows[0]["backend"], "compact");
        // Inline config object must not be path-rewritten.
        assert_eq!(rows[1]["config"], json!({"window": 2.5, "label": "npc"}));
        assert_eq!(rows[1]["conversations"], r"D:\data\GameSub\.distribution\npc\conversations.json");
        // A plain string subtitles field is rewritten as well.
        assert_eq!(rows[2]["subtitles"], r"D:\data\GameSub\.distribution\music\subtitles.zh-Hans.sqlite");

        // The unified police row survives together with all of its path fields.
        let police = &rows[3];
        assert_eq!(police["id"], "police_unified");
        assert_eq!(police["enabled"], true);
        assert_eq!(police["backend"], "police_unified");
        let prefix = r"D:\data\GameSub\.distribution\police";
        assert_eq!(police["database"], format!(r"{prefix}\unified.sqlite"));
        assert_eq!(police["index"], format!(r"{prefix}\track.index.json"));
        assert_eq!(police["track_index"], format!(r"{prefix}\track-postings.index.json"));
        assert_eq!(police["templates"], format!(r"{prefix}\dct.templates.json"));
        assert_eq!(police["spectral_templates"], format!(r"{prefix}\spectral.templates.json"));
        assert_eq!(police["config"], format!(r"{prefix}\engine.json"));
        assert_eq!(police["police_metadata"], format!(r"{prefix}\metadata.sqlite"));
        assert_eq!(police["subtitles"]["zh-Hans"], format!(r"{prefix}\unified.subtitles.zh-Hans.sqlite"));
        assert_eq!(police["subtitles"]["default"], format!(r"{prefix}\unified.subtitles.zh-Hans.sqlite"));
        for field in [
            "database",
            "index",
            "track_index",
            "templates",
            "spectral_templates",
            "config",
            "police_metadata",
        ] {
            assert!(
                Path::new(police[field].as_str().unwrap()).is_absolute(),
                "police {field} was not made absolute"
            );
        }
        for subtitle in police["subtitles"].as_object().unwrap().values() {
            assert!(Path::new(subtitle.as_str().unwrap()).is_absolute());
        }
        for row in rows {
            for field in ["database", "index"] {
                assert!(Path::new(row[field].as_str().unwrap()).is_absolute(), "{field} not absolute");
            }
        }
    }

    #[test]
    fn already_filtered_manifest_is_accepted() {
        let doc = json!({"version": 1, "resources": [
            {"id": "music", "enabled": true, "database": "music/tracks.sqlite", "subtitles": {"default": "m.sqlite"}, "index": "music/postings.index.json"},
            {"id": "radio", "enabled": true, "database": r"C:\already\radio\tracks.sqlite", "subtitles": {}, "index": r"C:\already\radio\postings.index.json"}
        ]});
        let base = Path::new(r"D:\data\GameSub\.distribution");
        let (filtered, excluded, enabled) = filter_document(&doc, base).unwrap();
        assert!(excluded.is_empty());
        assert_eq!(enabled, vec!["music", "radio"]);
        assert_eq!(filtered["resources"].as_array().unwrap().len(), 2);
        assert_eq!(filtered["resources"][0]["database"], r"D:\data\GameSub\.distribution\music\tracks.sqlite");
        // Already absolute paths stay unchanged.
        assert_eq!(filtered["resources"][1]["database"], r"C:\already\radio\tracks.sqlite");
    }

    #[test]
    fn disabled_entries_are_kept_but_not_counted_as_enabled() {
        let doc = json!({"version": 1, "resources": [
            {"id": "radio", "enabled": true, "database": "r.sqlite"},
            {"id": "npc", "enabled": false, "database": "n.sqlite"},
            {"id": "police_unified", "enabled": true, "database": "p.sqlite"},
            {"id": "future_pack", "enabled": true, "database": "f.sqlite"}
        ]});
        let (filtered, excluded, enabled) = filter_document(&doc, Path::new(r"D:\base")).unwrap();
        assert_eq!(excluded, vec!["future_pack"]);
        assert_eq!(enabled, vec!["radio", "police_unified"]);
        let rows = filtered["resources"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(filtered["resources"][1]["enabled"], false);
        assert_eq!(rows[2]["id"], "police_unified");
    }

    #[test]
    fn disabled_police_entry_stays_in_the_manifest_but_is_not_enabled() {
        let doc = json!({"version": 1, "resources": [
            {"id": "radio", "enabled": true, "database": "radio/tracks.sqlite"},
            {"id": "police_unified", "enabled": false, "database": "police/unified.sqlite"}
        ]});
        let (filtered, excluded, enabled) = filter_document(&doc, Path::new(r"D:\data\GameSub")).unwrap();
        assert!(excluded.is_empty());
        assert_eq!(enabled, vec!["radio"]);
        let rows = filtered["resources"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["id"], "police_unified");
        assert_eq!(rows[1]["enabled"], false);
        assert_eq!(rows[1]["database"], r"D:\data\GameSub\police\unified.sqlite");
    }

    #[test]
    fn police_unified_only_manifest_is_accepted_and_absolutized() {
        let document = json!({"version": 1, "resources": [sample_police_row()]});
        let (filtered, excluded, enabled) =
            filter_document(&document, Path::new(r"D:\data\GameSub")).unwrap();
        assert!(excluded.is_empty());
        assert_eq!(enabled, vec!["police_unified"]);
        let rows = filtered["resources"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let police = &rows[0];
        assert_eq!(police["database"], r"D:\data\GameSub\police\unified.sqlite");
        assert_eq!(police["index"], r"D:\data\GameSub\police\track.index.json");
        assert_eq!(police["track_index"], r"D:\data\GameSub\police\track-postings.index.json");
        assert_eq!(police["templates"], r"D:\data\GameSub\police\dct.templates.json");
        assert_eq!(police["spectral_templates"], r"D:\data\GameSub\police\spectral.templates.json");
        assert_eq!(police["config"], r"D:\data\GameSub\police\engine.json");
        assert_eq!(police["police_metadata"], r"D:\data\GameSub\police\metadata.sqlite");
        assert_eq!(
            police["subtitles"]["zh-Hans"],
            r"D:\data\GameSub\police\unified.subtitles.zh-Hans.sqlite"
        );
    }

    #[test]
    fn unknown_ids_are_filtered_while_the_four_known_ids_survive() {
        let mut document = sample_document();
        document["resources"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "experimental_pack", "enabled": true, "database": "x.sqlite"}));
        let (filtered, excluded, enabled) = filter_document(&document, Path::new(r"D:\data\GameSub")).unwrap();
        assert_eq!(excluded, vec!["experimental_pack"]);
        assert_eq!(enabled, vec!["radio", "npc", "music", "police_unified"]);
        assert_eq!(filtered["resources"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn bad_documents_are_rejected() {
        let base = Path::new(r"D:\base");
        assert!(filter_document(&json!([]), base).is_err());
        assert!(filter_document(&json!({"version": 2, "resources": []}), base).is_err());
        assert!(filter_document(&json!({"version": 1, "resources": [{"id": "radio", "enabled": "yes"}]}), base).is_err());
        // Only unknown ids: nothing usable remains after filtering.
        assert!(filter_document(&json!({"version": 1, "resources": [{"id": "unknown_pack", "enabled": true}]}), base).is_err());
        assert!(filter_document(&json!({"version": 1, "resources": [
            {"id": "radio", "enabled": false}, {"id": "npc", "enabled": false}
        ]}), base).is_err());
        assert!(filter_document(&json!({"version": 1, "resources": [
            {"id": "police_unified", "enabled": false}
        ]}), base).is_err());
        assert!(filter_document(&json!({"version": 1, "resources": [{"id": "radio"}, {"id": "radio"}]}), base).is_err());
    }

    #[test]
    fn prepare_writes_manifest_next_to_output() {
        let temp = TempDir::new("prepare");
        let source = temp.0.join("raw").join("resources.json");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, serde_json::to_string(&sample_document()).unwrap()).unwrap();
        let output = temp.0.join("runtime").join("manifests").join("veyrasub-resources.json");
        let info = prepare(&source, &output).unwrap();
        assert!(info.path.is_file());
        assert_eq!(info.expected_resources(), 4);
        assert!(info.excluded.is_empty());
        let written: Value = serde_json::from_str(&fs::read_to_string(&output).unwrap()).unwrap();
        assert_eq!(written["version"], 1);
        let ids: Vec<_> = written["resources"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["radio", "npc", "music", "police_unified"]);
        let database = written["resources"][0]["database"].as_str().unwrap();
        assert!(Path::new(database).is_absolute());
        let police_database = written["resources"][3]["database"].as_str().unwrap();
        assert!(Path::new(police_database).is_absolute());
        // Re-running over an existing output must cleanly replace it.
        let again = prepare(&source, &output).unwrap();
        assert_eq!(again.expected_resources(), 4);
    }

    #[test]
    fn distribution_manifest_resolves_against_data_game_sub_root() {
        // Mirrors the real layout: raw manifest in `.distribution/`, payload
        // under `data/GameSub/radio|music|npc`, so the base is GameSub itself.
        let temp = TempDir::new("distribution");
        let game_sub = temp.0.join("data").join("GameSub");
        let dist = game_sub.join(".distribution");
        fs::create_dir_all(&dist).unwrap();
        fs::create_dir_all(game_sub.join("radio")).unwrap();
        fs::write(game_sub.join("radio").join("tracks.sqlite"), b"db").unwrap();
        fs::write(game_sub.join("radio").join("postings.index.json"), b"{}").unwrap();
        let source = dist.join("resources.json");
        let doc = json!({"version": 1, "resources": [
            {"id": "radio", "enabled": true, "database": "radio/tracks.sqlite", "index": "radio/postings.index.json", "subtitles": {}}
        ]});
        fs::write(&source, serde_json::to_string(&doc).unwrap()).unwrap();
        let output = temp.0.join("runtime").join("manifests").join("veyrasub-resources.json");
        let info = prepare(&source, &output).unwrap();
        assert_eq!(info.expected_resources(), 1);
        let written: Value = serde_json::from_str(&fs::read_to_string(&output).unwrap()).unwrap();
        let database = written["resources"][0]["database"].as_str().unwrap();
        // Must resolve into data/GameSub/radio, not data/GameSub/.distribution/radio.
        let expected = game_sub.join("radio").join("tracks.sqlite");
        assert_eq!(Path::new(database), expected, "database path rooted at data/GameSub");
        assert!(Path::new(database).is_file(), "rewritten path must point at the real payload file");
        let index = written["resources"][0]["index"].as_str().unwrap();
        assert_eq!(Path::new(index), game_sub.join("radio").join("postings.index.json"));
    }

    fn write_sample_for_selected(tag: &str) -> (TempDir, PathBuf, PathBuf) {
        let temp = TempDir::new(tag);
        let source = temp.0.join("raw").join("resources.json");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, serde_json::to_string(&sample_document()).unwrap()).unwrap();
        let output = temp.0.join("runtime").join("manifests").join("veyrasub-resources.json");
        (temp, source, output)
    }

    #[test]
    fn prepare_selected_keeps_only_radio_and_npc_when_talk_and_npc_selected() {
        let (temp, source, output) = write_sample_for_selected("selected-two");
        let info = prepare_selected(&source, &output, &[RegionKey::Talk, RegionKey::Npc]).unwrap();
        assert_eq!(info.enabled, vec!["radio", "npc"]);
        assert_eq!(info.excluded, vec!["music", "police_unified"]);
        assert_eq!(info.expected_resources(), 2);
        assert!(info.path.is_file());
        let written: Value = serde_json::from_str(&fs::read_to_string(&output).unwrap()).unwrap();
        assert_eq!(written["version"], 1);
        assert_eq!(written["generator"], "test");
        let rows = written["resources"].as_array().unwrap();
        let ids: Vec<_> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["radio", "npc"]);
        assert!(rows.iter().all(|row| row["enabled"] == true));
        // Kept rows are the same shape with rewritten absolute paths.
        let base = temp.0.join("raw");
        let path_of = |row: &Value, field: &str| PathBuf::from(row[field].as_str().unwrap());
        assert_eq!(path_of(&rows[0], "database"), base.join("radio").join("tracks.sqlite"));
        assert_eq!(path_of(&rows[0], "index"), base.join("radio").join("postings.index.json"));
        assert_eq!(path_of(&rows[1], "conversations"), base.join("npc").join("conversations.json"));
        assert_eq!(rows[1]["config"], json!({"window": 2.5, "label": "npc"}));
        // A second run replaces the output cleanly.
        let again = prepare_selected(&source, &output, &[RegionKey::Music]).unwrap();
        assert_eq!(again.enabled, vec!["music"]);
        assert_eq!(again.excluded, vec!["radio", "npc", "police_unified"]);
        let ids: Vec<_> = fs::read_to_string(&output)
            .unwrap()
            .lines()
            .collect::<Vec<_>>()
            .join("\n")
            .parse::<Value>()
            .unwrap()["resources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["music"]);
        drop(temp);
    }

    #[test]
    fn prepare_selected_supports_police_and_all_four() {
        let (temp, source, output) = write_sample_for_selected("selected-police");
        let music = prepare_selected(&source, &output, &[RegionKey::Talk, RegionKey::Music]).unwrap();
        assert_eq!(music.enabled, vec!["radio", "music"]);
        assert_eq!(music.excluded, vec!["npc", "police_unified"]);
        let info = prepare_selected(&source, &output, &[RegionKey::Police]).unwrap();
        assert_eq!(info.enabled, vec!["police_unified"]);
        assert_eq!(info.excluded, vec!["radio", "npc", "music"]);
        let written: Value = serde_json::from_str(&fs::read_to_string(&output).unwrap()).unwrap();
        let rows = written["resources"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], "police_unified");
        let base = temp.0.join("raw");
        let path_of = |row: &Value, field: &str| PathBuf::from(row[field].as_str().unwrap());
        assert_eq!(path_of(&rows[0], "database"), base.join("police").join("unified.sqlite"));
        assert_eq!(path_of(&rows[0], "track_index"), base.join("police").join("track-postings.index.json"));
        assert_eq!(
            path_of(&rows[0]["subtitles"], "zh-Hans"),
            base.join("police").join("unified.subtitles.zh-Hans.sqlite")
        );

        let all: Vec<RegionKey> = RegionKey::ALL.to_vec();
        let info = prepare_selected(&source, &output, &all).unwrap();
        assert_eq!(info.enabled, vec!["radio", "npc", "music", "police_unified"]);
        assert!(info.excluded.is_empty());
        assert_eq!(info.expected_resources(), 4);
        let plain = prepare(&source, &output).unwrap();
        assert_eq!(plain.enabled, info.enabled);
        assert_eq!(plain.excluded, info.excluded);
        drop(temp);
    }

    #[test]
    fn prepare_selected_drops_disabled_unselected_and_unknown_rows() {
        let temp = TempDir::new("selected-disabled");
        let source = temp.0.join("resources.json");
        let output = temp.0.join("out").join("veyrasub-resources.json");
        let doc = json!({"version": 1, "resources": [
            {"id": "radio", "enabled": true, "database": "radio/tracks.sqlite"},
            {"id": "music", "enabled": false, "database": "music/tracks.sqlite"},
            {"id": "npc", "enabled": true, "database": "npc/fingerprints.sqlite"},
            {"id": "police_unified", "enabled": false, "database": "police/unified.sqlite"},
            {"id": "future_pack", "enabled": true, "database": "future/data.sqlite"}
        ]});
        fs::write(&source, serde_json::to_string(&doc).unwrap()).unwrap();

        // Selected Talk + Npc: music/police are unselected (and disabled),
        // future_pack is unknown. All three are excluded; disabled selected
        // rows never reach the output.
        let info = prepare_selected(&source, &output, &[RegionKey::Talk, RegionKey::Npc]).unwrap();
        assert_eq!(info.enabled, vec!["radio", "npc"]);
        assert_eq!(info.excluded, vec!["music", "police_unified", "future_pack"]);
        let written: Value = serde_json::from_str(&fs::read_to_string(&output).unwrap()).unwrap();
        let ids: Vec<_> = written["resources"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["radio", "npc"]);

        // Selecting only disabled/missing categories leaves nothing usable.
        assert!(prepare_selected(&source, &output, &[RegionKey::Music]).is_err());
        assert!(prepare_selected(&source, &output, &[RegionKey::Police]).is_err());
        assert!(prepare_selected(&source, &output, &[]).is_err());
        // Selecting radio plus a disabled category keeps radio only.
        let info = prepare_selected(&source, &output, &[RegionKey::Talk, RegionKey::Music]).unwrap();
        assert_eq!(info.enabled, vec!["radio"]);
        assert_eq!(info.excluded, vec!["music", "npc", "police_unified", "future_pack"]);
        drop(temp);
    }

    #[test]
    fn prepare_selected_validates_document_like_prepare() {
        let temp = TempDir::new("selected-bad");
        let source = temp.0.join("resources.json");
        let output = temp.0.join("out.json");
        for bad in [
            json!({"version": 2, "resources": [{"id": "radio", "enabled": true}]}),
            json!({"version": 1, "resources": [{"id": "radio", "enabled": "yes"}]}),
            json!({"version": 1, "resources": [{"id": "radio", "enabled": true}, {"id": "radio", "enabled": true}]}),
            json!({"version": 1, "resources": "nope"}),
        ] {
            fs::write(&source, serde_json::to_string(&bad).unwrap()).unwrap();
            assert!(
                prepare_selected(&source, &output, &[RegionKey::Talk]).is_err(),
                "should reject {bad}"
            );
        }
        assert!(!output.exists(), "rejected input must not leave an output manifest");
        drop(temp);
    }
}
