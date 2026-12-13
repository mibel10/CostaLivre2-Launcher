//! Local opt-in handoff: never turn a URI into an executable, network endpoint or shell command.
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io::{Read, Write}, path::Path, time::{SystemTime, UNIX_EPOCH}};

pub const SCHEME: &str = "costalivre2://join/";
pub const HANDOFF_FLAG: &str = "--cl2-join-room";
pub const RELEASE_FLAG: &str = "--cl2-release-tag";
const PENDING: &str = "pending-room-invite.json";
const MAX_LIFETIME: u64 = 60 * 60;
const MAX_INPUT: usize = 220;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Pending {
    pub code: String,
    pub tag: String,
    pub expires: u64,
}
pub fn utc() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }

pub fn valid_tag(tag: &str) -> bool {
    (1..=64).contains(&tag.len()) && tag.as_bytes()[0].is_ascii_alphanumeric() &&
        tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}
impl Pending {
    fn validate(&self, now: u64) -> Result<()> {
        let Some(code) = self.code.strip_prefix("CL2M-") else { bail!("O convite não é de uma sala Unity Relay."); };
        ensure!((4..=32).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()), "Código de sala inválido.");
        ensure!(valid_tag(&self.tag), "Versão inválida no convite.");
        ensure!(now < self.expires, "Este link de convite expirou.");
        ensure!(self.expires - now <= MAX_LIFETIME, "O prazo do convite é inválido.");
        Ok(())
    }
    pub fn parse(text: &str, now: u64) -> Result<Self> {
        let text = text.trim();
        ensure!(text.len() <= MAX_INPUT, "O link de convite excede o tamanho permitido.");
        let Some((code, query)) = text.strip_prefix(SCHEME).and_then(|s| s.split_once("?tag=")) else {
            bail!("Cole um link costalivre2://join/ gerado pelo jogo.");
        };
        let Some((tag, expires)) = query.split_once("&until=") else { bail!("Link de convite incompleto."); };
        ensure!((1..=11).contains(&expires.len()) && expires.bytes().all(|b| b.is_ascii_digit()), "O prazo do convite é inválido.");
        let pending = Self { code: code.to_owned(), tag: tag.to_owned(), expires: expires.parse()? };
        pending.validate(now)?;
        Ok(pending)
    }
}
fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 { return false; }
        }
        m.file_type().is_file()
    })
}
fn mailbox_lock(root: &Path) -> Result<fs::File> {
    fs::create_dir_all(root)?;
    let metadata = fs::symlink_metadata(root)?;
    ensure!(metadata.is_dir() && !metadata.file_type().is_symlink(), "A pasta do launcher foi redirecionada.");
    let mut open = fs::OpenOptions::new();
    open.read(true).write(true).create(true).truncate(false);
    #[cfg(target_os = "linux")]
    { use std::os::unix::fs::OpenOptionsExt as _; open.mode(0o600).custom_flags(0o400000 | 0o4000); }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
        ensure!(metadata.file_attributes() & 0x400 == 0, "A pasta do launcher foi redirecionada.");
        open.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = open.open(root.join("room-invite.lock"))?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file() && !metadata.file_type().is_symlink(), "A caixa de convites foi redirecionada.");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        ensure!(metadata.file_attributes() & 0x400 == 0, "A caixa de convites foi redirecionada.");
    }
    fs2::FileExt::try_lock_exclusive(&file)?;
    Ok(file)
}
pub fn store(root: &Path, invite: &Pending) -> Result<()> {
    invite.validate(utc())?;
    let _lock = mailbox_lock(root)?;
    write_pending(root, invite)
}
fn write_pending(root: &Path, invite: &Pending) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(&serde_json::to_vec(invite)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(root.join(PENDING))?;
    Ok(())
}
pub fn load(root: &Path) -> Option<Pending> {
    let path = root.join(PENDING);
    if !regular(&path) { return None; }
    let mut data = Vec::new();
    fs::File::open(path).ok()?.take(513).read_to_end(&mut data).ok()?;
    if data.len() > 512 { return None; }
    let invite: Pending = serde_json::from_slice(&data).ok()?;
    invite.validate(utc()).ok()?;
    Some(invite)
}
/// Consumes or declines one local handoff without discarding a newer invite.
pub fn clear_if_current(root: &Path, expected: &Pending) -> Result<bool> {
    let _lock = mailbox_lock(root)?;
    if load(root).as_ref() != Some(expected) { return Ok(false); }
    fs::remove_file(root.join(PENDING))?;
    Ok(true)
}
/// Atomically claim the displayed local handoff. Only process creation, not joining
/// the online session, can be confirmed by this launcher boundary.
pub fn consume_for_launch<T>(root: &Path, expected: &Pending, launch: impl FnOnce() -> Result<T>) -> Result<T> {
    let _lock = mailbox_lock(root)?;
    ensure!(load(root).as_ref() == Some(expected), "O convite mudou ou expirou. Confirme o convite atualmente visível.");
    fs::remove_file(root.join(PENDING))?;
    match launch() {
        Ok(child) => Ok(child),
        Err(err) => {
            if expected.validate(utc()).is_ok() && write_pending(root, expected).is_err() {
                return Err(err.context("A abertura falhou e o convite local não pôde ser restaurado. Cole o link novamente."));
            }
            Err(err)
        }
    }
}
pub fn game_supports(exe: &Path) -> bool {
    let Some(stem) = exe.file_stem().and_then(|x| x.to_str()) else { return false; };
    let marker = exe.with_file_name(format!("{stem}_Data")).join("StreamingAssets/costa-launcher-join-v1.txt");
    if !regular(&marker) { return false; }
    let mut bytes = Vec::new();
    fs::File::open(marker).and_then(|f| f.take(32).read_to_end(&mut bytes)).is_ok() &&
        std::str::from_utf8(&bytes).is_ok_and(|s| s.trim() == "cl2m-join-v1")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_literals_in_the_fixed_scheme_are_accepted() {
        let good = "costalivre2://join/CL2M-QKAB42?tag=v1.0-beta&until=101";
        assert!(Pending::parse(good, 100).is_ok());
        for bad in [good.replace("CL2M-", "CL2M-%2f"), good.replace("?tag=", "/?tag="),
                    good.replace("v1.0-beta", "--evil"), good.replace("101", "10900"),
                    good.replace("101", "100"), good.replace("101", "101&other=yes"),
                    good.replace("costalivre2://", "https://"), good.replace("CL2M-QKAB42", "CL2M-QK AB42")] {
            assert!(Pending::parse(&bad, 100).is_err(), "{bad}");
        }
    }
    #[test]
    fn pending_survives_restart_and_uses_exact_tag() {
        let root = tempfile::tempdir().unwrap();
        let invite = Pending { code: "CL2M-QKAB42".into(), tag: "v1.0-beta".into(), expires: utc() + 100 };
        store(root.path(), &invite).unwrap();
        let reopened = load(root.path()).unwrap();
        assert_eq!(reopened, invite);
        assert_ne!(reopened.tag, "v1.1-beta");
        let replacement = Pending { code: "CL2M-NEW123".into(), ..invite.clone() };
        store(root.path(), &replacement).unwrap();
        assert!(!clear_if_current(root.path(), &invite).unwrap());
        assert_eq!(load(root.path()), Some(replacement.clone()));
        assert!(clear_if_current(root.path(), &replacement).unwrap());
        assert!(!clear_if_current(root.path(), &replacement).unwrap());
        assert!(load(root.path()).is_none());
    }

    #[test]
    fn claiming_invite_is_one_shot_and_failed_spawn_restores_it() {
        let root = tempfile::tempdir().unwrap();
        let pending = Pending { code: "CL2M-CORTE".into(), tag: "v1.0".into(), expires: utc() + 60 };
        store(root.path(), &pending).unwrap();
        assert!(consume_for_launch::<()>(root.path(), &pending, || anyhow::bail!("falha do processo")).is_err());
        assert_eq!(load(root.path()), Some(pending.clone()));
        assert_eq!(consume_for_launch(root.path(), &pending, || Ok(3)).unwrap(), 3);
        assert!(consume_for_launch::<()>(root.path(), &pending, || panic!("reabriu um link consumido")).is_err());
    }
}
