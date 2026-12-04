use anyhow::{Result, ensure};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

fn safe_tag(tag: Option<&str>) -> &str {
    tag.filter(|t| {
        !t.is_empty()
            && t.len() <= 90
            && t.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'+'))
    })
    .unwrap_or("não instalada ou tag indisponível")
}

#[derive(Clone, Copy, Default)]
pub enum Stage {
    #[default]
    Unknown,
    Check,
    Install,
    Start,
    Friends,
    Restore,
}
impl Stage {
    fn label(self) -> &'static str {
        match self {
            Self::Unknown => "não informada",
            Self::Check => "buscar atualização",
            Self::Install => "baixar/instalar atualização",
            Self::Start => "abrir o jogo",
            Self::Friends => "sincronizar amigos",
            Self::Restore => "voltar de versão",
        }
    }
}

/// Deliberately excludes usernames, paths, network URLs, session identifiers, logs and tokens.
pub fn draft(platform: &str, tag: Option<&str>, stage: Stage) -> String {
    format!(
        "Relatório de bug · Costa Livre 2 Launcher\n\nLauncher: {}\nJogo: {}\nSistema: {} x64\nÚltima etapa com falha: {}\n\nO que você estava tentando fazer?\n\nComo reproduzir?\n1. \n2. \n\nO que esperava?\n\nO que aconteceu?\n",
        env!("CARGO_PKG_VERSION"),
        safe_tag(tag),
        if platform == "Windows" {
            "Windows"
        } else {
            "Linux"
        },
        stage.label()
    )
}

pub fn save(root: &Path, body: &str) -> Result<PathBuf> {
    ensure!(
        !body.trim().is_empty() && body.len() <= 32_768,
        "Relatório vazio ou acima do limite."
    );
    let dir = root.join("reports");
    fs::create_dir_all(&dir)?;
    ensure!(
        !fs::symlink_metadata(&dir)?.file_type().is_symlink(),
        "Pasta de relatórios redirecionada."
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            fs::symlink_metadata(&dir)?.file_attributes() & 0x400 == 0,
            "Pasta de relatórios redirecionada."
        );
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = dir.join(format!("report-{now}.txt"));
    let mut f = NamedTempFile::new_in(&dir)?;
    f.write_all(body.as_bytes())?;
    f.as_file().sync_all()?;
    f.persist_noclobber(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_draft_has_no_local_path_and_export_keeps_reviewed_text() {
        let d = draft("Linux", Some("/home/alguem"), Stage::Install);
        assert!(!d.contains("/home/"));
        assert!(d.contains("baixar/instalar"));
        let r = tempfile::tempdir().unwrap();
        let p = save(r.path(), "Texto revisado").unwrap();
        assert_eq!(fs::read_to_string(p).unwrap(), "Texto revisado");
        assert!(save(r.path(), "  ").is_err());
    }
}
