//! Remember positive corruption evidence across checkpoint cleanup/restarts.
//! Only a full verification clears a generation; runtime availability is separate.
use crate::install::{self, Installed};
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, io::{self, Read, Write}, path::Path, sync::atomic::{AtomicBool, Ordering}};

const RECORD: &str = "confirmed-damage-v1.json";

fn key(version: &Installed) -> String {
    let mut sha = Sha256::new();
    sha.update(version.asset_id.to_le_bytes());
    sha.update(version.directory.as_bytes());
    sha.update([0]);
    sha.update(version.executable.as_os_str().as_encoded_bytes());
    hex::encode(sha.finalize())
}

fn read(root: &Path) -> Result<BTreeSet<String>> {
    let path = root.join(RECORD);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(e.into()),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, "registro de integridade redirecionado");
    }
    ensure!(meta.is_file() && meta.len() <= 128 * 1024, "registro de integridade inválido");
    let mut data = Vec::new();
    fs::File::open(path)?.take(128 * 1024 + 1).read_to_end(&mut data)?;
    ensure!(data.len() <= 128 * 1024, "registro de integridade inválido");
    let entries: BTreeSet<String> = serde_json::from_slice(&data)?;
    ensure!(entries.len() <= 1024 && entries.iter().all(|s| s.len() == 64
        && s.bytes().all(|b| b.is_ascii_hexdigit())), "registro de integridade inválido");
    Ok(entries)
}

fn write(root: &Path, entries: &BTreeSet<String>) -> Result<()> {
    ensure!(entries.len() <= 1024, "registro de integridade atingiu o limite");
    let mut temp = tempfile::NamedTempFile::new_in(root)?;
    temp.write_all(&serde_json::to_vec(entries)?)?;
    temp.as_file().sync_all()?;
    temp.persist(root.join(RECORD))?;
    install::sync_dir(root)
}

pub fn mark(root: &Path, version: &Installed) -> Result<()> {
    let mut entries = read(root)?;
    entries.insert(key(version));
    write(root, &entries)
}

pub fn blocked(root: &Path, version: &Installed) -> Result<bool> { Ok(read(root)?.contains(&key(version))) }

pub(crate) fn check_record(root: &Path) -> Result<()> {
    use anyhow::Context;
    read(root).map(|_| ()).context(crate::launcher_reliability::TransferDiagnosis::IntegrityRecord)
}

pub fn ensure_launchable(root: &Path, version: &Installed) -> Result<()> {
    ensure!(!blocked(root, version)?, "esta instalação falhou na verificação completa; use Reparar ou Verificar prontidão antes de jogar");
    Ok(())
}

/// Caller retains a profile lease; no weaker readiness/size check can clear this.
pub fn verify_and_clear(root: &Path, version: &Installed) -> Result<()> {
    verify_and_clear_checked(root, version, || Ok(()))
}

/// A lost lease or an I/O/permission error is NOT evidence of corrupt bytes.
/// Only failed file validation (including missing files) persists new damage.
pub fn verify_and_clear_checked(root: &Path, version: &Installed, validate_lease: impl Fn() -> Result<()>) -> Result<()> {
    validate_lease()?;
    let result = install::verify_installed_full(root, version);
    validate_lease()?;
    if let Err(error) = result {
        if !error.chain().any(|cause| cause.downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() != io::ErrorKind::NotFound)) {
            mark(root, version)?;
        }
        return Err(error);
    }
    clear(root, version)
}

/// With the caller holding the same profile lease throughout the scan, an
/// intact estimate already performed a full hash pass. Do not read every same
/// byte again just to remove the damage record.
pub fn estimate_repair_checked(root: &Path, version: &Installed, candidate: &crate::release::Candidate,
    cancel: &AtomicBool, lease: &super::profile::Lease) -> Result<Option<install::RepairEstimate>>
{
    ensure!(lease.library().covers(root), "trava de outra instalação");
    lease.check()?;
    let result = install::repair_estimate(root, version, candidate, cancel);
    lease.check()?;
    ensure!(!cancel.load(Ordering::Relaxed), "reparo cancelado");
    if result.is_some_and(|estimate| estimate.files == 0) { clear(root, version)?; }
    Ok(result)
}

fn clear(root: &Path, version: &Installed) -> Result<()> {
    let mut entries = read(root)?;
    if entries.remove(&key(version)) { write(root, &entries)?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn same_size_corruption_blocks_all_spawn_paths_across_restart_until_full_repair() {
        let root = tempfile::tempdir().unwrap();
        let payload = root.path().join("versions/fixture");
        fs::create_dir_all(payload.join("CostaLivre2_Data")).unwrap();
        let mut entries = Vec::new();
        for name in ["CostaLivre2.exe", "UnityPlayer.dll", "CostaLivre2_Data/globalgamemanagers"] {
            fs::write(payload.join(name), b"data").unwrap();
            entries.push(json!({"path":name,"size":4,"sha256":hex::encode(Sha256::digest(b"data"))}));
        }
        fs::write(payload.join(".cl2-inventory-v1.json"), serde_json::to_vec(&entries).unwrap()).unwrap();
        let version: Installed = serde_json::from_value(json!({"tag":"v1","asset_id":1,
            "directory":"fixture","executable":"CostaLivre2.exe","published":"","inventory_version":1})).unwrap();
        fs::write(payload.join("UnityPlayer.dll"), b"evil").unwrap();
        assert!(install::verify_installed(root.path(), &version).is_ok()); // old shallow check
        mark(root.path(), &version).unwrap();
        let reopened: Installed = serde_json::from_slice(&serde_json::to_vec(&version).unwrap()).unwrap();
        let mut spawned = false;
        let result = ensure_launchable(root.path(), &reopened).map(|()| spawned = true);
        assert!(result.is_err() && !spawned);
        assert!(verify_and_clear(root.path(), &reopened).is_err());
        assert!(blocked(root.path(), &reopened).unwrap());
        let mut other = version.clone();
        other.directory = "verified-new-generation".into();
        assert!(!blocked(root.path(), &other).unwrap());
        assert!(blocked(root.path(), &version).unwrap()); // rollback still protected
        fs::write(payload.join("UnityPlayer.dll"), b"data").unwrap();
        verify_and_clear(root.path(), &version).unwrap();
        assert!(ensure_launchable(root.path(), &version).is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn inaccessible_essential_file_is_not_recorded_as_damage() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let payload = root.path().join("versions/fixture");
        let data = payload.join("CostaLivre2_Data");
        fs::create_dir_all(&data).unwrap();
        fs::write(payload.join("CostaLivre2.exe"), b"launcher fixture").unwrap();
        fs::write(payload.join("UnityPlayer.dll"), b"runtime fixture").unwrap();
        let essentials = data.join("globalgamemanagers");
        fs::write(&essentials, b"data fixture").unwrap();
        let version: Installed = serde_json::from_value(json!({
            "tag":"v1","asset_id":1,"directory":"fixture","executable":"CostaLivre2.exe","published":""
        })).unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o000)).unwrap();
        let denied = fs::metadata(&essentials).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
        let result = verify_and_clear(root.path(), &version);
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
        if denied {
            let err = result.unwrap_err();
            assert!(err.chain().any(|cause| cause.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied)));
            assert!(!blocked(root.path(), &version).unwrap());
        }
        fs::remove_file(essentials).unwrap();
        assert!(verify_and_clear(root.path(), &version).is_err());
        assert!(blocked(root.path(), &version).unwrap());
    }

    #[test]
    fn failure_to_obtain_profile_evidence_never_records_corruption() {
        let root = tempfile::tempdir().unwrap();
        let version: Installed = serde_json::from_value(json!({"tag":"v1","asset_id":1,
            "directory":"fixture","executable":"CostaLivre2.exe","published":""})).unwrap();
        assert!(verify_and_clear_checked(root.path(), &version,
            || Err(io::Error::from(io::ErrorKind::PermissionDenied).into())).is_err());
        assert!(!blocked(root.path(), &version).unwrap());
    }
}
