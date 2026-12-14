//! Local transfer recovery and a bounded maintenance journal. No URLs, filesystem
//! paths, account data or raw error strings are written to these records.

use crate::{install, release};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const CHECKPOINT: &str = "transfer-checkpoint.json";
const HISTORY: &str = "maintenance-history.json";
const HISTORY_LIMIT: usize = 40;
const MAX_RECORD_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDiagnosis {
    Connection,
    RateLimited,
    PackageMismatch,
    PackageCorrupt,
    Storage,
    IntegrityRecord,
    InvalidArchive,
    Permission,
    MissingRelease,
    ServiceUnavailable,
    Other,
}

impl TransferDiagnosis {
    pub fn retry_unattended(self) -> bool {
        matches!(self, Self::Connection | Self::ServiceUnavailable)
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Connection => {
                "O download foi interrompido pela conexão. Confira sua internet e tente novamente."
            }
            Self::RateLimited => {
                "O servidor limitou os downloads. Aguarde antes de tentar novamente."
            }
            Self::PackageMismatch => {
                "O tamanho do pacote não corresponde ao anunciado. Nada foi instalado."
            }
            Self::PackageCorrupt => {
                "O pacote falhou na verificação de integridade. Nada foi instalado; tente baixar novamente."
            }
            Self::IntegrityRecord => {
                "Registro de integridade ilegível. Confira as permissões e restaure o registro pelo backup antes de continuar."
            }
            Self::InvalidArchive => {
                "O arquivo de instalação é inválido ou não é compatível. Atualize a lista e escolha outra versão."
            }
            Self::Permission => {
                "Não foi possível gravar nesta pasta. Confira as permissões ou escolha outro destino."
            }
            Self::MissingRelease => {
                "Esta versão não está mais disponível. Atualize a lista e escolha outra versão."
            }
            Self::Storage => {
                "Não há espaço suficiente para baixar ou preparar o pacote. Libere espaço e tente novamente."
            }
            Self::ServiceUnavailable => {
                "O servidor está indisponível. Tente novamente em alguns minutos."
            }
            Self::Other => "Não foi possível concluir a operação. Tente novamente.",
        }
    }
}

impl std::fmt::Display for TransferDiagnosis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for TransferDiagnosis {}

pub fn diagnose_transfer(error: &anyhow::Error) -> TransferDiagnosis {
    if let Some(cause) = error.downcast_ref::<TransferDiagnosis>() {
        return *cause;
    }
    if release::rate_limit_wait(error).is_some() {
        return TransferDiagnosis::RateLimited;
    }
    for cause in error.chain() {
        if let Some(request) = cause.downcast_ref::<reqwest::Error>() {
            if let Some(status) = request.status() {
                if status.as_u16() == 408 {
                    return TransferDiagnosis::Connection;
                }
                if matches!(status.as_u16(), 404 | 410) {
                    return TransferDiagnosis::MissingRelease;
                }
                if status.as_u16() == 429 {
                    return TransferDiagnosis::RateLimited;
                }
                if status.is_server_error() {
                    return TransferDiagnosis::ServiceUnavailable;
                }
            }
            if request.is_timeout() || request.is_connect() || request.is_body() {
                return TransferDiagnosis::Connection;
            }
        }
        if matches!(cause.downcast_ref::<zip::result::ZipError>(),
            Some(zip::result::ZipError::InvalidArchive(_) | zip::result::ZipError::UnsupportedArchive(_)))
        {
            return TransferDiagnosis::InvalidArchive;
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            match io.kind() {
                ErrorKind::StorageFull | ErrorKind::QuotaExceeded => return TransferDiagnosis::Storage,
                ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => return TransferDiagnosis::Permission,
                _ => {}
            }
        }
    }
    TransferDiagnosis::Other
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceOperation {
    Install,
    Update,
    Repair,
    Rollback,
    Verify,
    Recovery,
    Backup,
    Move,
    Import,
    Export,
    Republished,
    Uninstall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceOutcome {
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
    Detected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenanceRecord {
    pub operation: MaintenanceOperation,
    pub outcome: MaintenanceOutcome,
    pub tag: Option<String>,
    pub timestamp: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCheckpoint {
    pub operation: MaintenanceOperation,
    pub tag: String,
    pub asset_id: u64,
    pub timestamp: u64,
    // The hash, rather than the generation label, avoids writing local names.
    previous_generation: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallCondition {
    Verified,
    LegacyCheckOnly,
    Damaged,
    Missing,
    Indeterminate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptedTransfer {
    pub checkpoint: TransferCheckpoint,
    pub current: InstallCondition,
    /// The atomic installation finished; only removal of the checkpoint was interrupted.
    pub activated_target: bool,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn safe_tag(tag: &str) -> bool {
    !tag.is_empty() && tag.len() <= 250 && !tag.chars().any(char::is_control)
}

fn generation(install: &install::Installed) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(install.directory.as_bytes()))
}

fn read_record<T: DeserializeOwned>(root: &Path, name: &str) -> Result<Option<T>> {
    let path = root.join(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => ensure!(
            metadata.is_file() && metadata.len() <= MAX_RECORD_BYTES,
            "registro de manutenção inválido"
        ),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_RECORD_BYTES,
        "registro de manutenção muito grande"
    );
    serde_json::from_slice(&bytes)
        .map(Some)
        .context("registro de manutenção inválido")
}

fn sync_root(root: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = root;
    Ok(())
}

fn write_record(root: &Path, name: &str, data: &impl Serialize) -> Result<()> {
    fs::create_dir_all(root)?;
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(&mut file, data)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(root.join(name))?;
    sync_root(root)
}

/// Write before starting a transfer. Caller serializes transfers per install root.
pub fn begin_transfer(
    root: &Path,
    candidate: &release::Candidate,
    operation: MaintenanceOperation,
) -> Result<()> {
    begin_verified_transfer(root, &candidate.tag, candidate.asset_id, operation)
}

/// Import begins before trust is established. No file path or untrusted tag is stored.
pub fn begin_unverified_import(root: &Path) -> Result<()> {
    write_record(root, CHECKPOINT, &TransferCheckpoint {
        operation: MaintenanceOperation::Import, tag: String::new(), asset_id: 0,
        timestamp: now(), previous_generation: install::selected(root).as_ref().map(generation),
    })
}

pub fn begin_verified_transfer(root: &Path, tag: &str, asset_id: u64, operation: MaintenanceOperation) -> Result<()> {
    ensure!(safe_tag(tag) && asset_id > 0 && matches!(operation,
        MaintenanceOperation::Install | MaintenanceOperation::Update | MaintenanceOperation::Repair
        | MaintenanceOperation::Import), "transferência sem identificação válida");
    write_record(
        root,
        CHECKPOINT,
        &TransferCheckpoint {
            operation,
            tag: tag.to_owned(),
            asset_id,
            timestamp: now(),
            previous_generation: install::selected(root).as_ref().map(generation),
        },
    )
}

/// Remove after a terminal outcome or after the startup recovery was acknowledged.
pub fn clear_transfer(root: &Path) -> Result<()> {
    match fs::remove_file(root.join(CHECKPOINT)) {
        Ok(()) => sync_root(root),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// May hash a large installation; run on a worker, not the UI thread.
/// This reads only the selected version, never infers damage from the checkpoint.
pub fn check_interrupted_transfer(root: &Path) -> Result<Option<InterruptedTransfer>> {
    let Some(checkpoint) = read_record::<TransferCheckpoint>(root, CHECKPOINT)? else {
        return Ok(None);
    };
    let unverified_import = checkpoint.operation == MaintenanceOperation::Import &&
        checkpoint.asset_id == 0 && checkpoint.tag.is_empty();
    ensure!(
        unverified_import || safe_tag(&checkpoint.tag)
            && checkpoint.asset_id > 0
            && matches!(
                checkpoint.operation,
                MaintenanceOperation::Install
                    | MaintenanceOperation::Update
                    | MaintenanceOperation::Repair
                    | MaintenanceOperation::Import
            ),
        "registro de transferência inválido"
    );
    let selected = install::selected(root);
    let current =
        selected.as_ref().map_or(
            InstallCondition::Missing,
            |v| match install::verify_installed_full(root, v) {
                Ok(()) if v.has_hash_inventory() => InstallCondition::Verified,
                Ok(()) => InstallCondition::LegacyCheckOnly,
                Err(err)
                    if err.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() != ErrorKind::NotFound)
                    }) =>
                {
                    InstallCondition::Indeterminate
                }
                Err(_) => InstallCondition::Damaged,
            },
        );
    let activated_target = !unverified_import && current == InstallCondition::Verified
        && selected.as_ref().is_some_and(|v| {
            v.tag == checkpoint.tag
                && v.asset_id == checkpoint.asset_id
                && checkpoint.previous_generation.as_deref() != Some(generation(v).as_str())
        });
    Ok(Some(InterruptedTransfer {
        checkpoint,
        current,
        activated_target,
    }))
}

/// Append a single result with a per-profile write lock. The last 40 entries are kept.
pub fn record_maintenance(
    root: &Path,
    operation: MaintenanceOperation,
    outcome: MaintenanceOutcome,
    tag: Option<&str>,
) -> Result<()> {
    fs::create_dir_all(root)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".maintenance-history.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let mut recovered_note = None;
    let mut history = match maintenance_history(root) {
        Ok(history) => history,
        Err(err) if err.downcast_ref::<serde_json::Error>().is_some() => {
            // Preserve the original before starting a new readable journal.
            // Do not treat a permission/IO error as corruption.
            let old = root.join(HISTORY);
            let mut backup = tempfile::Builder::new().prefix("maintenance-history-corrupt-")
                .suffix(".json").tempfile_in(root)?;
            std::io::copy(&mut File::open(&old)?.take(MAX_RECORD_BYTES + 1), backup.as_file_mut())?;
            backup.as_file().sync_all()?;
            let path = backup.path().to_owned();
            let _ = backup.keep()?;
            recovered_note = Some(path);
            Vec::new()
        }
        Err(err) => return Err(err),
    };
    history.truncate(HISTORY_LIMIT - 1);
    history.insert(
        0,
        MaintenanceRecord {
            operation,
            outcome,
            tag: tag.filter(|tag| safe_tag(tag)).map(str::to_owned),
            timestamp: now(),
        },
    );
    write_record(root, HISTORY, &history)
        .with_context(|| recovered_note.map_or_else(|| "gravar histórico".into(),
            |path| format!("histórico anterior preservado em {}", path.display())))
}

/// Newest recorded result first. This intentionally needs no read lock: it opens
/// either the old complete snapshot or the new complete snapshot.
pub fn maintenance_history(root: &Path) -> Result<Vec<MaintenanceRecord>> {
    let mut history = read_record::<Vec<MaintenanceRecord>>(root, HISTORY)?.unwrap_or_default();
    history.truncate(HISTORY_LIMIT);
    Ok(history)
}

/// The candidate must come from verified release metadata. Changed publication
/// dates, unknown identifiers, and a different platform artifact are not proof
/// that the installed package was replaced.
pub fn is_republished(installed: &install::Installed, candidate: &release::Candidate) -> bool {
    safe_tag(&installed.tag)
        && installed.tag == candidate.tag
        && installed.asset_id > 0
        && candidate.asset_id > 0
        && install::platform_for_executable(&installed.executable)
            == Some(candidate.archive.platform())
        && (installed.asset_id != candidate.asset_id
            || installed.archive_sha256.as_deref().is_some_and(|digest| {
                valid_sha256(digest)
                    && valid_sha256(&candidate.sha256)
                    && !digest.eq_ignore_ascii_case(&candidate.sha256)
            }))
}

fn valid_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_transient_failures_warrant_unattended_retries() {
        use super::{diagnose_transfer, ErrorKind, TransferDiagnosis::*};
        for (kind, expected) in [
            (ErrorKind::PermissionDenied, Permission), (ErrorKind::ReadOnlyFilesystem, Permission),
            (ErrorKind::QuotaExceeded, Storage), (ErrorKind::StorageFull, Storage),
        ] {
            let error = anyhow::Error::new(std::io::Error::from(kind)).context("local");
            assert_eq!(diagnose_transfer(&error), expected);
        }
        for kind in [Storage, Permission, MissingRelease, IntegrityRecord, InvalidArchive,
            RateLimited, PackageCorrupt, PackageMismatch, Other] {
            assert!(!kind.retry_unattended());
        }
        assert!(ServiceUnavailable.retry_unattended() && Connection.retry_unattended());
    }

    use super::*;
    use crate::release::{Archive, Candidate};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    fn candidate() -> Candidate {
        Candidate {
            tag: "v1".to_owned(),
            asset_id: 2,
            archive: Archive::WindowsZip,
            size: 10,
            sha256: "a".repeat(64),
            url: "https://example.invalid/private".parse().unwrap(),
            published: "2026-12-06T00:00:00Z".to_owned(),
        }
    }

    fn marker(asset_id: u64, directory: &str, inventory_version: u8) -> serde_json::Value {
        json!({
            "tag": "v1",
            "asset_id": asset_id,
            "directory": directory,
            "executable": "CostaLivre2.exe",
            "published": "",
            "inventory_version": inventory_version
        })
    }

    fn active_fixture(
        root: &Path,
        marker_no: u8,
        asset_id: u64,
        hashes: bool,
    ) -> std::path::PathBuf {
        let directory = format!("fixture-{marker_no}");
        let payload = root.join("versions").join(&directory);
        fs::create_dir_all(payload.join("CostaLivre2_Data")).unwrap();
        let direct = [
            "CostaLivre2.exe",
            "UnityPlayer.dll",
            "CostaLivre2_Data/globalgamemanagers",
        ];
        let entries: Vec<_> = direct.iter().map(|path| {
            let data = b"sample";
            fs::write(payload.join(path), data).unwrap();
            json!({ "path": path, "size": data.len(), "sha256": hex::encode(Sha256::digest(data)) })
        }).collect();
        if hashes {
            fs::write(
                payload.join(".cl2-inventory-v1.json"),
                serde_json::to_vec(&entries).unwrap(),
            )
            .unwrap();
        }
        fs::create_dir_all(root.join("active")).unwrap();
        fs::write(
            root.join("active").join(format!("{marker_no}.json")),
            serde_json::to_vec(&marker(asset_id, &directory, u8::from(hashes))).unwrap(),
        )
        .unwrap();
        payload
    }

    #[test]
    fn verifiable_previous_install_is_not_marked_for_repair_after_interruption() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let installed = active_fixture(path, 1, 1, true);
        assert!(check_interrupted_transfer(path).unwrap().is_none());
        begin_transfer(path, &candidate(), MaintenanceOperation::Update).unwrap();
        let result = check_interrupted_transfer(path).unwrap().unwrap();
        assert_eq!(result.current, InstallCondition::Verified);
        assert!(!result.activated_target);
        assert!(
            !fs::read_to_string(path.join(CHECKPOINT))
                .unwrap()
                .contains("https://")
        );
        fs::write(installed.join("UnityPlayer.dll"), b"Sample").unwrap();
        assert_eq!(
            check_interrupted_transfer(path).unwrap().unwrap().current,
            InstallCondition::Damaged
        );
        clear_transfer(path).unwrap();
        assert!(check_interrupted_transfer(path).unwrap().is_none());
    }

    #[test]
    fn completed_repair_of_same_asset_is_not_an_interrupted_install() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        begin_transfer(path, &candidate(), MaintenanceOperation::Repair).unwrap();
        assert_eq!(
            check_interrupted_transfer(path).unwrap().unwrap().current,
            InstallCondition::Missing
        );
        active_fixture(path, 1, 2, false);
        begin_transfer(path, &candidate(), MaintenanceOperation::Repair).unwrap();
        assert_eq!(
            check_interrupted_transfer(path).unwrap().unwrap().current,
            InstallCondition::LegacyCheckOnly
        );
        active_fixture(path, 2, 2, true);
        let result = check_interrupted_transfer(path).unwrap().unwrap();
        assert_eq!(result.current, InstallCondition::Verified);
        assert!(result.activated_target);
    }

    #[test]
    fn history_is_bounded_and_does_not_record_raw_error_text() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        assert!(maintenance_history(path).unwrap().is_empty());
        for i in 0..45 {
            record_maintenance(
                path,
                MaintenanceOperation::Verify,
                MaintenanceOutcome::Succeeded,
                Some(&format!("v{i}")),
            )
            .unwrap();
        }
        let records = maintenance_history(path).unwrap();
        assert_eq!(records.len(), HISTORY_LIMIT);
        assert_eq!(records[0].tag.as_deref(), Some("v44"));
        assert_eq!(records.last().unwrap().tag.as_deref(), Some("v5"));
        record_maintenance(
            path,
            MaintenanceOperation::Recovery,
            MaintenanceOutcome::Failed,
            Some("a\nsecret"),
        )
        .unwrap();
        assert!(maintenance_history(path).unwrap()[0].tag.is_none());
    }

    #[test]
    fn republish_requires_same_tag_and_platform_and_positive_evidence() {
        let mut installed: install::Installed =
            serde_json::from_value(marker(1, "fixture", 0)).unwrap();
        let mut package = candidate();
        assert!(is_republished(&installed, &package));
        package.archive = Archive::LinuxTarGz;
        assert!(!is_republished(&installed, &package));
        package.archive = Archive::WindowsZip;
        package.asset_id = 1;
        assert!(!is_republished(&installed, &package));
        installed.archive_sha256 = Some("B".repeat(64));
        assert!(is_republished(&installed, &package));
        installed.archive_sha256 = Some("A".repeat(64));
        assert!(!is_republished(&installed, &package));
        installed.archive_sha256 = Some("invalid".to_owned());
        assert!(!is_republished(&installed, &package));
        installed.archive_sha256 = Some("B".repeat(64));
        package.tag = "v2".to_owned();
        assert!(!is_republished(&installed, &package));
        package.tag = "v1".to_owned();
        package.asset_id = 0;
        assert!(!is_republished(&installed, &package));
    }

    #[test]
    fn diagnostics_use_typed_causes_not_status_words() {
        for diagnosis in [
            TransferDiagnosis::PackageMismatch,
            TransferDiagnosis::PackageCorrupt,
            TransferDiagnosis::RateLimited,
            TransferDiagnosis::Storage,
        ] {
            let error = anyhow::Error::new(diagnosis).context("wrapper");
            assert_eq!(diagnose_transfer(&error), diagnosis);
        }
        assert_eq!(
            diagnose_transfer(&anyhow::anyhow!("limite 429")),
            TransferDiagnosis::Other
        );
    }
    #[test]
    fn download_distinguishes_http_throttling_size_hash_and_dropped_body() {
        use std::{net::TcpListener, sync::atomic::AtomicBool, time::Duration};
        let root = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        for (raw, expected) in [
            (
                "429 Too Many Requests\r\nContent-Length: 0\r\n\r\n",
                TransferDiagnosis::RateLimited,
            ),
            (
                "403 Forbidden\r\nX-RateLimit-Remaining: 0\r\nContent-Length: 0\r\n\r\n",
                TransferDiagnosis::RateLimited,
            ),
            (
                "200 OK\r\nContent-Length: 3\r\n\r\nabc",
                TransferDiagnosis::PackageMismatch,
            ),
            (
                "200 OK\r\nContent-Length: 10\r\n\r\n0123456789",
                TransferDiagnosis::PackageCorrupt,
            ),
            (
                "200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n012",
                TransferDiagnosis::Connection,
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut package = candidate();
            package.url = format!("http://{}/game.zip", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            let worker = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let _ = stream.read(&mut [0; 2048]);
                let _ = write!(stream, "HTTP/1.1 {raw}");
            });
            let error = runtime
                .block_on(install::transfer(
                    &client,
                    &package,
                    &root.path().join("package"),
                    &AtomicBool::new(false),
                    0,
                    &mut |_, _| {},
                ))
                .unwrap_err();
            // If disk is severely exhausted, neither this test nor a real transfer will reach HTTP.
            assert_eq!(diagnose_transfer(&error), expected, "{error:?}");
            worker.join().unwrap();
        }
    }
    #[test]
    fn tracks_import_interrupted_before_identity_is_trusted() {
        let dir = tempfile::tempdir().unwrap();
        begin_unverified_import(dir.path()).unwrap();
        let result = check_interrupted_transfer(dir.path()).unwrap().unwrap();
        assert_eq!(result.checkpoint.operation, MaintenanceOperation::Import);
        assert_eq!(result.current, InstallCondition::Missing);
        assert!(!result.activated_target);
    }

}
