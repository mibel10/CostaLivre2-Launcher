//! Profile/IPC identity is independent of the selected package library.
//! Native players use the stable anchor's native file lock. For Wine/Proton,
//! a capability-checked player helper retains the WINDOWS lock inside that
//! prefix. No global port or flock/LockFile equivalence is assumed.
#[cfg(target_os = "linux")]
mod wine;
use crate::install;
use anyhow::{Context, Result, ensure};
use std::{fs::{self, File, OpenOptions}, io, path::{Path, PathBuf}};

#[cfg(not(test))]
pub fn anchor() -> PathBuf { install::default_root() }

#[cfg(test)]
pub fn anchor() -> PathBuf {
    static ROOT: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| tempfile::tempdir().unwrap()).path().to_owned()
}

#[cfg(test)]
pub(crate) fn test_serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return true; }
    }
    meta.file_type().is_symlink()
}

fn anchor_lock(anchor: &Path) -> Result<File> {
    fs::create_dir_all(anchor)?;
    ensure!(!redirected(&fs::symlink_metadata(anchor)?), "âncora do perfil redirecionada");
    let path = anchor.join("game.lock");
    match fs::symlink_metadata(&path) {
        Ok(m) => ensure!(m.is_file() && !redirected(&m), "trava do perfil redirecionada"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {},
        Err(e) => return Err(e.into()),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x20000); // O_NOFOLLOW
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    ensure!(opened.is_file() && !redirected(&opened), "trava do perfil redirecionada");
    fs2::FileExt::try_lock_exclusive(&file).context("o perfil está em uso na âncora original")?;
    Ok(file)
}

/// Supplementary guard for a library API which acquires its own game.lock.
/// Do not nest this with lease_library or another Guard (the leases are exclusive).
pub struct Guard {
    anchor: Option<File>,
    #[cfg(target_os = "linux")]
    _helpers: Vec<wine::Lease>,
}
impl Guard {
    pub fn check(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        for helper in &self._helpers { helper.check()?; }
        Ok(())
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(file) = &self.anchor { let _ = fs2::FileExt::unlock(file); }
    }
}

#[derive(Clone, Copy)]
enum CompatScope { Active, SelectedForTarget, All, Switch }

fn guard_at(anchor: &Path, library: &Path, helper: Option<&Path>, scope: CompatScope) -> Result<Guard> {
    let same = anchor == library || anchor.canonicalize().ok()
        .is_some_and(|p| library.canonicalize().ok() == Some(p));
    #[cfg(target_os = "linux")]
    let compat = install::selected(library).as_ref()
        .is_some_and(|version| crate::compat::uses_compat(&version.executable));
    #[cfg(target_os = "linux")]
    let helpers = match scope {
        CompatScope::Active if !compat => Vec::new(),
        CompatScope::Active | CompatScope::SelectedForTarget =>
            wine::acquire(library, helper, false, false)?,
        CompatScope::All => wine::acquire(library, helper, true, false)?,
        // Editing the selector does not access either prefix's game payload or
        // saves. Still prove each initialized Windows profile is idle first.
        CompatScope::Switch => wine::acquire(library, helper, true, true)?,
    };
    let anchor = if same { None } else { Some(anchor_lock(anchor)?) };
    let _ = (helper, scope);
    Ok(Guard { anchor, #[cfg(target_os = "linux")] _helpers: helpers })
}

pub fn guard(library: &Path) -> Result<Guard> { guard_with_executable(library, None) }

/// `helper` may identify an authenticated staged v2 player before first upgrade
/// of a legacy library. Caller must retain the staged payload for this Guard's
/// entire lifetime. It is NOT an arbitrary user-supplied executable.
pub fn guard_with_executable(library: &Path, helper: Option<&Path>) -> Result<Guard> {
    guard_at(&anchor(), library, helper, CompatScope::Active)
}

// Release native library lock before releasing the supplemental profile leases.
pub struct Lease { library: install::ProfileLease, _guard: Guard }
impl Lease {
    /// Retains the exact library lease required by install's activation API.
    pub fn library(&self) -> &install::ProfileLease { &self.library }
    pub fn check(&self) -> Result<()> { self._guard.check() }
}

/// Only for a second copy destination while the caller already retains the
/// stable-anchor lease. Do not try to recursively acquire that native anchor.
pub fn lease_copy_target(library: &Path) -> Result<Lease> {
    let guard = guard_at(library, library, None, CompatScope::All)?;
    let library = install::lease_profile(library)?;
    Ok(Lease { library, _guard: guard })
}

pub fn lease_library(library: &Path) -> Result<Lease> {
    lease_library_with_executable(library, None)
}

pub fn lease_library_with_executable(library: &Path, helper: Option<&Path>) -> Result<Lease> {
    let guard = guard_with_executable(library, helper)?;
    let library = install::lease_profile(library)?;
    Ok(Lease { _guard: guard, library })
}

pub(crate) fn lease_runtime_switch(library: &Path) -> Result<Lease> {
    let guard = guard_at(&anchor(), library, None, CompatScope::Switch)?;
    let library = install::lease_profile(library)?;
    Ok(Lease { _guard: guard, library })
}

/// Also guard the selected Windows prefix when the installed version is native
/// but the version about to be restored will use that prefix.
pub fn lease_for_compat_target(library: &Path) -> Result<Lease> {
    lease_for_activation(library, true, None)
}

pub fn lease_for_activation(library: &Path, compat_target: bool, helper: Option<&Path>) -> Result<Lease> {
    let scope = if compat_target { CompatScope::SelectedForTarget } else { CompatScope::Active };
    let guard = guard_at(&anchor(), library, helper, scope)?;
    let library = install::lease_profile(library)?;
    Ok(Lease { _guard: guard, library })
}

pub fn waiting_for_windows_profile(error: &anyhow::Error) -> bool {
    #[cfg(target_os = "linux")]
    { wine::busy(error) }
    #[cfg(not(target_os = "linux"))]
    { let _ = error; false }
}

pub fn windows_helper_required(error: &anyhow::Error) -> bool {
    #[cfg(target_os = "linux")]
    { wine::needs_staged(error) }
    #[cfg(not(target_os = "linux"))]
    { let _ = error; false }
}

/// Guard every existing compat prefix (Wine and Proton), used before backing up
/// both profiles, uninstalling, or relocating the complete library.
pub fn lease_all_library(library: &Path) -> Result<Lease> {
    let guard = guard_at(&anchor(), library, None, CompatScope::All)?;
    let library = install::lease_profile(library)?;
    Ok(Lease { library, _guard: guard })
}

fn probe_at(anchor: &Path, library: &Path) -> Result<bool> {
    Ok(install::probe_game_profile(anchor)? || anchor != library && install::probe_game_profile(library)?)
}

/// Cheap native hint, NOT authorization for maintenance in a Wine prefix. Every
/// destructive caller must acquire guard/lease_library (the Windows helper).
pub fn probe(library: &Path) -> Result<bool> { probe_at(&anchor(), library) }

/// Launch preflight for a compat install. A capable helper can prove the
/// actual Windows lock without trusting a wrapper PID. Legacy profiles without
/// the marker remain launchable for compatibility, but are never accepted by
/// destructive guards/leases.
pub fn probe_for_launch(library: &Path) -> Result<bool> {
    probe_compat(library, true)
}

/// A best-effort status hint. Uninitialized prefixes cannot have granted
/// the modern game its Windows lock, but any maintenance must still use
/// the strict profile lease rather than this estimate.
pub fn probe_detached(library: &Path) -> Result<bool> {
    probe_compat(library, true)
}

fn probe_compat(library: &Path, allow_player_bootstrap: bool) -> Result<bool> {
    #[cfg(target_os = "linux")]
    if let Some(version) = install::selected(library)
        && crate::compat::uses_compat(&version.executable)
        && wine::supported(&install::executable_path(library, &version)?)
    {
        if allow_player_bootstrap {
            // A launch can enter Unity's own native profile-lock startup to
            // finish initializing a prefix. Maintenance never uses this hint.
            let runner = crate::compat::selected_runner(library)?;
            if matches!(crate::compat::linux::classify_bridge(library, runner)?,
                crate::compat::linux::Bridge::NotInitialized)
            {
                return Ok(probe(library)? || crate::game_process::running(library)?);
            }
        }
        return wine::probe(library);
    }
    let _ = allow_player_bootstrap;
    Ok(probe(library)? || crate::game_process::running(library)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_profile_anchors_are_not_globally_serialized() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        let first = guard_at(a.path(), library.path(), None, CompatScope::Active).unwrap();
        let second = guard_at(b.path(), library.path(), None, CompatScope::Active).unwrap();
        assert!(install::lease_profile(a.path()).is_err());
        assert!(install::lease_profile(b.path()).is_err());
        drop((first, second));
        assert!(install::lease_profile(a.path()).is_ok());
        assert!(install::lease_profile(b.path()).is_ok());
    }

    #[test]
    fn relocated_library_still_respects_and_retains_the_native_anchor_lock() {
        let anchor = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        let legacy_player = install::lease_profile(anchor.path()).unwrap();
        assert!(probe_at(anchor.path(), library.path()).unwrap());
        assert!(guard_at(anchor.path(), library.path(), None, CompatScope::Active).is_err());
        drop(legacy_player);
        let maintenance = guard_at(anchor.path(), library.path(), None, CompatScope::Active).unwrap();
        assert!(install::lease_profile(anchor.path()).is_err());
        drop(maintenance);
        assert!(install::lease_profile(anchor.path()).is_ok());
    }
}
