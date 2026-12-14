//! Local, non-launching prerequisite checks and privacy-safe exit guidance.
use crate::{compat, install, saves};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::Path,
    process::ExitStatus,
    time::{Duration, SystemTime},
};

pub const STARTUP_GRACE: Duration = Duration::from_secs(15);

/// A wrapper may report exit code zero even if its game window never appeared.
pub fn launch_exit_message(status: ExitStatus, early: bool) -> Option<String> {
    match (status.success(), early) {
        (true, false) => None,
        (true, true) => Some("O processo encerrou logo depois de iniciar, sem retornar erro. Se a janela não apareceu, rode Verificar prontidão e tente o Perfil Leve.".into()),
        (false, true) => Some(format!("O jogo encerrou logo depois de iniciar ({status}).")),
        (false, false) => Some(format!("O processo do jogo terminou com erro ({status}).")),
    }
}

#[derive(Debug)]
pub struct Readiness {
    pub ready: bool,
    pub message: String,
    pub missing_runtime: Option<compat::MissingRuntime>,
}

/// Checks the core files, the local inventory (when present), the x64 player
/// image, and the selected runner on PATH. Does not write or start anything.
/// A ready result is not a test of the GPU driver or a promise the game starts.
pub fn check(root: &Path, version: Option<&install::Installed>) -> Readiness {
    match check_local(root, version) {
        Ok(message) => Readiness {
            ready: true,
            message,
            missing_runtime: None,
        },
        Err(error) => {
            let missing_runtime = error.downcast_ref::<compat::MissingRuntime>().copied();
            let message = match missing_runtime {
                Some(runtime) => format!("{runtime} {}", runtime.next_step()),
                None => format!("{error:#}"),
            };
            Readiness {
                ready: false,
                message,
                missing_runtime,
            }
        }
    }
}

fn check_local(root: &Path, version: Option<&install::Installed>) -> Result<String> {
    let version = version.context("Instale o jogo antes de verificar se está pronto.")?;
    install::verify_installed(root, version).context("Verificação da instalação não passou")?;
    let exe = install::executable_path(root, version)?;
    verify_image(&exe).context("O executável x64 não pôde ser validado. Use Reparar.")?;
    verify_unity_backend(&exe).context("Dependência do Unity incompleta. Use Reparar.")?;
    compat::check_runtime(root, &exe)?;
    let runner = if compat::uses_compat(&exe) {
        format!(
            " {} encontrado; o runtime ainda pode precisar de preparo na primeira abertura.",
            compat::selected_runner(root)?.label()
        )
    } else {
        String::new()
    };
    let inventory = if version.has_hash_inventory() {
        " Presença e tamanho conferidos pelo inventário."
    } else {
        " Versão antiga: não há inventário completo."
    };
    Ok(format!(
        "Checagem local passou: executável x64 e arquivos essenciais. O jogo não foi aberto.{inventory}{runner}"
    ))
}

fn verify_image(exe: &Path) -> Result<()> {
    let mut file = File::open(exe)?;
    let mut header = [0_u8; 64];
    file.read_exact(&mut header)?;
    if exe
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        ensure!(
            &header[..2] == b"MZ",
            "assinatura do executável Windows inválida"
        );
        let offset = u32::from_le_bytes(header[60..64].try_into().unwrap());
        ensure!(offset >= 64, "cabeçalho do executável Windows inválido");
        file.seek(SeekFrom::Start(u64::from(offset)))?;
        let mut pe = [0_u8; 26];
        file.read_exact(&mut pe)?;
        let image = u16::from_le_bytes([pe[22], pe[23]]);
        ensure!(
            &pe[..6] == b"PE\0\0\x64\x86"
                && pe[24..26] == [0x0b, 0x02]
                && image & 0x0002 != 0
                && image & 0x2000 == 0,
            "o arquivo não é um aplicativo Windows x64"
        );
    } else {
        ensure!(
            &header[..7] == b"\x7fELF\x02\x01\x01"
                && matches!(header[16..18], [2 | 3, 0])
                && header[18..20] == [0x3e, 0],
            "o arquivo não é um aplicativo Linux x64"
        );
    }
    Ok(())
}

fn verify_unity_backend(exe: &Path) -> Result<()> {
    let parent = exe.parent().context("pasta do jogo inválida")?;
    let stem = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .context("nome do jogo inválido")?;
    let windows = exe
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    let non_empty =
        |file: &Path| fs::metadata(file).is_ok_and(|meta| meta.is_file() && meta.len() != 0);
    let data = parent.join(format!("{stem}_Data"));
    // Some older releases did not have an install inventory. Check runtime
    // artifacts when the payload identifies its backend, without assuming
    // every old Linux TAR.GZ or Windows package used the same backend.
    if data.join("il2cpp_data").is_dir() {
        ensure!(
            non_empty(&parent.join(if windows {
                "GameAssembly.dll"
            } else {
                "GameAssembly.so"
            })),
            "biblioteca GameAssembly ausente"
        );
        ensure!(
            non_empty(&data.join("il2cpp_data/Metadata/global-metadata.dat")),
            "metadados do IL2CPP ausentes"
        );
    } else if data.join("Managed").is_dir() {
        ensure!(
            non_empty(&data.join("Managed/Assembly-CSharp.dll")),
            "código gerenciado do jogo ausente"
        );
        if windows {
            ensure!(
                non_empty(&parent.join("MonoBleedingEdge/EmbedRuntime/mono-2.0-bdwgc.dll")),
                "runtime Mono do jogo ausente"
            );
        }
        // Legacy Unity Linux layouts varied by version; the inventory or
        // core validation verifies their shipped .so and data files.
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hint {
    Graphics,
    Runtime,
    Memory,
    Space,
    Permissions,
    GameFiles,
}

impl Hint {
    fn guidance(&self) -> &'static str {
        match self {
            Self::Graphics => {
                "O jogo não conseguiu preparar os gráficos. Confira o driver da GPU e tente iniciar com o Perfil Leve."
            }
            Self::Runtime => {
                "Uma dependência do jogo não carregou. Rode Verificar prontidão e use Reparar se houver arquivos ausentes. Se estiver no Windows e faltar o Visual C++, instale o redistribuível x64 oficial da Microsoft."
            }
            Self::Memory => {
                "Há indícios de falta de memória. Feche aplicativos pesados e tente com o Perfil Leve."
            }
            Self::Space => {
                "Não foi possível gravar por falta de espaço. Libere espaço no disco do jogo e do perfil e abra novamente."
            }
            Self::Permissions => {
                "O jogo não conseguiu acessar um arquivo necessário. Confira as permissões da pasta e se o antivírus bloqueou algum arquivo; não rode o jogo como administrador."
            }
            Self::GameFiles => {
                "Há indícios de um arquivo necessário ausente ou corrompido. Rode Verificar prontidão e, se necessário, Reparar."
            }
        }
    }
}

fn inspect_log(log: &[u8]) -> Option<Hint> {
    // Match specific failure phrases, not ordinary startup logging. Never
    // return file contents, paths, account identifiers, or arbitrary text.
    let log = String::from_utf8_lossy(log).to_ascii_lowercase();
    let sets: &[(&[&str], Hint)] = &[
        (
            &[
                "no space left on device",
                "not enough space on the disk",
                "disk full",
            ],
            Hint::Space,
        ),
        (
            &[
                "out of memory",
                "could not allocate memory",
                "allocation failed - out of memory",
            ],
            Hint::Memory,
        ),
        (
            &[
                "failed to initialize graphics",
                "failed to create d3d",
                "failed to create vulkan instance",
                "no supported graphics device",
                "failed to initialize player graphics",
                "dxgi_error_device_removed",
                "dxgi_error_device_hung",
            ],
            Hint::Graphics,
        ),
        (
            &[
                "entrypointnotfoundexception",
                "dllnotfoundexception",
                "vcruntime140.dll was not found",
                "msvcp140.dll was not found",
            ],
            Hint::Runtime,
        ),
        (
            &[
                "failed to load mono",
                "failed to load il2cpp",
                "failed to find data directory",
                "failed to load player data",
            ],
            Hint::GameFiles,
        ),
        (
            &[
                "unauthorizedaccessexception",
                "permission denied",
                "access is denied",
            ],
            Hint::Permissions,
        ),
    ];
    // If there are several failures, prefer the last one emitted.
    sets.iter()
        .filter_map(|(markers, hint)| {
            markers
                .iter()
                .filter_map(|needle| log.rfind(needle))
                .max()
                .map(|at| (at, hint))
        })
        .max_by_key(|(at, _)| *at)
        .map(|(_, hint)| *hint)
}

fn fresh_log(path: &Path, started: SystemTime) -> Option<File> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.modified().ok()? < started {
        return None;
    }
    Some(file)
}

/// Only offer a real Player.log belonging to the launched profile and attempt.
pub fn current_player_log(root: &Path, executable: &Path, started: SystemTime) -> Option<std::path::PathBuf> {
    let profile = saves::profile_for_game(root, executable).ok()??;
    let log = profile.join("Player.log");
    fresh_log(&log, started)?;
    Some(log)
}

fn tail_if_fresh(path: &Path, started: SystemTime) -> Option<Vec<u8>> {
    const MAX_BYTES: u64 = 128 * 1024;
    let mut file = fresh_log(path, started)?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(MAX_BYTES)))
        .ok()?;
    let mut data = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut data).ok()?;
    Some(data)
}

/// The executable must identify the just-closed player (not the current
/// release listing). Capture `started` before spawning so old logs are ignored.
pub fn diagnose_exit(
    root: &Path,
    executable: &Path,
    status: ExitStatus,
    started: SystemTime,
) -> Option<String> {
    if status.success() { return None; }
    let early = started.elapsed().is_ok_and(|elapsed| elapsed < STARTUP_GRACE);
    inspect_exit(root, executable, status, started, early).message
}

pub struct ExitReview {
    pub message: Option<String>,
    pub reference: Option<(std::path::PathBuf, SystemTime)>,
}

/// Use the time-to-exit measured by the launcher, not time spent waiting
/// for the worker. A successful wrapper exit alone is not proof of gameplay.
pub fn inspect_exit(
    root: &Path, executable: &Path, status: ExitStatus, started: SystemTime, early: bool,
) -> ExitReview {
    if status.success() && !early { return ExitReview { message: None, reference: None }; }
    let tail = saves::profile_for_game(root, executable).ok().flatten()
        .and_then(|profile| tail_if_fresh(&profile.join("Player.log"), started))
        .filter(|data| !data.is_empty());
    let reference = tail.as_ref().map(|_| (executable.to_owned(), started));
    let from_log = tail.as_deref().and_then(inspect_log);
    if status.success() {
        let message = from_log.map(|hint| hint.guidance().to_owned())
            .or_else(|| launch_exit_message(status, early));
        return ExitReview { message, reference };
    }

    let runtime = compat::uses_compat(executable);
    let code = status.code().map(|v| v as u32);
    let hint_from_status = match code {
        Some(0xc000_0135 | 0xc000_007b | 0xc000_0139) => Some(Hint::Runtime),
        Some(0xc000_0017) => Some(Hint::Memory),
        Some(0x887a_0005 | 0x887a_0006) => Some(Hint::Graphics),
        _ => None,
    };
    let hint = hint_from_status.or(from_log);
    let title = if early {
        "O jogo fechou logo após abrir."
    } else {
        "O jogo fechou com erro."
    };
    #[cfg(target_os = "linux")]
    let signal_advice = {
        use std::os::unix::process::ExitStatusExt;
        match status.signal() {
            Some(9) => Some(
                "O processo foi interrompido à força; não dá para saber a causa só pelo código. Se repetir, verifique o uso de memória e tente com o Perfil Leve.",
            ),
            Some(15) => Some(
                "O processo recebeu um pedido para encerrar. Se você não o fechou, confira se o sistema encerrou a sessão ou reiniciou.",
            ),
            _ => None,
        }
    };
    #[cfg(not(target_os = "linux"))]
    let signal_advice: Option<&str> = None;
    let advice = if let Some(hint) = hint {
        hint.guidance()
    } else if let Some(advice) = signal_advice {
        advice
    } else if runtime && matches!(code, Some(126 | 127)) {
        "O runtime de compatibilidade não conseguiu iniciar um componente. Rode Verificar prontidão e confira a instalação do Wine ou do umu-run escolhido."
    } else if runtime {
        "Não foi possível identificar a causa. Rode Verificar prontidão, confira o runtime selecionado e tente com o Perfil Leve."
    } else {
        "Não foi possível identificar a causa. Rode Verificar prontidão e tente abrir com o Perfil Leve. Se voltar a acontecer, envie um relatório."
    };
    ExitReview { message: Some(format!("{title} {advice} ({status})")), reference }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn immediate_process_exit_uses_only_the_launched_attempt_and_never_echoes_log_data() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let player = root.join("CostaLivre2.exe");
        let log = root.join("wine-prefix/drive_c/users/test/AppData/LocalLow/DefaultCompany/Costa Livre 2/Player.log");
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(&log, b"Out of memory: local-private-identifier").unwrap();
        let started = SystemTime::now() - Duration::from_secs(1);
        File::open(&log).unwrap().set_modified(started - Duration::from_secs(60)).unwrap();
        let run = |script| std::process::Command::new("sh").arg("-c").arg(script).status().unwrap();
        let clean = run("exit 0");
        let failed = run("exit 127");
        let old = inspect_exit(root, &player, clean, started, true);
        assert!(old.reference.is_none());
        assert!(old.message.unwrap().contains("sem retornar erro"));
        fs::write(&log, []).unwrap();
        let empty = inspect_exit(root, &player, failed, started, true);
        assert!(empty.reference.is_none());
        assert!(empty.message.unwrap().contains("runtime"));
        fs::write(&log, b"Failed to create D3D - local-private-identifier").unwrap();
        for status in [clean, failed] {
            let review = inspect_exit(root, &player, status, started, true);
            assert_eq!(review.reference, Some((player.clone(), started)));
            let message = review.message.unwrap();
            assert!(message.contains("driver da GPU"));
            assert!(!message.contains("local-private"));
        }
        assert!(inspect_exit(root, &player, clean, started, false).message.is_none());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn early_success_is_diagnostic_but_normal_shutdown_is_not_an_error() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        let clean = ExitStatus::from_raw(0);
        #[cfg(unix)]
        let failed = ExitStatus::from_raw(1 << 8);
        #[cfg(windows)]
        let failed = ExitStatus::from_raw(1);
        assert!(launch_exit_message(clean, true).unwrap().contains("sem retornar erro"));
        assert!(launch_exit_message(clean, false).is_none());
        assert!(launch_exit_message(failed, true).unwrap().contains("logo depois de iniciar"));
        assert!(launch_exit_message(failed, false).unwrap().contains("terminou com erro"));
    }

    #[test]
    fn no_install_has_actionable_result_and_no_side_effects() {
        let root = tempfile::tempdir().unwrap();
        let result = check(root.path(), None);
        assert!(!result.ready);
        assert!(result.message.contains("Instale"));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn rejects_non_image_and_accepts_valid_x64_header() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("Costa Livre 2.exe");
        fs::write(&exe, [0; 96]).unwrap();
        assert!(verify_image(&exe).is_err());
        let mut image = [0; 96];
        image[..2].copy_from_slice(b"MZ");
        image[60] = 64;
        image[64..70].copy_from_slice(b"PE\0\0\x64\x86");
        image[86] = 2;
        image[88..90].copy_from_slice(&[0x0b, 0x02]);
        fs::write(&exe, image).unwrap();
        assert!(verify_image(&exe).is_ok());
        image[69] = 0x01;
        fs::write(&exe, image).unwrap();
        assert!(verify_image(&exe).is_err());
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn checks_a_native_install_without_starting_it_and_reports_missing_core_file() {
        let dir = tempfile::tempdir().unwrap();
        let payload = dir.path().join("versions/v1");
        let data = payload.join("Costa Livre 2_Data");
        fs::create_dir_all(&data).unwrap();
        let mut image = [0_u8; 96];
        #[cfg(windows)]
        let (extension, player) = {
            image[..2].copy_from_slice(b"MZ");
            image[60] = 64;
            image[64..70].copy_from_slice(b"PE\0\0\x64\x86");
            image[86] = 2;
            image[88..90].copy_from_slice(&[0x0b, 0x02]);
            ("exe", "UnityPlayer.dll")
        };
        #[cfg(target_os = "linux")]
        let (extension, player) = {
            image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            image[16..20].copy_from_slice(&[2, 0, 0x3e, 0]);
            ("x86_64", "UnityPlayer.so")
        };
        let executable = format!("Costa Livre 2.{extension}");
        fs::write(payload.join(&executable), image).unwrap();
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(payload.join(&executable), fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        fs::write(payload.join(player), b"fake runtime").unwrap();
        fs::write(data.join("globalgamemanagers"), b"fake data").unwrap();
        let installed: install::Installed = serde_json::from_value(serde_json::json!({
            "tag": "v1", "asset_id": 1, "directory": "v1", "executable": executable, "published": ""
        }))
        .unwrap();
        let result = check(dir.path(), Some(&installed));
        assert!(result.ready, "{}", result.message);
        assert!(result.message.contains("não há inventário completo"));
        assert!(!dir.path().join("game.lock").exists());
        fs::remove_file(payload.join(player)).unwrap();
        assert!(!check(dir.path(), Some(&installed)).ready);
    }

    #[test]
    fn identifies_a_missing_backend_without_guessing_for_legacy_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("Costa Livre 2.exe");
        let data = dir.path().join("Costa Livre 2_Data");
        assert!(verify_unity_backend(&exe).is_ok());
        fs::create_dir_all(data.join("Managed")).unwrap();
        assert!(verify_unity_backend(&exe).is_err());
        fs::write(data.join("Managed/Assembly-CSharp.dll"), b"managed").unwrap();
        assert!(verify_unity_backend(&exe).is_err());
        let runtime = dir.path().join("MonoBleedingEdge/EmbedRuntime");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(runtime.join("mono-2.0-bdwgc.dll"), b"native").unwrap();
        assert!(verify_unity_backend(&exe).is_ok());
    }

    #[test]
    fn fresh_log_checks_are_bounded_and_avoid_benign_messages() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("Player.log");
        let mut body = vec![b'x'; 140 * 1024];
        body.extend_from_slice(b"\nD3D11 initialized\n");
        fs::write(&log, body).unwrap();
        assert!(tail_if_fresh(&log, SystemTime::now() + Duration::from_secs(1)).is_none());
        let data = tail_if_fresh(&log, SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(data.len(), 128 * 1024);
        assert_eq!(inspect_log(&data), None);
        assert_eq!(
            inspect_log(b"Failed to create D3D11 device; user profile path"),
            Some(Hint::Graphics)
        );
        assert_eq!(
            inspect_log(b"DLLNotFoundException: x\nOut of memory"),
            Some(Hint::Memory)
        );
    }

    #[cfg(unix)]
    #[test]
    fn successful_close_is_never_a_crash() {
        use std::os::unix::process::ExitStatusExt;
        let now = SystemTime::now();
        let root = Path::new(".");
        let game = Path::new("Costa Livre 2.exe");
        assert!(diagnose_exit(root, game, ExitStatus::from_raw(0), now).is_none());
        assert!(
            diagnose_exit(root, game, ExitStatus::from_raw(127 << 8), now)
                .unwrap()
                .contains("runtime")
        );
    }

    #[cfg(windows)]
    #[test]
    fn missing_windows_dll_has_actionable_diagnosis() {
        use std::os::windows::process::ExitStatusExt;
        let diagnosis = diagnose_exit(
            Path::new("."),
            Path::new("Costa Livre 2.exe"),
            ExitStatus::from_raw(0xc000_0135),
            SystemTime::now(),
        )
        .unwrap();
        assert!(diagnosis.contains("dependência"));
    }
}
