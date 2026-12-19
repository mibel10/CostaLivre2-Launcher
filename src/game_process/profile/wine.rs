//! The helper runs in the same Wine/Proton prefix and holds FileStream.Lock,
//! exactly as the actual PE player does (including old external players).
//! No process/PID or native flock is treated as proof of a Windows lock.
use crate::{compat::{self, Runner}, install};
use anyhow::{Context, Result, bail, ensure};
use std::{fs::{self, File, OpenOptions}, io::{self, Read}, path::{Path, PathBuf},
    process::{Child, Stdio}, sync::{Arc, atomic::{AtomicBool, Ordering}}, thread, time::{Duration, Instant, SystemTime}};

const FLAG: &str = "--cl2-profile-lease-v2";
const CAPABILITY: &[u8] = b"cl2-profile-lease-v2";

#[derive(Debug)]
struct PlayerBusy;
impl std::fmt::Display for PlayerBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("player ainda possui a trava Windows do perfil") }
}
impl std::error::Error for PlayerBusy {}

#[derive(Debug)]
struct NeedsStaged;
impl std::fmt::Display for NeedsStaged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("não há helper Windows v2 autenticado; prepare uma release compatível")
    }
}
impl std::error::Error for NeedsStaged {}

pub(super) fn busy(error: &anyhow::Error) -> bool { error.is::<PlayerBusy>() }
pub(super) fn needs_staged(error: &anyhow::Error) -> bool { error.is::<NeedsStaged>() }

fn regular(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file(), "registro do lease redirecionado ou inválido");
    Ok(meta)
}

pub(super) fn supported(exe: &Path) -> bool {
    let Some(stem) = exe.file_stem().and_then(|s| s.to_str()) else { return false; };
    if !compat::uses_compat(exe) { return false; }
    let marker = exe.with_file_name(format!("{stem}_Data")).join("StreamingAssets/costa-profile-lease-v2.txt");
    if !regular(&marker).is_ok_and(|m| m.len() <= 64) { return false; }
    let mut data = Vec::new();
    File::open(marker).and_then(|f| f.take(65).read_to_end(&mut data)).is_ok()
        && data == CAPABILITY
}

fn choose_helper(root: &Path, staged: Option<&Path>) -> Result<PathBuf> {
    if let Some(exe) = staged {
        ensure!(supported(exe), "o pacote preparado não anuncia lease Windows v2");
        return Ok(exe.to_owned());
    }
    for version in [install::selected(root), install::previous(root)].into_iter().flatten() {
        let exe = install::executable_path(root, &version)?;
        if version.has_hash_inventory() && supported(&exe) {
            // The marker alone must not authorize executing a modified package.
            if install::verify_installed_full(root, &version).is_ok() { return Ok(exe); }
        }
    }
    Err(NeedsStaged.into())
}

fn proof(path: &Path, nonce: &str) -> Result<Option<String>> {
    match regular(path) {
        Ok(meta) => ensure!(meta.len() <= 80, "resposta de lease acima do limite"),
        Err(e) if e.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(81).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 80, "resposta de lease acima do limite");
    let text = std::str::from_utf8(&bytes)?;
    let (owner, status) = text.split_once(':').context("resposta de lease inválida")?;
    ensure!(owner == nonce && matches!(status, "held" | "busy" | "error"), "resposta de lease inválida ou de outro pedido");
    Ok(Some(status.to_owned()))
}

pub(super) struct Lease {
    request: PathBuf,
    response: PathBuf,
    alive: PathBuf,
    nonce: String,
    request_handle: Option<File>,
    child: Option<Child>,
    stop: Arc<AtomicBool>,
    heartbeat: Option<thread::JoinHandle<()>>,
}

impl Lease {
    pub(super) fn check(&self) -> Result<()> {
        ensure!(proof(&self.response, &self.nonce)?.as_deref() == Some("held"), "o helper perdeu o lease Windows");
        let alive = regular(&self.alive)?;
        ensure!(alive.modified()?.elapsed().is_ok_and(|age| age < Duration::from_secs(4)),
            "o helper Windows parou de confirmar a posse do perfil; operação interrompida");
        Ok(())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // Remove only a request we reserved. The actual helper also quits if
        // this heartbeat stops (launcher crash), not when a runtime PID changes.
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.heartbeat.take() { let _ = handle.join(); }
        self.request_handle.take();
        let _ = fs::remove_file(&self.request);
        if let Some(child) = &mut self.child {
            let until = Instant::now() + Duration::from_secs(3);
            loop {
                if child.try_wait().is_ok_and(|s| s.is_some()) { break; }
                if Instant::now() >= until { let _ = child.kill(); let _ = child.wait(); break; }
                thread::sleep(Duration::from_millis(25));
            }
        }
        let _ = fs::remove_file(&self.response);
        // Helper owns/deletes .alive. Never unlink an inode it is still opening.
    }
}

fn acquire_one(root: &Path, bridge: &Path, runner: Runner, exe: &Path) -> Result<Lease> {
    let folder = bridge.join("social");
    match fs::create_dir(&folder) {
        Ok(()) => {},
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
        Err(e) => return Err(e.into()),
    }
    ensure!(fs::symlink_metadata(&folder)?.file_type().is_dir(), "ponte do helper redirecionada");
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("gerar pedido de lease: {e}"))?;
    let nonce = hex::encode(random);
    let request = folder.join(format!("lease-{nonce}.req"));
    let response = folder.join(format!("lease-{nonce}.result"));
    let alive = folder.join(format!("lease-{nonce}.alive"));
    ensure!(fs::symlink_metadata(&response).is_err() && fs::symlink_metadata(&alive).is_err(), "colisão de pedido de lease");
    let request_handle = OpenOptions::new().create_new(true).read(true).write(true).open(&request)?;
    let heartbeat_file = request_handle.try_clone()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let heartbeat = thread::spawn(move || {
        while !stop_thread.load(Ordering::Acquire) {
            if heartbeat_file.set_times(std::fs::FileTimes::new().set_modified(SystemTime::now())).is_err() { break; }
            thread::sleep(Duration::from_millis(250));
        }
    });
    let mut lease = Lease { request, response, alive, nonce, request_handle: Some(request_handle), child: None,
        stop, heartbeat: Some(heartbeat) };
    let mut command = compat::linux::command_for_runner(root, exe, runner)?;
    // Same runner + same prefix; the PE resolves LocalApplicationData natively.
    // A native Unix path is never passed as a Windows profile override.
    command.args(["-batchmode", "-nographics", "-logFile", "-", FLAG, &lease.nonce])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    lease.child = Some(command.spawn().context("não consegui iniciar o guard Windows no runtime escolhido")?);
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        match proof(&lease.response, &lease.nonce)?.as_deref() {
            Some("held") => { lease.check()?; return Ok(lease); },
            Some("busy") => return Err(anyhow::Error::new(PlayerBusy)
                .context(format!("feche o jogo: o prefixo {} ainda retém o lock Windows", runner.label()))),
            Some(_) => bail!("o helper não conseguiu garantir o lock Windows do prefixo"),
            None => {},
        }
        // A successful wrapper may detach before the PE writes its response;
        // an explicit launch failure cannot be confused with an idle profile.
        if let Some(status) = lease.child.as_mut().context("helper Windows não iniciou")?.try_wait()?
            && !status.success()
        {
            bail!("o helper Windows encerrou sem comprovar a trava ({status})");
        }
        ensure!(Instant::now() < until, "o helper Windows não provou o lease a tempo; nada foi autorizado");
        thread::sleep(Duration::from_millis(25));
    }
}

pub(super) fn acquire(root: &Path, staged: Option<&Path>, all_runtimes: bool, allow_uninitialized: bool) -> Result<Vec<Lease>> {
    let mut leases = Vec::new();
    let runners = if all_runtimes { vec![Runner::Wine, Runner::Proton] }
        else { vec![compat::selected_runner(root)?] };
    // Verify the same executable once even when leasing both prefixes.
    let mut helper = None;
    for runner in runners {
        let found = if allow_uninitialized {
            match compat::linux::classify_bridge(root, runner)? {
                compat::linux::Bridge::Ready(path) => Some(path),
                _ => None,
            }
        } else { compat::linux::existing_bridge(root, runner)? };
        let Some(bridge) = found else { continue; };
        let exe = match &helper {
            Some(exe) => exe,
            None => helper.insert(choose_helper(root, staged)?),
        };
        leases.push(acquire_one(root, &bridge, runner, exe).with_context(|| format!(
            "não consegui confirmar a trava do perfil {}; restaure o runtime correspondente se foi removido", runner.label()
        ))?);
    }
    Ok(leases)
}

pub(super) fn probe(root: &Path) -> Result<bool> {
    let mut leases = match acquire(root, None, false, false) {
        Ok(leases) => leases,
        Err(error) if busy(&error) => return Ok(true),
        Err(error) => return Err(error),
    };
    for lease in &leases { lease.check()?; }
    leases.clear();
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_nonce_busy_and_oversized_responses_cannot_authorize_maintenance() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("response");
        assert!(proof(&path, "nonce").unwrap().is_none());
        fs::write(&path, b"wrong:held").unwrap();
        assert!(proof(&path, "nonce").is_err());
        fs::write(&path, b"nonce:busy").unwrap();
        assert_eq!(proof(&path, "nonce").unwrap().as_deref(), Some("busy"));
        fs::write(&path, [b'x'; 81]).unwrap();
        assert!(proof(&path, "nonce").is_err());
    }

    #[test]
    fn old_build_is_never_started_with_an_unrecognized_helper_flag() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("CostaLivre2.exe");
        fs::write(&exe, b"fixture").unwrap();
        assert!(!supported(&exe));
        assert!(choose_helper(root.path(), Some(&exe)).is_err());
        // No prefix: first install has nothing mutable in Wine to lease.
        assert!(acquire(root.path(), None, true, false).unwrap().is_empty());
        fs::create_dir_all(root.path().join("wine-prefix/drive_c/users/user/AppData/Local/CostaLivre2Launcher")).unwrap();
        // Existing unprovable prefix is fail-closed, not a fallback to flock/PID.
        assert!(acquire(root.path(), None, true, false).is_err());
    }

    #[test]
    fn busy_from_the_exact_windows_lock_is_a_running_game_not_an_io_error() {
        let mut error = anyhow::Error::new(PlayerBusy).context("prefix Wine");
        assert!(error.chain().any(|cause| cause.downcast_ref::<PlayerBusy>().is_some()));
        error = anyhow::anyhow!("permission denied");
        assert!(!error.chain().any(|cause| cause.downcast_ref::<PlayerBusy>().is_some()));
    }
}
