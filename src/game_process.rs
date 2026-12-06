//! Re-adopt the launcher-managed child after restarting the launcher.
//! New players also hold the shared game.lock, including externally started games.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

const MARKER: &str = "game-process.json";
#[derive(Serialize, Deserialize)]
struct ManagedGame {
    pid: u32,
    executable: PathBuf,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    compat_start: Option<(String, u64)>,
}

pub fn record(root: &Path, pid: u32, executable: &Path) -> Result<()> {
    let executable = fs::canonicalize(executable)?;
    anyhow::ensure!(
        executable.starts_with(fs::canonicalize(root.join("versions"))?),
        "executável fora da instalação"
    );
    let temp = tempfile::NamedTempFile::new_in(root)?;
    #[cfg(target_os = "linux")]
    let compat_start = if crate::compat::uses_compat(&executable) {
        Some(process_start(pid)?.context("o runtime de compatibilidade já encerrou")?)
    } else {
        None
    };
    serde_json::to_writer(temp.as_file(), &ManagedGame {
        pid, executable,
        #[cfg(target_os = "linux")]
        compat_start,
    })?;
    temp.persist(root.join(MARKER))?;
    Ok(())
}

fn marker(root: &Path) -> Result<Option<ManagedGame>> {
    let path = root.join(MARKER);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !meta.is_file() || meta.len() > 8192 {
        return Ok(None);
    }
    let contents = match fs::read(&path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("não consegui ler o registro de execução"),
    };
    let Ok(game) = serde_json::from_slice::<ManagedGame>(&contents) else {
        // The profile lease remains authoritative for current Unity builds.
        // This auxiliary marker is only a restart hint for legacy builds.
        return Ok(None);
    };
    let versions = fs::canonicalize(root.join("versions"))?;
    if game.pid == 0 || !game.executable.starts_with(versions) {
        return Ok(None);
    }
    Ok(Some(game))
}

pub fn running(root: &Path) -> Result<bool> {
    let Some(game) = marker(root)? else {
        return Ok(false);
    };
    // Wine/umu are the spawned process, not the PE executable from the ZIP.
    // Match both the boot and the kernel start time instead of trusting the PID.
    #[cfg(target_os = "linux")]
    if crate::compat::uses_compat(&game.executable) {
        return Ok(game.compat_start.is_some() && process_start(game.pid)? == game.compat_start);
    }
    match executable_for(game.pid)? {
        Some(actual) => Ok(same_path(&actual, &game.executable)),
        None => Ok(false),
    }
}

pub fn clear(root: &Path, child: u32) {
    if marker(root).ok().flatten().is_some_and(|m| m.pid == child) {
        let _ = fs::remove_file(root.join(MARKER));
    }
}

#[cfg(not(windows))]
fn same_path(a: &Path, b: &Path) -> bool {
    a == b
}
#[cfg(windows)]
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .eq_ignore_ascii_case(b.to_string_lossy().trim_start_matches(r"\\?\"))
}

#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Result<Option<(String, u64)>> {
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("não consegui consultar o runtime de compatibilidade"),
    };
    // The comm field can contain spaces and parentheses. Everything after
    // the last closing parenthesis begins at field 3 (state).
    let mut fields = stat.rsplit_once(") ").context("registro de processo inválido")?.1.split_whitespace();
    if matches!(fields.next(), Some("Z" | "X")) {
        return Ok(None);
    }
    let ticks = fields.nth(18).context("hora de início ausente")?.parse()?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    Ok(Some((boot.trim().to_owned(), ticks)))
}

#[cfg(target_os = "linux")]
fn executable_for(pid: u32) -> Result<Option<PathBuf>> {
    match fs::read_link(format!("/proc/{pid}/exe")) {
        Ok(exe) => Ok(Some(exe)),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied) => Ok(None),
        Err(e) => Err(e).context("não consegui consultar a instância anterior"),
    }
}

#[cfg(windows)]
fn executable_for(pid: u32) -> Result<Option<PathBuf>> {
    use std::{
        ffi::{OsString, c_void},
        os::windows::ffi::OsStringExt,
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, id: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(
            handle: *mut c_void,
            flags: u32,
            text: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    let process = unsafe { OpenProcess(0x1000, 0, pid) }; // PROCESS_QUERY_LIMITED_INFORMATION
    if process.is_null() {
        let error = std::io::Error::last_os_error();
        // A recycled PID can belong to a protected unrelated process. This
        // hint alone cannot prove that the game is running; game.lock is
        // authoritative for current builds and the child handle while attached.
        return if error.raw_os_error() == Some(87) || error.kind() == std::io::ErrorKind::PermissionDenied {
            Ok(None)
        } else {
            Err(error).context("não consegui consultar a instância anterior")
        };
    }
    let mut data = vec![0u16; 32768];
    let mut length = data.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, data.as_mut_ptr(), &mut length) };
    let error = if ok == 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    unsafe { CloseHandle(process) };
    if let Some(e) = error {
        if matches!(e.raw_os_error(), Some(6 | 87 | 1168)) {
            return Ok(None);
        }
        return Err(e).context("não consegui identificar o executável aberto");
    }
    Ok(Some(PathBuf::from(OsString::from_wide(
        &data[..length as usize],
    ))))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn invalid_restart_hint_does_not_lock_the_profile() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("versions")).unwrap();
        let path = root.path().join(MARKER);
        fs::write(&path, b"{partial write").unwrap();
        assert!(!running(root.path()).unwrap());
        fs::write(&path, vec![b' '; 8193]).unwrap();
        assert!(!running(root.path()).unwrap());
        fs::write(&path, br#"{"pid":0,"executable":"elsewhere"}"#).unwrap();
        assert!(!running(root.path()).unwrap());
        let _lease = crate::install::lease_profile(root.path()).unwrap();
        assert!(crate::install::probe_game_profile(root.path()).unwrap());
    }

    #[test]
    fn compat_process_reopens_with_start_identity_not_pe_path() {
        let root = tempfile::tempdir().unwrap();
        let versions = root.path().join("versions");
        fs::create_dir(&versions).unwrap();
        let executable = versions.join("Costa Livre 2.exe");
        fs::write(&executable, b"fixture").unwrap();
        let mut child = std::process::Command::new("/usr/bin/sleep").arg("10").spawn().unwrap();
        record(root.path(), child.id(), &executable).unwrap();
        assert!(running(root.path()).unwrap());
        let mut recorded = marker(root.path()).unwrap().unwrap();
        recorded.compat_start.as_mut().unwrap().1 += 1;
        fs::write(root.path().join(MARKER), serde_json::to_vec(&recorded).unwrap()).unwrap();
        assert!(!running(root.path()).unwrap());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!running(root.path()).unwrap());
    }

    #[test]
    fn identifies_the_same_process_without_trusting_pid_alone() {
        let root = tempfile::tempdir().unwrap();
        let versions = root.path().join("versions");
        fs::create_dir(&versions).unwrap();
        let exe = versions.join("sample");
        fs::copy("/usr/bin/sleep", &exe).unwrap();
        let mut attempts = 0;
        let mut child = loop {
            match std::process::Command::new(&exe).arg("15").spawn() {
                Ok(child) => break child,
                // A parallel test can briefly inherit the writing fd before exec.
                Err(e) if e.raw_os_error() == Some(26) && attempts < 10 => {
                    attempts += 1;
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                Err(e) => panic!("could not start test player: {e}"),
            }
        };
        record(root.path(), child.id(), &exe).unwrap();
        assert!(running(root.path()).unwrap());
        let unrelated = versions.join("not-the-same");
        fs::copy(&exe, &unrelated).unwrap();
        record(root.path(), child.id(), &unrelated).unwrap();
        assert!(!running(root.path()).unwrap());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!running(root.path()).unwrap());
        clear(root.path(), child.id());
        assert!(!root.path().join(MARKER).exists());
    }
}
