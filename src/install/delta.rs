//! The block index is an unauthenticated bandwidth hint. Only publish() can
//! authorize extraction, after comparing the complete package with Candidate.
use super::*;
use std::collections::HashMap;

const BLOCK: usize = 1024 * 1024;
fn scan(path: &Path, cancel: &AtomicBool) -> Result<Vec<[u8; 32]>> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    ensure!((1..=MAX_ARCHIVE).contains(&size), "tamanho inválido");
    let mut buf = vec![0; BLOCK];
    (0..size)
        .step_by(BLOCK)
        .map(|start| {
            ensure!(!cancel.load(Ordering::Relaxed), "cancelado");
            let slice = &mut buf[..(size - start).min(BLOCK as u64) as usize];
            file.read_exact(slice)?;
            Ok(Sha256::digest(slice).into())
        })
        .collect()
}

pub fn write_block_index(path: &Path) -> Result<()> {
    let blocks = scan(path, &AtomicBool::new(false))?;
    let mut name = path.as_os_str().to_owned();
    name.push(".blocks");
    let mut out = File::create_new(name)?;
    out.write_all(&blocks.concat())?;
    out.sync_all()?;
    Ok(())
}

pub(super) async fn reconstruct(
    client: &Client,
    c: &Candidate,
    base: &Path,
    target: &Path,
    cancel: &AtomicBool,
    limit: u64,
    notify: &mut impl FnMut(f32, String),
) -> Result<()> {
    let count = c.size.div_ceil(BLOCK as u64) as usize;
    let mut url = c.url.clone();
    url.set_path(&format!("{}.blocks", url.path()));
    let mut resp = until_cancel(
        client.get(url).timeout(Duration::from_secs(8)).send(),
        cancel,
    )
    .await??
    .error_for_status()?;
    let mut index = Vec::new();
    while let Some(chunk) = until_cancel(resp.chunk(), cancel).await?? {
        ensure!(index.len() + chunk.len() <= count * 32, "índice grande");
        index.extend_from_slice(&chunk);
    }
    ensure!(index.len() == count * 32, "índice incompleto");
    notify(0.0, "Comparando blocos com o pacote anterior…".into());
    let offsets: HashMap<[u8; 32], usize> = scan(base, cancel)?
        .into_iter()
        .enumerate()
        .map(|(i, h)| (h, i))
        .collect();
    let plan: Vec<_> = index
        .chunks_exact(32)
        .map(|h| offsets.get(h).copied())
        .collect();
    ensure!(plan.iter().any(Option::is_some), "sem blocos comuns");
    let mut old = File::open(base)?;
    let mut out = OpenOptions::new().write(true).open(target)?;
    let mut buffer = vec![0; BLOCK];
    let mut pacer = DownloadPacer::new(limit);
    let mut reused = 0;
    let mut i = 0;
    while i < count {
        ensure!(!cancel.load(Ordering::Relaxed), "cancelado");
        let start = (i * BLOCK) as u64;
        if let Some(src) = plan[i] {
            let part = &mut buffer[..(c.size - start).min(BLOCK as u64) as usize];
            old.seek(SeekFrom::Start((src * BLOCK) as u64))?;
            old.read_exact(part)?;
            out.write_all(part)?;
            reused += part.len();
            i += 1;
        } else {
            while i < count && plan[i].is_none() {
                i += 1;
            }
            let end = ((i * BLOCK) as u64).min(c.size) - 1;
            let mut resp = until_cancel(
                client
                    .get(c.url.clone())
                    .header("Range", format!("bytes={start}-{end}"))
                    .header("Accept-Encoding", "identity")
                    .send(),
                cancel,
            )
            .await??;
            let expected = format!("bytes {start}-{end}/{}", c.size);
            ensure!(
                resp.status() == 206
                    && resp
                        .headers()
                        .get("content-range")
                        .is_some_and(|s| s == expected.as_str()),
                "intervalo recusado"
            );
            let mut left = end + 1 - start;
            while let Some(chunk) = until_cancel(resp.chunk(), cancel).await?? {
                left = left
                    .checked_sub(chunk.len() as u64)
                    .context("resposta longa")?;
                out.write_all(&chunk)?;
                pacer.pace(chunk.len(), cancel).await?;
                notify(
                    out.stream_position()? as f32 / c.size as f32 * 0.72,
                    format!("Delta • {} MiB reaproveitados", reused / BLOCK),
                );
            }
            ensure!(left == 0, "intervalo incompleto");
        }
    }
    out.sync_all()?;
    Ok(())
}

pub(super) fn dedup(
    root: &Path,
    payload: &Path,
    entries: &[InventoryEntry],
    cancel: &AtomicBool,
) -> Result<u64> {
    let Some(active) = selected(root) else {
        return Ok(0);
    };
    let previous = root.join("versions").join(active.directory);
    let Ok(list) = read_inventory(&previous) else {
        return Ok(0);
    };
    let by_hash: HashMap<_, _> = list.into_iter().map(|e| (e.sha256, e.path)).collect();
    let mut saved = 0;
    let mut buf = vec![0; 128 * 1024];
    for entry in entries.iter().filter(|e| e.size >= 65536) {
        ensure!(!cancel.load(Ordering::Relaxed), "cancelado");
        let Some(path) = by_hash.get(&entry.sha256) else {
            continue;
        };
        if safe_path(path).is_err() {
            continue;
        }
        let Ok(Some(src)) = repair_target(&previous, path, false) else {
            continue;
        };
        let dst = payload.join(&entry.path);
        let tmp = tempfile::tempdir_in(payload)?;
        let cloned = tmp.path().join("clone");
        if reflink_copy::reflink(&src, &cloned).is_err() {
            break;
        }
        if sha256_file(&cloned, entry.size, cancel, &mut buf)
            .ok()
            .as_ref()
            != Some(&entry.sha256)
        {
            continue;
        }
        fs::set_permissions(&cloned, fs::metadata(&dst)?.permissions())?;
        File::options().write(true).open(&cloned)?.sync_all()?;
        fs::rename(cloned, dst)?;
        saved += entry.size;
    }
    Ok(saved)
}
