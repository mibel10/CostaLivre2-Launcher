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

    click(&ui, 335.0, 520.0);
    assert_eq!(launched.get(), 1);
    ui.set_action_enabled(false);
    click(&ui, 335.0, 520.0);
    assert_eq!(launched.get(), 1, "cannot activate disabled install action");
    ui.set_can_play_installed(true);
    ui.set_action_text("Atualizar".into());
    click(&ui, 552.0, 520.0);
    assert_eq!(launched.get(), 3, "existing game can be played when update is blocked");
    ui.set_can_play_installed(false);
    ui.set_action_text("Jogar".into());
    ui.set_action_enabled(true);
    ui.set_has_game(true);
    ui.set_status_text("Jogo instalado".into());
    ui.set_version_text("Versão instalada".into());
    render(&window, 1120, 740, "06-inicio-jogar");

    click(&ui, 970.0, 561.0);
    assert_eq!(ui.get_city(), 1);
    render(&window, 1120, 740, "02-calado");
    click(&ui, 1055.0, 561.0);
    assert_eq!(ui.get_city(), 2);
    render(&window, 1120, 740, "03-antutu");
    for page in 1..=5 {
        // Rows start below the brand lockup and remain inside the rail.
        click(&ui, 87.0, 119.0 + 51.0 * page as f32 + 21.0);
        assert_eq!(ui.get_page(), page);
        render(&window, 1120, 740, &format!("04-aba-{page}"));
        if page == 3 {
            click(&ui, 310.0, 306.0);
            assert_eq!(launched.get(), 13);
        }
    }
    assert_eq!(ui.get_report_draft(), "Rascunho local de diagnóstico");
    window.set_size(PhysicalSize::new(784, 630));
    click(&ui, 82.0, 140.0);
    assert_eq!(ui.get_page(), 0);
    render(&window, 784, 630, "05-inicio-compacto");
    let opened = launched.clone();
    ui.on_releases(move || opened.set(opened.get() + 100));
    ui.set_has_release_link(true);
    ui.set_release_diagnostic("Beta encontrada, mas nenhum pacote foi reconhecido.".into());
    click(&ui, 685.0, 535.0);
    assert_eq!(
        launched.get(),
        113,
        "the home release button opens the release"
    );
    ui.set_recovery_message("Falha ao iniciar o jogo.".into());
    ui.set_can_rollback(true);
    click(&ui, 685.0, 535.0);
    assert_eq!(
        ui.get_page(),
        3,
        "recovery opens Downloads, not a destructive action"
    );
}
