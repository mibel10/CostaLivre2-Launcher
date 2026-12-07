//! Distribution of this application, not the game or its saves.
use anyhow::{Context, Result, bail, ensure};
use costa_livre_launcher::release;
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
const API: &str = "https://api.github.com/repos/mibel10/CostaLivre2-Launcher/releases";
const RELEASES: &str = "https://github.com/mibel10/CostaLivre2-Launcher/releases";
const MAX_PACKAGE: u64 = 128 * 1024 * 1024;
#[cfg(windows)]
const PACKAGE: &str = "CostaLivre2-Launcher-Setup-x64.exe";
#[cfg(not(windows))]
const PACKAGE: &str = "CostaLivre2-Launcher-Linux-x64.AppImage";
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
        let mut assets = release.assets.into_iter()
            .filter(|asset| asset.name == filename && asset.state == "uploaded");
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
            version: number.to_owned(), url: format!("{RELEASES}/download/{}/{filename}", release.tag_name),
            size: asset.size, sha256: sha256.to_owned(),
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
    ensure!(
        total == manifest.size
            && hex::encode(hash.finalize()).eq_ignore_ascii_case(&manifest.sha256),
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

pub fn prepare(root: &Path, update: Update) -> Result<Prepared> {
    ensure!(
        updates_supported(),
        "instale o launcher pelo Setup ou abra pelo AppImage"
    );
    let net = release::client()?;
    // Install the exact asset the user saw. If the release changes, size/hash
    // verification rejects it instead of silently picking another release.
    let response = net.get(&update.url).send()?.error_for_status()?;
    let mut file = NamedTempFile::new_in(root)?;
    verify_copy(response, file.as_file_mut(), &update)?;
    file.as_file().sync_all()?;
    Ok(Prepared {
        version: update.version,
        package: file,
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
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        let live = app_image()?;
        let parent = live.parent().context("pasta do AppImage inválida")?;
        // Reserve a private handoff directory before modifying the installed file.
        let handoff = tempfile::Builder::new().prefix("cl2-ready-")
            .permissions(fs::Permissions::from_mode(0o700)).tempdir()?;
        let ready = handoff.path().join("ui");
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
        let result = (|| -> Result<()> {
            let mut child = Command::new(&live)
                .arg("--launcher-update-handoff")
                .env("CL2_LAUNCHER_READY", &ready)
                .env_remove("APPIMAGE")
                .env_remove("APPDIR")
                .env_remove("ARGV0")
                .spawn()?;
            let result = wait_for_ready(&mut child, &ready, &prepared.version, Duration::from_secs(20));
            if result.is_err() {
                let _ = child.kill();
                let _ = child.wait();
            }
            result
        })();
        if let Err(e) = result {
            fs::rename(&backup, &live).with_context(|| format!(
                "falha ao restaurar o AppImage anterior; a cópia de recuperação está em {}",
                backup.display()
            ))?;
            return Err(e).context("a nova versão não iniciou; o AppImage anterior foi restaurado");
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
pub fn acknowledge_start() -> Result<()> {
    let Some(ready) = std::env::var_os("CL2_LAUNCHER_READY") else {
        // Backward compatible with versions that passed only the CLI flag.
        return Ok(());
    };
    acknowledge_file(PathBuf::from(ready))
}

#[cfg(target_os = "linux")]
fn acknowledge_file(ready: PathBuf) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let root = ready.parent().context("diretório de confirmação ausente")?;
    let temporary = std::env::temp_dir().canonicalize()?;
    ensure!(
        ready.is_absolute() && ready.file_name().is_some_and(|v| v == "ui")
            && root.file_name().and_then(|v| v.to_str()).is_some_and(|v| v.starts_with("cl2-ready-"))
            && root.parent().and_then(|v| v.canonicalize().ok()) == Some(temporary),
        "diretório de atualização inválido"
    );
    let metadata = fs::symlink_metadata(root)?;
    ensure!(metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
        "diretório de atualização não é privado");
    fs::OpenOptions::new().create_new(true).write(true).open(ready)?
        .write_all(VERSION.as_bytes()).context("confirmar abertura do launcher")
}

#[cfg(all(test, target_os = "linux"))]
mod readiness_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn rejects_process_that_exits_after_successful_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let mut child = Command::new("/bin/sh").args(["-c", "exit 23"]).spawn().unwrap();
        let error = wait_for_ready(&mut child, &ready, VERSION, Duration::from_secs(2)).unwrap_err();
        assert!(error.to_string().contains("fechou antes"));
    }

    #[test]
    fn acknowledgement_is_private_and_cannot_overwrite() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new().prefix("cl2-ready-")
            .permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let ready = dir.path().join("ui");
        acknowledge_file(ready.clone()).unwrap();
        assert_eq!(fs::read(&ready).unwrap(), VERSION.as_bytes());
        assert!(acknowledge_file(ready).is_err());
        assert!(acknowledge_file(dir.path().join("different")).is_err());
    }

    #[test]
    fn only_matching_readiness_confirmation_allows_the_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let mut child = Command::new("sleep").arg("5").spawn().unwrap();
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
        let icon = data.join("icons/hicolor/256x256/apps/costalivre2-launcher.png");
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
        return Ok("Instalado no menu. Na próxima vez, abra pelo atalho Costa Livre 2 Launcher.");
    }
    #[allow(unreachable_code)]
    {
        bail!("use o instalador Windows")
    }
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
        let (_, data) = desktop_paths()?;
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
    fn orders_versions_numerically_and_rejects_urls_or_beta() {
        assert!(version("0.10.0").unwrap() > version("0.2.0").unwrap());
        for invalid in ["../0.2.1", "0.02.1", "0.2.1-beta", "+0.2.1", "0.2.1.0"] {
            assert!(version(invalid).is_err());
        }
    }
}
