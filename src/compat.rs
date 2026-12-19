//! Linux compatibility runner for the official Windows Unity build.
use anyhow::{Context, Result};
use std::{path::Path, process::Command};

/// Native games still use their own executable (including old Linux installs).
pub(crate) fn game_command(root: &Path, exe: &Path) -> Result<Command> {
    let work = exe.parent().context("pasta do jogo inválida")?;
    #[cfg(target_os = "linux")]
    if uses_compat(exe) {
        return linux::command(root, exe, work);
    }
    let _ = root;
    let mut command = Command::new(exe);
    command.current_dir(work);
    Ok(command)
}

pub fn uses_compat(exe: &Path) -> bool {
    cfg!(target_os = "linux")
        && exe
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

/// User-selected Linux runtime. Each runtime owns a distinct save prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runner {
    Wine,
    Proton,
}

impl Runner {
    pub fn alternative(self) -> Self {
        match self {
            Self::Wine => Self::Proton,
            Self::Proton => Self::Wine,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Wine => "Wine",
            Self::Proton => "Proton",
        }
    }
}

/// A choice shown for retry must actually be usable by this launcher.
pub fn available_alternative(root: &Path) -> Option<Runner> {
    #[cfg(target_os = "linux")]
    return linux::available_alternative(root);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root;
        None
    }
}

pub fn selected_runner(root: &Path) -> Result<Runner> {
    #[cfg(target_os = "linux")]
    return linux::selected_runner(root);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root;
        anyhow::bail!("Wine e Proton só são usados no Linux");
    }
}

pub fn set_runner(root: &Path, runner: Runner) -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::set_runner(root, runner);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root, runner);
        anyhow::bail!("Wine e Proton só são usados no Linux");
    }
}

/// Verify the selected runtime and its prefix without creating files or
/// starting Wine, Proton, or the game.
pub(crate) fn check_runtime(root: &Path, exe: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    if uses_compat(exe) {
        return linux::check_runtime(root);
    }
    let _ = (root, exe);
    Ok(())
}

/// A read-only hint for the library card. A bad prefix or a damaged game
/// must not be mistaken for a missing runner.
pub fn missing_runtime(root: &Path, exe: &Path) -> Option<MissingRuntime> {
    check_runtime(root, exe).err()?.downcast::<MissingRuntime>().ok()
}

/// Detect the runtime that would be selected for the Windows build without
/// creating a prefix or changing the player's runtime preference.
#[cfg(target_os = "linux")]
pub(crate) fn preflight_runner(root: &Path) -> Result<Runner> {
    linux::preflight_runner(root)
}

/// An absent runner is not a damaged game installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingRuntime {
    Wine,
    Proton,
}

impl MissingRuntime {
    pub fn button(self) -> &'static str {
        match self {
            Self::Wine => "Instalar Wine",
            Self::Proton => "Guia do Proton",
        }
    }

    pub fn guide(self) -> &'static str {
        match self {
            Self::Wine => "https://github.com/mibel10/CostaLivre2-Launcher#instalar-wine",
            Self::Proton => "https://github.com/Open-Wine-Components/umu-launcher#packaging",
        }
    }

    pub fn next_step(self) -> &'static str {
        match self {
            Self::Wine => {
                "Instale o Wine e clique em Jogar de novo. Não precisa baixar o jogo novamente."
            }
            Self::Proton => "Instale o umu-run para voltar a usar o seu perfil Proton.",
        }
    }
}

impl std::fmt::Display for MissingRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Wine => "Wine não encontrado.",
            Self::Proton => "umu-run não encontrado para seu perfil Proton.",
        })
    }
}

impl std::error::Error for MissingRuntime {}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    use super::{MissingRuntime, Runner};
    use anyhow::{Context, Result, bail, ensure};
    use std::{
        env, fs,
        io::{Read, Write},
        os::unix::fs::{DirBuilderExt, PermissionsExt},
        path::{Path, PathBuf},
        process::Command,
    };

    const SELECTION: &str = "compat-runtime";

    impl Runner {
        fn prefix(self, root: &Path) -> PathBuf {
            root.join(match self {
                Self::Wine => "wine-prefix",
                Self::Proton => "proton-prefix",
            })
        }

        fn binary(self, path: &std::ffi::OsStr) -> Option<PathBuf> {
            find(
                path,
                match self {
                    Self::Wine => &["wine", "wine64"],
                    Self::Proton => &["umu-run"],
                },
            )
        }
    }

    fn find(path: &std::ffi::OsStr, names: &[&str]) -> Option<PathBuf> {
        env::split_paths(path)
            .filter(|dir| dir.is_absolute())
            .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
            .find(|candidate| {
                fs::metadata(candidate)
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            })
    }

    fn is_prefix_dir(prefix: &Path) -> Result<bool> {
        match fs::symlink_metadata(prefix) {
            Ok(meta) if meta.is_dir() => Ok(true),
            Ok(_) => bail!("perfil de compatibilidade redirecionado ou inválido"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e).context("não consegui consultar o perfil de compatibilidade"),
        }
    }

    fn configured(root: &Path) -> Result<Option<Runner>> {
        let marker = root.join(SELECTION);
        match fs::symlink_metadata(&marker) {
            Ok(meta) => ensure!(
                meta.is_file(),
                "escolha de runtime inválida; selecione Wine ou Proton novamente"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("não consegui ler a escolha do runtime"),
        }
        let mut value = Vec::with_capacity(8);
        fs::File::open(&marker)?.take(8).read_to_end(&mut value)?;
        match value.as_slice() {
            b"wine\n" => Ok(Some(Runner::Wine)),
            b"proton\n" => Ok(Some(Runner::Proton)),
            _ => bail!("escolha de runtime inválida; selecione Wine ou Proton novamente"),
        }
    }

    // Honor legacy single-prefix installs. If both already exist without a
    // saved preference, require explicit choice rather than guessing a save.
    fn choose(root: &Path, path: &std::ffi::OsStr) -> Result<Runner> {
        if let Some(runner) = configured(root)? {
            return Ok(runner);
        }
        match (
            is_prefix_dir(&Runner::Wine.prefix(root))?,
            is_prefix_dir(&Runner::Proton.prefix(root))?,
        ) {
            (true, false) => Ok(Runner::Wine),
            (false, true) => Ok(Runner::Proton),
            (true, true) => bail!(
                "dois perfis encontrados; escolha Wine ou Proton nas configurações. Os dois perfis serão preservados."
            ),
            (false, false) if Runner::Proton.binary(path).is_some() => Ok(Runner::Proton),
            (false, false) => Ok(Runner::Wine),
        }
    }

    pub(super) fn selected_runner(root: &Path) -> Result<Runner> {
        choose(root, &env::var_os("PATH").unwrap_or_default())
    }

    pub(super) fn available_alternative(root: &Path) -> Option<Runner> {
        alternative_with_path(root, &env::var_os("PATH").unwrap_or_default())
    }

    fn alternative_with_path(root: &Path, path: &std::ffi::OsStr) -> Option<Runner> {
        let current = choose(root, path).ok()?;
        let alternative = current.alternative();
        alternative.binary(path)?;
        // Without a helper-capable runtime, an initialized prefix cannot
        // positively prove its game is closed. Do not offer a retry that fails.
        if current.binary(path).is_none()
            && matches!(classify_bridge(root, current).ok()?, Bridge::Ready(_))
        { return None; }
        is_prefix_dir(&alternative.prefix(root)).ok()?;
        Some(alternative)
    }

    pub(super) fn set_runner(root: &Path, runner: Runner) -> Result<()> {
        ensure!(
            !crate::game_process::running(root)?,
            "feche o jogo antes de trocar o runtime"
        );
        let _lease = crate::game_process::profile::lease_runtime_switch(root)
            .context("não consegui confirmar que os perfis estão livres para trocar o runtime")?;
        ensure!(
            !crate::game_process::running(root)?,
            "feche o jogo antes de trocar o runtime"
        );
        is_prefix_dir(&runner.prefix(root))?;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(match runner {
            Runner::Wine => b"wine\n",
            Runner::Proton => b"proton\n",
        })?;
        file.as_file().sync_all()?;
        _lease.check()?;
        file.persist(root.join(SELECTION))
            .context("não consegui salvar a escolha do runtime")?;
        fs::File::open(root)?.sync_all()?;
        Ok(())
    }

    fn must_have_binary(runner: Runner, path: &std::ffi::OsStr) -> Result<PathBuf> {
        runner
            .binary(path)
            .ok_or(match runner {
                Runner::Wine => MissingRuntime::Wine,
                Runner::Proton => MissingRuntime::Proton,
            })
            .map_err(Into::into)
    }

    fn check_runtime_with_path(root: &Path, path: &std::ffi::OsStr) -> Result<()> {
        preflight_with_path(root, path).map(|_| ())
    }

    fn preflight_with_path(root: &Path, path: &std::ffi::OsStr) -> Result<Runner> {
        let runner = choose(root, path)?;
        is_prefix_dir(&runner.prefix(root))?;
        must_have_binary(runner, path)?;
        Ok(runner)
    }

    pub(super) fn preflight_runner(root: &Path) -> Result<Runner> {
        preflight_with_path(root, &env::var_os("PATH").unwrap_or_default())
    }

    pub(super) fn check_runtime(root: &Path) -> Result<()> {
        check_runtime_with_path(root, &env::var_os("PATH").unwrap_or_default())
    }

    pub(crate) fn make_command(
        root: &Path,
        exe: &Path,
        work: &Path,
        path: &std::ffi::OsStr,
        ) -> Result<Command> {
        let runner = choose(root, path)?;
        make_command_for_runner(root, exe, work, path, runner)
    }

    fn make_command_for_runner(root: &Path, exe: &Path, work: &Path,
        path: &std::ffi::OsStr, runner: Runner) -> Result<Command> {
        let binary = must_have_binary(runner, path)?;
        let prefix = runner.prefix(root);
        match fs::DirBuilder::new().mode(0o700).create(&prefix) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e).context("não consegui preparar o perfil de compatibilidade"),
        }
        ensure!(is_prefix_dir(&prefix)?, "perfil de compatibilidade ausente");
        let mut command = Command::new(binary);
        // A launcher started from Steam or another Wine environment must not
        // inherit another title's prefix or runner overrides.
        command
            .current_dir(work)
            .env_remove("STEAM_COMPAT_DATA_PATH")
            .env_remove("STEAM_COMPAT_INSTALL_PATH")
            .env_remove("WINEARCH")
            .env_remove("WINELOADER")
            .env_remove("WINESERVER")
            .env("WINEPREFIX", prefix)
            .arg(exe);
        if runner == Runner::Proton {
            command
                .env("GAMEID", "0")
                .env("PROTON_VERB", "waitforexitandrun");
        }
        Ok(command)
    }

    pub(crate) fn command_for_runner(root: &Path, exe: &Path, runner: Runner) -> Result<Command> {
        let root = root.canonicalize()?;
        let exe = exe.canonicalize()?;
        let work = exe.parent().context("pasta do helper inválida")?;
        make_command_for_runner(&root, &exe, work, &env::var_os("PATH").unwrap_or_default(), runner)
    }

    pub(crate) enum Bridge { AbsentPrefix, NotInitialized, Ready(PathBuf) }

    pub(crate) fn classify_bridge(root: &Path, runner: Runner) -> Result<Bridge> {
        let prefix = runner.prefix(root);
        if !is_prefix_dir(&prefix)? { return Ok(Bridge::AbsentPrefix); }
        Ok(match find_profile(&prefix, Path::new("AppData/Local/CostaLivre2Launcher"))? {
            Some(path) => Bridge::Ready(path),
            None => Bridge::NotInitialized,
        })
    }

    pub(crate) fn existing_bridge(root: &Path, runner: Runner) -> Result<Option<PathBuf>> {
        Ok(match classify_bridge(root, runner)? {
            Bridge::AbsentPrefix => None,
            Bridge::NotInitialized => bail!("prefixo existente sem ponte Windows verificável; a manutenção não foi autorizada. Abra uma build compatível nesse perfil e tente novamente"),
            Bridge::Ready(path) => Some(path),
        })
    }

    pub(super) fn command(root: &Path, exe: &Path, work: &Path) -> Result<Command> {
        // A chooser or relative install path must not be resolved from the game's cwd.
        let root = root.canonicalize()?;
        let exe = exe.canonicalize()?;
        let work = work.canonicalize()?;
        make_command(&root, &exe, &work, &env::var_os("PATH").unwrap_or_default())
    }

    /// Locate only data in the dedicated prefix. Never read the system Wine
    /// prefix, merge unrelated profiles, or follow a profile symlink.
    pub(crate) fn profile_path(root: &Path, tail: &str) -> Result<Option<PathBuf>> {
        let runner = choose(root, &env::var_os("PATH").unwrap_or_default())?;
        find_profile(&runner.prefix(root), Path::new(tail))
    }

    fn find_profile(prefix: &Path, tail: &Path) -> Result<Option<PathBuf>> {
        if !is_prefix_dir(prefix)? {
            return Ok(None);
        }
        let users = prefix.join("drive_c/users");
        let entries = match fs::read_dir(&users) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let canonical_prefix = prefix.canonicalize()?;
        ensure!(
            users.canonicalize()?.starts_with(&canonical_prefix),
            "perfil redirecionado para fora do prefixo"
        );
        let mut matched = None;
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let target = entry.path().join(tail);
            match fs::symlink_metadata(&target) {
                Ok(meta) => {
                    ensure!(
                        meta.is_dir() && target.canonicalize()?.starts_with(&canonical_prefix),
                        "perfil de usuário redirecionado"
                    );
                    ensure!(
                        matched.is_none(),
                        "mais de um perfil de jogo encontrado no prefixo"
                    );
                    matched = Some(target);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(matched)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn binary(folder: &Path, name: &str) {
            let bin = folder.join(name);
            fs::write(&bin, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(bin, fs::Permissions::from_mode(0o700)).unwrap();
        }

        #[test]
        fn only_offers_an_installed_alternative() {
            let root = tempfile::tempdir().unwrap();
            let bin = tempfile::tempdir().unwrap();
            let path = bin.path().as_os_str();
            assert_eq!(alternative_with_path(root.path(), path), None);
            let executable = |name: &str| {
                let binary = bin.path().join(name);
                fs::write(&binary, b"#!/bin/sh").unwrap();
                fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
            };
            executable("wine");
            executable("umu-run");
            // With no existing profile, defaults to Proton.
            assert_eq!(alternative_with_path(root.path(), path), Some(Runner::Wine));
            fs::write(root.path().join(SELECTION), b"wine\n").unwrap();
            assert_eq!(alternative_with_path(root.path(), path), Some(Runner::Proton));
            fs::remove_file(bin.path().join("umu-run")).unwrap();
            assert_eq!(alternative_with_path(root.path(), path), None);
        }

        #[test]
        fn picks_proton_then_stays_with_initialized_prefix() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().as_os_str();
            let exe = dir.path().join("Costa Livre 2.exe");
            assert_eq!(
                make_command(dir.path(), &exe, dir.path(), path)
                    .unwrap_err()
                    .downcast_ref(),
                Some(&MissingRuntime::Wine),
            );
            assert!(!dir.path().join("wine-prefix").exists());
            binary(dir.path(), "wine64");
            binary(dir.path(), "umu-run");
            let cmd = make_command(dir.path(), &exe, dir.path(), path).unwrap();
            assert_eq!(cmd.get_program(), dir.path().join("umu-run"));
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), [exe.as_os_str()]);
            let vars: std::collections::HashMap<_, _> = cmd.get_envs().collect();
            assert_eq!(
                vars[std::ffi::OsStr::new("WINEPREFIX")],
                Some(dir.path().join("proton-prefix").as_os_str())
            );
            fs::remove_file(dir.path().join("umu-run")).unwrap();
            assert_eq!(
                make_command(dir.path(), &exe, dir.path(), path)
                    .unwrap_err()
                    .downcast_ref(),
                Some(&MissingRuntime::Proton),
            );
        }

        #[test]
        fn explicit_switch_keeps_both_profiles_and_checks_without_creating_prefix() {
            let _serial = crate::game_process::profile::test_serial();
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let path = root.as_os_str();
            let exe = root.join("Costa Livre 2.exe");
            binary(root, "wine");
            binary(root, "umu-run");
            check_runtime_with_path(root, path).unwrap();
            assert!(!root.join("wine-prefix").exists());
            assert!(!root.join("proton-prefix").exists());

            let tail = Path::new("AppData/LocalLow/DefaultCompany/Costa Livre 2");
            let wine = root.join("wine-prefix/drive_c/users/wineuser").join(tail);
            let proton = root
                .join("proton-prefix/drive_c/users/steamuser")
                .join(tail);
            fs::create_dir_all(&wine).unwrap();
            fs::create_dir_all(&proton).unwrap();
            fs::write(wine.join("save"), b"wine").unwrap();
            fs::write(proton.join("save"), b"proton").unwrap();
            fs::create_dir_all(root.join("active")).unwrap();
            fs::write(root.join("active/1.json"), br#"{"tag":"v1","asset_id":1,"directory":"fixture","executable":"CostaLivre2.exe","published":""}"#).unwrap();
            assert!(crate::install::selected(root).is_some());
            assert!(choose(root, path).is_err());
            set_runner(root, Runner::Wine).unwrap();
            assert_eq!(
                profile_path(root, tail.to_str().unwrap()).unwrap(),
                Some(wine.clone())
            );
            let lease = crate::install::lease_profile(root).unwrap();
            assert!(set_runner(root, Runner::Proton).is_err());
            drop(lease);
            set_runner(root, Runner::Proton).unwrap();
            let command = make_command(root, &exe, root, path).unwrap();
            assert_eq!(command.get_program(), root.join("umu-run"));
            assert_eq!(
                profile_path(root, tail.to_str().unwrap()).unwrap(),
                Some(proton.clone())
            );
            fs::remove_file(root.join("umu-run")).unwrap();
            assert_eq!(
                check_runtime_with_path(root, path)
                    .unwrap_err()
                    .downcast_ref(),
                Some(&MissingRuntime::Proton)
            );
            assert_eq!(fs::read(wine.join("save")).unwrap(), b"wine");
            assert_eq!(fs::read(proton.join("save")).unwrap(), b"proton");
        }

        #[test]
        fn incomplete_bridge_allows_only_normal_bootstrap_no_maintenance() {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("wine-prefix/drive_c/users/wineuser/AppData/Local");
            fs::create_dir_all(&path).unwrap();
            assert!(matches!(classify_bridge(root.path(), Runner::Wine).unwrap(), Bridge::NotInitialized));
            assert!(existing_bridge(root.path(), Runner::Wine).is_err());
            let bridge = path.join("CostaLivre2Launcher");
            fs::create_dir(&bridge).unwrap();
            assert_eq!(existing_bridge(root.path(), Runner::Wine).unwrap(), Some(bridge));
        }

        #[test]
        fn selected_symlink_prefix_cannot_redirect_to_another_profile() {
            let _serial = crate::game_process::profile::test_serial();
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let other = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(other.path(), root.join("wine-prefix")).unwrap();
            assert!(set_runner(root, Runner::Wine).is_err());
            assert!(find_profile(&root.join("wine-prefix"), Path::new("games")).is_err());
        }

        #[test]
        fn finds_save_profile_without_assuming_a_wine_username() {
            let dir = tempfile::tempdir().unwrap();
            let tail = Path::new("AppData/LocalLow/DefaultCompany/Costa Livre 2");
            assert_eq!(find_profile(dir.path(), tail).unwrap(), None);
            let target = dir.path().join("drive_c/users/steamuser").join(tail);
            fs::create_dir_all(&target).unwrap();
            assert_eq!(find_profile(dir.path(), tail).unwrap(), Some(target));
            fs::create_dir_all(dir.path().join("drive_c/users/other").join(tail)).unwrap();
            assert!(find_profile(dir.path(), tail).is_err());
        }
    }
}
