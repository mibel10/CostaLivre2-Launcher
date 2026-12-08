//! Portable official archives and transactional, same-machine installation relocation.
pub mod library;

use crate::{
    game_process, install,
    release::{self, BundleProof, Candidate, MAX_ARCHIVE},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tempfile::{Builder, NamedTempFile};

const MAGIC: &[u8; 8] = b"CL2PKG\x01\n";
const MAX_HEADER: usize = 96 * 1024;
const BUFFER: usize = 128 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    tag: String,
    asset_id: u64,
    filename: String,
    size: u64,
    sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proof: Option<BundleProof>,
}

impl Header {
    fn candidate(&self) -> Result<Candidate> {
        ensure!(
            !self.tag.is_empty()
                && !matches!(self.tag.as_str(), "." | "..")
                && self.tag.len() <= 250
                && !self.tag.chars().any(char::is_control)
                && self.asset_id > 0
                && (1..=MAX_ARCHIVE).contains(&self.size)
                && self.sha256.len() == 64
                && self.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "metadados inválidos no pacote"
        );
        Ok(Candidate {
            tag: self.tag.clone(),
            archive: release::bundle_archive(&self.filename)?,
            asset_id: self.asset_id,
            size: self.size,
            sha256: self.sha256.to_ascii_lowercase(),
            // Never use a bundle to select a network endpoint. This URL is not used
            // by local installation; online verification returns its own candidate.
            url: reqwest::Url::parse("https://api.github.com/")?,
            // Offline manifests do not authenticate publication time.
            published: String::new(),
        })
    }
}

fn uncancelled(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "operação cancelada");
    Ok(())
}

fn new_destination(path: &Path) -> Result<PathBuf> {
    let leaf = path.file_name().context("escolha um nome para o destino")?;
    let parent = absolute_parent(path)?;
    let path = parent.join(leaf);
    ensure!(
        matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound),
        "o destino já existe ou não pode ser acessado: {}",
        path.display()
    );
    Ok(path)
}

fn absolute_parent(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "escolha um caminho absoluto");
    let parent = path
        .parent()
        .context("pasta de destino inválida")?
        .canonicalize()?;
    ensure!(parent.is_dir(), "a pasta de destino não existe");
    Ok(parent)
}

fn load_header(reader: &mut impl Read) -> Result<Header> {
    let mut magic = [0u8; 8];
    reader
        .read_exact(&mut magic)
        .context("arquivo de transferência incompleto")?;
    ensure!(&magic == MAGIC, "formato de transferência não reconhecido");
    let mut len = [0u8; 4];
    reader.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(
        (1..=MAX_HEADER).contains(&len),
        "cabeçalho de transferência inválido"
    );
    let mut raw = vec![0u8; len];
    reader.read_exact(&mut raw)?;
    serde_json::from_slice(&raw).context("cabeçalho de transferência inválido")
}

fn write_header(mut writer: impl Write, header: &Header) -> Result<()> {
    let raw = serde_json::to_vec(header)?;
    ensure!(
        raw.len() <= MAX_HEADER,
        "cabeçalho excede o limite de transferência"
    );
    writer.write_all(MAGIC)?;
    writer.write_all(&(raw.len() as u32).to_le_bytes())?;
    writer.write_all(&raw)?;
    Ok(())
}

fn copy_hash(
    mut from: impl Read,
    mut to: impl Write,
    length: u64,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> Result<[u8; 32]> {
    let mut buf = vec![0u8; BUFFER];
    let mut written = 0;
    let mut hasher = Sha256::new();
    while written < length {
        uncancelled(cancel)?;
        let n = (length - written).min(buf.len() as u64) as usize;
        let n = from.read(&mut buf[..n])?;
        ensure!(n > 0, "arquivo incompleto");
        to.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        written += n as u64;
        progress(written);
    }
    ensure!(
        from.read(&mut buf[..1])? == 0,
        "arquivo maior que o anunciado"
    );
    uncancelled(cancel)?;
    Ok(hasher.finalize().into())
}

struct HashReader<R>(R, Sha256);
impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(out)?;
        self.1.update(&out[..n]);
        Ok(n)
    }
}

struct HashWriter<W>(W, Sha256);
impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.0.write(bytes)?;
        self.1.update(&bytes[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Export the immutable release ZIP/TAR, never the installed folder, saves,
/// tokens, local mods or other user data. Returns the SHA-256 of the entire
/// published bundle to communicate independently to the receiving PC.
pub fn export_bundle(
    candidate: &Candidate,
    destination: &Path,
    cancel: &AtomicBool,
    notify: impl FnMut(f32, String),
) -> Result<String> {
    export_bundle_with_gate(candidate, destination, cancel, notify, || !cancel.load(Ordering::Acquire))
}

pub fn export_bundle_with_gate(
    candidate: &Candidate, destination: &Path, cancel: &AtomicBool,
    mut notify: impl FnMut(f32, String), gate: impl FnOnce() -> bool,
) -> Result<String> {
    let destination = new_destination(destination)?;
    let parent = destination
        .parent()
        .context("pasta de exportação inválida")?;
    uncancelled(cancel)?;
    notify(0.0, "Consultando o pacote oficial…".into());
    let (official, filename, proof) =
        release::bundle_release(&release::client()?, &candidate.tag, candidate.asset_id)?;
    ensure!(
        official.size == candidate.size
            && official.sha256 == candidate.sha256
            && official.archive == candidate.archive,
        "a release mudou; atualize a lista antes de exportar"
    );
    let free = fs2::available_space(parent)?;
    ensure!(
        free > official.size.saturating_mul(2) + 128 * 1024 * 1024,
        "espaço insuficiente para preparar a exportação"
    );
    let stage = Builder::new().prefix(".cl2-export-").tempdir_in(parent)?;
    let archive = stage.path().join("archive");
    let downloader = release::download_client()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(install::transfer(
        &downloader,
        &official,
        &archive,
        cancel,
        0,
        &mut notify,
    ))?;
    drop(runtime);
    let header = Header {
        tag: official.tag,
        asset_id: official.asset_id,
        filename,
        size: official.size,
        sha256: official.sha256,
        proof,
    };
    let mut bundle = NamedTempFile::new_in(parent)?;
    let mut output = HashWriter(bundle.as_file_mut(), Sha256::new());
    write_header(&mut output, &header)?;
    notify(0.74, "Montando o arquivo de transferência…".into());
    let digest = copy_hash(
        File::open(&archive)?,
        &mut output,
        header.size,
        cancel,
        |_| (),
    )?;
    ensure!(
        hex::encode(digest) == header.sha256,
        "o SHA-256 do arquivo exportado não confere"
    );
    let fingerprint = hex::encode(output.1.finalize());
    bundle.as_file().sync_all()?;
    ensure!(gate(), "operação cancelada");
    bundle
        .persist_noclobber(&destination)
        .context("não consegui gravar o arquivo de transferência")?;
    install::sync_dir(parent)?;
    notify(1.0, "Arquivo de transferência exportado.".into());
    Ok(fingerprint)
}

fn trusted_candidate(
    header: &Header,
    claimed: Candidate,
    allow_network: bool,
) -> Result<Candidate> {
    if let Some(proof) = &header.proof {
        if release::authenticate_bundle_proof(proof, &claimed, &header.filename)? {
            // Existing signed manifests bind release tag, filename, byte count
            // and SHA. An offline asset ID is only a bookkeeping hint; a later
            // Repair still resolves and checks an official candidate.
            return Ok(claimed);
        }
    }
    // A plain local checksum cannot vouch for an executable. An unsigned
    // transfer is still useful over USB, but requires this small HTTPS lookup.
    ensure!(
        allow_network,
        "pacote sem assinatura verificável no modo offline; conecte-se, use um pacote assinado ou informe o código recebido separadamente"
    );
    let (official, filename, _) =
        release::bundle_release(&release::client()?, &claimed.tag, claimed.asset_id).context(
            "sem assinatura verificável; conecte-se para conferir o SHA-256 no GitHub oficial",
        )?;
    ensure!(
        official.size == claimed.size
            && official.sha256 == claimed.sha256
            && official.archive == claimed.archive
            && filename == header.filename,
        "o arquivo de transferência não corresponde à release oficial"
    );
    Ok(official)
}

/// Verify and stage an imported release. The caller must acquire the profile
/// lease and activate only when the game is not running, as with online installs.
pub fn prepare_import(
    root: &Path,
    bundle: &Path,
    cancel: &AtomicBool,
    notify: impl FnMut(f32, String),
) -> Result<install::PreparedInstall> {
    prepare_import_with_policy(root, bundle, true, cancel, notify)
}

/// With networking disabled, only a valid signature from the embedded team
/// key permits installation. Unsigned transfers fail before any network I/O.
pub fn prepare_import_with_policy(
    root: &Path,
    bundle: &Path,
    allow_network: bool,
    cancel: &AtomicBool,
    notify: impl FnMut(f32, String),
) -> Result<install::PreparedInstall> {
    prepare_import_checked(root, bundle, allow_network, None, cancel, notify)
}

/// Fully offline transfer pinned by the *whole bundle* SHA-256, obtained
/// independently from a trusted exporter. Do not use a checksum offered by
/// the bundle or an untrusted sender as authorization to execute code.
pub fn prepare_import_with_fingerprint(
    root: &Path,
    bundle: &Path,
    fingerprint: &str,
    cancel: &AtomicBool,
    notify: impl FnMut(f32, String),
) -> Result<install::PreparedInstall> {
    let fingerprint = fingerprint.trim();
    ensure!(
        fingerprint.len() == 64 && fingerprint.bytes().all(|b| b.is_ascii_hexdigit()),
        "cole o SHA-256 de 64 caracteres exibido pelo launcher que exportou o pacote"
    );
    prepare_import_checked(root, bundle, false, Some(fingerprint), cancel, notify)
}

fn prepare_import_checked(
    root: &Path,
    bundle: &Path,
    allow_network: bool,
    fingerprint: Option<&str>,
    cancel: &AtomicBool,
    mut notify: impl FnMut(f32, String),
) -> Result<install::PreparedInstall> {
    uncancelled(cancel)?;
    let meta =
        fs::symlink_metadata(bundle).context("não consegui abrir o arquivo de transferência")?;
    ensure!(
        meta.is_file() && !redirected(&meta) && meta.len() <= MAX_ARCHIVE + MAX_HEADER as u64 + 12,
        "arquivo de transferência inválido"
    );
    let mut reader = HashReader(BufReader::new(File::open(bundle)?), Sha256::new());
    let header = load_header(&mut reader)?;
    let claimed = header.candidate()?;
    notify(0.0, "Verificando a origem oficial da transferência…".into());
    let trusted = if fingerprint.is_some() {
        // The claims select only local staging parameters until the full
        // contents are authenticated below. Extraction starts afterwards.
        claimed
    } else {
        trusted_candidate(&header, claimed, allow_network)?
    };
    install::prepare_from_source(root, &trusted, cancel, notify, |path, notify| {
        let free = fs2::available_space(path.parent().context("pasta temporária inválida")?)?;
        ensure!(
            free > trusted.size + 96 * 1024 * 1024,
            "espaço insuficiente para importar"
        );
        let mut out = OpenOptions::new().write(true).create_new(true).open(path)?;
        let mut last_update = std::time::Instant::now();
        let digest = copy_hash(&mut reader, &mut out, trusted.size, cancel, |written| {
            if last_update.elapsed().as_millis() >= 150 {
                notify(
                    0.72 * written as f32 / trusted.size as f32,
                    format!(
                        "{:.1} / {:.1} MB importados",
                        written as f64 / 1e6,
                        trusted.size as f64 / 1e6
                    ),
                );
                last_update = std::time::Instant::now();
            }
        })?;
        ensure!(
            hex::encode(digest) == trusted.sha256,
            "SHA-256 da transferência não confere; nada foi instalado"
        );
        if let Some(expected) = fingerprint {
            ensure!(
                hex::encode(reader.1.finalize()).eq_ignore_ascii_case(expected),
                "o SHA-256 completo não bate com o código recebido de outro PC; nada foi instalado"
            );
        }
        out.sync_all()?;
        Ok(())
    })
}

fn redirected(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn skip_entry(relative: &Path) -> bool {
    let runtime = relative.components().next().is_some_and(|c|
        matches!(c.as_os_str().to_str(), Some("wine-prefix" | "proton-prefix")));
    let helper_file = relative.file_stem().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("lease-"))
        .is_some_and(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()))
        && matches!(relative.extension().and_then(|n| n.to_str()), Some("req" | "result" | "alive" | "tmp"));
    if runtime && helper_file && relative.parent().is_some_and(|p|
        p.ends_with("AppData/Local/CostaLivre2Launcher/social")) { return true; }
    matches!(
        relative.as_os_str().to_str(),
        Some("launcher.lock" | "game.lock" | "game-process.json" | "library-location.json")
    ) || relative == Path::new("downloads").join(".lease")
        || relative.parent() == Some(Path::new("versions"))
        && relative
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(".download-"))
}

fn tree_bytes(root: &Path, relative: &Path, depth: usize, cancel: &AtomicBool) -> Result<u64> {
    uncancelled(cancel)?;
    ensure!(
        depth <= 64,
        "estrutura de pastas profunda demais para transferir"
    );
    if skip_entry(relative) {
        return Ok(0);
    }
    let path = root.join(relative);
    let meta = fs::symlink_metadata(&path)?;
    // The copy policy validates link locations separately. The referents are
    // never visited and their byte charges must not be included.
    if redirected(&meta) {
        return Ok(0);
    }
    if meta.is_file() {
        return Ok(meta.len());
    }
    ensure!(
        meta.is_dir(),
        "arquivo especial não pode ser movido: {}",
        path.display()
    );
    let mut total: u64 = 0;
    for child in fs::read_dir(&path)? {
        total = total
            .checked_add(tree_bytes(
                root,
                &relative.join(child?.file_name()),
                depth + 1,
                cancel,
            )?)
            .context("instalação grande demais para mover")?;
    }
    Ok(total)
}

struct Relocation<'a, N> {
    source: &'a Path,
    stage: &'a Path,
    target: &'a Path,
    cancel: &'a AtomicBool,
    notify: &'a mut N,
    buffer_seen: u64,
    total_bytes: u64,
    last_update: std::time::Instant,
}

impl<N: FnMut(f32, String)> Relocation<'_, N> {
    fn copy(&mut self, relative: &Path, depth: usize) -> Result<()> {
        uncancelled(self.cancel)?;
        ensure!(
            depth <= 64,
            "estrutura de pastas profunda demais para transferir"
        );
        if skip_entry(relative) {
            return Ok(());
        }
        let source = self.source.join(relative);
        let target = self.stage.join(relative);
        let meta = fs::symlink_metadata(&source)?;
        if redirected(&meta) {
            return copy_runtime_link(&source, &target, relative, self.source, self.target);
        }
        if meta.is_dir() {
            if depth > 0 {
                fs::create_dir(&target)?;
            }
            for child in fs::read_dir(&source)? {
                self.copy(&relative.join(child?.file_name()), depth + 1)?;
            }
            fs::set_permissions(&target, meta.permissions())?;
            install::sync_dir(&target)?;
            return Ok(());
        }
        ensure!(
            meta.is_file(),
            "arquivo especial não pode ser movido: {}",
            source.display()
        );
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let digest = copy_hash(
            File::open(&source)?,
            &mut out,
            meta.len(),
            self.cancel,
            |written| {
                if self.last_update.elapsed().as_millis() >= 300 {
                    (self.notify)(
                        0.05 + 0.8
                            * ((self.buffer_seen + written) as f64 / self.total_bytes.max(1) as f64)
                                .min(1.0) as f32,
                        format!(
                            "{:.1} / {:.1} MB copiados",
                            (self.buffer_seen + written) as f64 / 1e6,
                            self.total_bytes as f64 / 1e6
                        ),
                    );
                    self.last_update = std::time::Instant::now();
                }
            },
        )?;
        self.buffer_seen += meta.len();
        fs::set_permissions(&target, meta.permissions())?;
        out.sync_all()?;
        drop(out);
        // Read both ends again: do not switch roots after a corrupted write or
        // when a concurrently edited source differs from the copied snapshot.
        for path in [&source, &target] {
            ensure!(
                copy_hash(
                    File::open(path)?,
                    io::sink(),
                    meta.len(),
                    self.cancel,
                    |_| ()
                )? == digest,
                "arquivo alterado durante a cópia: {}",
                path.display()
            );
        }
        Ok(())
    }
}

#[cfg(unix)]
fn copy_runtime_link(
    from: &Path,
    to: &Path,
    relative: &Path,
    source: &Path,
    target: &Path,
) -> Result<()> {
    use std::{ffi::OsStr, os::unix::fs::symlink};
    let prefix = relative
        .components()
        .next()
        .map(|component| component.as_os_str());
    ensure!(
        matches!(prefix, Some(name) if name == OsStr::new("wine-prefix") || name == OsStr::new("proton-prefix"))
            && relative.components().count() > 1,
        "link não permitido na instalação: {}",
        from.display()
    );
    let link = fs::read_link(from)?;
    // Wine's dosdevices often contain absolute and dangling links (including
    // z: -> /). Preserve the link, never read or copy its referent. Internal
    // absolute links must refer to the newly selected prefix.
    let expected = link
        .strip_prefix(source)
        .map_or_else(|_| link.clone(), |tail| target.join(tail));
    symlink(&expected, to)?;
    ensure!(
        fs::read_link(from)? == link && fs::read_link(to)? == expected,
        "link alterado durante a cópia: {}",
        from.display()
    );
    Ok(())
}

#[cfg(not(unix))]
fn copy_runtime_link(from: &Path, _: &Path, _: &Path, _: &Path, _: &Path) -> Result<()> {
    anyhow::bail!(
        "redirecionamento não permitido na instalação: {}",
        from.display()
    )
}

/// Publish only when the new tree is complete and byte-checked. Do not change
/// the launcher preference here: the caller must acquire the new lock and
/// persist that preference before releasing the old lock.
pub fn move_install(
    source: &Path,
    destination: &Path,
    launcher: &install::LauncherLock,
    cancel: &AtomicBool,
    notify: impl FnMut(f32, String),
) -> Result<PathBuf> {
    move_install_with_commit(source, destination, launcher, cancel, notify, Ok)
}

/// As `move_install`, but retains the source profile lease until the caller
/// has installed the persistent destination pointer and acquired its lock.
pub fn move_install_with_commit<T>(
    source: &Path,
    destination: &Path,
    launcher: &install::LauncherLock,
    cancel: &AtomicBool,
    notify: impl FnMut(f32, String),
    commit: impl FnOnce(PathBuf) -> Result<T>,
) -> Result<T> {
    move_install_with_gate(source, destination, launcher, cancel, notify, commit,
        || !cancel.load(Ordering::Acquire))
}

/// Publish once after exchanging the cancellation token for a commit token.
pub fn move_install_with_gate<T>(
    source: &Path, destination: &Path, launcher: &install::LauncherLock,
    cancel: &AtomicBool, mut notify: impl FnMut(f32, String),
    commit: impl FnOnce(PathBuf) -> Result<T>, gate: impl FnOnce() -> bool,
) -> Result<T> {
    ensure!(launcher.covers(source), "trava de outra instalação");
    let original = source.canonicalize()?;
    let leaf = destination.file_name().context("escolha um nome para o destino")?;
    let destination = absolute_parent(destination)?.join(leaf);
    ensure!(
        !destination.starts_with(&original) && !original.starts_with(&destination),
        "escolha um destino fora da instalação atual"
    );
    ensure!(
        !redirected(&fs::symlink_metadata(source)?),
        "a instalação atual está redirecionada"
    );
    for lock_name in ["game.lock", "launcher.lock"] {
        if let Ok(meta) = fs::symlink_metadata(original.join(lock_name)) {
            ensure!(
                meta.is_file() && !redirected(&meta),
                "arquivo de trava inválido"
            );
        }
    }
    let _profile = game_process::profile::lease_all_library(source)?;
    ensure!(
        !game_process::running(source)?,
        "feche o jogo antes de mover a instalação"
    );
    let active = install::selected(source).context("nenhuma instalação para mover")?;
    let previous = install::previous(source);
    // Identity survives uninstall; normalize old path-based provenance BEFORE
    // copying so a retry still compares identical metadata at both ends.
    library::ensure_identity(source)?;
    crate::saves::migrate_provenance_for_move(source)?;
    uncancelled(cancel)?;
    if let Ok(meta) = fs::symlink_metadata(&destination) {
        ensure!(meta.is_dir() && !redirected(&meta) && destination.canonicalize()? == destination,
            "o destino existente não é uma pasta acessível e direta");
        let target = install::selected(&destination).context("cópia existente sem versão ativa")?;
        ensure!(target.directory == active.directory && target.asset_id == active.asset_id,
            "a cópia existente não corresponde à versão ativa");
        let _target_lease = game_process::profile::lease_copy_target(&destination)?;
        ensure!(!game_process::running(&destination)?, "feche o jogo na pasta de destino");
        notify(0.1, "Comparando a cópia existente com a instalação atual…".into());
        compare_relocated_tree(&original, &destination, Path::new(""), 0, cancel, &mut vec![0; BUFFER * 2])?;
        install::verify_installed_full(&destination, &target)?;
        if let Some(previous) = &previous { install::verify_installed_full(&destination, previous)?; }
        _profile.check()?;
        _target_lease.check()?;
        ensure!(gate(), "operação cancelada");
        let result = commit(destination)?;
        notify(1.0, "Cópia existente revalidada. A pasta original foi preservada.".into());
        return Ok(result);
    }
    let parent = destination.parent().context("pasta de destino ausente")?;
    notify(0.02, "Conferindo espaço no destino…".into());
    let total_bytes = tree_bytes(&original, Path::new(""), 0, cancel)?;
    ensure!(
        fs2::available_space(parent)? > total_bytes.saturating_add(64 * 1024 * 1024),
        "espaço insuficiente no destino para copiar sem apagar a origem"
    );
    let staging = Builder::new().prefix(".cl2-move-").tempdir_in(parent)?;
    notify(
        0.05,
        "Copiando a instalação. A pasta original será preservada.".into(),
    );
    Relocation {
        source: &original,
        stage: staging.path(),
        target: &destination,
        cancel,
        notify: &mut notify,
        buffer_seen: 0,
        total_bytes,
        last_update: std::time::Instant::now(),
    }
    .copy(Path::new(""), 0)?;
    notify(0.9, "Conferindo a versão ativa e a anterior…".into());
    let staged_active =
        install::selected(staging.path()).context("instalação copiada incompleta")?;
    ensure!(
        active.directory == staged_active.directory && active.asset_id == staged_active.asset_id,
        "a instalação selecionada mudou durante a cópia"
    );
    install::verify_installed_full(staging.path(), &staged_active)?;
    if let Some(previous) = previous {
        install::verify_installed_full(staging.path(), &previous)?;
    }
    ensure!(
        !game_process::running(source)?,
        "o jogo foi iniciado durante a cópia"
    );
    uncancelled(cancel)?;
    _profile.check()?;
    ensure!(gate(), "operação cancelada");
    // Lock down publication. A caller-selected path must never replace an
    // existing file or folder.
    publish_tree(staging.path(), &destination)?;
    let _renamed_stage = staging.keep();
    install::sync_dir(parent)?;
    let display = destination.display().to_string();
    let result = commit(destination).with_context(|| format!(
        "a cópia verificada ficou em {display}, mas não virou a biblioteca ativa. A pasta original continua em uso"
    ))?;
    notify(
        1.0,
        "Nova pasta verificada. A original foi preservada.".into(),
    );
    Ok(result)
}

/// Refuse arbitrary destinations: retry is allowed only when every retained
/// byte and every allowed runtime link still agrees with the current source.
fn compare_relocated_tree(source: &Path, target: &Path, relative: &Path, depth: usize,
    cancel: &AtomicBool, buffer: &mut [u8]) -> Result<()> {
    uncancelled(cancel)?;
    ensure!(depth <= 64, "estrutura de pastas profunda demais para comparar");
    if skip_entry(relative) || relative == Path::new("maintenance-history.json") ||
        relative == Path::new(".maintenance-history.lock") {
        return Ok(());
    }
    let a = source.join(relative);
    let b = target.join(relative);
    let x = fs::symlink_metadata(&a).context("a origem mudou após a cópia")?;
    let y = fs::symlink_metadata(&b).context("a cópia existente está incompleta")?;
    if redirected(&x) || redirected(&y) {
        let first = relative.components().next().map(|p| p.as_os_str());
        ensure!(cfg!(unix) && x.file_type().is_symlink() && y.file_type().is_symlink() &&
            relative.components().count() > 1 &&
            first.is_some_and(|p| p == "wine-prefix" || p == "proton-prefix"),
            "redirecionamento não permitido na cópia existente");
        let original = fs::read_link(&a)?;
        let expected = original.strip_prefix(source).map_or_else(|_| original.clone(), |tail| target.join(tail));
        ensure!(expected == fs::read_link(&b)?, "links de runtime diferentes na cópia");
        return Ok(());
    }
    if x.is_dir() && y.is_dir() {
        for entry in fs::read_dir(&a)? {
            compare_relocated_tree(source,target,&relative.join(entry?.file_name()),depth+1,cancel,buffer)?;
        }
        for entry in fs::read_dir(&b)? {
            let next = relative.join(entry?.file_name());
            if !skip_entry(&next) && next != Path::new("maintenance-history.json") &&
                next != Path::new(".maintenance-history.lock") {
                ensure!(fs::symlink_metadata(source.join(&next)).is_ok(),
                    "a pasta de destino contém arquivos que não existem na origem");
            }
        }
        return Ok(());
    }
    ensure!(x.is_file() && y.is_file() && x.len() == y.len(),
        "a cópia existente não corresponde à origem");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(x.permissions().mode() & 0o777 == y.permissions().mode() & 0o777,
            "permissões diferentes na cópia existente");
    }
    let (left, right) = buffer.split_at_mut(BUFFER);
    let mut af = File::open(&a)?;
    let mut bf = File::open(&b)?;
    let mut left_size = x.len();
    while left_size > 0 {
        uncancelled(cancel)?;
        let count = left_size.min(BUFFER as u64) as usize;
        af.read_exact(&mut left[..count])?;
        bf.read_exact(&mut right[..count])?;
        ensure!(left[..count] == right[..count], "a cópia existente tem dados diferentes da origem");
        left_size -= count as u64;
    }
    ensure!(af.read(&mut left[..1])? == 0 && bf.read(&mut right[..1])? == 0,
        "um arquivo mudou durante a comparação");
    Ok(())
}

#[cfg(target_os = "linux")]
fn publish_tree(from: &Path, to: &Path) -> Result<()> {
    use std::{
        ffi::{CString, c_char, c_int, c_uint},
        os::unix::ffi::OsStrExt,
    };
    unsafe extern "C" {
        fn renameat2(
            old_dir: c_int,
            old: *const c_char,
            new_dir: c_int,
            new: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    const AT_FDCWD: c_int = -100;
    const RENAME_NOREPLACE: c_uint = 1;
    let result = unsafe {
        renameat2(
            AT_FDCWD,
            from.as_ptr(),
            AT_FDCWD,
            to.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error())
            .context("não consegui publicar a pasta sem substituir outro destino");
    }
    Ok(())
}

#[cfg(windows)]
fn publish_tree(from: &Path, to: &Path) -> Result<()> {
    install::rename_write_through(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn header() -> Header {
        Header {
            tag: "v1.0".into(),
            asset_id: 42,
            filename: "CostaLivre2-Windows.zip".into(),
            size: 3,
            sha256: hex::encode(Sha256::digest(b"abc")),
            proof: None,
        }
    }

    #[test]
    fn parses_header_but_does_not_grant_trust_to_its_checksum() {
        let mut archive = vec![];
        write_header(&mut archive, &header()).unwrap();
        archive.extend(b"abc");
        let mut reader = Cursor::new(archive);
        let decoded = load_header(&mut reader).unwrap();
        assert!(decoded.proof.is_none());
        let mut rest = vec![];
        reader.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"abc");
        assert_eq!(decoded.candidate().unwrap().sha256, header().sha256);
        assert!(release::bundle_archive("../Windows.zip").is_err());
    }

    #[test]
    fn unsigned_bundle_cannot_stage_in_offline_mode() {
        let temp = tempfile::tempdir().unwrap();
        let bundle = temp.path().join("official-looking.cl2bundle");
        let mut file = File::create(&bundle).unwrap();
        write_header(&mut file, &header()).unwrap();
        file.write_all(b"abc").unwrap();
        drop(file);
        let root = temp.path().join("install");
        let cancel = AtomicBool::new(false);
        let Err(err) = prepare_import_with_policy(&root, &bundle, false, &cancel, |_, _| ()) else {
            panic!("unsigned bundle staged offline");
        };
        assert!(
            err.to_string()
                .contains("pacote sem assinatura verificável")
        );
        assert!(!root.exists());
    }

    #[test]
    fn independent_fingerprint_authenticates_all_bytes_before_extraction() {
        use zip::{ZipWriter, write::SimpleFileOptions};
        let temp = tempfile::tempdir().unwrap();
        let bundle = temp.path().join("verified.cl2bundle");
        let root = temp.path().join("install");
        let cancel = AtomicBool::new(false);
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for name in [
            "Costa Livre 2.exe",
            "UnityPlayer.dll",
            "Costa Livre 2_Data/globalgamemanagers",
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(b"fixture").unwrap();
        }
        let payload = zip.finish().unwrap().into_inner();
        let mut header = header();
        header.size = payload.len() as u64;
        header.sha256 = hex::encode(Sha256::digest(&payload));
        let mut output = HashWriter(Vec::new(), Sha256::new());
        write_header(&mut output, &header).unwrap();
        output.write_all(&payload).unwrap();
        let expected = hex::encode(output.1.finalize());
        assert_eq!(expected, hex::encode(Sha256::digest(&output.0)));
        fs::write(&bundle, &output.0).unwrap();

        let prepared =
            prepare_import_with_fingerprint(&root, &bundle, &expected, &cancel, |_, _| ()).unwrap();
        assert!(install::selected(&root).is_none());
        drop(prepared);

        // Archive bytes and its checksum remain valid, but a modified tag
        // changes the fingerprint and must never be staged.
        header.tag = "v1.1".into();
        let mut modified = vec![];
        write_header(&mut modified, &header).unwrap();
        modified.extend(&payload);
        fs::write(&bundle, modified).unwrap();
        let Err(error) =
            prepare_import_with_fingerprint(&root, &bundle, &expected, &cancel, |_, _| ())
        else {
            panic!("tampered bundle was accepted");
        };
        assert!(error.to_string().contains("SHA-256 completo"));
        assert!(install::selected(&root).is_none());
    }

    #[test]
    fn rejects_unbounded_metadata_and_wrong_payload_lengths() {
        let mut bytes = MAGIC.to_vec();
        bytes.extend(((MAX_HEADER + 1) as u32).to_le_bytes());
        assert!(load_header(&mut bytes.as_slice()).is_err());
        let cancel = AtomicBool::new(false);
        assert!(copy_hash(&b"ab"[..], io::sink(), 3, &cancel, |_| ()).is_err());
        assert!(copy_hash(&b"abcd"[..], io::sink(), 3, &cancel, |_| ()).is_err());
        assert_ne!(
            hex::encode(copy_hash(&b"bad"[..], io::sink(), 3, &cancel, |_| ()).unwrap()),
            header().sha256,
        );
    }

    fn installed_fixture(root: &Path) {
        let dir = root.join("versions/version-1");
        fs::create_dir_all(dir.join("Costa Livre 2_Data")).unwrap();
        fs::create_dir_all(root.join("active")).unwrap();
        for name in [
            "Costa Livre 2.exe",
            "UnityPlayer.dll",
            "Costa Livre 2_Data/globalgamemanagers",
        ] {
            fs::write(dir.join(name), b"fixture").unwrap();
        }
        fs::write(
            root.join("active/1.json"),
            br#"{"tag":"v1.0","asset_id":42,"directory":"version-1","executable":"Costa Livre 2.exe","published":"2026-01-01"}"#,
        ).unwrap();
        fs::create_dir_all(root.join("save-backups")).unwrap();
        fs::write(root.join("save-backups/progress.json"), b"original").unwrap();
    }

    #[test]
    fn relocation_never_replaces_or_deletes_and_checks_game_lease() {
        let _serial = game_process::profile::test_serial();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        installed_fixture(&source);
        let lock = install::lock(&source).unwrap();
        let target = temp.path().join("target");
        let cancel = AtomicBool::new(false);
        let profile = install::lease_profile(&source).unwrap();
        assert!(move_install(&source, &target, &lock, &cancel, |_, _| ()).is_err());
        drop(profile);
        assert!(move_install(&source, &source.join("nested"), &lock, &cancel, |_, _| ()).is_err());
        fs::create_dir(&target).unwrap();
        fs::write(target.join("sentinel"), b"keep").unwrap();
        assert!(move_install(&source, &target, &lock, &cancel, |_, _| ()).is_err());
        assert_eq!(fs::read(target.join("sentinel")).unwrap(), b"keep");
        let destination = move_install_with_commit(
            &source,
            &temp.path().join("another-disk"),
            &lock,
            &cancel,
            |_, _| (),
            |new| {
                assert!(install::probe_game_profile(&source)?);
                assert!(install::selected(&new).is_some());
                Ok(new)
            },
        )
        .unwrap();
        assert!(!install::probe_game_profile(&source).unwrap());
        for root in [&source, &destination] {
            assert_eq!(install::selected(root).unwrap().tag, "v1.0");
            assert_eq!(
                fs::read(root.join("save-backups/progress.json")).unwrap(),
                b"original"
            );
        }
        assert!(!destination.join("game.lock").exists());
    }

    #[cfg(unix)]
    #[test]
    fn relocation_preserves_runtime_links_and_rejects_links_in_payload() {
        let _serial = game_process::profile::test_serial();
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().canonicalize().unwrap().join("source");
        installed_fixture(&source);
        let lock = install::lock(&source).unwrap();
        let prefix = source.join("wine-prefix");
        fs::create_dir_all(prefix.join("dosdevices")).unwrap();
        symlink("/", prefix.join("dosdevices/z:")).unwrap();
        symlink(prefix.join("drive_c"), prefix.join("dosdevices/c:")).unwrap();
        let target = temp.path().join("target");
        let surprise = source.join("versions/version-1/redirect");
        symlink("/", &surprise).unwrap();
        let cancel = AtomicBool::new(false);
        // An initialized prefix without an authenticated helper must stay
        // fail-closed. Test the file copier separately, not a fake Wine lease.
        assert!(move_install(&source, &target, &lock, &cancel, |_, _| ()).is_err());
        assert!(!target.exists());
        let copy = |stage: &Path| {
            Relocation { source: &source, stage, target: &target, cancel: &cancel,
                notify: &mut |_, _| (), buffer_seen: 0, total_bytes: 1,
                last_update: std::time::Instant::now() }.copy(Path::new(""), 0)
        };
        let invalid_stage = tempfile::tempdir().unwrap();
        assert!(copy(invalid_stage.path()).is_err());
        fs::remove_file(surprise).unwrap();
        let stage = tempfile::tempdir().unwrap();
        copy(stage.path()).unwrap();
        let prefix = target.join("wine-prefix");
        assert_eq!(
            fs::read_link(stage.path().join("wine-prefix/dosdevices/z:")).unwrap(),
            Path::new("/")
        );
        assert_eq!(
            fs::read_link(stage.path().join("wine-prefix/dosdevices/c:")).unwrap(),
            prefix.join("drive_c")
        );
    }
    #[test]
    fn can_reuse_verified_copy_after_pointer_failure_but_not_with_changed_saves() {
        let _serial = game_process::profile::test_serial();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        installed_fixture(&source);
        let lock = install::lock(&source).unwrap();
        let dest = temp.path().join("target");
        let cancel = AtomicBool::new(false);
        assert!(move_install_with_commit(&source, &dest, &lock, &cancel, |_,_|(),
            |_| -> Result<()> { anyhow::bail!("injected failure") }).is_err());
        assert!(move_install(&source, &dest, &lock, &cancel, |_,_|()).is_ok());
        fs::write(source.join("save-backups/progress.json"), b"changed").unwrap();
        assert!(move_install(&source, &dest, &lock, &cancel, |_,_|()).is_err());
        assert_eq!(fs::read(dest.join("save-backups/progress.json")).unwrap(), b"original");
    }

    #[test]
    fn cancelled_move_never_publishes_a_destination() {
        let _serial = game_process::profile::test_serial();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        installed_fixture(&source);
        let lock = install::lock(&source).unwrap();
        let dest = temp.path().join("target");
        let cancel = AtomicBool::new(false);
        assert!(move_install_with_gate(&source, &dest, &lock, &cancel, |_,_|(), Ok, || false).is_err());
        assert!(!dest.exists());
        assert!(install::selected(&source).is_some());
    }

}
