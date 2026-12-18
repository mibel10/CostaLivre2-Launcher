//! Read-only preflight and an optional, isolated D3D11 presentation test.
use std::{
    fs::{self, File},
    io::Read,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

#[cfg(all(windows, feature = "desktop"))]
mod native;
#[cfg(all(windows, feature = "desktop"))]
pub use native::probe_child;
const RESERVE: u64 = crate::install::INSTALL_RESERVE;
const GIB: f64 = (1024_u64 * 1024 * 1024) as f64;
const HELPER: &[u8] = include_bytes!("../assets/pc-check-x64.exe");

fn disk_summary(free: Option<u64>, package: Option<u64>) -> String {
    let Some(free) = free else { return "Disco: espaço livre não verificado.".into(); };
    let free_gib = free as f64 / GIB;
    match package {
        Some(size) if free <= size.saturating_mul(2).saturating_add(RESERVE) =>
            format!("Disco: {free_gib:.1} GiB livres. Libere espaço ou troque a pasta de instalação."),
        Some(_) => format!("Disco: {free_gib:.1} GiB livres. Mínimo do download disponível; a extração é conferida na instalação."),
        None => format!("Disco: {free_gib:.1} GiB livres. Consulte as atualizações para comparar com o tamanho do jogo."),
    }
}

fn existing_volume(root: &Path) -> Option<&Path> {
    root.ancestors().find(|p| p.is_dir())
}

fn clean_value(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).take(150).collect::<String>().trim().to_owned()
}

#[cfg(target_os = "linux")]
fn value_for<'a>(text: &'a str, name: &str, separator: char) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(separator)?;
        let value = value.trim();
        (key.trim() == name && !value.is_empty()).then_some(value)
    })
}

#[cfg(target_os = "linux")]
fn read_text_bounded(path: &str, max: u64) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(max).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8(bytes).ok()?)
}

#[derive(Clone, Copy, Default)]
struct Memory {
    total: Option<u64>,
    available: Option<u64>,
}

impl Memory {
    fn new(total: Option<u64>, available: Option<u64>) -> Self {
        let total = total.filter(|&n| n > 0);
        let available = available.filter(|&n| total.is_some_and(|t| n <= t));
        Self { total, available }
    }

    fn report(self) -> String {
        let total = self.total.map_or_else(|| "total não verificado".into(), |n| {
            format!("{:.1} GiB visíveis ao sistema", n as f64 / GIB)
        });
        match self.available {
            Some(n) => format!("RAM: {total}; {:.1} GiB disponíveis no momento.", n as f64 / GIB),
            None => format!("RAM: {total}; memória disponível não verificada."),
        }
    }

    fn suggestion(self) -> &'static str {
        const GIB: u64 = 1 << 30;
        if self.total.is_some_and(|n| n < 5 * GIB) {
            "Seu PC tem pouca RAM. Feche navegador e outros apps pesados. Use o perfil Leve e, se pesar, teste Muito Baixo em 720p ou menos no jogo."
        } else if self.available.is_some_and(|n| n < 2 * GIB) {
            "Pouca RAM disponível agora. Feche outros apps, verifique novamente e comece pelo perfil Leve."
        } else if self.total.is_none() {
            "Não consegui medir a RAM. Se não souber por onde começar, experimente o perfil Leve."
        } else {
            "O desempenho ainda depende do vídeo. Comece pelo perfil Leve se tiver dúvida e suba a qualidade só depois de testar no jogo."
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_memory(text: &str) -> Memory {
    let bytes = |key| {
        let mut fields = value_for(text, key, ':')?.split_whitespace();
        let kib: u64 = fields.next()?.parse().ok()?;
        (fields.next()? == "kB" && fields.next().is_none()).then_some(kib)?.checked_mul(1024)
    };
    Memory::new(bytes("MemTotal"), bytes("MemAvailable"))
}

#[cfg(target_os = "linux")]
fn linux_basics(os: &str, cpu: &str, memory: Memory) -> String {
    let os = value_for(os, "PRETTY_NAME", '=').map_or_else(|| "Linux".into(), |v| clean_value(v.trim_matches('"')));
    let cpu = value_for(cpu, "model name", ':').map_or_else(|| "modelo não verificado".into(), clean_value);
    format!("{os} · {}\nCPU: {cpu}\n{}", std::env::consts::ARCH, memory.report())
}

#[cfg(target_os = "linux")]
fn opengl_summary(cancel: &AtomicBool) -> String {
    if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        return "OpenGL (X11): não verificado; DISPLAY ausente. Não indica falta de suporte em Wayland/EGL.".into();
    }
    let Ok(mut output) = tempfile::tempfile() else { return "OpenGL: não verificado.".into(); };
    let Ok(stdout) = output.try_clone() else { return "OpenGL: não verificado.".into(); };
    let mut command = Command::new("glxinfo");
    command.arg("-B").env("LC_ALL", "C").stdout(stdout).stderr(Stdio::null());
    match run(&mut command, Duration::from_secs(4), cancel) {
        Ok(Some(status)) if status.success() => {
            use std::io::Seek as _;
            let mut bytes = Vec::new();
            if output.rewind().is_err() || output.take(32 * 1024).read_to_end(&mut bytes).is_err() {
                return "OpenGL (X11): saída não legível.".into();
            }
            glx_summary(&String::from_utf8_lossy(&bytes))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound =>
            "OpenGL (X11): não verificado; glxinfo não encontrado.".into(),
        _ => "OpenGL (X11): diagnóstico sem resultado; confira a sessão gráfica e o driver.".into(),
    }
}

#[cfg(target_os = "linux")]
fn glx_summary(output: &str) -> String {
    let info = |key| value_for(output, key, ':');
    let Some(renderer) = info("OpenGL renderer string").map(clean_value).filter(|v| !v.is_empty()) else {
        return "OpenGL (X11): nenhum renderizador confirmado.".into();
    };
    let version = info("OpenGL core profile version string").or_else(|| info("OpenGL version string"))
        .map_or_else(|| "versão não informada".into(), clean_value);
    let mode = if software_renderer(&renderer) || info("Accelerated").is_some_and(|v| v.eq_ignore_ascii_case("no")) {
        "software"
    } else if info("Accelerated").is_some_and(|v| v.eq_ignore_ascii_case("yes")) {
        "aceleração reportada pelo GLX"
    } else { "tipo não confirmado" };
    let vram = info("Video memory").map(clean_value);
    let memory = vram.map_or_else(String::new, |m| format!(" Memória reportada: {m} (pode ser compartilhada)."));
    format!("OpenGL (X11): {version}; {renderer} ({mode}).{memory}")
}

/// Exports the already displayed report; does not include account, installation paths or network logs.
pub fn export_report(directory: &Path, summary: &str, video: &str) -> anyhow::Result<std::path::PathBuf> {
    use std::io::Write as _;
    anyhow::ensure!(!summary.trim().is_empty() && summary.len() <= 32 * 1024 && video.len() <= 4096,
        "rode o diagnóstico antes de exportar");
    fs::create_dir_all(directory)?;
    let mut report = tempfile::Builder::new().prefix("diagnostico-cl2-").suffix(".txt").tempfile_in(directory)?;
    writeln!(report, "Costa Livre 2 Launcher · diagnóstico técnico\nVersão: {}\n\n{summary}", env!("CARGO_PKG_VERSION"))?;
    if !video.trim().is_empty() {
        writeln!(report, "\nTeste de vídeo: {video}")?;
    }
    report.as_file().sync_all()?;
    let (_, path) = report.keep()?;
    Ok(path)
}

/// Result of read-only inventory. An inventory never claims the actual game
/// passed: D3D11 presentation is a second, explicit operation.
#[derive(Debug)]
pub struct Inventory {
    pub details: String,
    pub title: &'static str,
    pub advice: String,
    pub video_block: String,
}

fn inventory_result(
    details: String,
    free: Option<u64>,
    package: Option<u64>,
    video_block: String,
    memory: Memory,
) -> Inventory {
    let (title, advice) = if !video_block.is_empty() {
        ("Prepare o teste de vídeo", "Detectei algo que precisa de atenção antes de testar o vídeo.")
    } else if free.zip(package).is_some_and(|(free, size)| {
        free <= size.saturating_mul(2).saturating_add(RESERVE)
    }) {
        ("Atenção ao espaço em disco", "Libere espaço ou escolha outra pasta antes de instalar. Você ainda pode testar o vídeo sem baixar o jogo.")
    } else {
        ("Equipamento verificado", "Use Testar vídeo para confirmar se este PC consegue exibir um quadro Direct3D 11. Isso não mede o FPS do jogo.")
    };
    let advice = format!("{advice}\n\n{}", memory.suggestion());
    Inventory { details, title, advice, video_block }
}

#[cfg(target_os = "linux")]
fn linux_video_block(graphical: bool, offline: bool, runtime: &anyhow::Result<crate::compat::Runner>) -> String {
    if !graphical {
        return "Nenhuma sessão gráfica detectada. Abra o launcher no desktop para testar.".into();
    }
    match runtime {
        Ok(crate::compat::Runner::Proton) if offline =>
            "O teste com Proton pode baixar componentes. Desative o modo offline se quiser tentar.".into(),
        Err(e) => e.downcast_ref::<crate::compat::MissingRuntime>().map_or_else(
            || "Perfil de compatibilidade não verificável. Confira a pasta ou escolha outro runtime antes de testar.".into(),
            |r| format!("{} {}", r, r.next_step())),
        _ => String::new(),
    }
}

pub fn inventory(root: &Path, package: Option<u64>, offline: bool, cancel: &AtomicBool) -> Inventory {
    let free = existing_volume(root).and_then(|p| fs2::available_space(p).ok());
    let space = disk_summary(free, package);
    #[cfg(target_os = "linux")]
    {
        let gpu = linux_gpu(Path::new("/sys/class/drm"));
        let os = read_text_bounded("/etc/os-release", 8 * 1024).unwrap_or_default();
        let cpu = read_text_bounded("/proc/cpuinfo", 16 * 1024).unwrap_or_default();
        let memory = linux_memory(&read_text_bounded("/proc/meminfo", 16 * 1024).unwrap_or_default());
        let basics = linux_basics(&os, &cpu, memory);
        let gl = opengl_summary(cancel);
        let vk = vulkan_summary(cancel);
        let runner = crate::compat::preflight_runner(root);
        let graphical = ["DISPLAY", "WAYLAND_DISPLAY"].into_iter().any(|name| {
            std::env::var_os(name).is_some_and(|value| !value.is_empty())
        });
        let blocked = linux_video_block(graphical, offline, &runner);
        let runtime = match runner {
            Ok(runner) => format!("Runtime: {} encontrado.", runner.label()),
            Err(e) => format!("Runtime: {e}"),
        };
        inventory_result(format!("{basics}\n\n{gpu}\n\n{gl}\n\n{vk}\n\n{space}\n\n{runtime}"), free, package, blocked, memory)
    }
    #[cfg(all(windows, feature = "desktop"))]
    {
        let _ = offline;
        let (machine, memory) = native::basics();
        let gpu = native::adapters(cancel);
        inventory_result(format!("{machine}\n\n{gpu}\n\n{space}\n\nRuntime: Windows nativo. Testar vídeo verifica Direct3D 11 e OpenGL separadamente."), free, package, String::new(), memory)
    }
    #[cfg(not(any(target_os = "linux", all(windows, feature = "desktop"))))]
    {
        let _ = (cancel, offline);
        let error = "Consultas de vídeo nativas indisponíveis nesta compilação.";
        inventory_result(format!("{space}\n\nRuntime: {error}"), free, package, error.into(), Memory::default())
    }
}

#[cfg(target_os = "linux")]
fn linux_gpu(drm: &Path) -> String {
    let mut rows: Vec<_> = fs::read_dir(drm).into_iter().flatten().flatten().filter_map(|e| {
        let name = e.file_name();
        let number = name.to_str()?.strip_prefix("card")?;
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) { return None; }
        let dev = e.path().join("device");
        let vendor = fs::read_to_string(dev.join("vendor")).ok()?;
        let id = fs::read_to_string(dev.join("device")).ok()?;
        let driver = fs::read_link(dev.join("driver")).ok()
            .and_then(|p| p.file_name().map(|part| part.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "não identificado".into());
        let brand = match vendor.trim() { "0x8086" => "Intel", "0x1002" => "AMD", "0x10de" => "NVIDIA", _ => "PCI" };
        Some(format!("{brand} {}:{} ({driver})", vendor.trim(), id.trim()))
    }).collect();
    rows.sort();
    rows.dedup();
    if rows.is_empty() { "GPU: nenhum adaptador PCI identificado pelo DRM.".into() }
    else { format!("GPU/driver: {}.", rows.into_iter().take(4).collect::<Vec<_>>().join(", ")) }
}

#[cfg(target_os = "linux")]
fn vulkan_summary(cancel: &AtomicBool) -> String {
    let Ok(mut tmp) = tempfile::tempfile() else { return "Vulkan: não verificado.".into(); };
    let Ok(out) = tmp.try_clone() else { return "Vulkan: não verificado.".into(); };
    let result = run(Command::new("vulkaninfo").arg("--summary").stdout(out).stderr(Stdio::null()), Duration::from_secs(5), cancel);
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound =>
            "Vulkan: não verificado. Instale vulkan-tools pela sua distro para ver os adaptadores.".into(),
        Ok(Some(s)) if s.success() => {
            use std::io::Seek;
            let mut bytes = Vec::new();
            if tmp.rewind().is_ok() { let _ = tmp.take(96 * 1024).read_to_end(&mut bytes); }
            vk_devices(&String::from_utf8_lossy(&bytes))
        }
        _ => "Vulkan: o teste não enumerou os adaptadores. Confira o driver e o Vulkan da distro; o Wine ainda pode usar OpenGL.".into(),
    }
}

#[cfg(any(target_os = "linux", all(windows, feature = "desktop"), test))]
fn vk_devices(output: &str) -> String {
    let mut hardware = Vec::new();
    let mut software = Vec::new();
    let mut kind = "";
    for line in output.lines() {
        let Some((key, value)) = line.trim().split_once('=') else { continue; };
        let value = value.trim();
        match key.trim() {
            "deviceType" => kind = value,
            "deviceName" if !value.is_empty() => {
                let name: String = value.chars().filter(|c| !c.is_control()).take(100).collect();
                match kind {
                    "PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU" | "PHYSICAL_DEVICE_TYPE_DISCRETE_GPU"
                    | "PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU" if !software_renderer(&name) => hardware.push(name),
                    "PHYSICAL_DEVICE_TYPE_CPU" => software.push(name),
                    _ if software_renderer(&name) => software.push(name),
                    _ => {}
                }
                kind = "";
            }
            _ => {}
        }
    }
    if !hardware.is_empty() { format!("Vulkan detectado: {}.", hardware.into_iter().take(3).collect::<Vec<_>>().join(", ")) }
    else if !software.is_empty() { format!("Vulkan: só renderização por software ({}). Confira o driver da GPU.", software[0]) }
    else { "Vulkan: nenhum adaptador gráfico confirmado.".into() }
}

fn software_renderer(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["llvmpipe", "lavapipe", "softpipe", "swiftshader", "basic render", "warp"].iter().any(|term| n.contains(term))
}

fn run(command: &mut Command, timeout: Duration, cancel: &AtomicBool) -> std::io::Result<Option<ExitStatus>> {
    if cancel.load(Ordering::Relaxed) { return Ok(None); }
    command.stdin(Stdio::null());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) if started.elapsed() < timeout && !cancel.load(Ordering::Relaxed) => thread::sleep(Duration::from_millis(50)),
            other => {
                #[cfg(target_os = "linux")]
                if let Ok(pid) = i32::try_from(child.id()) {
                    unsafe extern "C" { fn kill(pid: i32, sig: i32) -> i32; }
                    // Our child is the leader of a new process group, not the game group.
                    unsafe { kill(-pid, 9); }
                }
                let _ = child.kill();
                let _ = child.wait();
                return other;
            }
        }
    }
}

fn gpu_result(file: &Path) -> Option<(String, u32)> {
    let mut bytes = Vec::new();
    File::open(file).ok()?.take(262).read_to_end(&mut bytes).ok()?;
    if !(6..=260).contains(&bytes.len()) || bytes.len() % 2 != 0 { return None; }
    let level = u32::from_le_bytes(bytes[..4].try_into().ok()?);
    if !matches!(level, 0xa000 | 0xa100 | 0xb000 | 0xb100) { return None; }
    let wide: Vec<_> = bytes[4..].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    let name: String = String::from_utf16(&wide).ok()?.chars().filter(|c| !c.is_control()).collect();
    if name.trim().is_empty() { return None; }
    Some((name, level))
}

pub fn video(root: &Path, offline: bool, cancel: &AtomicBool) -> String {
    let result = video_impl(root, offline, cancel).unwrap_or_else(|e| format!("Teste não iniciado: {e:#}"));
    #[cfg(all(windows, feature = "desktop"))]
    let result = format!("{result}\n{}", native::gl(cancel));
    result
}

fn video_impl(root: &Path, offline: bool, cancel: &AtomicBool) -> anyhow::Result<String> {
    #[cfg(target_os = "linux")]
    let runner = {
        anyhow::ensure!(["DISPLAY", "WAYLAND_DISPLAY"].into_iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty())),
            "nenhuma sessão gráfica detectada. Abra o launcher no desktop.");
        let runner = crate::compat::preflight_runner(root)?;
        anyhow::ensure!(!(offline && runner == crate::compat::Runner::Proton),
            "o umu pode precisar baixar o Proton. Desative o modo offline para testar, ou escolha Wine.");
        runner
    };
    #[cfg(not(target_os = "linux"))]
    let _ = (root, offline);
    let scratch = tempfile::Builder::new().prefix("cl2-pc-check-").tempdir()?;
    let exe = scratch.path().join("pc-check-x64.exe");
    fs::write(&exe, HELPER)?;

    #[cfg(target_os = "linux")]
    let (mut command, label) = (
        crate::compat::linux::command_for_runner(scratch.path(), &exe, runner)?,
        runner.label(),
    );
    #[cfg(not(target_os = "linux"))]
    let (mut command, label) = (Command::new(&exe), "Windows");
    // A new Wine prefix does not need Gecko or Mono for the Win32 probe.
    #[cfg(target_os = "linux")]
    if runner == crate::compat::Runner::Wine {
        command.env("WINEDLLOVERRIDES", "mscoree,mshtml=");
    }
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let timeout = if cfg!(windows) { 53 } else { 60 };
    let status = run(&mut command, Duration::from_secs(timeout), cancel)?;
    let gpu = gpu_result(&scratch.path().join("pc-check-gpu.txt"));
    Ok(match (status, gpu) {
        (Some(status), Some((name, level))) if status.success() => {
            let mode = if software_renderer(&name) { "GPU por software" } else { "Adaptador" };
            let feature = format!("{}.{}", level >> 12, (level >> 8) & 15);
            format!("{label}: a janela apresentou um quadro D3D11. {mode}: {name} (feature level {feature}). {} Não é um teste do jogo nem de FPS.",
                if software_renderer(&name) { "O quadro saiu por software, não pela GPU. Confira o driver; no Linux, confira também o Wine/Proton. Perfil Leve não corrige isso." }
                else { "Comece no perfil Leve se precisar reduzir o custo gráfico." })
        }
        (Some(s), _) => {
            let hint = match s.code() {
                Some(10) => "Não conseguiu criar a janela. Confira a sessão gráfica.",
                Some(11) => "Não conseguiu iniciar D3D11. Confira o driver; no Linux, teste Wine/Proton alternativo se estiver instalado.",
                Some(12) => "Não conseguiu renderizar o quadro. Confira o driver gráfico e o runtime.",
                Some(13) => "Janela fechada ou nenhum quadro apresentado. Tente novamente sem fechar a janela.",
                _ => "O teste não confirmou um quadro. Confira a configuração de vídeo e do runtime.",
            };
            format!("{label}: {hint} ({s})")
        }
        (None, _) => format!("{label}: tempo limite ({timeout} s), sem confirmação. Termine a configuração do runtime e tente novamente."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_does_not_equate_a_display_with_playability() {
        let normal = inventory_result("dados".into(), None, None, String::new(), Memory::default());
        assert_eq!(normal.title, "Equipamento verificado");
        assert!(normal.advice.contains("não mede o FPS"));
        assert!(normal.video_block.is_empty());
        let blocked = inventory_result("dados".into(), Some(RESERVE), Some(1), "Wine ausente.".into(), Memory::default());
        assert_eq!(blocked.title, "Prepare o teste de vídeo");
        assert_eq!(blocked.video_block, "Wine ausente.");
        let low_disk = inventory_result("dados".into(), Some(RESERVE), Some(1), String::new(), Memory::default());
        assert_eq!(low_disk.title, "Atenção ao espaço em disco");
        assert!(low_disk.video_block.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn video_gates_distinguish_missing_runtime_graphical_session_and_offline_proton() {
        use crate::compat::{MissingRuntime, Runner};
        assert!(linux_video_block(false, false, &Ok(Runner::Wine)).contains("sessão gráfica"));
        assert!(linux_video_block(true, true, &Ok(Runner::Proton)).contains("offline"));
        assert!(linux_video_block(true, true, &Ok(Runner::Wine)).is_empty());
        assert!(linux_video_block(true, false, &Err(MissingRuntime::Wine.into())).contains("Wine"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn glx_software_is_not_reported_as_accelerated_and_absence_is_unknown() {
        let sw = glx_summary("OpenGL renderer string: llvmpipe (LLVM)\nAccelerated: yes\nOpenGL core profile version string: 4.5 Mesa");
        assert!(sw.contains("(software)") && sw.contains("4.5 Mesa"));
        assert!(glx_summary("OpenGL renderer string: Intel HD 4400").contains("tipo não confirmado"));
        assert!(glx_summary("OpenGL renderer string: Intel HD 4400\nAccelerated: yes").contains("aceleração reportada"));
        assert!(glx_summary("OpenGL version string: 4.6 Mesa").contains("nenhum renderizador confirmado"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_memory_uses_available_not_free_and_rejects_invalid_values() {
        let ram = linux_memory("MemTotal: 4100000 kB\nMemFree: 1 kB\nMemAvailable: 1200000 kB");
        let info = linux_basics("PRETTY_NAME=\"CachyOS\"", "model name: Intel Core i5-4210U", ram);
        assert!(info.contains("CachyOS") && info.contains("i5-4210U") && info.contains("1.1 GiB disponíveis"));
        assert!(ram.suggestion().contains("720p"));
        let invalid = linux_memory("MemTotal: 123 MB\nMemAvailable: 5 kB");
        assert!(invalid.total.is_none() && invalid.available.is_none());
        assert!(!invalid.suggestion().contains("720p"));
        assert!(linux_memory("MemTotal: 1 kB\nMemAvailable: 2 kB").available.is_none());
        assert!(linux_memory("MemTotal: 18446744073709551615 kB").total.is_none());
    }

    #[test]
    fn memory_advice_distinguishes_low_capacity_pressure_and_unknown() {
        let gib = 1_u64 << 30;
        assert!(Memory::new(Some(4 * gib), Some(3 * gib)).suggestion().contains("tem pouca RAM"));
        assert!(Memory::new(Some(16 * gib), Some(0)).suggestion().contains("disponível agora"));
        assert!(Memory::new(Some(16 * gib), Some(2 * gib)).suggestion().contains("depende do vídeo"));
        assert!(Memory::default().suggestion().contains("Não consegui medir"));
    }

    #[test]
    fn export_keeps_previous_reports_and_rejects_empty_or_oversized_content() {
        let directory = tempfile::tempdir().unwrap();
        let a = export_report(directory.path(), "GPU: só software", "").unwrap();
        let b = export_report(directory.path(), "GPU: teste", "Um quadro apresentado").unwrap();
        assert_ne!(a, b);
        assert!(fs::read_to_string(a).unwrap().contains("só software"));
        assert!(fs::read_to_string(b).unwrap().contains("Um quadro apresentado"));
        assert!(export_report(directory.path(), "", "").is_err());
        assert!(export_report(directory.path(), &"X".repeat(32_769), "").is_err());
    }

    #[test]
    fn disk_without_metadata_never_claims_installation_fits() {
        assert!(disk_summary(Some(8 * RESERVE), None).contains("Consulte"));
        assert!(disk_summary(Some(RESERVE), Some(1)).contains("Libere"));
        assert!(disk_summary(Some(8 * RESERVE), Some(1)).contains("extração"));
        assert!(disk_summary(None, Some(1)).contains("não verificado"));
    }

    #[test]
    fn capture_requires_a_supported_feature_level_and_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report");
        assert!(gpu_result(&path).is_none());
        let mut report = 0xb000_u32.to_le_bytes().to_vec();
        report.extend("Intel HD Graphics".encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(&path, &report).unwrap();
        assert_eq!(gpu_result(&path), Some(("Intel HD Graphics".into(), 0xb000)));
        report[0] = 0xff;
        fs::write(&path, &report).unwrap();
        assert!(gpu_result(&path).is_none());
    }

    #[test]
    fn distinguishes_software_and_hardware_vulkan() {
        let software = "deviceType = PHYSICAL_DEVICE_TYPE_CPU\ndeviceName = llvmpipe (LLVM)";
        assert!(vk_devices(software).contains("só renderização por software"));
        let both = format!("{software}\ndeviceType = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU\ndeviceName = Intel HD");
        assert_eq!(vk_devices(&both), "Vulkan detectado: Intel HD.");
        assert!(vk_devices("Vulkan Instance Version: 1.3").contains("nenhum adaptador"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_timeout_terminates_child() {
        let mut process = Command::new("/bin/sleep");
        let result = run(process.arg("10"), Duration::from_millis(100), &AtomicBool::new(false)).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn software_graphics_names_cover_both_platforms() {
        for gpu in ["Microsoft Basic Render Driver", "Microsoft WARP", "llvmpipe (LLVM)", "SwiftShader"] {
            assert!(software_renderer(gpu));
        }
        assert!(!software_renderer("Intel(R) HD Graphics 4400"));
        assert!(vk_devices("deviceType = PHYSICAL_DEVICE_TYPE_CPU\r\ndeviceName = llvmpipe\r\n")
            .contains("só renderização por software"));
    }

    #[test]
    fn packaged_helper_is_an_x64_windows_gui_binary() {
        assert_eq!(&HELPER[..2], b"MZ");
        let pe = u32::from_le_bytes(HELPER[60..64].try_into().unwrap()) as usize;
        assert_eq!(&HELPER[pe..pe+4], b"PE\0\0");
        assert_eq!(&HELPER[pe+4..pe+6], &[0x64, 0x86]);
        assert_eq!(&HELPER[pe+92..pe+94], &[2, 0]); // Windows GUI subsystem
    }
}
