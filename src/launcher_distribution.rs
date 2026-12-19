//! Distribution of this application, not the game or its saves.
use anyhow::{Context, Result, bail, ensure};
use costa_livre_launcher::release;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::NamedTempFile;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const API: &str = "https://api.github.com/repos/mibel10/CostaLivre2-Launcher/releases";
const RELEASES: &str = "https://github.com/mibel10/CostaLivre2-Launcher/releases";
// Intentionally separate from the game's release key.
const UPDATE_KEY: Option<&str> = option_env!("CL2_LAUNCHER_UPDATE_PUBLIC_KEY");
const MANIFEST_CONTEXT: &str = "costalivre2-launcher-update-v1";
const MAX_PACKAGE: u64 = 128 * 1024 * 1024;
#[cfg(windows)]
const PACKAGE: &str = "CostaLivre2-Launcher-Setup-x64.exe";
#[cfg(not(windows))]
const PACKAGE: &str = "CostaLivre2-Launcher-Linux-x64";
#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Update {
    pub version: String,
    url: String,
    size: u64,
    sha256: String,
    tag: String,
    has_signed_sidecars: bool,
}

impl Update {
    pub fn can_prepare_in_app(&self) -> bool { self.has_signed_sidecars }

    pub fn release_url(&self) -> String { format!("{RELEASES}/tag/{}", self.tag) }
}

pub struct Prepared {
    pub version: String,
    package: NamedTempFile,
    proof: Update,
}

fn version(s: &str) -> Result<[u32; 3]> {
    let mut parts = s.split('.');
    let mut parsed = [0; 3];
    for i in &mut parsed {
        let p = parts.next().context("versão incompleta")?;
        ensure!(
            !p.is_empty()
                && p.len() <= 9
                && (p.len() == 1 || !p.starts_with('0'))
                && p.bytes().all(|x| x.is_ascii_digit()),
            "versão inválida"
        );
        *i = p.parse()?;
    }
    ensure!(parts.next().is_none(), "versão inválida");
    Ok(parsed)
}

fn choose_update(
    releases: Vec<GithubRelease>,
    installed: &str,
    filename: &str,
) -> Result<Option<Update>> {
    let installed = version(installed)?;
    let mut chosen: Option<([u32; 3], Update)> = None;
    let mut rejected = None;
    for release in releases {
        if release.draft || release.prerelease {
            continue;
        }
        let number = release.tag_name.strip_prefix('v').unwrap_or(&release.tag_name);
        let Ok(key) = version(number) else { continue };
        if key <= installed || chosen.as_ref().is_some_and(|(best, _)| key < *best) {
            continue;
        }
        let has_asset = |name: &str| release.assets.iter()
            .any(|asset| asset.name == name && asset.state == "uploaded" && asset.size > 0);
        let signed = [".manifest.json", ".manifest.sig"].iter()
            .all(|suffix| has_asset(&format!("{filename}{suffix}")));
        // A Linux tarball is an official manual installation route, not a binary
        // the in-place updater can execute. Prefer the exact native asset.
        let selected = if filename == "CostaLivre2-Launcher-Linux-x64" && !has_asset(filename) {
            "CostaLivre2-Launcher-Linux-x64.tar.gz"
        } else { filename };
        let mut assets = release.assets.into_iter()
            .filter(|asset| asset.name == selected && asset.state == "uploaded");
        let Some(asset) = assets.next() else { continue };
        if assets.next().is_some() {
            rejected = Some("duas opções para a mesma versão do launcher");
            continue;
        }
        let Some(sha256) = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")) else {
            rejected = Some("GitHub ainda não publicou o SHA-256 deste arquivo");
            continue;
        };
        if !(4096..=MAX_PACKAGE).contains(&asset.size) || sha256.len() != 64 || hex::decode(sha256).is_err() {
            rejected = Some("tamanho ou SHA-256 inválido para a atualização");
            continue;
        }
        ensure!(chosen.as_ref().is_none_or(|(best, _)| key != *best), "duas opções para a mesma versão do launcher");
        chosen = Some((key, Update {
            version: number.to_owned(), url: format!("{RELEASES}/download/{}/{selected}", release.tag_name),
            size: asset.size, sha256: sha256.to_owned(), tag: release.tag_name,
            has_signed_sidecars: signed && selected == filename,
        }));
    }
    match chosen {
        Some((_, update)) => Ok(Some(update)),
        None if rejected.is_some() => Err(anyhow::anyhow!("{}", rejected.unwrap())),
        None => Ok(None),
    }
}

fn bounded(r: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    r.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "resposta maior que o limite");
    Ok(data)
}

fn verify_copy(mut from: impl Read, mut to: impl Write, manifest: &Update) -> Result<()> {
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(total <= manifest.size, "pacote maior que o declarado");
        hash.update(&buf[..n]);
        to.write_all(&buf[..n])?;
    }
    ensure!(total == manifest.size, "download incompleto: confira a conexão e tente novamente");
    ensure!(
        hex::encode(hash.finalize()).eq_ignore_ascii_case(&manifest.sha256),
        "o pacote baixado não corresponde ao SHA-256 publicado pelo GitHub"
    );
    Ok(())
}

fn find_update(net: &reqwest::blocking::Client) -> Result<Option<Update>> {
    let mut releases = Vec::new();
    let mut full = false;
    for page in 1..=5 {
        let response = net
            .get(format!("{API}?per_page=100&page={page}"))
            .header("Accept", "application/vnd.github+json")
            .send()?
            .error_for_status()?;
        let raw = bounded(response, 5 * 1024 * 1024)?;
        let batch: Vec<GithubRelease> = serde_json::from_slice(&raw)?;
        full = batch.len() == 100;
        releases.extend(batch);
        if !full { break; }
    }
    let selected = choose_update(releases, VERSION, PACKAGE)?;
    ensure!(selected.is_some() || !full, "catálogo grande demais para afirmar que não há atualização");
    Ok(selected)
}

pub fn check_offer() -> Result<Option<Update>> {
    find_update(&release::client()?)
}

pub fn check_version() -> Result<Option<String>> {
    Ok(check_offer()?.map(|update| update.version))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedManifest {
    schema: String,
    release: String,
    filename: String,
    target: String,
    bytes: u64,
    sha256: String,
}

fn verify_signed_manifest(raw: &[u8], signature: &str, key: &str, update: &Update, filename: &str, target: &str) -> Result<()> {
    ensure!(raw.len() <= 16 * 1024 && signature.trim().len() == 128 && key.len() == 64,
        "assinatura ou manifesto do launcher inválido");
    let public: [u8; 32] = hex::decode(key)?.try_into()
        .map_err(|_| anyhow::anyhow!("chave pública do launcher inválida"))?;
    let signature = Signature::from_slice(&hex::decode(signature.trim())?)?;
    VerifyingKey::from_bytes(&public)?.verify_strict(raw, &signature)
        .context("assinatura Ed25519 do launcher inválida")?;
    let manifest: SignedManifest = serde_json::from_slice(raw)?;
    ensure!(
        manifest.schema == MANIFEST_CONTEXT && manifest.release == update.tag
            && manifest.filename == filename && manifest.target == target
            && manifest.bytes == update.size && manifest.sha256.eq_ignore_ascii_case(&update.sha256),
        "manifesto assinado não corresponde à oferta do launcher"
    );
    Ok(())
}

fn configured_update_key() -> Option<&'static str> {
    UPDATE_KEY.filter(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn check_signature(net: &reqwest::blocking::Client, update: &Update) -> Result<()> {
    let key = configured_update_key().context("Esta compilação não possui a chave pública do launcher. Baixe pelo site oficial.")?;
    let endpoint = format!("{RELEASES}/download/{}/{PACKAGE}", update.tag);
    let manifest = bounded(net.get(format!("{endpoint}.manifest.json")).send()?.error_for_status()?, 16 * 1024)
        .context("não foi possível obter o manifesto assinado do launcher")?;
    let signature = bounded(net.get(format!("{endpoint}.manifest.sig")).send()?.error_for_status()?, 256)
        .context("não foi possível obter a assinatura do launcher")?;
    let target = if cfg!(windows) { "windows-x86_64" } else { "linux-x86_64" };
    verify_signed_manifest(&manifest, std::str::from_utf8(&signature)?, key, update, PACKAGE, target)
}

fn require_update_space(free: u64, package: u64, rollback: u64) -> Result<()> {
    ensure!(free > package.saturating_add(rollback),
        "espaço insuficiente para preparar o launcher e sua recuperação; libere espaço e tente novamente");
    Ok(())
}

pub fn prepare(root: &Path, update: Update) -> Result<Prepared> {
    ensure!(
        updates_supported(),
        "instale o launcher pelo Setup ou use o executável nativo num diretório pessoal gravável"
    );
    ensure!(update.can_prepare_in_app(), "não há pacote de autoatualização assinado; abra a release oficial");
    let net = release::client()?;
    require_update_space(fs2::available_space(root)?, update.size, 0)?;
    check_signature(&net, &update)?;
    // Install the exact asset the user saw. If the release changes, size/hash
    // verification rejects it instead of silently picking another release.
    let response = net.get(&update.url).timeout(std::time::Duration::from_secs(15 * 60))
        .send()?.error_for_status()?;
    let mut file = NamedTempFile::new_in(root)?;
    verify_copy(response, file.as_file_mut(), &update)?;
    file.as_file().sync_all()?;
    Ok(Prepared {
        version: update.version.clone(),
        package: file,
        proof: update,
    })
}

#[cfg(windows)]
fn registered_install() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW},
        core::w,
    };
    let mut value = vec![0u16; 32_768];
    let mut bytes = (value.len() * 2) as u32;
    // RegGetValueW fills at most bytes, and RRF_RT_REG_SZ rejects non-string values.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\CostaLivre2\\Launcher"),
            w!("InstallDir"),
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status.0 != 0 {
        return None;
    }
    let n = value.iter().position(|c| *c == 0)?;
    PathBuf::from(std::ffi::OsString::from_wide(&value[..n]))
        .canonicalize()
        .ok()
}

pub fn updates_supported() -> bool {
    if configured_update_key().is_none() { return false; }
    #[cfg(windows)]
    {
        registered_install().is_some_and(|dir| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().and_then(|d| d.canonicalize().ok()))
                == Some(dir)
        })
    }
    #[cfg(target_os = "linux")]
    {
        native_executable().is_ok()
    }
}

#[cfg(windows)]
const SETUP_PREFIX: &str = "CostaLivre2-Launcher-Setup-";

#[cfg(windows)]
fn setup_cache() -> Result<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let folder = costa_livre_launcher::install::default_root().join("launcher-setup-cache");
    match fs::create_dir(&folder) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = fs::symlink_metadata(&folder)?;
    ensure!(meta.is_dir() && meta.file_attributes() & 0x400 == 0,
        "pasta temporária do instalador redirecionada");
    Ok(folder)
}

#[cfg(windows)]
pub fn clean_setup_cache(handoff: bool) {
    use std::{os::windows::fs::MetadataExt, time::Duration};
    std::thread::spawn(move || {
        let Ok(folder) = setup_cache() else { return };
        let Ok(entries) = fs::read_dir(folder) else { return };
        let paths: Vec<_> = entries.flatten().filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?.strip_prefix(SETUP_PREFIX)?.strip_suffix(".exe")?;
            if name.len() != 6 || !name.bytes().all(|c| c.is_ascii_alphanumeric()) { return None; }
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            if !meta.is_file() || meta.file_attributes() & 0x400 != 0 { return None; }
            let modified = meta.modified().ok()?;
            (handoff || modified.elapsed().is_ok_and(|age| age > Duration::from_secs(900)))
                .then_some((entry.path(), modified, meta.len()))
        }).collect();
        // During handoff Inno may still have its source mapped. Retry while
        // the new UI is open, without blocking the acknowledgement.
        if handoff && !paths.is_empty() { std::thread::sleep(Duration::from_secs(5)); }
        let mut remaining = paths;
        for _ in 0..(if handoff { 60 } else { 1 }) {
            remaining.retain(|(path, modified, len)| {
                let Ok(meta) = fs::symlink_metadata(path) else { return false };
                meta.is_file() && meta.file_attributes() & 0x400 == 0
                    && meta.modified().ok().as_ref() == Some(modified)
                    && meta.len() == *len && fs::remove_file(path).is_err()
            });
            if remaining.is_empty() { break; }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

pub fn apply(mut prepared: Prepared, root: &Path) -> Result<()> {
    prepared.package.as_file_mut().rewind()?;
    #[cfg(windows)]
    {
        ensure!(updates_supported(), "instalação Inno inválida");
        let _ = root;
        let folder = setup_cache()?;
        require_update_space(fs2::available_space(&folder)?, prepared.proof.size, 0)?;
        let mut checked = tempfile::Builder::new().prefix(SETUP_PREFIX)
            .rand_bytes(6).suffix(".part").tempfile_in(&folder)?;
        verify_copy(prepared.package.as_file_mut(), checked.as_file_mut(), &prepared.proof)?;
        checked.as_file_mut().sync_all()?;
        let exe = checked.path().with_extension("exe");
        checked.into_temp_path().persist_noclobber(&exe)?;
        if let Err(err) = Command::new(&exe)
            .args(["/SILENT", "/NORESTART", "/NOCLOSEAPPLICATIONS"])
            .arg(format!("/CL2PARENT={}", std::process::id()))
            .spawn() {
            let _ = fs::remove_file(&exe);
            return Err(err.into());
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = root;
        apply_native(prepared, native_executable()?)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_native(mut prepared: Prepared, live: PathBuf) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let parent = live.parent().context("pasta do launcher inválida")?;
    let _guard = UpdateLock::open(parent)?;
    let live_meta = fs::metadata(&live)?;
    let live_size = live_meta.len();
    require_update_space(fs2::available_space(parent)?, prepared.proof.size, live_size)?;
    // Reserve a private handoff directory before modifying the installed file.
    let handoff = tempfile::Builder::new().prefix("cl2-ready-")
        .permissions(fs::Permissions::from_mode(0o700)).tempdir()?;
    let ready = handoff.path().join("ui");
    let mut file = NamedTempFile::new_in(parent)?;
    verify_copy(prepared.package.as_file_mut(), file.as_file_mut(), &prepared.proof)?;
    validate_native_elf(file.path())?;
    let backup = parent.join(format!(
        ".{}.previous",
        live.file_name()
            .and_then(|n| n.to_str())
            .context("nome do launcher inválido")?
    ));
    file.as_file().set_permissions(live_meta.permissions())?;
    file.as_file().sync_all()?;
    // Start the verified candidate from staging. If either process or the
    // machine stops during the trial, the installed path still launches the
    // previous build. Publish only after the candidate reaches its UI.
    let candidate = file.into_temp_path();
    let mut child = Command::new(&candidate)
        .arg("--launcher-update-handoff")
        .env("CL2_LAUNCHER_READY", &ready)
        .env("CL2_LAUNCHER_TRIAL_LIVE", &live)
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove("ARGV0")
        .spawn()?;
    let result = (|| -> Result<File> {
        wait_for_ready(&mut child, &ready, &prepared.version, Duration::from_secs(20))?;
        let mut old = NamedTempFile::new_in(parent)?;
        let mut original = File::open(&live)?.take(live_size.saturating_add(1));
        ensure!(io::copy(&mut original, old.as_file_mut())? == live_size,
            "o launcher mudou durante a cópia; reinicie antes de atualizar");
        old.as_file().set_permissions(live_meta.permissions())?;
        old.as_file().sync_all()?;
        old.persist(&backup)?;
        let parent_fd = File::open(parent)?;
        parent_fd.sync_all()?;
        candidate.persist(&live)?;
        Ok(parent_fd)
    })();
    match result {
        Ok(parent) => parent.sync_all().context("a versão iniciou; não consegui confirmar a publicação no disco"),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}

// Both launch paths must observe the installed build reaching the Slint timer.
// The installer never supplies executable paths or command lines to this process.
#[cfg(windows)]
pub fn verify_installed_launcher(expected_version: &str) -> Result<()> {
    ensure!(VERSION == expected_version, "a versão instalada não corresponde ao pacote");
    let installed = registered_install().context("pasta de instalação não encontrada")?;
    let live = std::env::current_exe()?.canonicalize()?;
    ensure!(live == installed.join("CostaLivre2-Launcher.exe").canonicalize()?,
        "inicie a atualização pela instalação registrada");
    let folder = tempfile::Builder::new().prefix("cl2-ready-").tempdir()?;
    let ready = folder.path().join("ui");
    let mut child = Command::new(&live)
        .arg("--launcher-update-handoff")
        .env("CL2_LAUNCHER_READY", &ready)
        .spawn()?;
    let result = wait_for_ready(&mut child, &ready, VERSION, std::time::Duration::from_secs(25));
    if result.is_err() {
        // Only this child, never a process named by input to the launcher.
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn wait_for_ready(
    child: &mut std::process::Child,
    ready: &Path,
    version: &str,
    timeout: std::time::Duration,
) -> Result<()> {
    use std::time::{Duration, Instant};

    let start = Instant::now();
    let mut confirmed = None;
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("a nova versão fechou antes de concluir a abertura ({status})");
        }
        if confirmed.is_some_and(|at: Instant| at.elapsed() >= Duration::from_millis(350)) {
            return Ok(());
        }
        ensure!(start.elapsed() < timeout, "a nova versão não confirmou a abertura a tempo");
        if confirmed.is_none() {
            match File::open(ready) {
                Ok(file) => {
                    let mut proof = Vec::new();
                    if file.take(64).read_to_end(&mut proof).is_ok() && proof == version.as_bytes() {
                        confirmed = Some(Instant::now());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        std::thread::sleep(Duration::from_millis(35));
    }
}

pub fn native_trial_pending() -> bool {
    #[cfg(target_os = "linux")]
    if let Some(live) = std::env::var_os("CL2_LAUNCHER_TRIAL_LIVE") {
        return std::env::current_exe().ok().as_deref() != Some(Path::new(&live));
    }
    false
}

pub fn acknowledge_start() -> Result<()> {
    let Some(ready) = std::env::var_os("CL2_LAUNCHER_READY") else {
        // Backward compatible with versions that passed only the CLI flag.
        return Ok(());
    };
    acknowledge_file(PathBuf::from(ready))
}

fn acknowledge_file(ready: PathBuf) -> Result<()> {
    #[cfg(target_os = "linux")]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(windows)]
    use std::os::windows::fs::MetadataExt;

    let root = ready.parent().context("diretório de confirmação ausente")?;
    let temporary = std::env::temp_dir().canonicalize()?;
    ensure!(
        ready.is_absolute() && ready.file_name().is_some_and(|v| v == "ui")
            && root.file_name().and_then(|v| v.to_str()).is_some_and(|v| v.starts_with("cl2-ready-"))
            && root.parent().and_then(|v| v.canonicalize().ok()) == Some(temporary),
        "diretório de atualização inválido"
    );
    let metadata = fs::symlink_metadata(root)?;
    #[cfg(windows)]
    ensure!(metadata.is_dir() && metadata.file_attributes() & 0x400 == 0,
        "diretório de atualização redirecionado");
    #[cfg(target_os = "linux")]
    ensure!(metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
        "diretório de atualização não é privado");
    fs::OpenOptions::new().create_new(true).write(true).open(ready)?
        .write_all(VERSION.as_bytes()).context("confirmar abertura do launcher")
}

#[cfg(test)]
mod readiness_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn update_space_reserves_the_rollback_without_overflow() {
        assert!(require_update_space(50, 31, 19).is_err());
        assert!(require_update_space(51, 31, 19).is_ok());
        assert!(require_update_space(u64::MAX, u64::MAX, 1).is_err());
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn native_self_update_preserves_original_on_early_exit_and_rejects_bad_bytes_before_swap() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("launcher-test");
        let old = fs::read("/bin/false").unwrap();
        let next = fs::read("/bin/true").unwrap();
        assert_ne!(old, next);
        fs::write(&live, &old).unwrap();
        fs::set_permissions(&live, fs::Permissions::from_mode(0o700)).unwrap();
        let stage = |data: &[u8]| {
            let mut package = NamedTempFile::new_in(dir.path()).unwrap();
            package.write_all(data).unwrap();
            package.rewind().unwrap();
            let proof = Update {
                version: "3.0.0".into(), tag: "v3.0.0".into(), url: "unused".into(),
                size: next.len() as u64, sha256: hex::encode(Sha256::digest(&next)), has_signed_sidecars: true,
            };
            Prepared { version: proof.version.clone(), package, proof }
        };
        let mut bad = next.clone();
        bad[0] ^= 1;
        for (bytes, reason) in [(&next[..20], "incompleto"), (bad.as_slice(), "SHA-256")] {
            let error = apply_native(stage(bytes), live.clone()).unwrap_err();
            assert!(error.to_string().contains(reason));
            assert_eq!(fs::read(&live).unwrap(), old);
            assert!(!dir.path().join(".launcher-test.previous").exists());
        }
        // /bin/true starts then exits successfully without ever acknowledging a UI.
        let error = apply_native(stage(&next), live.clone()).unwrap_err();
        assert!(format!("{error:#}").contains("fechou antes"));
        assert_eq!(fs::read(&live).unwrap(), old);
        assert_eq!(fs::metadata(&live).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(!dir.path().join(".launcher-test.previous").exists());
    }

    #[test]
    fn rejects_process_that_exits_after_successful_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "no_matching_test_for_readiness"]).spawn().unwrap();
        let error = wait_for_ready(&mut child, &ready, VERSION, Duration::from_secs(2)).unwrap_err();
        assert!(error.to_string().contains("fechou antes"));
    }

    #[test]
    fn acknowledgement_is_private_and_cannot_overwrite() {
        let mut builder = tempfile::Builder::new();
        builder.prefix("cl2-ready-");
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir().unwrap();
        let ready = dir.path().join("ui");
        acknowledge_file(ready.clone()).unwrap();
        assert_eq!(fs::read(&ready).unwrap(), VERSION.as_bytes());
        assert!(acknowledge_file(ready).is_err());
        assert!(acknowledge_file(dir.path().join("different")).is_err());
    }

    #[test]
    fn helper_stays_open_only_for_the_readiness_test() {
        if std::env::var_os("CL2_TEST_HANDOFF_WAIT").is_some() {
            std::thread::sleep(Duration::from_secs(5));
        }
    }

    #[test]
    fn only_matching_readiness_confirmation_allows_the_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "launcher_distribution::readiness_tests::helper_stays_open_only_for_the_readiness_test"])
            .env("CL2_TEST_HANDOFF_WAIT", "1").spawn().unwrap();
        fs::write(&ready, b"0.0.0").unwrap();
        let stale = wait_for_ready(&mut child, &ready, VERSION, Duration::from_millis(150));
        fs::write(&ready, VERSION.as_bytes()).unwrap();
        let confirmed = wait_for_ready(&mut child, &ready, VERSION, Duration::from_secs(2));
        let _ = child.kill();
        let _ = child.wait();
        assert!(stale.unwrap_err().to_string().contains("a tempo"));
        assert!(confirmed.is_ok());
    }
}

#[cfg(target_os = "linux")]
fn validate_native_elf(path: &Path) -> Result<()> {
    let mut header = [0u8; 64];
    File::open(path)?.read_exact(&mut header)?;
    let object_type = u16::from_le_bytes([header[16], header[17]]);
    ensure!(
        &header[..4] == b"\x7fELF" && header[4..7] == [2, 1, 1] &&
            &header[8..11] != b"AI\x02" && matches!(object_type, 2 | 3) &&
            u16::from_le_bytes([header[18], header[19]]) == 62,
        "o pacote não é um executável Linux ELF x86-64 nativo"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn native_executable() -> Result<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    unsafe extern "C" { fn geteuid() -> u32; }
    ensure!(std::env::var_os("APPIMAGE").is_none(), "extraia primeiro o pacote Linux nativo");
    let path = std::env::current_exe()?;
    let parent = path.parent().context("pasta do launcher inválida")?;
    let owner = unsafe { geteuid() };
    let dir = fs::symlink_metadata(parent)?;
    let exe = fs::symlink_metadata(&path)?;
    ensure!(owner != 0 && dir.is_dir() && dir.uid() == owner && dir.mode() & 0o022 == 0
        && dir.mode() & 0o300 == 0o300 && exe.is_file() && exe.uid() == owner && exe.mode() & 0o6022 == 0,
        "o executável precisa estar numa pasta pessoal não gravável por outros usuários");
    validate_native_elf(&path)?;
    Ok(path)
}

#[cfg(target_os = "linux")]
struct UpdateLock(File);

#[cfg(target_os = "linux")]
impl UpdateLock {
    fn open(parent: &Path) -> Result<Self> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        // Linux O_NOFOLLOW | O_NONBLOCK: reject links and avoid blocking on non-regular files.
        let file = fs::OpenOptions::new().read(true).write(true).create(true)
            .truncate(false).mode(0o600).custom_flags(0o400000 | 0o4000)
            .open(parent.join(".costa-launcher-update.lock"))?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file() && metadata.nlink() == 1 && metadata.mode() & 0o077 == 0,
            "arquivo de trava inseguro");
        fs2::FileExt::try_lock_exclusive(&file).context("outra atualização do launcher está em andamento")?;
        Ok(Self(file))
    }
}

#[cfg(target_os = "linux")]
impl Drop for UpdateLock {
    fn drop(&mut self) { let _ = fs2::FileExt::unlock(&self.0); }
}

#[cfg(target_os = "linux")]
fn validate_image(path: &Path) -> Result<()> {
    let mut header = [0u8; 11];
    File::open(path)?.read_exact(&mut header)?;
    ensure!(
        &header[..4] == b"\x7fELF" && &header[8..11] == b"AI\x02",
        "não é um AppImage válido"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn seal_executable(f: &File) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    f.set_permissions(fs::Permissions::from_mode(0o755))?;
    f.sync_all()?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn app_image() -> Result<PathBuf> {
    let p = PathBuf::from(std::env::var_os("APPIMAGE").context("abra o arquivo AppImage")?);
    ensure!(
        p.is_absolute() && !fs::symlink_metadata(&p)?.file_type().is_symlink(),
        "caminho do AppImage inválido"
    );
    validate_image(&p)?;
    Ok(p)
}

#[cfg(target_os = "linux")]
fn desktop_paths(legacy: bool) -> Result<(PathBuf, PathBuf)> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME ausente")?);
    ensure!(home.is_absolute(), "HOME deve ser absoluto");
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    Ok((
        home.join(".local/opt/costa-livre-2-launcher").join(if legacy {
            "CostaLivre2-Launcher.AppImage"
        } else { "CostaLivre2-Launcher" }),
        data,
    ))
}

#[cfg(target_os = "linux")]
fn desktop_source() -> Result<(PathBuf, bool)> {
    if std::env::var_os("APPIMAGE").is_some() {
        return Ok((app_image()?, true));
    }
    Ok((native_executable()?, false))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopAction { Install, Remove }

impl DesktopAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "Instalar neste PC",
            Self::Remove => "Remover launcher do menu",
        }
    }
}

pub fn desktop_mode() -> Option<DesktopAction> {
    #[cfg(target_os = "linux")]
    if let Ok((current, legacy)) = desktop_source()
        && let Ok((target, _)) = desktop_paths(legacy) {
        return Some(if current == target { DesktopAction::Remove } else { DesktopAction::Install });
    }
    None
}

#[cfg(target_os = "linux")]
fn put(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().context("destino inválido")?;
    fs::create_dir_all(parent)?;
    let mut f = NamedTempFile::new_in(parent)?;
    f.write_all(data)?;
    f.as_file().sync_all()?;
    f.persist(path)?;
    Ok(())
}

pub fn apply_desktop(action: DesktopAction) -> Result<&'static str> {
    #[cfg(target_os = "linux")]
    {
        let (source, legacy) = desktop_source()?;
        let (target, data) = desktop_paths(legacy)?;
        let (other_installation, _) = desktop_paths(!legacy)?;
        update_menu(action, source, legacy, target, data, other_installation)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = action;
        bail!("use o instalador Windows")
    }
}

#[cfg(target_os = "linux")]
fn update_menu(
    action: DesktopAction, source: PathBuf, legacy: bool, target: PathBuf,
    data: PathBuf, other_installation: PathBuf,
) -> Result<&'static str> {
    // A delayed install must never become an uninstall (or vice versa).
    ensure!((source == target) == (action == DesktopAction::Remove),
        "a instalação mudou; reabra o launcher para conferir");
    let parent = target.parent().context("pasta do launcher inválida")?;
    fs::create_dir_all(parent)?;
    let _guard = UpdateLock::open(parent)?;
    let menu = data.join("applications/costalivre2-launcher.desktop");
    let icon = data.join("icons/hicolor/256x256/apps/costalivre2-launcher.png");
    if source == target {
        for path in [
            &menu,
            &icon,
            &target,
            &target.with_file_name(if legacy {
                ".CostaLivre2-Launcher.AppImage.previous"
            } else { ".CostaLivre2-Launcher.previous" }),
        ] {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        return Ok("Launcher removido. O jogo e os saves foram preservados.");
    }
    match fs::symlink_metadata(&other_installation) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Ok(_) => bail!("remova primeiro a edição anterior pelo próprio launcher para preservar os atalhos"),
        Err(e) => return Err(e.into()),
    }
    let mut f = NamedTempFile::new_in(parent)?;
    io::copy(&mut File::open(source)?, f.as_file_mut())?;
    seal_executable(f.as_file())?;
    f.persist_noclobber(&target)
        .context("já existe um launcher instalado; abra-o pelo menu")?;
    let written = (|| -> Result<()> {
        put(&icon, include_bytes!("../assets/costa-livre-2.png"))?;
        let dest = target.to_str().context("caminho não é UTF-8")?;
        ensure!(!dest.chars().any(char::is_control), "caminho inválido");
        let mut exec = String::new();
        for ch in dest.chars() {
            match ch {
                '\\' => exec.push_str(r"\\\\"),
                '"' | '$' | '`' => {
                    exec.push_str(r"\\");
                    exec.push(ch);
                }
                '%' => exec.push_str("%%"),
                _ => exec.push(ch),
            }
        }
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=Costa Livre 2 Launcher\nIcon=costalivre2-launcher\nCategories=Game;\nTerminal=false\nExec=\"{exec}\" %u\nMimeType=x-scheme-handler/costalivre2;\n"
        );
        put(&menu, desktop.as_bytes())?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&target);
        return Err(e);
    }
    Ok("Instalado no menu. Na próxima vez, abra pelo atalho Costa Livre 2 Launcher.")
}

/// A user-requested desktop shortcut to the launcher, not to a versioned game executable.
pub fn create_desktop_shortcut() -> Result<()> {
    #[cfg(windows)]
    {
        use std::{ffi::OsString, os::windows::ffi::{OsStrExt, OsStringExt}};
        use windows::{
            core::{Interface, PCWSTR, w},
            Win32::{System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, CoCreateInstance,
                CLSCTX_INPROC_SERVER, CoTaskMemFree, IPersistFile},
                UI::Shell::{FOLDERID_Desktop, IShellLinkW, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath, ShellLink}},
        };
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?; }
        struct Com;
        impl Drop for Com { fn drop(&mut self) { unsafe { CoUninitialize(); } } }
        let _com = Com;
        let home = unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None)? };
        let path = PathBuf::from(unsafe { OsString::from_wide(home.as_wide()) });
        unsafe { CoTaskMemFree(Some(home.0.cast())); }
        let target = path.join("Costa Livre 2 Launcher.lnk");
        match fs::symlink_metadata(&target) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e.into()),
        }
        let exe = std::env::current_exe()?;
        let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(std::iter::once(0)).collect() };
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(PCWSTR(wide(&exe).as_ptr()))?;
            link.SetIconLocation(PCWSTR(wide(&exe).as_ptr()), 0)?;
            link.SetDescription(w!("Costa Livre 2 Launcher"))?;
            link.cast::<IPersistFile>()?.Save(PCWSTR(wide(&target).as_ptr()), true)?;
        }
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME ausente")?);
        let desktop = std::process::Command::new("xdg-user-dir").arg("DESKTOP").output().ok()
            .filter(|r| r.status.success())
            .and_then(|r| String::from_utf8(r.stdout).ok()).map(|r| PathBuf::from(r.trim()))
            .filter(|p| p.is_absolute()).unwrap_or_else(|| home.join("Desktop"));
        ensure!(desktop.is_absolute() && desktop != home && desktop.is_dir(), "área de trabalho indisponível");
        let exe = if std::env::var_os("APPIMAGE").is_some() { app_image()? } else { std::env::current_exe()? };
        let (_, data) = desktop_paths(false)?;
        let icon = data.join("icons/hicolor/256x256/apps/costalivre2-launcher.png");
        put(&icon, include_bytes!("../assets/costa-livre-2.png"))?;
        let target = desktop.join("Costa Livre 2 Launcher.desktop");
        let body = desktop_shortcut_body(&exe)?;
        let mut staging = NamedTempFile::new_in(&desktop)?;
        staging.write_all(body.as_bytes())?;
        seal_executable(staging.as_file())?;
        match staging.persist_noclobber(&target) {
            Ok(_) => return Ok(()),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        bail!("atalho de desktop não disponível neste sistema")
    }
}

#[cfg(target_os = "linux")]
fn desktop_shortcut_body(exe: &Path) -> Result<String> {
    let dest = exe.to_str().context("caminho não é UTF-8")?;
    ensure!(exe.is_absolute() && !dest.chars().any(char::is_control), "caminho inválido");
    let mut escaped = String::new();
    for ch in dest.chars() {
        match ch {
            '\\' => escaped.push_str(r"\\\\"),
            '"' | '$' | '`' => { escaped.push_str(r"\\"); escaped.push(ch); }
            '%' => escaped.push_str("%%"),
            _ => escaped.push(ch),
        }
    }
    Ok(format!("[Desktop Entry]\nType=Application\nName=Costa Livre 2 Launcher\nIcon=costalivre2-launcher\nCategories=Game;\nTerminal=false\nExec=\"{escaped}\"\n"))
}


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture(tag: &str, asset: &str, digest: Option<String>) -> Value {
        json!({"tag_name":tag, "draft":false, "prerelease":false, "assets":[
            {"name":asset, "state":"uploaded", "size":4096, "digest":digest,
             "browser_download_url":"https://example.invalid/untrusted.exe"}
        ]})
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_shortcut_quotes_filename_and_never_accepts_a_new_field() {
        let body = desktop_shortcut_body(Path::new("/home/test/Downloads/Costa Livre 100%.AppImage")).unwrap();
        assert!(body.contains("Exec=\"/home/test/Downloads/Costa Livre 100%%.AppImage\""));
        assert!(desktop_shortcut_body(Path::new("/tmp/game\nTerminal=true")).is_err());
        assert!(desktop_shortcut_body(Path::new("game")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn menu_changes_recheck_the_intent_and_exclude_concurrent_updates() {
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("original");
        let installed = temp.path().join("CostaLivre2-Launcher");
        let other = temp.path().join("other");
        let data = temp.path().join("data");
        let menu = data.join("applications/costalivre2-launcher.desktop");
        fs::write(&src, b"native launcher test fixture").unwrap();
        let run = |action, source: &Path| {
            update_menu(action, source.to_owned(), false, installed.clone(), data.clone(), other.clone())
        };
        let lock = UpdateLock::open(temp.path()).unwrap();
        assert!(run(DesktopAction::Install, &src).is_err());
        assert!(!installed.exists());
        drop(lock);
        run(DesktopAction::Install, &src).unwrap();
        assert!(menu.is_file());
        assert_eq!(fs::read(&src).unwrap(), fs::read(&installed).unwrap());
        assert!(run(DesktopAction::Remove, &src).is_err());
        assert!(run(DesktopAction::Install, &installed).is_err());
        assert!(installed.exists() && menu.exists());
        run(DesktopAction::Remove, &installed).unwrap();
        assert!(src.exists() && !installed.exists() && !menu.exists());
    }

    #[test]
    fn checks_the_right_platform_and_only_downloads_from_the_official_repo() {
        let data = vec![48u8; 4096];
        let digest = Some(format!("sha256:{}", hex::encode(Sha256::digest(&data))));
        let mut pre = fixture("v10.0.0", PACKAGE, digest.clone());
        pre["prerelease"] = json!(true);
        let releases = json!([
            pre,
            fixture("v5.1.0", "other.zip", digest.clone()),
            fixture("v0.1.0", PACKAGE, digest.clone()),
            fixture("v0.10.0", PACKAGE, digest.clone()),
            fixture("v0.9.0", PACKAGE, digest)
        ]);
        let u = choose_update(serde_json::from_value(releases).unwrap(), "0.2.0", PACKAGE)
            .unwrap()
            .unwrap();
        assert_eq!(u.version, "0.10.0");
        assert_eq!(u.url, format!("{RELEASES}/download/v0.10.0/{PACKAGE}"));
        let mut out = Vec::new();
        verify_copy(data.as_slice(), &mut out, &u).unwrap();
        assert_eq!(out, data);
        assert!(verify_copy(&data[..20], io::sink(), &u).is_err());
        assert!(verify_copy(vec![0; 4096].as_slice(), io::sink(), &u).is_err());
    }

    #[test]
    fn startup_offer_needs_a_compatible_asset_and_separates_manual_from_signed_updates() {
        let win = "CostaLivre2-Launcher-Setup-x64.exe";
        let lin = "CostaLivre2-Launcher-Linux-x64";
        let tar = "CostaLivre2-Launcher-Linux-x64.tar.gz";
        let test_release = |name| fixture("v0.6.0", name, Some(format!("sha256:{}", "ab".repeat(32))));
        let find = |release, expected| {
            choose_update(vec![serde_json::from_value(release).unwrap()], "0.5.1", expected).unwrap()
        };
        assert!(find(test_release(win), lin).is_none());
        assert!(find(test_release(tar), win).is_none());

        let linux = find(test_release(tar), lin).unwrap();
        assert_eq!(linux.version, "0.6.0");
        assert_eq!(linux.release_url(), format!("{RELEASES}/tag/v0.6.0"));
        assert!(!linux.can_prepare_in_app());

        let mut windows = test_release(win);
        let extras = windows["assets"].as_array_mut().unwrap();
        extras.push(json!({"name": format!("{win}.manifest.json"), "state":"uploaded", "size": 256}));
        extras.push(json!({"name": format!("{win}.manifest.sig"), "state":"uploaded", "size": 128}));
        assert!(find(windows.clone(), win).unwrap().can_prepare_in_app());
        windows["assets"][2]["state"] = json!("new");
        assert!(!find(windows, win).unwrap().can_prepare_in_app());
    }

    #[test]
    fn incomplete_higher_version_does_not_hide_an_authentic_upgrade() {
        let good = fixture("v0.3.2", PACKAGE, Some(format!("sha256:{}", "ab".repeat(32))));
        let incomplete = fixture("v0.3.3", PACKAGE, None);
        let releases = serde_json::from_value(json!([incomplete, good])).unwrap();
        assert_eq!(choose_update(releases, "0.3.1", PACKAGE).unwrap().unwrap().version, "0.3.2");
    }

    #[test]
    fn rejects_missing_digest_and_ignores_older_builds() {
        for digest in [None, Some("sha256:not-a-digest".into())] {
            let r = vec![serde_json::from_value(fixture("v0.2.1", PACKAGE, digest)).unwrap()];
            assert!(choose_update(r, "0.2.0", PACKAGE).is_err());
        }
        let r = vec![serde_json::from_value(fixture("v0.2.0", PACKAGE, None)).unwrap()];
        assert!(choose_update(r, "0.2.0", PACKAGE).unwrap().is_none());
    }

    #[test]
    fn signed_manifest_pins_platform_version_name_size_and_digest() {
        use ed25519_dalek::{Signer, SigningKey};
        let key = SigningKey::from_bytes(&[42; 32]);
        let update = Update {
            version: "1.2.3".into(), tag: "v1.2.3".into(), url: "unused".into(),
            size: 4096, sha256: "ab".repeat(32), has_signed_sidecars: true,
        };
        let manifest = json!({"schema":MANIFEST_CONTEXT, "release":"v1.2.3", "filename":PACKAGE,
            "target":"test-x86_64", "bytes":4096, "sha256":update.sha256});
        let raw = serde_json::to_vec(&manifest).unwrap();
        let signature = hex::encode(key.sign(&raw).to_bytes());
        let public = hex::encode(key.verifying_key().to_bytes());
        assert!(verify_signed_manifest(&raw, &signature, &public, &update, PACKAGE, "test-x86_64").is_ok());
        assert!(verify_signed_manifest(&raw, &signature, "", &update, PACKAGE, "test-x86_64").is_err());
        assert!(verify_signed_manifest(&raw, &signature, &public, &update, PACKAGE, "other-x86_64").is_err());
        assert!(verify_signed_manifest(&raw, &signature, &public, &update, "other.exe", "test-x86_64").is_err());
        for (field, val) in [("schema", json!("game")), ("release", json!("v1.2.4")), ("bytes", json!(4097)), ("sha256", json!("00".repeat(32)))] {
            let mut wrong = manifest.clone();
            wrong[field] = val;
            let changed = serde_json::to_vec(&wrong).unwrap();
            assert!(verify_signed_manifest(&changed, &signature, &public, &update, PACKAGE, "test-x86_64").is_err());
            let wrong_but_signed = hex::encode(key.sign(&changed).to_bytes());
            assert!(verify_signed_manifest(&changed, &wrong_but_signed, &public, &update, PACKAGE, "test-x86_64").is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_header_rejects_appimage_wrong_arch_and_nonexecutable_type() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("launcher");
        let mut header = [0u8; 64];
        header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        header[16] = 3;
        header[18] = 62;
        fs::write(&path, header).unwrap();
        assert!(validate_native_elf(&path).is_ok());
        header[8..11].copy_from_slice(b"AI\x02");
        fs::write(&path, header).unwrap();
        assert!(validate_native_elf(&path).is_err());
        header[8..11].fill(0);
        header[18] = 183;
        fs::write(&path, header).unwrap();
        assert!(validate_native_elf(&path).is_err());
        header[18] = 62;
        header[16] = 1;
        fs::write(&path, header).unwrap();
        assert!(validate_native_elf(&path).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn update_lock_serializes_writers_and_rejects_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let lock = UpdateLock::open(temp.path()).unwrap();
        assert!(UpdateLock::open(temp.path()).is_err());
        drop(lock);
        assert!(UpdateLock::open(temp.path()).is_ok());
        let path = temp.path().join(".costa-launcher-update.lock");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("/dev/null", path).unwrap();
        assert!(UpdateLock::open(temp.path()).is_err());
    }

    #[test]
    fn orders_versions_numerically_and_rejects_urls_or_beta() {
        assert!(version("0.10.0").unwrap() > version("0.2.0").unwrap());
        for invalid in ["../0.2.1", "0.02.1", "0.2.1-beta", "+0.2.1", "0.2.1.0"] {
            assert!(version(invalid).is_err());
        }
    }
}
