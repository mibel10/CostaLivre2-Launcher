//! UI navigation tests exercise the same dispatch code as gilrs. No actual user,
//! network, installation, controller device or rendering backend is required.
use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform as SlintPlatform, WindowAdapter};

struct Offscreen;
impl SlintPlatform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn desktop_and_mini_restore_at_logical_monitor_size() {
    let desktop = (1120.0, 670.0);
    for (display, expected) in [
        (Some((1366.0, 768.0)), desktop),
        (Some((1366.0 / 1.25, 768.0 / 1.25)), (1060.0, 526.0)),
        (Some((1024.0, 600.0)), (992.0, 520.0)),
        (Some((1920.0, 1080.0)), desktop),
        (None, desktop),
    ] {
        assert_eq!(fit_launcher_size(desktop, display, false), expected);
        assert_eq!(
            fit_launcher_size((478.0, 330.0), display, true),
            (478.0, 330.0)
        );
    }
    assert_eq!(
        fit_launcher_size((900.0, 610.0), Some((1920.0, 1080.0)), false),
        (900.0, 610.0)
    );
    assert!(offline_status(false).contains("instalar"));
    assert!(!offline_status(false).contains("versão instalada"));
}

fn sync(ui: &Launcher, nav: &mut PadUi) {
    slint::platform::update_timers_and_animations();
    update_controller_hint(ui, nav, true, "A", "B", "LB/RB");
}

fn press(ui: &Launcher, nav: &mut PadUi, action: PadAction) {
    navigate(ui, nav, [action]);
    sync(ui, nav);
}

fn select(ui: &Launcher, nav: &mut PadUi, key: &str) {
    sync(ui, nav);
    for _ in 0..=page_actions(ui).len() {
        if ui.get_pad_focus().as_str() == key {
            return;
        }
        press(ui, nav, PadAction::NextAction);
    }
    panic!("focus {key} not reachable on page {}", ui.get_page());
}

fn open_home_shortcuts(ui: &Launcher, nav: &mut PadUi) {
    if ui.get_home_extras_open() { return; }
    select(ui, nav, "home-more");
    press(ui, nav, PadAction::Confirm);
    assert!(ui.get_home_extras_open());
    assert_eq!(ui.get_pad_focus(), "home-more");
    assert!(ui.get_controller_hint().contains("Menos atalhos"));
    check_unique_targets(ui);
}

fn check_unique_targets(ui: &Launcher) {
    let mut targets = std::collections::HashSet::new();
    for (label, _) in page_actions(ui) {
        let key = action_focus_key(label);
        assert!(!key.is_empty(), "missing focus key: {label}");
        assert!(targets.insert(key), "ambiguous focus key: {key}");
    }
}

#[test]
fn controller_focus_tracks_visible_actions_and_never_reuses_a_confirmation() {
    use PadAction::{Back, Confirm, NextTab, PreviousTab, ScrollNext};
    slint::platform::set_platform(Box::new(Offscreen)).unwrap();
    let ui = Launcher::new().unwrap();
    ui.set_reduce_motion(true);
    ui.set_action_text("Jogar".into());
    ui.set_action_enabled(true);
    ui.set_install_can_confirm(false);
    ui.set_pc_check_busy(false);
    ui.set_manage_installed(true);
    ui.set_manage_allowed(true);
    ui.set_can_repair(true);
    ui.set_social_sync_enabled(true);
    ui.set_launcher_auto_available(true);
    ui.set_launcher_can_check(true);
    ui.set_offline_toggle_available(true);
    ui.set_maintenance_linux(true);
    ui.set_maintenance_busy(false);
    let mut nav = PadUi::default();
    sync(&ui, &mut nav);
    assert_eq!(ui.get_pad_focus(), "play");
    let events = Rc::new(RefCell::new(Vec::new()));
    let trace = events.clone();
    ui.on_maintenance_action(move |op, _, _| trace.borrow_mut().push(op.to_string()));
    let removals = Rc::new(Cell::new(0));
    let count = removals.clone();
    ui.on_manage_action(move |op| {
        if op == "uninstall" {
            count.set(count.get() + 1);
        }
    });

    for page in 0..7 {
        ui.set_page(page);
        sync(&ui, &mut nav);
        check_unique_targets(&ui);
    }
    for (key, page) in [("home-news", 1), ("home-room", 2), ("home-friends", 2)] {
        ui.set_page(0);
        assert!(!ui.get_home_extras_open());
        assert!(!page_actions(&ui).iter().any(|a| action_focus_key(a.0) == key));
        open_home_shortcuts(&ui, &mut nav);
        select(&ui, &mut nav, key);
        press(&ui, &mut nav, Confirm);
        assert_eq!(ui.get_page(), page, "home shortcut {key} uses the existing page");
    }
    ui.set_page(0);
    open_home_shortcuts(&ui, &mut nav);
    press(&ui, &mut nav, Back);
    assert!(!ui.get_home_extras_open());
    assert_eq!(ui.get_pad_focus(), "home-more");
    open_home_shortcuts(&ui, &mut nav);
    select(&ui, &mut nav, "pc-open");
    press(&ui, &mut nav, Confirm);
    assert!(ui.get_pc_check_open());
    assert!(!page_actions(&ui).iter().any(|a| action_focus_key(a.0) == "pc-video"));
    ui.set_pc_test_available(true);
    ui.set_pc_report_ready(true);
    select(&ui, &mut nav, "pc-low");
    press(&ui, &mut nav, Confirm);
    assert_eq!(ui.get_game_quality(), 1);
    assert!(!page_actions(&ui).iter().any(|a| action_focus_key(a.0) == "pc-low"));
    select(&ui, &mut nav, "pc-video");
    ui.set_pc_check_busy(true);
    sync(&ui, &mut nav);
    assert_eq!(ui.get_pad_focus(), "pc-back");
    let seq = ui.get_pad_scroll_sequence();
    press(&ui, &mut nav, ScrollNext);
    assert_eq!(ui.get_pad_scroll_sequence(), seq + 1);
    press(&ui, &mut nav, Back);
    assert!(!ui.get_pc_check_open());

    ui.set_runtime_help("Instalar Wine".into());
    select(&ui, &mut nav, "status");
    press(&ui, &mut nav, Confirm);
    assert!(ui.get_runtime_guide_open());
    assert_eq!(ui.get_pad_focus(), "runtime-back");
    press(&ui, &mut nav, Back);
    assert!(!ui.get_runtime_guide_open());
    ui.set_runtime_help("".into());
    ui.set_offline(true);
    assert!(
        !page_actions(&ui)
            .iter()
            .any(|&(name, _)| name == "Buscar update")
    );
    select(&ui, &mut nav, "status");
    press(&ui, &mut nav, Confirm);
    assert_eq!(ui.get_page(), 6);
    assert!(
        ui.get_offline(),
        "a shortcut never enables network access by itself"
    );
    press(&ui, &mut nav, Back);
    select(&ui, &mut nav, "mode-updates");
    press(&ui, &mut nav, Confirm);
    assert_eq!(ui.get_page(), 3);
    assert!(
        !page_actions(&ui)
            .iter()
            .any(|&(name, _)| name == "Buscar atualização")
    );

    assert!(!page_actions(&ui).iter().any(|a| action_focus_key(a.0).starts_with("device-")));
    ui.set_hd_pack_available(true);
    assert!(!page_actions(&ui).iter().any(|a| action_focus_key(a.0) == "download-hd-pack"));
    ui.set_offline(false);
    let hd = Rc::new(Cell::new(0));
    let observed = hd.clone();
    ui.on_download_hd_pack(move || observed.set(observed.get() + 1));
    select(&ui, &mut nav, "download-hd-pack");
    press(&ui, &mut nav, Confirm);
    assert_eq!(hd.get(), 1);
    ui.set_hd_pack_installed(true);
    sync(&ui, &mut nav);
    assert_eq!(ui.get_pad_focus(), "download-hd-pack");
    ui.set_hd_pack_available(false);
    let catalog = Rc::new(Cell::new(0));
    let observed = catalog.clone();
    ui.on_open_device_catalog(move || observed.set(observed.get() + 1));
    select(&ui, &mut nav, "device-android");
    let ready_key = nav.hint_key;
    ui.set_device_download_busy(true);
    sync(&ui, &mut nav);
    assert_ne!(ui.get_pad_focus(), "device-android");
    assert_ne!(nav.hint_key, ready_key);
    assert!(!page_actions(&ui).iter().any(|a| action_focus_key(a.0).starts_with("device-")));
    ui.set_device_download_busy(false);
    select(&ui, &mut nav, "device-catalog");
    press(&ui, &mut nav, Confirm);
    assert_eq!(catalog.get(), 1);
    select(&ui, &mut nav, "device-xbox");

    ui.set_page(2);
    ui.set_social_sync_enabled(true);
    assert!(!page_actions(&ui).iter().any(|(name, _)| *name == "Aplicar presença"));
    ui.set_presence_current(0);
    let presence = Rc::new(Cell::new(-1));
    let captured = presence.clone();
    ui.on_apply_presence(move |value| captured.set(value));
    select(&ui, &mut nav, "friends-choose");
    press(&ui, &mut nav, Confirm);
    assert_eq!(presence.get(), -1);
    select(&ui, &mut nav, "friends-apply");
    press(&ui, &mut nav, Confirm);
    assert_eq!(presence.get(), 1);
    ui.set_offer(SocialCard { id: "entry".into(), ..Default::default() });
    ui.set_recipient(SocialCard { id: "target".into(), ..Default::default() });
    assert!(!page_actions(&ui).iter().any(|(x,_)| *x == "Entrar na sala do amigo"));
    ui.set_offer_joinable(true);
    let actions = Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = actions.clone();
    ui.on_social_submit(move |verb,id| observed.borrow_mut().push((verb.to_string(),id.to_string())));
    for target in ["friends-offer-accept","friends-offer-decline","friends-recipient-send"] {
        select(&ui, &mut nav, target);
        press(&ui, &mut nav, Confirm);
    }
    ui.set_recipient(SocialCard { id: "last".into(), withdraw: true, ..Default::default() });
    select(&ui,&mut nav,"friends-recipient-cancel");
    press(&ui,&mut nav,Confirm);
    assert_eq!(*actions.borrow(),vec![("accept".into(),"entry".into()),("decline".into(),"entry".into()),
        ("send".into(),"target".into()),("cancel".into(),"last".into())]);
    ui.set_presence_current(-1);
    ui.set_room_link_input("convite local de teste".into());
    let received = Rc::new(Cell::new(false));
    let flag = received.clone();
    ui.on_stage_room_link(move |text| flag.set(text == "convite local de teste"));
    select(&ui, &mut nav, "friends-stage");
    press(&ui, &mut nav, Confirm);
    assert!(received.get());
    ui.set_has_pending_room(true);
    ui.set_pending_room_ready(true);
    assert!(!page_actions(&ui).iter().any(|(name, _)| *name == "Entrar pelo convite"));
    ui.set_room_link_input("".into());
    select(&ui, &mut nav, "friends-enter-room");
    ui.set_pending_room_ready(false);
    sync(&ui, &mut nav);
    assert_ne!(ui.get_pad_focus(), "friends-enter-room");

    ui.set_page(4);
    ui.set_settings_group(0);
    for index in 0..6 {
        sync(&ui, &mut nav);
        assert_eq!(ui.get_settings_group(), index);
        check_unique_targets(&ui);
        select(&ui, &mut nav, "settings-section");
        press(&ui, &mut nav, Confirm);
    }
    assert_eq!(ui.get_settings_group(), 0);
    ui.set_desktop_launcher_action("Remover launcher do menu".into());
    ui.set_desktop_available(true);
    let asks = Rc::new(Cell::new(0));
    let requests = asks.clone();
    let weak = ui.as_weak();
    ui.on_toggle_desktop_launcher(move || {
        requests.set(requests.get() + 1);
        weak.unwrap().set_confirm_desktop_removal(true);
    });
    select(&ui, &mut nav, "settings-launcher-desktop");
    navigate(&ui, &mut nav, [Confirm, Confirm]);
    sync(&ui, &mut nav);
    assert_eq!(
        asks.get(),
        1,
        "same-tick confirmations cannot remove a desktop entry"
    );
    assert!(ui.get_confirm_desktop_removal());
    ui.set_desktop_available(false);
    sync(&ui, &mut nav);
    assert_ne!(ui.get_pad_focus(), "settings-launcher-desktop");
    assert!(!ui.get_confirm_desktop_removal());
    ui.set_desktop_available(true);
    sync(&ui, &mut nav);
    select(&ui, &mut nav, "settings-beta");
    ui.set_settings_group(2); // a mouse changed sections before confirmation
    sync(&ui, &mut nav);
    assert_eq!(ui.get_pad_focus(), "settings-section");
    assert!(!ui.get_beta());
    assert!(!ui.get_confirm_desktop_removal());
    select(&ui, &mut nav, "settings-cover");
    press(&ui, &mut nav, Confirm);
    assert_eq!(ui.get_cover_choice(), 1);
    select(&ui, &mut nav, "settings-contrast");
    press(&ui, &mut nav, Confirm);
    assert!(
        !page_actions(&ui)
            .iter()
            .any(|&(name, _)| name == "Opacidade")
    );

    ui.set_settings_group(4);
    select(&ui, &mut nav, "settings-invites");
    press(&ui, &mut nav, Confirm);
    assert!(ui.get_invite_notifications());
    ui.set_settings_group(5);
    for id in [3, 6, 2] {
        select(&ui, &mut nav, &format!("pin-{id}"));
        press(&ui, &mut nav, Confirm);
    }
    assert_eq!(ui.invoke_ordered_page(0), 3);
    assert!(
        !page_actions(&ui)
            .iter()
            .any(|&(name, _)| action_focus_key(name) == "pin-0")
    );
    select(&ui, &mut nav, "promote-6");
    press(&ui, &mut nav, Confirm);
    assert_eq!(ui.invoke_ordered_page(0), 6);
    ui.set_page(6);
    press(&ui, &mut nav, NextTab);
    assert_eq!(ui.get_page(), 3);
    press(&ui, &mut nav, PreviousTab);
    assert_eq!(ui.get_page(), 6);
    ui.set_launch_diagnostic("O processo encerrou logo depois de iniciar.".into());
    ui.set_launch_log_available(true);
    ui.set_launch_alternative("Wine".into());
    select(&ui, &mut nav, "launch-log");
    ui.set_launch_log_available(false);
    press(&ui, &mut nav, Confirm);
    assert!(events.borrow().is_empty());
    assert_ne!(ui.get_pad_focus(), "launch-log");
    ui.set_launch_diagnostic("".into());
    ui.set_launch_alternative("".into());
    select(&ui, &mut nav, "tools-verify");
    press(&ui, &mut nav, Confirm);
    assert_eq!(&*events.borrow(), &["verify"]);
    ui.set_maintenance_busy(true);
    sync(&ui, &mut nav);
    assert_ne!(ui.get_pad_focus(), "tools-verify");
    ui.set_maintenance_cancel(true);
    select(&ui, &mut nav, "tools-cancel");
    press(&ui, &mut nav, Confirm);
    assert_eq!(&*events.borrow(), &["verify", "cancel"]);

    ui.set_page(0);
    sync(&ui, &mut nav);
    open_home_shortcuts(&ui, &mut nav);
    select(&ui, &mut nav, "manage");
    press(&ui, &mut nav, Confirm);
    assert!(ui.get_manage_open());
    select(&ui, &mut nav, "manage-remove");
    navigate(&ui, &mut nav, [Confirm, PadAction::NextAction, Confirm]);
    sync(&ui, &mut nav);
    assert!(ui.get_manage_confirm());
    assert_eq!(ui.get_pad_focus(), "manage-keep");
    assert_eq!(removals.get(), 0);
    select(&ui, &mut nav, "manage-confirm");
    ui.set_manage_allowed(false);
    sync(&ui, &mut nav);
    assert!(!ui.get_manage_confirm());
    assert_eq!(removals.get(), 0);
    press(&ui, &mut nav, Back);
    ui.set_install_open(true);
    sync(&ui, &mut nav);
    assert_eq!(ui.get_pad_focus(), "install-back");
    assert!(
        !page_actions(&ui)
            .iter()
            .any(|&(name, _)| name == "Confirmar instalação")
    );
    ui.set_first_install(true);
    select(&ui, &mut nav, "install-pick");
    ui.set_picker_busy(true);
    sync(&ui, &mut nav);
    assert_eq!(ui.get_pad_focus(), "install-back");
    ui.set_picker_busy(false);
    ui.set_other_folder(true);
    select(&ui, &mut nav, "install-reset");
    ui.set_other_folder(false);
    ui.set_first_install(false);
    ui.set_install_can_confirm(true);
    select(&ui, &mut nav, "install-confirm");
    ui.set_install_can_confirm(false);
    sync(&ui, &mut nav);
    assert_eq!(ui.get_pad_focus(), "install-back");
    press(&ui, &mut nav, Back);
    ui.set_can_cancel_transfer(true);
    for mode in [1, 2] {
        ui.invoke_set_mode(mode);
        select(&ui, &mut nav, "couch-cancel");
        press(&ui, &mut nav, Back);
        assert_eq!(ui.get_launcher_mode(), 0);
    }
    update_controller_hint(&ui, &mut nav, false, "A", "B", "LB/RB");
    assert!(ui.get_pad_focus().is_empty());
    assert!(ui.get_controller_hint().is_empty());
}

// A separate test process isolates both the Slint platform singleton and the
// real app's data directory. No account, network, game or active profile.
#[cfg(target_os = "linux")]
#[test]
fn offline_main_renders_and_persists_the_selected_city() {
    use slint::{PhysicalSize, Rgb8Pixel};

    const CHILD: &str = "CL2_OFFLINE_UI_SANDBOX";
    if std::env::var_os(CHILD).is_none() {
        let home = tempfile::Builder::new()
            .prefix("cl2-ui-")
            .tempdir()
            .unwrap();
        let data = home.path().join("data");
        let library = data.join("costa-livre-2-launcher");
        fs::create_dir_all(&library).unwrap();
        let prefs = Preferences {
            offline: true,
            reduce_motion: true,
            ..Preferences::default()
        };
        write_preferences(&library, &prefs).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .env_clear()
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", &data)
            .env(CHILD, &library)
            .env("LANG", "C.UTF-8")
            .env("PATH", "/usr/bin:/bin");
        if let Some(to) = std::env::var_os("CL2_UI_PREVIEW_DIR") {
            child.env("CL2_UI_PREVIEW_DIR", to);
        }
        let output = child
            .args([
                "--exact",
                "pad_navigation_tests::offline_main_renders_and_persists_the_selected_city",
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let (saved, err) = read_preferences(&library);
        assert!(err.is_none() && saved.offline);
        assert_eq!(
            saved.city, 1,
            "city preference passes through the real Rust binding"
        );
        assert!(
            saved.beta,
            "the real beta toggle persists without leaving offline mode"
        );
        return;
    }
    let library = install::default_root();
    assert_eq!(library, PathBuf::from(std::env::var_os(CHILD).unwrap()));
    let (prefs, err) = read_preferences(&library);
    assert!(prefs.offline && err.is_none());

    struct MainWindow(Rc<MinimalSoftwareWindow>);
    impl SlintPlatform for MainWindow {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(MainWindow(window.clone()))).unwrap();
    super::run_launcher(|ui| {
        ui.show()?;
        window.set_size(PhysicalSize::new(1366, 768));
        let frame = |name: &str| {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            let mut pixels = vec![Rgb8Pixel::default(); 1366 * 768];
            assert!(window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 1366);
            }));
            assert!(pixels.iter().filter(|p| p.r > 180 && p.g > 120).count() > 1000);
            if let Some(path) = std::env::var_os("CL2_UI_PREVIEW_DIR") {
                use std::io::Write;
                let dir = PathBuf::from(path);
                fs::create_dir_all(&dir).unwrap();
                let mut file =
                    std::io::BufWriter::new(fs::File::create(dir.join(name)).unwrap());
                write!(file, "P6\n1366 768\n255\n").unwrap();
                for pixel in &pixels {
                    file.write_all(&[pixel.r, pixel.g, pixel.b]).unwrap();
                }
                file.flush().unwrap();
            }
        };
        frame("49-linux-offline-inicio.ppm");
        let mut nav = PadUi::default();
        select(ui, &mut nav, "status");
        press(ui, &mut nav, PadAction::Confirm);
        assert_eq!(ui.get_page(), 6, "offline status leads to connection settings");
        frame("53-linux-offline-conexao.ppm");
        press(ui, &mut nav, PadAction::Back);
        assert_eq!(ui.get_page(), 0);
        frame("54-linux-offline-volta.ppm");
        open_home_shortcuts(ui, &mut nav);
        select(ui, &mut nav, "play-city");
        press(ui, &mut nav, PadAction::Confirm);
        assert_eq!(ui.get_city(), 1);
        frame("50-linux-offline-calado.ppm");
        for _ in 0..7 {
            if ui.get_page() == 4 { break; }
            press(ui, &mut nav, PadAction::NextTab);
        }
        assert_eq!(ui.get_page(), 4);
        frame("51-linux-offline-opcoes.ppm");
        select(ui, &mut nav, "settings-beta");
        press(ui, &mut nav, PadAction::Confirm);
        assert!(ui.get_beta());
        frame("52-linux-offline-beta.ppm");
        ui.hide()
    })
    .unwrap();
}

#[test]
fn startup_updates_keep_existing_modal_and_controller_actions_isolated() {
    slint::platform::set_platform(Box::new(Offscreen)).unwrap();
    let ui = Launcher::new().unwrap();
    ui.set_splash_visible(false);
    ui.set_action_text("Jogar".into());
    ui.set_action_enabled(true);
    ui.set_startup_game_update("v1.2.3".into());
    ui.set_startup_launcher_update("2.3.4".into());
    ui.set_startup_game_action_enabled(true);
    ui.set_startup_launcher_action_enabled(true);
    let picked = Rc::new(RefCell::new(Vec::new()));
    let record = picked.clone();
    let weak = ui.as_weak();
    ui.on_startup_update_action(move |choice| {
        record.borrow_mut().push(choice.to_string());
        let ui = weak.unwrap();
        ui.set_startup_game_update("".into());
        ui.set_startup_launcher_update("".into());
    });
    let mut nav = PadUi::default();
    assert!(ui.get_startup_update_open());
    check_unique_targets(&ui);
    assert_eq!(page_actions(&ui).len(), 3);
    ui.set_install_open(true);
    assert!(!ui.get_startup_update_open());
    ui.set_install_open(false);
    assert!(ui.get_startup_update_open());
    ui.set_offline(true);
    assert!(!ui.get_startup_update_open());
    ui.set_offline(false);
    press(&ui, &mut nav, PadAction::NextTab);
    assert_eq!(ui.get_page(), 0);
    select(&ui, &mut nav, "startup-game");
    navigate(&ui, &mut nav, [PadAction::Confirm, PadAction::Confirm]);
    assert_eq!(picked.borrow().as_slice(), ["game"]);
    assert!(!ui.get_startup_update_open());
    ui.set_startup_launcher_update("2.3.4".into());
    ui.set_startup_launcher_action_enabled(false);
    // The prior game offer was cleared but its availability flag is intentionally
    // still true: a stale flag cannot add a button the modal does not display.
    let focused = page_actions(&ui).into_iter().map(|a| action_focus_key(a.0)).collect::<Vec<_>>();
    assert_eq!(focused, ["startup-later"], "only visible, enabled offers can receive controller focus");
    ui.set_startup_launcher_action_enabled(true);
    assert_eq!(page_actions(&ui).len(), 2);
    press(&ui, &mut nav, PadAction::Back);
    assert_eq!(picked.borrow().as_slice(), ["game", "later"]);
    assert_eq!(ui.get_page(), 0);
}

#[test]
fn normal_mode_footer_actions_are_reachable_from_every_page() {
    slint::platform::set_platform(Box::new(Offscreen)).unwrap();
    let ui = Launcher::new().unwrap();
    for page in 0..7 {
        ui.set_page(page);
        let actions = page_actions(&ui);
        let expected = usize::from(page != 0);
        assert_eq!(actions.iter().filter(|a| action_focus_key(a.0) == "mode-mini").count(), expected);
        assert_eq!(actions.iter().filter(|a| action_focus_key(a.0) == "mode-couch").count(), expected);
    }
    ui.set_page(0);
    ui.set_home_extras_open(true);
    assert!(page_actions(&ui).iter().any(|a| action_focus_key(a.0) == "mode-mini"));
    assert!(page_actions(&ui).iter().any(|a| action_focus_key(a.0) == "mode-couch"));
    ui.set_pc_check_open(true);
    assert!(page_actions(&ui).iter().any(|a| action_focus_key(a.0) == "mode-mini"));
    ui.set_pc_check_open(false);
    ui.set_runtime_guide_open(true);
    assert!(page_actions(&ui).iter().any(|a| action_focus_key(a.0) == "mode-couch"));
}
