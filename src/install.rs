use crate::launcher_reliability::TransferDiagnosis;
use crate::release::{Archive, Candidate, MAX_ARCHIVE, Platform};
use anyhow::{Context, Result, bail, ensure};
use fs2::FileExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::Child,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tempfile::{Builder, NamedTempFile, TempDir};
use zip::ZipArchive;

mod resume;
mod delta;
pub use delta::write_block_index;
pub use resume::download_fingerprint;

const MAX_EXPANDED: u64 = 18 * 1024 * 1024 * 1024;
const MAX_FILES: usize = 60_000;

pub(crate) const INSTALL_RESERVE: u64 = 96 * 1024 * 1024;
const SIZE_BLOCK: u64 = 128 * 1024;
const MAX_SIZE_REQUESTS: u8 = 16;

/// Advisory only: a range response is not authenticated by the archive SHA-256.
/// The installer independently validates the entire downloaded archive.
struct ZipSizeReader<'a> {
    client: &'a reqwest::blocking::Client,
    url: &'a reqwest::Url,
    size: u64,
    cursor: u64,
    cached_at: u64,
    cached: Vec<u8>,
    requests: u8,
    deadline: Instant,
}
impl Read for ZipSizeReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.cursor >= self.size { return Ok(0); }
        if self.cursor < self.cached_at || self.cursor - self.cached_at >= self.cached.len() as u64 {
            self.fill().map_err(|error| std::io::Error::other(error.to_string()))?;
        }
        let at = (self.cursor - self.cached_at) as usize;
        let count = (self.cached.len() - at).min(buf.len());
        buf[..count].copy_from_slice(&self.cached[at..at + count]);
        self.cursor += count as u64;
        Ok(count)
    }
}
impl std::io::Seek for ZipSizeReader<'_> {
    fn seek(&mut self, target: std::io::SeekFrom) -> std::io::Result<u64> {
        use std::io::SeekFrom::*;
        let next = match target {
            Start(v) => Some(v),
            End(v) => self.size.checked_add_signed(v),
            Current(v) => self.cursor.checked_add_signed(v),
        };
        self.cursor = next.ok_or_else(|| std::io::Error::other("posição inválida no ZIP"))?;
        Ok(self.cursor)
    }
}
impl ZipSizeReader<'_> {
    fn fill(&mut self) -> Result<()> {
        let timeout = self.deadline.saturating_duration_since(Instant::now());
        ensure!(!timeout.is_zero() && self.requests < MAX_SIZE_REQUESTS, "consulta de tamanho excedeu o limite");
        self.requests += 1;
        let start = (self.cursor / SIZE_BLOCK) * SIZE_BLOCK;
        let end = (start + SIZE_BLOCK).min(self.size) - 1;
        let response = self.client.get(self.url.clone())
            .timeout(timeout).header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
            .header(reqwest::header::ACCEPT_ENCODING, "identity").send()?;
        ensure!(response.status() == reqwest::StatusCode::PARTIAL_CONTENT, "o servidor não oferece leitura parcial");
        let expected = format!("bytes {start}-{end}/{}", self.size);
        ensure!(response.headers().get(reqwest::header::CONTENT_RANGE).is_some_and(|v| v == expected.as_str()),
            "intervalo inesperado no ZIP");
        let count = end - start + 1;
        let mut data = Vec::with_capacity(count as usize);
        response.take(count + 1).read_to_end(&mut data)?;
        ensure!(data.len() as u64 == count, "resposta incompleta");
        self.cached_at = start;
        self.cached = data;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallSpace {
    pub download: u64,
    /// Bytes already stored for this exact package; not an integrity assertion.
    pub cached: u64,
    /// ZIP central-directory estimate, checked after download before extraction.
    pub expanded: Option<u64>,
    pub available: Option<u64>,
}
impl InstallSpace {
    pub fn required(self) -> u64 {
        self.download.saturating_sub(self.cached).saturating_add(self.download)
            .saturating_add(self.expanded.unwrap_or(0)).saturating_add(INSTALL_RESERVE)
    }
    pub fn can_confirm(self) -> bool {
        // The ZIP estimate never blocks a release: the real archive is checked
        // after its digest verifies. The unavoidable compressed minimum can block.
        self.available.is_none_or(|free| free > self.download.saturating_sub(self.cached)
            .saturating_add(self.download).saturating_add(INSTALL_RESERVE))
    }
}
pub fn estimate_install_space(root: &Path, candidate: &Candidate) -> InstallSpace {
    // Default library may not exist yet. Probe the nearest existing parent.
    let volume = root.ancestors().find(|dir| dir.is_dir());
    let available = volume.and_then(|dir| fs2::available_space(dir).ok());
    let expanded = (candidate.archive == Archive::WindowsZip)
        .then(|| probe_zip_size(candidate).ok()).flatten();
    let cached = resume::cached_bytes(&root.join("downloads"), candidate);
    InstallSpace { download: candidate.size, cached, expanded, available }
}
fn probe_zip_size(candidate: &Candidate) -> Result<u64> {
    ensure!((1..=MAX_ARCHIVE).contains(&candidate.size), "tamanho fora do limite");
    let client = crate::release::client()?;
    let mut reader = ZipSizeReader { client: &client, url: &candidate.url, size: candidate.size,
        cursor: 0, cached_at: 0, cached: Vec::new(), requests: 0, deadline: Instant::now() + Duration::from_secs(7) };
    bounded_zip_expanded_size(&mut reader, candidate.size)
}

/// Only inspect bounded central-directory bytes. Never pass unverified remote
/// counts to an archive parser that may allocate memory based on those counts.
fn bounded_zip_expanded_size(reader: &mut (impl Read + Seek), size: u64) -> Result<u64> {
    let u16_at = |b: &[u8], p: usize| -> u16 { u16::from_le_bytes([b[p], b[p + 1]]) };
    let u32_at = |b: &[u8], p: usize| -> u32 { u32::from_le_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]) };
    let tail_size = size.min(65557) as usize;
    ensure!(tail_size >= 22, "ZIP sem rodapé");
    let mut tail = vec![0; tail_size];
    reader.seek(SeekFrom::Start(size - tail_size as u64))?;
    reader.read_exact(&mut tail)?;
    let end = (0..=tail.len() - 22).rev().find(|&i| {
        &tail[i..i + 4] == b"PK\x05\x06" && i + 22 + u16_at(&tail, i + 20) as usize == tail.len()
    }).context("ZIP sem rodapé simples")?;
    // ZIP64 and split archives safely fall back to size unknown.
    ensure!(end < 20 || &tail[end - 20..end - 16] != b"PK\x06\x07", "ZIP64 sem estimativa");
    let eocd = &tail[end..];
    let count = u16_at(eocd, 10) as usize;
    let length = u32_at(eocd, 12) as u64;
    let start = u32_at(eocd, 16) as u64;
    ensure!(u16_at(eocd, 4) == 0 && u16_at(eocd, 6) == 0 && u16_at(eocd, 8) as usize == count
        && (1..=MAX_FILES).contains(&count) && (count as u64 * 46..=1024 * 1024).contains(&length)
        && start + length == size - tail_size as u64 + end as u64, "diretório ZIP fora do limite");
    let mut central = vec![0u8; length as usize];
    reader.seek(SeekFrom::Start(start))?;
    reader.read_exact(&mut central)?;
    let mut offset = 0usize;
    let mut expanded = 0u64;
    for _ in 0..count {
        ensure!(offset + 46 <= central.len(), "diretório ZIP incompleto");
        let e = &central[offset..offset + 46];
        ensure!(&e[..4] == b"PK\x01\x02" && u16_at(e, 34) == 0, "registro ZIP inválido");
        let bytes = u32_at(e, 24);
        ensure!(bytes < u32::MAX, "ZIP64 sem estimativa");
        expanded = expanded.checked_add(bytes as u64).filter(|n| *n <= MAX_EXPANDED)
            .context("conteúdo ZIP fora do limite")?;
        offset += 46 + u16_at(e, 28) as usize + u16_at(e, 30) as usize + u16_at(e, 32) as usize;
    }
    ensure!(offset == central.len() && expanded > 0, "diretório ZIP inconsistente");
    Ok(expanded)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Installed {
    pub tag: String,
    pub asset_id: u64,
    pub directory: String,
    pub executable: PathBuf,
    pub published: String,
    #[serde(default)]
    inventory_version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_sha256: Option<String>,
}

impl Installed {
    pub fn has_hash_inventory(&self) -> bool {
        self.inventory_version == 1
    }
}

fn paths_for(root: &Path) -> Result<()> {
    fs::create_dir_all(root.join("versions"))?;
    fs::create_dir_all(root.join("active"))?;
    sync_dir(root)?;
    Ok(())
}

pub struct LauncherLock {
    root: PathBuf,
    _file: File,
}

pub struct ProfileLease {
    root: PathBuf,
    _file: File,
}

impl Drop for LauncherLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self._file);
    }
}

impl ProfileLease {
    pub(crate) fn covers(&self, root: &Path) -> bool { self.root == root }
}

impl Drop for ProfileLease {
    fn drop(&mut self) {
        // On Unix a fork briefly shares the open file description before exec.
        // Release explicitly rather than waiting for the last inherited fd.
        let _ = FileExt::unlock(&self._file);
    }
}

impl LauncherLock {
    pub(crate) fn covers(&self, root: &Path) -> bool {
        self.root == root
    }
}

pub fn lock(root: &Path) -> Result<LauncherLock> {
    paths_for(root)?;
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("launcher.lock"))?;
    FileExt::try_lock_exclusive(&f).context("já existe outro launcher usando essa instalação")?;
    recover_uninstall(root)?;
    clean_staging(root);
    Ok(LauncherLock {
        root: root.to_owned(),
        _file: f,
    })
}

const STAGE_ID: &[u8] = b"CostaLivre2:install-stage:v1\n";
const STAGE_SUFFIX: usize = 6;

/// An overlapping game/runtime spawn can inherit the open file description
/// between fork and exec. Closing *our* handle alone doesn't release flock
/// during that interval. Unlock on every return path, including a failed scan.
struct TransferLease(File);

impl TransferLease {
    fn acquire(file: File) -> Result<Self> {
        FileExt::try_lock_exclusive(&file)?;
        Ok(Self(file))
    }
}

impl Drop for TransferLease {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

fn temporary_name(name: &str, prefix: &str, suffix: &str) -> bool {
    name.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix))
        .is_some_and(|id| id.len() == STAGE_SUFFIX && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn abandoned_stage(path: &Path) -> Result<TransferLease> {
    let lease_path = path.join(".lease");
    let meta = fs::symlink_metadata(&lease_path)?;
    ensure!(meta.is_file() && !redirected(&meta) && meta.len() == STAGE_ID.len() as u64,
        "preparação desconhecida");
    let lease = OpenOptions::new().read(true).write(true).open(lease_path)?;
    let lease = TransferLease::acquire(lease)?;
    ensure!(read_bounded(&lease.0, STAGE_ID.len() as u64)? == STAGE_ID, "preparação desconhecida");
    for entry in fs::read_dir(path)? {
        let item = entry?;
        let name = item.file_name();
        let name = name.to_str().context("arquivo desconhecido")?;
        let metadata = fs::symlink_metadata(item.path())?;
        let expected = (metadata.is_file() && (matches!(name, ".lease" | "game.package")
            || temporary_name(name, ".cl2-download-", ".tmp")))
            || (metadata.is_dir() && name == "payload");
        ensure!(expected && !redirected(&metadata), "arquivo desconhecido");
    }
    Ok(lease)
}

/// Only scan our interrupted staging directories, under the process lock.
fn clean_staging(root: &Path) {
    clean_staging_at(root, SystemTime::now());
}

fn clean_staging_at(root: &Path, now: SystemTime) {
    let versions = root.join("versions");
    if !matches!(repair_directory(&versions), Ok(true)) { return; }
    let Ok(entries) = fs::read_dir(versions) else { return };
    for item in entries.flatten() {
        let path = item.path();
        if !item.file_name().to_str().is_some_and(|s| temporary_name(s, ".download-", "")) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.is_dir() && !redirected(&meta)
            && meta.modified().ok().and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age > Duration::from_secs(24 * 60 * 60))
        {
            let Ok(lease) = abandoned_stage(&path) else { continue };
            drop(lease); // Windows won't remove an open lock file.
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// The Unity desktop player holds this lock while it can access the profile.
pub fn probe_game_profile(root: &Path) -> Result<bool> {
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join("game.lock"))
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).context("não consegui abrir a trava do perfil"),
    };
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(false),
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || (e.raw_os_error().is_some()
                    && e.raw_os_error() == fs2::lock_contended_error().raw_os_error()) =>
        {
            Ok(true)
        }
        Err(e) => Err(e).context("não consegui verificar a trava do perfil"),
    }
}

pub fn game_in_use(root: &Path) -> bool {
    probe_game_profile(root).unwrap_or(true)
}

pub fn lease_profile(root: &Path) -> Result<ProfileLease> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("game.lock"))?;
    FileExt::try_lock_exclusive(&file).context("o perfil está em uso")?;
    Ok(ProfileLease {
        root: root.to_owned(),
        _file: file,
    })
}

pub fn default_root() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(std::env::temp_dir)
            .join("CostaLivre2Launcher")
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(".local/share"))
            })
            .unwrap_or_else(std::env::temp_dir)
            .join("costa-livre-2-launcher")
    }
}

fn ordered_markers(root: &Path) -> Vec<PathBuf> {
    let Ok(items) = fs::read_dir(root.join("active")) else {
        return Vec::new();
    };
    let mut paths = items
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()?.to_str()? != "json" {
                return None;
            }
            let stem = path.file_stem()?.to_str()?;
            if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let id = stem.parse::<u128>().ok()?;
            Some((id, path))
        })
        .collect::<Vec<_>>();
    // Older records may not have fixed-width names. Break numeric ties in favor
    // of the canonical padded name, without affecting normally generated markers.
    paths.sort_unstable_by(|(a, a_path), (b, b_path)| {
        b.cmp(a)
            .then_with(|| b_path.as_os_str().len().cmp(&a_path.as_os_str().len()))
            .then_with(|| a_path.cmp(b_path))
    });
    paths.into_iter().map(|(_, path)| path).collect()
}

/// Return the last selected version, even when some of its files need repair.
pub fn selected(root: &Path) -> Option<Installed> {
    ordered_markers(root)
        .into_iter()
        .find_map(|p| read_marker(root, &p))
}

#[cfg(test)]
fn installed(root: &Path) -> Option<Installed> {
    ordered_markers(root)
        .into_iter()
        .filter_map(|p| read_marker(root, &p))
        .find(|v| complete(root, v))
}

pub fn complete(root: &Path, v: &Installed) -> bool {
    executable_path(root, v).is_ok_and(|exe| valid_unity_player(&exe))
}

pub fn previous(root: &Path) -> Option<Installed> {
    previous_checked(root, &selected(root)?).ok().flatten()
}

fn previous_checked(root: &Path, active: &Installed) -> Result<Option<Installed>> {
    for v in ordered_markers(root).into_iter().filter_map(|p| read_marker(root, &p)) {
        if v.asset_id != active.asset_id
            && (v.tag != active.tag || platform_for_executable(&v.executable) != platform_for_executable(&active.executable))
            && complete(root, &v)
            && !crate::game_process::integrity::blocked(root, &v)?
        {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

fn read_marker(root: &Path, p: &Path) -> Option<Installed> {
    let meta = fs::symlink_metadata(p).ok()?;
    if !meta.is_file() || meta.len() > 16384 {
        return None;
    }
    let bytes = read_bounded(File::open(p).ok()?, 16384).ok()?;
    let v: Installed = serde_json::from_slice(&bytes).ok()?;
    executable_path(root, &v).ok()?;
    Some(v)
}

fn read_bounded(reader: impl Read, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "registro acima do limite"));
    }
    Ok(bytes)
}

pub fn executable_path(root: &Path, v: &Installed) -> Result<PathBuf> {
    let dir = Path::new(&v.directory);
    ensure!(
        dir.components().count() == 1,
        "identificador de instalação inválido"
    );
    safe_path(dir)?;
    safe_path(&v.executable)?;
    Ok(root.join("versions").join(dir).join(&v.executable))
}

pub fn platform_for_executable(exe: &Path) -> Option<Platform> {
    let extension = exe.extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("exe") {
        Some(Platform::Windows)
    } else if extension == "x86_64" {
        Some(Platform::Linux)
    } else {
        None
    }
}

pub(crate) fn valid_unity_player(exe: &Path) -> bool {
    check_unity_player_files(exe).is_ok()
}

fn check_unity_player_files(exe: &Path) -> Result<()> {
    let dir = exe.parent().context("pasta do executável inválida")?;
    let stem = exe.file_stem().and_then(|p| p.to_str()).context("nome do executável inválido")?;
    let platform = platform_for_executable(exe).context("formato do executável inválido")?;
    let canonical: String = stem.chars().filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase).collect();
    ensure!(canonical == "costalivre2", "executável inválido");
    let player = match platform {
        Platform::Windows => "UnityPlayer.dll",
        Platform::Linux => "UnityPlayer.so",
    };
    let executable = fs::metadata(exe)?;
    ensure!(executable.is_file() && executable.len() > 0, "executável ausente ou vazio");
    for path in [dir.join(player), dir.join(format!("{stem}_Data")).join("globalgamemanagers")] {
        let meta = fs::metadata(&path).with_context(|| format!("não consegui consultar {}", path.display()))?;
        ensure!(meta.is_file() && meta.len() > 0, "arquivo essencial inválido: {}", path.display());
    }
    #[cfg(unix)]
    if platform == Platform::Linux {
        use std::os::unix::fs::PermissionsExt;
        ensure!(executable.permissions().mode() & 0o100 != 0, "executável sem permissão de execução");
    }
    Ok(())
}

pub fn valid_local_unity_player(exe: &Path) -> bool {
    (Platform::current().is_ok_and(|p| platform_for_executable(exe) == Some(p))
        || crate::compat::uses_compat(exe))
        && valid_unity_player(exe)
}

fn valid_zip_name(name: &str) -> bool {
    !name.contains('\\') && !name.chars().any(|c| c.is_control())
}

fn safe_path(path: &Path) -> Result<()> {
    ensure!(
        path.components().count() > 0 && path.components().count() <= 32,
        "caminho de arquivo inválido"
    );
    for part in path.components() {
        let Component::Normal(os) = part else {
            bail!("caminho fora da pasta do jogo");
        };
        let name = os.to_str().context("nome de arquivo inválido")?;
        let base = name
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end_matches(' ')
            .to_ascii_uppercase();
        let device = matches!(
            base.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].into_iter().any(|p| {
            base.strip_prefix(p).is_some_and(|s| {
                [
                    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³",
                ]
                .contains(&s)
            })
        });
        ensure!(
            !name.is_empty()
                && name.len() <= 255
                && !name.ends_with([' ', '.'])
                && !device
                && !name
                    .chars()
                    .any(|c| c.is_control() || "<>:\"|?*\\/".contains(c)),
            "nome de arquivo incompatível"
        );
    }
    Ok(())
}

fn next_id(root: &Path) -> Result<u128> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let max = ordered_markers(root)
        .first()
        .and_then(|p| p.file_stem()?.to_str()?.parse::<u128>().ok())
        .unwrap_or(0);
    Ok(now.max(
        max.checked_add(1)
            .context("registro de instalação inválido")?,
    ))
}

#[cfg(unix)]
pub(crate) fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

#[cfg(windows)]
pub(crate) fn sync_dir(_path: &Path) -> Result<()> {
    // Directory handles have no portable FlushFileBuffers contract. Windows
    // uses write-through publication for both the payload and active marker.
    Ok(())
}

// A background download may sit on disk for hours while the previous player
// holds the profile. Count regular files, including the inventory, and reject
// links, special files and additions before accepting the prepared payload.
fn sync_stage_dirs(root: &Path, depth: usize, left: &mut usize, cancel: &AtomicBool) -> Result<()> {
    ensure!(depth <= 32, TransferDiagnosis::PackageCorrupt);
    for entry in fs::read_dir(root)? {
        ensure!(!cancel.load(Ordering::Relaxed), "instalação cancelada");
        let path = entry?.path();
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(!redirected(&metadata), TransferDiagnosis::PackageCorrupt);
        if metadata.is_dir() {
            sync_stage_dirs(&path, depth + 1, left, cancel)?;
        } else {
            ensure!(metadata.is_file() && *left > 0, TransferDiagnosis::PackageCorrupt);
            *left -= 1;
        }
    }
    sync_dir(root)
}

#[cfg(windows)]
pub(crate) fn rename_write_through(from: &Path, to: &Path) -> Result<()> {
    rename_windows(from, to, false)
}

#[cfg(windows)]
fn rename_windows(from: &Path, to: &Path, replace: bool) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }

    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    // Canonicalize the existing parent, not the not-yet-published name, so
    // standard-library verbatim paths preserve long Windows install paths.
    let from = fs::canonicalize(from)?;
    let parent = fs::canonicalize(to.parent().context("pasta de destino inválida")?)?;
    let to = parent.join(to.file_name().context("nome de destino inválido")?);
    let src = wide(&from);
    let dst = wide(&to);
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    // Cross-volume copies are never allowed. Replace only for verified repair files.
    let flags = MOVEFILE_WRITE_THROUGH | if replace { MOVEFILE_REPLACE_EXISTING } else { 0 };
    if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), flags) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn publish_marker(tmp: NamedTempFile, target: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        // Close the data handle and keep the temporary filename until rename.
        let path = tmp.into_temp_path();
        rename_write_through(&path, target)?;
    }
    #[cfg(not(windows))]
    tmp.persist_noclobber(target)?;
    Ok(())
}

fn activate(root: &Path, v: &Installed, id: u128) -> Result<bool> {
    ensure!(
        valid_unity_player(&executable_path(root, v)?),
        "instalação incompleta"
    );
    let active = root.join("active");
    let mut tmp = NamedTempFile::new_in(&active)?;
    serde_json::to_writer(&mut tmp, v)?;
    tmp.as_file().sync_all()?;
    publish_marker(tmp, &active.join(format!("{id:039}.json")))?;
    // Publication is irreversible, but cleanup must wait for durable publication.
    Ok(sync_dir(&active).is_ok())
}

/// Retain the active installation and one usable rollback. Only collected paths
/// in the launcher's generated namespace are eligible for deletion.
fn prune_completed(root: &Path) {
    let versions = root.join("versions");
    let records = root.join("active");
    if !matches!(crate::game_process::running(root), Ok(false))
        || !matches!(repair_directory(&versions), Ok(true))
        || !matches!(repair_directory(&records), Ok(true))
    {
        return;
    }
    let Some(active) = selected(root) else { return };
    let Ok(rollback) = previous_checked(root, &active) else { return };
    let keep = |directory: &str| {
        directory == active.directory || rollback.as_ref().is_some_and(|v| v.directory == directory)
    };
    let mut retained = std::collections::HashSet::new();
    let mut obsolete = std::collections::BTreeMap::<String, Vec<PathBuf>>::new();
    let mut duplicate = Vec::new();
    let markers = ordered_markers(root);
    let Ok(all) = fs::read_dir(&records) else { return };
    if all.count() != markers.len() { return; }
    for marker in markers {
        let Some(v) = read_marker(root, &marker) else { return };
        if !generated_version_name(&v.directory) { continue; }
        if keep(&v.directory) {
            if !retained.insert(v.directory) { duplicate.push(marker); }
        } else if !v.has_hash_inventory() {
            retained.insert(v.directory);
        } else {
            obsolete.entry(v.directory).or_default().push(marker);
        }
    }
    // Never trade a working rollback for a newer damaged installation. A
    // failed check marks the bad copy; the next lookup can skip past it.
    if !obsolete.is_empty() {
        let Some(old) = rollback.as_ref() else { return };
        if !matches!(crate::game_process::integrity::blocked(root, &active), Ok(false))
            || !old.has_hash_inventory()
            || crate::game_process::integrity::verify_and_clear(root, old).is_err()
        {
            return;
        }
    }
    for record in duplicate { let _ = fs::remove_file(record); }
    // A generated-looking name is not proof of ownership. Never sweep
    // unregistered payloads or directories containing files we didn't manage.
    for (name, records_to_remove) in obsolete {
        let payload = versions.join(&name);
        if !retained.contains(&name)
            && matches!(repair_directory(&payload), Ok(true))
            && check_uninstall_inventory(&payload).is_ok()
            && records_to_remove.into_iter().all(|p| fs::remove_file(p).is_ok())
            && sync_dir(&records).is_ok()
        {
            let _ = fs::remove_dir_all(payload);
        }
    }
}

fn generated_version_name(name: &str) -> bool {
    name.split_once('-').is_some_and(|(asset, id)| {
        asset.parse::<u64>().is_ok_and(|value| value > 0)
            && id.len() == 39
            && id.bytes().all(|byte| byte.is_ascii_digit())
            && id.parse::<u128>().is_ok()
    })
}

pub fn validate_previous(root: &Path) -> Result<Installed> {
    let active = selected(root).context("não há versão ativa")?;
    let old = previous_checked(root, &active)?.context("não há versão anterior disponível")?;
    if old.inventory_version != 0 {
        crate::game_process::integrity::verify_and_clear(root, &old)?;
    }
    Ok(old)
}

/// Caller holds the profile lease from validation through publication.
pub fn activate_validated_previous(root: &Path, old: &Installed) -> Result<()> {
    let same = previous(root).is_some_and(|v| v.asset_id == old.asset_id && v.directory == old.directory);
    ensure!(same, "a versão anterior mudou; confirme novamente");
    // Once published, the marker is visible even if its directory flush fails.
    activate(root, old, next_id(root)?)?;
    Ok(())
}

pub fn activate_previous(root: &Path) -> Result<Installed> {
    let old = validate_previous(root)?;
    activate_validated_previous(root, &old)?;
    Ok(old)
}

/// Remove only launcher-owned packages. Saves, compatibility profiles and user
/// files are outside the transaction; untracked files prevent an unsafe removal.
pub fn uninstall_registered(root: &Path, expected: &Installed, lock: &LauncherLock) -> Result<Option<PathBuf>> {
    ensure!(lock.covers(root), "a trava pertence a outra biblioteca");
    let profile = crate::game_process::profile::lease_all_library(root)?;
    ensure!(!crate::game_process::running(root)?, "feche o jogo primeiro");
    let active = root.join("active");
    let versions = root.join("versions");
    for path in [&active, &versions] {
        let meta = fs::symlink_metadata(path)?;
        ensure!(meta.is_dir() && !redirected(&meta), "pasta da instalação redirecionada");
    }
    ensure!(selected(root).is_some_and(|found| found.directory == expected.directory
        && found.asset_id == expected.asset_id), "a instalação mudou. Abra o gerenciamento novamente");

    let markers = ordered_markers(root);
    let known = markers.iter().collect::<std::collections::HashSet<_>>();
    for entry in fs::read_dir(&active)? {
        let entry = entry?;
        ensure!(known.contains(&entry.path()), "a biblioteca contém registros não reconhecidos");
    }
    let mut payloads = Vec::<PathBuf>::new();
    for marker in markers {
        let meta = fs::symlink_metadata(&marker)?;
        ensure!(!redirected(&meta), "registro da instalação redirecionado");
        let installed = read_marker(root, &marker).context("registro da instalação inválido")?;
        ensure!(generated_version_name(&installed.directory), "versão antiga não gerenciada: preserve a pasta");
        let payload = versions.join(&installed.directory);
        if !payloads.contains(&payload) {
            let observed = match fs::symlink_metadata(&payload) {
                Ok(meta) => Some(meta),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            if let Some(meta) = observed {
                ensure!(meta.is_dir() && !redirected(&meta), "pasta do jogo redirecionada");
                ensure!(installed.has_hash_inventory(), "versão sem inventário. Protegi os arquivos locais; confira a pasta manualmente");
                check_uninstall_inventory(&payload)?;
                payloads.push(payload);
            }
        }
    }

    let names: Vec<_> = payloads.iter()
        .map(|p| p.file_name().context("pasta inválida").map(|n| n.to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    let stage = Builder::new().prefix(".cl2-remocao-").tempdir_in(root)?;
    write_uninstall_journal(stage.path(), &names)?;
    sync_dir(stage.path())?;
    sync_dir(root)?;
    let stage = stage.keep();
    let result = (|| -> Result<()> {
        for (payload, name) in payloads.iter().zip(&names) {
            profile.check()?;
            uninstall_rename(payload, &stage.join(name))?;
        }
        profile.check()?;
        uninstall_rename(&active, &stage.join("active"))?;
        Ok(())
    })();
    if let Err(error) = result {
        if repair_directory(&stage.join("active"))? {
            // The records moved but their durability could not be confirmed.
            // Keep the recovery files for the next startup.
            return Ok(Some(stage));
        }
        recover_uninstall_stage(root, &stage)
            .with_context(|| format!("remoção interrompida; confira {}", stage.display()))?;
        return Err(error);
    }
    Ok(recover_uninstall_stage(root, &stage).err().map(|_| stage))
}

const UNINSTALL_JOURNAL: &str = "uninstall-v1.json";

fn write_uninstall_journal(stage: &Path, names: &[String]) -> Result<()> {
    let mut journal = NamedTempFile::new_in(stage)?;
    serde_json::to_writer(&mut journal, names)?;
    journal.as_file().sync_all()?;
    publish_marker(journal, &stage.join(UNINSTALL_JOURNAL))
}

fn uninstall_rename(from: &Path, to: &Path) -> Result<()> {
    #[cfg(windows)]
    rename_write_through(from, to)?;
    #[cfg(not(windows))]
    fs::rename(from, to)?;
    sync_dir(to.parent().context("destino inválido")?)?;
    sync_dir(from.parent().context("origem inválida")?)
}

fn recover_uninstall(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with(".cl2-remocao-")
            || !entry.file_type()?.is_dir() || redirected(&fs::symlink_metadata(entry.path())?)
        {
            continue;
        }
        let stage = entry.path();
        match fs::symlink_metadata(stage.join(UNINSTALL_JOURNAL)) {
            Ok(_) => {
                let committed = repair_directory(&stage.join("active"))?;
                if let Err(error) = recover_uninstall_stage(root, &stage) {
                    // A committed removal has already cleared the active
                    // records. Residual files must not block a new install.
                    if !committed {
                        return Err(error).with_context(|| format!("recuperar a desinstalação em {}", stage.display()));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn recover_uninstall_stage(root: &Path, stage: &Path) -> Result<()> {
    let journal = stage.join(UNINSTALL_JOURNAL);
    let meta = fs::symlink_metadata(&journal)?;
    ensure!(meta.is_file() && !redirected(&meta), "registro de remoção inválido");
    let names: Vec<String> = serde_json::from_slice(&read_bounded(File::open(&journal)?, MAX_INVENTORY_BYTES)?)?;
    ensure!(names.iter().all(|name| generated_version_name(name)), "registro de remoção inválido");
    let unique: std::collections::HashSet<_> = names.iter().collect();
    ensure!(unique.len() == names.len(), "registro de remoção repetido");

    // Moving the active records is the commit point. They stay in staging
    // until cleanup completes, so another interruption cannot undo a commit.
    let committed = repair_directory(&stage.join("active"))?;
    let versions = root.join("versions");
    ensure!(repair_directory(&versions)?, "pasta de versões inválida");
    for name in &names {
        let staged = stage.join(name);
        if !repair_directory(&staged)? { continue; }
        if committed {
            // Moves came from inventory-checked directories in this transaction.
            // Preserve anything inserted while the previous launcher was closed.
            if fs::read_dir(&staged)?.next().is_some() {
                check_uninstall_inventory(&staged)?;
                // Leave the inventory until the other files are gone, so
                // recovery can validate an interrupted cleanup again.
                for entry in fs::read_dir(&staged)? {
                    let entry = entry?;
                    if entry.file_name() == INVENTORY { continue; }
                    if entry.file_type()?.is_dir() { fs::remove_dir_all(entry.path())?; }
                    else { fs::remove_file(entry.path())?; }
                }
                fs::remove_file(staged.join(INVENTORY))?;
            }
            fs::remove_dir(&staged)?;
        } else {
            let original = versions.join(name);
            match fs::symlink_metadata(&original) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
                Err(e) => return Err(e.into()),
                Ok(_) => bail!("a versão de destino já existe: {}", original.display()),
            }
            uninstall_rename(&staged, &original)?;
        }
    }
    sync_dir(stage)?;
    fs::remove_file(journal)?;
    sync_dir(stage)?;
    if committed { fs::remove_dir_all(stage.join("active"))?; }
    fs::remove_dir(stage)?;
    sync_dir(root)
}

fn redirected(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() { return true; }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        return meta.file_attributes() & 0x400 != 0;
    }
    #[cfg(not(windows))]
    false
}

fn check_uninstall_inventory(payload: &Path) -> Result<()> {
    let index = payload.join(INVENTORY);
    let meta = fs::symlink_metadata(&index)?;
    ensure!(meta.is_file() && !redirected(&meta) && meta.len() <= MAX_INVENTORY_BYTES, "inventário inválido");
    let data = read_bounded(File::open(&index)?, MAX_INVENTORY_BYTES)?;
    let entries: Vec<InventoryEntry> = serde_json::from_slice(&data)?;
    ensure!(!entries.is_empty() && entries.len() <= MAX_FILES, "inventário vazio ou inválido");
    let mut files = std::collections::HashSet::new();
    let mut dirs = std::collections::HashSet::new();
    for entry in &entries {
        safe_path(&entry.path)?;
        files.insert(entry.path.as_path());
        for dir in entry.path.ancestors().skip(1) { dirs.insert(dir); }
    }
    let mut stack = vec![payload.to_owned()];
    while let Some(path) = stack.pop() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let absolute = entry.path();
            let rel = absolute.strip_prefix(payload)?;
            let meta = fs::symlink_metadata(&absolute)?;
            ensure!(!redirected(&meta), "há um atalho dentro da instalação. Nenhum arquivo foi removido");
            if meta.is_dir() {
                if !dirs.contains(rel) && rel.file_name() == Some(std::ffi::OsStr::new("CL2-HD"))
                    && crate::hd_pack::managed(&absolute).is_ok()
                {
                    continue; // É um extra do launcher, não faz parte do ZIP base.
                }
                ensure!(dirs.contains(rel), "há uma pasta fora do pacote: {}. Mova seus arquivos antes de remover", rel.display());
                stack.push(absolute);
            } else {
                ensure!(meta.is_file() && (rel == Path::new(INVENTORY) || files.contains(rel)),
                    "há um arquivo fora do pacote: {}. Mova seus arquivos antes de remover", rel.display());
            }
        }
    }
    Ok(())
}

const INVENTORY: &str = ".cl2-inventory-v1.json";
const MAX_INVENTORY_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct InventoryEntry {
    path: PathBuf,
    size: u64,
    sha256: String,
}

fn sha256_file(path: &Path, size: u64, cancel: &AtomicBool, buffer: &mut [u8]) -> Result<String> {
    ensure!(size <= MAX_EXPANDED, "tamanho de arquivo fora do limite");
    let file = File::open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() == size, "arquivo mudou antes da leitura");
    sha256_exact(file, size, cancel, buffer)
}

fn sha256_exact(reader: impl Read, size: u64, cancel: &AtomicBool, buffer: &mut [u8]) -> Result<String> {
    ensure!(!buffer.is_empty(), "buffer de verificação vazio");
    // A file changing during repair must not make hashing unbounded.
    let mut reader = reader.take(size.saturating_add(1));
    let mut hashed = 0u64;
    let mut sha = Sha256::new();
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "instalação cancelada");
        let read = reader.read(buffer)?;
        if read == 0 {
            break;
        }
        hashed += read as u64;
        ensure!(hashed <= size, "arquivo cresceu durante a verificação");
        sha.update(&buffer[..read]);
    }
    ensure!(hashed == size, "arquivo incompleto durante a verificação");
    Ok(hex::encode(sha.finalize()))
}

#[cfg(test)]
fn collect_fixture_inventory(payload: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut pending = vec![payload.to_owned()];
    let mut inventory = Vec::new();
    let mut buffer = vec![0; 128 * 1024];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            let path = entry.path();
            if ty.is_dir() {
                pending.push(path);
            } else if ty.is_file() {
                let relative = path.strip_prefix(payload)?;
                safe_path(relative)?;
                let size = entry.metadata()?.len();
                inventory.push(InventoryEntry {
                    path: relative.to_owned(),
                    size,
                    sha256: sha256_file(&path, size, cancel, &mut buffer)
                        .with_context(|| format!("não consegui verificar {}", relative.display()))?,
                });
            }
        }
    }
    write_inventory(payload, inventory).map(|_| ())
}

fn write_inventory(payload: &Path, mut inventory: Vec<InventoryEntry>) -> Result<[u8; 32]> {
    inventory.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    let body = serde_json::to_vec(&inventory)?;
    ensure!(
        body.len() as u64 <= MAX_INVENTORY_BYTES,
        "inventário excede o limite"
    );
    let mut list = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(payload.join(INVENTORY))?;
    list.write_all(&body)?;
    list.sync_all()?;
    Ok(Sha256::digest(&body).into())
}

/// Verify presence and size against the locally generated inventory. Old
/// installations have no inventory; they retain the familiar core-file check.
pub fn verify_installed(root: &Path, version: &Installed) -> Result<()> {
    verify_inventory(root, version, false)
}

/// Thorough verification for explicit recovery flows; avoid using this in UI paint.
pub fn verify_installed_full(root: &Path, version: &Installed) -> Result<()> {
    verify_inventory(root, version, true)
}

fn verify_inventory(root: &Path, version: &Installed, full: bool) -> Result<()> {
    let exe = executable_path(root, version)?;
    ensure!(platform_for_executable(&exe) == Some(Platform::current()?)
        || crate::compat::uses_compat(&exe), "a instalação não corresponde a este sistema");
    check_unity_player_files(&exe).context("não consegui validar os arquivos essenciais; use Reparar se houver dano")?;
    if version.inventory_version == 0 {
        return Ok(());
    }
    ensure!(
        version.inventory_version == 1,
        "inventário incompatível; use Reparar"
    );
    let payload = root.join("versions").join(&version.directory);
    let list = File::open(payload.join(INVENTORY))
        .context("não consegui ler o inventário; use Reparar")?;
    let data = read_bounded(list, MAX_INVENTORY_BYTES).context("inventário inválido; use Reparar")?;
    let inventory: Vec<InventoryEntry> =
        serde_json::from_slice(&data).context("inventário inválido; use Reparar")?;
    ensure!(
        !inventory.is_empty() && inventory.len() <= MAX_FILES,
        "inventário inválido; use Reparar"
    );
    let mut buffer = if full {
        vec![0; 128 * 1024]
    } else {
        Vec::new()
    };
    let never_cancel = AtomicBool::new(false);
    for entry in inventory {
        safe_path(&entry.path)?;
        let path = payload.join(&entry.path);
        let meta = fs::symlink_metadata(&path)
            .with_context(|| format!("não consegui consultar {}", entry.path.display()))?;
        ensure!(
            meta.is_file() && !redirected(&meta) && meta.len() == entry.size,
            "arquivo ausente ou incompleto: {}; use Reparar",
            entry.path.display()
        );
        if full {
            ensure!(
                sha256_file(&path, entry.size, &never_cancel, &mut buffer)
                    .with_context(|| format!("arquivo alterado: {}; use Reparar", entry.path.display()))?
                    == entry.sha256,
                "arquivo alterado: {}; use Reparar",
                entry.path.display()
            );
        }
    }
    Ok(())
}

pub fn launch(root: &Path, version: &Installed) -> Result<Child> {
    launch_with_args(root, version, &[])
}

pub fn launch_with_args(root: &Path, version: &Installed, args: &[&str]) -> Result<Child> {
    launch_using(root, version, args, crate::compat::game_command)
}

pub fn launch_with_social(
    root: &Path, version: &Installed, args: &[&str], channel: &crate::social::Channel,
) -> Result<Child> {
    launch_using(root, version, args, |root, exe| {
        let mut cmd = crate::compat::game_command(root, exe)?;
        channel.bind(&mut cmd);
        Ok(cmd)
    })
}

pub fn launch_measured(
    root: &Path,
    version: &Installed,
    args: &[&str],
    channel: Option<&crate::social::Channel>,
) -> Result<(Child, crate::studio::Session)> {
    verify_installed(root, version)?;
    let exe = executable_path(root, version)?;
    let mut cmd = crate::compat::game_command(root, &exe)?;
    if let Some(ch) = channel { ch.bind(&mut cmd); }
    let session = crate::studio::Session::prepare(root, &exe, &version.tag, &mut cmd);
    let child = cmd.args(args).spawn()
        .context("não consegui iniciar o executável ou runtime de compatibilidade")?;
    #[cfg(windows)]
    session.attach(child.id(), &exe);
    Ok((child, session))
}

fn launch_using(
    root: &Path,
    version: &Installed,
    args: &[&str],
    command_for: impl FnOnce(&Path, &Path) -> Result<std::process::Command>,
) -> Result<Child> {
    verify_installed(root, version)?;
    let exe = executable_path(root, version)?;
    command_for(root, &exe)?
        .args(args)
        .spawn()
        .context("não consegui iniciar o executável ou runtime de compatibilidade")
}

async fn until_cancel<F: std::future::Future>(future: F, cancel: &AtomicBool) -> Result<F::Output> {
    let mut pending = std::pin::pin!(future);
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "download cancelado");
        if let Ok(result) = tokio::time::timeout(Duration::from_millis(125), pending.as_mut()).await
        {
            ensure!(!cancel.load(Ordering::Relaxed), "download cancelado");
            return Ok(result);
        }
    }
}

struct DownloadPacer {
    bytes_per_second: u64,
    released: Instant,
}

impl DownloadPacer {
    fn new(kib_per_second: u64) -> Self {
        Self {
            bytes_per_second: kib_per_second.saturating_mul(1024),
            released: Instant::now(),
        }
    }

    async fn pace(&mut self, bytes: usize, cancel: &AtomicBool) -> Result<()> {
        if self.bytes_per_second == 0 || bytes == 0 {
            return Ok(());
        }
        let budget = Duration::from_secs_f64(bytes as f64 / self.bytes_per_second as f64);
        let delay = budget.saturating_sub(self.released.elapsed());
        // Do not request another response chunk until this one has paid its byte
        // budget. Network time counts, but a stall does not bank future credit.
        ensure!(!cancel.load(Ordering::Relaxed), "download cancelado");
        if !delay.is_zero() {
            until_cancel(tokio::time::sleep(delay), cancel).await?;
        }
        ensure!(!cancel.load(Ordering::Relaxed), "download cancelado");
        self.released = Instant::now();
        Ok(())
    }
}

fn transfer_status(written: u64, total: u64, rate: Option<f64>) -> String {
    let prefix = format!("{:.1} de {:.1} MB", written as f64 / 1e6, total as f64 / 1e6);
    let Some(rate) = rate.filter(|v| v.is_finite() && *v >= 1024.0) else {
        return format!("{prefix} baixados");
    };
    let speed = if rate >= 1e6 {
        format!("{:.1} MB/s", rate / 1e6)
    } else {
        format!("{:.0} KB/s", rate / 1e3)
    };
    let remaining = (total.saturating_sub(written) as f64 / rate).ceil() as u64;
    match remaining {
        1..=59 => format!("{prefix} · {speed} · ~{remaining}s"),
        60..=3599 => format!("{prefix} · {speed} · ~{} min", remaining.div_ceil(60)),
        _ => format!("{prefix} · {speed}"),
    }
}

pub(crate) async fn transfer(
    client: &Client,
    c: &Candidate,
    archive: &Path,
    cancel: &AtomicBool,
    download_kib_per_second: u64,
    notify: &mut impl FnMut(f32, String),
) -> Result<()> {
    let parent = archive.parent().context("pasta do download ausente")?;
    // Exportação avulsa não tem uma biblioteca estável. Compartilha a mesma
    // validação/retry, mas não deixa parciais na pasta escolhida pelo usuário.
    let cache = Builder::new().prefix(".cl2-transfer-").tempdir_in(parent)?;
    resume::transfer(client, c, cache.path(), archive, cancel, download_kib_per_second, notify).await
}

fn retryable_transfer(error: &anyhow::Error) -> bool {
    if let Some(diagnosis) = error.downcast_ref::<TransferDiagnosis>() {
        return matches!(diagnosis, TransferDiagnosis::Connection);
    }
    error.chain().filter_map(|cause| cause.downcast_ref::<reqwest::Error>()).any(|error| {
        // Response::chunk also classifies an interrupted raw body as Decode.
        error.is_timeout() || error.is_connect() || error.is_body() || error.is_decode()
            || error.status().is_some_and(|status| matches!(status.as_u16(), 408 | 500 | 502 | 503 | 504))
    })
}

fn copy_cancel(
    mut from: impl Read,
    mut to: impl Write,
    cancel: &AtomicBool,
    buf: &mut [u8],
) -> Result<(u64, String)> {
    let mut written = 0;
    let mut digest = Sha256::new();
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "instalação cancelada");
        let count = from.read(buf)?;
        if count == 0 {
            return Ok((written, hex::encode(digest.finalize())));
        }
        to.write_all(&buf[..count])?;
        digest.update(&buf[..count]);
        written += count as u64;
    }
}

fn account_expansion(used: u64, next: u64, available: u64) -> Result<u64> {
    let total = used.checked_add(next).filter(|&n| n <= MAX_EXPANDED)
        .context(TransferDiagnosis::PackageMismatch)?;
    ensure!(available > total.saturating_add(INSTALL_RESERVE), TransferDiagnosis::Storage);
    Ok(total)
}

fn extract(
    zip: &mut ZipArchive<File>,
    target: &Path,
    cancel: &AtomicBool,
    inventory: &mut Vec<InventoryEntry>,
    notify: &mut impl FnMut(f32, String),
) -> Result<PathBuf> {
    ensure!(
        zip.len() > 0 && zip.len() <= MAX_FILES,
        "quantidade de arquivos fora do limite"
    );
    let available = fs2::available_space(target)?;
    (0..zip.len()).try_fold(0u64, |total, i| {
        account_expansion(total, zip.by_index(i)?.size(), available)
    })?;
    let mut player = None;
    let mut exe_candidates = Vec::new();
    let total_files = zip.len();
    let mut buffer = vec![0u8; 128 * 1024];
    for i in 0..total_files {
        ensure!(!cancel.load(Ordering::Relaxed), "instalação cancelada");
        let mut entry = zip.by_index(i)?;
        // ZIP paths are defined with forward slashes; reject other separators on every host.
        ensure!(valid_zip_name(entry.name()), "nome inválido no ZIP");
        let path = entry
            .enclosed_name()
            .context("arquivo ZIP tentou sair da pasta de instalação")?;
        safe_path(&path)?;
        let file_type = entry.unix_mode().unwrap_or(0) & 0o170000;
        ensure!(
            matches!(file_type, 0 | 0o040000 | 0o100000),
            "link ou arquivo especial não permitido"
        );
        let to = target.join(&path);
        if entry.is_dir() {
            fs::create_dir_all(&to)?;
        } else {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut dest = OpenOptions::new().write(true).create_new(true).open(&to)?;
            let size = entry.size();
            let (count, sha256) = copy_cancel(
                entry.by_ref().take(size + 1),
                &mut dest,
                cancel,
                &mut buffer,
            )?;
            ensure!(count == size, "arquivo com tamanho diferente do declarado");
            dest.sync_all()?;
            inventory.push(InventoryEntry { path: path.clone(), size, sha256 });
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                exe_candidates.push(path);
            }
        }
        if i % 50 == 0 {
            notify(
                0.74 + 0.24 * i as f32 / total_files as f32,
                "Preparando os arquivos do jogo…".into(),
            );
        }
    }
    for exe in exe_candidates {
        if valid_unity_player(&target.join(&exe)) {
            ensure!(
                player.is_none(),
                "mais de um executável Costa Livre 2 no pacote"
            );
            player = Some(exe);
        }
    }
    player.context("o ZIP não contém Costa Livre 2.exe, UnityPlayer.dll e a pasta _Data juntos")
}

fn extract_linux(
    file: File,
    target: &Path,
    cancel: &AtomicBool,
    inventory: &mut Vec<InventoryEntry>,
    notify: &mut impl FnMut(f32, String),
) -> Result<PathBuf> {
    let free = fs2::available_space(target)?;
    let mut expanded = 0;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut candidates = Vec::new();
    let mut buffer = vec![0u8; 128 * 1024];
    for (i, entry) in archive.entries()?.enumerate() {
        ensure!(i < MAX_FILES, "quantidade de arquivos fora do limite");
        ensure!(!cancel.load(Ordering::Relaxed), "instalação cancelada");
        let mut entry = entry?;
        let ty = entry.header().entry_type();
        ensure!(
            ty.is_dir() || ty.is_file(),
            "link ou arquivo especial não permitido no TAR"
        );
        let raw = entry.path()?.into_owned();
        let raw_text = raw.to_str().context("arquivo TAR com nome inválido")?;
        ensure!(valid_zip_name(raw_text), "nome inválido no TAR");
        // POSIX tar -C folder . deliberately emits ./ and ./foo entries.
        let relative = if let Ok(rest) = raw.strip_prefix(".") {
            rest
        } else {
            raw.as_path()
        };
        if relative.as_os_str().is_empty() && ty.is_dir() {
            continue;
        }
        safe_path(relative)?;
        let to = target.join(relative);
        if ty.is_dir() {
            fs::create_dir_all(&to)?;
            continue;
        }
        let size = entry.size();
        expanded = account_expansion(expanded, size, free)?;
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut dest = OpenOptions::new().write(true).create_new(true).open(&to)?;
        let executable = relative.extension().and_then(|s| s.to_str()) == Some("x86_64");
        let had_execute = entry.header().mode().unwrap_or(0) & 0o111 != 0;
        let (count, sha256) = copy_cancel(
            entry.by_ref().take(size + 1),
            &mut dest,
            cancel,
            &mut buffer,
        )?;
        ensure!(
            count == size,
            "arquivo TAR com tamanho diferente do declarado"
        );
        #[cfg(unix)]
        if executable || had_execute {
            use std::os::unix::fs::PermissionsExt;
            dest.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        #[cfg(not(unix))]
        let _ = had_execute;
        dest.sync_all()?;
        inventory.push(InventoryEntry { path: relative.to_owned(), size, sha256 });
        if executable {
            candidates.push(relative.to_owned());
        }
        if i % 30 == 0 {
            notify(0.84, format!("Preparando o pacote Linux… {i} arquivos"));
        }
    }
    let mut players = candidates
        .into_iter()
        .filter(|p| valid_unity_player(&target.join(p)));
    let player = players
        .next()
        .context("o TAR não contém CostaLivre2.x86_64, UnityPlayer.so e a pasta _Data juntos")?;
    ensure!(
        players.next().is_none(),
        "mais de um executável Costa Livre 2 no pacote Linux"
    );
    Ok(player)
}

fn repair_directory(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !linked(&meta) => Ok(true),
        Ok(_) => bail!("destino de reparo não é um diretório local"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}
fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    { meta.file_type().is_symlink() }
}
fn repair_target(payload: &Path, relative: &Path, make: bool) -> Result<Option<PathBuf>> {
    safe_path(relative)?;
    ensure!(repair_directory(payload)?, "instalação desapareceu durante o reparo");
    let mut dir = payload.to_path_buf();
    for component in relative.parent().context("arquivo de reparo inválido")?.components() {
        dir.push(component);
        if !repair_directory(&dir)? {
            if !make { return Ok(None); }
            fs::create_dir(&dir)?;
            let parent = dir.parent().context("pasta de reparo inválida")?;
            sync_dir(parent)?;
        }
    }
    let target = payload.join(relative);
    match fs::symlink_metadata(&target) {
        Ok(meta) => ensure!(meta.is_file() && !linked(&meta), "arquivo de reparo não é um arquivo local comum"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Some(target))
}
fn read_inventory(payload: &Path) -> Result<Vec<InventoryEntry>> {
    let list_path = repair_target(payload, Path::new(INVENTORY), false)?.context("inventário ausente")?;
    let list = File::open(list_path)?;
    let data = read_bounded(list, MAX_INVENTORY_BYTES).context("inventário inválido")?;
    let inventory: Vec<InventoryEntry> = serde_json::from_slice(&data)?;
    ensure!(!inventory.is_empty() && inventory.len() <= MAX_FILES, "inventário inválido");
    Ok(inventory)
}
pub fn same_repair_package(v: &Installed, c: &Candidate) -> bool {
    v.inventory_version == 1 && v.asset_id == c.asset_id && v.tag == c.tag
        && v.archive_sha256.as_ref().is_some_and(|h| h.eq_ignore_ascii_case(&c.sha256))
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RepairEstimate {
    pub files: usize,
    pub bytes: u64,
}
/// Authenticity of the installed version against a fresh official Candidate
/// does not authenticate each downloaded chunk; the estimate is local only.
pub fn repair_estimate(root: &Path, v: &Installed, c: &Candidate, cancel: &AtomicBool) -> Option<RepairEstimate> {
    let check = || -> Result<RepairEstimate> {
        ensure!(same_repair_package(v, c), "versão precisa de outro pacote");
        let exe = executable_path(root, v)?;
        ensure!(platform_for_executable(&exe) == Some(Platform::current()?)
            || crate::compat::uses_compat(&exe), "a instalação não corresponde a este sistema");
        let payload = root.join("versions").join(&v.directory);
        ensure!(repair_directory(&root.join("versions"))?, "biblioteca ausente");
        let entries = read_inventory(&payload)?;
        ensure!(entries.iter().any(|entry| entry.path == v.executable), "inventário incompleto");
        let mut estimate = RepairEstimate::default();
        let mut buffer = vec![0; 128 * 1024];
        for item in entries {
            ensure!(!cancel.load(Ordering::Relaxed), "reparo cancelado");
            let path = repair_target(&payload, &item.path, false)?;
            if !path.as_ref().is_some_and(|path| {
                sha256_file(path, item.size, cancel, &mut buffer).is_ok_and(|hash| hash == item.sha256)
            }) {
                estimate.files += 1;
                estimate.bytes = estimate.bytes.saturating_add(item.size);
                ensure!(estimate.bytes <= MAX_EXPANDED, "inventário ultrapassa limite de tamanho");
            }
        }
        if estimate.files == 0 {
            // A zero-result is consumed under a profile lease to prove the
            // install intact. Require the same essential-file check as launch.
            check_unity_player_files(&exe).context("instalação incompleta")?;
        }
        Ok(estimate)
    };
    check().ok()
}

fn selective_repair(
    root: &Path, active: Installed, stage: &Path, cancel: &AtomicBool,
    entries: Vec<InventoryEntry>, list_hash: [u8; 32],
    begin_commit: impl FnOnce() -> bool,
) -> Result<Installed> {
    let payload = root.join("versions").join(&active.directory);
    ensure!(repair_directory(&root.join("versions"))?, "biblioteca ausente");
    let mut buffer = vec![0; 128 * 1024];
    let mut repairs = Vec::new();
    for item in entries {
        ensure!(!cancel.load(Ordering::Relaxed), "reparo cancelado");
        let original = repair_target(&payload, &item.path, false)?;
        let healthy = original.as_ref().is_some_and(|path| {
            sha256_file(path, item.size, cancel, &mut buffer).is_ok_and(|hash| hash == item.sha256)
        });
        if !healthy { repairs.push(item.path); }
    }
    let inventory = Path::new(INVENTORY);
    let current_inventory = repair_target(&payload, inventory, false)?;
    let len = fs::metadata(stage.join(inventory))?.len();
    let list_hash = hex::encode(list_hash);
    if !current_inventory.as_ref().is_some_and(|path|
        sha256_file(path, len, cancel, &mut buffer).is_ok_and(|hash| hash == list_hash))
    {
        repairs.push(inventory.to_owned());
    }

    ensure!(!cancel.load(Ordering::Relaxed), "reparo cancelado");
    if repairs.is_empty() { return Ok(active); }
    ensure!(begin_commit(), "reparo cancelado");
    // Newly written files are individually atomically replaced. A power loss
    // can stop the repair, but can neither truncate a valid file nor change
    // the selected and rollback markers. A rerun fixes the remainder.
    for path in repairs {
        let target = repair_target(&payload, &path, true)?.context("pasta do reparo ausente")?;
        #[cfg(windows)]
        rename_windows(&stage.join(&path), &target, true)?;
        #[cfg(not(windows))]
        fs::rename(stage.join(&path), &target)?;
        sync_dir(target.parent().context("pasta do reparo inválida")?)?;
    }
    verify_installed(root, &active)?;
    Ok(active)
}

/// A verified, extracted update that has not replaced the active marker.
pub struct PreparedInstall {
    // Fields drop in declaration order. Close the lease before deleting the
    // staging directory so cancellation also cleans up on Windows.
    _lease: TransferLease,
    stage: TempDir,
    root: PathBuf,
    tag: String,
    asset_id: u64,
    executable: PathBuf,
    published: String,
    archive_sha256: String,
    inventory_digest: [u8; 32],
    selective: bool,
}

impl PreparedInstall {
    pub fn identity(&self) -> (&str, u64) { (&self.tag, self.asset_id) }
    pub fn for_repair(mut self) -> Self { self.selective = true; self }

    pub fn compat_target(&self) -> bool { crate::compat::uses_compat(&self.executable) }

    /// Only called on the Linux legacy-upgrade fallback. Revalidate the complete
    /// staging generation against the original inventory before executing it.
    pub fn verified_compat_helper(&self, root: &Path, cancel: &AtomicBool) -> Result<PathBuf> {
        ensure!(self.root == root && self.compat_target(), "o pacote não é um helper Windows desta biblioteca");
        let payload = self.stage.path().join("payload");
        self.check_staged(&payload, cancel)?;
        let exe = repair_target(&payload, &self.executable, false)?.context(TransferDiagnosis::PackageCorrupt)?;
        Ok(exe)
    }

    // Keep a digest of the original inventory in memory, not in the directory
    // being checked. Re-hash on the activation worker while cancellation is
    // still possible, even for a selective repair of an existing installation.
    fn check_staged(&self, payload: &Path, cancel: &AtomicBool) -> Result<Vec<InventoryEntry>> {
        ensure!(repair_directory(self.stage.path())? && repair_directory(payload)?,
            TransferDiagnosis::PackageCorrupt);
        let index = repair_target(payload, Path::new(INVENTORY), false)?
            .context(TransferDiagnosis::PackageCorrupt)?;
        let data = read_bounded(File::open(index)?, MAX_INVENTORY_BYTES)?;
        ensure!(Sha256::digest(&data)[..] == self.inventory_digest, TransferDiagnosis::PackageCorrupt);
        let entries: Vec<InventoryEntry> = serde_json::from_slice(&data)?;
        drop(data);
        ensure!(!entries.is_empty() && entries.len() <= MAX_FILES, TransferDiagnosis::PackageCorrupt);
        let mut left = entries.len() + 1;
        sync_stage_dirs(payload, 0, &mut left, cancel)?;
        ensure!(left == 0, TransferDiagnosis::PackageCorrupt);
        let mut buffer = vec![0; 128 * 1024];
        for entry in &entries {
            let path = repair_target(payload, &entry.path, false)?.context(TransferDiagnosis::PackageCorrupt)?;
            ensure!(fs::metadata(&path)?.len() == entry.size, TransferDiagnosis::PackageCorrupt);
            ensure!(sha256_file(&path, entry.size, cancel, &mut buffer)? == entry.sha256,
                TransferDiagnosis::PackageCorrupt);
        }
        ensure!(!cancel.load(Ordering::Relaxed), "instalação cancelada");
        Ok(entries)
    }

    /// Switch the active marker while the caller holds the profile lease.
    /// Callers must also check for launcher-managed children from older builds.
    pub fn activate(self, root: &Path, cancel: &AtomicBool) -> Result<Installed> {
        self.activate_with_commit(root, cancel, || !cancel.load(Ordering::Relaxed))
    }

    /// The UI may coordinate a cancellation/commit transition atomically.
    pub fn activate_with_commit(
        self,
        root: &Path,
        cancel: &AtomicBool,
        begin_commit: impl FnOnce() -> bool,
    ) -> Result<Installed> {
        self.activate_inner(root, cancel, begin_commit, false)
    }

    /// Apply a verified update and prune only while both desktop locks are held.
    pub fn activate_with_commit_and_retention(
        self,
        root: &Path,
        cancel: &AtomicBool,
        begin_commit: impl FnOnce() -> bool,
        launcher: &LauncherLock,
        profile: &ProfileLease,
    ) -> Result<Installed> {
        ensure!(
            launcher.root == root && profile.root == root,
            "travas de outra instalação"
        );
        self.activate_inner(root, cancel, begin_commit, true)
    }

    fn activate_inner(
        self,
        root: &Path,
        cancel: &AtomicBool,
        begin_commit: impl FnOnce() -> bool,
        retain_only_active_and_rollback: bool,
    ) -> Result<Installed> {
        ensure!(
            self.root == root,
            "a atualização pertence a outra instalação"
        );
        ensure!(!cancel.load(Ordering::Relaxed), "instalação cancelada");
        crate::game_process::integrity::check_record(root)?;
        let payload = self.stage.path().join("payload");
        let entries = self.check_staged(&payload, cancel)?;
        if retain_only_active_and_rollback && self.selective
            && let Some(active) = selected(root)
            && active.has_hash_inventory() && active.asset_id == self.asset_id
            && active.tag == self.tag && active.executable == self.executable
            && active.archive_sha256.as_ref().is_some_and(|h| h.eq_ignore_ascii_case(&self.archive_sha256))
        {
            return selective_repair(root, active, &payload, cancel, entries, self.inventory_digest, begin_commit);
        }
        drop(entries);
        if let Some(active) = selected(root)
            && let Ok(old_exe) = executable_path(root, &active)
        {
            // Um extra ausente ou sem espaço não impede atualizar o jogo.
            // A versão anterior retém seu pacote independente.
            let new_exe = payload.join(&self.executable);
            crate::hd_pack::inherit(&old_exe, &new_exe, cancel)?;
        }
        ensure!(!cancel.load(Ordering::Relaxed), "instalação cancelada");
        let id = next_id(root)?;
        let directory = format!("{}-{id:039}", self.asset_id);
        let destination = root.join("versions").join(&directory);
        ensure!(begin_commit(), "instalação cancelada");
        #[cfg(windows)]
        rename_write_through(&payload, &destination)?;
        #[cfg(not(windows))]
        fs::rename(&payload, &destination)?;
        let installed = Installed {
            tag: self.tag,
            asset_id: self.asset_id,
            directory,
            executable: self.executable,
            published: self.published,
            inventory_version: 1,
            archive_sha256: Some(self.archive_sha256),
        };
        // A visible pointer is never written before the payload's directory entry.
        // A flush failure takes the same cleanup path as a failed publication.
        let publication = sync_dir(&root.join("versions"))
            .and_then(|_| sync_dir(self.stage.path()))
            .and_then(|_| activate(root, &installed, id));
        match publication {
            Ok(true) if retain_only_active_and_rollback => prune_completed(root),
            Ok(_) => {
                // Preserve previous payloads if permission to prune was not
                // proven, or sync failed after the active pointer became visible.
            }
            Err(err) => {
                // A failed publication cannot remove the active payload.
                if !root.join("active").join(format!("{id:039}.json")).exists() {
                    let _ = fs::remove_dir_all(destination);
                }
                return Err(err);
            }
        }
        Ok(installed)
    }
}

pub fn prepare(
    root: &Path,
    client: &Client,
    c: &Candidate,
    cancel: &AtomicBool,
    download_kib_per_second: u64,
    notify: impl FnMut(f32, String),
) -> Result<PreparedInstall> {
    prepare_from_source(root, c, cancel, notify, |archive, notify| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(resume::transfer(client, c, &root.join("downloads"), archive,
            cancel, download_kib_per_second, notify))
    })
}

// Stage the authenticated bytes on the install volume before extraction.
// The source callback must check the complete archive against the trusted candidate.
pub(crate) fn prepare_from_source<N: FnMut(f32, String)>(
    root: &Path,
    c: &Candidate,
    cancel: &AtomicBool,
    mut notify: N,
    source: impl FnOnce(&Path, &mut N) -> Result<()>,
) -> Result<PreparedInstall> {
    paths_for(root)?;
    crate::game_process::integrity::check_record(root)?;
    let mut staging = Builder::new();
    staging.prefix(".download-").rand_bytes(STAGE_SUFFIX);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage = staging.tempdir_in(root.join("versions"))?;
    let lease = OpenOptions::new().read(true).write(true).create_new(true)
        .open(stage.path().join(".lease"))?;
    let mut lease = TransferLease::acquire(lease)?;
    lease.0.write_all(STAGE_ID)?;
    lease.0.sync_all()?;
    let archive = stage.path().join("game.package");
    let payload = stage.path().join("payload");
    fs::create_dir(&payload)?;
    source(&archive, &mut notify)?;
    notify(0.73, "Integridade verificada. Preparando arquivos…".into());
    let mut inventory = Vec::new();
    let executable = match c.archive {
        Archive::WindowsZip => extract(
            &mut ZipArchive::new(File::open(&archive)?)?,
            &payload,
            cancel,
            &mut inventory,
            &mut notify,
        )?,
        Archive::LinuxTarGz => extract_linux(File::open(&archive)?, &payload, cancel, &mut inventory, &mut notify)?,
    };
    ensure!(!cancel.load(Ordering::Relaxed), "instalação cancelada");
    if crate::studio::Settings::load(root).dedup {
        let shared = delta::dedup(root, &payload, &inventory, cancel)?;
        notify(0.98, format!("Blocos compartilhados por cópia sob escrita: {} MiB", shared / 1048576));
    }
    let inventory_digest = write_inventory(&payload, inventory)?;
    let _ = fs::remove_file(&archive);
    notify(0.98, "Arquivos verificados e preparados.".into());
    Ok(PreparedInstall {
        _lease: lease,
        stage,
        root: root.to_owned(),
        tag: c.tag.clone(),
        asset_id: c.asset_id,
        executable,
        published: c.published.clone(),
        archive_sha256: c.sha256.clone(),
        inventory_digest,
        selective: false,
    })
}

pub fn install(
    root: &Path,
    client: &Client,
    c: &Candidate,
    cancel: &AtomicBool,
    download_kib_per_second: u64,
    mut notify: impl FnMut(f32, String),
) -> Result<Installed> {
    let prepared = prepare(
        root,
        client,
        c,
        cancel,
        download_kib_per_second,
        &mut notify,
    )?;
    let _profile = lease_profile(root)?;
    let installed = prepared.activate(root, cancel)?;
    notify(1.0, "Versão instalada e pronta.".into());
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn transfer_cancel_precedes_poll_and_discarded_ready_value() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cancel = AtomicBool::new(true);
        let ran = std::cell::Cell::new(false);
        let result = runtime.block_on(until_cancel(async { ran.set(true) }, &cancel));
        assert!(result.is_err());
        assert!(!ran.get());

        cancel.store(false, Ordering::Relaxed);
        let result = runtime.block_on(until_cancel(
            async { cancel.store(true, Ordering::Relaxed) },
            &cancel,
        ));
        assert!(result.is_err());
    }

    #[test]
    fn activation_markers_sort_by_numeric_sequence_in_mixed_formats() {
        let root = tempfile::tempdir().unwrap();
        let active = root.path().join("active");
        fs::create_dir(&active).unwrap();
        let canonical_ten = format!("{:039}.json", 10);
        for name in [
            "9.json",
            "10.json",
            canonical_ten.as_str(),
            "+11.json",
            "12.txt",
        ] {
            fs::write(active.join(name), []).unwrap();
        }
        let names = ordered_markers(root.path())
            .into_iter()
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(names, [canonical_ten.as_str(), "10.json", "9.json"]);
    }

    #[test]
    fn hash_requires_the_exact_snapshot_length() {
        let mut buffer = [0u8; 2];
        let cancel = AtomicBool::new(false);
        assert_eq!(
            sha256_exact(&b"abc"[..], 3, &cancel, &mut buffer).unwrap(),
            hex::encode(Sha256::digest(b"abc"))
        );
        assert!(sha256_exact(&b"ab"[..], 3, &cancel, &mut buffer).is_err());
        // An endless input is stopped after exactly one surplus byte.
        let mut endless = std::io::repeat(b'x');
        let mut consumed = 0;
        let counted = std::io::Read::by_ref(&mut endless);
        let reader = test_reader(counted, &mut consumed);
        assert!(sha256_exact(reader, 3, &cancel, &mut buffer).is_err());
        assert_eq!(consumed, 4);
        cancel.store(true, Ordering::Relaxed);
        assert!(sha256_exact(&b""[..], 0, &cancel, &mut buffer).is_err());
    }

    fn test_reader<'a>(mut source: impl Read + 'a, consumed: &'a mut usize) -> impl Read + 'a {
        CountingReader(move |buf: &mut [u8]| {
            let read = source.read(buf)?;
            *consumed += read;
            Ok(read)
        })
    }

    struct CountingReader<F>(F);

    impl<F: FnMut(&mut [u8]) -> std::io::Result<usize>> Read for CountingReader<F> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            (self.0)(buf)
        }
    }

    #[test]
    fn verification_detects_unity_data_truncation_before_launch() {
        let root = tempfile::tempdir().unwrap();
        let payload = root.path().join("versions/test-player");
        let data = payload.join("CostaLivre2_Data");
        fs::create_dir_all(&data).unwrap();
        let exe = match Platform::current().unwrap() {
            Platform::Windows => {
                fs::write(payload.join("UnityPlayer.dll"), b"player").unwrap();
                payload.join("CostaLivre2.exe")
            }
            Platform::Linux => {
                fs::write(payload.join("UnityPlayer.so"), b"player").unwrap();
                payload.join("CostaLivre2.x86_64")
            }
        };
        fs::write(&exe, b"executable").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(data.join("globalgamemanagers"), b"managers").unwrap();
        let scene = data.join("level0");
        fs::write(&scene, b"scene").unwrap();
        let mut version = Installed {
            directory: "test-player".into(),
            asset_id: 12,
            executable: exe.file_name().unwrap().into(),
            tag: "test".into(),
            published: String::new(),
            inventory_version: 0,
            archive_sha256: None,
        };
        verify_installed(root.path(), &version).unwrap(); // Legacy install.
        collect_fixture_inventory(&payload, &AtomicBool::new(false)).unwrap();
        version.inventory_version = 1;
        verify_installed(root.path(), &version).unwrap();
        fs::write(&scene, b"Scene").unwrap();
        assert!(
            verify_installed_full(root.path(), &version)
                .unwrap_err()
                .to_string()
                .contains("level0")
        );
        fs::write(scene, b"").unwrap();
        assert!(
            verify_installed(root.path(), &version)
                .unwrap_err()
                .to_string()
                .contains("level0")
        );
        fs::remove_file(payload.join(INVENTORY)).unwrap();
        assert!(
            verify_installed(root.path(), &version)
                .unwrap_err()
                .to_string()
                .contains("inventário")
        );
    }

    #[test]
    fn marker_publication_preserves_existing_marker() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("active.json");
        fs::write(&target, b"previous").unwrap();
        let mut tmp = NamedTempFile::new_in(root.path()).unwrap();
        tmp.write_all(b"replacement").unwrap();
        assert!(publish_marker(tmp, &target).is_err());
        assert_eq!(fs::read(target).unwrap(), b"previous");
    }

    #[test]
    fn retention_keeps_active_rollback_and_foreign_dirs() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let _launcher = lock(root).unwrap();
        let _profile = lease_profile(root).unwrap();
        for (id, asset) in [(1, 1), (2, 2), (3, 3), (4, 3)] {
            let name = format!("{asset}-{id:039}");
            let base = root.join("versions").join(&name);
            fs::create_dir_all(base.join("Costa Livre 2_Data")).unwrap();
            fs::write(base.join("Costa Livre 2.exe"), b"data").unwrap();
            fs::write(base.join("UnityPlayer.dll"), b"data").unwrap();
            fs::write(base.join("Costa Livre 2_Data/globalgamemanagers"), b"data").unwrap();
            collect_fixture_inventory(&base, &AtomicBool::new(false)).unwrap();
            activate(
                root,
                &Installed {
                    directory: name,
                    asset_id: asset,
                    tag: id.to_string(),
                    executable: "Costa Livre 2.exe".into(),
                    published: String::new(),
                    inventory_version: 1,
                    archive_sha256: None,
                },
                id,
            )
            .unwrap();
        }
        let versions = root.join("versions");
        fs::create_dir(versions.join("manually-installed")).unwrap();
        prune_completed(root);
        assert_eq!(selected(root).unwrap().tag, "4");
        assert_eq!(previous(root).unwrap().tag, "2");
        assert_eq!(ordered_markers(root).len(), 2);
        assert_eq!(fs::read_dir(&versions).unwrap().count(), 3);
        assert!(versions.join("manually-installed").is_dir());
    }

    fn prepared_fixture(root: &Path, id: u64) -> PreparedInstall {
        let bytes = build_zip();
        let candidate = Candidate {
            tag: format!("v{id}"), archive: Archive::WindowsZip,
            asset_id: id, size: bytes.len() as u64, sha256: hex::encode(Sha256::digest(&bytes)),
            url: "https://example.invalid/fixture.zip".parse().unwrap(), published: "2026-12-13".into(),
        };
        prepare_from_source(root, &candidate, &AtomicBool::new(false), |_, _| {}, |path, _| {
            fs::write(path, &bytes)?;
            Ok(())
        }).unwrap()
    }

    #[test]
    fn shared_blocks_preserve_rollback_and_reject_corrupt_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cancel = AtomicBool::new(false);
        let version = prepared_fixture(root, 1).activate(root, &cancel).unwrap();
        let old = root.join("versions").join(version.directory);
        let payload = tempfile::tempdir_in(root).unwrap();
        let bytes = vec![77; 131072];
        let source = old.join("old.data");
        let target = payload.path().join("new.data");
        fs::write(&source, &bytes).unwrap();
        fs::remove_file(old.join(INVENTORY)).unwrap();
        collect_fixture_inventory(&old, &cancel).unwrap();
        fs::write(&target, &bytes).unwrap();
        collect_fixture_inventory(payload.path(), &cancel).unwrap();
        let entries = read_inventory(payload.path()).unwrap();
        let shared = delta::dedup(root, payload.path(), &entries, &cancel).unwrap();
        assert!(shared == 0 || shared == bytes.len() as u64);
        fs::write(&source, vec![14; bytes.len()]).unwrap();
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert_eq!(delta::dedup(root, payload.path(), &entries, &cancel).unwrap(), 0);
        assert_eq!(fs::read(target).unwrap(), bytes);
    }

    #[test]
    fn retention_preserves_a_verified_rollback_past_a_damaged_generation() {
        for known in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let launcher = lock(root).unwrap();
            let profile = lease_profile(root).unwrap();
            let cancel = AtomicBool::new(false);
            let apply = |id| prepared_fixture(root, id)
                .activate_with_commit_and_retention(root, &cancel, || true, &launcher, &profile).unwrap();
            let good = apply(1);
            let bad = apply(2);
            let library = executable_path(root, &bad).unwrap().with_file_name("UnityPlayer.dll");
            fs::write(&library, vec![0; fs::metadata(&library).unwrap().len() as usize]).unwrap();
            assert!(complete(root, &bad));
            if known { assert!(crate::game_process::integrity::verify_and_clear(root, &bad).is_err()); }
            let current = apply(3);
            assert_eq!(selected(root).unwrap().directory, current.directory);
            assert_eq!(previous(root).unwrap().directory, good.directory);
            assert_eq!(activate_previous(root).unwrap().directory, good.directory);
            verify_installed_full(root, &good).unwrap();
        }
    }

    #[test]
    fn unreadable_evidence_and_foreign_files_cannot_destroy_a_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let launcher = lock(root).unwrap();
        let profile = lease_profile(root).unwrap();
        let cancel = AtomicBool::new(false);
        let apply = |id| prepared_fixture(root, id)
            .activate_with_commit_and_retention(root, &cancel, || true, &launcher, &profile).unwrap();
        let old = apply(1);
        let note = root.join("versions").join(old.directory).join("local.txt");
        fs::write(&note, "owned by the player").unwrap();
        let manual = root.join("versions").join(format!("88-{:039}", 77));
        fs::create_dir(&manual).unwrap();
        apply(2);
        let current = apply(3);
        assert!(manual.is_dir());
        assert_eq!(fs::read_to_string(&note).unwrap(), "owned by the player");
        let pending = prepared_fixture(root, 4);
        fs::write(root.join("confirmed-damage-v1.json"), b"{").unwrap();
        let error = pending.activate_with_commit_and_retention(root, &cancel, || true, &launcher, &profile).unwrap_err();
        assert_eq!(crate::launcher_reliability::diagnose_transfer(&error), TransferDiagnosis::IntegrityRecord);
        assert_eq!(selected(root).unwrap().directory, current.directory);
    }

    #[test]
    #[cfg(unix)]
    fn lock_never_claims_an_unowned_stale_download_directory() {
        let dir = tempfile::tempdir().unwrap();
        let unrelated = dir.path().join("versions/.download-abc123");
        fs::create_dir_all(&unrelated).unwrap();
        fs::write(unrelated.join("nota.txt"), b"keep").unwrap();
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        File::open(&unrelated).unwrap().set_modified(past).unwrap();
        let _lock = lock(dir.path()).unwrap();
        assert_eq!(fs::read(unrelated.join("nota.txt")).unwrap(), b"keep");
        assert!(!unrelated.join(".lease").exists());
    }

    #[test]
    fn stale_cleanup_requires_an_owned_released_stage_and_no_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let _lock = lock(root).unwrap();
        let ready = prepared_fixture(root, 1);
        let path = ready.stage.keep();
        let future = SystemTime::now() + Duration::from_secs(48 * 3600);
        clean_staging_at(root, future);
        assert!(path.exists());
        #[cfg(unix)]
        let _inherited = ready._lease.0.try_clone().unwrap();
        drop(ready._lease);
        clean_staging(root);
        assert!(path.exists());
        let note = path.join("local.txt");
        fs::write(&note, b"local").unwrap();
        clean_staging_at(root, future);
        assert!(note.exists());
        fs::remove_file(note).unwrap();
        clean_staging_at(root, future);
        assert!(!path.exists());
    }

    #[test]
    fn stage_changes_while_waiting_do_not_replace_the_selected_version_or_a_repair() {
        for change in ["same_size", "new_inventory", "extra_file", "repair"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let launcher = lock(root).unwrap();
            let profile = lease_profile(root).unwrap();
            let cancel = AtomicBool::new(false);
            let old = prepared_fixture(root, 1)
                .activate_with_commit_and_retention(root, &cancel, || true, &launcher, &profile).unwrap();
            let staged = if change == "repair" { prepared_fixture(root, 1).for_repair() }
                else { prepared_fixture(root, 2) };
            let payload = staged.stage.path().join("payload");
            let library = payload.join(&staged.executable).with_file_name("UnityPlayer.dll");
            if change == "extra_file" {
                fs::write(payload.join("extra.txt"), b"data").unwrap();
            } else {
                let mut data = fs::read(&library).unwrap();
                data[0] ^= 1;
                fs::write(&library, &data).unwrap();
                if matches!(change, "new_inventory" | "repair") {
                    fs::remove_file(payload.join(INVENTORY)).unwrap();
                    collect_fixture_inventory(&payload, &cancel).unwrap();
                }
            }
            let mut entered = false;
            let error = staged.activate_with_commit_and_retention(root, &cancel,
                || { entered = true; true }, &launcher, &profile).unwrap_err();
            assert!(!entered);
            assert_eq!(crate::launcher_reliability::diagnose_transfer(&error), TransferDiagnosis::PackageCorrupt);
            assert_eq!(selected(root).unwrap().directory, old.directory);
            verify_installed_full(root, &old).unwrap();
        }
    }

    #[test]
    fn expansion_differentiates_low_space_from_an_oversize_archive() {
        assert_eq!(account_expansion(7, 8, INSTALL_RESERVE + 16).unwrap(), 15);
        for (used, next, free, expected) in [
            (7, 8, INSTALL_RESERVE + 15, TransferDiagnosis::Storage),
            (MAX_EXPANDED, 1, u64::MAX, TransferDiagnosis::PackageMismatch),
            (u64::MAX, 1, u64::MAX, TransferDiagnosis::PackageMismatch),
        ] {
            let error = account_expansion(used, next, free).unwrap_err();
            assert_eq!(crate::launcher_reliability::diagnose_transfer(&error), expected);
        }
    }

    #[test]
    fn rejected_and_cancelled_updates_leave_the_selected_version_launchable() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let launcher = lock(root).unwrap();
        let profile = lease_profile(root).unwrap();
        let cancel = AtomicBool::new(false);
        let old = prepared_fixture(root, 1)
            .activate_with_commit_and_retention(root, &cancel, || true, &launcher, &profile).unwrap();
        let client = Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
        for (id, data, expected) in [
            (2, build_zip(), TransferDiagnosis::PackageCorrupt),
            (3, b"not a zip".to_vec(), TransferDiagnosis::InvalidArchive),
        ] {
            let (mut c, worker) = serve_zip(data, id, "update");
            if id == 2 { c.sha256 = "00".repeat(32); }
            let error = prepare(root, &client, &c, &cancel, 0, |_, _| {}).err().unwrap();
            worker.join().unwrap();
            assert_eq!(crate::launcher_reliability::diagnose_transfer(&error), expected);
            assert_eq!(selected(root).unwrap().directory, old.directory);
        }
        let (c, worker) = serve_zip(build_zip(), 4, "cancel-verify");
        assert!(prepare(root, &client, &c, &cancel, 0, |progress, _| {
            if progress >= 0.725 { cancel.store(true, Ordering::Relaxed); }
        }).is_err());
        worker.join().unwrap();
        assert!(cancel.swap(false, Ordering::Relaxed));
        let ready = prepare(root, &client, &c, &cancel, 0, |_, _| {}).unwrap();
        assert!(ready.activate_with_commit_and_retention(root, &cancel, || false, &launcher, &profile).is_err());
        assert_eq!(selected(root).unwrap().directory, old.directory);
        assert_eq!(ordered_markers(root).len(), 1);
        assert_eq!(fs::read_dir(root.join("versions")).unwrap().count(), 1);
        verify_installed_full(root, &old).unwrap();
    }

    #[test]
    fn unsafe_archive_paths_are_rejected() {
        for name in [
            "../outside",
            "/abs",
            "clean/../../outside",
            "file:stream",
            "CON.txt",
            "foo.",
            "nul .exe",
            "COM¹.txt",
        ] {
            assert!(safe_path(Path::new(name)).is_err(), "{name}");
        }
        // Check the raw ZIP name before converting it to a Windows Path, where
        // backslashes are already interpreted as separators.
        assert!(!valid_zip_name("foo\\outside"));
        assert!(valid_zip_name("foo/outside"));
        assert!(safe_path(Path::new("CostaLivre2_Data/sharedassets0.assets")).is_ok());
    }

    #[test]
    fn extract_finds_player_inside_release_and_rejects_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let z = tmp.path().join("game.zip");
        let payload = tmp.path().join("payload");
        let mk = |duplicate| {
            fs::create_dir_all(&payload).unwrap();
            let mut zip = ZipWriter::new(File::create(&z).unwrap());
            for filename in [
                "Build/Costa Livre 2.exe",
                "Build/UnityPlayer.dll",
                "Build/Costa Livre 2_Data/globalgamemanagers",
            ] {
                zip.start_file(filename, SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"x").unwrap();
            }
            if duplicate {
                zip.start_file("Build/UnityPlayer.dll", SimpleFileOptions::default())
                    .unwrap_err();
            }
            zip.finish().unwrap();
        };
        mk(false);
        let mut zip = ZipArchive::new(File::open(&z).unwrap()).unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(
            extract(&mut zip, &payload, &cancel, &mut Vec::new(), &mut |_, _| {}).unwrap(),
            Path::new("Build/Costa Livre 2.exe")
        );
        // A retry cannot overwrite a path already on disk.
        assert!(extract(&mut zip, &payload, &cancel, &mut Vec::new(), &mut |_, _| {}).is_err());
    }

    #[test]
    fn transfer_status_uses_measured_speed_and_bounds_the_eta() {
        const TOTAL: u64 = 100_000_000;
        assert!(transfer_status(4_000_000, TOTAL, None).ends_with("baixados"));
        assert!(transfer_status(40_000_000, TOTAL, Some(2_000_000.0)).ends_with("2.0 MB/s · ~30s"));
        assert!(transfer_status(0, TOTAL, Some(200_000.0)).ends_with("200 KB/s · ~9 min"));
        assert!(!transfer_status(TOTAL, TOTAL, Some(2_000_000.0)).contains('~'));
        assert!(!transfer_status(0, TOTAL, Some(f64::NAN)).contains("MB/s"));
    }

    #[test]
    fn download_install_cancel_and_hash_mismatch_keep_current_version() {
        let root = tempfile::tempdir().unwrap();
        let archive = build_zip();
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let flag = AtomicBool::new(false);
        let (first, server) = serve_zip(archive.clone(), 11, "v1");
        let v1 = install(root.path(), &client, &first, &flag, 0, |_, _| {}).unwrap();
        server.join().unwrap();
        let (mut second, server) = serve_zip(archive.clone(), 12, "v2");
        second.sha256 = "00".repeat(32);
        assert!(install(root.path(), &client, &second, &flag, 0, |_, _| {}).is_err());
        server.join().unwrap();
        assert_eq!(installed(root.path()).unwrap().tag, "v1");
        // The canceled attempt does not need a server: it must stop before polling HTTP.
        let mut third = first.clone();
        third.tag = "v3".into();
        third.asset_id = 13;
        flag.store(true, Ordering::Relaxed);
        let result = install(root.path(), &client, &third, &flag, 0, |_, _| {});
        assert!(result.unwrap_err().to_string().contains("download cancelado"));
        assert_eq!(installed(root.path()).unwrap().directory, v1.directory);
        let (fourth, server) = serve_zip(archive, 14, "v4");
        flag.store(false, Ordering::Relaxed);
        assert!(install(root.path(), &client, &fourth, &flag, 0, |_, _| {}).is_ok());
        server.join().unwrap();
        assert_eq!(installed(root.path()).unwrap().tag, "v4");
        assert!(root.path().join("versions").join(v1.directory).is_dir());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn windows_zip_download_launch_and_legacy_rollback_on_linux() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let binary = runtime.path().join("wine");
        fs::write(&binary, br#"#!/bin/sh
printf '%s\n' "$WINEPREFIX" "$PWD" "$@" > compat-proof.txt
"#).unwrap();
        fs::set_permissions(binary, fs::Permissions::from_mode(0o700)).unwrap();
        let client = Client::builder().timeout(Duration::from_secs(4)).build().unwrap();
        let cancel = AtomicBool::new(false);
        let (mut linux, server) = serve_zip(build_linux(false), 10, "v1");
        linux.archive = Archive::LinuxTarGz;
        install(root.path(), &client, &linux, &cancel, 0, |_, _| {}).unwrap();
        server.join().unwrap();

        let (windows, server) = serve_zip(build_zip(), 9, "v1");
        // Legacy Windows packages remain usable on Linux for existing installs
        // and explicit recovery, but are no longer chosen for new downloads.
        assert_eq!(windows.archive.platform(), Platform::Windows);
        assert_eq!(Platform::game_download().unwrap(), Platform::Linux);
        let v = install(root.path(), &client, &windows, &cancel, 0, |_, _| {}).unwrap();
        server.join().unwrap();
        verify_installed_full(root.path(), &v).unwrap();
        let exe = executable_path(root.path(), &v).unwrap();
        let mut player = launch_using(root.path(), &v, &["-screen-width", "960"], |root, exe| {
            crate::compat::linux::make_command(root, exe, exe.parent().unwrap(), runtime.path().as_os_str())
        }).unwrap();
        assert!(player.wait().unwrap().success());
        let working = exe.parent().unwrap();
        let proof = fs::read_to_string(working.join("compat-proof.txt")).unwrap();
        assert_eq!(proof.lines().collect::<Vec<_>>(), [
            root.path().join("wine-prefix").to_str().unwrap(), working.to_str().unwrap(),
            exe.to_str().unwrap(), "-screen-width", "960",
        ]);
        assert_eq!(validate_previous(root.path()).unwrap().asset_id, 10);

        // An explicit switch to the native package retains both the Windows
        // installation for rollback and the separate Wine save directory.
        let compat_save = root.path().join("wine-prefix").join("test-save");
        fs::create_dir_all(compat_save.parent().unwrap()).unwrap();
        fs::write(&compat_save, b"wine-save").unwrap();
        let (mut native, server) = serve_zip(build_linux(false), 11, "v1");
        native.archive = Archive::LinuxTarGz;
        let activated = install(root.path(), &client, &native, &cancel, 0, |_, _| {}).unwrap();
        server.join().unwrap();
        assert_eq!(platform_for_executable(&activated.executable), Some(Platform::Linux));
        let mut process = launch(root.path(), &activated).unwrap();
        assert!(process.wait().unwrap().success());
        assert_eq!(validate_previous(root.path()).unwrap().asset_id, v.asset_id);
        assert_eq!(fs::read(compat_save).unwrap(), b"wine-save");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_release_installs_executes_and_rejects_links_without_replacing_active() {
        let root = tempfile::tempdir().unwrap();
        let flag = AtomicBool::new(false);
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .unwrap();
        let (mut good, server) = serve_zip(build_linux(false), 20, "linux-v1");
        good.archive = Archive::LinuxTarGz;
        let active = install(root.path(), &client, &good, &flag, 0, |_, _| {}).unwrap();
        server.join().unwrap();
        let mut p = launch(root.path(), &active).unwrap();
        assert!(p.wait().unwrap().success());
        let game_dir = executable_path(root.path(), &active)
            .unwrap()
            .parent()
            .unwrap()
            .to_owned();
        assert_eq!(
            fs::read_to_string(game_dir.join("launch-proof.txt")).unwrap(),
            "ok"
        );
        let (mut bad, server) = serve_zip(build_linux(true), 21, "linux-v2");
        bad.archive = Archive::LinuxTarGz;
        assert!(install(root.path(), &client, &bad, &flag, 0, |_, _| {}).is_err());
        server.join().unwrap();
        assert_eq!(installed(root.path()).unwrap().tag, "linux-v1");
    }

    #[cfg(target_os = "linux")]
    fn build_linux(with_link: bool) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut bundle = tar::Builder::new(encoder);
        for (name, data) in [
            (
                "./CostaLivre2.x86_64",
                &b"#!/bin/sh\nprintf ok > launch-proof.txt\n"[..],
            ),
            ("./UnityPlayer.so", &b"fixture"[..]),
            ("./CostaLivre2_Data/globalgamemanagers", &b"fixture"[..]),
        ] {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644); // The launcher restores the player execute bit.
            h.set_size(data.len() as u64);
            h.set_cksum();
            bundle.append_data(&mut h, name, data).unwrap();
        }
        if with_link {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            bundle
                .append_link(&mut h, "bad-link", "../outside")
                .unwrap();
        }
        bundle.into_inner().unwrap().finish().unwrap()
    }

    pub(super) fn build_zip() -> Vec<u8> {
        let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in [
            "CostaLivre2.exe",
            "UnityPlayer.dll",
            "CostaLivre2_Data/globalgamemanagers",
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(b"synthetic local fixture").unwrap();
        }
        zip.finish().unwrap().into_inner()
    }
    pub(super) fn serve_zip(
        bytes: Vec<u8>,
        asset_id: u64,
        tag: &str,
    ) -> (Candidate, std::thread::JoinHandle<()>) {
        serve_zip_attempts(bytes, asset_id, tag, vec![(200, usize::MAX)])
    }

    #[test]
    fn bounded_metadata_read_stops_a_growing_or_endless_input() {
        assert_eq!(read_bounded(&b"abc"[..], 3).unwrap(), b"abc");
        assert_eq!(read_bounded(&b""[..], 0).unwrap(), b"");
        let mut consumed = 0;
        let endless = test_reader(std::io::repeat(b'x'), &mut consumed);
        let error = read_bounded(endless, 3).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(consumed, 4);
    }

    fn serve_zip_attempts(
        bytes: Vec<u8>, asset_id: u64, tag: &str, attempts: Vec<(u16, usize)>,
    ) -> (Candidate, std::thread::JoinHandle<()>) {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/game.zip", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let candidate = Candidate {
            tag: tag.into(),
            archive: Archive::WindowsZip,
            asset_id,
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&bytes)),
            url,
            published: "2026-12-04".into(),
        };
        let worker = std::thread::spawn(move || {
            for (status, limit) in attempts {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let _ = stream.read(&mut [0; 2048]);
                let _ = write!(stream,
                    "HTTP/1.1 {status} Test Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    if status == 200 { bytes.len() } else { 0 });
                if status == 200 {
                    let _ = stream.write_all(&bytes[..bytes.len().min(limit)]);
                }
            }
        });
        (candidate, worker)
    }

    #[test]
    fn transient_download_failures_retry_without_publishing_partial_bytes() {
        let root = tempfile::tempdir().unwrap();
        let client = Client::builder().timeout(Duration::from_secs(3)).build().unwrap();
        let cancel = AtomicBool::new(false);
        for attempts in [vec![(503, 0), (200, usize::MAX)], vec![(200, 8), (200, usize::MAX)]] {
            let (candidate, server) = serve_zip_attempts(build_zip(), 301, "retry", attempts);
            let archive = root.path().join("verified.package");
            let mut verified = false;
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(transfer(&client, &candidate, &archive, &cancel, 0, &mut |progress, _| {
                assert!(!archive.exists(), "unverified download was published");
                verified |= progress >= 0.725;
            })).unwrap();
            server.join().unwrap();
            assert!(verified);
            assert_eq!(hex::encode(Sha256::digest(fs::read(&archive).unwrap())), candidate.sha256);
            fs::remove_file(archive).unwrap();
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn download_retry_wait_is_cancellable_and_preserves_existing_files() {
        let root = tempfile::tempdir().unwrap();
        let client = Client::builder().timeout(Duration::from_secs(3)).build().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let cancel = AtomicBool::new(false);
        let archive = root.path().join("existing.package");
        fs::write(&archive, b"preserve").unwrap();
        let (candidate, server) = serve_zip(build_zip(), 302, "existing");
        assert!(runtime.block_on(transfer(&client, &candidate, &archive, &cancel, 0, &mut |_, _| {})).is_err());
        server.join().unwrap();
        assert_eq!(fs::read(&archive).unwrap(), b"preserve");

        let (candidate, server) = serve_zip_attempts(build_zip(), 303, "cancel-retry", vec![(503, 0)]);
        assert!(runtime.block_on(transfer(&client, &candidate, &archive, &cancel, 0, &mut |_, status| {
            if status.contains("tentativa") { cancel.store(true, Ordering::Relaxed); }
        })).is_err());
        server.join().unwrap();
        assert!(cancel.load(Ordering::Relaxed));
        assert_eq!(fs::read(&archive).unwrap(), b"preserve");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn retries_are_bounded_and_never_bypass_rate_limits_or_integrity_failures() {
        let root = tempfile::tempdir().unwrap();
        let client = Client::builder().timeout(Duration::from_secs(3)).build().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let cancel = AtomicBool::new(false);
        let archive = root.path().join("verified.package");
        let (candidate, server) = serve_zip_attempts(build_zip(), 304, "exhausted", vec![(503, 0); 3]);
        let mut retries = 0;
        assert!(runtime.block_on(transfer(&client, &candidate, &archive, &cancel, 0, &mut |_, status| {
            retries += usize::from(status.contains("tentativa"));
        })).is_err());
        server.join().unwrap();
        assert_eq!(retries, 2);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);

        for status in [429, 403, 404, 200] {
            let (mut candidate, server) = serve_zip_attempts(build_zip(), 305, "no-retry", vec![(status, usize::MAX)]);
            if status == 200 { candidate.sha256 = "00".repeat(32); }
            let mut retried = false;
            assert!(runtime.block_on(transfer(&client, &candidate, &archive, &cancel, 0, &mut |_, status| {
                retried |= status.contains("tentativa");
            })).is_err());
            server.join().unwrap();
            assert!(!retried);
            assert!(!archive.exists());
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn versions_are_transactional_and_rollback_preserves_older_data() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        let a = Installed {
            tag: "v1".into(),
            asset_id: 12,
            directory: "first".into(),
            executable: "CostaLivre2.exe".into(),
            published: "2026-11-10".into(),
            inventory_version: 0,
            archive_sha256: None,
        };
        let mut b = a.clone();
        b.tag = "v2".into();
        b.asset_id = 13;
        b.directory = "second".into();
        paths_for(p).unwrap();
        for v in [&a, &b] {
            let folder = p.join("versions").join(&v.directory);
            fs::create_dir_all(folder.join("CostaLivre2_Data")).unwrap();
            fs::write(folder.join("CostaLivre2.exe"), b"exe").unwrap();
            fs::write(folder.join("UnityPlayer.dll"), b"dll").unwrap();
            fs::write(folder.join("CostaLivre2_Data/globalgamemanagers"), b"data").unwrap();
        }
        activate(p, &a, 12).unwrap();
        activate(p, &b, 15).unwrap();
        fs::write(
            p.join("active").join(format!("{:039}.json", 20)),
            b"{partial",
        )
        .unwrap();
        assert_eq!(installed(p).unwrap().tag, "v2");
        assert_eq!(activate_previous(p).unwrap().tag, "v1");
        assert_eq!(installed(p).unwrap().tag, "v1");
        assert_eq!(previous(p).unwrap().tag, "v2");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rollback_validation_rejects_same_length_corruption_before_publication() {
        let root = tempfile::tempdir().unwrap();
        let client = Client::builder().timeout(Duration::from_secs(3)).build().unwrap();
        let cancel = AtomicBool::new(false);
        for (tag, id) in [("v1", 8), ("v2", 9)] {
            let (mut candidate, worker) = serve_zip(build_linux(false), id, tag);
            candidate.archive = Archive::LinuxTarGz;
            install(root.path(), &client, &candidate, &cancel, 0, |_, _| {}).unwrap();
            worker.join().unwrap();
        }
        let old = validate_previous(root.path()).unwrap();
        assert_eq!(old.tag, "v1");
        let parent = executable_path(root.path(), &old).unwrap();
        fs::write(parent.with_file_name("UnityPlayer.so"), b"CORRUPT").unwrap();
        assert!(validate_previous(root.path()).is_err());
        assert_eq!(selected(root.path()).unwrap().tag, "v2");
    }

    #[test]
    fn intact_repair_clears_damage_only_after_one_checked_scan_with_correct_lease() {
        use crate::game_process::{integrity, profile};
        let _serial = profile::test_serial();
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let path = root.path();
        let client = Client::builder().timeout(Duration::from_secs(3)).build().unwrap();
        let cancel = AtomicBool::new(false);
        #[cfg(target_os = "linux")]
        let (archive, fixture) = (Archive::LinuxTarGz, build_linux(false));
        #[cfg(not(target_os = "linux"))]
        let (archive, fixture) = (Archive::WindowsZip, build_zip());
        let (mut candidate, server) = serve_zip(fixture, 8, "v2");
        candidate.archive = archive;
        let current = install(path, &client, &candidate, &cancel, 0, |_, _| {}).unwrap();
        server.join().unwrap();
        integrity::mark(path, &current).unwrap();
        let wrong = profile::lease_library(elsewhere.path()).unwrap();
        assert!(integrity::estimate_repair_checked(path, &current, &candidate, &cancel, &wrong).is_err());
        drop(wrong);
        let lease = profile::lease_library(path).unwrap();
        assert!(integrity::blocked(path, &current).unwrap());
        assert_eq!(integrity::estimate_repair_checked(path, &current, &candidate, &cancel, &lease).unwrap(),
            Some(RepairEstimate::default()));
        assert!(!integrity::blocked(path, &current).unwrap());

        integrity::mark(path, &current).unwrap();
        let player = executable_path(path, &current).unwrap();
        let len = fs::metadata(&player).unwrap().len();
        fs::write(&player, vec![b'x'; len as usize]).unwrap(); // Same-length damage cannot clear the record.
        assert!(integrity::estimate_repair_checked(path, &current, &candidate, &cancel, &lease)
            .unwrap().unwrap().files > 0);
        assert!(integrity::blocked(path, &current).unwrap());
        cancel.store(true, Ordering::Relaxed);
        assert!(integrity::estimate_repair_checked(path, &current, &candidate, &cancel, &lease).is_err());
        assert!(integrity::blocked(path, &current).unwrap());
    }

    #[test]
    fn selective_repair_keeps_active_and_untouched_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let client = Client::builder().timeout(Duration::from_secs(3)).build().unwrap();
        let cancel = AtomicBool::new(false);
        let zip = build_zip();
        let (previous_candidate, older) = serve_zip(zip.clone(), 7, "v1");
        let previous = install(path, &client, &previous_candidate, &cancel, 0, |_, _|{}).unwrap();
        older.join().unwrap();
        let (current_candidate, newer) = serve_zip(zip.clone(), 8, "v2");
        let current = install(path, &client, &current_candidate, &cancel, 0, |_, _|{}).unwrap();
        newer.join().unwrap();
        assert_eq!(repair_estimate(path, &current, &current_candidate, &cancel), Some(RepairEstimate::default()));
        let exe = executable_path(path, &current).unwrap();
        let payload = exe.parent().unwrap();
        let changed = payload.join("UnityPlayer.dll");
        fs::write(&changed, b"LOCAL").unwrap();
        let managers = payload.join("CostaLivre2_Data/globalgamemanagers");
        fs::remove_file(&managers).unwrap();
        fs::remove_dir(managers.parent().unwrap()).unwrap();
        let healthy_when = fs::metadata(&exe).unwrap().modified().unwrap();
        fs::write(payload.join("local-details.txt"), b"keep").unwrap();
        assert_eq!(repair_estimate(path, &current, &current_candidate, &cancel),
            Some(RepairEstimate { files: 2, bytes: 2 * b"synthetic local fixture".len() as u64 }));
        let prep = || {
            prepare_from_source(path, &current_candidate, &cancel, |_, _| {}, |file, _| {
                fs::write(file, &zip)?;
                Ok(())
            }).unwrap().for_repair()
        };
        let launcher = lock(path).unwrap();
        let profile = lease_profile(path).unwrap();
        assert!(prep().activate_with_commit_and_retention(path, &cancel, || false, &launcher, &profile).is_err());
        assert_eq!(fs::read(&changed).unwrap(), b"LOCAL");
        let repaired = prep().activate_with_commit_and_retention(path, &cancel, || true, &launcher, &profile).unwrap();
        assert_eq!(repaired.directory, current.directory);
        assert_eq!(selected(path).unwrap().directory, current.directory);
        assert_eq!(super::previous(path).unwrap().directory, previous.directory);
        assert_eq!(fs::metadata(&exe).unwrap().modified().unwrap(), healthy_when);
        assert_eq!(fs::read(payload.join("local-details.txt")).unwrap(), b"keep");
        assert_eq!(fs::read(&changed).unwrap(), b"synthetic local fixture");
        verify_installed_full(path, &current).unwrap();
    }

    #[test]
    fn install_space_shows_package_plus_staging_and_checks_minimum() {
        let space = InstallSpace { download: 14, cached: 0, expanded: Some(24), available: Some(INSTALL_RESERVE + 29) };
        assert!(space.can_confirm()); // estimate alone may be biased by unverified ZIP metadata
        assert_eq!(space.required(), INSTALL_RESERVE + 52);
        assert!(!InstallSpace { available: Some(INSTALL_RESERVE + 28), ..space }.can_confirm());
        assert!(InstallSpace { available: None, ..space }.can_confirm());
        assert_eq!(InstallSpace { expanded: None, ..space }.required(), INSTALL_RESERVE + 28);
        assert_eq!(InstallSpace { cached: 10, ..space }.required(), INSTALL_RESERVE + 42);
        assert!(InstallSpace { cached: 14, available: Some(INSTALL_RESERVE + 15), ..space }.can_confirm());
    }

    #[test]
    fn zip_preflight_refuses_untrusted_counts_and_offsets() {
        let bytes = build_zip();
        let mut oversized = bytes.clone();
        let size = bytes.len();
        oversized[size - 12..size - 10].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(bounded_zip_expanded_size(&mut std::io::Cursor::new(oversized), size as u64).is_err());
        let mut outside = bytes;
        outside[size - 6..size - 2].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(bounded_zip_expanded_size(&mut std::io::Cursor::new(outside), size as u64).is_err());
    }

    #[test]
    fn range_probe_checks_range_and_counts_zip_directory_without_installing() {
        use std::net::TcpListener;
        let zip = build_zip();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/game.zip", listener.local_addr().unwrap()).parse().unwrap();
        let size = zip.len();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0;2048];
            let read = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..read]).to_ascii_lowercase();
            assert!(request.contains(&format!("range: bytes=0-{}", size - 1)));
            write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{}/{size}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n", size - 1).unwrap();
            stream.write_all(&zip).unwrap();
        });
        let candidate = Candidate { tag:"test".into(), archive: Archive::WindowsZip, asset_id:1,
            size:size as u64, sha256:"00".repeat(32), url, published:String::new() };
        assert_eq!(probe_zip_size(&candidate).unwrap(), 3 * b"synthetic local fixture".len() as u64);
        server.join().unwrap();
    }

    #[test]
    fn repaired_duplicate_is_not_a_rollback_and_damage_remains_visible() {
        let root = tempfile::tempdir().unwrap();
        let client = Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        for (tag, id) in [("v1", 8), ("v2", 9), ("v2", 9), ("v2", 10)] {
            let (candidate, server) = serve_zip(build_zip(), id, tag);
            install(
                root.path(),
                &client,
                &candidate,
                &AtomicBool::new(false),
                0,
                |_, _| {},
            )
            .unwrap();
            server.join().unwrap();
        }
        let p = root.path();
        let active = selected(p).unwrap();
        assert_eq!(previous(p).unwrap().asset_id, 8);
        fs::remove_file(executable_path(p, &active).unwrap()).unwrap();
        assert_eq!(selected(p).unwrap().directory, active.directory);
        assert!(!complete(p, &active));
        assert_eq!(previous(p).unwrap().asset_id, 8);
    }

    #[test]
    fn extraction_observes_cancel_between_chunks() {
        struct CancelOnWrite<'a>(&'a AtomicBool);
        impl Write for CancelOnWrite<'_> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.store(true, Ordering::Relaxed);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let flag = AtomicBool::new(false);
        let source = vec![1; 300_000];
        assert!(
            copy_cancel(
                &source[..],
                CancelOnWrite(&flag),
                &flag,
                &mut vec![0; 128 * 1024]
            )
            .is_err()
        );
    }
    #[test]
    fn waiting_for_download_can_be_cancelled_without_waiting_for_network() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let start = std::time::Instant::now();
        let result = runtime.block_on(until_cancel(
            std::future::pending::<()>(),
            &AtomicBool::new(true),
        ));
        assert!(result.is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn limited_download_respects_byte_budget_and_verifies_package() {
        let root = tempfile::tempdir().unwrap();
        let (candidate, server) = serve_zip(build_zip(), 22, "limited");
        let client = Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let started = Instant::now();
        let installed = install(
            root.path(),
            &client,
            &candidate,
            &AtomicBool::new(false),
            1,
            |_, _| {},
        )
        .unwrap();
        server.join().unwrap();
        assert!(started.elapsed() >= Duration::from_secs_f64(candidate.size as f64 / 1024.0));
        assert_eq!(installed.tag, "limited");
    }

    #[test]
    fn staged_update_preserves_current_install_until_activation() {
        let root = tempfile::tempdir().unwrap();
        let client = Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let cancel = AtomicBool::new(false);
        let (first, server) = serve_zip(build_zip(), 101, "current");
        let current = install(root.path(), &client, &first, &cancel, 0, |_, _| {}).unwrap();
        server.join().unwrap();

        let (next, server) = serve_zip(build_zip(), 102, "next");
        let profile = lease_profile(root.path()).unwrap();
        let update = prepare(root.path(), &client, &next, &cancel, 0, |_, _| {}).unwrap();
        let staging = update.stage.path().to_owned();
        server.join().unwrap();
        assert_eq!(installed(root.path()).unwrap().tag, "current");
        assert!(complete(root.path(), &current));
        assert!(staging.is_dir());
        assert!(lease_profile(root.path()).is_err());
        drop(profile);
        let profile = lease_profile(root.path()).unwrap();
        let installed_update = update.activate(root.path(), &cancel).unwrap();
        drop(profile);
        assert!(!staging.exists());
        assert_eq!(installed_update.tag, "next");
        assert_eq!(previous(root.path()).unwrap().tag, "current");

        let (discard, server) = serve_zip(build_zip(), 103, "discard");
        let update = prepare(root.path(), &client, &discard, &cancel, 0, |_, _| {}).unwrap();
        let staging = update.stage.path().to_owned();
        server.join().unwrap();
        let profile = lease_profile(root.path()).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(update.activate(root.path(), &cancel).is_err());
        drop(profile);
        assert!(!staging.exists());
        assert_eq!(installed(root.path()).unwrap().tag, "next");
    }

    #[test]
    fn rate_wait_can_be_cancelled_before_a_long_budget_expires() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                cancel.store(true, Ordering::Relaxed);
            });
            let mut pace = DownloadPacer::new(1);
            runtime.block_on(pace.pace(1024 * 60, &cancel))
        });
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn uninstall_preserves_saves_and_refuses_untracked_files_and_open_game() {
        let _serial = crate::game_process::profile::test_serial();
        let root = tempfile::tempdir().unwrap();
        let (candidate, server) = serve_zip(build_zip(), 185, "safe-remove");
        let client = Client::builder().timeout(Duration::from_secs(3)).build().unwrap();
        let lock = lock(root.path()).unwrap();
        let active = install(root.path(), &client, &candidate, &AtomicBool::new(false), 0, |_, _| {}).unwrap();
        server.join().unwrap();

        let profile = lease_profile(root.path()).unwrap();
        assert!(uninstall_registered(root.path(), &active, &lock).is_err());
        drop(profile);
        let payload = root.path().join("versions").join(&active.directory);
        let extra = payload.join("Minha-config-personalizada.txt");
        fs::write(&extra, "não apagar").unwrap();
        assert!(uninstall_registered(root.path(), &active, &lock).is_err());
        assert_eq!(fs::read(&extra).unwrap(), "não apagar".as_bytes());
        assert!(selected(root.path()).is_some());
        fs::remove_file(extra).unwrap();

        for folder in ["save-backups", "wine-prefix", "proton-prefix", "versions/arquivos-de-outro-jogo"] {
            let path = root.path().join(folder);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("dados"), b"guardar").unwrap();
        }
        #[cfg(target_os = "linux")]
        {
            assert!(uninstall_registered(root.path(), &active, &lock).is_err());
            assert!(selected(root.path()).is_some());
            for runner in ["wine", "proton"] {
                fs::rename(root.path().join(format!("{runner}-prefix")),
                    root.path().join(format!("{runner}-prefix-preservado"))).unwrap();
            }
        }
        assert!(uninstall_registered(root.path(), &active, &lock).unwrap().is_none());
        #[cfg(target_os = "linux")]
        for runner in ["wine", "proton"] {
            fs::rename(root.path().join(format!("{runner}-prefix-preservado")),
                root.path().join(format!("{runner}-prefix"))).unwrap();
        }
        assert!(selected(root.path()).is_none());
        assert!(!payload.exists());
        for folder in ["save-backups", "wine-prefix", "proton-prefix", "versions/arquivos-de-outro-jogo"] {
            assert_eq!(fs::read(root.path().join(folder).join("dados")).unwrap(), b"guardar");
        }
    }

    #[test]
    fn reopen_recovers_each_interruption_point_of_uninstall() {
        for (moved, committed) in [(0, false), (1, false), (2, false), (2, true)] {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            let launcher = lock(root).unwrap();
            let cancel = AtomicBool::new(false);
            let old = prepared_fixture(root, 185).activate(root, &cancel).unwrap();
            let current = prepared_fixture(root, 186).activate(root, &cancel).unwrap();
            let names = [old.directory, current.directory.clone()];
            let stage = root.join(".cl2-remocao-fixture");
            fs::create_dir(&stage).unwrap();
            write_uninstall_journal(&stage, &names).unwrap();
            fs::write(root.join("save-do-usuario"), "guardar").unwrap();
            for name in &names[..moved] {
                fs::rename(root.join("versions").join(name), stage.join(name)).unwrap();
            }
            if committed {
                fs::rename(root.join("active"), stage.join("active")).unwrap();
                // Simulate having already removed one of the staged versions.
                fs::remove_dir_all(stage.join(&names[0])).unwrap();
            }
            drop(launcher);
            let _reopened = lock(root).unwrap();
            assert_eq!(selected(root).map(|v| v.directory), (!committed).then_some(current.directory));
            assert!(names.iter().all(|name| root.join("versions").join(name).exists() != committed));
            assert_eq!(fs::read_to_string(root.join("save-do-usuario")).unwrap(), "guardar");
            assert!(!stage.exists());
        }
    }

    #[test]
    fn empty_core_file_is_not_a_healthy_installation() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("CostaLivre2.exe");
        fs::create_dir(root.path().join("CostaLivre2_Data")).unwrap();
        fs::write(
            root.path().join("CostaLivre2_Data/globalgamemanagers"),
            b"save",
        )
        .unwrap();
        fs::write(&exe, b"player").unwrap();
        let dll = root.path().join("UnityPlayer.dll");
        fs::write(&dll, b"runtime").unwrap();
        assert!(valid_unity_player(&exe));
        fs::write(&dll, b"").unwrap();
        assert!(!valid_unity_player(&exe));
    }

    #[test]
    fn profile_probe_distinguishes_absence_and_real_io_error() {
        let root = tempfile::tempdir().unwrap();
        assert!(!probe_game_profile(root.path()).unwrap());
        fs::create_dir(root.path().join("game.lock")).unwrap();
        assert!(probe_game_profile(root.path()).is_err());
    }

    #[test]
    fn desktop_profile_lock_is_visible_and_clears_on_close() {
        let folder = tempfile::tempdir().unwrap();
        let first = lease_profile(folder.path()).unwrap();
        assert!(game_in_use(folder.path()));
        assert!(lease_profile(folder.path()).is_err());
        drop(first);
        assert!(!game_in_use(folder.path()));
        assert!(lease_profile(folder.path()).is_ok());
    }
}
