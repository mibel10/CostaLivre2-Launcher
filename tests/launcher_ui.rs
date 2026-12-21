#![cfg(feature = "desktop")]

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize, Rgb8Pixel};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

slint::include_modules!();

struct Offscreen(Rc<MinimalSoftwareWindow>, Option<Rc<Cell<Duration>>>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.1.as_ref().map_or_else(
            || {
                static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                START.get_or_init(std::time::Instant::now).elapsed()
            },
            |clock| clock.get(),
        )
    }
}

fn click(ui: &Launcher, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    slint::platform::update_timers_and_animations();
}

fn activate_focused(ui: &Launcher, id: &str) {
    ui.set_pad_focus(id.into());
    slint::platform::update_timers_and_animations();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
    ui.set_pad_focus("".into());
    slint::platform::update_timers_and_animations();
}

fn open_home_extras(ui: &Launcher, window: &MinimalSoftwareWindow) {
    if ui.get_home_extras_open() {
        return;
    }
    activate_focused(ui, "home-more");
    assert!(ui.get_home_extras_open(), "the home shortcut drawer opens with keyboard focus");
    let size = ui.window().size();
    let width = size.width as usize;
    let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
    ui.window().request_redraw();
    assert!(window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width);
    }));
}

// A software frame must contain visible contrast across appreciable areas.
// One bright glyph/sample is not stable across Windows/Linux font rasterizers,
// antialiasing, dark palettes, or an in-progress opacity animation.
fn rendered_contrast(pixels: &[Rgb8Pixel]) -> (u8, u8) {
    let mut levels = [0usize; 256];
    for px in pixels {
        let lightness = (54 * u16::from(px.r) + 183 * u16::from(px.g) + 19 * u16::from(px.b)) / 256;
        levels[usize::from(lightness)] += 1;
    }
    let percentile = |rank: usize| {
        let mut seen = 0;
        levels.iter().enumerate().find_map(|(value, count)| {
            seen += count;
            (seen >= rank).then_some(value as u8)
        }).unwrap_or_default()
    };
    let cutoff = (pixels.len() / 100).max(1);
    (percentile(cutoff), percentile(pixels.len().saturating_sub(cutoff).saturating_add(1)))
}

const MIN_FRAME_CONTRAST: u8 = 32;

fn render(window: &MinimalSoftwareWindow, width: usize, height: usize, name: &str) {
    slint::platform::update_timers_and_animations();
    let mut pixels = vec![Rgb8Pixel::default(); width * height];
    assert!(window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width);
    }), "{name} ({width}×{height}): no redraw requested");
    let (low, high) = rendered_contrast(&pixels);
    if let Some(path) = std::env::var_os("CL2_UI_PREVIEW_DIR") {
        use std::io::Write;
        let path = std::path::PathBuf::from(path);
        std::fs::create_dir_all(&path).unwrap();
        let mut out = std::io::BufWriter::new(
            std::fs::File::create(path.join(format!("{name}.ppm"))).unwrap(),
        );
        write!(out, "P6\n{width} {height}\n255\n").unwrap();
        let rgb: Vec<u8> = pixels.iter().flat_map(|px| [px.r, px.g, px.b]).collect();
        out.write_all(&rgb).unwrap();
        out.flush().unwrap();
    }
    assert!(high.saturating_sub(low) >= MIN_FRAME_CONTRAST,
        "{name} ({width}×{height}): blank or low-contrast frame, luminance p01={low} p99={high}");
}

#[test]
fn software_frame_check_rejects_blank_or_single_glitch_but_accepts_dark_content() {
    let shade = |value| Rgb8Pixel { r: value, g: value, b: value };
    let mut frame = vec![shade(16); 1000];
    assert_eq!(rendered_contrast(&frame), (16, 16));
    frame[0] = shade(255); // A single bright artifact must not count as UI.
    assert_eq!(rendered_contrast(&frame), (16, 16));
    frame[..100].fill(shade(56)); // No near-white pixels, but distinctly visible UI.
    let (low, high) = rendered_contrast(&frame);
    assert!(high - low >= MIN_FRAME_CONTRAST);
}

#[test]
fn native_views_render_and_route_actions() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Offscreen(window.clone(), Some(clock.clone())))).unwrap();
    let advance = |millis| {
        clock.set(clock.get() + Duration::from_millis(millis));
        slint::platform::update_timers_and_animations();
    };
    let ui = Launcher::new().unwrap();
    window.set_size(PhysicalSize::new(1120, 740));
    ui.set_launcher_version(env!("CARGO_PKG_VERSION").into());
    ui.set_linux_host(true);
    ui.set_platform_label("Linux · jogo Windows".into());
    ui.set_status_text("Pronto para instalar".into());
    ui.set_available_text("PublicBeta".into());
    ui.set_release_channel("Beta".into());
    ui.set_radar_size("142 MiB".into());
    ui.set_radar_cities("• Santa Luz: ajustes na orla.".into());
    ui.set_radar_missions("• Melhorias no fluxo das missões.".into());
    ui.set_location_text("Nenhuma instalação".into());
    ui.set_trust_text("Pacotes oficiais: o SHA-256 publicado pelo GitHub é obrigatório.".into());
    ui.set_release_notes("As notas de versão aparecem nesta área e podem ser roladas.".into());
    ui.set_social_message("Abra o jogo para sincronizar sua lista de amigos.".into());
    ui.set_action_text("Instalar".into());
    ui.set_action_enabled(true);
    let launched = Rc::new(Cell::new(0));
    let count = launched.clone();
    ui.on_primary(move || count.set(count.get() + 1));
    let check = launched.clone();
    ui.on_refresh(move || check.set(check.get() + 10));
    let installed = launched.clone();
    ui.on_play_installed(move || installed.set(installed.get() + 2));
    let report = ui.as_weak();
    ui.on_generate_report(move || {
        report
            .unwrap()
            .set_report_draft("Rascunho local de diagnóstico".into());
    });
    ui.show().unwrap();
    render(&window, 1120, 740, "01-inicio");
    let probes = Rc::new(Cell::new((0, 0)));
    let count = probes.clone();
    let weak = ui.as_weak();
    ui.on_run_pc_check(move |video| {
        let (read, render) = count.get();
        count.set(if video {
            (read, render + 1)
        } else {
            (read + 1, render)
        });
        let ui = weak.unwrap();
        ui.set_pc_check_summary("GPU/driver: Intel (i915). Disco: 4 GiB livres.".into());
    });
    open_home_extras(&ui, &window);
    activate_focused(&ui, "pc-open");
    assert!(ui.get_pc_check_open());
    assert_eq!(
        probes.get(),
        (1, 0),
        "opening only runs the read-only check"
    );
    render(&window, 1120, 740, "26-meu-pc-roda");
    click(&ui, 380.0, 650.0);
    assert_eq!(probes.get(), (1, 0), "the video test stays disabled until the PC check permits it");
    ui.set_pc_test_available(true); // Equivalent to the model painting a completed, supported check.
    click(&ui, 380.0, 650.0);
    assert_eq!(
        probes.get(),
        (1, 1),
        "video test requires an explicit click"
    );
    ui.set_pc_check_busy(true);
    click(&ui, 380.0, 650.0);
    assert_eq!(
        probes.get(),
        (1, 1),
        "no duplicate process while a probe is running"
    );
    click(&ui, 1020.0, 123.0);
    assert!(!ui.get_pc_check_open());
    ui.set_pc_check_busy(false);
    ui.set_page(2);
    slint::platform::update_timers_and_animations();
    render(&window, 1120, 740, "14-amigos-entrada");
    advance(35);
    advance(380);
    render(&window, 1120, 740, "15-amigos-estavel");
    ui.set_page(0);
    ui.set_splash_visible(true);
    slint::platform::update_timers_and_animations();
    advance(250);
    render(&window, 1120, 740, "00-abertura");
    click(&ui, 138.0, 709.0);
    assert_eq!(
        launched.get(),
        1,
        "the opening artwork must not intercept the primary action"
    );
    assert!(
        ui.get_splash_visible(),
        "the decorative opening does not own mouse input"
    );
    ui.set_splash_visible(false);
    ui.set_launcher_light(true);
    assert!(ui.get_launcher_light());
    ui.set_launcher_light(false);
    ui.set_sound_volume(75);
    ui.invoke_step_sound_volume();
    assert_eq!(ui.get_sound_volume(), 100);
    ui.invoke_step_sound_volume();
    assert_eq!(ui.get_sound_volume(), 0);
    launched.set(0);
    ui.set_reduce_motion(true);
    slint::platform::update_timers_and_animations();

    click(&ui, 138.0, 709.0);
    assert_eq!(launched.get(), 1);
    ui.set_action_enabled(false);
    click(&ui, 138.0, 709.0);
    assert_eq!(launched.get(), 1, "cannot activate disabled install action");
    ui.set_can_play_installed(true);
    ui.set_action_text("Atualizar".into());
    click(&ui, 304.0, 709.0);
    assert_eq!(
        launched.get(),
        3,
        "existing game can be played when update is blocked"
    );
    ui.set_can_play_installed(false);
    ui.set_action_text("Jogar".into());
    ui.set_action_enabled(true);
    ui.set_has_game(true);
    ui.set_status_text("Jogo instalado".into());
    ui.set_version_text("PublicBeta".into());
    ui.set_manage_installed(true);
    ui.set_location_text("/home/jogador/Jogos/CostaLivre2".into());
    ui.set_launcher_update_status("Nenhuma atualização nova do launcher.".into());
    render(&window, 1120, 740, "06-inicio-jogar");

    ui.set_city(0);
    // The Home city buttons are created only while Mais atalhos is expanded.
    open_home_extras(&ui, &window);
    let city_changes = Rc::new(RefCell::new(Vec::new()));
    let changes = city_changes.clone();
    let city_view = ui.as_weak();
    ui.on_city_changed(move || changes.borrow_mut().push(city_view.unwrap().get_city()));
    ui.set_pad_focus("play-city".into());
    slint::platform::update_timers_and_animations();
    ui.set_pad_focus("".into());
    let next_city = || {
        for key in [slint::platform::Key::Tab.into(), slint::SharedString::from(" ")] {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: key });
            slint::platform::update_timers_and_animations();
        }
    };
    next_city();
    assert_eq!(ui.get_city(), 1);
    render(&window, 1120, 740, "02-calado");
    next_city();
    assert_eq!(ui.get_city(), 2);
    assert_eq!(city_changes.borrow().as_slice(), [1, 2]);
    render(&window, 1120, 740, "03-antutu");
    for page in 1..=5 {
        // The top bar retains every page, including those reordered by pins.
        click(&ui, 245.0 + 118.0 * page as f32, 31.0);
        assert_eq!(ui.get_page(), page);
        render(&window, 1120, 740, &format!("04-aba-{page}"));
        if page == 3 {
            // A pad-selected action also becomes the real Slint keyboard focus.
            ui.set_pad_focus("update-refresh".into());
            slint::platform::update_timers_and_animations();
            render(&window, 1120, 740, "04-a-foco");
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
            ui.set_pad_focus("".into());
            assert_eq!(launched.get(), 13);
        }
    }
    assert_eq!(ui.get_report_draft(), "Rascunho local de diagnóstico");
    window.set_size(PhysicalSize::new(784, 630));
    click(&ui, 74.0, 31.0);
    assert_eq!(ui.get_page(), 0);
    render(&window, 784, 630, "05-inicio-compacto");
    let opened = launched.clone();
    ui.on_releases(move || opened.set(opened.get() + 100));
    ui.set_has_release_link(true);
    ui.set_release_diagnostic("Beta encontrada, mas nenhum pacote foi reconhecido.".into());
    activate_focused(&ui, "status");
    assert_eq!(
        launched.get(),
        113,
        "the home release button opens the release"
    );
    let guide_count = Rc::new(Cell::new(0));
    let guide = guide_count.clone();
    ui.on_runtime_docs(move || guide.set(guide.get() + 1));
    ui.set_runtime_help("Instalar Wine".into());
    activate_focused(&ui, "status");
    assert!(
        ui.get_runtime_guide_open(),
        "Wine guidance opens inside the home tab"
    );
    assert_eq!(
        guide_count.get(),
        0,
        "opening guidance must not open the browser"
    );
    assert_eq!(launched.get(), 113);
    render(&window, 784, 630, "08-wine-compacto");
    click(&ui, 139.0, 541.0);
    assert_eq!(
        guide_count.get(),
        1,
        "documentation opens only by explicit request"
    );
    click(&ui, 699.0, 95.0);
    assert!(!ui.get_runtime_guide_open());
    ui.set_runtime_proton(true);
    ui.set_runtime_help("Guia do Proton".into());
    activate_focused(&ui, "status");
    assert!(ui.get_runtime_guide_open());
    assert_eq!(guide_count.get(), 1);
    window.set_size(PhysicalSize::new(590, 520));
    render(&window, 590, 520, "09-proton-minimo");
    click(&ui, 145.0, 431.0);
    assert_eq!(guide_count.get(), 2);
    click(&ui, 138.0, 31.0);
    assert_eq!(ui.get_page(), 1);
    assert!(
        !ui.get_runtime_guide_open(),
        "changing tabs closes the guide"
    );
    click(&ui, 74.0, 31.0);
    window.set_size(PhysicalSize::new(784, 630));
    activate_focused(&ui, "status");
    assert!(ui.get_runtime_guide_open());
    let cancel_count = Rc::new(Cell::new(0));
    let cancel = cancel_count.clone();
    ui.on_cancel_transfer(move || cancel.set(cancel.get() + 1));
    ui.set_busy(true);
    ui.set_download_running(true);
    slint::platform::update_timers_and_animations();
    assert!(
        !ui.get_runtime_guide_open(),
        "transfers restore the home panel"
    );
    ui.set_can_cancel_transfer(true);
    activate_focused(&ui, "status");
    assert_eq!(cancel_count.get(), 1);
    ui.set_can_cancel_transfer(false);
    ui.set_committing_transfer(true);
    activate_focused(&ui, "status");
    assert_eq!(cancel_count.get(), 1, "commit cannot be cancelled");
    ui.set_committing_transfer(false);
    ui.set_progress(0.62);
    ui.set_transfer_stage(1);
    ui.set_action_enabled(false);
    ui.set_action_text("Baixando…".into());
    ui.set_status_text("Cancelando a transferência. O download parcial será mantido.".into());
    render(&window, 784, 630, "16-download-compacto");
    ui.set_action_enabled(true);
    ui.set_action_text("Jogar".into());
    ui.set_status_text("Jogo instalado".into());
    ui.set_transfer_stage(0);
    ui.set_download_running(false);
    ui.set_progress(0.0);
    ui.set_busy(false);
    assert_eq!(
        guide_count.get(),
        2,
        "downloads take priority over runtime help"
    );
    activate_focused(&ui, "status");
    assert!(ui.get_runtime_guide_open());
    ui.set_runtime_help("".into());
    slint::platform::update_timers_and_animations();
    assert!(
        !ui.get_runtime_guide_open(),
        "the guide closes when the runtime warning clears"
    );
    ui.set_recovery_message("Falha ao iniciar o jogo.".into());
    ui.set_can_rollback(true);
    activate_focused(&ui, "status");
    assert_eq!(
        ui.get_page(),
        3,
        "recovery opens Downloads, not a destructive action"
    );
    ui.set_status_text(
        "Uma mensagem de diagnóstico muito longa que precisa quebrar linhas. "
            .repeat(12)
            .into(),
    );
    for (width, height, scale) in [(930, 795, 1.5), (1180, 1040, 2.0)] {
        ui.window().dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        window.set_size(PhysicalSize::new(width, height));
        render(
            &window,
            width as usize,
            height as usize,
            &format!("07-update-{}dpi", (scale * 100.0) as u32),
        );
        // Scroll detached panels without activating an unrelated action.
        ui.set_pad_scroll_direction(1);
        ui.set_pad_scroll_sequence(ui.get_pad_scroll_sequence().wrapping_add(1));
        ui.set_pad_focus("update-rollback".into());
        slint::platform::update_timers_and_animations();
    }
    // Restore baseline size/scale before testing the alternate window layouts.
    ui.window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    window.set_size(PhysicalSize::new(1120, 740));
    click(&ui, 953.0, 31.0);
    assert_eq!(ui.get_page(), 6);
    render(&window, 1120, 740, "10-ferramentas");

    ui.set_nav_pin_1(3);
    ui.set_nav_pin_2(6);
    ui.set_nav_pin_3(2);
    let order = (0..7)
        .map(|index| ui.invoke_ordered_page(index))
        .collect::<Vec<_>>();
    assert_eq!(order, vec![3, 6, 2, 0, 1, 4, 5]);
    click(&ui, 363.0, 31.0);
    assert_eq!(
        ui.get_page(),
        6,
        "second pinned tab moves into the second top-bar slot"
    );

    ui.set_city(0);
    ui.set_cover_choice(2);
    ui.set_theme_accent(2);
    ui.set_theme_opacity(85);
    ui.set_theme_contrast(true);
    assert_eq!(ui.get_city(), 0, "changing cover does not change city");
    ui.set_page(0);
    render(&window, 1120, 740, "11-tema-contraste-capa");

    let modes = Rc::new(Cell::new(0));
    let callback = modes.clone();
    ui.on_mode_changed(move || callback.set(callback.get() + 1));
    open_home_extras(&ui, &window);
    activate_focused(&ui, "mode-mini");
    assert_eq!(ui.get_launcher_mode(), 1);
    assert_eq!(modes.get(), 1);
    window.set_size(PhysicalSize::new(420, 290));
    render(&window, 420, 290, "12-miniplayer");
    click(&ui, 345.0, 32.0);
    assert_eq!(ui.get_launcher_mode(), 0);
    assert_eq!(modes.get(), 2);

    window.set_size(PhysicalSize::new(1120, 740));
    ui.set_theme_contrast(false);
    ui.set_status_text("Jogo instalado.".into());
    ui.set_launcher_update_status("Nenhuma atualização nova do launcher.".into());
    ui.set_manage_installed(true);
    open_home_extras(&ui, &window);
    activate_focused(&ui, "mode-couch");
    assert_eq!(ui.get_launcher_mode(), 2);
    render(&window, 1120, 740, "13-modo-sofa");
    let before = launched.get();
    ui.set_pad_focus("play".into());
    slint::platform::update_timers_and_animations();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
    assert_eq!(
        launched.get(),
        before + 1,
        "couch Play supports real keyboard focus"
    );
    ui.set_pad_focus("mode-exit".into());
    slint::platform::update_timers_and_animations();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
    assert_eq!(ui.get_launcher_mode(), 0);
    assert_eq!(modes.get(), 4);

    ui.set_status_text("Arquivos do jogo prontos.".into());
    let open_folder = Rc::new(Cell::new(0));
    let uninstall = Rc::new(Cell::new(0));
    let check_folder = open_folder.clone();
    let check_remove = uninstall.clone();
    let guard = ui.as_weak();
    ui.on_manage_action(move |action| {
        let w = guard.unwrap();
        assert!(w.get_manage_open());
        if action == "open" {
            check_folder.set(check_folder.get() + 1);
        }
        if action == "uninstall" {
            assert!(w.get_manage_confirm());
            check_remove.set(check_remove.get() + 1);
        }
    });
    ui.set_manage_installed(true);
    ui.set_manage_allowed(true);
    ui.set_page(0);
    ui.set_manage_location("/home/jogador/CostaLivre2/versions/v0.4.0".into());
    ui.set_maintenance_status("Arquivos verificados.".into());
    ui.invoke_open_manage();
    render(&window, 1120, 740, "17-gerenciar");
    let before = launched.get();
    click(&ui, 98.0, 31.0);
    assert!(!ui.get_manage_open());
    assert_eq!(
        before,
        launched.get(),
        "dismissal cannot click through to the game"
    );
    ui.invoke_open_manage();
    click(&ui, 430.0, 434.0);
    assert_eq!(open_folder.get(), 1);
    click(&ui, 690.0, 485.0);
    assert!(ui.get_manage_confirm());
    assert_eq!(uninstall.get(), 0);
    click(&ui, 430.0, 453.0);
    assert!(!ui.get_manage_confirm());
    assert_eq!(uninstall.get(), 0);
    click(&ui, 690.0, 485.0);
    render(&window, 1120, 740, "18-confirmar-remocao");
    click(&ui, 690.0, 453.0);
    assert_eq!(
        uninstall.get(),
        1,
        "confirmation emits one uninstall request"
    );
    ui.set_manage_open(false);
    ui.invoke_set_mode(2);
    window.set_size(PhysicalSize::new(590, 520));
    render(&window, 590, 520, "19-sofa-minimo");
    let seq = ui.get_virtual_pad_sequence();
    click(&ui, 230.0, 495.0);
    assert_ne!(
        seq,
        ui.get_virtual_pad_sequence(),
        "onscreen controller button routes a command"
    );

    ui.invoke_set_mode(0);
    window.set_size(PhysicalSize::new(1120, 740));
    ui.set_pad_confirm_glyph("×".into());
    ui.set_pad_back_glyph("○".into());
    ui.set_install_verb("Instalar".into());
    ui.set_install_size("112,5 MiB".into());
    ui.set_install_tag("PublicBeta".into());
    ui.set_install_folder("/home/jogador/.local/share/costa-livre-2-launcher".into());
    ui.set_install_open(true);
    let requested = Rc::new(Cell::new(0));
    let confirmations = requested.clone();
    let open = ui.as_weak();
    ui.on_install_confirmed(move || {
        let w = open.unwrap();
        assert!(w.get_install_open());
        confirmations.set(confirmations.get() + 1);
        w.set_install_open(false);
    });
    assert_eq!(
        requested.get(),
        0,
        "showing the offer cannot start a download"
    );
    render(&window, 1120, 740, "20-oferta-instalar-carregando");
    click(&ui, 660.0, 520.0);
    assert_eq!(requested.get(), 0, "confirmation waits for storage info");
    ui.set_install_space_text(
        "Jogo instalado: ~0.27 GiB · Temporário: ~0.62 GiB\nLivre na unidade: 15.00 GiB".into(),
    );
    ui.set_install_can_confirm(true);
    render(&window, 1120, 740, "20-oferta-instalar");
    click(&ui, 660.0, 520.0);
    assert_eq!(requested.get(), 1);
    assert!(!ui.get_install_open());
    ui.set_toast_text("Pacote recebido. Conferindo integridade.".into());
    ui.set_status_text("Verificando o arquivo de instalação…".into());
    ui.set_action_enabled(false);
    ui.set_action_text("Verificando…".into());
    ui.set_busy(true);
    ui.set_can_cancel_transfer(true);
    ui.set_transfer_stage(2);
    ui.set_download_running(true);
    ui.set_progress(0.725);
    render(&window, 1120, 740, "21-etapas");
    ui.set_toast_text("".into());
    ui.set_busy(false);
    ui.set_can_cancel_transfer(false);
    ui.set_action_enabled(true);
    ui.set_status_text("Pronto para jogar.".into());
    ui.set_action_text("Jogar".into());
    ui.set_download_running(false);
    ui.set_transfer_stage(0);
    ui.invoke_set_mode(2);
    render(&window, 1120, 740, "22-sofa-playstation");

    exercise_santa_luz(&ui, &window, &launched, &requested);
    ui.hide().unwrap();
    exercise_recovery(&window);
    drop(ui);
    exercise_keyboard(&window);
}

fn exercise_keyboard(window: &MinimalSoftwareWindow) {
    use slint::platform::Key;
    let ui = Launcher::new().unwrap();
    ui.set_reduce_motion(true);
    ui.set_offline(true);
    ui.set_version_text("Não instalado".into());
    ui.set_status_text("Para instalar o jogo, desative o modo offline em Ferramentas.".into());
    ui.set_platform_label("Linux · jogo Windows".into());
    ui.set_action_text("Modo offline".into());
    ui.show().unwrap();
    let press = |text: slint::SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    };
    window.set_size(PhysicalSize::new(1060, 526));
    ui.window().request_redraw();
    render(window, 1060, 526, "55-desktop-125-logico");
    for page in 0..7 {
        press(Key::Tab.into());
        press(Key::Return.into());
        assert_eq!(
            ui.get_page(),
            page,
            "Tab/Enter can open each destination without the mouse"
        );
    }
    ui.window().request_redraw();
    render(window, 1060, 526, "56-teclado-ferramentas");
    ui.hide().unwrap();
}

// Fixed fixtures only: no launch, remote social requests, account or installation changes.
fn exercise_santa_luz(
    ui: &Launcher,
    window: &MinimalSoftwareWindow,
    launched: &Cell<i32>,
    requested: &Cell<i32>,
) {
    ui.invoke_set_mode(0);
    ui.set_nav_pin_1(-1);
    ui.set_nav_pin_2(-1);
    ui.set_nav_pin_3(-1);
    ui.set_theme_contrast(false);
    ui.set_theme_opacity(100);
    ui.set_theme_accent(0);
    ui.set_city(0);
    ui.set_cover_choice(0);
    ui.set_page(0);
    ui.set_pad_focus("".into());
    ui.set_progress(0.0);
    ui.set_recovery_message("".into());
    ui.set_release_diagnostic("".into());
    ui.set_can_rollback(false);
    ui.set_maintenance_location("Pasta atual: /home/jogador/Jogos/CostaLivre2".into());
    ui.set_location_text("/home/jogador/Jogos/CostaLivre2".into());
    ui.set_manage_location("/home/jogador/Jogos/CostaLivre2".into());
    ui.set_release_channel("Estável".into());
    ui.set_version_text("v0.4.0".into());
    ui.set_available_text("v0.4.0".into());
    ui.set_status_text("Jogo instalado. Tudo pronto para jogar.".into());
    ui.set_action_text("Jogar".into());
    ui.set_action_enabled(true);
    ui.set_has_release_link(true);
    ui.set_has_game(true);
    ui.set_launcher_auto_available(true);
    ui.set_launcher_can_check(true);
    ui.set_maintenance_linux(true);
    ui.set_linux_host(true);
    ui.set_platform_label("Linux · jogo Windows".into());
    ui.set_launch_diagnostic("".into());
    ui.set_maintenance_runtime("Proton via umu-launcher".into());
    ui.set_controller_hint("".into());
    ui.set_social_sync_enabled(true);
    ui.set_offline_toggle_available(true);

    let at_size = |width: u32, height: u32, name: &str| {
        window.set_size(PhysicalSize::new(width, height));
        ui.window().request_redraw();
        slint::platform::update_timers_and_animations();
        render(window, width as usize, height as usize, name);
    };
    let space = |key: &str| {
        ui.set_pad_focus(key.into());
        slint::platform::update_timers_and_animations();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
        ui.set_pad_focus("".into());
        slint::platform::update_timers_and_animations();
    };
    at_size(1120, 670, "27-santa-luz-padrao");
    at_size(1366, 768, "27-santa-luz-1366");
    at_size(590, 520, "28-santa-luz-minimo");
    let before = launched.get();
    click(ui, 91.0, 492.0);
    assert_eq!(launched.get(), before + 1, "desktop dock launches at minimum size");
    open_home_extras(ui, window);
    activate_focused(ui, "home-news");
    assert_eq!(ui.get_page(), 1, "home news opens real release notes");
    assert!(!ui.get_home_extras_open(), "leaving Home collapses the optional shortcuts");
    ui.set_page(0);
    open_home_extras(ui, window);
    activate_focused(ui, "home-room");
    assert_eq!(ui.get_page(), 2, "home room opens the existing invitation flow");
    ui.set_page(0);
    open_home_extras(ui, window);
    activate_focused(ui, "home-friends");
    assert_eq!(ui.get_page(), 2, "home friends opens the existing social screen");
    ui.set_page(0);
    assert!(!ui.get_home_extras_open());
    open_home_extras(ui, window);
    activate_focused(ui, "home-more");
    assert!(!ui.get_home_extras_open(), "the same keyboard shortcut can collapse the drawer");

    ui.set_theme_contrast(true);
    at_size(1366, 768, "28-santa-luz-contraste");
    ui.set_theme_contrast(false);
    ui.set_offline(true);
    ui.set_has_release_link(false);
    ui.set_available_text("Não verificado".into());
    ui.set_status_text("Modo offline. A versão instalada continua disponível.".into());
    at_size(590, 520, "29-offline");
    let n = launched.get();
    activate_focused(ui, "status");
    assert_eq!(
        launched.get(),
        n,
        "offline status cannot request network refresh"
    );
    assert!(
        ui.get_offline(),
        "a shortcut alone never changes the saved preference"
    );
    assert_eq!(ui.get_page(), 6, "configure offline mode inside tools");
    ui.set_page(0);
    ui.set_offline(false);
    ui.set_has_release_link(true);
    ui.set_launcher_update_available(true);
    ui.set_version_text("v0.4.0".into());
    ui.set_available_text("v0.4.1-beta".into());
    ui.set_release_channel("Beta".into());
    ui.set_status_text(
        "Há uma nova versão do jogo. Você pode continuar jogando a instalada.".into(),
    );
    ui.set_action_text("Atualizar".into());
    ui.set_can_play_installed(true);
    at_size(590, 520, "30-duas-atualizacoes");
    ui.set_settings_group(4);
    space("launcher-notice");
    assert_eq!(ui.get_page(), 4);
    assert_eq!(
        ui.get_settings_group(),
        0,
        "the launcher alert must reveal the correct controls"
    );
    ui.set_launcher_update_available(false);
    ui.set_quality_recommendation("Perfil do jogo: as escolhas locais serão mantidas.".into());
    ui.set_sound_volume(75);
    ui.set_invite_notifications(false);
    let preview_count = Rc::new(Cell::new(0));
    let preview = preview_count.clone();
    ui.on_test_invite(move || preview.set(preview.get() + 1));
    let saved = Rc::new(Cell::new(0));
    let prefs = saved.clone();
    ui.on_preferences_changed(move || prefs.set(prefs.get() + 1));
    for group in 0..6 {
        window.set_size(PhysicalSize::new(1366, 768));
        slint::platform::update_timers_and_animations();
        click(ui, 163.0 + 208.0 * group as f32, 225.0);
        assert_eq!(
            ui.get_settings_group(),
            group,
            "every section is reachable by mouse"
        );
        at_size(1366, 768, &format!("31-opcoes-{group}"));
        at_size(590, 520, &format!("32-opcoes-min-{group}"));
        match group {
            0 => {
                space("settings-beta");
                assert!(ui.get_beta());
                assert_eq!(saved.get(), 1);
                ui.set_busy(true);
                space("settings-beta");
                assert!(ui.get_beta(), "busy version options cannot be changed");
                ui.set_busy(false);
            }
            1 => {
                space("quality-compare");
                assert!(ui.get_quality_compare());
                at_size(590, 520, "33-comparacao-sem-capturas");
                ui.set_quality_compare(false);
            }
            2 => {
                space("settings-contrast");
                assert!(ui.get_theme_contrast());
                ui.set_theme_contrast(false);
            }
            3 => {
                space("settings-volume");
                assert_eq!(ui.get_sound_volume(), 100);
            }
            4 => {
                space("settings-invites");
                assert!(ui.get_invite_notifications());
                space("settings-invite-test");
                assert_eq!(preview_count.get(), 1);
            }
            5 => {
                space("pin-6");
                assert_eq!(ui.get_nav_pin_1(), 6);
                space("pin-6");
                assert_eq!(ui.get_nav_pin_1(), -1);
            }
            _ => unreachable!(),
        }
    }
    ui.set_page(2);
    ui.set_friends_rows(slint::ModelRc::new(slint::VecModel::from(vec![
        FriendRow {
            label: "Lia".into(),
            detail: "Em partida".into(),
            online: true, target: "first".into(),
        },
        FriendRow {
            label: "Rui".into(),
            detail: "Offline".into(),
            online: false, target: "second".into(),
        },
    ])));
    ui.set_social_message("Dados locais de teste".into());
    ui.set_pending_room_text("Convite de teste para uma sessão local".into());
    ui.set_has_pending_room(true);
    ui.set_pending_room_ready(true);
    ui.set_room_link_input("sala-local-de-teste".into());
    let invites = Rc::new(RefCell::new(Vec::new()));
    let staged = invites.clone();
    ui.on_stage_room_link(move |text| staged.borrow_mut().push(text.to_string()));
    let joined = invites.clone();
    ui.on_enter_room_link(move || joined.borrow_mut().push("entrar".into()));
    let clear = invites.clone();
    ui.on_discard_room_link(move || clear.borrow_mut().push("limpar".into()));
    at_size(1366, 768, "34-amigos-convite");
    at_size(590, 520, "35-amigos-minimo");
    space("friends-stage");
    assert_eq!(&*invites.borrow(), &["sala-local-de-teste"]);
    ui.set_room_link_input("".into());
    space("friends-enter-room");
    space("friends-discard-room");
    assert_eq!(
        &*invites.borrow(),
        &["sala-local-de-teste", "entrar", "limpar"]
    );

    // Test both live-only controls and a refresh without sending to any real account.
    let ids = Rc::new(RefCell::new(Vec::new()));
    let picks = ids.clone();
    ui.on_choose_recipient(move |id| picks.borrow_mut().push(id.to_string()));
    let submissions = Rc::new(RefCell::new(Vec::new()));
    let jobs = submissions.clone();
    ui.on_social_submit(move |op, target| {
        jobs.borrow_mut().push((op.to_string(), target.to_string()));
    });
    ui.set_has_pending_room(false);
    ui.set_pending_room_text("".into());
    ui.set_social_profile("Conta Unity •teste".into());
    ui.set_presence_current(0);
    ui.set_recipient(SocialCard {
        id: "first".into(), label: "Lia".into(), detail: "1/2 · Em partida".into(), withdraw: false,
    });
    ui.set_more_recipients(true);
    at_size(1366, 768, "34b-amigos-escolher");
    space("friends-pick-1");
    assert_eq!(&*ids.borrow(), &["second"]);
    assert!(submissions.borrow().is_empty(), "selecting a friend cannot send an invitation");
    ui.set_recipient(SocialCard {
        id: "second".into(), label: "Rui".into(), detail: "2/2 · Offline".into(), withdraw: true,
    });
    ui.set_offer(SocialCard {
        id: "test-invite".into(), label: "Amigo de teste".into(), detail: "Orla".into(), withdraw: false,
    });
    ui.set_offer_joinable(true);
    at_size(1366, 768, "34c-amigos-receber");
    at_size(590, 520, "35b-amigos-receber-minimo");
    space("friends-offer-view");
    at_size(590, 520, "35c-amigos-oferta");
    assert!(submissions.borrow().is_empty(), "revealing an offer cannot accept an invitation");
    space("friends-offer-accept");
    space("friends-recipient-cancel");
    assert_eq!(&*submissions.borrow(), &[
        ("accept".to_owned(), "test-invite".to_owned()),
        ("cancel".to_owned(), "second".to_owned()),
    ]);
    ui.set_presence_current(-1);
    ui.set_more_recipients(false);
    ui.set_offer_joinable(false);
    ui.set_offer(SocialCard::default());
    ui.set_recipient(SocialCard::default());

    ui.set_launch_diagnostic(
        "O processo terminou antes de abrir uma janela. Confira o log desta tentativa.".into(),
    );
    ui.set_launch_log_available(true);
    ui.set_launch_alternative("Wine".into());
    ui.set_maintenance_history("Verificação de arquivos: teste local.".into());
    ui.set_page(6);
    let ops = Rc::new(RefCell::new(Vec::new()));
    let commands = ops.clone();
    ui.on_maintenance_action(move |op, _, _| commands.borrow_mut().push(op.to_string()));
    at_size(1366, 768, "36-ferramentas-linux");
    at_size(590, 520, "37-ferramentas-minimo");
    for key in [
        "launch-log",
        "launch-retry",
        "tools-verify",
        "tools-wine",
        "tools-proton",
        "tools-backup",
    ] {
        space(key);
    }
    assert_eq!(
        &*ops.borrow(),
        &[
            "play-log",
            "retry-runtime",
            "verify",
            "wine",
            "proton",
            "backup"
        ]
    );
    ui.set_pad_focus("launch-log".into());
    slint::platform::update_timers_and_animations();
    ui.set_launch_log_available(false);
    ui.set_launch_diagnostic(
        "O processo encerrou logo depois de iniciar, sem retornar erro. Se a janela não apareceu, rode Verificar prontidão e tente o Perfil Leve.".into(),
    );
    at_size(590, 520, "37b-abertura-sem-log");
    let before = ops.borrow().len();
    space("launch-log");
    assert_eq!(ops.borrow().len(), before);
    ui.set_maintenance_busy(true);
    ui.set_maintenance_cancel(true);
    at_size(590, 520, "38-manutencao-cancelavel");
    space("tools-cancel");
    assert_eq!(ops.borrow().last().unwrap(), "cancel");
    ui.set_maintenance_busy(false);
    ui.set_maintenance_cancel(false);

    ui.set_page(5);
    at_size(590, 520, "39-relato-minimo");
    let reports = Rc::new(Cell::new(0));
    let requests = reports.clone();
    ui.on_save_report(move || requests.set(requests.get() + 1));
    let external = reports.clone();
    ui.on_open_issues(move || external.set(external.get() + 10));
    space("report-save");
    assert_eq!(reports.get(), 1, "local save cannot open a browser");
    space("report-open");
    assert_eq!(reports.get(), 11);
    at_size(590, 520, "39-relato-foco");
    ui.set_page(0);
    ui.set_launch_diagnostic("".into());
    ui.set_maintenance_linux(false);
    ui.set_linux_host(false);
    ui.set_platform_label("Windows".into());
    ui.set_action_text("Jogar".into());
    ui.set_release_channel("Estável".into());
    ui.set_available_text("v0.4.0".into());
    ui.set_can_play_installed(false);
    ui.set_status_text("Jogo instalado. Tudo pronto para jogar.".into());
    ui.set_controller_hint("LB/RB  Abas · ↑↓  Ações · A  Jogar".into());
    ui.set_pad_focus("play".into());
    at_size(1366, 768, "40-controle-foco");
    ui.invoke_set_mode(2);
    ui.set_status_text("Pronto para jogar.".into());
    ui.set_pad_confirm_glyph("A".into());
    ui.set_pad_back_glyph("B".into());
    at_size(1366, 768, "41-sofa-controle");
    ui.invoke_set_mode(1);
    ui.set_action_text("Atualizar".into());
    ui.set_can_play_installed(true);
    ui.set_available_text("v0.4.1".into());
    ui.set_status_text("Há uma nova versão do jogo.".into());
    ui.set_install_verb("Atualizar".into());
    ui.set_install_tag("v0.4.1".into());
    at_size(420, 290, "42-mini-alternativo");
    ui.set_install_open(true);
    ui.set_install_folder(
        "D:\\Jogos\\Costa Livre 2\\pasta-com-nome-muito-longo-para-verificar-a-rolagem-do-conteudo"
            .into(),
    );
    ui.set_install_space_text(
        "Instalação: 0,27 GiB · Temporário: 0,62 GiB\nLivre: 0,04 GiB".into(),
    );
    ui.set_install_space_warning(
        "Sem espaço nem para baixar. Libere espaço ou escolha outra pasta.".into(),
    );
    ui.set_install_can_confirm(false);
    at_size(420, 290, "43-mini-disco");
    ui.set_install_verb("Instalar".into());
    ui.set_first_install(true);
    ui.set_install_space_warning("Sem espaço. Escolha uma pasta em outra unidade.".into());
    at_size(420, 290, "43b-mini-pasta");
    let picks = Rc::new(RefCell::new(Vec::new()));
    let capture = picks.clone();
    ui.on_pick_folder(move |parent| capture.borrow_mut().push(parent.to_string()));
    ui.set_parent_input("/mnt/jogos".into());
    click(ui, 312.0, 82.0);
    assert_eq!(picks.borrow().as_slice(), &["/mnt/jogos"]);
    ui.set_parent_input("".into());
    ui.set_first_install(false);
    click(ui, 312.0, 250.0);
    assert_eq!(
        requested.get(),
        1,
        "insufficient space never starts the transfer"
    );
    ui.set_install_open(false);
    ui.invoke_set_mode(0);
    ui.set_pad_focus("".into());
    ui.set_controller_hint("".into());
    ui.set_install_space_warning("".into());
    ui.set_install_space_text("Instalação: 0,27 GiB · Temporário: 0,62 GiB\nLivre: 15 GiB".into());
    ui.set_install_can_confirm(true);
    ui.set_install_open(true);
    ui.set_install_shortcut(true);
    at_size(1366, 768, "44-instalar-windows");
    click(ui, 688.0, 471.0);
    assert!(
        !ui.get_install_shortcut(),
        "shortcut is independent of accepting the offer"
    );
    let seq = ui.get_virtual_pad_sequence();
    let key: slint::SharedString = slint::platform::Key::Tab.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key });
    slint::platform::update_timers_and_animations();
    assert_ne!(
        ui.get_virtual_pad_sequence(),
        seq,
        "the dialog accepts Tab without a gamepad"
    );
    assert_eq!(ui.get_virtual_pad_action(), 2);
    ui.set_install_open(false);
    ui.set_status_text("Baixando a versão selecionada…".into());
    ui.set_action_text("Baixando…".into());
    ui.set_action_enabled(false);
    ui.set_busy(true);
    ui.set_download_running(true);
    ui.set_can_cancel_transfer(true);
    ui.set_progress(0.52);
    ui.set_transfer_stage(1);
    at_size(1366, 768, "45-download");
    ui.set_page(3);
    at_size(1366, 768, "46-central");
    ui.set_device_download_busy(true);
    ui.set_device_download_status("Buscando o pacote oficial de Android…".into());
    at_size(590, 520, "46a-download-outro-aparelho");
    ui.set_device_download_busy(false);
    ui.set_device_download_status("Android: consulta indisponível. Use Ver versões oficiais.".into());
    ui.set_pad_focus("device-catalog".into());
    at_size(1024, 600, "46a-catalogo-outro-aparelho");
    ui.set_pad_focus("".into());
    ui.set_device_download_status("".into());
    ui.set_importing(true);
    ui.set_status_text("Verificando pacote de transferência…".into());
    ui.set_progress(0.0);
    assert_eq!(ui.get_phase_title(), "Lendo pacote local");
    at_size(590, 520, "46b-importacao");
    ui.set_importing(false);
    ui.set_inspecting(true);
    assert_eq!(ui.get_phase_title(), "Verificando arquivos");
    ui.set_inspecting(false);
    ui.set_download_running(false);
    ui.set_busy(false);
    ui.set_transfer_stage(0);
    ui.set_can_cancel_transfer(false);
    ui.set_refresh_wait("Aguarde 54 s".into());
    ui.set_recovery_message("Verificando o processo do jogo.".into());
    ui.set_rollback_explanation("Há uma versão anterior. Para restaurar, feche o jogo e aguarde o fim da operação atual.".into());
    ui.set_can_rollback(false);
    ui.set_status_text("Limite de consultas atingido.".into());
    at_size(590, 520, "46c-aguarde");
    ui.set_refresh_wait("".into());
    ui.set_recovery_message("".into());
    ui.set_rollback_explanation("".into());
    ui.set_page(0);
    ui.set_action_enabled(true);
    ui.set_action_text("Atualizar".into());
    ui.set_status_text(
        "Atualização interrompida. Você ainda pode jogar a versão instalada.".into(),
    );
    ui.set_toast_warning(true);
    ui.set_toast_text("O pacote não pôde ser verificado. Nenhuma alteração foi aplicada.".into());
    at_size(590, 520, "47-erro");
}

fn exercise_recovery(window: &MinimalSoftwareWindow) {
    let recovery = LibraryRecovery::new().unwrap();
    recovery.set_detail(
        "D:\\Biblioteca\\CostaLivre2   ·   A unidade de teste não está conectada.".into(),
    );
    let attempts = Rc::new(Cell::new(0));
    let retry = attempts.clone();
    recovery.on_retry(move || retry.set(retry.get() + 1));
    let close = attempts.clone();
    recovery.on_close_recovery(move || close.set(close.get() + 10));
    recovery.show().unwrap();
    window.set_size(PhysicalSize::new(538, 332));
    recovery.window().request_redraw();
    slint::platform::update_timers_and_animations();
    render(window, 538, 332, "48-recuperacao");
    for x in [405.0, 121.0] {
        let position = LogicalPosition::new(x, 289.0);
        let button = PointerEventButton::Left;
        recovery
            .window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        recovery
            .window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        slint::platform::update_timers_and_animations();
    }
    assert_eq!(attempts.get(), 11, "both recovery actions stay connected");
    recovery.hide().unwrap();
}

#[test]
fn studio_pages_render_with_configurable_metrics() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone(), None))).unwrap();
    let ui = Studio::new().unwrap();
    window.set_size(PhysicalSize::new(900, 600));
    ui.set_metrics([true; 9].into());
    ui.set_tiles([Tile {
        label: "Atividade".into(), value: "3 sessões".into(), visible: true,
        left: 12, top: 12, wide: 315, tall: 134,
    }].into());
    ui.set_provider("Linux  /  Requer MangoHud recente instalado para Vulkan, incluindo DXVK e VKD3D. CPU, GPU e memória são do sistema.".into());
    ui.set_report("Retrospectiva".into());
    ui.set_simulation("0–100 km/h   7,25 s".into());
    ui.show().unwrap();
    for page in 0..8 {
        ui.set_page(page);
        slint::platform::update_timers_and_animations();
        render(&window, 900, 600, &format!("studio-{page}"));
    }
    ui.hide().unwrap();
}

#[test]
fn invalid_invite_dialog_renders_without_an_active_library() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone(), None))).unwrap();
    let dialog = InviteError::new().unwrap();
    dialog.set_detail("O convite expirou. Peça um link novo.".into());
    let dismissed = Rc::new(Cell::new(false));
    let observed = dismissed.clone();
    dialog.on_dismiss(move || observed.set(true));
    dialog.show().unwrap();
    window.set_size(PhysicalSize::new(440, 175));
    slint::platform::update_timers_and_animations();
    render(&window, 440, 175, "convite-invalido");
    dialog.invoke_dismiss();
    assert!(dismissed.get());
    dialog.hide().unwrap();
}

#[test]
fn redesigned_home_has_a_persistent_dark_launch_dock() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone(), None))).unwrap();
    let ui = Launcher::new().unwrap();
    ui.set_reduce_motion(true);
    ui.set_has_game(true);
    ui.set_version_text("v0.5.6".into());
    ui.set_status_text("Jogo instalado.".into());
    ui.set_action_enabled(true);
    ui.set_action_text("Jogar".into());
    let calls = Rc::new(Cell::new(0_u32));
    let hits = calls.clone();
    ui.on_primary(move || hits.set(hits.get() + 1));
    ui.show().unwrap();
    for (width, height, name) in [(1120, 670, "launcher-escuro"), (590, 520, "launcher-compacto")] {
        window.set_size(PhysicalSize::new(width, height));
        ui.window().request_redraw();
        render(&window, width as usize, height as usize, name);
        ui.window().request_redraw();
        let mut pixels = vec![Rgb8Pixel::default(); width as usize * height as usize];
        assert!(window.draw_if_needed(|renderer| { renderer.render(&mut pixels, width as usize); }));
        let light_pixels = pixels.iter().filter(|p| p.r > 128 || p.g > 128 || p.b > 128).count();
        assert!(light_pixels < pixels.len() / 15, "desktop is dark and contains no bright image or panel");
        let before = calls.get();
        click(&ui, 90.0, height as f32 - 27.0);
        assert_eq!(calls.get(), before + 1, "launch dock receives the pointer at {width}×{height}");
        assert_eq!(ui.get_launcher_mode(), 0, "the old Miniplayer toolbar cannot intercept the dock");
    }
    let original = calls.get();
    open_home_extras(&ui, &window);
    activate_focused(&ui, "pc-open");
    assert!(ui.get_pc_check_open());
    // Offscreen has no event loop: mount each conditional view before
    // attempting to transfer keyboard focus into its focus scope.
    ui.window().request_redraw();
    render(&window, 590, 520, "launcher-compacto-pc");
    activate_focused(&ui, "pc-back");
    assert!(!ui.get_pc_check_open());
    ui.window().request_redraw();
    render(&window, 590, 520, "launcher-compacto-volta");
    open_home_extras(&ui, &window);
    activate_focused(&ui, "manage");
    assert!(ui.get_manage_open());
    ui.window().request_redraw();
    render(&window, 590, 520, "launcher-compacto-gerencia");
    open_home_extras(&ui, &window);
    activate_focused(&ui, "home-news");
    assert_eq!(ui.get_page(), 0, "the modal still blocks background shortcuts");
    let escape = slint::platform::Key::Escape.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: escape });
    assert!(!ui.get_manage_open(), "Escape closes the mounted modal");
    ui.window().request_redraw();
    render(&window, 590, 520, "launcher-compacto-gerencia-volta");
    open_home_extras(&ui, &window);
    activate_focused(&ui, "home-news");
    assert_eq!(ui.get_page(), 1);
    ui.set_page(0);
    ui.window().request_redraw();
    render(&window, 590, 520, "launcher-compacto-noticias-volta");
    open_home_extras(&ui, &window);
    activate_focused(&ui, "home-room");
    assert_eq!(ui.get_page(), 2);
    assert_eq!(calls.get(), original, "home shortcuts never launch the game");
    ui.hide().unwrap();
}

#[test]
fn startup_modal_captures_escape_and_navigation_after_button_focus() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone(), None))).unwrap();
    let ui = Launcher::new().unwrap();
    window.set_size(PhysicalSize::new(590, 520));
    ui.set_reduce_motion(true);
    ui.set_startup_game_update("v1.2.3".into());
    ui.set_startup_game_action_enabled(true);
    ui.set_startup_launcher_update("2.3.4".into());
    ui.set_startup_launcher_action_enabled(true);
    let events = Rc::new(RefCell::new(Vec::<String>::new()));
    let choices = events.clone();
    ui.on_startup_update_action(move |choice| choices.borrow_mut().push(choice.to_string()));
    ui.show().unwrap();
    ui.window().request_redraw();
    render(&window, 590, 520, "startup-keyboard");
    ui.set_pad_focus("startup-later".into());
    let key = |text: slint::SharedString| {
        slint::platform::update_timers_and_animations();
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text });
    };
    key(slint::platform::Key::Escape.into());
    assert_eq!(events.borrow().as_slice(), ["later"]);
    let before = ui.get_virtual_pad_sequence();
    key(slint::platform::Key::DownArrow.into());
    assert_eq!(ui.get_virtual_pad_sequence(), before + 1);
    assert_eq!(ui.get_virtual_pad_action(), 2);
    // The Rust controller routes the requested movement to the button.
    ui.set_pad_focus("startup-game".into());
    key(" ".into());
    assert_eq!(events.borrow().as_slice(), ["later", "game"]);
    ui.hide().unwrap();
}

#[test]
fn launcher_release_action_label_describes_what_pressing_it_does() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window, None))).unwrap();
    let ui = Launcher::new().unwrap();
    assert_eq!(ui.get_launcher_update_action_label(), "Buscar atualização do launcher");
    ui.set_launcher_update_available(true);
    assert_eq!(ui.get_launcher_update_action_label(), "Ver release do launcher");
    ui.set_launcher_auto_available(true);
    assert_eq!(ui.get_launcher_update_action_label(), "Ver release do launcher");
    ui.set_launcher_offer_in_app(true);
    assert_eq!(ui.get_launcher_update_action_label(), "Baixar atualização do launcher");
    ui.set_launcher_update_ready(true);
    assert_eq!(ui.get_launcher_update_action_label(), "Reiniciar e atualizar");
}
