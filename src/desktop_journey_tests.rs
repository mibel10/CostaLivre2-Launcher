//! Full desktop loop, including the generated Slint bindings and real workers.
//! Run with tests/launcher_journey.py. The only substitutions are the release
//! catalog (a loopback replay), desktop surface, and an empty test profile.
//! No game executable is run. An image of this surface is NOT a game frame.
use super::*;
use sha2::{Digest, Sha256};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform as SlintPlatform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, PhysicalSize, Rgb8Pixel};
use std::{cell::OnceCell, env, io::Write, thread};

#[derive(Deserialize)]
struct Asset {
    tag: String,
    id: u64,
    size: u64,
    sha256: String,
    published: String,
}

#[derive(Deserialize)]
struct Replay {
    port: u16,
    assets: [Asset; 2],
    phase: u8,
}

thread_local! {
    static REPLAY: OnceCell<Replay> = const { OnceCell::new() };
    static UI: OnceCell<slint::Weak<Launcher>> = const { OnceCell::new() };
    static SECOND: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn observe(
    ui: &Launcher,
    model: &Rc<RefCell<Model>>,
    events: &mpsc::Sender<Notification>,
) {
    if REPLAY.with(|slot| slot.get().is_some()) {
        UI.with(|slot| assert!(slot.set(ui.as_weak()).is_ok()));
        // No live update check in this fixture. Complete the startup request
        // via the normal notification queue before the first UI action.
        {
            let mut model = model.borrow_mut();
            assert_old_device_searches_are_ignored(&mut model, events);
            model.launcher_update_busy = true;
        }
        events
            .send(Notification::LauncherCatalog { startup: true, result: Ok(None) })
            .unwrap();
    }
}

fn assert_old_device_searches_are_ignored(model: &mut Model, events: &mpsc::Sender<Notification>) {
    let now = model.device_download_generation;
    let old = now.wrapping_sub(1);
    let offline = model.prefs.offline;
    model.device_download_busy = true;
    model.device_download_status = "Consulta atual".into();
    for (generation, is_offline) in [(old, false), (now, true)] {
        model.prefs.offline = is_offline;
        model.handle(Notification::DeviceDownloadResolved(
            generation,
            release::OtherDevice::Android,
            Err(anyhow::anyhow!("resultado que não pertence à consulta ativa")),
        ), events);
        assert!(model.device_download_busy);
        assert_eq!(model.device_download_status, "Consulta atual");
    }
    model.prefs.offline = false;
    model.handle(Notification::DeviceDownloadResolved(
        now, release::OtherDevice::Xbox, Err(anyhow::anyhow!("sem conexão")),
    ), events);
    assert!(!model.device_download_busy);
    assert!(model.device_download_status.contains("Ver versões oficiais"));
    let next = model.begin_device_request("Catálogo".into()).unwrap();
    assert_ne!(next, now);
    assert!(model.begin_device_request("Não deve iniciar outra consulta".into()).is_none());
    model.handle(Notification::DeviceCatalogOpened(now, Ok(())), events);
    assert_eq!(model.device_download_status, "Catálogo");
    assert!(model.device_download_busy);
    model.handle(Notification::DeviceCatalogOpened(next, Ok(())), events);
    assert!(model.device_download_status.contains("Catálogo oficial"));
    assert!(!model.device_download_busy);
    model.device_download_status.clear();
    model.prefs.offline = offline;
}

pub(super) fn catalog(beta: bool) -> Option<Notification> {
    REPLAY.with(|slot| {
        let replay = slot.get()?;
        let idx = usize::from(SECOND.get());
        let asset = &replay.assets[idx];
        let url: reqwest::Url = format!("http://127.0.0.1:{}/{}.zip", replay.port, idx)
            .parse()
            .unwrap();
        let offer = if beta {
            ReleaseAvailability::Available(release::ReleaseWithRadar {
                candidate: Candidate {
                    tag: asset.tag.clone(),
                    asset_id: asset.id,
                    archive: release::Archive::WindowsZip,
                    published: asset.published.clone(),
                    url,
                    sha256: asset.sha256.clone(),
                    size: asset.size,
                },
                prerelease: true,
                blocked_newer: None,
                radar: release::PatchRadar::from_release_notes(None, asset.size),
            })
        } else {
            ReleaseAvailability::BetaDisabled {
                release: ReleaseHint {
                    tag: asset.tag.clone(),
                    url,
                    prerelease: true,
                },
                has_compatible_package: true,
            }
        };
        Some(Notification::Checked {
            beta,
            result: Ok(offer),
        })
    })
}

struct Desktop(Rc<MinimalSoftwareWindow>);
impl SlintPlatform for Desktop {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn run_event_loop(&self) -> Result<(), slint::PlatformError> {
        let ui = UI.with(|slot| slot.get().unwrap().unwrap());
        self.0.set_size(PhysicalSize::new(1120, 740));
        REPLAY.with(|slot| self.exercise(&ui, slot.get().unwrap()));
        Ok(())
    }
}

fn wait(ui: &Launcher, context: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        slint::platform::update_timers_and_animations();
        if ready() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{context}: {} / {} / {}",
            ui.get_action_text(),
            ui.get_status_text(),
            ui.get_maintenance_status()
        );
        thread::sleep(Duration::from_millis(12));
    }
}

fn tap(ui: &Launcher, x: f32, y: f32) {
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

// Invoke only a visible/enabled controller target, using the production map.
fn action(ui: &Launcher, key: &str) {
    let (_, callback) = page_actions(ui)
        .into_iter()
        .find(|(label, _)| action_focus_key(label) == key)
        .unwrap_or_else(|| panic!("action {key} not visible on page {}", ui.get_page()));
    callback(ui);
    slint::platform::update_timers_and_animations();
}

impl Desktop {
    fn frame(&self, ui: &Launcher, name: &str) {
        slint::platform::update_timers_and_animations();
        self.0.request_redraw();
        let mut pixels = vec![Rgb8Pixel::default(); 1120 * 740];
        assert!(self.0.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, 1120);
        }));
        assert!(pixels.iter().filter(|p| p.r > 180 && p.g > 120).count() > 1000);
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        println!(
            "SLINT {name} {} page={} primary={} sha256={:x}",
            ui.get_version_text(),
            ui.get_page(),
            ui.get_action_text(),
            Sha256::digest(&bytes)
        );
        if let Some(dir) = env::var_os("CL2_UI_PREVIEW_DIR") {
            let path = PathBuf::from(dir).join(format!("{name}.ppm"));
            let mut out = fs::File::create_new(path).unwrap();
            out.write_all(b"P6\n1120 740\n255\n").unwrap();
            out.write_all(&bytes).unwrap();
        }
    }

    fn confirm(&self, ui: &Launcher, verb: &str, frame: &str) {
        assert!(ui.get_action_enabled() && !ui.get_download_running());
        assert_eq!(ui.get_page(), 0);
        assert_eq!(ui.get_action_text(), verb);
        tap(ui, 138., 709.);
        assert!(ui.get_install_open() && !ui.get_download_running());
        wait(ui, "installation estimate", || ui.get_install_can_confirm());
        assert_eq!(ui.get_install_verb(), verb);
        assert_eq!(
            ui.get_install_size().contains("em cache"),
            verb == "Retomar"
        );
        self.frame(ui, frame);
        tap(ui, 660., 520.);
        assert!(!ui.get_install_open() && ui.get_download_running());
    }

    fn pause(&self, ui: &Launcher, name: &str) {
        let partial = install::default_root().join("downloads/package.partial");
        wait(ui, "persisted first block", || {
            ui.get_can_pause_transfer()
                && fs::metadata(&partial)
                    .is_ok_and(|m| (256 * 1024..=640 * 1024).contains(&m.len()))
        });
        assert!(
            page_actions(ui)
                .iter()
                .any(|(label, _)| *label == "Pausar download")
        );
        self.frame(ui, name);
        let started = Instant::now();
        action(ui, "status");
        wait(ui, "pause acknowledged", || !ui.get_busy());
        let elapsed = started.elapsed();
        println!(
            "PAUSED after {} ms while the server held the connection open",
            elapsed.as_millis()
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "pause blocked on the server"
        );
        assert_eq!(ui.get_action_text(), "Retomar");
        assert!(ui.get_status_text().contains("pausado"));
        assert!(fs::metadata(partial).unwrap().len() > 0);
        assert!(
            !install::default_root()
                .join("transfer-checkpoint.json")
                .exists()
        );
    }

    fn exercise(&self, ui: &Launcher, replay: &Replay) {
        let root = install::default_root();
        let [old, new] = &replay.assets;
        let loaded = |a: &Asset| !ui.get_busy() && ui.get_version_text() == a.tag.as_str();
        let checked = |a: &Asset| {
            let selected = install::selected(&root).unwrap();
            assert_eq!(selected.asset_id, a.id);
            assert_eq!(selected.archive_sha256.as_deref(), Some(a.sha256.as_str()));
            install::verify_installed_full(&root, &selected).unwrap();
            println!("INVENTORY {} OK", a.tag);
        };
        let ready = |label: &str| ui.get_action_enabled() && ui.get_action_text() == label;
        match replay.phase {
            1 => {
                wait(ui, "beta opt-in", || {
                    ready("Opções de beta") && !ui.get_splash_visible()
                });
                assert!(!ui.get_beta() && !ui.get_auto_update());
                self.frame(ui, "01-clean");
                tap(ui, 138., 709.);
                assert_eq!((ui.get_page(), ui.get_settings_group()), (4, 0));
                assert!(
                    !ui.get_beta(),
                    "opening settings must not consent to a beta"
                );
                self.frame(ui, "02-opt-in");
                action(ui, "settings-beta");
                wait(ui, "selected beta", || ready("Instalar"));
                tap(ui, 245., 31.);
                self.frame(ui, "03-install");
                self.confirm(ui, "Instalar", "04-confirm");
                self.pause(ui, "05-transfer");
                assert!(install::selected(&root).is_none());
                self.frame(ui, "06-paused");
            }
            2 | 3 => {
                let updating = replay.phase == 3;
                wait(ui, "resume after restart", || {
                    ready("Retomar") && !ui.get_splash_visible()
                });
                assert!(ui.get_beta());
                assert_eq!(ui.get_auto_update(), updating);
                ui.invoke_refresh();
                wait(ui, "pause survives refresh", || !ui.get_busy());
                assert!(ready("Retomar") && !ui.get_download_running());
                if updating {
                    checked(old);
                }
                self.frame(
                    ui,
                    if updating {
                        "13-paused-update"
                    } else {
                        "07-reopened"
                    },
                );
                self.confirm(
                    ui,
                    "Retomar",
                    if updating {
                        "14-resume-update"
                    } else {
                        "08-resume"
                    },
                );
                let target = if updating { new } else { old };
                wait(ui, "activation", || !ui.get_busy());
                assert!(loaded(target), "{}", ui.get_status_text());
                checked(target);
                assert!(read_preferences(&root).0.paused_download.is_none());
                if updating {
                    assert_eq!(install::previous(&root).unwrap().asset_id, old.id);
                    wait(ui, "rollback enabled", || ui.get_can_rollback());
                    assert!(
                        ui.get_launch_diagnostic().is_empty() && !ui.get_launch_log_available()
                    );
                    self.frame(ui, "15-updated");
                    ui.set_page(3);
                    action(ui, "update-rollback");
                    assert!(ui.get_confirm_recovery());
                    assert_eq!(install::selected(&root).unwrap().asset_id, new.id);
                    self.frame(ui, "16-rollback-confirm");
                    action(ui, "update-rollback");
                    wait(ui, "restore previous", || !ui.get_busy());
                    assert!(
                        loaded(old) && !ui.get_auto_update(),
                        "{}",
                        ui.get_status_text()
                    );
                    checked(old);
                    wait(ui, "restored game available", || {
                        ready("Atualizar") && ui.get_can_play_installed()
                    });
                    self.frame(ui, "17-restored");
                } else {
                    #[cfg(target_os = "linux")]
                    {
                        wait(ui, "runtime hint", || {
                            ui.get_runtime_help() == "Instalar Wine"
                        });
                        self.frame(ui, "09-no-wine");
                        // Empty isolated PATH is verified below. No PE can start.
                        tap(ui, 138., 709.);
                        wait(ui, "missing Wine diagnostic", || {
                            ui.get_launch_diagnostic().contains("Wine não encontrado")
                        });
                        assert!(!ui.get_launch_log_available());
                        ui.set_page(6);
                        action(ui, "tools-proton");
                        wait(ui, "runtime switch", || {
                            ui.get_runtime_help() == "Guia do Proton"
                        });
                        tap(ui, 245., 31.);
                        assert!(
                            ui.get_launch_diagnostic().is_empty()
                                && !ui.get_status_text().contains("Wine"),
                            "diagnostic leaked across runtime switch: {} / {}",
                            ui.get_status_text(),
                            ui.get_launch_diagnostic()
                        );
                        self.frame(ui, "10-no-proton");
                        tap(ui, 138., 709.);
                        wait(ui, "missing umu diagnostic", || {
                            ui.get_launch_diagnostic()
                                .contains("umu-run não encontrado")
                        });
                        assert!(!root.join("game-process.json").exists());
                        assert!(
                            !root.join("wine-prefix").exists()
                                && !root.join("proton-prefix").exists()
                        );
                        println!("RUNTIME absent Wine + umu: explicitly not a game start");
                    }
                    ui.set_page(4);
                    action(ui, "settings-auto");
                    assert!(ui.get_auto_update());
                    ui.set_page(0);
                    SECOND.set(true);
                    ui.invoke_refresh();
                    wait(ui, "auto update", || ui.get_download_running());
                    self.pause(ui, "11-auto-download");
                    assert!(loaded(old) && ui.get_can_play_installed());
                    self.frame(ui, "12-paused-update");
                }
            }
            4 => {
                wait(ui, "persistent rollback", || {
                    ready("Atualizar") && loaded(old)
                });
                assert!(!ui.get_auto_update());
                checked(old);
                self.frame(ui, "18-reopened-rollback");
            }
            _ => panic!("invalid isolated replay"),
        }
    }
}

#[test]
#[ignore = "Only through tests/launcher_journey.py, which creates the isolated profile and loopback server"]
fn desktop_journey() {
    let dir =
        PathBuf::from(env::var_os("CL2_TEST_JOURNEY").expect("run tests/launcher_journey.py"));
    assert!(
        dir.is_absolute()
            && dir
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("cl2-journey-")
    );
    assert_eq!(
        install::default_root().parent(),
        Some(dir.join("data").as_path())
    );
    assert_eq!(
        env::var_os("PATH").unwrap(),
        dir.join("bin").into_os_string()
    );
    assert!(fs::read_dir(dir.join("bin")).unwrap().next().is_none());
    let replay: Replay =
        serde_json::from_slice(&fs::read(dir.join("replay.json")).unwrap()).unwrap();
    SECOND.set(replay.phase >= 3);
    REPLAY.with(|slot| assert!(slot.set(replay).is_ok()));
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Desktop(window))).unwrap();
    super::main().unwrap();
}
