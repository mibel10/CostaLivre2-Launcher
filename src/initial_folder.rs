//! The first install selects a *parent*, not an existing managed library.
//! No game assets or persistent library markers are written by the picker.
use anyhow::{Context, Result};
use std::path::PathBuf;

#[cfg(windows)]
pub fn pick() -> Result<Option<PathBuf>> {
    use windows::Win32::{
        Foundation::ERROR_CANCELLED,
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::Shell::{
            FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog,
            IFileOpenDialog, SIGDN_FILESYSPATH,
        },
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    // Always called on a dedicated worker; release the COM objects before
    // uninitializing its apartment, including on cancellation and error.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apt = Apartment;
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_DONTADDTORECENT,
        )?;
        dialog.SetTitle(windows::core::w!("Onde criar a pasta CostaLivre2?"))?;
        if let Err(e) = dialog.Show(None) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let result = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(Some(PathBuf::from(
            result.context("nome da pasta inválido")?,
        )))
    }
}

#[cfg(not(windows))]
pub fn pick() -> Result<Option<PathBuf>> {
    let title = "Onde criar a pasta CostaLivre2?";
    for (program, args) in [
        (
            "/usr/bin/zenity",
            vec!["--file-selection", "--directory", "--title", title],
        ),
        (
            "/usr/bin/kdialog",
            vec!["--getexistingdirectory", ".", "--title", title],
        ),
    ] {
        if !std::path::Path::new(program).is_file() {
            continue;
        }
        let output = std::process::Command::new(program).args(args).output()?;
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8(output.stdout).context("caminho não está em UTF-8")?;
        return Ok(Some(PathBuf::from(text.trim_end_matches(['\r', '\n']))));
    }
    anyhow::bail!("Seletor indisponível. Digite o caminho da pasta e use Aplicar.")
}
