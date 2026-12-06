//! Distribution of this application, not the game or its saves.
use anyhow::{Context, Result, bail, ensure};
use costa_livre_launcher::release;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::NamedTempFile;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const UPDATE_KEY: Option<&str> = option_env!("CL2_LAUNCHER_UPDATE_PUBLIC_KEY");
const RELEASES: &str = "https://github.com/mibel10/CostaLivre2-Launcher/releases";
const MAX_PACKAGE: u64 = 128 * 1024 * 1024;
#[cfg(windows)]
const PACKAGE: &str = "CostaLivre2-Launcher-Setup-x64.exe";
#[cfg(not(windows))]
const PACKAGE: &str = "CostaLivre2-Launcher-Linux-x64.AppImage";
#[cfg(windows)]
const FEED: &str = "launcher-windows-x64.json";
#[cfg(not(windows))]
const FEED: &str = "launcher-linux-x64.json";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: String,
    file: String,
    size: u64,
    sha256: String,
}

pub struct Prepared {
    pub version: String,
    package: NamedTempFile,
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

fn signed_manifest(raw: &[u8], sig: &str, key: &str) -> Result<Manifest> {
    let public: [u8; 32] = hex::decode(key.trim())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("chave de publicação inválida"))?;
    let key = VerifyingKey::from_bytes(&public)?;
    let sig = Signature::from_slice(&hex::decode(sig.trim())?)?;
    key.verify_strict(raw, &sig)
        .context("assinatura da atualização inválida")?;
    let m: Manifest = serde_json::from_slice(raw)?;
    version(&m.version)?;
    ensure!(
        m.file == PACKAGE
            && (4096..=MAX_PACKAGE).contains(&m.size)
            && m.sha256.len() == 64
            && hex::decode(&m.sha256).is_ok(),
        "arquivo da atualização inválido"
    );
    Ok(m)
}

fn bounded(r: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    r.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "resposta maior que o limite");
    Ok(data)
}

fn verify_copy(mut from: impl Read, mut to: impl Write, manifest: &Manifest) -> Result<()> {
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
    ensure!(
        total == manifest.size
            && hex::encode(hash.finalize()).eq_ignore_ascii_case(&manifest.sha256),
        "o pacote baixado não corresponde à assinatura"
    );
    Ok(())
}

pub fn configured() -> bool {
    UPDATE_KEY.is_some_and(|key| key.len() == 64 && hex::decode(key).is_ok())
}

pub fn prepare(root: &Path) -> Result<Option<Prepared>> {
    let key = UPDATE_KEY
        .filter(|_| configured())
        .context("Canal de atualização ainda não configurado")?;
    ensure!(
        updates_supported(),
        "instale o launcher pelo Setup ou abra pelo AppImage"
    );
    let net = release::client()?;
    let url = format!("{RELEASES}/latest/download/{FEED}");
    let data = net.get(&url).send()?;
    if data.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let raw = bounded(data.error_for_status()?, 8192)?;
    let sig = bounded(
        net.get(format!("{url}.sig")).send()?.error_for_status()?,
        512,
    )?;
    let m = signed_manifest(&raw, std::str::from_utf8(&sig)?, key)?;
    if version(&m.version)? <= version(VERSION)? {
        return Ok(None);
    }
    let download = net
        .get(format!("{RELEASES}/download/v{}/{PACKAGE}", m.version))
        .send()?
        .error_for_status()?;
    let mut file = NamedTempFile::new_in(root)?;
    verify_copy(download, file.as_file_mut(), &m)?;
    file.as_file().sync_all()?;
    Ok(Some(Prepared {
        version: m.version,
        package: file,
    }))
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
        app_image().is_ok()
    }
}

pub fn apply(prepared: Prepared, root: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        ensure!(updates_supported(), "instalação Inno inválida");
        let exe = root.join("CostaLivre2-Launcher-Pending-Setup.exe");
        prepared.package.persist(&exe)?;
        Command::new(exe)
            .args(["/SILENT", "/NORESTART", "/NOCLOSEAPPLICATIONS"])
            .arg(format!("/CL2PARENT={}", std::process::id()))
            .spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        let _ = root;
        let live = app_image()?;
        let parent = live.parent().context("pasta do AppImage inválida")?;
        let mut file = NamedTempFile::new_in(parent)?;
        io::copy(
            &mut File::open(prepared.package.path())?,
            file.as_file_mut(),
        )?;
        validate_image(file.path())?;
        let backup = parent.join(format!(
            ".{}.previous",
            live.file_name()
                .and_then(|n| n.to_str())
                .context("nome do AppImage inválido")?
        ));
        let mut old = NamedTempFile::new_in(parent)?;
        io::copy(&mut File::open(&live)?, old.as_file_mut())?;
        seal_executable(old.as_file())?;
        old.persist(&backup)?;
        seal_executable(file.as_file())?;
        file.persist(&live)?;
        if let Err(e) = Command::new(&live)
            .env_remove("APPIMAGE")
            .env_remove("APPDIR")
            .env_remove("ARGV0")
            .spawn()
        {
            fs::rename(&backup, &live).context("não consegui restaurar o AppImage anterior")?;
            return Err(e).context("não consegui reiniciar, versão anterior restaurada");
        }
    }
    Ok(())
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
fn desktop_paths() -> Result<(PathBuf, PathBuf)> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME ausente")?);
    ensure!(home.is_absolute(), "HOME deve ser absoluto");
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    Ok((
        home.join(".local/opt/costa-livre-2-launcher/CostaLivre2-Launcher.AppImage"),
        data,
    ))
}

pub fn desktop_mode() -> &'static str {
    #[cfg(target_os = "linux")]
    if let (Ok(current), Ok((target, _))) = (app_image(), desktop_paths()) {
        return if current == target {
            "Remover launcher do menu"
        } else {
            "Instalar neste PC"
        };
    }
    ""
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

pub fn toggle_desktop() -> Result<&'static str> {
    #[cfg(target_os = "linux")]
    {
        let source = app_image()?;
        let (target, data) = desktop_paths()?;
        let menu = data.join("applications/costalivre2-launcher.desktop");
        let icon = data.join("icons/hicolor/scalable/apps/costalivre2-launcher.svg");
        if source == target {
            for path in [
                &menu,
                &icon,
                &target,
                &target.with_file_name(".CostaLivre2-Launcher.AppImage.previous"),
            ] {
                match fs::remove_file(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            return Ok("Launcher removido. O jogo e os saves foram preservados.");
        }
        let parent = target.parent().context("pasta do launcher inválida")?;
        fs::create_dir_all(parent)?;
        let mut f = NamedTempFile::new_in(parent)?;
        io::copy(&mut File::open(source)?, f.as_file_mut())?;
        seal_executable(f.as_file())?;
        f.persist_noclobber(&target)
            .context("já existe um launcher instalado; abra-o pelo menu")?;
        let written = (|| -> Result<()> {
            put(&icon, include_bytes!("../assets/coast-badge.svg"))?;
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
                "[Desktop Entry]\nType=Application\nName=Costa Livre 2 Launcher\nIcon=costalivre2-launcher\nCategories=Game;\nTerminal=false\nExec=\"{exec}\"\n"
            );
            put(&menu, desktop.as_bytes())?;
            Ok(())
        })();
        if let Err(e) = written {
            let _ = fs::remove_file(&target);
            return Err(e);
        }
        return Ok("Instalado no menu. Na próxima vez, abra pelo atalho Costa Livre 2 Launcher.");
    }
    #[allow(unreachable_code)]
    {
        bail!("use o instalador Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn update_requires_project_signature_exact_package_and_bytes() {
        let sk = SigningKey::from_bytes(&[93; 32]);
        let key = hex::encode(sk.verifying_key().as_bytes());
        let bin = vec![48u8; 4096];
        let hash = hex::encode(Sha256::digest(&bin));
        let raw =
            format!(r#"{{"version":"0.2.1","file":"{PACKAGE}","size":4096,"sha256":"{hash}"}}"#);
        let sig = hex::encode(sk.sign(raw.as_bytes()).to_bytes());
        let m = signed_manifest(raw.as_bytes(), &sig, &key).unwrap();
        let mut out = Vec::new();
        verify_copy(bin.as_slice(), &mut out, &m).unwrap();
        assert_eq!(out, bin);
        assert!(signed_manifest(raw.replace("0.2.1", "0.2.2").as_bytes(), &sig, &key).is_err());
        assert!(verify_copy(&bin[..20], io::sink(), &m).is_err());
        assert!(verify_copy(vec![0; 4096].as_slice(), io::sink(), &m).is_err());
        let other = raw.replace(PACKAGE, "other.exe");
        let sig = hex::encode(sk.sign(other.as_bytes()).to_bytes());
        assert!(signed_manifest(other.as_bytes(), &sig, &key).is_err());
    }
    #[test]
    fn orders_versions_numerically_and_rejects_urls_or_beta() {
        assert!(version("0.10.0").unwrap() > version("0.2.0").unwrap());
        for invalid in ["../0.2.1", "0.02.1", "0.2.1-beta", "+0.2.1", "0.2.1.0"] {
            assert!(version(invalid).is_err());
        }
    }
}
