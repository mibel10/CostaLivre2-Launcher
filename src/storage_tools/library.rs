//! A package library can be intentionally empty. Its identity, unlike active
//! game markers, must survive uninstall and must be present on a reconnected disk.
use crate::install;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io::{self, Read, Write}, path::{Path, PathBuf}};

const ID: &str = "library-id-v1";
const POINTER: &str = "library-location.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Location { path: PathBuf, identity: String }

fn direct(path: &Path, directory: bool) -> Result<fs::Metadata> {
    let m = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(m.file_attributes() & 0x400 == 0, "biblioteca redirecionada");
    }
    ensure!(!m.file_type().is_symlink() && if directory { m.is_dir() } else { m.is_file() },
        "registro ou biblioteca redirecionados");
    Ok(m)
}

fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    ensure!(direct(path, false)?.len() <= limit, "registro da biblioteca excede o limite");
    let mut data = Vec::new();
    fs::File::open(path)?.take(limit + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "registro da biblioteca excede o limite");
    Ok(data)
}

fn identity(root: &Path) -> Result<String> {
    direct(root, true)?;
    let id = String::from_utf8(read(&root.join(ID), 32)?)?;
    ensure!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()), "identidade da biblioteca inválida");
    Ok(id)
}

/// Only adopt a legacy directory while a selected installation proves its origin.
/// Never manufacture this sentinel just because a missing disk's mountpoint exists.
pub fn ensure_identity(root: &Path) -> Result<String> {
    direct(root, true)?;
    match fs::symlink_metadata(root.join(ID)) {
        Ok(_) => return identity(root),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {},
        Err(e) => return Err(e.into()),
    }
    ensure!(install::selected(root).is_some(), "biblioteca sem identidade e sem instalação reconhecida");
    create_identity(root)
}

fn create_identity(root: &Path) -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("não consegui identificar a biblioteca: {e}"))?;
    let id = hex::encode(bytes);
    let mut temp = tempfile::NamedTempFile::new_in(root)?;
    temp.write_all(id.as_bytes())?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(root.join(ID)) {
        Ok(_) => {},
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => return identity(root),
        Err(e) => return Err(e.into()),
    }
    install::sync_dir(root)?;
    Ok(id)
}

pub fn remember(anchor: &Path, root: &Path) -> Result<()> {
    ensure!(root.is_absolute(), "local da biblioteca deve ser absoluto");
    let location = Location { path: root.to_owned(), identity: ensure_identity(root)? };
    let mut temp = tempfile::NamedTempFile::new_in(anchor)?;
    serde_json::to_writer(&mut temp, &location)?;
    temp.as_file().sync_all()?;
    temp.persist(anchor.join(POINTER))?;
    install::sync_dir(anchor)
}

pub fn selected(anchor: &Path) -> Result<PathBuf> {
    let data = match read(&anchor.join(POINTER), 16 * 1024) {
        Ok(data) => data,
        Err(e) if e.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            return Ok(anchor.to_owned()),
        Err(e) => return Err(e),
    };
    if let Ok(location) = serde_json::from_slice::<Location>(&data) {
        ensure!(location.path.is_absolute() && identity(&location.path).ok().as_ref() == Some(&location.identity),
            "biblioteca escolhida indisponível ou disco diferente; reconecte a biblioteca original");
        return Ok(location.path);
    }
    // In-place upgrade of the old string pointer, never fallback to a new profile.
    let path: PathBuf = serde_json::from_slice(&data).context("local da biblioteca inválido")?;
    ensure!(path.is_absolute() && install::selected(&path).is_some(),
        "biblioteca escolhida indisponível; reconecte o disco em vez de criar outro perfil");
    remember(anchor, &path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy(root: &Path) {
        fs::create_dir_all(root.join("active")).unwrap();
        fs::write(root.join("active/1.json"),
            br#"{"tag":"v1","asset_id":1,"directory":"fixture","executable":"CostaLivre2.exe","published":""}"#).unwrap();
    }

    #[test]
    fn moved_library_remains_recognized_after_uninstall_but_not_after_disk_replacement() {
        let anchor = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        legacy(root.path());
        remember(anchor.path(), root.path()).unwrap();
        fs::remove_file(root.path().join("active/1.json")).unwrap();
        assert!(install::selected(root.path()).is_none());
        assert_eq!(selected(anchor.path()).unwrap(), root.path());
        fs::remove_file(root.path().join(ID)).unwrap();
        assert!(selected(anchor.path()).is_err());
        assert!(!root.path().join(ID).exists());
        fs::write(root.path().join(ID), b"ffffffffffffffffffffffffffffffff").unwrap();
        assert!(selected(anchor.path()).is_err());
    }

    #[test]
    fn legacy_pointer_is_upgraded_only_with_positive_installation_evidence() {
        let anchor = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        fs::write(anchor.path().join(POINTER), serde_json::to_vec(root.path()).unwrap()).unwrap();
        assert!(selected(anchor.path()).is_err());
        assert!(!root.path().join(ID).exists());
        legacy(root.path());
        assert_eq!(selected(anchor.path()).unwrap(), root.path());
        fs::remove_file(root.path().join("active/1.json")).unwrap();
        assert_eq!(selected(anchor.path()).unwrap(), root.path());
        let missing = root.path().join("disconnected");
        fs::write(anchor.path().join(POINTER), serde_json::to_vec(&missing).unwrap()).unwrap();
        assert!(selected(anchor.path()).is_err());
        assert!(!missing.exists());
    }
}

/// Only a fresh default library can choose another disk. A missing or damaged
/// managed library must pass through the existing recovery / migration path.
fn first_install_only(anchor: &Path) -> Result<()> {
    direct(anchor, true)?;
    for name in [ID, POINTER, "save-provenance-v1.json", "save-backups", "wine", "proton", "wine-prefix", "proton-prefix"] {
        ensure!(matches!(fs::symlink_metadata(anchor.join(name)), Err(e) if e.kind() == io::ErrorKind::NotFound), "use a recuperação ou transferência da biblioteca existente");
    }
    for name in ["active", "versions"] {
        let dir = anchor.join(name);
        direct(&dir, true)?;
        ensure!(dir.read_dir()?.next().is_none(), "há versões ou arquivos anteriores; use Ferramentas");
    }
    Ok(())
}

/// Preview only. Never open the destination as a managed library until the
/// user has seen the path and confirmed the installation.
pub fn initial_destination(anchor: &Path, parent: &Path, bytes: u64) -> Result<(PathBuf, u64)> {
    first_install_only(anchor)?;
    ensure!(parent.is_absolute(), "informe o caminho absoluto de uma pasta");
    for portion in parent.ancestors() { direct(portion, true)?; }
    let parent = parent.canonicalize()?;
    let target = parent.join("CostaLivre2");
    ensure!(!target.starts_with(anchor.canonicalize()?), "selecione uma pasta fora da biblioteca atual");
    ensure!(matches!(fs::symlink_metadata(&target), Err(e) if e.kind() == io::ErrorKind::NotFound),
        "já existe CostaLivre2 nesse local; escolha outra pasta");
    let free = fs2::available_space(&parent).context("não consegui conferir o espaço disponível")?;
    let space = install::InstallSpace { download: bytes, cached: 0, expanded: None, available: Some(free) };
    ensure!(space.can_confirm(), "espaço insuficiente para o pacote e arquivos temporários");
    Ok((target, free))
}

pub fn choose_initial(anchor: &Path, lock: &install::LauncherLock, path: &Path, bytes: u64,
    init: impl FnOnce(&Path) -> Result<()>) -> Result<install::LauncherLock> {
    ensure!(lock.covers(anchor), "a biblioteca mudou durante a seleção");
    let parent = path.parent().context("destino inválido")?;
    let (current, _) = initial_destination(anchor, parent, bytes)?;
    ensure!(current == path, "a pasta selecionada mudou");
    // Never adopt a pre-existing folder. Create the final directory exclusively
    // before initializing it. Never recursively remove files on errors.
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    created.context("não consegui criar CostaLivre2; verifique as permissões")?;
    direct(path, true)?;
    ensure!(path.canonicalize()? == path, "a pasta criada foi redirecionada");
    let destination_lock = install::lock(path)?;
    create_identity(path)?;
    init(path)?;
    first_install_only(anchor)?;
    remember(anchor, path)?;
    Ok(destination_lock)
}

#[cfg(test)]
mod first_install_tests {
    use super::*;

    #[test]
    fn initial_choice_is_previewed_then_committed_without_adopting_an_existing_path() {
        let home = tempfile::tempdir().unwrap();
        let anchor = home.path().join("default");
        let disk = home.path().join("outro disco");
        fs::create_dir(&disk).unwrap();
        let lock = install::lock(&anchor).unwrap();
        assert!(initial_destination(&anchor, Path::new("relativo"), 100).is_err());
        assert!(initial_destination(&anchor, &anchor, 100).is_err());
        assert!(initial_destination(&anchor, &disk, u64::MAX).is_err());
        let (path, _) = initial_destination(&anchor, &disk, 100).unwrap();
        assert!(!path.exists());
        assert_eq!(selected(&anchor).unwrap(), anchor);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), "preservar").unwrap();
        assert!(choose_initial(&anchor, &lock, &path, 100, |_| Ok(())).is_err());
        assert_eq!(fs::read_to_string(path.join("keep")).unwrap(), "preservar");
        let other = home.path().join("outro");
        fs::create_dir(&other).unwrap();
        let (path, _) = initial_destination(&anchor, &other, 100).unwrap();
        let new_lock = choose_initial(&anchor, &lock, &path, 100, |p| {
            fs::write(p.join("preferences.json"), "{}")?;
            Ok(())
        }).unwrap();
        assert_eq!(selected(&anchor).unwrap(), path);
        assert!(new_lock.covers(&path));
        assert!(initial_destination(&anchor, &disk, 100).is_err());
    }

    #[test]
    fn failed_preparation_never_repoints_anchor_or_adopts_previous_versions() {
        let a = tempfile::tempdir().unwrap();
        let d = tempfile::tempdir().unwrap();
        let lock = install::lock(a.path()).unwrap();
        let (path, _) = initial_destination(a.path(), d.path(), 0).unwrap();
        assert!(choose_initial(a.path(), &lock, &path, 0, |_| anyhow::bail!("write failed")).is_err());
        assert_eq!(selected(a.path()).unwrap(), a.path());
        fs::write(a.path().join("active/old"), "old").unwrap();
        assert!(initial_destination(a.path(), d.path(), 0).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn redirected_folder_is_not_a_destination() {
        let a = tempfile::tempdir().unwrap();
        let d = tempfile::tempdir().unwrap();
        let _lock = install::lock(a.path()).unwrap();
        std::os::unix::fs::symlink(d.path(), a.path().join("redirect")).unwrap();
        assert!(initial_destination(a.path(), &a.path().join("redirect"), 0).is_err());
    }
}
