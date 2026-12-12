#![cfg(feature = "desktop")]

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize, Rgb8Pixel};
use std::{cell::Cell, rc::Rc};

slint::include_modules!();

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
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

fn render(window: &MinimalSoftwareWindow, width: usize, height: usize, name: &str) {
    let mut pixels = vec![Rgb8Pixel::default(); width * height];
    assert!(window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width);
    }));
    assert!(pixels.iter().any(|px| px.r > 190 && px.g > 180));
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
}

#[test]
fn native_views_render_and_route_actions() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
    let ui = Launcher::new().unwrap();
    window.set_size(PhysicalSize::new(1120, 740));
    ui.set_platform_label("Linux".into());
    ui.set_status_text("Pronto para instalar".into());
    ui.set_available_text("Versão de demonstração".into());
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
        count.set(if video { (read, render + 1) } else { (read + 1, render) });
        let ui = weak.unwrap();
        ui.set_pc_check_summary("GPU/driver: Intel (i915). Disco: 4 GiB livres.".into());
    });
    click(&ui, 935.0, 389.0);
    assert!(ui.get_pc_check_open());
    assert_eq!(probes.get(), (1, 0), "opening only runs the read-only check");
    render(&window, 1120, 740, "26-meu-pc-roda");
    click(&ui, 380.0, 650.0);
    assert_eq!(probes.get(), (1, 1), "video test requires an explicit click");
    ui.set_pc_check_busy(true);
    click(&ui, 380.0, 650.0);
    assert_eq!(probes.get(), (1, 1), "no duplicate process while a probe is running");
    click(&ui, 1020.0, 103.0);
    assert!(!ui.get_pc_check_open());
    ui.set_pc_check_busy(false);
    ui.set_page(2);
    slint::platform::update_timers_and_animations();
    render(&window, 1120, 740, "14-amigos-entrada");
    std::thread::sleep(std::time::Duration::from_millis(35));
    slint::platform::update_timers_and_animations();
    std::thread::sleep(std::time::Duration::from_millis(380));
    slint::platform::update_timers_and_animations();
    render(&window, 1120, 740, "15-amigos-estavel");
    ui.set_page(0);
    ui.set_splash_visible(true);
    slint::platform::update_timers_and_animations();
    std::thread::sleep(std::time::Duration::from_millis(250));
    slint::platform::update_timers_and_animations();
    render(&window, 1120, 740, "00-abertura");
    click(&ui, 120.0, 290.0);
    assert_eq!(launched.get(), 1, "the opening artwork must not intercept the primary action");
    assert!(ui.get_splash_visible(), "the decorative opening does not own mouse input");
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

    click(&ui, 120.0, 290.0);
    assert_eq!(launched.get(), 1);
    ui.set_action_enabled(false);
    click(&ui, 120.0, 290.0);
    assert_eq!(launched.get(), 1, "cannot activate disabled install action");
    ui.set_can_play_installed(true);
    ui.set_action_text("Atualizar".into());
    click(&ui, 310.0, 290.0);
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
    ui.set_version_text("Versão instalada".into());
    render(&window, 1120, 740, "06-inicio-jogar");

    click(&ui, 172.0, 663.0);
    assert_eq!(ui.get_city(), 1);
    render(&window, 1120, 740, "02-calado");
    click(&ui, 257.0, 663.0);
    assert_eq!(ui.get_city(), 2);
    render(&window, 1120, 740, "03-antutu");
    for page in 1..=5 {
        // The top bar retains every page, including those reordered by pins.
        click(&ui, 99.0 + 118.0 * page as f32, 31.0);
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
    click(&ui, 685.0, 255.0);
    assert_eq!(
        launched.get(),
        113,
        "the home release button opens the release"
    );
    let guide_count = Rc::new(Cell::new(0));
    let guide = guide_count.clone();
    ui.on_runtime_docs(move || guide.set(guide.get() + 1));
    ui.set_runtime_help("Instalar Wine".into());
    click(&ui, 685.0, 255.0);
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
    click(&ui, 660.0, 443.0);
    assert_eq!(
        guide_count.get(),
        1,
        "documentation opens only by explicit request"
    );
    click(&ui, 315.0, 443.0);
    assert!(!ui.get_runtime_guide_open());
    ui.set_runtime_proton(true);
    ui.set_runtime_help("Guia do Proton".into());
    click(&ui, 685.0, 255.0);
    assert!(ui.get_runtime_guide_open());
    assert_eq!(guide_count.get(), 1);
    window.set_size(PhysicalSize::new(590, 520));
    render(&window, 590, 520, "09-proton-minimo");
    click(&ui, 460.0, 329.0);
    assert_eq!(guide_count.get(), 2);
    click(&ui, 138.0, 31.0);
    assert_eq!(ui.get_page(), 1);
    assert!(
        !ui.get_runtime_guide_open(),
        "changing tabs closes the guide"
    );
    click(&ui, 74.0, 31.0);
    window.set_size(PhysicalSize::new(784, 630));
    click(&ui, 685.0, 255.0);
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
    click(&ui, 685.0, 255.0);
    assert_eq!(cancel_count.get(), 1);
    ui.set_can_cancel_transfer(false);
    ui.set_committing_transfer(true);
    click(&ui, 685.0, 255.0);
    assert_eq!(cancel_count.get(), 1, "commit cannot be cancelled");
    ui.set_committing_transfer(false);
    ui.set_progress(0.62);
    render(&window, 784, 630, "16-download-real");
    ui.set_download_running(false);
    ui.set_progress(0.0);
    ui.set_busy(false);
    assert_eq!(
        guide_count.get(),
        2,
        "downloads take priority over runtime help"
    );
    click(&ui, 685.0, 255.0);
    assert!(ui.get_runtime_guide_open());
    ui.set_runtime_help("".into());
    slint::platform::update_timers_and_animations();
    assert!(
        !ui.get_runtime_guide_open(),
        "the guide closes when the runtime warning clears"
    );
    ui.set_recovery_message("Falha ao iniciar o jogo.".into());
    ui.set_can_rollback(true);
    click(&ui, 685.0, 255.0);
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
    click(&ui, 807.0, 31.0);
    assert_eq!(ui.get_page(), 6);
    render(&window, 1120, 740, "10-ferramentas");

    ui.set_nav_pin_1(3);
    ui.set_nav_pin_2(6);
    ui.set_nav_pin_3(2);
    let order = (0..7)
        .map(|index| ui.invoke_ordered_page(index))
        .collect::<Vec<_>>();
    assert_eq!(order, vec![3, 6, 2, 0, 1, 4, 5]);
    click(&ui, 217.0, 31.0);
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
    click(&ui, 95.0, 719.0);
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
    click(&ui, 215.0, 719.0);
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
        if action == "open" { check_folder.set(check_folder.get() + 1); }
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
    assert_eq!(before, launched.get(), "dismissal cannot click through to the game");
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
    assert_eq!(uninstall.get(), 1, "confirmation emits one uninstall request");
    ui.set_manage_open(false);
    ui.invoke_set_mode(2);
    window.set_size(PhysicalSize::new(590, 520));
    render(&window, 590, 520, "19-sofa-minimo");
    let seq = ui.get_virtual_pad_sequence();
    click(&ui, 230.0, 495.0);
    assert_ne!(seq, ui.get_virtual_pad_sequence(), "onscreen controller button routes a command");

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
    assert_eq!(requested.get(), 0, "showing the offer cannot start a download");
    render(&window, 1120, 740, "20-oferta-instalar-carregando");
    click(&ui, 660.0, 520.0);
    assert_eq!(requested.get(), 0, "confirmation waits for storage info");
    ui.set_install_space_text("Jogo instalado: ~0.27 GiB · Temporário: ~0.62 GiB\nLivre na unidade: 15.00 GiB".into());
    ui.set_install_can_confirm(true);
    render(&window, 1120, 740, "20-oferta-instalar");
    click(&ui, 660.0, 520.0);
    assert_eq!(requested.get(), 1);
    assert!(!ui.get_install_open());
    ui.set_toast_text("Instalação concluída. Pronto para jogar.".into());
    ui.set_transfer_stage(2);
    ui.set_download_running(true);
    ui.set_progress(0.725);
    render(&window, 1120, 740, "21-etapas");
    ui.set_toast_text("".into());
    ui.set_download_running(false);
    ui.set_transfer_stage(0);
    ui.invoke_set_mode(2);
    render(&window, 1120, 740, "22-sofa-playstation");

}
