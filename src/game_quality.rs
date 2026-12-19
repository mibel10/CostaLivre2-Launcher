//! Choose a reversible game profile independently of the launcher theme.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Profile {
    #[default]
    GameSettings,
    Low,
    Balanced,
    Quality,
}

impl Profile {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Low,
            2 => Self::Balanced,
            3 => Self::Quality,
            _ => Self::GameSettings,
        }
    }

    pub fn args(self, legacy_low: bool) -> &'static [&'static str] {
        if legacy_low {
            return crate::low_profile::LowProfile::from_enabled(legacy_low).command_args();
        }
        match self {
            Self::GameSettings => crate::low_profile::LowProfile::default().command_args(),
            Self::Low => &["--cl2-quality=low"],
            Self::Balanced => &["--cl2-quality=balanced"],
            Self::Quality => &["--cl2-quality=quality"],
        }
    }
}

/// Recommendation is a conservative entry point, not a benchmark or a GPU claim.
fn suggested(ram: Option<u64>, logical_threads: Option<usize>) -> &'static str {
    const GIB: u64 = 1 << 30;
    match (ram, logical_threads) {
        (Some(bytes), _) if bytes < 8 * GIB => "Leve",
        (_, Some(1..=3)) => "Leve",
        (Some(_), Some(_)) => "Equilibrado",
        _ => "Leve como ponto de partida",
    }
}

pub fn recommendation() -> String {
    let threads = std::thread::available_parallelism().ok().map(|n| n.get());
    let ram = physical_memory();
    let suggestion = suggested(ram, threads);
    if let (Some(bytes), Some(n)) = (ram, threads) {
        format!("Sugestão inicial: {suggestion} · {:.1} GiB de RAM, {n} threads. Sem medição de GPU ou FPS.", bytes as f64 / (1_u64 << 30) as f64)
    } else {
        format!("Sugestão inicial: {suggestion}. Sem dados completos de hardware ou medição de FPS.")
    }
}

#[cfg(target_os = "linux")]
fn physical_memory() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    memory_from_meminfo(&text)
}
#[cfg(any(target_os = "linux", test))]
fn memory_from_meminfo(text: &str) -> Option<u64> {
    let s = text.lines().find_map(|line| line.strip_prefix("MemTotal:"))?;
    let mut fields = s.split_whitespace();
    let total = fields.next()?.parse::<u64>().ok()?;
    (fields.next()? == "kB" && total > 0).then_some(total)?.checked_mul(1024)
}
#[cfg(target_os = "windows")]
fn physical_memory() -> Option<u64> {
    #[repr(C)]
    struct MemoryStatus {
        length: u32,
        load: u32,
        total_phys: u64,
        available_phys: u64,
        total_page_file: u64,
        available_page_file: u64,
        total_virtual: u64,
        available_virtual: u64,
        available_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }
    // MEMORYSTATUSEX contains only integers; dwLength is the required header.
    let mut status: MemoryStatus = unsafe { std::mem::zeroed() };
    status.length = std::mem::size_of_val(&status) as u32;
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0 && status.total_phys > 0)
        .then_some(status.total_phys)
}
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn physical_memory() -> Option<u64> { None }

pub type Preview = slint::SharedPixelBuffer<slint::Rgba8Pixel>;
pub type Previews = [Preview; 3];

fn decode_preview(data: &[u8]) -> Option<Preview> {
    if !valid_png_header(data) { return None; }
    let pixels = image::load_from_memory_with_format(data, image::ImageFormat::Png).ok()?.into_rgba8();
    Some(Preview::clone_from_slice(pixels.as_raw(), pixels.width(), pixels.height()))
}

pub fn previews(executable: &std::path::Path, profile: Option<&std::path::Path>) -> Option<Previews> {
    use std::{fs, io::Read, path::Path};
    // Only the developer's packaged PNGs or one single completed Photo Mode export.
    fn triplet(dir: &Path) -> Option<Previews> {
        if !fs::symlink_metadata(dir).ok()?.is_dir() { return None; }

        fn capture(path: &Path) -> Option<Preview> {
            const LIMIT: u64 = 2 * 1024 * 1024;
            let meta = fs::symlink_metadata(path).ok()?;
            if !meta.is_file() || meta.len() > LIMIT { return None; }
            let mut bytes = Vec::with_capacity(meta.len() as usize);
            fs::File::open(path).ok()?.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
            if bytes.len() as u64 > LIMIT { return None; }
            decode_preview(&bytes)
        }

        Some([capture(&dir.join("leve.png"))?, capture(&dir.join("equilibrado.png"))?, capture(&dir.join("qualidade.png"))?])
    }

    let local = profile.and_then(|profile| {
        let fotos = profile.join("Fotos");
        if !fs::symlink_metadata(&fotos).ok()?.is_dir() { return None; }
        let mut folders: Vec<_> = fs::read_dir(&fotos).ok()?.take(1024).filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()) &&
                completed_export(&entry.file_name().to_string_lossy()))
            .collect();
        folders.sort_by_key(|item| std::cmp::Reverse(item.file_name()));
        folders.into_iter().take(8).find_map(|entry| triplet(&entry.path()))
    });
    if local.is_some() { return local; }

    let data = executable.parent()?.join(format!("{}_Data", executable.file_stem()?.to_str()?));
    triplet(&data.join("StreamingAssets").join("LauncherPreviews"))
}

fn completed_export(name: &str) -> bool {
    let Some(timestamp) = name.strip_prefix("Comparacao-") else { return false; };
    let parts: Vec<_> = timestamp.split('-').collect();
    parts.len() == 3 && parts[0].len() == 8 && parts[1].len() == 6 && parts[2].len() == 8
        && parts[0].bytes().all(|b| b.is_ascii_digit())
        && parts[1].bytes().all(|b| b.is_ascii_digit())
        && parts[2].bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_png_header(data: &[u8]) -> bool {
    if data.len() < 29 || &data[..16] != b"\x89PNG\r\n\x1a\n\0\0\0\x0DIHDR" { return false; }
    let width = u32::from_be_bytes(data[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(data[20..24].try_into().unwrap());
    (1..=1280).contains(&width) && (1..=720).contains(&height)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_do_not_replace_game_settings() {
        assert_eq!(Profile::from_index(-1), Profile::GameSettings);
        assert!(Profile::GameSettings.args(false).is_empty());
        assert_eq!(Profile::Low.args(false), ["--cl2-quality=low"]);
        assert_eq!(Profile::Balanced.args(false), ["--cl2-quality=balanced"]);
        assert_eq!(Profile::Quality.args(false), ["--cl2-quality=quality"]);
        assert!(Profile::Quality.args(true).contains(&"--cl2-low-profile"));
    }
    #[test]
    fn no_gpu_benchmark_never_recommends_maximum_quality() {
        assert_eq!(suggested(Some(24 << 30), Some(16)), "Equilibrado");
        assert_eq!(suggested(Some(4 << 30), Some(16)), "Leve");
        assert_eq!(suggested(Some(24 << 30), Some(3)), "Leve");
        assert_eq!(suggested(None, None), "Leve como ponto de partida");
        assert_eq!(memory_from_meminfo("MemFree: 9 kB\nMemTotal: 42 kB"), Some(43008));
        assert_eq!(memory_from_meminfo("MemTotal: 1 MB"), None);
    }
    #[test]
    fn preview_worker_returns_original_pixels_across_threads() {
        use image::ImageEncoder as _;
        let expected = [3, 5, 7, 11, 101, 203, 74, 255];
        let mut encoded = Vec::new();
        image::codecs::png::PngEncoder::new(&mut encoded)
            .write_image(&expected, 2, 1, image::ExtendedColorType::Rgba8).unwrap();
        let data = std::thread::spawn(move || decode_preview(&encoded).expect("valid PNG")).join().unwrap();
        assert_eq!((data.width(), data.height()), (2, 1));
        assert_eq!(data.as_bytes(), expected);
    }

    #[test]
    fn previews_reject_huge_or_malformed_dimensions_before_decode() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0DIHDR\0\0\x05\0\0\0\x02\xd0\x08\x02\0\0\0".to_vec();
        assert!(valid_png_header(&png));
        png[16] = 1;
        assert!(!valid_png_header(&png));
        assert!(!valid_png_header(&png[..15]));
        assert!(completed_export("Comparacao-20261207-105900-a1b2c3d4"));
        assert!(!completed_export("Comparacao-20261207-105900-a1b2c3d4.tmp"));
    }
}
