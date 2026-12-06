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
    use super::MissingRuntime;
    use anyhow::{Context, Result, bail, ensure};
    use std::{
        env, fs,
        os::unix::fs::{DirBuilderExt, PermissionsExt},
        path::{Path, PathBuf},
        process::Command,
    };

    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    enum Runner {
        Wine,
        Proton,
    }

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

    // Keep using the initialized prefix even when a second runtime is installed.
    // Do not silently show an empty profile because a runtime disappeared.
    fn choose(root: &Path, path: &std::ffi::OsStr) -> Result<Runner> {
        match (
            Runner::Wine.prefix(root).exists(),
            Runner::Proton.prefix(root).exists(),
        ) {
            (true, false) => Ok(Runner::Wine),
            (false, true) => Ok(Runner::Proton),
            (true, true) => bail!(
                "dois perfis de compatibilidade encontrados; mantenha apenas o perfil escolhido na pasta da instalação (faça backup do outro)"
            ),
            (false, false) if Runner::Proton.binary(path).is_some() => Ok(Runner::Proton),
            (false, false) => Ok(Runner::Wine),
        }
    }

    pub(crate) fn make_command(
        root: &Path,
        exe: &Path,
        work: &Path,
        path: &std::ffi::OsStr,
    ) -> Result<Command> {
        let runner = choose(root, path)?;
        let binary = runner.binary(path).ok_or(match runner {
            Runner::Wine => MissingRuntime::Wine,
            Runner::Proton => MissingRuntime::Proton,
        })?;
        let prefix = runner.prefix(root);
        match fs::DirBuilder::new().mode(0o700).create(&prefix) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e).context("não consegui preparar o perfil de compatibilidade"),
        }
        ensure!(
            fs::symlink_metadata(&prefix)?.is_dir(),
            "perfil de compatibilidade redirecionado"
        );
        let mut command = Command::new(binary);
        command.current_dir(work).env("WINEPREFIX", prefix).arg(exe);
        if runner == Runner::Proton {
            command
                .env("GAMEID", "0")
                .env("PROTON_VERB", "waitforexitandrun");
        }
        Ok(command)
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
