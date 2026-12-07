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
pub fn store(root: &Path, invite: &Pending) -> Result<()> {
    invite.validate(utc())?;
    fs::create_dir_all(root)?;
    ensure!(!fs::symlink_metadata(root)?.file_type().is_symlink(), "A pasta do launcher foi redirecionada.");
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
pub fn clear(root: &Path) -> Result<()> {
    match fs::remove_file(root.join(PENDING)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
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
        clear(root.path()).unwrap();
        assert!(load(root.path()).is_none());
    }
}
