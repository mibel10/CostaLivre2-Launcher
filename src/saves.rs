//! Back up only the game's known file-backed progress, never account tokens.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn profile() -> Result<PathBuf> {
    let env_path = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    #[cfg(windows)]
    let path = env_path("USERPROFILE")
        .context("perfil Windows não localizado")?
        .join("AppData")
        .join("LocalLow");
    #[cfg(not(windows))]
    let path = env_path("XDG_CONFIG_HOME")
        .or_else(|| env_path("HOME").map(|p| p.join(".config")))
        .context("perfil Linux não localizado")?
        .join("unity3d");
    Ok(path.join("DefaultCompany").join("Costa Livre 2"))
}

fn is_save(name: &str) -> bool {
    let base = name
        .strip_suffix(".0")
        .or_else(|| name.strip_suffix(".1"))
        .unwrap_or(name);
    if matches!(
        base,
        "CostaSlotSelecionado"
            | "CostaBank-v1.json"
            | "CostaBank-solo-2.json"
            | "CostaBank-solo-3.json"
            | "CostaLanBank-v1.json"
            | "CostaPreferencias-v1"
            | "CostaBank-v1.json.contratos-pendentes"
            | "CostaBank-solo-2.json.contratos-pendentes"
            | "CostaBank-solo-3.json.contratos-pendentes"
            | "CostaPrevia-v2-solo-1"
            | "CostaPrevia-v2-solo-2"
            | "CostaPrevia-v2-solo-3"
    ) {
        return true;
    }
    name.strip_suffix(".bak").is_some_and(|base| {
        matches!(
            base,
            "CostaBank-v1.json"
                | "CostaBank-solo-2.json"
                | "CostaBank-solo-3.json"
                | "CostaLanBank-v1.json"
        )
    })
}

pub fn backup(root: &Path, profile: &Path) -> Result<Option<PathBuf>> {
    let entries = match fs::read_dir(profile) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        !fs::symlink_metadata(profile)?.file_type().is_symlink(),
        "perfil redirecionado"
    );
    let mut source = Vec::new();
    let mut total = 0;
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(is_save) {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(meta.file_attributes() & 0x400 == 0, "save redirecionado");
        }
        ensure!(meta.is_file(), "save não é um arquivo regular");
        total += meta.len().min(256 * 1024 * 1024 + 1);
        ensure!(total <= 256 * 1024 * 1024, "backup excede 256 MiB");
        source.push(entry);
    }
    if source.is_empty() {
        return Ok(None);
    }
    let parent = root.join("save-backups");
    fs::create_dir_all(&parent)?;
    let stage = tempfile::Builder::new()
        .prefix("antes-de-voltar-")
        .tempdir_in(&parent)?;
    for entry in source {
        let mut from = fs::File::open(entry.path())?;
        let path = stage.path().join(entry.file_name());
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut to = options.open(path)?;
        std::io::copy(&mut from, &mut to)?;
        to.sync_all()?;
    }
    Ok(Some(stage.keep()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_backup_copies_known_slots_and_leaves_other_local_files_out() {
        let root = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        fs::write(profile.path().join("CostaBank-v1.json.0"), b"transaction").unwrap();
        fs::write(profile.path().join("CostaBank-v1.json.1"), b"older").unwrap();
        fs::write(profile.path().join("prefs"), b"authentication material").unwrap();
        fs::write(
            profile.path().join("CostaPreferencias-v1.0"),
            b"migrated progress",
        )
        .unwrap();
        fs::write(
            profile
                .path()
                .join("CostaBank-v1.json.contratos-pendentes.1"),
            b"durable reward intent",
        )
        .unwrap();
        let saved = backup(root.path(), profile.path()).unwrap().unwrap();
        assert_eq!(
            fs::read(saved.join("CostaBank-v1.json.0")).unwrap(),
            b"transaction"
        );
        assert_eq!(
            fs::read(saved.join("CostaBank-v1.json.1")).unwrap(),
            b"older"
        );
        assert!(!saved.join("prefs").exists());
        assert_eq!(
            fs::read(saved.join("CostaPreferencias-v1.0")).unwrap(),
            b"migrated progress"
        );
        assert_eq!(
            fs::read(saved.join("CostaBank-v1.json.contratos-pendentes.1")).unwrap(),
            b"durable reward intent"
        );
    }
}
