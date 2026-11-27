//! Shader-pack discovery (P5).
//!
//! A registry scans the configured directories for immediate child directories
//! containing `shader.toml`. Broken packs are reported and skipped; duplicate
//! ids are rejected rather than silently shadowed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::ShadersConfig;
use crate::path::expand;
use crate::shader::{ShaderError, ShaderPack};

/// One registered pack and the directory it was loaded from.
#[derive(Debug, Clone, PartialEq)]
pub struct ShaderEntry {
    /// Validated pack metadata.
    pub pack: ShaderPack,
    /// Pack directory (contains `shader.toml` and `shader.wgsl`).
    pub path: PathBuf,
}

/// Result of scanning all configured shader roots.
#[derive(Debug, Default)]
pub struct ShaderDiscovery {
    /// Packs that loaded and have a unique id.
    pub registry: ShaderRegistry,
    /// Non-fatal problems: missing roots, unreadable directories, broken packs.
    pub warnings: Vec<String>,
    /// Fatal-for-that-pack problems: duplicate ids, path expansion failures.
    pub errors: Vec<String>,
}

/// A lookup table of validated shader packs keyed by id.
#[derive(Debug, Clone, Default)]
pub struct ShaderRegistry {
    packs: BTreeMap<String, ShaderEntry>,
}

impl ShaderRegistry {
    /// Discover packs under every configured path.
    pub fn from_config(config: &ShadersConfig) -> ShaderDiscovery {
        let mut paths = Vec::with_capacity(config.paths.len());
        let mut discovery = ShaderDiscovery::default();
        for (i, raw) in config.paths.iter().enumerate() {
            match expand(raw) {
                Ok(path) => paths.push(path),
                Err(err) => discovery
                    .errors
                    .push(format!("shaders.paths[{i}] (`{raw}`): {err}")),
            }
        }
        for path in paths {
            discovery.scan_root(&path);
        }
        discovery
    }

    /// All registered packs, ordered by id.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ShaderEntry)> {
        self.packs.iter().map(|(id, entry)| (id.as_str(), entry))
    }

    /// Number of registered packs.
    pub fn len(&self) -> usize {
        self.packs.len()
    }

    /// Whether no packs are registered.
    pub fn is_empty(&self) -> bool {
        self.packs.is_empty()
    }

    /// Look up a pack by id.
    pub fn get(&self, id: &str) -> Option<&ShaderPack> {
        self.packs.get(id).map(|entry| &entry.pack)
    }

    /// Directory a pack was loaded from.
    pub fn path(&self, id: &str) -> Option<&Path> {
        self.packs.get(id).map(|entry| entry.path.as_path())
    }

    fn insert(&mut self, pack: ShaderPack, path: PathBuf) -> Option<String> {
        if let Some(existing) = self.packs.get(&pack.id) {
            let first = existing.path.display().to_string();
            let second = path.display().to_string();
            self.packs.remove(&pack.id);
            return Some(format!(
                "duplicate shader pack id `{}` at `{first}` and `{second}`; \
                 neither is registered",
                pack.id
            ));
        }
        self.packs
            .insert(pack.id.clone(), ShaderEntry { pack, path });
        None
    }
}

impl ShaderDiscovery {
    fn scan_root(&mut self, root: &Path) {
        let metadata = match std::fs::metadata(root) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                self.warnings.push(format!(
                    "cannot inspect shader path `{}`: {err}",
                    root.display()
                ));
                return;
            }
        };
        if !metadata.is_dir() {
            self.warnings.push(format!(
                "shader path `{}` is not a directory; skipped",
                root.display()
            ));
            return;
        }

        // A root may itself be a pack (contain `shader.toml`).
        if root.join("shader.toml").is_file() {
            self.load_one(root);
        }

        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(err) => {
                self.warnings.push(format!(
                    "cannot read shader path `{}`: {err}",
                    root.display()
                ));
                return;
            }
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(|entry| match entry {
                Ok(entry) => Some(entry.path()),
                Err(err) => {
                    self.warnings.push(format!(
                        "cannot read an entry in `{}`: {err}",
                        root.display()
                    ));
                    None
                }
            })
            .collect();
        children.sort();
        for child in children {
            if child.join("shader.toml").is_file() {
                self.load_one(&child);
            }
        }
    }

    fn load_one(&mut self, path: &Path) {
        let path = path.to_path_buf();
        match ShaderPack::load_dir(&path) {
            Ok(pack) => {
                if let Some(error) = self.registry.insert(pack, path) {
                    self.errors.push(error);
                }
            }
            Err(err) => self.warnings.push(format!(
                "skipping shader pack at `{}`: {err}",
                path.display()
            )),
        }
    }
}

/// Convenience for callers that want the pack and its directory together.
pub fn load_pack(path: &Path) -> Result<ShaderPack, ShaderError> {
    ShaderPack::load_dir(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACK: &str = r#"
schema = 1
id = "aurora"
name = "Aurora"
version = "1.0.0"
author = "OWLD contributors"
license = "MIT"
entrypoint = "fs_main"
"#;

    fn write_pack(root: &Path, dir: &str, toml: &str) -> PathBuf {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).expect("pack directory");
        std::fs::write(path.join("shader.toml"), toml).expect("manifest");
        std::fs::write(path.join("shader.wgsl"), "@fragment fn fs_main() {}").expect("shader");
        path
    }

    fn config(paths: Vec<String>) -> ShadersConfig {
        ShadersConfig { paths }
    }

    #[test]
    fn a_missing_root_is_silently_skipped() {
        let temp = tempfile::tempdir().expect("tempdir");
        let discovery = ShaderRegistry::from_config(&config(vec![
            temp.path().join("absent").display().to_string(),
        ]));
        assert!(discovery.registry.is_empty());
        assert!(discovery.warnings.is_empty(), "{:?}", discovery.warnings);
        assert!(discovery.errors.is_empty());
    }

    #[test]
    fn a_broken_pack_warns_and_does_not_hide_good_packs() {
        let temp = tempfile::tempdir().expect("tempdir");
        write_pack(temp.path(), "bad", "schema = 1\nid = \"Bad Id\"\n");
        write_pack(temp.path(), "aurora", PACK);
        let discovery =
            ShaderRegistry::from_config(&config(vec![temp.path().display().to_string()]));
        assert!(discovery.registry.get("aurora").is_some());
        assert_eq!(discovery.warnings.len(), 1, "{:?}", discovery.warnings);
    }

    #[test]
    fn duplicate_ids_are_rejected_and_name_both_directories() {
        let temp = tempfile::tempdir().expect("tempdir");
        let first = write_pack(temp.path(), "one", PACK);
        let second = write_pack(temp.path(), "two", PACK);
        let discovery =
            ShaderRegistry::from_config(&config(vec![temp.path().display().to_string()]));
        assert!(discovery.registry.is_empty());
        assert_eq!(discovery.errors.len(), 1);
        let error = &discovery.errors[0];
        assert!(error.contains(&first.display().to_string()), "{error}");
        assert!(error.contains(&second.display().to_string()), "{error}");
    }
}
