//! Capture only the child process. An unavailable optional layer must not block play.
use anyhow::{Result, ensure};
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};
use tempfile::TempDir;

pub fn capture(root: &Path, cmd: &mut Command) -> Result<TempDir> {
    let temp = tempfile::Builder::new()
        .prefix(".cl2-vulkan-")
        .tempdir_in(root)?;
    let mut layers = std::env::var_os("VK_LOADER_LAYERS_ENABLE").unwrap_or_default();
    if !layers.is_empty() {
        layers.push(",");
    }
    layers.push("VK_LAYER_fossilize");
    cmd.env("VK_LOADER_LAYERS_ENABLE", layers)
        .env("FOSSILIZE_DUMP_PATH", temp.path().join("session"));
    Ok(temp)
}
pub fn replay(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path.extension().is_some_and(|x| x == "foz")
            && path.symlink_metadata()?.is_file(),
        "Captura .foz inválida"
    );
    let mut cmd = Command::new("fossilize-replay");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.arg(path).spawn()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "Fossilize terminou com {status}");
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(300) {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Tempo de compilação esgotado")
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
pub fn warm(root: &Path, temp: TempDir) {
    let paths: Vec<_> = fs::read_dir(temp.path())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "foz")
                && p.symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() > 0)
        })
        .take(16)
        .collect();
    let msg = if paths.is_empty() {
        "Nenhum pipeline capturado. Confira a camada Fossilize e a API Vulkan.".to_string()
    } else {
        let _ = super::save_json(root, "studio-vulkan.json", &"Preparando cache Vulkan…");
        match paths.iter().try_for_each(|path| replay(path)) {
            Ok(()) => format!(
                "Replay concluído para {} captura(s). O driver gerencia o cache.",
                paths.len()
            ),
            Err(e) => format!("Não foi possível executar fossilize-replay: {e}"),
        }
    };
    let _ = super::save_json(root, "studio-vulkan.json", &msg);
}
