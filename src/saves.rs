//! Local save backups and observed release provenance.
mod creative;
mod preferences;

use crate::install::Installed;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const PRODUCT: &str = "Costa Livre 2";
const COMPANY: &str = "DefaultCompany";
#[cfg(target_os = "linux")]
const COMPAT_TAIL: &str = "AppData/LocalLow/DefaultCompany/Costa Livre 2";

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

pub fn profile() -> Result<PathBuf> {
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
    Ok(path.join(COMPANY).join(PRODUCT))
}

pub fn profile_for_game(root: &Path, exe: &Path) -> Result<Option<PathBuf>> {
    #[cfg(target_os = "linux")]
    if crate::compat::uses_compat(exe) {
        return crate::compat::linux::profile_path(root, COMPAT_TAIL);
    }
    let _ = (root, exe);
    profile().map(Some)
}

fn transaction_name(name: &str) -> Option<&str> {
    let name = name.strip_suffix(".anterior").unwrap_or(name);
    let base = name.strip_suffix(".0").or_else(|| name.strip_suffix(".1"))?;
    match base {
        "CostaPreferencias-v1" | creative::RACES => Some(base),
        _ => None,
    }
}

fn transaction_payload(bytes: &[u8]) -> Option<&[u8]> {
    if !(41..=(64 * 1024 * 1024 + 40)).contains(&bytes.len()) { return None; }
    let revision: [u8; 8] = bytes[..8].try_into().ok()?;
    if i64::from_le_bytes(revision) <= 0 { return None; }
    let mut sha = Sha256::new();
    sha.update(revision);
    sha.update(&bytes[40..]);
    (sha.finalize()[..] == bytes[8..40]).then_some(&bytes[40..])
}

fn is_save(name: &str) -> bool {
    if transaction_name(name).is_some() { return true; }
    // Other known transaction types keep the reserve's exact filename so the
    // game decides when to use it, just as it does in the original profile.
    let name = match name.strip_suffix(".anterior") {
        Some(used) if used.ends_with(".0") || used.ends_with(".1") => used,
        Some(_) => return false,
        None => name,
    };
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
            | "CostaBank-v1.json.contratos-pendentes"
            | "CostaBank-solo-2.json.contratos-pendentes"
            | "CostaBank-solo-3.json.contratos-pendentes"
            | "CostaPrevia-v2-solo-1"
            | "CostaPrevia-v2-solo-2"
            | "CostaPrevia-v2-solo-3"
    ) {
        return true;
    }
    name.strip_suffix(".bak")
        .or_else(|| name.strip_suffix(".old"))
        .is_some_and(|base| {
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
fn check_backup_capacity(parent: &Path, prefix: &str) -> Result<()> {
    let mut count = 0;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(prefix))
            && entry.file_type()?.is_dir()
        {
            count += 1;
            ensure!(
                count < MAX_BACKUPS,
                "limite de {MAX_BACKUPS} backups; mova um backup antigo de {} para liberar espaço",
                parent.display()
            );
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

fn save_files(
    profile: &Path,
    accepts: impl Fn(&str) -> bool,
    total: &mut u64,
) -> Result<Vec<(fs::DirEntry, u64)>> {
    let profile_meta = match fs::symlink_metadata(profile) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        profile_meta.is_dir() && !redirected(&profile_meta),
        "perfil redirecionado"
    );
    let entries = fs::read_dir(profile)?;
    let mut source = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(&accepts) {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        ensure!(
            meta.is_file() && !redirected(&meta),
            "save não é um arquivo regular"
        );
        *total += meta.len().min(BACKUP_LIMIT + 1);
        ensure!(*total <= BACKUP_LIMIT, "backup excede 256 MiB");
        source.push((entry, meta.len()));
    }
    Ok(source)
}

fn backup_parent(root: &Path) -> Result<PathBuf> {
    let parent = root.join("save-backups");
    match fs::create_dir(&parent) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let backup_meta = fs::symlink_metadata(&parent)?;
    ensure!(
        backup_meta.is_dir() && !redirected(&backup_meta),
        "pasta de backup redirecionada"
    );
    Ok(parent)
}

pub(crate) fn checked_open(entry: &fs::DirEntry, expected: u64) -> Result<fs::File> {
    let current = fs::symlink_metadata(entry.path())?;
    ensure!(
        current.is_file() && !redirected(&current) && current.len() == expected,
        "save mudou durante a leitura"
    );
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        // O_NOFOLLOW; prevents a substituted symlink from being opened.
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x20000);
    }
    #[cfg(windows)]
    {
        // FILE_FLAG_OPEN_REPARSE_POINT; inspect the link, not its target.
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let from = options.open(entry.path())?;
    let opened = from.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            opened.nlink() == 1 && opened.ino() == current.ino() && opened.dev() == current.dev(),
            "save foi substituído ou é compartilhado por link"
        );
    }
    ensure!(
        opened.is_file() && !redirected(&opened) && opened.len() == expected,
        "save mudou durante a leitura"
    );
    Ok(from)
}

fn copy_files(stage: &Path, source: Vec<(fs::DirEntry, u64)>) -> Result<usize> {
    let names: BTreeSet<_> = source.iter().map(|(entry, _)| entry.file_name()).collect();
    let mut transactions: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (entry, expected) in source {
        let filename = entry.file_name();
        let name = filename.to_str().context("nome inesperado no save")?;
        let restored = name.strip_suffix(".anterior").unwrap_or(name);
        let family = transaction_name(name);
        // The Unity reader uses .anterior only when its primary file is absent.
        if family.is_some() && restored != name && names.contains(std::ffi::OsStr::new(restored)) {
            continue;
        }
        let from = checked_open(&entry, expected)?;
        let before = from.metadata()?.modified()?;
        let projected = if let Some(family) = family {
            let counts = transactions.entry(family.to_owned()).or_default();
            let max = if family == creative::RACES { creative::MAX_RACE_TRANSACTION }
                else { 64 * 1024 * 1024 + 40 };
            let mut raw = Vec::new();
            if expected <= max { copy_exact_snapshot(&from, &mut raw, expected)?; }
            ensure!(from.metadata()?.modified()? == before, "save mudou durante o backup");
            let Some(payload) = transaction_payload(&raw) else { counts.1 += 1; continue };
            let projected = if family == creative::RACES {
                if !creative::races(payload) { counts.1 += 1; continue }
                raw
            } else {
                // A valid transaction with an unsupported schema must not be
                // silently downgraded: formatting errors still stop publication.
                preferences::sanitize_with_revision(&raw[..8], payload)
                    .context("não consegui preservar o progresso das preferências com segurança")?
            };
            counts.0 += 1;
            Some(projected)
        } else { None };

        let path = stage.join(if family.is_some() { restored } else { name });
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut to = options.open(path)?;
        if let Some(projected) = projected {
            to.write_all(&projected)?;
        } else {
            copy_exact_snapshot(&from, &mut to, expected)?;
        }
        ensure!(from.metadata()?.modified()? == before, "save mudou durante o backup");
        to.sync_all()?;
    }
    let mut skipped = 0;
    for (name, (good, bad)) in transactions {
        ensure!(good > 0, "nenhuma geração íntegra de {name}; backup não publicado");
        skipped += bad;
    }
    crate::install::sync_dir(stage)?;
    Ok(skipped)
}

#[derive(Debug)]
pub struct Backup {
    pub path: PathBuf,
    pub skipped_invalid: usize,
}

impl Backup {
    pub fn warning(&self) -> &'static str {
        if self.skipped_invalid > 0 {
            " Uma geração corrompida foi ignorada e a geração íntegra foi preservada."
        } else { "" }
    }
}

pub fn backup(root: &Path, profile: &Path) -> Result<Option<PathBuf>> {
    backup_checked(root, profile, || Ok(()))
}

pub fn backup_checked(root: &Path, profile: &Path, validate_lease: impl Fn() -> Result<()>) -> Result<Option<PathBuf>> {
    backup_profiles_with_prefix(root, vec![("Perfil", profile.to_owned())], "antes-de-voltar-", true, validate_lease)
        .map(|backup| backup.map(|backup| backup.path))
}

/// Snapshot both profiles before selecting a different player family. The
/// caller retains the native lease and the applicable Windows lease(s).
pub fn backup_transition_checked(root: &Path, current: &Path, previous: &Path,
    validate_lease: impl Fn() -> Result<()>) -> Result<Option<Backup>>
{
    let profiles = transition_profiles(profile_for_game(root, current)?, profile_for_game(root, previous)?);
    backup_profiles_with_prefix(root, profiles, "antes-de-voltar-", true, validate_lease)
}

fn transition_profiles(from: Option<PathBuf>, to: Option<PathBuf>) -> Vec<(&'static str, PathBuf)> {
    let mut profiles = Vec::new();
    if let Some(path) = from.as_ref() { profiles.push(("Perfil-atual", path.clone())); }
    if let Some(path) = to
        && !from.as_ref().is_some_and(|prior| prior == &path || prior.canonicalize().ok()
            .is_some_and(|x| path.canonicalize().ok() == Some(x)))
    {
        profiles.push(("Perfil-de-destino", path));
    }
    profiles
}

/// Caller must hold the profile lease and ensure no managed game process is running.
pub fn backup_all(root: &Path) -> Result<Option<PathBuf>> {
    backup_all_checked(root, || Ok(())).map(|backup| backup.map(|backup| backup.path))
}

pub fn backup_all_checked(root: &Path, validate_lease: impl Fn() -> Result<()>) -> Result<Option<Backup>> {
    let native = profile()?;
    let mut profiles = vec![(
        if cfg!(windows) { "Windows" } else { "Linux" },
        native.clone(),
    )];
    #[cfg(target_os = "linux")]
    if let Some(home) = env_path("HOME") {
        let legacy = home.join(".config/unity3d").join(COMPANY).join(PRODUCT);
        if legacy != native
            && native
                .canonicalize()
                .ok()
                .is_none_or(|p| legacy.canonicalize().ok() != Some(p))
        {
            profiles.push(("Linux-legado", legacy));
        }
    }
    #[cfg(target_os = "linux")]
    for (label, prefix) in [("Wine", "wine-prefix"), ("Proton", "proton-prefix")] {
        for path in dedicated_profiles(&root.join(prefix))? {
            profiles.push((label, path));
        }
    }
    backup_profiles_checked(root, profiles, validate_lease)
}

#[cfg(target_os = "linux")]
fn dedicated_profiles(prefix: &Path) -> Result<Vec<PathBuf>> {
    let Some(prefix) = regular_directory(prefix)? else {
        return Ok(Vec::new());
    };
    let Some(users) = regular_directory(&prefix.join("drive_c/users"))? else {
        return Ok(Vec::new());
    };
    ensure!(
        users.starts_with(&prefix),
        "pasta de usuários fora do prefixo"
    );
    let mut profiles = Vec::new();
    for entry in fs::read_dir(&users)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if let Some(path) = regular_directory(&entry.path().join(COMPAT_TAIL))? {
            ensure!(
                path.starts_with(entry.path()),
                "perfil do jogo fora do usuário do prefixo"
            );
            profiles.push(path);
        }
    }
    profiles.sort();
    Ok(profiles)
}

fn selected_runner(root: &Path, exe: &Path) -> Result<Option<crate::compat::Runner>> {
    #[cfg(target_os = "linux")]
    if crate::compat::uses_compat(exe) {
        return crate::compat::selected_runner(root).map(Some);
    }
    let _ = (root, exe);
    Ok(None)
}

fn regular_directory(path: &Path) -> Result<Option<PathBuf>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.is_dir() && !redirected(&meta),
                "pasta do perfil redirecionada"
            );
            Ok(Some(path.canonicalize()?))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn backup_profiles(root: &Path, profiles: Vec<(&'static str, PathBuf)>) -> Result<Option<PathBuf>> {
    backup_profiles_checked(root, profiles, || Ok(())).map(|backup| backup.map(|backup| backup.path))
}

fn backup_profiles_checked(root: &Path, profiles: Vec<(&'static str, PathBuf)>, validate_lease: impl Fn() -> Result<()>) -> Result<Option<Backup>> {
    backup_profiles_with_prefix(root, profiles, "manual-", false, validate_lease)
}

fn backup_profiles_with_prefix(root: &Path, profiles: Vec<(&'static str, PathBuf)>,
    prefix: &str, flat_if_single: bool, validate_lease: impl Fn() -> Result<()>) -> Result<Option<Backup>>
{
    validate_lease()?;
    let mut total = 0;
    let mut snapshots = Vec::new();
    for (label, profile) in profiles {
        let files = save_files(&profile, is_save, &mut total)?;
        if !files.is_empty() { snapshots.push((label, files)); }
    }
    if snapshots.is_empty() { return Ok(None); }
    fs::create_dir_all(root)?;
    let parent = backup_parent(root)?;
    check_backup_capacity(&parent, prefix)?;
    let stage = tempfile::Builder::new()
        .prefix(".backup-em-andamento-")
        .tempdir_in(&parent)?;
    let flat = flat_if_single && snapshots.len() == 1;
    let mut skipped_invalid = 0;
    for (index, (label, files)) in snapshots.into_iter().enumerate() {
        let destination = if flat { stage.path().to_owned() } else {
            let path = stage.path().join(format!("{label}-{}", index + 1));
            fs::create_dir(&path)?;
            path
        };
        skipped_invalid += copy_files(&destination, files)?;
    }
    crate::install::sync_dir(stage.path())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let unique = stage.path().file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".backup-em-andamento-"))
        .context("não consegui criar um nome para o backup")?;
    let completed = parent.join(format!("{prefix}{stamp}-{unique}"));
    ensure!(!completed.exists(), "já existe um backup com esse nome");
    validate_lease()?;
    fs::rename(stage.path(), &completed)?;
    crate::install::sync_dir(&parent)?;
    Ok(Some(Backup { path: completed, skipped_invalid }))
}

#[derive(Clone, Serialize, Deserialize)]
struct BuildIdentity {
    tag: String,
    published: String,
}

impl BuildIdentity {
    fn from_install(version: &Installed) -> Option<Self> {
        let id = Self {
            tag: version.tag.clone(),
            published: version.published.clone(),
        };
        (version.asset_id != 0 && id.known()).then_some(id)
    }

    fn known(&self) -> bool {
        // GitHub Releases' published_at is UTC, whole-second RFC 3339.
        let b = self.published.as_bytes();
        b.len() == 20
            && [b[4], b[7], b[10], b[13], b[16], b[19]] == *b"--T::Z"
            && b.iter()
                .enumerate()
                .all(|(i, x)| [4, 7, 10, 13, 16, 19].contains(&i) || x.is_ascii_digit())
            && !self.tag.is_empty()
            && self.tag.len() <= 160
            && !self.tag.chars().any(char::is_control)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Attribution {
    digest: String,
    build: BuildIdentity,
}
type Fingerprints = BTreeMap<String, String>;
type Provenance = BTreeMap<String, BTreeMap<String, Attribution>>;
const PROVENANCE_LIMIT: u64 = 1024 * 1024;
const PROVENANCE: &str = "save-provenance-v1.json";

fn read_provenance(root: &Path) -> Result<Provenance> {
    let path = root.join(PROVENANCE);
    let m = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        m.is_file() && !redirected(&m) && m.len() <= PROVENANCE_LIMIT,
        "registro local dos saves inválido"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(PROVENANCE_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        (bytes.len() as u64) <= PROVENANCE_LIMIT,
        "registro local dos saves inválido"
    );
    serde_json::from_slice(&bytes).context("não consegui ler o registro local dos saves")
}

fn progress_file(name: &str) -> bool {
    // Only transactional progress files. Menu previews and preferences may
    // change without saving progress; legacy bytes don't establish a build.
    is_save(name)
        && (name.ends_with(".0") || name.ends_with(".1"))
        && (name.starts_with("CostaBank-") || name.starts_with("CostaLanBank-"))
}

fn fingerprint_dir(path: &Path) -> Result<Fingerprints> {
    let mut fingerprints = BTreeMap::new();
    for (entry, len) in save_files(path, progress_file, &mut 0)? {
        // CostaArquivoTransacional: revision (8 LE bytes), hash (32), payload.
        if len <= 40 || len > 64 * 1024 * 1024 + 40 {
            continue;
        }
        let mut f = checked_open(&entry, len)?;
        let before = f.metadata()?.modified()?;
        let mut revision = [0; 8];
        let mut checksum = [0; 32];
        f.read_exact(&mut revision)?;
        f.read_exact(&mut checksum)?;
        if i64::from_le_bytes(revision) <= 0 {
            continue;
        }
        let mut sha = Sha256::new();
        sha.update(revision);
        let mut reader = (&mut f).take(len - 40 + 1);
        let mut n = 0;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let read = reader.read(&mut buf)?;
            if read == 0 {
                break;
            }
            n += read as u64;
            sha.update(&buf[..read]);
        }
        drop(reader);
        ensure!(
            n == len - 40 && f.metadata()?.modified()? == before,
            "save mudou durante a leitura"
        );
        let computed = sha.finalize();
        if computed[..] == checksum {
            fingerprints.insert(
                entry.file_name().to_string_lossy().into_owned(),
                hex::encode(computed),
            );
        }
    }
    Ok(fingerprints)
}

fn profile_key(path: &Path) -> String {
    // Keep absolute paths and account/OS usernames out of this metadata file.
    hex::encode(Sha256::digest(path.as_os_str().as_encoded_bytes()))
}

fn stable_profile_key(root: &Path, path: &Path) -> String {
    if let Ok(root) = root.canonicalize()
        && let Ok(relative) = path.strip_prefix(&root)
        && relative.components().next().is_some_and(|c| matches!(c.as_os_str().to_str(), Some("wine-prefix" | "proton-prefix")))
    {
        let mut sha = Sha256::new();
        sha.update(b"cl2-compat-profile-v2\0");
        sha.update(relative.as_os_str().as_encoded_bytes());
        return hex::encode(sha.finalize());
    }
    profile_key(path)
}

/// Called under the profile lease, before copying the library. Upgrade legacy
/// absolute-path keys only for actual in-prefix saves with matching fingerprints.
/// Native saves keep their original identity; nothing in the save is rewritten.
pub fn migrate_provenance_for_move(root: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut state = read_provenance(root)?;
        let mut changed = false;
        for prefix in ["wine-prefix", "proton-prefix"] {
            for path in dedicated_profiles(&root.join(prefix))? {
                let old = profile_key(&path);
                let new = stable_profile_key(root, &path);
                if old == new { continue; }
                let current = fingerprint_dir(&path)?;
                let Some(previous) = state.get(&old).cloned() else { continue; };
                for (name, saved) in previous {
                    if !saved.build.known() || current.get(&name) != Some(&saved.digest) { continue; }
                    let target = state.entry(new.clone()).or_default();
                    let replace = target.get(&name).is_none_or(|v| v.digest != saved.digest
                        || v.build.published < saved.build.published);
                    if replace { target.insert(name, saved); changed = true; }
                }
            }
        }
        if changed { write_provenance(root, &state)?; }
    }
    let _ = root;
    Ok(())
}

fn write_provenance(root: &Path, state: &Provenance) -> Result<()> {
    let bytes = serde_json::to_vec(state)?;
    ensure!(bytes.len() as u64 <= PROVENANCE_LIMIT, "registro local dos saves atingiu o limite");
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(root.join(PROVENANCE))?;
    crate::install::sync_dir(root)
}

pub struct Observation {
    version: Installed,
    build: Option<BuildIdentity>,
    before: Option<(PathBuf, Fingerprints)>,
    runner: Option<crate::compat::Runner>,
}

/// Snapshot only local progress, before launching the managed executable.
pub fn begin_observation(root: &Path, version: &Installed) -> Result<Observation> {
    let build = BuildIdentity::from_install(version);
    let runner = if build.is_some() {
        selected_runner(root, &version.executable)?
    } else {
        None
    };
    let before = if build.is_some() {
        profile_for_game(root, &version.executable)?
            .map(|path| regular_directory(&path))
            .transpose()?
            .flatten()
            .map(|path| fingerprint_dir(&path).map(|files| (path, files)))
            .transpose()?
    } else {
        None
    };
    Ok(Observation {
        version: version.clone(),
        build,
        before,
        runner,
    })
}

impl Observation {
    /// Use only after the launched child and Unity's profile lock have exited.
    pub fn finish(self, root: &Path) -> Result<()> {
        let Some(build) = self.build else {
            return Ok(());
        };
        let _lease = crate::game_process::profile::lease_library(root)?;
        if self.runner != selected_runner(root, &self.version.executable)?
            || crate::game_process::running(root)?
        {
            return Ok(());
        }
        let Some(path) = profile_for_game(root, &self.version.executable)?
            .map(|path| regular_directory(&path))
            .transpose()?
            .flatten()
        else {
            return Ok(());
        };
        _lease.check()?;
        finish_observation(root, &path, self.before, build)
    }
}

fn finish_observation(
    root: &Path,
    path: &Path,
    before: Option<(PathBuf, Fingerprints)>,
    build: BuildIdentity,
) -> Result<()> {
    let before = match before {
        Some((original, files)) if original == path => files,
        Some(_) => return Ok(()), // runtime or user changed; don't guess
        None => BTreeMap::new(),
    };
    let changed: Vec<_> = fingerprint_dir(path)?
        .into_iter()
        .filter(|(name, digest)| before.get(name) != Some(digest))
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    let mut state = read_provenance(root)?;
    let profile = state.entry(stable_profile_key(root, path)).or_default();
    for (name, digest) in changed {
        profile.insert(
            name,
            Attribution {
                digest,
                build: build.clone(),
            },
        );
    }
    write_provenance(root, &state)
}

/// Warning only when today's actual save bytes match a tracked newer release.
/// No warning is not a guarantee: externally played and pre-existing saves
/// have no reliable release provenance until their content actually changes.
pub fn version_warning(root: &Path, version: &Installed) -> Result<Option<String>> {
    let Some(target) = BuildIdentity::from_install(version) else {
        return Ok(None);
    };
    let state = read_provenance(root)?;
    if state.is_empty() {
        return Ok(None);
    }
    let Some(path) = profile_for_game(root, &version.executable)?
        .map(|path| regular_directory(&path))
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    warning_for_profile(root, &path, &target, &state)
}

fn warning_for_profile(
    root: &Path,
    path: &Path,
    target: &BuildIdentity,
    state: &Provenance,
) -> Result<Option<String>> {
    // Retain legacy evidence until it is safely migrated; neither lookup infers
    // a build from a filename or assigns provenance to different save bytes.
    let previous = [stable_profile_key(root, path), profile_key(path)].into_iter()
        .filter_map(|key| state.get(&key)).flat_map(|entries| entries.iter()).collect::<Vec<_>>();
    if !previous
        .iter()
        .any(|(_, saved)| saved.build.known() && saved.build.published > target.published)
    {
        return Ok(None);
    }
    let current = fingerprint_dir(path)?;
    let newer = previous
        .into_iter()
        .filter(|(name, saved)| {
            saved.build.known()
                && saved.build.published > target.published
                && current.get(*name) == Some(&saved.digest)
        })
        .max_by(|(_, a), (_, b)| a.build.published.cmp(&b.build.published));
    Ok(newer.map(|(_, saved)| format!(
        "Este perfil ainda tem progresso gravado em {}. A versão {} é anterior e pode não ler esse progresso. Faça backup antes de jogar.",
        saved.build.tag, target.tag
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_save(path: &Path, content: &[u8]) {
        let revision = 1i64.to_le_bytes();
        let mut sha = Sha256::new();
        sha.update(revision);
        sha.update(content);
        let mut data = revision.to_vec();
        data.extend(sha.finalize());
        data.extend(content);
        fs::write(path, data).unwrap();
    }

    #[test]
    fn manual_backup_preserves_legacy_and_current_progress_but_never_copies_account_files() {
        let root = tempfile::tempdir().unwrap();
        let native = tempfile::tempdir().unwrap();
        let compat = tempfile::tempdir().unwrap();
        fs::write(
            native.path().join("CostaBank-v1.json.old"),
            b"legacy progress",
        )
        .unwrap();
        fs::write(
            compat.path().join("CostaBank-v1.json.0"),
            b"current progress",
        )
        .unwrap();
        for private in [
            "prefs",
            "user.reg",
            "social-session.json",
            "Player.log",
        ] {
            fs::write(compat.path().join(private), b"private").unwrap();
        }
        valid_save(&compat.path().join("CostaPreferencias-v1.0"),
            br#"{"versao":1,"valores":[{"chave":"CostaProgress.XP","tipo":1,"inteiro":500},{"chave":"CostaResumeKey","tipo":3,"texto":"SECRET"}]}"#);
        let backup = backup_profiles(
            root.path(),
            vec![
                ("Linux", native.path().to_owned()),
                ("Wine", compat.path().to_owned()),
            ],
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            fs::read(backup.join("Linux-1/CostaBank-v1.json.old")).unwrap(),
            b"legacy progress"
        );
        assert_eq!(
            fs::read(backup.join("Wine-2/CostaBank-v1.json.0")).unwrap(),
            b"current progress"
        );
        assert_eq!(fs::read_dir(backup.join("Wine-2")).unwrap().count(), 2);
        let preferences = fs::read(backup.join("Wine-2/CostaPreferencias-v1.0")).unwrap();
        assert!(String::from_utf8_lossy(&preferences[40..]).contains("CostaProgress.XP"));
        assert!(!String::from_utf8_lossy(&preferences[40..]).contains("SECRET"));
        let empty = tempfile::tempdir().unwrap();
        assert!(
            backup_profiles(root.path(), vec![("Linux", empty.path().to_owned())])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn backup_reopens_real_created_track_and_all_mission_slot_shapes() {
        let root = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let mut race = 1i32.to_le_bytes().to_vec();
        race.extend([2, 3]);
        for x in [0f32, 12.0, 24.0] {
            for coordinate in [x, 1.0, 0.0] { race.extend(coordinate.to_le_bytes()); }
        }
        race.extend([1,0, 1,0, 1,0]);
        let file = "CostaCorridasCriadas23-v1.0";
        valid_save(&profile.path().join(file), &race);
        assert!(creative::races(&race));
        let preferences = serde_json::json!({"versao":1,"valores":[
            {"chave":"CriacaoMissao-v1-0","tipo":3,"texto":"M23|0|0,0,1,1|1,6,1,1"},
            {"chave":"CostaSlot2.CriacaoMissao-v1-3","tipo":3,"texto":"M23|300"},
            {"chave":"CostaSlot3.CriacaoMissao-v1-2","tipo":3,"texto":"M23|600|1,0,1,1"},
            {"chave":"CriacaoMissao-v1-4","tipo":3,"texto":"PRIVATE"},
            {"chave":"CostaResumeKey","tipo":3,"texto":"PRIVATE"}
        ]});
        valid_save(&profile.path().join("CostaPreferencias-v1.0"), &serde_json::to_vec(&preferences).unwrap());
        let backup = backup(root.path(), profile.path()).unwrap().unwrap();
        let restored_race = fs::read(backup.join(file)).unwrap();
        assert_eq!(transaction_payload(&restored_race), Some(race.as_slice()));
        let restored = fs::read(backup.join("CostaPreferencias-v1.0")).unwrap();
        let restored_prefs: serde_json::Value = serde_json::from_slice(transaction_payload(&restored).unwrap()).unwrap();
        let entries = restored_prefs["valores"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["texto"], "M23|0|0,0,1,1|1,6,1,1");
        assert_eq!(entries[1]["texto"], "M23|300");
        assert_eq!(entries[2]["texto"], "M23|600|1,0,1,1");
        assert!(!creative::mission("M23|60|1,0,1,0|0,1,1,0")); // Unrealistically close points.
        assert!(!creative::mission("M23|60|1,NaN,1,0"));
    }

    #[test]
    fn backup_recovers_preference_generation_without_silently_accepting_all_invalid() {
        let root = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let save = profile.path().join("CostaPreferencias-v1.0");
        let reserve = profile.path().join("CostaPreferencias-v1.0.anterior");
        let corrupt = profile.path().join("CostaPreferencias-v1.1");
        let pref = br#"{"versao":1,"valores":[{"chave":"CostaProgress.XP","tipo":1,"inteiro":500}]}"#;
        valid_save(&reserve, pref);
        fs::write(&corrupt, b"truncated").unwrap();
        let profiles = vec![("Linux", profile.path().to_owned())];
        let backup = backup_profiles_checked(root.path(), profiles.clone(), || Ok(())).unwrap().unwrap();
        assert_eq!(backup.skipped_invalid, 1);
        assert!(backup.warning().contains("corrompida"));
        let restored = fs::read(backup.path.join("Linux-1/CostaPreferencias-v1.0")).unwrap();
        assert!(transaction_payload(&restored).is_some());
        assert!(!backup.path.join("Linux-1/CostaPreferencias-v1.1").exists());
        assert_eq!(fs::read(&corrupt).unwrap(), b"truncated");
        valid_save(&save, pref);
        let backup = backup_profiles_checked(root.path(), profiles.clone(), || Ok(())).unwrap().unwrap();
        assert_eq!(backup.skipped_invalid, 1);
        fs::remove_file(&reserve).unwrap();
        fs::write(&save, b"truncated").unwrap();
        assert!(backup_profiles_checked(root.path(), profiles, || Ok(())).is_err());
    }

    #[test]
    fn rollback_snapshot_preserves_both_profiles_without_merging_and_deduplicates_one() {
        let root = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        for (path, bytes) in [(a.path(), &[1u8][..]), (b.path(), &[2u8][..])] {
            fs::write(path.join("CostaBank-v1.json"), bytes).unwrap();
        }
        let from = Some(a.path().to_owned());
        assert_eq!(transition_profiles(from.clone(), from.clone()).len(), 1);
        let profiles = transition_profiles(from, Some(b.path().to_owned()));
        let backup = backup_profiles_with_prefix(root.path(), profiles, "antes-de-voltar-", true, || Ok(())).unwrap().unwrap();
        assert_eq!(fs::read(backup.path.join("Perfil-atual-1/CostaBank-v1.json")).unwrap(), [1]);
        assert_eq!(fs::read(backup.path.join("Perfil-de-destino-2/CostaBank-v1.json")).unwrap(), [2]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn discovers_both_dedicated_prefixes_and_rejects_outside_users() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        for runtime in ["wine-prefix", "proton-prefix"] {
            let prefix = root.path().join(runtime);
            let profile = prefix
                .join("drive_c/users/unexpected-name")
                .join(COMPAT_TAIL);
            fs::create_dir_all(&profile).unwrap();
            assert_eq!(dedicated_profiles(&prefix).unwrap(), [profile]);
        }
        let bad = root.path().join("redirected");
        fs::create_dir(&bad).unwrap();
        symlink(
            root.path().join("proton-prefix/drive_c"),
            bad.join("drive_c"),
        )
        .unwrap();
        assert!(dedicated_profiles(&bad).is_err());
    }

    #[test]
    fn only_changed_current_progress_bytes_get_a_release_warning() {
        let root = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let game_data = profile.path().join("CostaBank-v1.json.0");
        let preference = profile.path().join("CostaPreferencias-v1.0");
        valid_save(&game_data, b"existing unknown save");
        let newer = BuildIdentity {
            tag: "beta-10".into(),
            published: "2026-12-04T16:00:00Z".into(),
        };
        let older = BuildIdentity {
            tag: "beta-9".into(),
            published: "2026-11-30T17:00:00Z".into(),
        };
        let snapshot = || {
            Some((
                profile.path().to_owned(),
                fingerprint_dir(profile.path()).unwrap(),
            ))
        };
        let before = snapshot();
        valid_save(&preference, b"new settings only");
        finish_observation(root.path(), profile.path(), before, newer.clone()).unwrap();
        assert!(read_provenance(root.path()).unwrap().is_empty());

        let before = snapshot();
        valid_save(&game_data, b"changed progress");
        finish_observation(root.path(), profile.path(), before, newer.clone()).unwrap();
        let state = read_provenance(root.path()).unwrap();
        assert!(
            warning_for_profile(root.path(), profile.path(), &older, &state)
                .unwrap()
                .unwrap()
                .contains("beta-10")
        );
        assert!(
            warning_for_profile(root.path(), profile.path(), &newer, &state)
                .unwrap()
                .is_none()
        );

        fs::write(&game_data, b"replaced or corrupt save").unwrap();
        assert!(
            warning_for_profile(root.path(), profile.path(), &older, &state)
                .unwrap()
                .is_none()
        );
        valid_save(&game_data, b"progress changed externally");
        assert!(
            warning_for_profile(root.path(), profile.path(), &older, &state)
                .unwrap()
                .is_none()
        );
    }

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
        assert!(
            backup(&root, &profile)
                .unwrap_err()
                .to_string()
                .contains("mova um backup antigo")
        );
        assert_eq!(fs::read_dir(&parent).unwrap().count(), MAX_BACKUPS);
        fs::remove_dir(parent.join("antes-de-voltar-test-0")).unwrap();
        let written = backup(&root, &profile).unwrap().unwrap();
        assert_eq!(
            fs::read(written.join("CostaBank-v1.json")).unwrap(),
            b"progress"
        );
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
        valid_save(&profile.path().join("CostaPreferencias-v1.0"),
            br#"{"versao":1,"valores":[{"chave":"CostaAch.buy_car","tipo":1,"inteiro":1},{"chave":"CostaRelayAddress","tipo":3,"texto":"SECRET"}]}"#);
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
        let preferences = fs::read(saved.join("CostaPreferencias-v1.0")).unwrap();
        assert!(super::preferences::sanitize(&preferences).is_ok());
        let text = String::from_utf8_lossy(&preferences[40..]);
        assert!(text.contains("CostaAch.buy_car"));
        assert!(!text.contains("SECRET"));
        assert_eq!(
            fs::read(saved.join("CostaBank-v1.json.contratos-pendentes.1")).unwrap(),
            b"durable reward intent"
        );
    }

    #[test]
    fn preferences_only_progress_is_backed_up_and_corruption_never_publishes_a_partial_backup() {
        let root = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        valid_save(&profile.path().join("CostaPreferencias-v1.0"),
            br#"{"versao":1,"valores":[{"chave":"CostaSlot2.CostaProgress.Perks","tipo":1,"inteiro":7}]}"#);
        let saved = backup_profiles(root.path(), vec![("Windows", profile.path().to_owned())]).unwrap().unwrap();
        assert!(saved.join("Windows-1/CostaPreferencias-v1.0").is_file());
        fs::write(profile.path().join("CostaPreferencias-v1.0"), b"corrupted").unwrap();
        assert!(backup_profiles(root.path(), vec![("Windows", profile.path().to_owned())]).is_err());
        assert_eq!(fs::read_dir(root.path().join("save-backups")).unwrap().count(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn legacy_provenance_is_migrated_before_moving_both_prefixes_without_inventing_attribution() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let newer = BuildIdentity { tag: "new".into(), published: "2026-12-04T16:00:00Z".into() };
        let older = BuildIdentity { tag: "old".into(), published: "2026-11-30T17:00:00Z".into() };
        let mut state = Provenance::new();
        for prefix in ["wine-prefix", "proton-prefix"] {
            let relative = Path::new(prefix).join("drive_c/users/test").join(COMPAT_TAIL);
            let path = source.path().join(&relative);
            fs::create_dir_all(&path).unwrap();
            valid_save(&path.join("CostaBank-v1.json.0"), b"new progress");
            let path = path.canonicalize().unwrap();
            let digest = fingerprint_dir(&path).unwrap()["CostaBank-v1.json.0"].clone();
            state.insert(profile_key(&path), BTreeMap::from([
                ("CostaBank-v1.json.0".into(), Attribution { digest, build: newer.clone() }),
                ("CostaBank-solo-2.json.0".into(), Attribution { digest: "invalid".into(), build: newer.clone() }),
            ]));
            let destination = target.path().join(&relative);
            fs::create_dir_all(&destination).unwrap();
            fs::copy(path.join("CostaBank-v1.json.0"), destination.join("CostaBank-v1.json.0")).unwrap();
        }
        write_provenance(source.path(), &state).unwrap();
        migrate_provenance_for_move(source.path()).unwrap();
        fs::copy(source.path().join(PROVENANCE), target.path().join(PROVENANCE)).unwrap();
        let migrated = read_provenance(target.path()).unwrap();
        for prefix in ["wine-prefix", "proton-prefix"] {
            let path = target.path().join(prefix).join("drive_c/users/test").join(COMPAT_TAIL).canonicalize().unwrap();
            assert!(warning_for_profile(target.path(), &path, &older, &migrated).unwrap().is_some());
            assert!(!migrated[&stable_profile_key(target.path(), &path)].contains_key("CostaBank-solo-2.json.0"));
            valid_save(&path.join("CostaBank-v1.json.0"), b"different progress");
            assert!(warning_for_profile(target.path(), &path, &older, &migrated).unwrap().is_none());
        }
    }
}
