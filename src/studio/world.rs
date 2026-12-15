//! Read-only adapter for CostaSlots, CostaLedger and CostaCity (CostaLivre2 4305e91).
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};
pub const REGIONS: [&str; 6] = [
    "Santa Luz",
    "Calado City",
    "Antutu City",
    "Vice City",
    "Ilha das Garças",
    "Rodovia Costeira",
];
pub const CENTERS: [f32; 3] = [265., 495., 721.];
pub const CARS: [&str; 20] = [
    "Santa Luz Sedan",
    "Praia Sedan",
    "Rubi Sedan",
    "Veículo 03",
    "Maré Sedan",
    "Areia Sedan",
    "Solstice Voluta",
    "Mirante Vértice GT",
    "Brisa Compact",
    "Atlântico Executivo",
    "Esmeralda Sedan",
    "Tubarão 600 Moto",
    "Orla Cruiser",
    "Calado Sedan",
    "Antutu Executivo",
    "Vice Flamingo Super",
    "Arraia Strada V12",
    "Vento Corsa",
    "Duna Trilha",
    "Samba 78",
];
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct Position {
    pub x: f32,
    pub z: f32,
}
impl Position {
    pub fn region(self) -> usize {
        let Self { x, z } = self;
        if ((143.0..179.0).contains(&x) && (49.0..80.0).contains(&z))
            || ((134.7..144.0).contains(&x) && (59.6..64.4).contains(&z))
        {
            return 4;
        }
        for (i, center) in CENTERS.iter().enumerate() {
            if (-104.0..50.0).contains(&x) && (*center - 65.0..*center + 65.0).contains(&z) {
                return i + 1;
            }
        }
        if z >= 168. { 5 } else { 0 }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Point {
    position: Option<Position>,
    #[serde(default)]
    ordem_gravacao: i64,
    #[serde(default)]
    gravado_em_utc: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    key: String,
    #[serde(default)]
    owned_vehicles: u32,
    active_garage_vehicle: Option<i32>,
    #[serde(default)]
    mods: Vec<i64>,
    checkpoint: Option<Point>,
    retomada_livre: Option<Point>,
    #[serde(default)]
    ultimo_frete: i32,
    #[serde(default)]
    ultimo_frete_ordem_gravacao: i64,
    #[serde(default)]
    ultimo_frete_gravado_em_utc: i64,
}
#[derive(Deserialize)]
struct Book {
    version: i32,
    accounts: Vec<Account>,
}
#[derive(Default, Debug)]
pub struct Snapshot {
    pub slot: u8,
    pub vehicles: Vec<usize>,
    pub active: Option<usize>,
    pub builds: Vec<i64>,
    pub position: Option<Position>,
    pub stamp: (i64, i64),
}
fn transaction<T>(profile: &Path, name: &str, decode: impl Fn(&[u8]) -> Option<T>) -> Option<T> {
    let mut best = None;
    for entry in fs::read_dir(profile).ok()?.flatten() {
        let file = entry.file_name();
        if file != format!("{name}.0").as_str() && file != format!("{name}.1").as_str() {
            continue;
        }
        let Some(len) = entry
            .metadata()
            .ok()
            .map(|m| m.len())
            .filter(|n| (41..=64 * 1024 * 1024 + 40).contains(n))
        else {
            continue;
        };
        let Ok(f) = crate::saves::checked_open(&entry, len) else {
            continue;
        };
        let mut bytes = Vec::new();
        if f.take(len + 1).read_to_end(&mut bytes).ok() != Some(len as usize) {
            continue;
        }
        let revision = i64::from_le_bytes(bytes[..8].try_into().ok()?);
        if revision <= 0 || best.as_ref().is_some_and(|(r, _)| *r >= revision) {
            continue;
        }
        let hash = Sha256::new()
            .chain_update(&bytes[..8])
            .chain_update(&bytes[40..])
            .finalize();
        if hash[..] == bytes[8..40]
            && let Some(v) = decode(&bytes[40..])
        {
            best = Some((revision, v));
        }
    }
    best.map(|(_, v)| v)
}
// CostaBuildTuning stores the 24-bit RGB at bit 34; zero leaves factory paint.
pub fn saved_paint(build: i64) -> Option<[u8; 3]> {
    let rgb = (build as u64 >> 34) & 0xff_ffff;
    (rgb != 0).then_some([(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8])
}
pub fn part(build: i64, shift: u32) -> u8 {
    ((build as u64 >> shift) & 3) as u8
}

pub fn read(profile: &Path) -> Option<Snapshot> {
    let slot = transaction(profile, "CostaSlotSelecionado", |data| match data {
        [v] if *v < 3 => Some(*v),
        _ => None,
    })
    .unwrap_or(0);
    let file = [
        "CostaBank-v1.json",
        "CostaBank-solo-2.json",
        "CostaBank-solo-3.json",
    ][slot as usize];
    transaction(profile, file, |bytes| {
        let book: Book = serde_json::from_slice(bytes).ok()?;
        if book.version != 1 {
            return None;
        }
        let a = book.accounts.into_iter().find(|a| a.key == "solo")?;
        let vehicles: Vec<_> = (0..CARS.len())
            .filter(|i| a.owned_vehicles & (1 << i) != 0)
            .collect();
        let active = a
            .active_garage_vehicle
            .map(|v| v as usize)
            .filter(|v| vehicles.contains(v));
        let mut snapshot = Snapshot {
            slot: slot + 1,
            vehicles,
            active,
            builds: a.mods.into_iter().take(CARS.len()).collect(),
            ..Default::default()
        };
        for p in [a.checkpoint, a.retomada_livre].into_iter().flatten() {
            let stamp = (p.ordem_gravacao.max(0), p.gravado_em_utc);
            if stamp >= snapshot.stamp
                && let Some(pos) = p.position
                && pos.x.abs() < 10000.
                && pos.z.abs() < 10000.
            {
                snapshot.position = Some(pos);
                snapshot.stamp = stamp;
            }
        }
        if a.ultimo_frete == 1
            && (a.ultimo_frete_ordem_gravacao, a.ultimo_frete_gravado_em_utc) >= snapshot.stamp
        {
            snapshot.position = None
        }
        Some(snapshot)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_selected_slot_ignoring_corrupt_newer_copy_and_other_accounts() {
        let tmp = tempfile::tempdir().unwrap();
        let write = |name: &str, rev: i64, bytes: &[u8]| {
            let mut blob = rev.to_le_bytes().to_vec();
            let hash = Sha256::new()
                .chain_update(&blob)
                .chain_update(bytes)
                .finalize();
            blob.extend(hash);
            blob.extend(bytes);
            fs::write(tmp.path().join(name), blob).unwrap();
        };
        write("CostaSlotSelecionado.0", 1, &[1]);
        write("CostaBank-solo-2.json.0",3,br#"{"version":1,"accounts":[{"key":"other","ownedVehicles":7},{"key":"solo","ownedVehicles":524290,"activeGarageVehicle":19,"mods":[0,-9223371478560735232],"checkpoint":{"position":{"x":2,"z":265},"ordemGravacao":1},"retomadaLivre":{"position":{"x":-45,"z":495},"ordemGravacao":2}}]}"#);
        write("CostaBank-solo-2.json.1", 4, b"{}");
        let s = read(tmp.path()).unwrap();
        assert_eq!(s.vehicles, [1, 19]);
        assert_eq!(s.active, Some(19));
        assert_eq!(s.position.unwrap().region(), 2);
    }
    #[test]
    fn saved_body_color_preserves_rgb_with_signed_accessory_bit() {
        let build = (0x1234AB_i64 << 34) | i64::MIN | (2 << 58);
        assert_eq!(saved_paint(build), Some([0x12, 0x34, 0xAB]));
        assert_eq!(part(build, 58), 2);
        assert_eq!(saved_paint(i64::MIN), None);
    }
    #[test]
    fn borders_follow_city_rectangles() {
        for (x, z, region) in [
            (-104., 200., 1),
            (50., 200., 5),
            (1., 330., 5),
            (1., 721., 3),
            (150., 62., 4),
            (20., 120., 0),
        ] {
            assert_eq!(Position { x, z }.region(), region)
        }
    }
}

pub struct Watch {
    stop: std::sync::mpsc::Sender<()>,
    worker: std::thread::JoinHandle<Vec<(f64, usize)>>,
}
impl Watch {
    pub fn start(root: &Path, exe: &Path, start: std::time::Instant) -> Self {
        let (stop, rx) = std::sync::mpsc::channel();
        let (root, exe) = (root.to_owned(), exe.to_owned());
        let worker = std::thread::spawn(move || {
            let mut marks = vec![];
            let mut signature = None;
            let mut last = None;
            let mut initialized = false;
            loop {
                if let Ok(Some(folder)) = crate::saves::profile_for_game(&root, &exe) {
                    let key = fs::read_dir(&folder)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .filter(|e| {
                            e.file_name().to_str().is_some_and(|s| {
                                s.starts_with("CostaBank-")
                                    || s.starts_with("CostaSlotSelecionado.")
                            })
                        })
                        .filter_map(|e| e.metadata().ok()?.modified().ok())
                        .max();
                    if signature != key || !initialized {
                        if let Some(s) = read(&folder) {
                            let point = (s.slot, s.stamp, s.position);
                            if initialized
                                && last != Some(point)
                                && s.stamp != (0, 0)
                                && let Some(pos) = s.position
                            {
                                marks.push((start.elapsed().as_secs_f64(), pos.region()));
                            }
                            last = Some(point);
                            signature = key;
                        }
                        initialized = true;
                    }
                }
                if !matches!(
                    rx.recv_timeout(std::time::Duration::from_secs(1)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
            }
            marks
        });
        Self { stop, worker }
    }
    pub fn finish(self) -> Vec<(f64, usize)> {
        let _ = self.stop.send(());
        self.worker.join().unwrap_or_default()
    }
}
