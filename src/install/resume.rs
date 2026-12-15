//! Cache limitado a um pacote, independente da instalação e da extração.
//! Metadados nunca autenticam conteúdo: o Candidate vem do catálogo verificado
//! e todos os bytes (inclusive os recuperados do disco) passam pelo SHA-256.
use super::*;
use reqwest::header::{self, HeaderMap, HeaderValue};

const SCHEMA: u8 = 1;
const MAX_METADATA: u64 = 16 * 1024;
const MAX_RANGE_REQUESTS: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    tag: String,
    asset_id: u64,
    origin: String,
    archive: String,
    size: u64,
    sha256: String,
    published: String,
}
impl Identity {
    fn from_candidate(c: &Candidate) -> Result<Self> {
        ensure!(c.asset_id > 0 && (1..=MAX_ARCHIVE).contains(&c.size)
            && c.sha256.len() == 64 && c.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            && !c.tag.is_empty() && c.tag.len() <= 250 && !c.tag.chars().any(char::is_control)
            && c.url.as_str().len() <= 4096 && c.published.len() <= 128,
            TransferDiagnosis::PackageMismatch);
        Ok(Self {
            tag: c.tag.clone(), asset_id: c.asset_id, origin: c.url.to_string(),
            archive: match c.archive { Archive::WindowsZip => "zip-windows-x64", Archive::LinuxTarGz => "tar-gz-linux-x64" }.into(),
            size: c.size, sha256: c.sha256.to_ascii_lowercase(), published: c.published.clone(),
        })
    }
}

/// Only identifies the exact download the player paused. A preference never
/// authenticates a package: validators, digest and extraction remain mandatory.
pub fn download_fingerprint(c: &Candidate) -> Result<String> {
    let bytes = serde_json::to_vec(&Identity::from_candidate(c)?)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    schema: u8,
    package: Identity,
    etag: Option<String>,
    last_modified: Option<String>,
}
impl Metadata {
    fn new(package: Identity) -> Self {
        Self { schema: SCHEMA, package, etag: None, last_modified: None }
    }
    fn valid(&self, package: &Identity) -> bool {
        self.schema == SCHEMA && &self.package == package
            && self.etag.as_deref().is_none_or(strong_etag)
            && self.last_modified.as_deref().is_none_or(valid_date_validator)
    }
}

struct Cache {
    directory: PathBuf,
    // Uma segunda operação não pode truncar nem publicar o parcial em uso.
    _lease: TransferLease,
    metadata: Metadata,
    base: Option<tempfile::TempPath>,
}
fn ordinary_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(meta.is_file() && !linked(&meta), "staging de download redirecionado ou inválido");
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}
impl Cache {
    fn open(directory: &Path, c: &Candidate) -> Result<Self> {
        let identity = Identity::from_candidate(c)?;
        if !repair_directory(directory)? { fs::create_dir(directory)?; }
        let lease = directory.join(".lease");
        ordinary_file(&lease)?;
        let lease = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lease)?;
        let lease = TransferLease::acquire(lease).context("há outro download usando o staging")?;
        let partial = directory.join("package.partial");
        let record = directory.join("package.json");
        ordinary_file(&partial)?;
        let metadata = if ordinary_file(&record)? {
            read_bounded(File::open(&record)?, MAX_METADATA).ok()
                .and_then(|bytes| serde_json::from_slice::<Metadata>(&bytes).ok())
                .filter(|m| m.valid(&identity))
        } else { None };
        let compatible = metadata.is_some();
        let mut base = None;
        if !compatible && partial.is_file() && directory.parent().is_some_and(|p| crate::studio::Settings::load(p).delta)
            && fs::metadata(&partial)?.len() >= 1024 * 1024 {
            let path = NamedTempFile::new_in(directory)?.into_temp_path();
            if fs::rename(&partial, &path).is_ok() { base = Some(path); }
        }
        let mut cache = Self { base, directory: directory.to_owned(), _lease: lease,
            metadata: metadata.unwrap_or_else(|| Metadata::new(identity)) };
        if !compatible || !partial.exists() || fs::metadata(&partial)?.len() > c.size {
            cache.reset()?;
        }
        Ok(cache)
    }
    fn partial(&self) -> PathBuf { self.directory.join("package.partial") }
    fn store(&self) -> Result<()> {
        let mut temp = NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer(&mut temp, &self.metadata)?;
        temp.as_file().sync_all()?;
        let target = self.directory.join("package.json");
        ordinary_file(&target)?;
        #[cfg(windows)]
        {
            let path = temp.into_temp_path();
            rename_windows(&path, &target, true)?;
        }
        #[cfg(not(windows))]
        temp.persist(&target)?;
        sync_dir(&self.directory)
    }
    fn reset(&mut self) -> Result<()> {
        let path = self.partial();
        ordinary_file(&path)?;
        let file = OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
        file.set_len(0)?;
        file.sync_all()?;
        self.metadata.etag = None;
        self.metadata.last_modified = None;
        self.store()
    }
    fn offset(&self) -> Result<u64> {
        ordinary_file(&self.partial())?;
        let offset = fs::metadata(self.partial())?.len();
        ensure!(offset <= self.metadata.package.size, TransferDiagnosis::PackageMismatch);
        Ok(offset)
    }
}

/// Estimativa somente de espaço, não uma prova de integridade/autenticidade.
pub(super) fn cached_bytes(directory: &Path, c: &Candidate) -> u64 {
    let read = || -> Result<u64> {
        ensure!(repair_directory(directory)?, "cache ausente");
        let record = directory.join("package.json");
        let partial = directory.join("package.partial");
        ensure!(ordinary_file(&record)? && ordinary_file(&partial)?, "cache incompleto");
        let metadata: Metadata = serde_json::from_slice(&read_bounded(File::open(record)?, MAX_METADATA)?)?;
        ensure!(metadata.valid(&Identity::from_candidate(c)?), "cache de outro pacote");
        let size = fs::metadata(partial)?.len();
        ensure!(size <= c.size, "cache acima do limite");
        Ok(size)
    };
    read().unwrap_or(0)
}

fn strong_etag(value: &str) -> bool {
    value.len() >= 2 && value.len() <= 512 && value.starts_with('"') && value.ends_with('"')
        && value[1..value.len() - 1].bytes().all(|b| b == 0x21 || (0x23..=0x7e).contains(&b))
}
fn valid_date_validator(value: &str) -> bool {
    // IMF-fixdate; valores estranhos não são reutilizados em If-Range.
    if value.len() != 29 || !value.is_ascii() || HeaderValue::from_str(value).is_err() { return false; }
    let b = value.as_bytes();
    if &b[3..5] != b", " || b[7] != b' ' || b[11] != b' ' || b[16] != b' '
        || b[19] != b':' || b[22] != b':' || &b[25..] != b" GMT"
        || !["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].contains(&&value[..3]) { return false; }
    let Some(month) = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        .iter().position(|m| *m == &value[8..11]) else { return false; };
    let parts = [number(&value[5..7]), number(&value[12..16]), number(&value[17..19]),
        number(&value[20..22]), number(&value[23..25])];
    let [Some(day), Some(year), Some(hour), Some(minute), Some(second)] = parts else { return false; };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month];
    (1601..=9999).contains(&year) && (1..=days).contains(&day) && hour <= 23 && minute <= 59 && second <= 59
}
fn validator(headers: &HeaderMap, name: header::HeaderName, valid: fn(&str) -> bool) -> Option<String> {
    if headers.get_all(&name).iter().count() != 1 { return None; }
    headers.get(name)?.to_str().ok().filter(|v| valid(v)).map(str::to_owned)
}
fn number(value: &str) -> Option<u64> {
    (!value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok()).flatten()
}
fn content_range(headers: &HeaderMap, offset: u64, size: u64) -> Option<u64> {
    if headers.get_all(header::CONTENT_RANGE).iter().count() != 1 { return None; }
    let parse = || {
        let value = headers.get(header::CONTENT_RANGE)?.to_str().ok()?.strip_prefix("bytes ")?;
        if value.len() > 70 { return None; }
        let (range, total) = value.split_once('/')?;
        let (start, end) = range.split_once('-')?;
        let start = number(start)?;
        let end = number(end)?;
        let total = number(total)?;
        (start == offset && end >= start && end < total && total == size).then_some(end)
    };
    parse()
}

#[derive(Debug)]
struct RestartRange;
impl std::fmt::Display for RestartRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("reiniciando intervalo recusado pelo servidor") }
}
impl std::error::Error for RestartRange {}
pub(super) async fn transfer(
    client: &Client, c: &Candidate, directory: &Path, archive: &Path,
    cancel: &AtomicBool, limit: u64, notify: &mut impl FnMut(f32, String),
) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "download cancelado");
    let mut cache = Cache::open(directory, c)?;
    if let Some(base) = cache.base.take() {
        if fs2::available_space(directory)? > c.size * 2 + u64::from(INSTALL_RESERVE)
            && delta::reconstruct(client, c, &base, &cache.partial(), cancel, limit, notify).await.is_ok() {
            match publish(&cache, c, archive, cancel, notify) {
                Ok(()) => return Ok(()),
                Err(err) if !invalid_package(&err) => return Err(err),
                _ => {}
            }
        }
        ensure!(!cancel.load(Ordering::Relaxed), "download cancelado");
        cache.reset()?;
        notify(0.0, "Delta indisponível. Baixando pacote completo…".into());
    }
    let mut retries = 0usize;
    let mut requests = 0usize;
    loop {
        ensure!(requests < MAX_RANGE_REQUESTS, TransferDiagnosis::ServiceUnavailable);
        requests += 1;
        let result = attempt_download(client, &mut cache, c, cancel, limit, notify, |cached| {
            let target = archive.parent().context("pasta do download ausente")?;
            #[cfg(unix)]
            let separate = {
                use std::os::unix::fs::MetadataExt;
                fs::metadata(directory)?.dev() != fs::metadata(target)?.dev()
            };
            #[cfg(not(unix))]
            let separate = false;
            let free_target = if separate { Some(fs2::available_space(target)?) } else { None };
            require_staging_space(fs2::available_space(directory)?, free_target, c.size, cached)
        }).await;
        match result {
            Ok(true) => {
                let result = publish(&cache, c, archive, cancel, notify);
                if result.as_ref().err().is_some_and(invalid_package) { cache.reset()?; }
                return result;
            }
            Ok(false) => continue,
            Err(error) => {
                if invalid_package(&error) { cache.reset()?; }
                if cancel.load(Ordering::Relaxed) || retries >= 2
                    || !(retryable_transfer(&error) || error.is::<RestartRange>()) {
                    if error.is::<RestartRange>() {
                        return Err(error.context(TransferDiagnosis::ServiceUnavailable));
                    }
                    return Err(error);
                }
                let wait = Duration::from_secs(1 << retries);
                retries += 1;
                notify((cache.offset()? as f32 / c.size as f32) * 0.72,
                    format!("Download interrompido. Nova tentativa {}/3 em {} s…", retries + 1, wait.as_secs()));
                until_cancel(tokio::time::sleep(wait), cancel).await?;
            }
        }
    }
}
fn invalid_package(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<TransferDiagnosis>(), Some(TransferDiagnosis::PackageMismatch | TransferDiagnosis::PackageCorrupt))
}

fn require_space(available: u64, bytes: u64) -> Result<()> {
    ensure!(available > bytes.saturating_add(INSTALL_RESERVE), TransferDiagnosis::Storage);
    Ok(())
}

// The verified staging copy coexists with the resumable archive. Do not
// consume the remaining disk space downloading a file we cannot publish.
fn require_staging_space(cache_free: u64, separate_target_free: Option<u64>, size: u64, cached: u64) -> Result<()> {
    let pending = size.checked_sub(cached).context(TransferDiagnosis::PackageMismatch)?;
    if let Some(target_free) = separate_target_free {
        require_space(cache_free, pending)?;
        require_space(target_free, size)
    } else {
        require_space(cache_free, pending.saturating_add(size))
    }
}

async fn attempt_download(
    client: &Client, cache: &mut Cache, c: &Candidate, cancel: &AtomicBool,
    limit: u64, notify: &mut impl FnMut(f32, String),
    check_space: impl Fn(u64) -> Result<()>,
) -> Result<bool> {
    use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};
    let mut offset = cache.offset()?;
    notify((offset as f32 / c.size as f32) * 0.72, if offset > 0 {
        format!("Retomando: {}", transfer_status(offset, c.size, None))
    } else { "Conectando para baixar o pacote…".into() });
    ensure!(!cancel.load(Ordering::Relaxed), "download cancelado");
    check_space(offset)?;
    if offset == c.size { return Ok(true); }
    let mut request = client.get(c.url.clone()).header(header::ACCEPT_ENCODING, "identity");
    if offset > 0 {
        request = request.header(header::RANGE, format!("bytes={offset}-"));
        if let Some(v) = cache.metadata.etag.as_ref().or(cache.metadata.last_modified.as_ref()) {
            request = request.header(header::IF_RANGE, v);
        }
    }
    let mut response = until_cancel(request.send(), cancel).await??;
    let status = response.status();
    let headers = response.headers();
    if status.as_u16() == 429 || (status.as_u16() == 403 &&
        (headers.get("x-ratelimit-remaining").is_some_and(|v| v == "0") || headers.contains_key("retry-after"))) {
        bail!(TransferDiagnosis::RateLimited);
    }
    if offset > 0 && status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        ensure!(headers.get_all(header::CONTENT_RANGE).iter().count() == 1
            && headers.get(header::CONTENT_RANGE).is_some_and(|v| v == format!("bytes */{}", c.size).as_str()),
            TransferDiagnosis::PackageMismatch);
        cache.reset()?;
        return Err(RestartRange.into());
    }
    response = response.error_for_status()?;
    let headers = response.headers();
    ensure!(headers.get(header::CONTENT_ENCODING).is_none_or(|v| v == "identity"), TransferDiagnosis::PackageMismatch);
    let etag = validator(headers, header::ETAG, strong_etag);
    let modified = validator(headers, header::LAST_MODIFIED, valid_date_validator);
    let mut expected_end = c.size - 1;
    match status {
        reqwest::StatusCode::PARTIAL_CONTENT if offset > 0 => {
            expected_end = content_range(headers, offset, c.size)
                .context(TransferDiagnosis::PackageMismatch)?;
            ensure!(cache.metadata.etag.as_ref().zip(etag.as_ref()).is_none_or(|(old, new)| old == new),
                TransferDiagnosis::PackageMismatch);
            if cache.metadata.etag.is_none() {
                ensure!(cache.metadata.last_modified.as_ref().zip(modified.as_ref()).is_none_or(|(old, new)| old == new),
                    TransferDiagnosis::PackageMismatch);
            }
        }
        reqwest::StatusCode::OK => {
            ensure!(!headers.contains_key(header::CONTENT_RANGE), TransferDiagnosis::PackageMismatch);
            // If-Range recusado ou servidor sem Range: nunca concatenar o corpo.
            if offset > 0 {
                cache.reset()?;
                offset = 0;
                check_space(offset)?;
                notify(0.0, "O servidor reiniciou o pacote; baixando com segurança…".into());
            }
            cache.metadata.etag = etag.clone();
            cache.metadata.last_modified = modified.clone();
        }
        _ => bail!(TransferDiagnosis::PackageMismatch),
    }
    if let Some(length) = response.content_length() {
        ensure!(length == expected_end - offset + 1, TransferDiagnosis::PackageMismatch);
    }
    if etag.is_some() { cache.metadata.etag = etag; }
    if modified.is_some() { cache.metadata.last_modified = modified; }
    cache.store()?;
    let file = tokio::fs::OpenOptions::new().write(true).open(cache.partial()).await?;
    ensure!(file.metadata().await?.len() == offset, TransferDiagnosis::PackageMismatch);
    let mut out = BufWriter::with_capacity(128 * 1024, file);
    out.seek(SeekFrom::Start(offset)).await?;
    let received: Result<()> = async {
        let mut written = offset;
        let mut last = Instant::now();
        let mut last_sample = last;
        let mut sampled_bytes = offset;
        let mut speed = None;
        let mut pacer = DownloadPacer::new(limit);
        while let Some(chunk) = until_cancel(response.chunk(), cancel).await?.context(TransferDiagnosis::Connection)? {
            written = written.checked_add(chunk.len() as u64).context("download acima do limite")?;
            ensure!(written <= expected_end + 1, TransferDiagnosis::PackageMismatch);
            pacer.pace(chunk.len(), cancel).await?;
            out.write_all(&chunk).await?;
            let now = Instant::now();
            let span = now.duration_since(last_sample);
            if span >= Duration::from_millis(700) {
                let sample = (written - sampled_bytes) as f64 / span.as_secs_f64();
                speed = Some(speed.map_or(sample, |previous: f64| 0.65 * previous + 0.35 * sample));
                sampled_bytes = written;
                last_sample = now;
            }
            if now.duration_since(last) >= Duration::from_millis(150) {
                notify((written as f32 / c.size as f32) * 0.72, transfer_status(written, c.size, speed));
                last = now;
            }
        }
        ensure!(written == expected_end + 1, TransferDiagnosis::Connection);
        Ok(())
    }.await;
    // Drenar inclusive ao cancelar: nenhum worker mantém um handle no staging.
    out.flush().await?;
    out.get_ref().sync_all().await?;
    received?;
    Ok(expected_end + 1 == c.size)
}

fn publish(cache: &Cache, c: &Candidate, archive: &Path, cancel: &AtomicBool, notify: &mut impl FnMut(f32, String)) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "download cancelado");
    let parent = archive.parent().context("pasta do download ausente")?;
    require_space(fs2::available_space(parent)?, c.size)?;
    notify(0.725, "Validando o SHA-256 completo do pacote…".into());
    let mut temp = Builder::new().prefix(".cl2-download-").suffix(".tmp").tempfile_in(parent)?;
    let (count, digest) = copy_cancel(File::open(cache.partial())?.take(c.size + 1), &mut temp, cancel, &mut vec![0; 128 * 1024])?;
    ensure!(count == c.size, TransferDiagnosis::PackageMismatch);
    ensure!(digest.eq_ignore_ascii_case(&c.sha256), TransferDiagnosis::PackageCorrupt);
    ensure!(!cancel.load(Ordering::Relaxed), "download cancelado");
    temp.as_file().sync_all()?;
    temp.persist_noclobber(archive).map_err(|error| error.error).context("não consegui publicar o pacote verificado")?;
    sync_dir(parent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    const BYTES: &[u8] = b"pacote completo: o prefixo tambem precisa passar pelo SHA-256";

    struct Reply { status: u16, headers: String, body: Vec<u8>, length: Option<usize> }
    impl Reply {
        fn full() -> Self { Self { status: 200, headers: "ETag: \"v1\"\r\n".into(), body: BYTES.into(), length: Some(BYTES.len()) } }
        fn range(offset: usize) -> Self {
            Self { status: 206, headers: format!("ETag: \"v1\"\r\nContent-Range: bytes {offset}-{}/{}\r\n", BYTES.len()-1, BYTES.len()),
                body: BYTES[offset..].into(), length: Some(BYTES.len()-offset) }
        }
    }
    fn request(stream: &mut TcpStream) -> String {
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut data = Vec::new();
        while data.len() < 8192 && !data.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            if stream.read(&mut byte).unwrap() == 0 { break; }
            data.push(byte[0]);
        }
        String::from_utf8(data).unwrap().to_ascii_lowercase()
    }
    fn server(replies: Vec<Reply>) -> (Candidate, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let c = Candidate { tag: "v1".into(), archive: Archive::WindowsZip, asset_id: 43,
            size: BYTES.len() as u64, sha256: hex::encode(Sha256::digest(BYTES)),
            url: format!("http://{}/package.zip", listener.local_addr().unwrap()).parse().unwrap(), published: "2026-12-07".into() };
        let worker = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for reply in replies {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // On Windows an accepted socket inherits the
                            // listener's non-blocking mode; the fixture reads
                            // a complete HTTP request synchronously.
                            stream.set_nonblocking(false).unwrap();
                            break stream
                        },
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                            std::thread::sleep(Duration::from_millis(5)),
                        Err(e) => panic!("servidor não recebeu requisição esperada: {e}"),
                    }
                };
                requests.push(request(&mut stream));
                let length = reply.length.map(|n| format!("Content-Length: {n}\r\n")).unwrap_or_default();
                let _ = write!(stream, "HTTP/1.1 {} Fixture\r\n{length}Connection: close\r\n{}\r\n", reply.status, reply.headers);
                let _ = stream.write_all(&reply.body);
            }
            requests
        });
        (c, worker)
    }
    fn seed(cache: &Path, c: &Candidate, bytes: &[u8]) {
        let mut stage = Cache::open(cache, c).unwrap();
        stage.metadata.etag = Some("\"v1\"".into());
        stage.store().unwrap();
        fs::write(stage.partial(), bytes).unwrap();
    }
    fn run(c: &Candidate, root: &Path, cancel: &AtomicBool, notify: &mut impl FnMut(f32, String)) -> Result<()> {
        let client = Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
        tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(
            transfer(&client, c, &root.join("downloads"), &root.join("verified.package"), cancel, 0, notify))
    }
    fn verified(root: &Path) { assert_eq!(fs::read(root.join("verified.package")).unwrap(), BYTES); }

    #[test]
    fn delta_reuses_cache_and_rejects_false_block_hints() {
        const MB: usize = 1024 * 1024;
        for bad_hint in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            crate::studio::Settings { delta: true, ..Default::default() }.save(root).unwrap();
            let base = vec![1u8; MB];
            let mut next = base.clone();
            next.extend(vec![2; MB]);
            let path = root.join("game.zip");
            fs::write(&path, &next).unwrap();
            write_block_index(&path).unwrap();
            let mut index = fs::read(root.join("game.zip.blocks")).unwrap();
            if bad_hint { index.copy_within(0..32, 32); }
            let reply = if bad_hint {
                Reply { status: 200, headers: String::new(), body: next.clone(), length: Some(next.len()) }
            } else {
                Reply { status: 206, headers: format!("Content-Range: bytes {MB}-{}/{}\r\n", next.len()-1, next.len()),
                    body: next[MB..].to_vec(), length: Some(MB) }
            };
            let (mut c, worker) = server(vec![Reply { status: 200, headers: String::new(),
                length: Some(index.len()), body: index }, reply]);
            c.size = next.len() as u64;
            c.sha256 = hex::encode(Sha256::digest(&next));
            let mut old = c.clone();
            old.asset_id -= 1;
            old.size = MB as u64;
            old.sha256 = hex::encode(Sha256::digest(&base));
            seed(&root.join("downloads"), &old, &base);
            run(&c, root, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
            let requests = worker.join().unwrap();
            assert!(requests[0].starts_with("get /package.zip.blocks "));
            assert_eq!(requests[1].contains("range: bytes=1048576-2097151"), !bad_hint);
            assert_eq!(fs::read(root.join("verified.package")).unwrap(), next);
        }
    }

    #[test]
    fn pause_interrupts_a_stalled_proxy_handshake() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = reqwest::Proxy::https(format!("http://{}", server.local_addr().unwrap())).unwrap();
        let client = Client::builder().proxy(proxy).connect_timeout(Duration::from_secs(30)).build().unwrap();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let (done, held) = std::sync::mpsc::channel();
        server.set_nonblocking(true).unwrap();
        let worker = std::thread::spawn(move || {
            let start = Instant::now();
            let mut connection = loop {
                match server.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && start.elapsed() < Duration::from_secs(5) =>
                        std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => panic!("proxy fixture did not receive the connection"),
                }
            };
            connection.set_nonblocking(false).unwrap();
            assert!(request(&mut connection).starts_with("connect "));
            signal.store(true, Ordering::Relaxed);
            // Do not reply. Cancellation must win while CONNECT is outstanding.
            held.recv_timeout(Duration::from_secs(3)).expect("pause blocked on proxy");
        });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let result = runtime.block_on(until_cancel(
            client.get("https://fixture.invalid/").send(), &cancel));
        done.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(result.unwrap_err().to_string(), "download cancelado");
    }

    #[test]
    fn manual_pause_only_follows_the_exact_cached_artifact() {
        let (candidate, worker) = server(vec![]);
        worker.join().unwrap();
        let original = download_fingerprint(&candidate).unwrap();
        assert_eq!(original.len(), 64);
        let mut same = candidate.clone();
        same.sha256.make_ascii_uppercase();
        assert_eq!(download_fingerprint(&same).unwrap(), original);
        let mut changed = candidate.clone();
        for field in 0..7 {
            changed.clone_from(&candidate);
            match field {
                0 => changed.asset_id += 1,
                1 => changed.size += 1,
                2 => changed.tag.push('2'),
                3 => changed.published.push('Z'),
                4 => changed.sha256 = "f".repeat(64),
                5 => changed.url.set_path("/different.zip"),
                _ => changed.archive = Archive::LinuxTarGz,
            }
            assert_ne!(download_fingerprint(&changed).unwrap(), original);
        }
    }

    #[test]
    fn repeated_disconnects_with_or_without_length_keep_the_retry_point() {
        for announced in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut replies = vec![Reply::full(), Reply::range(8), Reply::range(16)];
            for reply in &mut replies {
                reply.body.truncate(8);
                if !announced { reply.length = None; }
            }
            replies.push(Reply::range(24));
            let (c, worker) = server(replies);
            let cancel = AtomicBool::new(false);
            let error = run(&c, root.path(), &cancel, &mut |_, _| {}).unwrap_err();
            assert_eq!(crate::launcher_reliability::diagnose_transfer(&error), TransferDiagnosis::Connection);
            assert_eq!(cached_bytes(&root.path().join("downloads"), &c), 24);
            assert!(!root.path().join("verified.package").exists());
            run(&c, root.path(), &cancel, &mut |_, _| {}).unwrap();
            verified(root.path());
            let requests = worker.join().unwrap();
            assert_eq!(requests.len(), 4);
            for (i, req) in requests.iter().enumerate().skip(1) {
                assert!(req.contains(&format!("range: bytes={}-\r\n", i * 8)));
            }
        }
    }

    #[test]
    fn preflight_includes_the_verified_copy_and_preserves_partials_on_low_space() {
        let at = INSTALL_RESERVE;
        assert!(require_staging_space(at + 24, None, 16, 8).is_err());
        assert!(require_staging_space(at + 25, None, 16, 8).is_ok());
        assert!(require_staging_space(at + 9, Some(at + 17), 16, 8).is_ok());
        assert!(require_staging_space(at + 9, Some(at + 16), 16, 8).is_err());
        assert!(require_staging_space(u64::MAX, None, u64::MAX, 0).is_err());
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (c, worker) = server(vec![]);
        worker.join().unwrap();
        seed(root, &c, &BYTES[..8]);
        let mut cache = Cache::open(root, &c).unwrap();
        let cancel = AtomicBool::new(false);
        let error = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(
            attempt_download(&Client::new(), &mut cache, &c, &cancel, 0, &mut |_, _| {}, |offset| {
                assert_eq!(offset, 8);
                Err(TransferDiagnosis::Storage.into())
            })).unwrap_err();
        assert_eq!(crate::launcher_reliability::diagnose_transfer(&error), TransferDiagnosis::Storage);
        assert_eq!(fs::read(cache.partial()).unwrap(), &BYTES[..8]);
    }

    #[test]
    fn interruption_reuses_actual_offset_and_if_range_in_the_same_operation() {
        let root = tempfile::tempdir().unwrap();
        let mut first = Reply::full(); first.body.truncate(9);
        let (c, worker) = server(vec![first, Reply::range(9)]);
        run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        verified(root.path());
        let requests = worker.join().unwrap();
        assert!(!requests[0].contains("range:"));
        assert!(requests[1].contains("range: bytes=9-\r\n"));
        assert!(requests[1].contains("if-range: \"v1\"\r\n"));
    }

    #[test]
    fn cancelling_retry_then_reopening_preserves_and_resumes_the_prefix() {
        let root = tempfile::tempdir().unwrap();
        let mut first = Reply::full(); first.body.truncate(11);
        let (c, worker) = server(vec![first, Reply::range(11)]);
        let cancel = AtomicBool::new(false);
        assert!(run(&c, root.path(), &cancel, &mut |_, text| {
            if text.contains("tentativa") { cancel.store(true, Ordering::Relaxed); }
        }).is_err());
        assert_eq!(fs::read(root.path().join("downloads/package.partial")).unwrap(), &BYTES[..11]);
        assert!(!root.path().join("verified.package").exists());
        cancel.store(false, Ordering::Relaxed);
        let mut initial_progress = None;
        run(&c, root.path(), &cancel, &mut |progress, _| { initial_progress.get_or_insert(progress); }).unwrap();
        assert_eq!(initial_progress, Some(11.0 / BYTES.len() as f32 * 0.72));
        verified(root.path());
        assert!(worker.join().unwrap()[1].contains("range: bytes=11-\r\n"));
    }

    #[test]
    fn ignored_range_restarts_without_appending_the_complete_response() {
        let root = tempfile::tempdir().unwrap();
        let (c, worker) = server(vec![Reply::full()]);
        seed(&root.path().join("downloads"), &c, &BYTES[..8]);
        run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        verified(root.path());
        assert_eq!(fs::metadata(root.path().join("downloads/package.partial")).unwrap().len(), c.size);
        assert!(worker.join().unwrap()[0].contains("range: bytes=8-\r\n"));
    }

    #[test]
    fn valid_shorter_ranges_continue_from_their_verified_end_without_restarting() {
        let root = tempfile::tempdir().unwrap();
        let (c, worker) = server(vec![
            Reply { status: 206, headers: format!("ETag: \"v1\"\r\nContent-Range: bytes 8-15/{}\r\n", BYTES.len()),
                body: BYTES[8..16].into(), length: Some(8) },
            Reply::range(16),
        ]);
        seed(&root.path().join("downloads"), &c, &BYTES[..8]);
        run(&c, root.path(), &AtomicBool::new(false), &mut |_, text| {
            assert!(!text.contains("tentativa"), "valid ranges must not consume the error retry budget");
        }).unwrap();
        verified(root.path());
        let requests = worker.join().unwrap();
        assert!(requests[0].contains("range: bytes=8-\r\n"));
        assert!(requests[1].contains("range: bytes=16-\r\n"));
    }

    #[test]
    fn last_modified_is_used_without_a_strong_etag_and_rate_limits_preserve_partial() {
        let root = tempfile::tempdir().unwrap();
        let (c, worker) = server(vec![Reply { status: 429, headers: "Retry-After: 60\r\n".into(), body: vec![], length: Some(0) }]);
        let directory = root.path().join("downloads");
        seed(&directory, &c, &BYTES[..8]);
        {
            let mut cache = Cache::open(&directory, &c).unwrap();
            cache.metadata.etag = None;
            cache.metadata.last_modified = Some("Mon, 07 Dec 2026 12:00:00 GMT".into());
            cache.store().unwrap();
        }
        let error = run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap_err();
        assert_eq!(error.downcast_ref::<TransferDiagnosis>(), Some(&TransferDiagnosis::RateLimited));
        let requests = worker.join().unwrap();
        assert!(requests[0].contains("if-range: mon, 07 dec 2026 12:00:00 gmt\r\n"));
        assert_eq!(fs::read(directory.join("package.partial")).unwrap(), &BYTES[..8]);
    }

    #[test]
    fn cancel_before_extraction_and_activation_keeps_previous_version_and_saved_bytes() {
        let root = tempfile::tempdir().unwrap();
        let zip = super::super::tests::build_zip();
        let (candidate, worker) = super::super::tests::serve_zip(zip, 951, "candidate");
        let client = Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
        let cancel = AtomicBool::new(false);
        let update = prepare(root.path(), &client, &candidate, &cancel, 0, |_, _| {}).unwrap();
        worker.join().unwrap();
        let active = update.activate(root.path(), &cancel).unwrap();
        let directory = root.path().join("downloads");
        let saved = fs::read(directory.join("package.partial")).unwrap();
        // Servidor encerrado: a mesma identidade tem de usar o pacote no disco.
        let result = prepare(root.path(), &client, &candidate, &cancel, 0, |progress, _| {
            if progress >= 0.73 { cancel.store(true, Ordering::Relaxed); }
        });
        assert!(result.is_err());
        assert_eq!(selected(root.path()).unwrap().directory, active.directory);
        assert_eq!(fs::read(directory.join("package.partial")).unwrap(), saved);
        cancel.store(false, Ordering::Relaxed);
        let update = prepare(root.path(), &client, &candidate, &cancel, 0, |_, _| {}).unwrap();
        assert!(update.activate_with_commit(root.path(), &cancel, || false).is_err());
        assert_eq!(selected(root.path()).unwrap().directory, active.directory);
        assert_eq!(fs::read(directory.join("package.partial")).unwrap(), saved);
    }

    #[test]
    fn rejects_invalid_ranges_validators_and_encodings_before_appending() {
        for headers in [
            format!("Content-Range: bytes 7-{0}/{1}\r\n", BYTES.len()-1, BYTES.len()),
            format!("Content-Range: bytes 8-{0}/{1}\r\n", BYTES.len()-2, BYTES.len()),
            format!("Content-Range: bytes 8-{0}/{1}\r\n", BYTES.len()-1, BYTES.len()+1),
            format!("Content-Range: bytes 8-{0}/*\r\n", BYTES.len()-1),
            format!("Content-Range: bytes 8-{0}/{1}\r\nETag: \"republished\"\r\n", BYTES.len()-1, BYTES.len()),
            format!("Content-Range: bytes 8-{0}/{1}\r\nContent-Encoding: gzip\r\n", BYTES.len()-1, BYTES.len()),
            "Content-Range: bytes 18446744073709551616-99/100\r\n".into(),
            "".into(),
        ] {
            let root = tempfile::tempdir().unwrap();
            let reply = Reply { status: 206, headers, body: BYTES[8..].into(), length: Some(BYTES.len()-8) };
            let (c, worker) = server(vec![reply]);
            seed(&root.path().join("downloads"), &c, &BYTES[..8]);
            assert!(run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {}).is_err());
            worker.join().unwrap();
            assert!(!root.path().join("verified.package").exists());
            assert_eq!(fs::metadata(root.path().join("downloads/package.partial")).unwrap().len(), 0);
        }
    }

    #[test]
    fn range_416_restarts_once_and_a_complete_partial_requires_no_http() {
        let root = tempfile::tempdir().unwrap();
        let (c, worker) = server(vec![
            Reply { status: 416, headers: format!("Content-Range: bytes */{}\r\n", BYTES.len()), body: vec![], length: Some(0) },
            Reply::full(),
        ]);
        seed(&root.path().join("downloads"), &c, &BYTES[..8]);
        run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        let requests = worker.join().unwrap();
        assert!(requests[0].contains("range: bytes=8-\r\n"));
        assert!(!requests[1].contains("range:"));
        verified(root.path());
        fs::remove_file(root.path().join("verified.package")).unwrap();
        // Mesmo Candidate e novo cliente, servidor já encerrado.
        run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        verified(root.path());
    }

    #[test]
    fn republication_or_corrupt_metadata_cannot_reuse_an_incompatible_prefix() {
        for changed in 0..8 {
            let root = tempfile::tempdir().unwrap();
            let (c, worker) = server(vec![Reply::full()]);
            let mut old = c.clone();
            match changed {
                0 => old.asset_id += 1,
                1 => old.tag.push('x'),
                2 => old.size += 1,
                3 => old.sha256 = "00".repeat(32),
                4 => old.url.set_path("/old.zip"),
                5 => old.archive = Archive::LinuxTarGz,
                _ => {},
            }
            let directory = root.path().join("downloads");
            seed(&directory, &old, b"incompativel");
            if changed == 6 { fs::write(directory.join("package.json"), b"{corrompido").unwrap(); }
            if changed == 7 { fs::write(directory.join("package.partial"), vec![0; BYTES.len()+1]).unwrap(); }
            run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap();
            verified(root.path());
            assert!(!worker.join().unwrap()[0].contains("range:"));
        }
    }

    #[test]
    fn full_hash_checks_the_saved_prefix_and_invalidates_corrupt_bytes() {
        let root = tempfile::tempdir().unwrap();
        let (c, worker) = server(vec![Reply::range(8)]);
        seed(&root.path().join("downloads"), &c, b"invalido");
        let error = run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap_err();
        worker.join().unwrap();
        assert_eq!(error.downcast_ref::<TransferDiagnosis>(), Some(&TransferDiagnosis::PackageCorrupt));
        assert!(!root.path().join("verified.package").exists());
        assert_eq!(fs::metadata(root.path().join("downloads/package.partial")).unwrap().len(), 0);
    }

    #[test]
    fn a_cache_lease_prevents_a_second_transfer_from_truncating_the_first() {
        let root = tempfile::tempdir().unwrap();
        let (c, worker) = server(vec![Reply::full()]);
        let directory = root.path().join("downloads");
        let cache = Cache::open(&directory, &c).unwrap();
        fs::write(cache.partial(), &BYTES[..8]).unwrap();
        let mut other = c.clone(); other.asset_id += 1;
        assert!(Cache::open(&directory, &other).is_err());
        assert_eq!(fs::read(cache.partial()).unwrap(), &BYTES[..8]);
        #[cfg(unix)]
        let _inherited = cache._lease.0.try_clone().unwrap();
        drop(cache);
        run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        verified(root.path());
        worker.join().unwrap();
    }

    #[test]
    fn metadata_and_header_parsers_are_bounded_and_reject_nonfinite_or_huge_inputs() {
        assert!(strong_etag("\"v1\""));
        for invalid in ["W/\"v1\"", "\"x\r\ny\"", "\"x\"y\"", "bare"] { assert!(!strong_etag(invalid)); }
        assert!(valid_date_validator("Mon, 07 Dec 2026 12:00:00 GMT"));
        assert!(!valid_date_validator("Mon, 07 Dec 2026\r\nInjected: x"));
        for invalid in ["Mon, 32 Dec 2026 12:00:00 GMT", "Mon, 29 Feb 2026 12:00:00 GMT", "Mon, 07 Dec 2026 24:00:00 GMT", "Mon, 07 Bad 2026 12:00:00 GMT"] {
            assert!(!valid_date_validator(invalid), "{invalid}");
        }
        for invalid in ["", "NaN", "-1", "+1", "18446744073709551616", "1.0"] { assert_eq!(number(invalid), None); }
    }

    #[test]
    fn space_reserve_and_storage_full_errors_are_not_retried_or_published() {
        assert!(require_space(INSTALL_RESERVE + 8, 8).is_err());
        assert!(require_space(INSTALL_RESERVE + 9, 8).is_ok());
        assert!(require_space(u64::MAX, u64::MAX).is_err());
        struct FullDisk;
        impl Write for FullDisk {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> { Err(std::io::ErrorKind::StorageFull.into()) }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        let error = copy_cancel(BYTES, FullDisk, &AtomicBool::new(false), &mut [0; 8]).unwrap_err();
        assert!(!retryable_transfer(&error));
        assert_eq!(crate::launcher_reliability::diagnose_transfer(&error), TransferDiagnosis::Storage);
    }

    #[cfg(windows)]
    #[test]
    fn permission_denied_does_not_replace_an_install_or_discard_the_partial() {
        let root = tempfile::tempdir().unwrap();
        let (c, worker) = server(vec![Reply::range(8)]);
        let directory = root.path().join("downloads");
        seed(&directory, &c, &BYTES[..8]);
        let partial = directory.join("package.partial");
        let mut permissions = fs::metadata(&partial).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&partial, permissions.clone()).unwrap();
        let result = run(&c, root.path(), &AtomicBool::new(false), &mut |_, _| {});
        permissions.set_readonly(false);
        fs::set_permissions(&partial, permissions).unwrap();
        worker.join().unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read(&partial).unwrap(), &BYTES[..8]);
        assert!(!root.path().join("verified.package").exists());
    }
}
