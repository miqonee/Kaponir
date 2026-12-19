//! Pack switches used by the WebUI. Each change updates one file and prepares the
//! replacement engine before publishing the new configuration.
use super::*;
use kaponir_core::rules::{FilenameExceptions, PublicPack};
use kaponir_proxy::DataPackSetting;
use std::sync::LazyLock;

static BUILTINS: LazyLock<Vec<kaponir_core::PackInfo>> = LazyLock::new(|| {
    kaponir_packs::builtin_ids()
        .into_iter()
        .chain(["region-ru"])
        .map(|id| builtin_pack(id).expect("registered builtin").info().clone())
        .collect()
});

fn directory_key(dir: &Path) -> String {
    format!(
        "dir-{}",
        blake3::hash(dir.as_os_str().as_encoded_bytes()).to_hex()
    )
}

fn array_of<T: Serialize>(items: &[T]) -> Result<toml_edit::Value> {
    let mut array = toml_edit::Array::new();
    for item in items {
        let data = serde_json::to_value(item)?;
        array.push(data.as_str().context("expected pack name")?);
    }
    Ok(array.into())
}

fn read_pack_settings(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn persist_pack_settings(path: &Path, original: Option<&str>, updated: &str) -> Result<()> {
    if let Some(before) = original {
        if before != updated {
            check_removal_access(path)?;
            replace_rule_file(path, before, updated)?;
        }
        return Ok(());
    }
    if updated.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().context("missing settings directory")?)?;
    let tmp = path.with_added_extension(format!("packs-{}.tmp", std::process::id()));
    write_secret(&tmp, updated)?;
    // Publish the complete file only if another writer has not created it first.
    let result = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(tmp);
    result?;
    Ok(())
}

impl Home {
    pub(super) fn data_pack_settings(&self) -> Result<Vec<DataPackSetting>> {
        let cfg = self.load_config()?;
        let mut catalog: Vec<_> = BUILTINS
            .iter()
            .map(|info| DataPackSetting {
                key: info.id.clone(),
                id: info.id.clone(),
                version: info.version.clone(),
                enabled: cfg.packs.contains(&info.id),
                description: info.description.clone(),
            })
            .collect();
        for dir in &cfg.pack_dirs {
            #[derive(Deserialize)]
            struct Manifest {
                pack: kaponir_core::PackInfo,
            }
            // A disabled directory can become inaccessible. Keep its switch and
            // the rest of the catalog available. Enabling still uses load_packs.
            let info = match dir.join("detector.toml").try_exists() {
                Ok(true) => pack_from_dir(dir).ok().map(|p| p.info().clone()),
                Ok(false) => std::fs::read_to_string(dir.join("pack.toml"))
                    .ok()
                    .and_then(|s| toml::from_str::<Manifest>(&s).ok())
                    .map(|m| m.pack),
                Err(_) => None,
            };
            catalog.push(DataPackSetting {
                key: directory_key(dir),
                id: info.as_ref().map(|x| x.id.clone()).unwrap_or_else(|| {
                    dir.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                }),
                version: info.as_ref().map(|x| x.version.clone()).unwrap_or_default(),
                description: info.map(|x| x.description).unwrap_or_default(),
                enabled: !cfg.disabled_pack_dirs.contains(dir),
            });
        }
        Ok(catalog)
    }

    pub(super) fn toggle_pack(&self, key: &str, enabled: bool) -> Result<Engine> {
        if let Some(name) = key.strip_prefix("public/") {
            let mut parts = name.splitn(2, '/');
            if parts.next() == Some(FilenameExceptions::KEY) {
                return self.toggle_filename_exception(parts.next(), enabled);
            }
            let pack =
                serde_json::from_value::<PublicPack>(name.into()).context("unknown public pack")?;
            return self.toggle_public_pack(pack, enabled);
        }
        let path = self.config_path();
        let original = read_pack_settings(&path)?;
        let text = original.as_deref().unwrap_or("");
        let mut cfg: Config = toml::from_str(text)?;
        let mut doc = text.parse::<toml_edit::DocumentMut>()?;
        if BUILTINS.iter().any(|info| info.id == key) {
            if cfg.packs.iter().any(|id| id == key) != enabled {
                if enabled {
                    cfg.packs.push(key.into());
                } else {
                    cfg.packs.retain(|id| id != key);
                }
                doc["packs"] = toml_edit::value(array_of(&cfg.packs)?);
            }
        } else {
            let dir = cfg
                .pack_dirs
                .iter()
                .find(|p| directory_key(p) == key)
                .context("unknown pack")?;
            if cfg.disabled_pack_dirs.contains(dir) == enabled {
                if enabled {
                    cfg.disabled_pack_dirs.retain(|p| p != dir);
                } else {
                    cfg.disabled_pack_dirs.push(dir.clone());
                }
                doc["disabled_pack_dirs"] = toml_edit::value(array_of(&cfg.disabled_pack_dirs)?);
            }
        }
        let engine = self.build_engine(&cfg)?;
        persist_pack_settings(&path, original.as_deref(), &doc.to_string())?;
        Ok(engine)
    }

    fn toggle_filename_exception(&self, extension: Option<&str>, enabled: bool) -> Result<Engine> {
        let path = self.rules_path(Scope::Global);
        let original = read_pack_settings(&path)?;
        let mut sets = self.load_rules()?;
        let cfg = self.load_config()?;
        let mut settings = FilenameExceptions::from_sets(sets.iter().map(|s| (s.scope, &s.file)));
        if let Some(ext) = extension {
            anyhow::ensure!(
                FilenameExceptions::EXTENSIONS.contains(&ext),
                "unknown pack"
            );
            settings.extensions.retain(|e| e != ext);
            if enabled {
                settings.extensions.push(ext.into());
            }
        } else {
            settings.enabled = enabled;
        }
        let index = sets
            .iter()
            .position(|s| s.scope == Scope::Global)
            .unwrap_or_else(|| {
                sets.push(ScopedRules {
                    scope: Scope::Global,
                    file: RuleFile::default(),
                });
                sets.len() - 1
            });
        sets[index].file.filename_exceptions = Some(settings.clone());
        let mut doc = original
            .as_deref()
            .unwrap_or("")
            .parse::<toml_edit::DocumentMut>()?;
        let mut table = toml_edit::InlineTable::new();
        table.insert("enabled", settings.enabled.into());
        table.insert("extensions", array_of(&settings.extensions)?);
        doc["filename_exceptions"] = toml_edit::value(table);
        let engine = self.build_engine_with_rules(&cfg, &sets)?;
        persist_pack_settings(&path, original.as_deref(), &doc.to_string())?;
        Ok(engine)
    }

    fn toggle_public_pack(&self, pack: PublicPack, enabled: bool) -> Result<Engine> {
        let path = self.rules_path(Scope::Global);
        let original = read_pack_settings(&path)?;
        let mut sets = self.load_rules()?;
        let current = pack.enabled(sets.iter().map(|s| (s.scope, &s.file)));
        let cfg = self.load_config()?;
        if current == enabled {
            return self.build_engine_with_rules(&cfg, &sets);
        }
        let selected_in_files = sets.iter().any(|s| s.file.public_packs.contains(&pack));
        if !sets.iter().any(|s| s.scope == Scope::Global) {
            sets.push(ScopedRules {
                scope: Scope::Global,
                file: RuleFile::default(),
            });
        }
        let file = &mut sets
            .iter_mut()
            .find(|s| s.scope == Scope::Global)
            .unwrap()
            .file;
        if enabled {
            file.disabled_public_packs.retain(|&p| p != pack);
            if !selected_in_files {
                file.public_packs.push(pack);
            }
        } else {
            file.disabled_public_packs.push(pack);
        }
        let mut doc = original
            .as_deref()
            .unwrap_or("")
            .parse::<toml_edit::DocumentMut>()?;
        doc["public_packs"] = toml_edit::value(array_of(&file.public_packs)?);
        doc["disabled_public_packs"] = toml_edit::value(array_of(&file.disabled_public_packs)?);
        let engine = self.build_engine_with_rules(&cfg, &sets)?;
        persist_pack_settings(&path, original.as_deref(), &doc.to_string())?;
        Ok(engine)
    }
}
