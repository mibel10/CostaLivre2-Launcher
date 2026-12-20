//! Pacote gráfico opcional. Seu inventário não altera o manifesto assinado do jogo.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const URL: &str = "https://github.com/mibel10/CostaLivre2-Downloads/releases/download/pacote-hd-v1/Costa-Livre-2-Pacote-HD-v1.zip";
const SHA256: &str = "8ca1213301ed0278219bc9da190bb4cbea104377b8213106a7c8214f69936d74";
pub const BYTES: u64 = 118_119_427;
const MAX_PNG: u64 = 24 * 1024 * 1024;
const FOLDER: &str = "CL2-HD";
const MARKER: &str = ".cl2-launcher-hd-v1";
const VERSION: &[u8] = b"cl2-hd-v1\n";
const IDS: [&str; 8] = ["orla_asfalto", "orla_calcada", "orla_fachada", "garagem_piso", "garagem_metal",
    "carro_pintura", "carro_couro", "carro_borracha"];
const MAPS: [&str; 3] = ["albedo", "normal", "mask"];

fn map_names() -> impl Iterator<Item = (String, bool)> {
    IDS.into_iter().flat_map(|id| MAPS.into_iter().map(move |kind| (format!("{id}_{kind}.png"), kind == "mask")))
}

fn redirected(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() { return true; }
    #[cfg(windows)]
    { use std::os::windows::fs::MetadataExt; meta.file_attributes() & 0x400 != 0 }
    #[cfg(not(windows))]
    { false }
}

fn directory(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_dir() && !redirected(&meta), "pasta HD inválida ou redirecionada");
    Ok(())
}

fn regular(path: &Path, limit: u64) -> Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file() && !redirected(&meta) && meta.len() <= limit, "arquivo HD inválido");
    Ok(meta.len())
}

fn check_version(p: &Path) -> Result<()> {
    ensure!(regular(p, VERSION.len() as u64)? == VERSION.len() as u64, "versão HD inválida");
    let mut b = Vec::new();
    File::open(p)?.take(VERSION.len() as u64 + 1).read_to_end(&mut b)?;
    ensure!(b == VERSION, "versão HD inválida");
    Ok(())
}

fn check_marker(p: &Path) -> Result<()> {
    ensure!(regular(p, SHA256.len() as u64)? == SHA256.len() as u64, "pasta HD não gerenciada");
    let mut b = Vec::new();
    File::open(p)?.take(SHA256.len() as u64 + 1).read_to_end(&mut b)?;
    ensure!(b == SHA256.as_bytes(), "pasta HD não gerenciada");
    Ok(())
}

fn check_png(mut reader: impl Read, mask: bool) -> Result<[u8; 33]> {
    let mut h = [0u8; 33];
    reader.read_exact(&mut h)?;
    ensure!(&h[..8] == b"\x89PNG\r\n\x1a\n" && &h[8..16] == b"\0\0\0\rIHDR"
        && &h[16..24] == b"\0\0\x08\0\0\0\x08\0" && h[24] == 8
        && h[25] == if mask { 6 } else { 2 } && h[26..29] == [0, 0, 0],
        "textura HD inválida");
    Ok(h)
}

fn cancelled(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "instalação do Pacote HD cancelada");
    Ok(())
}

fn stream(mut input: impl Read, output: &mut File, expect: u64, cancel: &AtomicBool,
    mut progress: impl FnMut(u64, &[u8])) -> Result<()> {
    let mut buffer = vec![0; 128 * 1024];
    let mut n = 0u64;
    loop {
        cancelled(cancel)?;
        let read = input.read(&mut buffer)?;
        if read == 0 { break; }
        n += read as u64;
        ensure!(n <= expect, "Pacote HD maior que o esperado");
        output.write_all(&buffer[..read])?;
        progress(n, &buffer[..read]);
    }
    ensure!(n == expect, "Pacote HD incompleto");
    output.sync_all()?;
    Ok(())
}

/// Only these paths are owned by the launcher. A manual pack or an extra file
/// is never overwritten, inherited, or treated as part of the base inventory.
pub(crate) fn managed(dir: &Path) -> Result<()> {
    directory(dir)?;
    check_marker(&dir.join(MARKER))?;
    check_version(&dir.join("manifest.txt"))?;
    let textures = dir.join("textures");
    directory(&textures)?;
    let expected = HashSet::from(["textures".into(), "manifest.txt".into(), MARKER.into()]);
    let actual = fs::read_dir(dir)?.map(|e| e.map(|e| e.file_name())).collect::<std::io::Result<HashSet<_>>>()?;
    ensure!(actual == expected, "há arquivos locais na pasta HD");
    let actual = fs::read_dir(&textures)?.map(|e| e.map(|e| e.file_name())).collect::<std::io::Result<HashSet<_>>>()?;
    let expected = map_names().map(|(name, _)| name.into()).collect();
    ensure!(actual == expected, "há arquivos locais ou ausentes no Pacote HD");
    for (name, mask) in map_names() {
        let f = textures.join(name);
        regular(&f, MAX_PNG)?;
        check_png(File::open(f)?, mask)?;
    }
    Ok(())
}

pub(crate) fn inherit(old_exe: &Path, new_exe: &Path, cancel: &AtomicBool) -> Result<()> {
    let source = old_exe.with_file_name(FOLDER);
    let dest = new_exe.with_file_name(FOLDER);
    if managed(&source).is_err() || fs::symlink_metadata(&dest).is_ok() { return Ok(()); }
    let stage = match tempfile::Builder::new().prefix(".cl2-hd-inherit-")
        .tempdir_in(new_exe.parent().context("pasta sem executável")?) {
        Ok(stage) => stage,
        Err(_) => return cancelled(cancel),
    };
    let out = stage.path().join(FOLDER);
    let copied = (|| -> Result<()> {
        fs::create_dir(&out)?;
        fs::create_dir(out.join("textures"))?;
        let files = [PathBuf::from(MARKER), PathBuf::from("manifest.txt")].into_iter()
            .chain(map_names().map(|(name, _)| Path::new("textures").join(name)));
        for path in files {
            cancelled(cancel)?;
            let src = source.join(&path);
            let len = regular(&src, MAX_PNG)?;
            // Versões independentes: alterar uma não muda a outra.
            stream(File::open(src)?, &mut File::create(out.join(path))?, len, cancel, |_, _| {})?;
        }
        cancelled(cancel)?;
        fs::rename(&out, &dest)?;
        Ok(())
    })();
    if copied.is_err() {
        // Atualização base pode seguir; o extra antigo permanece intacto.
        cancelled(cancel)?;
    }
    Ok(())
}

fn unpack(zip: File, out: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut archive = zip::ZipArchive::new(zip)?;
    let maps: Vec<_> = map_names().collect();
    let expected: HashSet<_> = ["LEIA-ME.txt".into(), format!("{FOLDER}/manifest.txt")].into_iter()
        .chain(maps.iter().map(|(name, _)| format!("{FOLDER}/textures/{name}"))).collect();
    ensure!(archive.len() == expected.len(), "inventário do Pacote HD inválido");
    let mut found = HashSet::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        ensure!(entry.is_file() && entry.unix_mode().is_none_or(|m| m & 0o170000 == 0 || m & 0o170000 == 0o100000)
            && expected.contains(entry.name()) && found.insert(entry.name().to_owned()), "arquivo inesperado no Pacote HD");
    }
    fs::create_dir(out)?;
    fs::create_dir(out.join("textures"))?;
    let mut manifest = archive.by_name(&format!("{FOLDER}/manifest.txt"))?;
    ensure!(manifest.size() == VERSION.len() as u64, "versão HD inválida");
    let mut version = Vec::new();
    (&mut manifest).take(VERSION.len() as u64 + 1).read_to_end(&mut version)?;
    ensure!(version == VERSION, "versão HD inválida");
    File::create(out.join("manifest.txt"))?.write_all(VERSION)?;
    drop(manifest);
    for (name, mask) in maps {
        let mut entry = archive.by_name(&format!("{FOLDER}/textures/{name}"))?;
        let size = entry.size();
        ensure!((33..=MAX_PNG).contains(&size), "tamanho de textura HD inválido");
        let head = check_png(&mut entry, mask)?;
        let mut dest = File::create(out.join("textures").join(name))?;
        dest.write_all(&head)?;
        stream(entry, &mut dest, size - 33, cancel, |_, _| {})?;
    }
    File::create(out.join(MARKER))?.write_all(SHA256.as_bytes())?;
    managed(out)?;
    Ok(())
}

pub fn present(exe: &Path) -> bool {
    let path = exe.with_file_name(FOLDER);
    directory(&path).is_ok() && check_marker(&path.join(MARKER)).is_ok()
        && check_version(&path.join("manifest.txt")).is_ok()
}

pub fn download(root: &Path, version: &crate::install::Installed, cancel: &AtomicBool,
    begin_commit: impl FnOnce() -> bool, mut progress: impl FnMut(f32, &'static str)) -> Result<()> {
    ensure!(crate::install::complete(root, version), "instale ou repare o jogo antes de baixar o Pacote HD");
    let exe = crate::install::executable_path(root, version)?;
    let parent = exe.parent().context("pasta do executável inválida")?;
    // Do not install into an external path reached through a linked version.
    let root_real = root.canonicalize()?;
    let parent_real = parent.canonicalize()?;
    ensure!(parent_real == root_real.join("versions").join(&version.directory)
        .join(version.executable.parent().unwrap_or_else(|| Path::new(""))), "pasta do jogo redirecionada");
    let _profile = crate::install::lease_profile(root).context("feche o jogo antes de instalar o Pacote HD")?;
    let dest = parent.join(FOLDER);
    let has_old = match fs::symlink_metadata(&dest) {
        Ok(_) => { managed(&dest).context("Pacote HD local preservado; remova ou mova a pasta manualmente antes de reinstalar")?; true }
        Err(ref e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let mut stage = tempfile::Builder::new().prefix(".cl2-hd-stage-").tempdir_in(parent)?;
    ensure!(fs2::available_space(parent)? >= BYTES * 2 + 16 * 1024 * 1024, "espaço insuficiente para baixar e extrair o Pacote HD (reserve 253 MB)");
    cancelled(cancel)?;
    let file_path = stage.path().join("hd.zip");
    let mut file = File::create(&file_path)?;
    let mut hash = Sha256::new();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let client = crate::release::download_client()?;
    runtime.block_on(async {
        let mut response = client.get(URL).send().await?.error_for_status()?;
        ensure!(response.content_length().is_none_or(|len| len == BYTES), "tamanho inesperado do Pacote HD");
        let mut last = Instant::now();
        let mut received = 0u64;
        loop {
            cancelled(cancel)?;
            let Some(bytes) = response.chunk().await? else { break };
            cancelled(cancel)?;
            received += bytes.len() as u64;
            ensure!(received <= BYTES, "Pacote HD maior que o esperado");
            file.write_all(&bytes)?;
            hash.update(&bytes);
            if last.elapsed() >= Duration::from_millis(130) || received == BYTES {
                progress(received as f32 / BYTES as f32 * 0.9, "Baixando Pacote HD…");
                last = Instant::now();
            }
        }
        ensure!(received == BYTES, "Pacote HD incompleto");
        file.sync_all()?;
        anyhow::Ok(())
    })?;
    drop(file);
    ensure!(hex::encode(hash.finalize()) == SHA256, "a verificação de integridade do Pacote HD falhou");
    progress(0.94, "Verificando e extraindo o Pacote HD…");
    let staged = stage.path().join(FOLDER);
    unpack(File::open(file_path)?, &staged, cancel)?;
    cancelled(cancel)?;
    ensure!(crate::install::selected(root).is_some_and(|active|
        active.asset_id == version.asset_id && active.directory == version.directory), "a versão do jogo mudou durante o download");
    ensure!(begin_commit(), "instalação do Pacote HD cancelada");
    swap(&staged, &dest, &mut stage, has_old)?;
    Ok(())
}

fn swap(staged: &Path, dest: &Path, stage: &mut tempfile::TempDir, replace: bool) -> Result<()> {
    let backup = stage.path().join("anterior");
    if replace {
        managed(dest)?;
        fs::rename(dest, &backup)?;
    } else {
        ensure!(matches!(fs::symlink_metadata(dest), Err(ref e) if e.kind() == std::io::ErrorKind::NotFound),
            "uma pasta HD apareceu durante o download");
    }
    if let Err(err) = fs::rename(staged, dest) {
        if replace && let Err(restore) = fs::rename(&backup, dest) {
            // Preserve the prior pack outside the temporary directory's cleanup
            // even if the target path changed externally during installation.
            stage.disable_cleanup(true);
            anyhow::bail!("Pacote HD anterior preservado em {}: {err}; {restore}", backup.display());
        }
        return Err(err.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn art(mask: bool) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x08\0\0\0\x08\0\x08".to_vec();
        bytes.extend([if mask { 6 } else { 2 }, 0, 0, 0, 0, 0, 0, 0]);
        bytes
    }

    fn fixture(root: &Path, extra: Option<&str>, replace_wrong_png: bool) -> File {
        let path = root.join("fixture.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("LEIA-ME.txt", opts).unwrap();
        zip.write_all(b"fixture").unwrap();
        zip.start_file("CL2-HD/manifest.txt", opts).unwrap();
        zip.write_all(VERSION).unwrap();
        for (k, (name, mask)) in map_names().enumerate() {
            let name = if k == 0 { extra.map(str::to_string) } else { None }
                .unwrap_or_else(|| format!("CL2-HD/textures/{name}"));
            zip.start_file(name, opts).unwrap();
            zip.write_all(&art(if replace_wrong_png && k == 0 { !mask } else { mask })).unwrap();
        }
        zip.finish().unwrap();
        File::open(path).unwrap()
    }

    #[test]
    fn hd_pack_extracts_and_migrates_both_executable_shapes() {
        let root = tempfile::tempdir().unwrap();
        let flag = AtomicBool::new(false);
        for (i, name) in ["CostaLivre2.exe", "CostaLivre2.x86_64"].into_iter().enumerate() {
            let version_a = root.path().join(format!("ver-{i}/a/game"));
            let version_b = root.path().join(format!("ver-{i}/b/game"));
            fs::create_dir_all(&version_a).unwrap();
            fs::create_dir_all(&version_b).unwrap();
            let exe_a = version_a.join(name);
            let exe_b = version_b.join(name);
            let mut stage = tempfile::tempdir_in(&version_a).unwrap();
            let staged = stage.path().join(FOLDER);
            unpack(fixture(root.path(), None, false), &staged, &flag).unwrap();
            swap(&staged, &exe_a.with_file_name(FOLDER), &mut stage, false).unwrap();
            assert!(present(&exe_a));
            assert!(!present(&exe_b));
            inherit(&exe_a, &exe_b, &flag).unwrap();
            assert!(present(&exe_b));
            managed(&exe_b.with_file_name(FOLDER)).unwrap();
            fs::remove_file(exe_b.with_file_name(FOLDER).join("textures/carro_pintura_mask.png")).unwrap();
            managed(&exe_a.with_file_name(FOLDER)).unwrap();
        }
    }

    #[test]
    fn hd_pack_refuses_unexpected_entries_and_broken_map_headers() {
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let staged = root.path().join("stage1");
        assert!(unpack(fixture(root.path(), Some("../save.dat"), false), &staged, &cancel).is_err());
        assert!(!staged.exists());
        assert!(unpack(fixture(root.path(), None, true), &root.path().join("stage2"), &cancel).is_err());
        cancel.store(true, Ordering::Release);
        assert!(unpack(fixture(root.path(), None, false), &root.path().join("stage3"), &cancel).is_err());
    }

    #[test]
    fn hd_pack_swap_preserves_previous_on_error_and_never_replaces_unowned() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join(FOLDER);
        let flag = AtomicBool::new(false);
        let mut stage = tempfile::tempdir_in(root.path()).unwrap();
        unpack(fixture(root.path(), None, false), &dest, &flag).unwrap();
        assert!(swap(&stage.path().join("missing"), &dest, &mut stage, true).is_err());
        managed(&dest).unwrap();
        let extra = dest.join("meu-arquivo");
        fs::write(&extra, b"preservar").unwrap();
        let staged = stage.path().join(FOLDER);
        unpack(fixture(root.path(), None, false), &staged, &flag).unwrap();
        assert!(swap(&staged, &dest, &mut stage, true).is_err());
        assert_eq!(fs::read(extra).unwrap(), b"preservar");
    }

    #[test]
    fn hd_pack_official_asset_if_supplied() {
        let Some(zip_path) = std::env::var_os("CL2_HD_TEST_ZIP") else { return; };
        let root = tempfile::tempdir().unwrap();
        let path = Path::new(&zip_path);
        assert_eq!(fs::metadata(path).unwrap().len(), BYTES);
        let mut hash = Sha256::new();
        std::io::copy(&mut File::open(path).unwrap(), &mut hash).unwrap();
        assert_eq!(hex::encode(hash.finalize()), SHA256);
        let pack = root.path().join(FOLDER);
        unpack(File::open(path).unwrap(), &pack, &AtomicBool::new(false)).unwrap();
        managed(&pack).unwrap();
    }
    #[test]
    fn hd_pack_live_https_smoke_if_enabled() {
        if std::env::var_os("CL2_HD_LIVE").is_none() { return; }
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("versions/v1");
        fs::create_dir_all(base.join("CostaLivre2_Data")).unwrap();
        fs::write(base.join("CostaLivre2.exe"), b"fixture").unwrap();
        fs::write(base.join("UnityPlayer.dll"), b"fixture").unwrap();
        fs::write(base.join("CostaLivre2_Data/globalgamemanagers"), b"fixture").unwrap();
        fs::create_dir(root.path().join("active")).unwrap();
        fs::write(root.path().join("active/1.json"), br#"{"tag":"live-test","asset_id":1,"directory":"v1","executable":"CostaLivre2.exe","published":""}"#).unwrap();
        let version = crate::install::selected(root.path()).unwrap();
        let mut seen_download = false;
        let mut seen_extract = false;
        download(root.path(), &version, &AtomicBool::new(false), || true, |amount, _| {
            seen_download |= amount < 0.94;
            seen_extract |= amount >= 0.94;
        }).unwrap();
        assert!(seen_download && seen_extract);
        managed(&base.join(FOLDER)).unwrap();
        assert!(present(&base.join("CostaLivre2.exe")));
    }

}
