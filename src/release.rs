use anyhow::{Context, Result, bail, ensure};
use ed25519_dalek::{Signature, VerifyingKey};
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde::Deserialize;
use std::{io::Read, sync::Mutex, time::Duration};

pub const REPO: &str = "mibel10/CostaLivre2-Downloads";
pub const MAX_ARCHIVE: u64 = 2 * 1024 * 1024 * 1024;
const API: &str = "https://api.github.com/repos/mibel10/CostaLivre2-Downloads/releases";
const RELEASES_PER_PAGE: usize = 30;
const RELEASE_PAGE_LIMIT: usize = 10;
pub const SIGNING_KEY: Option<&str> = match option_env!("CL2_RELEASE_PUBLIC_KEY") {
    Some(s) if !s.is_empty() => Some(s),
    _ => None,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
}

impl Platform {
    pub fn current() -> Result<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("windows", "x86_64") => Ok(Self::Windows),
            ("linux", "x86_64") => Ok(Self::Linux),
            _ => bail!("este launcher é para Windows e Linux x64"),
        }
    }
    /// New installs use the official native game package for this host.
    pub fn game_download() -> Result<Self> {
        Self::current()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::Linux => "Linux",
        }
    }
    fn manifest(self) -> (&'static str, &'static str) {
        match self {
            Self::Windows => ("windows-update.json", "windows-update.sig"),
            Self::Linux => ("linux-update.json", "linux-update.sig"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Archive {
    WindowsZip,
    LinuxTarGz,
}

impl Archive {
    pub fn platform(self) -> Platform {
        match self {
            Self::WindowsZip => Platform::Windows,
            Self::LinuxTarGz => Platform::Linux,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub tag: String,
    pub archive: Archive,
    pub asset_id: u64,
    pub size: u64,
    pub sha256: String,
    pub url: Url,
    pub published: String,
}

/// Metadata for the same verified package that the launcher would install.
#[derive(Clone, Debug)]
pub struct ReleaseWithRadar {
    pub candidate: Candidate,
    pub prerelease: bool,
    pub radar: PatchRadar,
    pub blocked_newer: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseHint {
    pub tag: String,
    pub url: Url,
    pub prerelease: bool,
}

#[derive(Clone, Debug)]
pub enum ReleaseAvailability {
    Available(ReleaseWithRadar),
    NoPublishedRelease,
    BetaDisabled {
        release: ReleaseHint,
        has_compatible_package: bool,
    },
    NoCompatiblePackage {
        release: ReleaseHint,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchRadar {
    pub notes: Option<String>,
    pub city_changes: Vec<String>,
    pub mission_changes: Vec<String>,
    pub download_bytes: u64,
}

const MAX_NOTES_CHARS: usize = 12_000;
const MAX_GROUP_ENTRIES: usize = 16;
const MAX_ENTRY_CHARS: usize = 280;

#[derive(Clone, Copy)]
enum RadarGroup {
    Cities,
    Missions,
}

impl PatchRadar {
    pub fn from_release_notes(notes: Option<&str>, download_bytes: u64) -> Self {
        let notes = notes.map(str::trim).filter(|body| !body.is_empty());
        let mut radar = Self {
            notes: notes.map(|body| bounded_text(body, MAX_NOTES_CHARS)),
            city_changes: Vec::new(),
            mission_changes: Vec::new(),
            download_bytes,
        };
        // Official notes use ATX headings (e.g. "## Cidades") or bold labels
        // ("**Missões:**") followed by a flat Markdown list. Raw notes stay visible
        // regardless of whether the structured radar recognises an entry.
        let mut fence: Option<(u8, usize)> = None;
        let mut section = None;
        for raw in notes.unwrap_or("").lines() {
            if raw.starts_with('\t') || raw.bytes().take_while(|b| *b == b' ').count() > 3 {
                continue; // Indented code/nested lists are not part of the radar.
            }
            let line = raw.trim();
            let runs = |marker| line.bytes().take_while(|b| *b == marker).count();
            if let Some((marker, opening)) = fence {
                let length = runs(marker);
                if length >= opening && line[length..].trim().is_empty() {
                    fence = None;
                }
                continue;
            }
            if let Some((marker, length)) = [b'`', b'~'].into_iter()
                .map(|marker| (marker, runs(marker)))
                .find(|(marker, length)| *length >= 3
                    && (*marker == b'~' || !line[*length..].contains('`')))
            {
                fence = Some((marker, length));
                continue;
            }

            let hash = runs(b'#');
            let heading = (1..=6).contains(&hash)
                && line[hash..].starts_with(char::is_whitespace);
            let bullet = ["- ", "* ", "+ "].iter().find_map(|prefix| line.strip_prefix(prefix));
            let numbered = line.split_once(". ").or_else(|| line.split_once(") "))
                .filter(|(n, _)| !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit()))
                .map(|(_, body)| body);
            let heading_text = if heading {
                let text = line[hash..].trim();
                let end = text.trim_end_matches('#');
                if end.len() < text.len() && end.ends_with(char::is_whitespace) { end.trim_end() }
                else { text }
            } else { line };
            let content = bullet.or(numbered).unwrap_or(heading_text).trim()
                .trim_matches('*').trim_matches('_').trim();
            let (label, value) = content.split_once(':').map_or((content, ""), |(k, v)| {
                (k, v.trim().trim_start_matches("**").trim())
            });
            if let Some(group) = radar_group(label) {
                if !value.is_empty() {
                    radar.add_change(group, value);
                } else if bullet.is_none() && numbered.is_none() {
                    section = Some(group);
                }
                continue;
            }
            if heading
                || (bullet.is_none()
                    && numbered.is_none()
                    && (line.starts_with("**") && line.ends_with(":**")))
            {
                section = None;
            } else if let Some(group) = section
                && (bullet.is_some() || numbered.is_some())
            {
                radar.add_change(group, content);
            }
        }
        radar
    }

    fn add_change(&mut self, group: RadarGroup, content: &str) {
        let entries = match group {
            RadarGroup::Cities => &mut self.city_changes,
            RadarGroup::Missions => &mut self.mission_changes,
        };
        if entries.len() >= MAX_GROUP_ENTRIES || content.is_empty() {
            return;
        }
        let entry = bounded_text(content, MAX_ENTRY_CHARS);
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }

    pub fn download_size_label(&self) -> String {
        for (unit, scale) in [("GiB", 1 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10)] {
            if self.download_bytes >= scale {
                let whole = self.download_bytes / scale;
                let fraction = (self.download_bytes % scale * 10 + scale / 2) / scale;
                return format!("{},{:01} {unit}", whole + fraction / 10, fraction % 10);
            }
        }
        if self.download_bytes > 0 {
            format!("{} B", self.download_bytes)
        } else {
            "Tamanho não informado".into()
        }
    }
}

fn radar_group(label: &str) -> Option<RadarGroup> {
    match label.trim().to_lowercase().as_str() {
        "cidade" | "cidades" | "mudanças nas cidades" | "city" | "cities" | "city changes" => {
            Some(RadarGroup::Cities)
        }
        "missão"
        | "missões"
        | "mudanças nas missões"
        | "mission"
        | "missions"
        | "mission changes" => Some(RadarGroup::Missions),
        _ => None,
    }
}

fn bounded_text(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let mut text: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
    body: Option<String>,
    assets: Vec<Asset>,
}

impl Release {
    fn hint(&self) -> ReleaseHint {
        // Use the official repository, never an untrusted URL from response metadata.
        let mut url = Url::parse(&format!("https://github.com/{REPO}/releases"))
            .expect("official release URL is valid");
        let raw_tag = &self.tag_name;
        if !raw_tag.is_empty()
            && raw_tag.len() <= 250
            && !matches!(raw_tag.as_str(), "." | "..")
            && !raw_tag.chars().any(char::is_control)
        {
            url.path_segments_mut()
                .expect("HTTPS URL has path segments")
                .extend(["tag", raw_tag]);
        }
        let clean_tag: String = raw_tag.chars().filter(|c| !c.is_control()).collect();
        ReleaseHint {
            tag: bounded_text(&clean_tag, 120),
            url,
            prerelease: self.prerelease,
        }
    }

    fn has_package(&self, platform: Platform) -> bool {
        self.assets
            .iter()
            .any(|asset| asset.state == "uploaded" && archive_for(&asset.name, platform).is_some())
    }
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

// An HTTPS proxy can take longer than the direct connection budget to
// establish its tunnel. Let reqwest handle routing, NO_PROXY, TLS and auth;
// only change the deadline, never read values into diagnostics.
fn connection_budget(configured: impl Fn(&str) -> bool) -> Duration {
    let proxy = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .into_iter().any(configured);
    Duration::from_secs(if proxy { 30 } else { 8 })
}

fn connect_timeout() -> Duration {
    connection_budget(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

pub fn client() -> Result<Client> {
    static CLIENT: Mutex<Option<Client>> = Mutex::new(None);
    cached_client(&CLIENT, || Ok(Client::builder()
        .user_agent(concat!("CostaLivre2-Launcher/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(connect_timeout())
        .timeout(Duration::from_secs(45))
        .redirect(redirect_policy())
        .build()?))
}

fn cached_client<T: Clone>(slot: &Mutex<Option<T>>, build: impl FnOnce() -> Result<T>) -> Result<T> {
    let mut slot = slot.lock().map_err(|_| anyhow::anyhow!("estado do cliente HTTP indisponível"))?;
    if let Some(client) = slot.as_ref() { return Ok(client.clone()); }
    let client = build()?;
    *slot = Some(client.clone());
    Ok(client)
}

pub(crate) fn redirect_policy() -> Policy {
    Policy::custom(|a| {
        let host = a.url().host_str();
        if a.previous().len() < 6
            && a.url().scheme() == "https"
            && a.url().port().is_none()
            && a.url().username().is_empty()
            && a.url().password().is_none()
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
    })
}

pub fn download_client() -> Result<reqwest::Client> {
    static CLIENT: Mutex<Option<reqwest::Client>> = Mutex::new(None);
    cached_client(&CLIENT, || Ok(reqwest::Client::builder()
        .user_agent(concat!("CostaLivre2-Launcher/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(connect_timeout())
        .read_timeout(Duration::from_secs(30))
        .redirect(redirect_policy())
        .build()?))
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
    // This exact legacy basename lacks the separator used by newer releases.
    if n == "costalivre2windows.zip" {
        return true;
    }
    let Some(stem) = n.strip_suffix(".zip") else {
        return false;
    };
    let mut parts = stem.split(|c: char| !c.is_ascii_alphanumeric()).peekable();
    let mut windows = false;
    while let Some(token) = parts.next() {
        windows |= matches!(token, "win" | "win64" | "windows" | "windows64");
        if matches!(
                token,
                "symbols"
                    | "debug"
                    | "pdb"
                    | "xbox"
                    | "uwp"
                    | "android"
                    | "linux"
                    | "arm64"
                    | "aarch64"
                    | "arm"
                    | "armv7"
                    | "i686"
                    | "i386"
                    | "i586"
                    | "x32"
                    | "win32"
                    | "macos"
                    | "osx"
                    | "launcher"
                    | "server"
            ) || (token == "x86" && parts.peek().copied() != Some("64"))
        {
            return false;
        }
    }
    windows
}

fn archive_for(name: &str, platform: Platform) -> Option<Archive> {
    if platform == Platform::Windows {
        return windows_zip(name).then_some(Archive::WindowsZip);
    }
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".tar.gz")?;
    let mut linux = false;
    let mut tokens = stem.split(|c: char| !c.is_ascii_alphanumeric()).peekable();
    while let Some(token) = tokens.next() {
        if matches!(
            token,
            "windows"
                | "windows64"
                | "win"
                | "win64"
                | "win32"
                | "xbox"
                | "uwp"
                | "android"
                | "macos"
                | "osx"
                | "arm64"
                | "aarch64"
                | "arm"
                | "armv7"
                | "i686"
                | "i386"
                | "i586"
                | "x32"
                | "pdb"
                | "debug"
                | "symbols"
                | "server"
                | "launcher"
        ) || (token == "x86" && tokens.peek().copied() != Some("64"))
        {
            return None;
        }
        linux |= matches!(token, "linux" | "linux64");
    }
    linux.then_some(Archive::LinuxTarGz)
}

#[derive(Debug)]
struct ReleaseRateLimit(Duration);

impl std::fmt::Display for ReleaseRateLimit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "limite de consultas do GitHub; nova tentativa em {} s", self.0.as_secs())
    }
}

impl std::error::Error for ReleaseRateLimit {}

pub fn rate_limit_wait(error: &anyhow::Error) -> Option<Duration> {
    error.downcast_ref::<ReleaseRateLimit>().map(|limited| limited.0)
}

fn read_small(client: &Client, url: &str, limit: usize) -> Result<Vec<u8>> {
    let response = client.get(url).send()?;
    let headers = response.headers();
    let seconds = |name: &str| headers.get(name)?.to_str().ok()?.parse::<u64>().ok();
    if response.status().as_u16() == 429
        || (response.status().as_u16() == 403
            && (seconds("x-ratelimit-remaining") == Some(0) || seconds("retry-after").is_some()))
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        let wait = seconds("retry-after")
            .or_else(|| seconds("x-ratelimit-reset").map(|reset| reset.saturating_sub(now)))
            .unwrap_or(600).saturating_add(1).clamp(30, 86_400);
        return Err(ReleaseRateLimit(Duration::from_secs(wait)).into());
    }
    let response = response.error_for_status()?;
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
    Ok(check_with_radar(client, allow_beta)?.map(|release| release.candidate))
}

pub fn check_with_radar(client: &Client, allow_beta: bool) -> Result<Option<ReleaseWithRadar>> {
    Ok(match check_availability(client, allow_beta)? {
        ReleaseAvailability::Available(release) => Some(release),
        _ => None,
    })
}

fn public_releases(client: &Client) -> Result<Vec<Release>> {
    read_release_pages(|page| {
        let url = format!("{API}?per_page={RELEASES_PER_PAGE}&page={page}");
        let response = read_small(client, &url, 2_000_000)
            .context("não consegui consultar o GitHub Releases")?;
        Ok(serde_json::from_slice(&response)?)
    })
}

pub fn check_availability(client: &Client, allow_beta: bool) -> Result<ReleaseAvailability> {
    select(&public_releases(client)?, allow_beta, client, Platform::game_download()?)
}

#[derive(Clone, Copy)]
pub enum OtherDevice {
    Android,
    Xbox,
}

impl OtherDevice {
    pub fn label(self) -> &'static str {
        match self {
            Self::Android => "Android",
            Self::Xbox => "Xbox Dev Mode",
        }
    }

    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Android => &["CostaLivre2-Android.apk", "CostaLivre2Android.apk"],
            Self::Xbox => &["CostaLivre2-Xbox.appx", "CostaLivre2Xbox.appx"],
        }
    }
}

pub struct DeviceDownload {
    pub tag: String,
    pub filename: String,
    pub url: Url,
    pub prerelease: bool,
}

impl DeviceDownload {
    pub fn browser_message(&self, device: OtherDevice) -> String {
        let action = match (device, self.prerelease) {
            (_, true) => "Página da prévia aberta; escolha o pacote na release",
            (OtherDevice::Xbox, false) => "Página aberta; baixe o APPX e as dependências da mesma release",
            (OtherDevice::Android, false) => "Link entregue ao navegador; confira o download por lá",
        };
        format!("{} · {} · {}. {action}.", device.label(), self.tag, self.filename)
    }
}

pub fn other_device_download(client: &Client, device: OtherDevice) -> Result<DeviceDownload> {
    pick_device_download(&public_releases(client)?, device)
        .with_context(|| format!("Nenhum pacote de {} encontrado no catálogo oficial.", device.label()))
}

fn pick_device_download(releases: &[Release], device: OtherDevice) -> Option<DeviceDownload> {
    // Prefer a stable package for the requested device; a published preview
    // opens its release notes rather than starting a download automatically.
    [false, true].into_iter().find_map(|preview| releases.iter()
        .filter(|r| !r.draft && r.prerelease == preview && r.published_at.is_some())
        .find_map(|release| {
            let tag = release.tag_name.as_str();
            if tag.is_empty() || tag.len() > 120 || matches!(tag, "." | "..")
                || !tag.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')) {
                return None;
            }
            let (asset, download) = device.names().iter().find_map(|name| {
                let asset = release.assets.iter().find(|a| a.name == *name && a.state == "uploaded"
                    && a.size > 0 && a.size <= MAX_ARCHIVE)?;
                let url = allowed_asset_url(asset).ok()?;
                let expected = format!("https://github.com/{REPO}/releases/download/{tag}/{name}");
                (url.as_str() == expected).then_some((asset, url))
            })?;
            // Xbox users may need the companion dependency/certificate supplied
            // with this exact release, so open that release rather than an isolated file.
            let url = match (device, preview) {
                (OtherDevice::Android, false) => download,
                _ => release.hint().url,
            };
            Some(DeviceDownload { tag: tag.into(), filename: asset.name.clone(), url, prerelease: preview })
        }))
}

/// Looks up the exact installed asset regardless of channel or recency; public only.
pub fn check_installed_asset(client: &Client, tag: &str, asset_id: u64) -> Result<Candidate> {
    let release = get_published_tag(client, tag)?;
    let platform = Platform::game_download()?;
    let (asset, archive) = installed_asset(&release, tag, asset_id, platform)?;
    checked_candidate(&release, asset, archive, client, platform)
}

/// An explicitly requested repair can use a republished, verified package of
/// the same tag and platform. A normal stale download cannot silently do this.
pub fn check_repair_asset(client: &Client, tag: &str, asset_id: u64, platform: Platform) -> Result<Candidate> {
    let release = get_published_tag(client, tag)?;
    let (asset, archive) = repair_asset(&release, tag, asset_id, platform)?;
    checked_candidate(&release, asset, archive, client, platform)
}

fn get_published_tag(client: &Client, tag: &str) -> Result<Release> {
    ensure!(!tag.is_empty() && !matches!(tag, "." | "..") && tag.len() <= 250
        && !tag.chars().any(char::is_control), "tag instalada inválida");
    let mut url = Url::parse(&format!("{API}/tags"))?;
    url.path_segments_mut().expect("API has path segments").push(tag);
    let raw = read_small(client, url.as_str(), 2_000_000).context("não consegui consultar a release instalada")?;
    let release: Release = serde_json::from_slice(&raw)?;
    ensure!(release.tag_name == tag && !release.draft && release.published_at.is_some(),
        "a release instalada não está publicada");
    Ok(release)
}

fn repair_asset<'a>(release: &'a Release, tag: &str, asset_id: u64, platform: Platform) -> Result<(&'a Asset, Archive)> {
    if release.assets.iter().any(|asset| asset.id == asset_id && asset.state == "uploaded") {
        return installed_asset(release, tag, asset_id, platform);
    }
    // The tag was already checked at the API boundary; keep the invariant local too.
    ensure!(release.tag_name == tag && !release.draft && release.published_at.is_some(),
        "a release instalada não está publicada");
    desktop_asset(release, platform)?.context("a release instalada não tem pacote de reposição para esta plataforma")
}

fn installed_asset<'a>(release: &'a Release, tag: &str, asset_id: u64, platform: Platform) -> Result<(&'a Asset, Archive)> {
    ensure!(release.tag_name == tag && !release.draft && release.published_at.is_some(),
        "a release instalada não está publicada");
    let asset = release.assets.iter().find(|asset| asset.id == asset_id && asset.state == "uploaded")
        .context("o pacote exato da versão instalada não está mais publicado")?;
    let archive = archive_for(&asset.name, platform)
        .context("o pacote exato não corresponde a esta plataforma")?;
    Ok((asset, archive))
}

fn read_release_pages(
    mut fetch: impl FnMut(usize) -> Result<Vec<Release>>,
) -> Result<Vec<Release>> {
    let mut releases = Vec::new();
    for page in 1..=RELEASE_PAGE_LIMIT {
        let batch = fetch(page)?;
        let last = batch.len() < RELEASES_PER_PAGE;
        releases.extend(batch);
        if last {
            break;
        }
    }
    // GitHub pages can mix release channels; compare publication dates across pages.
    releases.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    Ok(releases)
}

fn desktop_asset(release: &Release, platform: Platform) -> Result<Option<(&Asset, Archive)>> {
    let mut matches = release
        .assets
        .iter()
        .filter(|asset| asset.state == "uploaded")
        .filter_map(|asset| archive_for(&asset.name, platform).map(|archive| (asset, archive)));
    let Some(first) = matches.next() else { return Ok(None) };
    let Some(second) = matches.next() else { return Ok(Some(first)) };
    let canonical = match platform {
        Platform::Windows => "CostaLivre2-Windows-x64.zip",
        Platform::Linux => "CostaLivre2-Linux-x64.tar.gz",
    };
    let mut preferred = None;
    let mut duplicates = false;
    for candidate in [first, second].into_iter().chain(matches) {
        if candidate.0.name.eq_ignore_ascii_case(canonical) {
            duplicates |= preferred.replace(candidate).is_some();
        }
    }
    ensure!(preferred.is_some() && !duplicates,
        "há mais de um pacote {} x64 na release {}; indique um único pacote canônico",
        platform.name(), release.tag_name);
    Ok(preferred)
}

fn asset_candidate(r: &Release, a: &Asset, archive: Archive) -> Result<Candidate> {
    ensure!(
        a.size > 0 && a.size <= MAX_ARCHIVE && a.id > 0,
        "tamanho de pacote inválido"
    );
    let digest = a.digest.as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("o GitHub não informou um SHA-256 válido para esta release")?;
    Ok(Candidate {
        tag: r.tag_name.clone(),
        archive,
        asset_id: a.id,
        size: a.size,
        sha256: digest.to_ascii_lowercase(),
        url: allowed_asset_url(a)?,
        published: r.published_at.clone().unwrap(),
    })
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BundleProof {
    pub manifest: String,
    pub signature: String,
}

fn signed_proof(
    r: &Release,
    client: &Client,
    c: &Candidate,
    platform: Platform,
    filename: &str,
    key: &str,
) -> Result<BundleProof> {
    let companion = |name| {
        r.assets.iter()
            .find(|b| b.name == name && b.state == "uploaded")
            .with_context(|| format!("falta o arquivo assinado {name}"))
            .and_then(allowed_asset_url)
    };
    let (manifest, signature) = platform.manifest();
    let manifest = String::from_utf8(read_small(client, companion(manifest)?.as_str(), 32_768)?)?;
    let signature = String::from_utf8(read_small(client, companion(signature)?.as_str(), 512)?)?;
    verify_manifest(manifest.as_bytes(), &signature, key, c, filename)?;
    Ok(BundleProof { manifest, signature })
}

fn checked_candidate(r: &Release, a: &Asset, archive: Archive, client: &Client, platform: Platform) -> Result<Candidate> {
    let c = asset_candidate(r, a, archive)?;
    if let Some(key) = SIGNING_KEY {
        signed_proof(r, client, &c, platform, &a.name, key)?;
    }
    Ok(c)
}

/// Look up the package in the official repository, not in bundle metadata.
pub(crate) fn bundle_release(client: &Client, tag: &str, asset_id: u64) -> Result<(Candidate, String, Option<BundleProof>)> {
    let r = get_published_tag(client, tag)?;
    let asset = r.assets.iter()
        .find(|asset| asset.id == asset_id && asset.state == "uploaded")
        .context("o pacote exato não está mais publicado")?;
    let archive = bundle_archive(&asset.name)?;
    let c = asset_candidate(&r, asset, archive)?;
    let proof = SIGNING_KEY
        .map(|key| signed_proof(&r, client, &c, archive.platform(), &asset.name, key))
        .transpose()?;
    Ok((c, asset.name.clone(), proof))
}

pub(crate) fn bundle_archive(filename: &str) -> Result<Archive> {
    ensure!(
        !filename.is_empty() && filename.len() <= 240
            && !filename.chars().any(|c| matches!(c, '/' | '\\' | ':') || c.is_control()),
        "nome de arquivo inválido no pacote"
    );
    let host = Platform::current()?;
    archive_for(filename, Platform::Windows)
        .or_else(|| (host == Platform::Linux).then(|| archive_for(filename, Platform::Linux)).flatten())
        .context("o pacote não é compatível com este sistema")
}

pub(crate) fn authenticate_bundle_proof(proof: &BundleProof, c: &Candidate, filename: &str) -> Result<bool> {
    let Some(key) = SIGNING_KEY else { return Ok(false) };
    check_bundle_proof(proof, c, filename, key)?;
    Ok(true)
}

fn check_bundle_proof(proof: &BundleProof, c: &Candidate, filename: &str, key: &str) -> Result<()> {
    ensure!(proof.manifest.len() <= 32_768 && proof.signature.len() <= 512, "assinatura do pacote inválida");
    verify_manifest(proof.manifest.as_bytes(), &proof.signature, key, c, filename)
}

fn select(
    releases: &[Release],
    allow_beta: bool,
    client: &Client,
    platform: Platform,
) -> Result<ReleaseAvailability> {
    let mut blocked_newer = None;
    let mut newest_allowed = None;
    let mut newest_hidden_beta = None;
    let mut hidden_beta_with_package = None;
    for r in releases {
        if r.draft || r.published_at.is_none() {
            continue;
        }
        if r.prerelease && !allow_beta {
            newest_hidden_beta.get_or_insert(r);
            if hidden_beta_with_package.is_none() && r.has_package(platform) {
                hidden_beta_with_package = Some(r);
            }
            continue;
        }
        newest_allowed.get_or_insert(r);
        if blocked_newer.is_some() && r.prerelease { continue; }
        let checked = desktop_asset(r, platform).and_then(|asset| asset.map(|(a, archive)| {
            checked_candidate(r, a, archive, client, platform)
        }).transpose());
        match checked {
            Ok(Some(candidate)) => return Ok(ReleaseAvailability::Available(ReleaseWithRadar {
                radar: PatchRadar::from_release_notes(r.body.as_deref(), candidate.size),
                prerelease: r.prerelease,
                candidate,
                blocked_newer,
            })),
            Ok(None) => {},
            Err(err) if rate_limit_wait(&err).is_some() => return Err(err),
            Err(err) if blocked_newer.is_none() => {
                blocked_newer = Some(format!("Publicação {} não utilizável: {err:#}", r.hint().tag));
            },
            Err(_) => {},
        }
    }
    if let Some(message) = blocked_newer { bail!("{message}"); }
    if let Some(beta) = hidden_beta_with_package {
        return Ok(ReleaseAvailability::BetaDisabled {
            release: beta.hint(),
            has_compatible_package: true,
        });
    }
    Ok(match (newest_allowed, newest_hidden_beta) {
        (Some(release), _) => ReleaseAvailability::NoCompatiblePackage {
            release: release.hint(),
        },
        (None, Some(beta)) => ReleaseAvailability::BetaDisabled {
            release: beta.hint(),
            has_compatible_package: false,
        },
        (None, None) => ReleaseAvailability::NoPublishedRelease,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn only_an_explicit_https_or_all_proxy_extends_the_connection_budget() {
        for key in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
            assert_eq!(connection_budget(|k| k == key), Duration::from_secs(30));
        }
        for key in ["", "HTTP_PROXY", "http_proxy", "NO_PROXY"] {
            assert_eq!(connection_budget(|k| k == key), Duration::from_secs(8));
        }
    }

    #[test]
    fn client_cache_reuses_success_and_does_not_cache_initialization_errors() {
        let slot = Mutex::new(None);
        let result: Result<std::sync::Arc<()>> = cached_client(&slot, || bail!("fixture"));
        assert!(result.is_err());
        let original = std::sync::Arc::new(());
        let first = cached_client(&slot, || Ok(original.clone())).unwrap();
        let second = cached_client(&slot, || bail!("must reuse existing pool")).unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &second));
        assert!(std::sync::Arc::ptr_eq(&first, &original));
    }

    #[test]
    fn radar_keeps_hash_labels_and_ignores_code_and_nested_bullets() {
        let notes = "## Cidades ##\n- #1: Orla\n    - código de exemplo\n````md\n```\n## Missões\n- exemplo\n````\n- Porto\n## Missões\n1) Rota do Farol";
        let radar = PatchRadar::from_release_notes(Some(notes), 10);
        assert_eq!(radar.city_changes, ["#1: Orla", "Porto"]);
        assert_eq!(radar.mission_changes, ["Rota do Farol"]);
        assert_eq!(radar.notes.as_deref(), Some(notes));
    }

    #[test]
    fn patch_radar_only_groups_explicit_notes() {
        let body = "\
Descrição geral: novo HUD e um passeio por Santa Luz.

## Cidades
- Calado: colisão no mercado corrigida.
- Calado: colisão no mercado corrigida.
### Interface
- Ajuste de contraste, sem vínculo com cidade.
**Missões:**
1. Conserto no início de Pose ou Perde.
- **Missão:** corrigido encerramento de Último Refrão.

```markdown
## Cidades
- Exemplo, não uma alteração.
```";
        let radar = PatchRadar::from_release_notes(Some(body), 3 * 1024 * 1024 / 2);
        assert_eq!(radar.notes.as_deref(), Some(body));
        assert_eq!(
            radar.city_changes,
            ["Calado: colisão no mercado corrigida."]
        );
        assert_eq!(
            radar.mission_changes,
            [
                "Conserto no início de Pose ou Perde.",
                "corrigido encerramento de Último Refrão."
            ]
        );
        assert_eq!(radar.download_size_label(), "1,5 MiB");
    }

    #[test]
    fn patch_radar_missing_notes_does_not_invent_changes() {
        let radar = PatchRadar::from_release_notes(Some("  \n"), 2048);
        assert_eq!(radar.notes, None);
        assert!(radar.city_changes.is_empty());
        assert!(radar.mission_changes.is_empty());
        assert_eq!(radar.download_size_label(), "2,0 KiB");
        assert_eq!(
            PatchRadar::from_release_notes(None, 0).download_size_label(),
            "Tamanho não informado"
        );
    }

    #[test]
    fn patch_radar_has_unicode_safe_preview_limits() {
        let body = format!("Cidade: {}", "á".repeat(MAX_NOTES_CHARS + 5));
        let radar = PatchRadar::from_release_notes(Some(&body), 12);
        assert_eq!(
            radar.notes.as_deref().unwrap().chars().count(),
            MAX_NOTES_CHARS + 1
        );
        assert_eq!(radar.city_changes[0].chars().count(), MAX_ENTRY_CHARS + 1);
        assert!(radar.city_changes[0].ends_with('…'));
        assert_eq!(radar.download_size_label(), "12 B");
    }

    #[test]
    fn platform_filter() {
        assert!(windows_zip("CostaLivre2-Windows-x64.zip"));
        assert!(windows_zip("CostaLivre2-win64.zip"));
        assert!(windows_zip("CostaLivre2Windows.zip"));
        assert!(windows_zip("COSTALIVRE2WINDOWS.ZIP"));
        assert!(!windows_zip("CostaLivre2Windows-Symbols.zip"));
        assert!(!windows_zip("CostaLivre2Windows-ARM64.zip"));
        assert!(!windows_zip("prefixCostaLivre2Windows.zip"));
        for n in [
            "CostaLivre2-Android.zip",
            "CostaLivre2-Xbox-UWP.zip",
            "Windows-symbols.zip",
            "Windows-ARM64.zip",
            "Windows-x86.zip",
            "Windows-i386.zip",
            "Windows-x32.zip",
            "Windows-macos.zip",
            "Windows.apk",
            "Windows-Debug.zip",
        ] {
            assert!(!windows_zip(n), "{n}");
        }
    }

    #[test]
    fn selects_only_the_package_for_this_platform() {
        assert_eq!(
            archive_for("CostaLivre2-Linux.tar.gz", Platform::Linux),
            Some(Archive::LinuxTarGz)
        );
        assert_eq!(
            archive_for("CostaLivre2-linux-x86_64.tar.gz", Platform::Linux),
            Some(Archive::LinuxTarGz)
        );
        assert_eq!(
            archive_for("CostaLivre2-Windows-x64.zip", Platform::Windows),
            Some(Archive::WindowsZip)
        );
        for name in [
            "CostaLivre2-Windows-x64.zip",
            "CostaLivre2-Linux-ARM64.tar.gz",
            "CostaLivre2-Linux-ARM.tar.gz",
            "CostaLivre2-Linux-armv7.tar.gz",
            "CostaLivre2-Linux-i386.tar.gz",
            "CostaLivre2-Linux-win32.tar.gz",
            "CostaLivre2-Linux-windows64.tar.gz",
            "CostaLivre2-Linux-UWP.tar.gz",
            "CostaLivre2-Linux-x86-x86_64.tar.gz",
            "CostaLivre2-Linux-x86.tar.gz",
            "CostaLivre2-Linux-Server.tar.gz",
            "CostaLivre2-Launcher-Linux.tar.gz",
            "CostaLivre2-Linux.zip",
        ] {
            assert!(archive_for(name, Platform::Linux).is_none(), "{name}");
        }
        assert!(archive_for("CostaLivre2-Linux.tar.gz", Platform::Windows).is_none());
        assert!(archive_for("CostaLivre2Windows.zip", Platform::Linux).is_none());
    }

    fn availability_release(tag: &str, prerelease: bool, draft: bool, assets: &[&str]) -> Release {
        Release {
            tag_name: tag.into(),
            draft,
            prerelease,
            published_at: Some("2026-12-04T16:00:00Z".into()),
            body: None,
            assets: assets
                .iter()
                .map(|name| Asset {
                    id: 1,
                    name: (*name).into(),
                    size: 2048,
                    state: "uploaded".into(),
                    digest: Some(format!("sha256:{}", "ab".repeat(32))),
                    browser_download_url: format!(
                        "https://github.com/{REPO}/releases/download/{tag}/{name}"
                    ),
                })
                .collect(),
        }
    }

    #[test]
    fn other_devices_use_separate_stable_releases_and_skip_desktop_assets() {
        let catalog = [
            availability_release("v4", false, false, &["CostaLivre2Windows.zip", "Microsoft.VCLibs.x64.14.00.appx"]),
            availability_release("v3-beta", true, false, &["CostaLivre2-Android.apk", "CostaLivre2-Xbox.appx"]),
            availability_release("v3", false, true, &["CostaLivre2-Android.apk"]),
            availability_release("v2", false, false, &["CostaLivre2Android.apk"]),
            availability_release("v1", false, false, &["CostaLivre2Xbox.appx"]),
        ];
        let android = pick_device_download(&catalog, OtherDevice::Android).unwrap();
        let xbox = pick_device_download(&catalog, OtherDevice::Xbox).unwrap();
        assert_eq!(android.tag, "v2");
        assert!(android.url.path().ends_with("/releases/download/v2/CostaLivre2Android.apk"));
        assert_eq!(xbox.filename, "CostaLivre2Xbox.appx");
        assert!(xbox.url.path().ends_with("/releases/tag/v1"));
        assert!(pick_device_download(&catalog[..1], OtherDevice::Android).is_none());
        let preview = pick_device_download(&catalog[..3], OtherDevice::Android).unwrap();
        assert!(preview.prerelease);
        assert!(preview.url.path().ends_with("/releases/tag/v3-beta"));
        assert!(preview.browser_message(OtherDevice::Android).contains("Página da prévia"));
        assert!(xbox.browser_message(OtherDevice::Xbox).contains("dependências da mesma release"));
        assert!(android.browser_message(OtherDevice::Android).contains("confira o download"));
    }

    #[test]
    fn other_devices_never_open_outside_repo_or_redirect_to_another_file() {
        let official = availability_release("valid", false, false, &["CostaLivre2-Android.apk"]);
        for bad in [
            "https://example.com/bad.apk".to_string(),
            format!("https://github.com/{REPO}/releases/download/fake/CostaLivre2-Android.apk"),
            format!("https://github.com/{REPO}/releases/download/new/file.exe"),
            format!("https://github.com/{REPO}/releases/download/new/CostaLivre2-Android.apk?key=1"),
        ] {
            let mut wrong = availability_release("new", false, false, &["CostaLivre2-Android.apk"]);
            wrong.assets[0].browser_download_url = bad;
            let fallback = availability_release("valid", false, false, &["CostaLivre2-Android.apk"]);
            assert_eq!(pick_device_download(&[wrong, fallback], OtherDevice::Android).unwrap().tag, "valid");
        }
        assert_eq!(pick_device_download(&[official], OtherDevice::Android).unwrap().tag, "valid");
    }

    #[test]
    fn repair_accepts_only_a_unique_replacement_of_the_same_published_tag() {
        let canonical = "CostaLivre2-Windows-x64.zip";
        let mut release = availability_release("v2", false, false, &[canonical, "CostaLivre2-Linux.tar.gz"]);
        release.assets[0].id = 42;
        assert!(installed_asset(&release, "v2", 17, Platform::Windows).is_err());
        assert_eq!(repair_asset(&release, "v2", 17, Platform::Windows).unwrap().0.id, 42);
        assert!(repair_asset(&release, "v3", 17, Platform::Windows).is_err());
        release.draft = true;
        assert!(repair_asset(&release, "v2", 17, Platform::Windows).is_err());
        let ambiguous = availability_release("v2", false, false, &[
            "CostaLivre2-Windows.zip", "CostaLivre2Windows.zip",
        ]);
        assert!(repair_asset(&ambiguous, "v2", 17, Platform::Windows).is_err());
    }

    #[test]
    fn desktop_download_targets_the_host_and_linux_never_falls_back_to_wine() {
        let host = Platform::current().unwrap();
        assert_eq!(Platform::game_download().unwrap(), host);
        let both = availability_release("v0.5.7", false, false, &[
            "CostaLivre2-Windows-x64.zip", "CostaLivre2-Linux-x64.tar.gz"]);
        assert_eq!(desktop_asset(&both, Platform::Linux).unwrap().unwrap().1, Archive::LinuxTarGz);
        assert_eq!(desktop_asset(&both, Platform::Windows).unwrap().unwrap().1, Archive::WindowsZip);
        let windows = availability_release("newer", false, false, &["CostaLivre2-Windows-x64.zip"]);
        assert!(desktop_asset(&windows, Platform::Linux).unwrap().is_none());
        assert!(installed_asset(&both, "v0.5.7", both.assets[0].id, Platform::Windows).is_ok());
        assert!(installed_asset(&both, "v0.5.7", both.assets[0].id, Platform::Linux).is_err());
    }

    #[test]
    fn sees_compatible_release_on_second_page() {
        let mut fetched = Vec::new();
        let releases = read_release_pages(|page| {
            fetched.push(page);
            Ok(if page == 1 {
                (0..RELEASES_PER_PAGE)
                    .map(|i| {
                        availability_release(
                            &format!("daily-{i}"),
                            true,
                            false,
                            &["CostaLivre2Windows.zip"],
                        )
                    })
                    .collect()
            } else {
                vec![availability_release(
                    "older-stable",
                    false,
                    false,
                    &["CostaLivre2-Windows-x64.zip"],
                )]
            })
        })
        .unwrap();
        assert_eq!(fetched, [1, 2]);
        assert_eq!(releases.len(), RELEASES_PER_PAGE + 1);
        assert!(
            desktop_asset(
                releases
                    .iter()
                    .find(|r| r.tag_name == "older-stable")
                    .unwrap(),
                Platform::Windows
            )
            .unwrap()
            .is_some()
        );
    }

    #[test]
    fn canonical_package_wins_over_legacy_but_duplicates_of_canonical_fail() {
        assert!(windows_zip("CostaLivre2-Windows-x86_64.zip"));
        assert!(!windows_zip("CostaLivre2-Windows-x86.zip"));
        assert!(!windows_zip("CostaLivre2-Windows-aarch64.zip"));
        assert!(!windows_zip("CostaLivre2-Launcher-Windows-x64.zip"));
        let canonical = "CostaLivre2-Windows-x64.zip";
        let release = availability_release(
            "public-beta",
            true,
            false,
            &["CostaLivre2Windows.zip", canonical],
        );
        assert_eq!(
            desktop_asset(&release, Platform::Windows)
                .unwrap()
                .unwrap()
                .0
                .name,
            canonical
        );
        let duplicate = availability_release(
            "public-beta",
            true,
            false,
            &[canonical, "costalivre2-windows-X64.zip"],
        );
        assert!(desktop_asset(&duplicate, Platform::Windows).is_err());
    }

    #[test]
    fn availability_distinguishes_draft_beta_and_wrong_platform() {
        let client = client().unwrap();
        let draft = availability_release("v0.1-draft", true, true, &["CostaLivre2Windows.zip"]);
        assert!(matches!(
            select(&[draft], false, &client, Platform::Windows).unwrap(),
            ReleaseAvailability::NoPublishedRelease
        ));

        let beta = availability_release("beta/first", true, false, &["CostaLivre2Windows.zip"]);
        let stable = availability_release("v0.0", false, false, &["CostaLivre2-Linux.tar.gz"]);
        let status = select(&[beta, stable], false, &client, Platform::Windows).unwrap();
        let ReleaseAvailability::BetaDisabled {
            release,
            has_compatible_package: true,
        } = status
        else {
            panic!("expected hidden compatible beta, got {status:?}");
        };
        assert_eq!(release.tag, "beta/first");
        assert_eq!(
            release.url.as_str(),
            format!("https://github.com/{REPO}/releases/tag/beta%2Ffirst")
        );

        let beta_without_linux =
            availability_release("beta1", true, false, &["CostaLivre2Windows.zip"]);
        assert!(matches!(
            select(&[beta_without_linux], false, &client, Platform::Linux).unwrap(),
            ReleaseAvailability::BetaDisabled {
                has_compatible_package: false,
                ..
            }
        ));

        let beta_without_linux =
            availability_release("beta1", true, false, &["CostaLivre2Windows.zip"]);
        assert!(matches!(
            select(&[beta_without_linux], true, &client, Platform::Linux).unwrap(),
            ReleaseAvailability::NoCompatiblePackage { release } if release.tag == "beta1" && release.prerelease
        ));
    }

    #[test]
    fn repair_selects_exact_installed_beta_even_in_an_ambiguous_release() {
        let mut release = availability_release("old-beta", true, false, &["CostaLivre2Windows.zip", "Other-Windows.zip"]);
        release.assets[1].id = 2;
        assert_eq!(installed_asset(&release, "old-beta", 1, Platform::Windows).unwrap().0.name, "CostaLivre2Windows.zip");
        assert!(installed_asset(&release, "old-beta", 3, Platform::Windows).is_err());
        assert!(installed_asset(&release, "old-beta", 1, Platform::Linux).is_err());
    }

    #[test]
    fn broken_newer_release_offers_only_valid_prior_stable_as_explicit_fallback() {
        if SIGNING_KEY.is_some() { return; }
        let client = client().unwrap();
        let broken = availability_release("broken", false, false, &["CostaLivre2Windows.zip", "Other-Windows.zip"]);
        let beta = availability_release("prior-beta", true, false, &["CostaLivre2Windows.zip"]);
        let older_stable = availability_release("prior-stable", false, false, &["CostaLivre2-Windows-x64.zip"]);
        let status = select(&[broken, beta, older_stable], true, &client, Platform::Windows).unwrap();
        let ReleaseAvailability::Available(found) = status else { panic!("expected safe fallback") };
        assert_eq!(found.candidate.tag, "prior-stable");
        assert!(found.blocked_newer.unwrap().contains("broken"));
    }

    #[test]
    fn release_hint_never_uses_external_url_or_dot_segment() {
        let release =
            availability_release("https://outside.invalid/?redirect#target", true, false, &[]);
        let url = release.hint().url;
        assert_eq!(url.host_str(), Some("github.com"));
        assert!(url.path().starts_with(&format!("/{REPO}/releases/tag/")));
        assert!(url.query().is_none());
        assert!(url.fragment().is_none());

        let release = availability_release("..", false, false, &[]);
        assert_eq!(
            release.hint().url.as_str(),
            format!("https://github.com/{REPO}/releases")
        );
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
            archive: Archive::WindowsZip,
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

#[cfg(test)]
mod transfer_signature_tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn transfer_proof_must_match_the_embedded_team_key_and_candidate() {
        let key = SigningKey::from_bytes(&[73; 32]);
        let trusted_key = hex::encode(key.verifying_key().as_bytes());
        let filename = "CostaLivre2-Windows.zip";
        let candidate = Candidate {
            tag: "v1".into(), archive: Archive::WindowsZip, asset_id: 42, size: 3,
            sha256: "a".repeat(64), url: Url::parse("https://api.github.com/").unwrap(),
            published: String::new(),
        };
        let manifest = serde_json::json!({
            "release": "v1", "filename": filename, "bytes": candidate.size, "sha256": &candidate.sha256
        }).to_string();
        let proof = BundleProof {
            signature: hex::encode(key.sign(manifest.as_bytes()).to_bytes()),
            manifest,
        };
        check_bundle_proof(&proof, &candidate, filename, &trusted_key).unwrap();
        let mut forged = candidate.clone();
        forged.sha256 = "b".repeat(64);
        assert!(check_bundle_proof(&proof, &forged, filename, &trusted_key).is_err());
        assert!(check_bundle_proof(&proof, &candidate, "different-win.zip", &trusted_key).is_err());
        let different_key = hex::encode(SigningKey::from_bytes(&[39; 32]).verifying_key().as_bytes());
        assert!(check_bundle_proof(&proof, &candidate, filename, &different_key).is_err());
    }
}
