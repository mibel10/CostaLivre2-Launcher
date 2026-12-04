use anyhow::{Context, Result, bail, ensure};
use ed25519_dalek::{Signature, VerifyingKey};
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde::Deserialize;
use std::{io::Read, time::Duration};

pub const REPO: &str = "mibel10/CostaLivre2-Downloads";
pub const MAX_ARCHIVE: u64 = 2 * 1024 * 1024 * 1024;
const API: &str = "https://api.github.com/repos/mibel10/CostaLivre2-Downloads/releases?per_page=30";
const MANIFEST: &str = "windows-update.json";
const SIGNATURE: &str = "windows-update.sig";
pub const SIGNING_KEY: Option<&str> = match option_env!("CL2_RELEASE_PUBLIC_KEY") {
    Some(s) if !s.is_empty() => Some(s),
    _ => None,
};

#[derive(Clone, Debug)]
pub struct Candidate {
    pub tag: String,
    pub asset_id: u64,
    pub size: u64,
    pub sha256: String,
    pub url: Url,
    pub published: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    size: u64,
    state: String,
    digest: Option<String>,
    browser_download_url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    release: String,
    filename: String,
    bytes: u64,
    sha256: String,
}

pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("CostaLivre2-Launcher/0.1")
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(45))
        .redirect(Policy::custom(|a| {
            let host = a.url().host_str();
            if a.previous().len() < 6
                && a.url().scheme() == "https"
                && matches!(
                    host,
                    Some(
                        "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                            | "github.com"
                    )
                )
            {
                a.follow()
            } else {
                a.error("redirecionamento de download não permitido")
            }
        }))
        .build()?)
}

fn allowed_asset_url(asset: &Asset) -> Result<Url> {
    let url = Url::parse(&asset.browser_download_url)?;
    let prefix = format!("/{REPO}/releases/download/");
    let parts = url
        .path()
        .strip_prefix(&prefix)
        .unwrap_or("")
        .split('/')
        .collect::<Vec<_>>();
    ensure!(
        url.scheme() == "https"
            && url.host_str() == Some("github.com")
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && parts.len() == 2
            && parts.iter().all(|s| !s.is_empty()),
        "arquivo fora do repositório oficial de downloads"
    );
    Ok(url)
}

fn windows_zip(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let Some(stem) = n.strip_suffix(".zip") else {
        return false;
    };
    let parts = stem
        .split(|c: char| !c.is_ascii_alphanumeric())
        .collect::<Vec<_>>();
    parts
        .iter()
        .any(|s| matches!(*s, "win" | "win64" | "windows" | "windows64"))
        && !parts.iter().any(|s| {
            matches!(
                *s,
                "symbols"
                    | "debug"
                    | "pdb"
                    | "xbox"
                    | "uwp"
                    | "android"
                    | "linux"
                    | "arm64"
                    | "x86"
                    | "win32"
            )
        })
}

fn read_small(client: &Client, url: &str, limit: usize) -> Result<Vec<u8>> {
    let response = client.get(url).send()?.error_for_status()?;
    let mut output = Vec::new();
    response.take((limit + 1) as u64).read_to_end(&mut output)?;
    ensure!(output.len() <= limit, "resposta acima do limite");
    Ok(output)
}

fn verify_manifest(raw: &[u8], sig: &str, key: &str, c: &Candidate, name: &str) -> Result<()> {
    let key: [u8; 32] = hex::decode(key)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("chave Ed25519 inválida"))?;
    let sig = Signature::from_slice(&hex::decode(sig.trim())?)?;
    VerifyingKey::from_bytes(&key)?
        .verify_strict(raw, &sig)
        .context("assinatura da release inválida")?;
    let m: Manifest = serde_json::from_slice(raw)?;
    ensure!(
        m.release == c.tag
            && m.filename == name
            && m.bytes == c.size
            && m.sha256.eq_ignore_ascii_case(&c.sha256),
        "manifesto não corresponde ao pacote"
    );
    Ok(())
}

pub fn check(client: &Client, allow_beta: bool) -> Result<Option<Candidate>> {
    let response =
        read_small(client, API, 2_000_000).context("não consegui consultar o GitHub Releases")?;
    let mut releases: Vec<Release> = serde_json::from_slice(&response)?;
    // GitHub returns a mix of version tags and beta labels; publication date is authoritative.
    releases.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    select(&releases, allow_beta, client)
}

fn select(releases: &[Release], allow_beta: bool, client: &Client) -> Result<Option<Candidate>> {
    for r in releases {
        if r.draft || (!allow_beta && r.prerelease) || r.published_at.is_none() {
            continue;
        }
        let mut zips = r
            .assets
            .iter()
            .filter(|a| a.state == "uploaded" && windows_zip(&a.name));
        let Some(a) = zips.next() else {
            continue;
        };
        if zips.next().is_some() {
            bail!(
                "há mais de um ZIP Windows na release {}; publique só um ZIP Windows x64",
                r.tag_name
            );
        }
        ensure!(
            a.size > 0 && a.size <= MAX_ARCHIVE && a.id > 0,
            "tamanho de pacote inválido"
        );
        let digest = a
            .digest
            .as_deref()
            .and_then(|s| s.strip_prefix("sha256:"))
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("o GitHub não informou um SHA-256 válido para esta release")?;
        let c = Candidate {
            tag: r.tag_name.clone(),
            asset_id: a.id,
            size: a.size,
            sha256: digest.to_ascii_lowercase(),
            url: allowed_asset_url(a)?,
            published: r.published_at.clone().unwrap(),
        };
        if let Some(key) = SIGNING_KEY {
            let companion = |name| {
                r.assets
                    .iter()
                    .find(|b| b.name == name && b.state == "uploaded")
                    .with_context(|| format!("falta o arquivo assinado {name}"))
                    .and_then(allowed_asset_url)
            };
            let raw = read_small(client, companion(MANIFEST)?.as_str(), 32_768)?;
            let sig = read_small(client, companion(SIGNATURE)?.as_str(), 512)?;
            verify_manifest(&raw, std::str::from_utf8(&sig)?, key, &c, &a.name)?;
        }
        return Ok(Some(c));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn platform_filter() {
        assert!(windows_zip("CostaLivre2-Windows-x64.zip"));
        assert!(windows_zip("CostaLivre2-win64.zip"));
        for n in [
            "CostaLivre2-Android.zip",
            "CostaLivre2-Xbox-UWP.zip",
            "Windows-symbols.zip",
            "Windows-ARM64.zip",
            "Windows-x86.zip",
            "Windows.apk",
            "Windows-Debug.zip",
        ] {
            assert!(!windows_zip(n), "{n}");
        }
    }

    fn example_url(host: &str) -> String {
        format!("https://{host}/{REPO}/releases/download/v0/CostaLivre2-Windows-x64.zip")
    }

    #[test]
    fn only_official_download_host_and_path() {
        let mut asset = Asset {
            id: 1,
            name: "Windows.zip".into(),
            size: 123,
            state: "uploaded".into(),
            digest: None,
            browser_download_url: example_url("github.com"),
        };
        assert!(allowed_asset_url(&asset).is_ok());
        asset.browser_download_url = example_url("example.invalid");
        assert!(allowed_asset_url(&asset).is_err());
        asset.browser_download_url = example_url("github.com").replace(REPO, "other/repo");
        assert!(allowed_asset_url(&asset).is_err());
    }

    #[test]
    fn rejects_modified_signed_manifest() {
        let signing_key = SigningKey::from_bytes(&[12; 32]);
        let key = hex::encode(signing_key.verifying_key().as_bytes());
        let c = Candidate {
            tag: "v0".into(),
            asset_id: 1,
            size: 123,
            sha256: "af".repeat(32),
            url: Url::parse(&example_url("github.com")).unwrap(),
            published: "2026-12-04T16:00:00Z".into(),
        };
        let raw = serde_json::to_vec(&serde_json::json!({"release":"v0","filename":"Windows.zip",
            "bytes":123,"sha256":c.sha256}))
        .unwrap();
        let signature = hex::encode(signing_key.sign(&raw).to_bytes());
        assert!(verify_manifest(&raw, &signature, &key, &c, "Windows.zip").is_ok());
        assert!(verify_manifest(&raw, &signature, &key, &c, "Android.zip").is_err());
        assert!(verify_manifest(b"{}", &signature, &key, &c, "Windows.zip").is_err());
    }
}
