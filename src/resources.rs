//! Recognition resources: locate a GameSub bundle's raw manifest, validate
//! every enabled resource's files and import a bundle into the app-managed
//! `<app_dir>/data` directory.
//!
//! A bundle can look like either of the upstream layouts:
//!
//! * `<root>/.distribution/resources.json` with the payload next to
//!   `.distribution` under `<root>` (the current GameSub layout),
//! * `<root>/resources.json` with the payload next to it (the old layout).
//!
//! The user may select the bundle root, the `.distribution` folder, the
//! manifest file, the app-managed `data` folder (new or legacy layout), or
//! the app directory. Relative paths resolve against
//! [`manifest::resource_base_dir`], exactly like [`manifest::prepare`] does.
//!
//! 0.6.0 keeps recognition resources directly under `<app_dir>/data`
//! (`data/.distribution/resources.json` plus `data/radio`, ...). Older
//! installations that only have `<app_dir>/data/GameSub` remain supported by
//! [`find_manifest`] and [`resolve_resource_root`].

#![allow(dead_code)]

use crate::manifest;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const MANIFEST_NAME: &str = "resources.json";

/// Resource fields whose non-empty string values are filesystem paths.
/// `database` is validated separately (it must exist and be a file);
/// `subtitles` is a string or an object of locale → path; `config` is only a
/// path when it is a string and is skipped when it is an inline object.
const PATH_FIELDS: [&str; 11] = [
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

/// A raw recognition manifest accepted by [`inspect_dir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceInfo {
    /// Absolute path of the raw `resources.json`.
    pub manifest: PathBuf,
    /// Absolute resource root: the parent of `.distribution`, or the
    /// manifest's own directory for a manifest kept directly in the root.
    pub root: PathBuf,
    /// Ids of enabled, known resources in manifest order.
    pub enabled: Vec<String>,
}

impl ResourceInfo {
    pub fn enabled_count(&self) -> u32 {
        self.enabled.len() as u32
    }
}

/// Locate the raw `resources.json` for a user selection and return its
/// absolute path.
///
/// A selected `resources.json` file is returned directly. For a directory the
/// candidates are tried in a fixed order: `.distribution/resources.json`,
/// `resources.json` (the old flat layout), `data/.distribution/resources.json`,
/// `data/resources.json`, `GameSub/.distribution/resources.json`,
/// `GameSub/resources.json`, and finally the legacy app layout
/// `data/GameSub/.distribution/resources.json` and
/// `data/GameSub/resources.json`. The first existing file wins, so a root
/// carrying both layouts uses the newer `.distribution` manifest.
pub fn find_manifest(selection: &Path) -> Option<PathBuf> {
    let selection = std::path::absolute(selection).ok()?;
    if selection.is_file() {
        return is_manifest_file(&selection).then_some(selection);
    }
    if !selection.is_dir() {
        return None;
    }
    [
        selection.join(".distribution").join(MANIFEST_NAME),
        selection.join(MANIFEST_NAME),
        selection.join("data").join(".distribution").join(MANIFEST_NAME),
        selection.join("data").join(MANIFEST_NAME),
        selection.join("GameSub").join(".distribution").join(MANIFEST_NAME),
        selection.join("GameSub").join(MANIFEST_NAME),
        selection.join("data").join("GameSub").join(".distribution").join(MANIFEST_NAME),
        selection.join("data").join("GameSub").join(MANIFEST_NAME),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// Whether `path` names a `resources.json` file (Windows paths are
/// case-insensitive, so the file name comparison is too).
fn is_manifest_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(MANIFEST_NAME))
}

/// Validate a user-selected resource location: locate the manifest, parse and
/// filter it with [`manifest::filter_document`], require at least one enabled
/// resource and check that every file it declares exists.
pub fn inspect_dir(selection: &Path) -> Result<ResourceInfo, String> {
    let manifest = find_manifest(selection).ok_or_else(|| {
        format!(
            "未在所选位置找到识别资源清单 {MANIFEST_NAME}：{}",
            selection.display()
        )
    })?;
    let root = manifest::resource_base_dir(&manifest)
        .ok_or_else(|| format!("无法确定识别资源根目录：{}", manifest.display()))?;
    let text = fs::read_to_string(&manifest)
        .map_err(|error| format!("读取识别资源清单失败：{}：{error}", manifest.display()))?;
    let document: Value = serde_json::from_str(&text)
        .map_err(|error| format!("识别资源清单不是有效 JSON：{}：{error}", manifest.display()))?;
    let (filtered, _excluded, enabled) = manifest::filter_document(&document, &root)
        .map_err(|error| format!("识别资源清单无效：{}：{error:#}", manifest.display()))?;
    validate_enabled_files(&filtered, &manifest)?;
    Ok(ResourceInfo { manifest, root, enabled })
}

/// Check every enabled resource row of the filtered document: `database`
/// must exist and be a file, and every non-empty string path in the remaining
/// path-bearing fields must exist. Paths are already absolute because
/// `filter_document` absolutized them against the resource root.
fn validate_enabled_files(filtered: &Value, manifest: &Path) -> Result<(), String> {
    let rows = filtered
        .get("resources")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("识别资源清单缺少 resources[]：{}", manifest.display()))?;
    for row in rows {
        let enabled = row.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        if !enabled {
            continue;
        }
        let id = row.get("id").and_then(Value::as_str).unwrap_or("<未命名>");
        let database = row
            .get("database")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .ok_or_else(|| format!("识别资源 {id} 缺少 database 文件路径"))?;
        let database = Path::new(database);
        if !database.is_file() {
            return Err(format!(
                "识别资源 {id} 的 database 文件不存在或不是文件：{}",
                database.display()
            ));
        }
        for field in PATH_FIELDS {
            let Some(value) = row.get(field) else { continue };
            if field == "config" && !value.is_string() {
                // Inline engine configuration, not a path.
                continue;
            }
            let mut paths = Vec::new();
            collect_path_strings(value, &mut paths);
            for path in paths {
                if !Path::new(&path).exists() {
                    return Err(format!("识别资源 {id} 的 {field} 文件不存在：{path}"));
                }
            }
        }
    }
    Ok(())
}

/// Collect non-empty strings from a path field. Arrays and objects (for
/// example the locale map of `subtitles`) are walked recursively; other
/// values are left alone.
fn collect_path_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            if !text.trim().is_empty() {
                out.push(text.clone());
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_path_strings(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_path_strings(item, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Resource directory managed by the app itself: `<app_dir>/data`.
pub fn default_resource_root(app_dir: &Path) -> PathBuf {
    app_dir.join("data")
}

/// Resolve a configured `resource_dir` value to the path that should be
/// searched for a manifest: empty means the app-managed `<app_dir>/data`,
/// relative values resolve against `app_dir`, absolute values stay unchanged.
/// The path is not required to exist; use [`find_manifest`] to validate it.
pub fn configured_selection(app_dir: &Path, configured: &str) -> PathBuf {
    let configured = configured.trim();
    if configured.is_empty() {
        return default_resource_root(app_dir);
    }
    let path = Path::new(configured);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        app_dir.join(path)
    }
}

/// Resolve `resource_dir` to an actual resource root whose manifest exists and
/// return it as an absolute path.
///
/// An empty value uses `<app_dir>/data`; the legacy `<app_dir>/data/GameSub`
/// layout is picked automatically when the new layout has no manifest. A
/// configured value that cannot locate a manifest (including an explicit
/// value naming a directory outside `data`) returns `None`; callers must
/// report that instead of silently substituting the default directory.
pub fn resolve_resource_root(app_dir: &Path, configured: &str) -> Option<PathBuf> {
    let selection = configured_selection(app_dir, configured);
    let manifest = find_manifest(&selection)?;
    manifest::resource_base_dir(&manifest)
}

/// Value to store in `config.resource_dir` for an already resolved resource
/// root. The app-managed `<app_dir>/data` directory is stored as the relative
/// value `"data"`; every other root is stored as the path string passed in.
pub fn config_value_for_root(app_dir: &Path, root: &Path) -> String {
    let default_root = default_resource_root(app_dir);
    let default_abs = std::path::absolute(&default_root).unwrap_or(default_root);
    let root_abs = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    if same_path(&root_abs, &default_abs) {
        "data".to_string()
    } else {
        root.to_string_lossy().into_owned()
    }
}

/// Copy the resource root selected by `source` into `dest_root` and return
/// the freshly inspected destination.
///
/// The source selection is resolved with [`inspect_dir`] first, so passing
/// the GameSub root, its `.distribution` directory, a manifest file, a `data`
/// directory or the app directory all copy the same GameSub bundle. The whole
/// tree (manifest, payload, `recipe.json`, extra directories, ...) is copied
/// and existing destination files are overwritten; unrelated destination
/// files are left alone. The app-managed destination is
/// [`default_resource_root`] (`<app_dir>/data`), so a GameSub bundle lands
/// directly as `data/.distribution/resources.json` plus `data/radio`, ... .
/// Selecting the destination itself is a successful no-op; putting the
/// destination inside the source root is rejected because it would recurse
/// into the copy.
pub fn import_dir(source: &Path, dest_root: &Path) -> Result<ResourceInfo, String> {
    let source_info = inspect_dir(source)?;
    let source_root = source_info.root.as_path();
    let dest_abs = std::path::absolute(dest_root)
        .map_err(|error| format!("无法解析目标资源目录路径：{}：{error}", dest_root.display()))?;
    if same_path(source_root, &dest_abs) {
        return Ok(source_info);
    }
    if is_strict_descendant(&dest_abs, source_root) {
        return Err(format!(
            "目标资源目录位于源资源目录内部，无法导入：{}（源目录 {}）",
            dest_abs.display(),
            source_root.display()
        ));
    }
    copy_tree(source_root, &dest_abs)?;
    inspect_dir(&dest_abs)
}

/// Recursively copy every entry of `source` into `dest`, creating directories
/// and overwriting files as needed. Every error names the path involved.
fn copy_tree(source: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest)
        .map_err(|error| format!("无法创建目标资源目录：{}：{error}", dest.display()))?;
    let entries = fs::read_dir(source)
        .map_err(|error| format!("无法读取源资源目录：{}：{error}", source.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("无法读取源资源目录：{}：{error}", source.display()))?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        let file_type = entry
            .file_type()
            .map_err(|error| format!("无法读取源路径类型：{}：{error}", from.display()))?;
        if file_type.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|error| {
                format!("复制资源文件失败：{} → {}：{error}", from.display(), to.display())
            })?;
        }
    }
    Ok(())
}

fn lower_components(path: &Path) -> Vec<String> {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect()
}

/// Compare absolute paths the way Windows does: case-insensitively, ignoring
/// trailing separators and `.` components.
fn same_path(left: &Path, right: &Path) -> bool {
    lower_components(left) == lower_components(right)
}

/// Whether `candidate` is strictly below `ancestor` (and not equal to it).
/// Component-wise comparison keeps `.../GameSub2` from matching `.../GameSub`.
fn is_strict_descendant(candidate: &Path, ancestor: &Path) -> bool {
    let candidate = lower_components(candidate);
    let ancestor = lower_components(ancestor);
    !ancestor.is_empty() && candidate.len() > ancestor.len() && candidate[..ancestor.len()] == ancestor[..]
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
                "veyrasub-resources-{tag}-{}-{nanos}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn absolute(path: &Path) -> PathBuf {
        std::path::absolute(path).unwrap()
    }

    fn radio_row() -> Value {
        json!({
            "id": "radio",
            "enabled": true,
            "backend": "compact",
            "database": "radio/tracks.sqlite",
            "index": "radio/postings.index.json",
            "subtitles": {
                "zh-Hans": "radio/subtitles.zh-Hans.sqlite",
                "default": "radio/subtitles.zh-Hans.sqlite"
            },
            "config": "radio/engine.json"
        })
    }

    fn radio_document() -> Value {
        json!({ "version": 1, "resources": [radio_row()] })
    }

    fn write_radio_payload(root: &Path) {
        for file in [
            "radio/tracks.sqlite",
            "radio/postings.index.json",
            "radio/subtitles.zh-Hans.sqlite",
            "radio/engine.json",
        ] {
            write(&root.join(file), b"payload");
        }
    }

    fn write_distribution_manifest(root: &Path, document: &Value) -> PathBuf {
        let manifest = root.join(".distribution").join("resources.json");
        write(&manifest, serde_json::to_string_pretty(document).unwrap().as_bytes());
        manifest
    }

    /// Write a valid current-layout GameSub root (manifest in `.distribution`,
    /// payload under the root) and return the manifest path.
    fn radio_fixture(root: &Path) -> PathBuf {
        let manifest = write_distribution_manifest(root, &radio_document());
        write_radio_payload(root);
        manifest
    }

    #[test]
    fn find_manifest_locates_every_supported_selection() {
        let temp = TempDir::new("find");
        let app = temp.path();
        let game_sub = app.join("data").join("GameSub");
        let distribution = game_sub.join(".distribution");
        let manifest = radio_fixture(&game_sub);
        let manifest_abs = absolute(&manifest);

        assert_eq!(find_manifest(&game_sub), Some(manifest_abs.clone()));
        assert_eq!(find_manifest(&distribution), Some(manifest_abs.clone()));
        assert_eq!(find_manifest(&app.join("data")), Some(manifest_abs.clone()));
        assert_eq!(find_manifest(app), Some(manifest_abs.clone()));
        assert_eq!(find_manifest(&manifest), Some(manifest_abs.clone()));

        // A root carrying both manifests still picks `.distribution`.
        let legacy = game_sub.join("resources.json");
        write(&legacy, br#"{"version":1,"resources":[]}"#);
        assert_eq!(find_manifest(&game_sub), Some(manifest_abs.clone()));

        // Old flat layout: the manifest sits directly in the resource root.
        let flat = app.join("flat");
        let flat_manifest = flat.join("resources.json");
        write(&flat_manifest, br#"{"version":1,"resources":[]}"#);
        assert_eq!(find_manifest(&flat), Some(absolute(&flat_manifest)));
        assert_eq!(find_manifest(&flat_manifest), Some(absolute(&flat_manifest)));

        // Non-manifest files and locations without a manifest yield None.
        let notes = app.join("notes.txt");
        write(&notes, b"not a manifest");
        assert_eq!(find_manifest(&notes), None);
        let empty = app.join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert_eq!(find_manifest(&empty), None);
        assert_eq!(find_manifest(&app.join("missing")), None);
    }

    #[test]
    fn find_manifest_supports_old_layout_below_a_data_or_app_root() {
        let temp = TempDir::new("find-legacy-upper");
        let app = temp.path();
        let game_sub = app.join("data").join("GameSub");
        let manifest = game_sub.join("resources.json");
        write(&manifest, br#"{"version":1,"resources":[]}"#);
        let manifest_abs = absolute(&manifest);

        assert_eq!(find_manifest(&game_sub), Some(manifest_abs.clone()));
        assert_eq!(find_manifest(&app.join("data")), Some(manifest_abs.clone()));
        assert_eq!(find_manifest(app), Some(manifest_abs.clone()));

        // A current-layout manifest in `.distribution` still wins over the old
        // flat manifest for the same upper-level selections.
        let distributed = write_distribution_manifest(&game_sub, &radio_document());
        let distributed_abs = absolute(&distributed);
        assert_eq!(find_manifest(&game_sub), Some(distributed_abs.clone()));
        assert_eq!(find_manifest(&app.join("data")), Some(distributed_abs.clone()));
        assert_eq!(find_manifest(app), Some(distributed_abs));
    }

    #[test]
    fn inspect_dir_normalizes_info_for_every_selection() {
        let temp = TempDir::new("inspect");
        let app = temp.path();
        let game_sub = app.join("data").join("GameSub");
        let distribution = game_sub.join(".distribution");
        let manifest = radio_fixture(&game_sub);

        let expected = ResourceInfo {
            manifest: absolute(&manifest),
            root: absolute(&game_sub),
            enabled: vec!["radio".to_string()],
        };
        assert_eq!(expected.enabled_count(), 1);

        for selection in [
            game_sub.clone(),
            distribution,
            app.join("data"),
            app.to_path_buf(),
            manifest,
        ] {
            let info = inspect_dir(&selection)
                .unwrap_or_else(|error| panic!("{}: {error}", selection.display()));
            assert_eq!(info, expected, "selection {}", selection.display());
            assert_eq!(info.enabled_count(), 1);
        }
    }

    #[test]
    fn inspect_dir_accepts_a_legacy_flat_layout() {
        let temp = TempDir::new("legacy");
        let root = temp.path().join("flat");
        let manifest = root.join("resources.json");
        write(&manifest, &serde_json::to_vec(&radio_document()).unwrap());
        write_radio_payload(&root);

        let info = inspect_dir(&root).unwrap();
        assert_eq!(info.manifest, absolute(&manifest));
        assert_eq!(info.root, absolute(&root));
        assert_eq!(info.enabled, vec!["radio".to_string()]);
    }

    #[test]
    fn inspect_dir_checks_all_path_fields_and_skips_inline_config() {
        let temp = TempDir::new("fields");
        let root = temp.path();
        let document = json!({
            "version": 1,
            "resources": [
                {
                    "id": "police_unified",
                    "enabled": true,
                    "backend": "police_unified",
                    "database": "police/unified.sqlite",
                    "index": "police/track.index.json",
                    "track_index": "police/track-postings.index.json",
                    "templates": "police/dct.templates.json",
                    "spectral_templates": "police/spectral.templates.json",
                    "subtitles": {
                        "zh-Hans": "police/unified.subtitles.zh-Hans.sqlite",
                        "default": "police/unified.subtitles.zh-Hans.sqlite"
                    },
                    "config": "police/engine.json",
                    "police_metadata": "police/police-metadata.sqlite",
                    "references": "police/references.json",
                    "police_reset_audio": "police/reset.wav",
                    "mission_lyrics": "police/lyrics.json"
                },
                {
                    "id": "npc",
                    "enabled": true,
                    "database": "npc/fingerprints.sqlite",
                    "index": "npc/npc.postings.index.json",
                    "conversations": "npc/conversations.json",
                    "subtitles": "npc/subtitles.zh-Hans.sqlite",
                    "config": { "window": 2.5, "label": "npc" },
                    "mission_lyrics": "",
                    "references": "   "
                }
            ]
        });
        write_distribution_manifest(root, &document);
        for file in [
            "police/unified.sqlite",
            "police/track.index.json",
            "police/track-postings.index.json",
            "police/dct.templates.json",
            "police/spectral.templates.json",
            "police/unified.subtitles.zh-Hans.sqlite",
            "police/engine.json",
            "police/police-metadata.sqlite",
            "police/references.json",
            "police/reset.wav",
            "police/lyrics.json",
            "npc/fingerprints.sqlite",
            "npc/npc.postings.index.json",
            "npc/conversations.json",
            "npc/subtitles.zh-Hans.sqlite",
        ] {
            write(&root.join(file), b"payload");
        }

        let info = inspect_dir(root).unwrap();
        assert_eq!(
            info.enabled,
            vec!["police_unified".to_string(), "npc".to_string()]
        );
        assert_eq!(info.enabled_count(), 2);
    }

    #[test]
    fn inspect_dir_rejects_missing_manifest_and_invalid_json() {
        let temp = TempDir::new("bad");
        let empty = temp.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        let error = inspect_dir(&empty).unwrap_err();
        assert!(error.contains(&empty.display().to_string()), "{error}");

        let invalid = temp.path().join("invalid");
        write(&invalid.join(".distribution").join("resources.json"), b"{ not json");
        let error = inspect_dir(&invalid).unwrap_err();
        assert!(error.contains("JSON"), "{error}");

        let wrong_version = temp.path().join("version");
        write_distribution_manifest(&wrong_version, &json!({ "version": 2, "resources": [] }));
        assert!(inspect_dir(&wrong_version).is_err());
    }

    #[test]
    fn inspect_dir_rejects_unknown_or_all_disabled_resources() {
        let temp = TempDir::new("filter");
        let unknown = temp.path().join("unknown");
        write_distribution_manifest(
            &unknown,
            &json!({
                "version": 1,
                "resources": [{ "id": "future_pack", "enabled": true, "database": "future/db.sqlite" }]
            }),
        );
        let error = inspect_dir(&unknown).unwrap_err();
        assert!(error.contains("没有任何可用资源"), "{error}");

        let disabled = temp.path().join("disabled");
        write_distribution_manifest(
            &disabled,
            &json!({
                "version": 1,
                "resources": [
                    { "id": "radio", "enabled": false, "database": "radio/tracks.sqlite" },
                    { "id": "npc", "enabled": false, "database": "npc/fingerprints.sqlite" }
                ]
            }),
        );
        let error = inspect_dir(&disabled).unwrap_err();
        assert!(error.contains("没有已启用的资源"), "{error}");

        // Unknown ids are filtered out of a valid bundle and never validated.
        let mixed = temp.path().join("mixed");
        let mut document = radio_document();
        document["resources"].as_array_mut().unwrap().push(json!({
            "id": "future_pack", "enabled": true, "database": "future/db.sqlite"
        }));
        write_distribution_manifest(&mixed, &document);
        write_radio_payload(&mixed);
        let info = inspect_dir(&mixed).unwrap();
        assert_eq!(info.enabled, vec!["radio".to_string()]);
    }

    #[test]
    fn inspect_dir_rejects_a_missing_database_with_resource_id_and_path() {
        let temp = TempDir::new("missing-database");
        let root = temp.path();
        write_distribution_manifest(root, &radio_document());
        write(&root.join("radio/postings.index.json"), b"payload");
        write(&root.join("radio/subtitles.zh-Hans.sqlite"), b"payload");
        write(&root.join("radio/engine.json"), b"payload");

        let database = absolute(&root.join("radio/tracks.sqlite")).to_string_lossy().into_owned();
        let error = inspect_dir(root).unwrap_err();
        assert!(error.contains("radio"), "{error}");
        assert!(error.contains(&database), "{error}");

        // A directory named like the database is not a database file.
        fs::create_dir_all(root.join("radio/tracks.sqlite")).unwrap();
        let error = inspect_dir(root).unwrap_err();
        assert!(error.contains("radio"), "{error}");
        assert!(error.contains(&database), "{error}");
    }

    #[test]
    fn inspect_dir_rejects_missing_file_paths_in_every_path_field() {
        let temp = TempDir::new("missing-field");
        for (index, field) in PATH_FIELDS.iter().enumerate() {
            if *field == "subtitles" {
                continue;
            }
            let root = temp.path().join(format!("case-{index}"));
            let relative = format!("radio/missing-{field}");
            let mut row = json!({
                "id": "radio",
                "enabled": true,
                "database": "radio/tracks.sqlite",
            });
            row[*field] = Value::String(relative.clone());
            write(&root.join("radio/tracks.sqlite"), b"db");
            write_distribution_manifest(&root, &json!({ "version": 1, "resources": [row] }));

            let error = inspect_dir(&root).unwrap_err();
            let missing = absolute(&root.join(&relative)).to_string_lossy().into_owned();
            assert!(error.contains("radio"), "field {field}: {error}");
            assert!(error.contains(*field), "field {field}: {error}");
            assert!(error.contains(&missing), "field {field}: {error}");
        }

        // `subtitles` may be a single path string or an object of locale → path.
        for (tag, subtitles) in [
            ("string", json!("radio/missing-subtitles.sqlite")),
            ("object", json!({ "zh-Hans": "radio/missing-subtitles.sqlite" })),
        ] {
            let root = temp.path().join(format!("subtitles-{tag}"));
            write(&root.join("radio/tracks.sqlite"), b"db");
            write_distribution_manifest(
                &root,
                &json!({
                    "version": 1,
                    "resources": [{
                        "id": "radio",
                        "enabled": true,
                        "database": "radio/tracks.sqlite",
                        "subtitles": subtitles,
                    }]
                }),
            );
            let error = inspect_dir(&root).unwrap_err();
            let missing =
                absolute(&root.join("radio/missing-subtitles.sqlite")).to_string_lossy().into_owned();
            assert!(error.contains("radio"), "{tag}: {error}");
            assert!(error.contains("subtitles"), "{tag}: {error}");
            assert!(error.contains(&missing), "{tag}: {error}");
        }
    }

    #[test]
    fn default_resource_root_is_the_app_data_folder() {
        let app = Path::new(r"C:\VeyraSub");
        assert_eq!(default_resource_root(app), app.join("data"));
        assert_eq!(configured_selection(app, ""), app.join("data"));
        assert_eq!(configured_selection(app, "  "), app.join("data"));
        assert_eq!(configured_selection(app, "custom"), app.join("custom"));
        assert_eq!(configured_selection(app, r"D:\Other"), PathBuf::from(r"D:\Other"));
    }

    #[test]
    fn resolve_resource_root_uses_data_and_falls_back_to_legacy_gamesub() {
        let temp = TempDir::new("resolve");
        let app = temp.path().join("app");
        fs::create_dir_all(&app).unwrap();
        assert_eq!(resolve_resource_root(&app, ""), None);
        assert_eq!(resolve_resource_root(&app, "  "), None);
        assert_eq!(resolve_resource_root(&app, "missing"), None);

        // No new manifest under data/: the legacy data/GameSub layout wins.
        let legacy = app.join("data").join("GameSub");
        radio_fixture(&legacy);
        assert_eq!(resolve_resource_root(&app, ""), Some(absolute(&legacy)));
        assert_eq!(resolve_resource_root(&app, "data"), Some(absolute(&legacy)));
        assert_eq!(
            resolve_resource_root(&app, &legacy.to_string_lossy()),
            Some(absolute(&legacy))
        );

        // A flat legacy manifest in data/GameSub is compatible too.
        let flat_app = temp.path().join("flat-app");
        let flat_legacy = flat_app.join("data").join("GameSub");
        write(&flat_legacy.join("resources.json"), &serde_json::to_vec(&radio_document()).unwrap());
        write_radio_payload(&flat_legacy);
        assert_eq!(resolve_resource_root(&flat_app, ""), Some(absolute(&flat_legacy)));

        // Once data/ has its own new-layout manifest it beats data/GameSub.
        let new_manifest = radio_fixture(&app.join("data"));
        assert_eq!(resolve_resource_root(&app, ""), Some(absolute(&app.join("data"))));
        assert_eq!(resolve_resource_root(&app, "data"), Some(absolute(&app.join("data"))));
        assert_eq!(find_manifest(&app.join("data")), Some(absolute(&new_manifest)));
        assert_eq!(find_manifest(&app), Some(absolute(&new_manifest)));

        // Relative configuration resolves against app_dir, not the process cwd.
        let custom = app.join("custom");
        radio_fixture(&custom);
        assert_eq!(resolve_resource_root(&app, "custom"), Some(absolute(&custom)));
        assert_eq!(
            resolve_resource_root(&app, &custom.to_string_lossy()),
            Some(absolute(&custom))
        );
        assert_eq!(resolve_resource_root(&app, "missing"), None);
        assert_eq!(
            resolve_resource_root(&app, &app.join("missing").to_string_lossy()),
            None
        );
    }

    #[test]
    fn config_value_for_root_uses_relative_data_only_for_the_default_root() {
        let temp = TempDir::new("config-value");
        let app = temp.path().join("app");
        let data_root = default_resource_root(&app);
        assert_eq!(config_value_for_root(&app, &data_root), "data");
        assert_eq!(config_value_for_root(&app, &app.join("DATA")), "data");

        let other = app.join("other");
        assert_eq!(config_value_for_root(&app, &other), other.to_string_lossy());
        let legacy = data_root.join("GameSub");
        assert_eq!(config_value_for_root(&app, &legacy), legacy.to_string_lossy());
    }

    #[test]
    fn legacy_data_gamesub_is_discovered_until_data_has_a_new_manifest() {
        let temp = TempDir::new("legacy-data");
        let app = temp.path().join("app");
        let legacy = app.join("data").join("GameSub");
        let legacy_manifest = radio_fixture(&legacy);

        let info = inspect_dir(&app.join("data")).unwrap();
        assert_eq!(info.root, absolute(&legacy));
        assert_eq!(info.manifest, absolute(&legacy_manifest));
        assert_eq!(inspect_dir(&app).unwrap(), info);

        let new_manifest = radio_fixture(&app.join("data"));
        let info = inspect_dir(&app.join("data")).unwrap();
        assert_eq!(info.root, absolute(&app.join("data")));
        assert_eq!(info.manifest, absolute(&new_manifest));
        assert_eq!(inspect_dir(&app).unwrap(), info);
    }

    #[test]
    fn import_dir_copies_the_whole_tree_and_inspects_the_result() {
        let temp = TempDir::new("import");
        let source = temp.path().join("source").join("GameSub");
        radio_fixture(&source);
        write(&source.join("recipe.json"), br#"{"recipe":true}"#);
        write(&source.join(".distribution").join("notes.txt"), b"distribution extra");
        write(&source.join("radio").join("extra").join("deep.bin"), &[0u8, 1, 2, 3]);

        let dest = temp.path().join("app").join("data").join("GameSub");
        let info = import_dir(&source, &dest).unwrap();
        assert_eq!(info.root, absolute(&dest));
        assert_eq!(
            info.manifest,
            absolute(&dest.join(".distribution").join("resources.json"))
        );
        assert_eq!(info.enabled, vec!["radio".to_string()]);
        assert_eq!(info, inspect_dir(&dest).unwrap());

        for file in [
            ".distribution/resources.json",
            ".distribution/notes.txt",
            "recipe.json",
            "radio/tracks.sqlite",
            "radio/postings.index.json",
            "radio/subtitles.zh-Hans.sqlite",
            "radio/engine.json",
            "radio/extra/deep.bin",
        ] {
            assert_eq!(
                fs::read(dest.join(file)).unwrap(),
                fs::read(source.join(file)).unwrap(),
                "{file}"
            );
        }

        // Re-importing overwrites files changed at the destination.
        write(&dest.join("radio").join("tracks.sqlite"), b"stale");
        let again = import_dir(&source, &dest).unwrap();
        assert_eq!(again, info);
        assert_eq!(fs::read(dest.join("radio").join("tracks.sqlite")).unwrap(), b"payload".to_vec());

        // Selecting `.distribution` resolves to the same GameSub root.
        let other_dest = temp.path().join("app2").join("GameSub");
        let other = import_dir(&source.join(".distribution"), &other_dest).unwrap();
        assert_eq!(other.root, absolute(&other_dest));
        assert!(other_dest.join("radio").join("tracks.sqlite").is_file());
        assert!(other_dest.join(".distribution").join("resources.json").is_file());
    }

    #[test]
    fn import_dir_same_directory_returns_existing_inspection_without_copying() {
        let temp = TempDir::new("import-same");
        let root = temp.path().join("GameSub");
        radio_fixture(&root);
        let before = inspect_dir(&root).unwrap();

        let info = import_dir(&root, &root).unwrap();
        assert_eq!(info, before);
        assert!(!root.join("GameSub").exists());

        // Windows paths are case-insensitive: a different spelling is the same dir.
        #[cfg(windows)]
        {
            let other_case = temp.path().join("gamesub");
            let info = import_dir(&root, &other_case).unwrap();
            assert_eq!(info, before);
        }
    }

    #[test]
    fn import_dir_rejects_a_destination_inside_the_source() {
        let temp = TempDir::new("import-nested");
        let root = temp.path().join("GameSub");
        radio_fixture(&root);

        for dest in [root.join("copy"), root.join("nested").join("copy")] {
            let error = import_dir(&root, &dest).unwrap_err();
            assert!(error.contains("内部"), "{error}");
            assert!(error.contains(&dest.display().to_string()), "{error}");
            assert!(!dest.exists(), "the destination must not be created");
        }

        // A missing source fails with its own path in the message.
        let missing = temp.path().join("no-such-source");
        let error = import_dir(&missing, &temp.path().join("dest")).unwrap_err();
        assert!(error.contains(&missing.display().to_string()), "{error}");
    }

    #[test]
    fn import_dir_into_default_data_root_keeps_unrelated_files_and_switches_config() {
        let temp = TempDir::new("import-data");
        let app = temp.path().join("app");
        let dest = default_resource_root(&app);
        write(&dest.join("notes.txt"), b"keep me");
        write(&dest.join("other").join("keep.bin"), b"keep other");
        write(&dest.join("radio").join("tracks.sqlite"), b"stale");
        write(&dest.join("GameSub").join("legacy-note.txt"), b"old copy");

        let source = temp.path().join("source").join("GameSub");
        radio_fixture(&source);
        write(&source.join("recipe.json"), br#"{"recipe":true}"#);
        write(&source.join("radio").join("extra").join("deep.bin"), &[0u8, 1, 2, 3]);

        let info = import_dir(&source, &dest).unwrap();
        assert_eq!(info.root, absolute(&dest));
        assert_eq!(
            info.manifest,
            absolute(&dest).join(".distribution").join("resources.json")
        );
        assert_eq!(info.enabled, vec!["radio".to_string()]);
        assert_eq!(inspect_dir(&dest).unwrap(), info);
        assert_eq!(inspect_dir(&app).unwrap(), info);

        for file in [
            "notes.txt",
            "other/keep.bin",
            "GameSub/legacy-note.txt",
            ".distribution/resources.json",
            "recipe.json",
            "radio/tracks.sqlite",
            "radio/postings.index.json",
            "radio/subtitles.zh-Hans.sqlite",
            "radio/engine.json",
            "radio/extra/deep.bin",
        ] {
            assert!(dest.join(file).is_file(), "{file} must exist after import");
        }
        assert_eq!(fs::read(dest.join("notes.txt")).unwrap(), b"keep me");
        assert_eq!(fs::read(dest.join("other").join("keep.bin")).unwrap(), b"keep other");
        assert_eq!(fs::read(dest.join("GameSub").join("legacy-note.txt")).unwrap(), b"old copy");
        assert_eq!(fs::read(dest.join("radio").join("tracks.sqlite")).unwrap(), b"payload");
        assert_eq!(fs::read(dest.join("recipe.json")).unwrap(), br#"{"recipe":true}"#);

        // The imported bundle resolves as the default data root and persists as "data".
        assert_eq!(resolve_resource_root(&app, ""), Some(absolute(&dest)));
        assert_eq!(resolve_resource_root(&app, "data"), Some(absolute(&dest)));
        assert_eq!(config_value_for_root(&app, &info.root), "data");
        assert!(!source.join("notes.txt").exists(), "the source must stay untouched");
    }
}
