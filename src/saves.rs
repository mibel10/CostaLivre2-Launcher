//! Back up only the game's known file-backed progress, never account tokens.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{self, Read, Write},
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

pub fn profile_for_game(root: &Path, exe: &Path) -> Result<Option<PathBuf>> {
    #[cfg(target_os = "linux")]
    if crate::compat::uses_compat(exe) {
        return crate::compat::linux::profile_path(root, "AppData/LocalLow/DefaultCompany/Costa Livre 2");
    }
    let _ = (root, exe);
    profile().map(Some)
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

const BACKUP_LIMIT: u64 = 256 * 1024 * 1024;
const MAX_BACKUPS: usize = 24;

/// Never delete a user's previous restore points automatically. Stop before
/// copying another one, with enough detail for the user to archive them.
fn check_backup_capacity(parent: &Path) -> Result<()> {
    let mut count = 0;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(|name| name.starts_with("antes-de-voltar-"))
            && entry.file_type()?.is_dir()
        {
            count += 1;
            ensure!(count < MAX_BACKUPS,
                "limite de {MAX_BACKUPS} backups de restauração; mova um backup antigo de {} antes de restaurar",
                parent.display());
        }
    }
    Ok(())
}

fn redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Windows junctions and other reparse points can redirect I/O too.
        meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn copy_exact_snapshot(from: impl Read, mut to: impl Write, expected: u64) -> Result<()> {
    // Guard the actual copy as well as the initial directory scan. If a file
    // changes length during backup, do not activate a different game version.
    let written = io::copy(&mut from.take(expected + 1), &mut to)?;
    ensure!(written == expected, "save mudou durante o backup");
    Ok(())
}

pub fn backup(root: &Path, profile: &Path) -> Result<Option<PathBuf>> {
    let profile_meta = match fs::symlink_metadata(profile) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        profile_meta.is_dir() && !redirected(&profile_meta),
        "perfil redirecionado"
    );
    let entries = fs::read_dir(profile)?;
    let mut source = Vec::new();
    let mut total = 0;
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(is_save) {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        ensure!(
            meta.is_file() && !redirected(&meta),
            "save não é um arquivo regular"
        );
        total += meta.len().min(BACKUP_LIMIT + 1);
        ensure!(total <= BACKUP_LIMIT, "backup excede 256 MiB");
        source.push((entry, meta.len()));
    }
    if source.is_empty() {
        return Ok(None);
    }
    let parent = root.join("save-backups");
    fs::create_dir_all(&parent)?;
    let backup_meta = fs::symlink_metadata(&parent)?;
    ensure!(
        backup_meta.is_dir() && !redirected(&backup_meta),
        "pasta de backup redirecionada"
    );
    check_backup_capacity(&parent)?;
    let stage = tempfile::Builder::new()
        .prefix("antes-de-voltar-")
        .tempdir_in(&parent)?;
    for (entry, expected) in source {
        let current = fs::symlink_metadata(entry.path())?;
        ensure!(
            current.is_file() && !redirected(&current) && current.len() == expected,
            "save mudou durante o backup"
        );
        let from = fs::File::open(entry.path())?;
        let opened = from.metadata()?;
        ensure!(
            opened.is_file() && !redirected(&opened) && opened.len() == expected,
            "save mudou durante o backup"
        );
        let path = stage.path().join(entry.file_name());
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut to = options.open(path)?;
        copy_exact_snapshot(from, &mut to, expected)?;
        to.sync_all()?;
    }
    Ok(Some(stage.keep()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_capacity_never_evicts_existing_restore_points() {
        let fixture = tempfile::tempdir().unwrap();
        let profile = fixture.path().join("profile");
        let root = fixture.path().join("launcher");
        let parent = root.join("save-backups");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&parent).unwrap();
        fs::write(profile.join("CostaBank-v1.json"), b"progress").unwrap();
        for i in 0..MAX_BACKUPS {
            fs::create_dir(parent.join(format!("antes-de-voltar-test-{i}"))).unwrap();
        }
        assert!(backup(&root, &profile).unwrap_err().to_string().contains("mova um backup antigo"));
        assert_eq!(fs::read_dir(&parent).unwrap().count(), MAX_BACKUPS);
        fs::remove_dir(parent.join("antes-de-voltar-test-0")).unwrap();
        let written = backup(&root, &profile).unwrap().unwrap();
        assert_eq!(fs::read(written.join("CostaBank-v1.json")).unwrap(), b"progress");
    }

    #[test]
    fn snapshot_copy_rejects_shrink_and_bounds_growth() {
        for (bytes, expected) in [(&b"short"[..], 6), (&b"much longer"[..], 3)] {
            let mut out = Vec::new();
            assert!(copy_exact_snapshot(bytes, &mut out, expected).is_err());
            assert!(out.len() as u64 <= expected + 1);
        }
        let mut out = Vec::new();
        copy_exact_snapshot(&b"same"[..], &mut out, 4).unwrap();
        assert_eq!(out, b"same");
    }

    #[cfg(unix)]
    #[test]
    fn rollback_backup_refuses_redirected_profile_and_destination() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let somewhere_else = tempfile::tempdir().unwrap();
        fs::write(profile.path().join("CostaBank-v1.json.0"), b"save").unwrap();
        let link = root.path().join("profile-link");
        symlink(profile.path(), &link).unwrap();
        assert!(backup(root.path(), &link).is_err());

        symlink(somewhere_else.path(), root.path().join("save-backups")).unwrap();
        assert!(backup(root.path(), profile.path()).is_err());
        assert!(
            fs::read_dir(somewhere_else.path())
                .unwrap()
                .next()
                .is_none()
        );
    }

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
