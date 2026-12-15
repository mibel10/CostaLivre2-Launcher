//! Optional launcher instrumentation and local, read-only save integration.
pub mod shaders;
pub mod world;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

pub const CORNERS: [&str; 4] = ["top-left", "top-right", "bottom-left", "bottom-right"];
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub delta: bool,
    pub dedup: bool,
    pub overlay: bool,
    pub log: bool,
    pub live: bool,
    pub shaders: bool,
    pub corner: usize,
    pub size: u8,
    pub metrics: [bool; 9],
    pub region: String,
    pub accent: String,
    pub surface: String,
    pub widgets: Vec<Widget>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Widget {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub visible: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            delta: false,
            dedup: false,
            overlay: false,
            log: false,
            live: false,
            shaders: false,
            corner: 0,
            size: 18,
            metrics: [true; 9],
            region: "Santa Luz".into(),
            accent: String::new(),
            surface: String::new(),
            widgets: (0..4)
                .map(|i| Widget {
                    x: 12 + (i % 2) * 332,
                    y: 12 + (i / 2) * 150,
                    w: 315,
                    h: 134,
                    visible: true,
                })
                .collect(),
        }
    }
}
pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = fs::File::open(path)?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= 2_000_000,
        "arquivo inválido"
    );
    Ok(serde_json::from_reader(file.take(2_000_001))?)
}
pub fn save_json(root: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    let mut temp = NamedTempFile::new_in(root)?;
    serde_json::to_writer_pretty(&mut temp, value)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(root.join(name))?;
    Ok(())
}
impl Settings {
    pub fn load(root: &Path) -> Self {
        let mut s: Self = read_json(&root.join("studio.json")).unwrap_or_default();
        s.corner = s.corner.min(3);
        s.size = s.size.clamp(12, 32);
        if s.widgets.len() != 4 {
            s.widgets = Self::default().widgets
        }
        s.region = s
            .region
            .chars()
            .filter(|c| !c.is_control())
            .take(36)
            .collect();
        s
    }
    pub fn save(&self, root: &Path) -> Result<()> {
        save_json(root, "studio.json", self)
    }
    pub fn mango(&self, folder: &Path) -> String {
        let [fps, avg, low, api, cpu, gpu, ram, vram, frame] = self.metrics;
        let mut lines = vec![format!(
            "position={}\nfont_size={}\nbackground_alpha=0.65",
            CORNERS[self.corner], self.size
        )];
        for (key, on) in [
            ("fps", fps),
            ("dx_api", api),
            ("hide_engine_names", !api),
            ("engine_version", api),
            ("vulkan_driver", api),
            ("cpu_stats", cpu),
            ("gpu_stats", gpu),
            ("ram", ram),
            ("vram", vram),
            ("frame_timing", frame),
            ("no_display", !self.overlay),
        ] {
            lines.push(format!("{key}={}", u8::from(on)));
        }
        if avg || low {
            lines.push(format!(
                "fps_metrics={}",
                match (avg, low) {
                    (true, true) => "avg,0.01",
                    (true, _) => "avg",
                    _ => "0.01",
                }
            ));
        }
        if self.log {
            lines.push(format!(
                "autostart_log=1\nlog_interval=0\noutput_folder={}",
                folder.display()
            ));
        }
        lines.join("\n")
    }
}

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Stats {
    pub avg: f64,
    pub low: f64,
    pub cpu: f64,
    pub gpu: f64,
    pub frames: usize,
}
#[derive(Serialize, Deserialize)]
pub struct Run {
    pub date: u64,
    pub seconds: u64,
    pub region: String,
    pub runner: String,
    pub version: String,
    pub ok: bool,
    pub stats: Option<Stats>,
    #[serde(default)]
    pub zones: Vec<(usize, Stats)>,
}
pub fn history(root: &Path) -> Vec<Run> {
    read_json(&root.join("studio-runs.json")).unwrap_or_default()
}

#[cfg(test)]
fn parse(reader: impl BufRead) -> Option<Stats> {
    analyze(reader, &[], 0.).map(|v| v.0)
}
fn analyze(
    reader: impl BufRead,
    marks: &[(f64, usize)],
    end: f64,
) -> Option<(Stats, Vec<(usize, Stats)>)> {
    let mut times = Vec::new();
    let mut cols = None;
    let mut frames = Vec::new();
    let mut cpu = 0.;
    let mut gpu = 0.;
    for line in reader.lines().map_while(std::result::Result::ok) {
        let row: Vec<_> = line
            .split(',')
            .map(|v| v.trim().trim_matches('"'))
            .collect();
        let Some((ms, c, g, elapsed, seconds)) = cols else {
            let index = |key: &str| row.iter().position(|s| s.eq_ignore_ascii_case(key));
            if let Some(t) = index("frametime").or_else(|| index("MsBetweenPresents")) {
                cols = Some((
                    t,
                    index("cpu_load"),
                    index("gpu_load"),
                    index("elapsed"),
                    index("TimeInSeconds"),
                ));
            }
            continue;
        };
        let number = |i: usize| row.get(i)?.parse::<f64>().ok().filter(|v| v.is_finite());
        let Some(t) = number(ms).filter(|v| *v > 0. && *v < 60000.) else {
            continue;
        };
        frames.push(t);
        let a = c.and_then(number).unwrap_or(0.);
        let b = g.and_then(number).unwrap_or(0.);
        cpu += a;
        gpu += b;
        if !marks.is_empty() {
            let time = elapsed
                .and_then(number)
                .map(|v| v / 1e9)
                .or_else(|| seconds.and_then(number));
            times.push((time, a as f32, b as f32));
        }
        if frames.len() >= 3_000_000 {
            break;
        }
    }
    let mut groups = std::collections::BTreeMap::new();
    // Align the last recorded frame with shutdown. Only use frames within
    // 3 seconds of a fresh save, never extrapolate over gaps or loading.
    if let Some((Some(last), _, _)) = times.last() {
        for (&ms, (time, a, b)) in frames.iter().zip(&times) {
            let Some(t) = time else { continue };
            let wall = end - (last - t);
            let i = marks.partition_point(|(s, _)| *s < wall);
            if let Some((_, id)) = marks[i.saturating_sub(1)..(i + 1).min(marks.len())]
                .iter()
                .filter(|(s, _)| (s - wall).abs() <= 3.)
                .min_by(|a, b| (a.0 - wall).abs().total_cmp(&(b.0 - wall).abs()))
            {
                let (list, c, g) = groups.entry(*id).or_insert_with(|| (Vec::new(), 0., 0.));
                list.push(ms);
                *c += f64::from(*a);
                *g += f64::from(*b);
            }
        }
    }
    let zones = groups
        .into_iter()
        .filter_map(|(id, (list, c, g))| summarize(list, c, g).map(|s| (id, s)))
        .collect();
    Some((summarize(frames, cpu, gpu)?, zones))
}
fn summarize(mut frames: Vec<f64>, cpu: f64, gpu: f64) -> Option<Stats> {
    let n = frames.len();
    if n == 0 {
        return None;
    }
    let slow = n.div_ceil(100);
    frames.select_nth_unstable_by(slow - 1, |a, b| b.total_cmp(a));
    let fps = |v: &[f64]| 1000. * v.len() as f64 / v.iter().sum::<f64>();
    Some(Stats {
        avg: fps(&frames),
        low: fps(&frames[..slow]),
        frames: n,
        cpu: cpu / n as f64,
        gpu: gpu / n as f64,
    })
}

pub struct Session {
    root: PathBuf,
    dir: Option<tempfile::TempDir>,
    run: Run,
    start: Instant,
    log: bool,
    watch: Option<world::Watch>,
    capture: Option<tempfile::TempDir>,
}
impl Session {
    pub fn prepare(root: &Path, exe: &Path, tag: &str, command: &mut Command) -> Self {
        let s = Settings::load(root);
        let runner = if crate::compat::uses_compat(exe) {
            crate::compat::selected_runner(root)
                .map(|r| r.label())
                .unwrap_or("Linux")
        } else {
            std::env::consts::OS
        };
        let dir = (s.log || s.overlay)
            .then(|| {
                tempfile::Builder::new()
                    .prefix(".cl2-metrics-")
                    .tempdir_in(root)
                    .ok()
            })
            .flatten();
        if cfg!(target_os = "linux")
            && let Some(ref tmp) = dir
        {
            let config = tmp.path().join("MangoHud.conf");
            if !tmp.path().to_string_lossy().contains(['\n', '\r'])
                && fs::write(&config, s.mango(tmp.path())).is_ok()
            {
                command
                    .env("MANGOHUD", "1")
                    .env("MANGOHUD_CONFIGFILE", config)
                    .env_remove("MANGOHUD_CONFIG");
            }
        }
        let start = Instant::now();
        Self {
            watch: s.log.then(|| world::Watch::start(root, exe, start)),
            capture: if s.shaders {
                shaders::capture(root, command).ok()
            } else {
                None
            },
            root: root.into(),
            dir,
            start,
            log: s.log,
            run: Run {
                date: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                seconds: 0,
                region: s.region,
                runner: runner.into(),
                version: tag.into(),
                ok: false,
                stats: None,
                zones: Vec::new(),
            },
        }
    }
    #[cfg(windows)]
    pub fn attach(&self, pid: u32, exe: &Path) {
        use std::os::windows::process::CommandExt;
        let Some(tmp) = &self.dir else { return };
        let powershell =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
                .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let mut helper = Command::new(powershell);
        helper.env_remove("CL2_PLAYER_LOG");
        if let Ok(Some(profile)) = crate::saves::profile_for_game(&self.root, exe) {
            helper.env("CL2_PLAYER_LOG", profile.join("Player.log"));
        }
        let _ = helper
            .creation_flags(0x08000000)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                include_str!("overlay.ps1"),
            ])
            .env("CL2_GAME_PID", pid.to_string())
            .env("CL2_SETTINGS", self.root.join("studio.json"))
            .env("CL2_LOG", tmp.path().join("frames.csv"))
            .spawn();
    }
    pub fn finish(mut self, ok: bool) {
        if ok && let Some(temp) = self.capture.take() {
            let root = self.root.clone();
            std::thread::spawn(move || shaders::warm(&root, temp));
        }
        if !self.log {
            return;
        }
        let end = self.start.elapsed().as_secs_f64();
        self.run.seconds = end as u64;
        self.run.ok = ok;
        std::thread::spawn(move || {
            static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let Ok(_guard) = LOCK.lock() else { return };
            let marks = self.watch.map(world::Watch::finish).unwrap_or_default();
            if let Some(tmp) = self.dir {
                let result = fs::read_dir(tmp.path())
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.extension().is_some_and(|s| s == "csv")
                            && p.symlink_metadata().is_ok_and(|m| m.is_file())
                    })
                    .filter_map(|p| {
                        analyze(
                            BufReader::new(fs::File::open(p).ok()?.take(512 * 1024 * 1024)),
                            &marks,
                            end,
                        )
                    })
                    .max_by_key(|s| s.0.frames);
                if let Some((all, zones)) = result {
                    self.run.stats = Some(all);
                    self.run.zones = zones;
                }
            }
            let mut runs = history(&self.root);
            runs.push(self.run);
            runs.sort_by_key(|r| r.date);
            runs.drain(..runs.len().saturating_sub(1000));
            let _ = save_json(&self.root, "studio-runs.json", &runs);
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_matches_frames_near_recent_checkpoints() {
        let csv=b"frametime,elapsed,cpu_load,gpu_load\n10,1000000000,15,99\n20,12000000000,50,10\n40,20000000000,99,20\n";
        let (all, zones) = analyze(csv.as_slice(), &[(11., 1), (30., 4)], 30.).unwrap();
        assert_eq!(all.frames, 3);
        assert_eq!(zones.len(), 2);
        assert_eq!(zones[0].1.avg, 100.);
        assert_eq!(zones[1].1.avg, 25.);
    }
    #[test]
    fn slowest_one_percent() {
        let csv = format!(
            "system\nfps,frametime,cpu_load,gpu_load\n{}10,100,50,99\n",
            "100,10,50,99\n".repeat(99)
        );
        let s = parse(csv.as_bytes()).unwrap();
        assert_eq!(s.low, 10.);
        assert!((s.avg - 91.743).abs() < 0.01);
        assert_eq!(s.gpu, 99.);
        assert!(parse("MsBetweenPresents,Runtime\nNaN,DXGI\n".as_bytes()).is_none());
    }
    #[test]
    fn presentmon_v1_skips_missing_intervals() {
        let s = parse(b"Application,Runtime,MsBetweenPresents\r\ngame,DXGI,0\r\ngame,DXGI,20\r\ngame,DXGI,10\r\n".as_slice()).unwrap();
        assert_eq!(s.frames, 2);
        assert_eq!(s.low, 50.);
        assert!((s.avg - 66.667).abs() < 0.01);
    }

    #[test]
    fn selectable_metrics() {
        let mut s = Settings::default();
        s.metrics[1] = false;
        s.metrics[5] = false;
        let config = s.mango(Path::new("."));
        assert!(config.contains("fps_metrics=0.01"));
        assert!(config.contains("gpu_stats=0"));
        assert!(!config.contains("autostart_log"));
    }
}
