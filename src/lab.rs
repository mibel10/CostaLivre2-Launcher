mod scene;
use super::{Launcher, Model, Notification, Studio, Tile, utc_day};
use anyhow::{Context, Result, ensure};
use costa_livre_launcher::{
    compat,
    studio::{self, Run, Settings, Widget, world},
};
use scene::Scene;
use serde::{Deserialize, Serialize};
use slint::{Color, ComponentHandle, Model as _, Timer, TimerMode};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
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
        shaders: ui.get_auto_shaders(),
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
    text.push_str("\nMédia por sessão. 1% low usa a média dos tempos do 1% de quadros mais lentos. Percursos nomeados manualmente.\n");
    text.push_str("\nREGIÕES AUTOMÁTICAS    /    até 3 s dos pontos salvos • últimas 20 sessões\n");
    let mut count = 0;
    for run in runs.iter().rev().take(20) {
        for (id, s) in &run.zones {
            let Some(name) = world::REGIONS.get(*id) else {
                continue;
            };
            count += 1;
            let hint = if s.gpu >= 95. {
                "possível limite de GPU"
            } else if s.cpu >= 90. {
                "possível limite de CPU"
            } else if s.low < s.avg * 0.55 {
                "quedas acentuadas"
            } else {
                "sem indicação conclusiva"
            };
            let _ = writeln!(
                text,
                "{} • {name} • {} • {} quadros • {:.1} FPS • 1% low {:.1} • {hint}",
                utc_day(run.date),
                run.runner,
                s.frames,
                s.avg,
                s.low
            );
        }
    }
    if count == 0 {
        text.push_str("Nenhuma posição nova com quadros sincronizados.");
    }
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
    ui.set_auto_shaders(s.shaders);
    ui.set_shader_result(
        studio::read_json::<String>(&root.join("studio-vulkan.json"))
            .unwrap_or_else(|_| "Sem compilação automática registrada.".into())
            .into(),
    );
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
fn load_save(ui: &Studio, model: &Model) {
    let save = model
        .active
        .as_ref()
        .and_then(|v| {
            costa_livre_launcher::saves::profile_for_game(&model.folder, &v.executable)
                .ok()
                .flatten()
        })
        .and_then(|dir| world::read(&dir));
    let pos = save.as_ref().and_then(|s| s.position);
    ui.set_has_position(pos.is_some());
    if let Some(p) = pos {
        ui.set_position_x(p.x);
        ui.set_position_z(p.z);
        ui.set_city(p.region() as i32);
    }
    let owned = save.as_ref().filter(|s| !s.vehicles.is_empty());
    let ids: Vec<i32> = if let Some(s) = owned {
        s.vehicles.iter().map(|v| *v as i32).collect()
    } else {
        (0..20).filter(|i| *i != 3).collect()
    };
    let active = owned.and_then(|s| s.active);
    let names: Vec<slint::SharedString> = ids
        .iter()
        .map(|i| {
            format!(
                "{}{}",
                world::CARS[*i as usize],
                if Some(*i as usize) == active {
                    " • ativo"
                } else {
                    ""
                }
            )
            .into()
        })
        .collect();
    let builds: Vec<slint::SharedString> = ids
        .iter()
        .map(|&id| {
            save.as_ref()
                .and_then(|s| s.builds.get(id as usize))
                .copied()
                .unwrap_or_default()
                .to_string()
                .into()
        })
        .collect();
    ui.set_builds(builds.as_slice().into());
    ui.set_vehicle_ids(ids.as_slice().into());
    ui.set_vehicles(names.as_slice().into());
    ui.set_car(
        ids.iter()
            .position(|i| Some(*i as usize) == active)
            .unwrap_or(0) as i32,
    );
    ui.set_garage_label(
        match &save {
            Some(s) if owned.is_some() => format!(
                "Solo {}  •  {} veículos próprios  /  pintura salva ou prévia local",
                s.slot,
                ids.len()
            ),
            Some(s) => format!("Solo {}  •  garagem vazia  /  catálogo de prévia", s.slot),
            None => {
                "Sem save solo válido  /  catálogo de prévia, modelos simplificados".to_string()
            }
        }
        .into(),
    );
}
struct Models {
    custom: [Option<Scene>; 2],
    root: PathBuf,
    cache: Option<(PathBuf, Option<[u8; 3]>, Option<Scene>)>,
}

fn render(ui: &Studio, models: &mut Models) {
    let custom = &models.custom;
    let garage = ui.get_page() == 4;
    let region = ui.get_city().clamp(0, 5) as usize;
    let pos = ui.get_has_position().then(|| world::Position {
        x: ui.get_position_x(),
        z: ui.get_position_z(),
    });
    let places = scene::landmarks(region);
    if !garage {
        let names: Vec<slint::SharedString> = places.iter().map(|p| p.0.into()).collect();
        if ui.get_landmarks().row_data(0) != names.first().cloned() {
            ui.set_landmarks(names.as_slice().into());
            ui.set_landmark(0);
        }
    }
    let poi = (ui.get_landmark().max(0) as usize).min(places.len() - 1);
    let (_, x, z) = places[poi];
    const MAPS: [&str; 6] = [
        "santa-luz",
        "calado",
        "antutu",
        "vice-city",
        "ilha-das-garcas",
        "rodovia",
    ];
    let row = ui.get_car().max(0) as usize;
    let id = ui.get_vehicle_ids().row_data(row).unwrap_or(0) as usize;
    let build = ui
        .get_builds()
        .row_data(row)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_default();
    let path = if garage {
        let folder = models.root.join("garage");
        let variant = folder.join(format!("{id}-{:016x}.obj", build as u64));
        if ui.get_paint() != 4
            && build != 0
            && variant.symlink_metadata().is_ok_and(|meta| meta.is_file())
        {
            variant
        } else {
            folder.join(format!("{id}.obj"))
        }
    } else {
        models
            .root
            .join("map")
            .join(format!("{}.obj", MAPS[region]))
    };
    let paint = if garage {
        match ui.get_paint() {
            1 => Some([246, 106, 75]),
            2 => Some([117, 222, 197]),
            3 => Some([232, 189, 77]),
            4 => None,
            _ => world::saved_paint(build),
        }
    } else {
        None
    };
    if models
        .cache
        .as_ref()
        .is_none_or(|(prev, color, _)| prev != &path || color != &paint)
    {
        let scene = if path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            match Scene::read_obj(&path, (!garage).then_some(region), paint) {
                Ok(scene) => Some(scene),
                Err(error) => {
                    ui.set_status(format!("Falha no modelo {} • {error:#}", path.display()).into());
                    None
                }
            }
        } else {
            None
        };
        models.cache = Some((path, paint, scene));
    }
    let exported = models
        .cache
        .as_ref()
        .and_then(|(_, _, scene)| scene.as_ref());
    if garage {
        let finish = if build == 0 {
            "Configuração de fábrica".to_string()
        } else {
            let extras = [
                (world::part(build, 0) > 0, "rodas"),
                (world::part(build, 6) > 0, "aerofólio"),
                (world::part(build, 58) > 0, "neon"),
                (((build as u64 >> 60) & 1) == 1, "vidros escuros"),
            ];
            let extras: Vec<_> = extras
                .into_iter()
                .filter_map(|(on, name)| on.then_some(name))
                .collect();
            let color = world::saved_paint(build)
                .map(|[r, g, b]| format!("#{r:02X}{g:02X}{b:02X}"))
                .unwrap_or_else(|| "de fábrica".into());
            format!(
                "Save • pintura {color}  |  {}",
                if extras.is_empty() {
                    "sem acessórios destacados".into()
                } else {
                    extras.join(", ")
                }
            )
        };
        ui.set_vehicle_detail(
            format!(
                "{finish}  /  {}",
                if custom[1].is_some() {
                    "OBJ avulso"
                } else if exported.is_some() {
                    "modelo exportado"
                } else {
                    "geometria simplificada"
                }
            )
            .into(),
        );
    }
    if !garage {
        let location = match pos {
            Some(p) => format!(
                "Save em {}  •  {:.0} m em linha reta",
                world::REGIONS[p.region()],
                (x - p.x).hypot(z - p.z)
            ),
            None => "Sem posição salva".to_string(),
        };
        ui.set_map_label(if custom[0].is_some() {
            "OBJ local  /  sem georreferenciamento".into()
        } else {
            format!(
                "Laranja  X {x:.1}  Z {z:.1}     •     Verde  {location}     /     {} ",
                if exported.is_some() {
                    "geometria exportada"
                } else {
                    "mapa esquemático"
                }
            )
            .into()
        });
    }
    let default;
    let scene = match (custom[garage as usize].as_ref(), exported, garage) {
        (Some(scene), _, _) | (None, Some(scene), true) => scene,
        (None, export, false) => {
            default = if let Some(scene) = export {
                let mut scene = scene.clone();
                scene.add_markers(region, poi, pos);
                scene
            } else {
                Scene::map(region, poi, pos)
            };
            &default
        }
        (None, None, true) => {
            default = Scene::vehicle(
                id,
                ui.get_paint(),
                if ui.get_paint() == 4 { 0 } else { build },
            );
            &default
        }
    };
    let model = garage || custom[0].is_some();
    ui.set_view(scene.render(
        ui.get_yaw().to_radians(),
        ui.get_pitch().to_radians(),
        ui.get_zoom() * if model { 80. } else { 7.8 },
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
    models: &mut Models,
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
        "reload" => {
            load_save(ui, model);
            models.cache = None;
            render(ui, models);
            Ok("Leitura local atualizada.".into())
        }
        "obj" | "clear" => {
            let index = (ui.get_page() == 4) as usize;
            models.custom[index] = if action == "obj" {
                Some(Scene::obj(&path)?)
            } else {
                None
            };
            models.cache = None;
            render(ui, models);
            Ok(if action == "obj" {
                "Modelo local • geometria OBJ sem texturas"
            } else {
                "Visualização do Estúdio"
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
                let result = studio::shaders::replay(&path);
                let msg = match result {
                    Ok(()) => {
                        "Replay Vulkan concluído. O reaproveitamento depende do driver.".to_string()
                    }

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
        load_save(&ui, &model.borrow());
        ui.set_status(
            "Arraste os cartões. Use o canto inferior direito para redimensionar.".into(),
        );
        let root = model
            .borrow()
            .active
            .as_ref()
            .and_then(|version| super::install::executable_path(&folder, version).ok())
            .and_then(|exe| exe.parent().map(|dir| dir.join("Estudio3D")))
            .unwrap_or_else(|| folder.join("Estudio3D"));
        let custom = Rc::new(RefCell::new(Models {
            custom: [None, None],
            root,
            cache: None,
        }));
        let scenes = custom.clone();
        let weak = ui.as_weak();
        ui.on_refresh(move || {
            let Some(ui) = weak.upgrade() else { return };
            match ui.get_page() {
                2 => ui.set_report(summary(&studio::history(&folder)).into()),
                3 | 4 => {
                    if let Ok(mut models) = scenes.try_borrow_mut() {
                        render(&ui, &mut models);
                    }
                }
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
        if studio.borrow().is_some()
            || !ui.get_live_enabled()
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
