mod scene;
use super::{Launcher, Model, Notification, Studio, Tile, utc_day};
use anyhow::{Context, Result, ensure};
use costa_livre_launcher::{
    compat,
    studio::{self, Run, Settings, Widget},
};
use scene::Scene;
use serde::{Deserialize, Serialize};
use slint::{Color, ComponentHandle, Model as _, Timer, TimerMode};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

fn color(s: &str) -> Result<Color> {
    if s.is_empty() {
        return Ok(Color::default());
    }
    ensure!(
        s.starts_with('#') && s.len() == 7 && s[1..].bytes().all(|v| v.is_ascii_hexdigit()),
        "Use #RRGGBB ou deixe a cor vazia"
    );
    Ok(Color::from_argb_encoded(
        0xff000000 | u32::from_str_radix(&s[1..], 16)?,
    ))
}
fn apply(ui: &Launcher, s: &Settings) {
    ui.set_studio_accent(color(&s.accent).unwrap_or_default());
    ui.set_studio_surface(color(&s.surface).unwrap_or_default());
    ui.set_live_enabled(s.live);
}
#[derive(Serialize, Deserialize)]
struct Theme {
    accent: String,
    surface: String,
    live: bool,
    widgets: Vec<Widget>,
}

fn settings(ui: &Studio) -> Result<Settings> {
    let region: String = ui
        .get_region()
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(36)
        .collect();
    ensure!(
        !ui.get_record() || !region.is_empty(),
        "Informe a região da sessão"
    );
    let mut settings = Settings {
        delta: ui.get_delta(),
        dedup: ui.get_dedup(),
        live: ui.get_live(),
        overlay: ui.get_overlay(),
        log: ui.get_record(),
        region,
        corner: ui.get_corner().clamp(0, 3) as usize,
        size: ui.get_font().round() as u8,
        metrics: std::array::from_fn(|i| ui.get_metrics().row_data(i).unwrap_or(false)),
        accent: ui.get_accent().trim().into(),
        surface: ui.get_surface().trim().into(),
        widgets: ui
            .get_tiles()
            .iter()
            .map(|t| Widget {
                x: t.left,
                y: t.top,
                w: t.wide,
                h: t.tall,
                visible: t.visible,
            })
            .collect(),
    };
    ensure!(
        !settings.overlay || settings.metrics.iter().any(|x| *x),
        "Selecione pelo menos uma métrica"
    );
    color(&settings.accent)?;
    color(&settings.surface)?;
    settings.size = settings.size.clamp(12, 32);
    Ok(settings)
}

fn summary(runs: &[Run]) -> String {
    use std::fmt::Write;
    if runs.is_empty() {
        return "Ative o histórico na aba Overlay e mantenha o launcher aberto até fechar o jogo.\n\nPara comparar Wine e Proton, repita o mesmo percurso com cada runtime. Os perfis de saves são separados.".into();
    }
    let longest = runs.iter().max_by_key(|r| r.seconds).unwrap();
    let mut regions = BTreeMap::new();
    let mut total = 0u64;
    for r in runs {
        total = total.saturating_add(r.seconds);
        let (count, duration, avg, low, cpu, gpu, fail) = regions
            .entry((&r.region, &r.runner, &r.version))
            .or_insert((0u32, 0u64, 0., 0., 0., 0., 0));
        *duration = duration.saturating_add(r.seconds);
        if !r.ok {
            *fail += 1
        }
        if let Some(s) = &r.stats {
            *count += 1;
            *avg += s.avg;
            *low += s.low;
            *cpu += s.cpu;
            *gpu += s.gpu;
        }
    }
    let mut text = format!(
        "RETROSPECTIVA LOCAL    /    {} sessões    ·    {} h {} min\nMaior sessão  ·  {} min em {}  ·  {}\n\nREGIÃO    /    RUNTIME    /    VERSÃO\n",
        runs.len(),
        total / 3600,
        total / 60 % 60,
        longest.seconds / 60,
        longest.region,
        utc_day(longest.date)
    );
    for ((region, runtime, version), (count, duration, avg, low, cpu, gpu, fail)) in regions {
        let _ = writeln!(
            text,
            "\n{region}   /   {runtime}   /   {version}   ·   {} min   ·   {fail} saídas com erro",
            duration / 60
        );
        if count == 0 {
            text.push_str("Sem amostras de quadros. Confira o provedor na aba Overlay.\n");
            continue;
        }
        let n = f64::from(count);
        let _ = write!(
            text,
            "{count} medições   ·   {:.1} FPS médios   ·   {:.1} FPS em 1% low",
            avg / n,
            low / n
        );
        if gpu + cpu > 0. {
            let _ = write!(text, "   ·   CPU {:.0}%   GPU {:.0}%", cpu / n, gpu / n);
            if gpu / n >= 95. {
                text.push_str("   ·   possível limite de GPU")
            } else if cpu / n >= 90. {
                text.push_str("   ·   possível limite de CPU")
            }
        }
        if low < avg * 0.55 {
            text.push_str("   ·   quedas acentuadas")
        }
        text.push('\n');
    }
    text.push_str("\nMédia por sessão. 1% low usa a média dos tempos do 1% de quadros mais lentos. Regiões informadas manualmente.\n");
    text
}

fn populate(ui: &Studio, root: &Path, s: &Settings) {
    let runs = studio::history(root);
    let total = runs.iter().map(|r| r.seconds).fold(0, u64::saturating_add);
    let last = runs.last();
    let values = [
        (
            "Atividade",
            format!(
                "{} sessões\n{} h {} min",
                runs.len(),
                total / 3600,
                total / 60 % 60
            ),
        ),
        (
            "Última sessão",
            last.map(|r| format!("{}  /  {}\n{}", r.region, r.runner, utc_day(r.date)))
                .unwrap_or("Nenhuma sessão registrada".into()),
        ),
        (
            "Desempenho",
            last.and_then(|r| r.stats.as_ref())
                .map(|s| format!("{:.1} FPS médios\n{:.1} FPS em 1% low", s.avg, s.low))
                .unwrap_or("Sem amostras".into()),
        ),
        (
            "Overlay",
            format!(
                "{}  /  {} px\n{}",
                if s.overlay { "Ativo" } else { "Desativado" },
                s.size,
                s.region
            ),
        ),
    ];
    ui.set_tiles(
        values
            .map(|(label, value)| Tile {
                label: label.into(),
                value: value.into(),
                ..Default::default()
            })
            .into(),
    );
    for (i, w) in s.widgets.iter().enumerate() {
        place(ui, i, w.x, w.y, w.w, w.h, Some(w.visible));
    }
    ui.set_report(summary(&runs).into());
    ui.set_metrics(s.metrics.into());
    ui.set_corner(s.corner as _);
    ui.set_font(s.size as _);
    ui.set_region(s.region.clone().into());
    ui.set_overlay(s.overlay);
    ui.set_record(s.log);
    ui.set_live(s.live);
    ui.set_delta(s.delta);
    ui.set_dedup(s.dedup);
    ui.set_accent(s.accent.clone().into());
    ui.set_surface(s.surface.clone().into());
    ui.set_provider(if cfg!(windows){"Windows  /  Use janela sem borda. FPS e runtime de apresentação exigem PresentMon.exe no PATH e permissão de captura. CPU do sistema, GPU e memória do jogo."}else{"Linux  /  Requer MangoHud recente instalado para Vulkan, incluindo DXVK e VKD3D. CPU, GPU e memória são do sistema. Verifique a camada no ambiente do jogo."}.into());
}
fn place(ui: &Studio, i: usize, x: i32, y: i32, w: i32, h: i32, visible: Option<bool>) {
    let model = ui.get_tiles();
    if let Some(mut t) = model.row_data(i) {
        t.left = x.clamp(0, 1800);
        t.top = y.clamp(0, 1200);
        t.wide = w.clamp(180, 460);
        if h < 0 {
            t.visible = !t.visible
        } else {
            t.tall = h.clamp(90, 260);
        }
        if let Some(v) = visible {
            t.visible = v
        }
        model.set_row_data(i, t);
    }
}

fn simulate(power: f32, mass: f32, drag: f32, grip: f32) -> String {
    let mut v = 0f32;
    let mut distance = 0.;
    let mut sprint = None;
    let mut quarter = None;
    for i in 1..=18000 {
        let traction = (power * 735.5 * 0.85 / v.max(1.)).min(grip * mass * 9.81);
        let resistance = 0.5 * 1.225 * drag * v * v + 0.013 * mass * 9.81;
        v += (traction - resistance) / mass * 0.01;
        distance += v * 0.01;
        if v >= 100. / 3.6 && sprint.is_none() {
            sprint = Some(i)
        }
        if distance >= 402.336 && quarter.is_none() {
            quarter = Some(i)
        }
    }
    let time = |v: Option<i32>| {
        v.map(|i| format!("{:.2} s", i as f32 / 100.))
            .unwrap_or("não atingido".into())
    };
    format!(
        "0–100 km/h   {}     ·     ¼ milha   {}     ·     Após 180 s   {:.0} km/h",
        time(sprint),
        time(quarter),
        v * 3.6
    )
}
fn render(ui: &Studio, custom: &[Option<Scene>; 2]) {
    let garage = ui.get_page() == 4;
    let default;
    let scene = if let Some(s) = &custom[garage as usize] {
        s
    } else {
        default = if garage {
            Scene::car(
                ui.get_car(),
                [[246, 106, 75], [117, 222, 197], [232, 189, 77]]
                    [ui.get_paint().clamp(0, 2) as usize],
            )
        } else {
            Scene::city(ui.get_city(), 0.)
        };
        &default
    };
    let model = garage || custom[0].is_some();
    ui.set_view(scene.render(
        ui.get_yaw().to_radians(),
        ui.get_pitch().to_radians(),
        ui.get_zoom() * if model { 84. } else { 7.8 },
        if model { 0.8 } else { 1. },
        760,
        310,
    ));
}
fn runtime(model: &Model) -> String {
    if model
        .active
        .as_ref()
        .is_some_and(|v| compat::uses_compat(&v.executable))
        && let Ok(r) = compat::selected_runner(&model.folder)
    {
        return r.label().into();
    }
    std::env::consts::OS.into()
}
fn command(
    ui: &Studio,
    action: &str,
    main: &Launcher,
    model: &mut Model,
    tx: &mpsc::Sender<Notification>,
    custom: &mut [Option<Scene>; 2],
) -> Result<String> {
    let root = model.folder.clone();
    let path = PathBuf::from(ui.get_path().trim());
    match action {
        "save" => {
            let s = settings(ui)?;
            s.save(&root)?;
            apply(main, &s);
            populate(ui, &root, &s);
            Ok("Salvo. Ajustes do jogo valem na próxima abertura.".into())
        }
        "reset" => {
            for (i, w) in Settings::default().widgets.iter().enumerate() {
                place(ui, i, w.x, w.y, w.w, w.h, Some(true));
            }
            Ok("Posições restauradas. Salve para manter.".into())
        }
        "runner" => {
            let other = compat::available_alternative(&root)
                .context("Instale o outro runtime antes de alternar.")?;
            model.maintain(
                if other == compat::Runner::Wine {
                    "wine"
                } else {
                    "proton"
                },
                "",
                "",
                tx.clone(),
            );
            ui.set_runtime(runtime(model).into());
            Ok(model.maintenance_status.clone())
        }
        "obj" | "clear" => {
            let index = (ui.get_page() == 4) as usize;
            custom[index] = if action == "obj" {
                Some(Scene::obj(&path)?)
            } else {
                None
            };
            render(ui, custom);
            Ok(if action == "obj" {
                "Modelo local • geometria OBJ sem texturas"
            } else {
                "Visualização conceitual"
            }
            .into())
        }
        "export" => {
            let target = root.join("retrospectiva.txt");
            fs::write(&target, ui.get_report().as_bytes())?;
            Ok(format!("Resumo em {}", target.display()))
        }
        "export-theme" | "import-theme" => {
            ensure!(
                path.is_absolute() && path.extension().is_some_and(|v| v == "json"),
                "Informe o caminho completo de um .json"
            );
            if action == "export-theme" {
                let s = settings(ui)?;
                let theme = Theme {
                    accent: s.accent,
                    surface: s.surface,
                    live: s.live,
                    widgets: s.widgets,
                };
                let f = fs::File::create_new(path)?;
                serde_json::to_writer_pretty(f, &theme)?;
                Ok("Tema exportado.".into())
            } else {
                let theme: Theme = studio::read_json(&path)?;
                color(&theme.accent)?;
                color(&theme.surface)?;
                ensure!(theme.widgets.len() == 4, "Tema inválido");
                ui.set_accent(theme.accent.into());
                ui.set_surface(theme.surface.into());
                ui.set_live(theme.live);
                for (i, w) in theme.widgets.iter().enumerate() {
                    place(ui, i, w.x, w.y, w.w, w.h, Some(w.visible));
                }
                Ok("Tema importado. Salve para aplicar.".into())
            }
        }
        "shaders" => {
            ensure!(
                path.is_absolute()
                    && path.is_file()
                    && path.extension().is_some_and(|v| v == "foz"),
                "Selecione um arquivo .foz local"
            );
            ensure!(
                !model.game_running() && !ui.get_working(),
                "Aguarde o fim da sessão"
            );
            let weak = ui.as_weak();
            ui.set_working(true);
            std::thread::spawn(move || {
                let result = Command::new("fossilize-replay").arg(path).status();
                let msg = match result {
                    Ok(status) if status.success() => {
                        "Replay Vulkan concluído. O reaproveitamento depende do driver.".to_string()
                    }
                    Ok(status) => format!("O replay terminou com {status}"),
                    Err(e) => format!("Falha ao executar fossilize-replay: {e}"),
                };
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_working(false);
                    ui.set_status(msg.into())
                });
            });
            Ok("Compilando em segundo plano…".into())
        }
        _ => anyhow::bail!("Ação desconhecida"),
    }
}

pub fn bind(
    main: &Launcher,
    state: &Rc<RefCell<Model>>,
    events: &mpsc::Sender<Notification>,
) -> Timer {
    let root = state.borrow().folder.clone();
    apply(main, &Settings::load(&root));
    let studio = Rc::new(RefCell::new(None::<Studio>));
    let panel = studio.clone();
    let main_weak = main.as_weak();
    let model = state.clone();
    let tx = events.clone();
    main.on_open_studio(move || {
        let Some(main) = main_weak.upgrade() else {
            return;
        };
        if let Some(ui) = panel.borrow().as_ref() {
            let _ = ui.show();
            return;
        }
        let Ok(ui) = Studio::new() else { return };
        let folder = model.borrow().folder.clone();
        populate(&ui, &folder, &Settings::load(&folder));
        ui.set_runtime(runtime(&model.borrow()).into());
        ui.set_city(main.get_city());
        ui.set_status(
            "Arraste os cartões. Use o canto inferior direito para redimensionar.".into(),
        );
        let custom = Rc::new(RefCell::new([None, None]));
        let scenes = custom.clone();
        let weak = ui.as_weak();
        ui.on_refresh(move || {
            let Some(ui) = weak.upgrade() else { return };
            match ui.get_page() {
                2 => ui.set_report(summary(&studio::history(&folder)).into()),
                3 | 4 => render(&ui, &scenes.borrow()),
                5 => ui.set_simulation(
                    simulate(ui.get_power(), ui.get_mass(), ui.get_drag(), ui.get_grip()).into(),
                ),
                _ => {}
            }
        });
        let weak = ui.as_weak();
        ui.on_place(move |i, x, y, w, h| {
            if let Some(ui) = weak.upgrade() {
                place(&ui, i as usize, x, y, w, h, None)
            }
        });
        let weak = ui.as_weak();
        let parent = main.as_weak();
        let current = model.clone();
        let send = tx.clone();
        ui.on_action(move |action| {
            if let (Some(ui), Some(parent)) = (weak.upgrade(), parent.upgrade()) {
                let message = command(
                    &ui,
                    &action,
                    &parent,
                    &mut current.borrow_mut(),
                    &send,
                    &mut custom.borrow_mut(),
                )
                .unwrap_or_else(|e| format!("{e:#}"));
                ui.set_status(message.into());
            }
        });
        if ui.show().is_ok() {
            *panel.borrow_mut() = Some(ui);
        }
    });
    let timer = Timer::default();
    let parent = main.as_weak();
    let start = Instant::now();
    let state = state.clone();
    let current = RefCell::new(root);
    timer.start(TimerMode::Repeated, Duration::from_millis(125), move || {
        let Some(ui) = parent.upgrade() else { return };
        let Ok(model) = state.try_borrow() else {
            return;
        };
        let changed = model.folder != *current.borrow();
        if changed
            || !ui.window().is_visible()
            || studio
                .borrow()
                .as_ref()
                .is_some_and(|s| !s.window().is_visible())
        {
            if let Some(panel) = studio.borrow_mut().take() {
                let _ = panel.hide();
            }
        }
        if changed {
            *current.borrow_mut() = model.folder.clone();
            apply(&ui, &Settings::load(&model.folder));
        }
        if !ui.get_live_enabled()
            || ui.get_page() != 0
            || ui.get_launcher_mode() != 0
            || ui.get_host_minimized()
            || ui.get_reduce_motion()
            || ui.get_low_profile()
            || ui.get_launcher_light()
            || model.game_running()
        {
            return;
        }
        let t = start.elapsed().as_secs_f32();
        let city = if ui.get_cover_choice() == 0 {
            ui.get_city()
        } else {
            ui.get_cover_choice() - 1
        };
        ui.set_live_cover(Scene::city(city, t).render(0.65 + t * 0.045, 0.46, 14., 1.8, 448, 288));
    });
    timer
}
