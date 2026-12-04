#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::{Context, Result};
use costa_livre_launcher::{
    gamepad::{GamepadInput, PadAction, PadStatus},
    invites, reports, saves,
};
use costa_livre_launcher::{
    install::{self, Installed},
    release::{self, Candidate, Platform},
};
use serde::{Deserialize, Serialize};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Timer, TimerMode};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

slint::include_modules!();

#[derive(Default, Deserialize, Serialize)]
struct Preferences {
    beta: bool,
    auto: bool,
    #[serde(default)]
    invite_notifications: bool,
    #[serde(default)]
    city: u8,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Busy {
    Idle,
    Checking,
    Downloading,
}

struct Model {
    folder: PathBuf,
    platform: Platform,
    active: Option<Installed>,
    remote: Option<Candidate>,
    busy: Busy,
    message: String,
    progress: f32,
    child: Option<Child>,
    cancel: Arc<AtomicBool>,
    prefs: Preferences,
    next_check: Instant,
    no_release: bool,
    auto_declined: Option<u64>,
    install_retry_at: Instant,
    install_retry_count: u8,
    install_retry_asset: Option<u64>,
    rollback_until: Option<(u64, Instant)>,
    friends_loading: bool,
    friends_stale: bool,
    game_external: bool,
    friends_status: String,
    friends: Option<costa_livre_launcher::social::Snapshot>,
    next_friends_refresh: Instant,
    invite_tracker: invites::InviteTracker,
    report_stage: reports::Stage,
}

enum Notification {
    Checked(Result<Option<Candidate>>),
    Progress(f32, String),
    Installed(Result<Installed>),
    Friends(Result<costa_livre_launcher::social::Snapshot>),
}

impl Model {
    fn newer(&self) -> bool {
        self.remote.as_ref().is_some_and(|r| {
            self.active.as_ref().is_none_or(|v| {
                r.asset_id != v.asset_id
                    && (r.published > v.published
                        || (r.published == v.published && r.asset_id > v.asset_id))
            })
        })
    }

    fn repairable(&self) -> bool {
        self.active.as_ref().is_some_and(|v| {
            self.remote
                .as_ref()
                .is_some_and(|r| r.asset_id == v.asset_id || self.newer())
        })
    }

    fn game_running(&self) -> bool {
        self.child.is_some() || self.game_external
    }

    fn active_complete(&self) -> bool {
        self.active.as_ref().is_some_and(|v| {
            install::executable_path(&self.folder, v)
                .is_ok_and(|p| install::valid_local_unity_player(&p))
        })
    }

    fn paint(&self, ui: &Launcher) {
        self.paint_friends(ui);
        let has_game = self.active_complete();
        let downloading = self.busy == Busy::Downloading;
        let running = self.game_running();
        let action = if running {
            "Jogo aberto"
        } else if downloading {
            "Instalando…"
        } else if self.friends_loading {
            "Sincronizando…"
        } else if self.busy == Busy::Checking && !has_game {
            "Consultando…"
        } else if self.newer() {
            if has_game { "Atualizar" } else { "Instalar" }
        } else if has_game {
            "Jogar"
        } else if self.repairable() && self.busy == Busy::Idle {
            "Reparar"
        } else {
            "Sem release"
        };
        ui.set_action_text(action.into());
        ui.set_action_enabled(
            !running
                && !downloading
                && !self.friends_loading
                && (has_game || self.remote.is_some() && self.busy == Busy::Idle),
        );
        ui.set_has_game(has_game && !running && !self.friends_loading);
        ui.set_busy(self.busy != Busy::Idle);
        ui.set_download_running(downloading);
        ui.set_can_repair(
            self.busy == Busy::Idle && !running && !self.friends_loading && self.repairable(),
        );
        ui.set_can_rollback(
            self.busy == Busy::Idle
                && !running
                && !self.friends_loading
                && install::previous(&self.folder).is_some(),
        );
        ui.set_progress(self.progress);
        let folder = self
            .active
            .as_ref()
            .and_then(|v| install::executable_path(&self.folder, v).ok())
            .and_then(|path| path.parent().map(Path::to_owned));
        ui.set_location_text(
            folder
                .map_or_else(|| "Nenhuma instalação".into(), |p| p.display().to_string())
                .into(),
        );
        ui.set_status_text(self.message.clone().into());
        ui.set_version_text(
            self.active
                .as_ref()
                .map(|i| i.tag.as_str())
                .unwrap_or("Não instalado")
                .into(),
        );

        let visible = self
            .remote
            .as_ref()
            .map(|r| r.tag.as_str())
            .unwrap_or(if self.no_release {
                "Sem pacote para este sistema"
            } else if self.busy == Busy::Checking {
                "Consultando releases"
            } else {
                "Não verificado"
            });
        ui.set_available_text(visible.into());
        let info = match &self.remote {
            Some(r) => format!("{} · Pacote {} de {:.0} MB. As notas completas ficam na página de releases.", r.tag, self.platform.name(), r.size as f64 / 1e6),
            None if self.no_release => "Não há pacote para este sistema no canal escolhido. As notas oficiais ficam no GitHub.".into(),
            None => "Veja as notícias e notas dos lançamentos oficiais do Costa Livre 2.".into(),
        };
        ui.set_release_notes(info.into());
    }

    fn refresh_friends(&mut self, sender: mpsc::Sender<Notification>, allow_helper: bool) {
        if self.friends_loading || self.busy == Busy::Downloading {
            return;
        }
        self.friends_loading = true;
        self.friends_status = "Consultando a lista do mesmo jogador da Unity…".into();
        self.next_friends_refresh = Instant::now() + Duration::from_secs(25);
        let root = self.folder.clone();
        let installed = self.active.clone();
        let game_open = self.game_running();
        std::thread::spawn(move || {
            let reply = costa_livre_launcher::social::refresh(
                &root,
                installed.as_ref(),
                game_open,
                allow_helper,
            );
            let _ = sender.send(Notification::Friends(reply));
        });
    }

    fn paint_friends(&self, ui: &Launcher) {
        let rows = self.friends.as_ref().map(|snapshot| &snapshot.friends);
        let model = rows
            .into_iter()
            .flatten()
            .map(|f| FriendRow {
                label: f.name.clone().into(),
                detail: f.state.clone().into(),
                online: f.online,
            })
            .collect::<Vec<_>>();
        ui.set_friends_rows(slint::ModelRc::new(slint::VecModel::from(model)));
        ui.set_social_message(self.friends_status.clone().into());
        let count = self
            .friends
            .as_ref()
            .filter(|s| s.live && !self.friends_stale)
            .map(|s| s.invites.len())
            .unwrap_or(0);
        ui.set_invite_count(
            if count == 0 {
                String::new()
            } else {
                format!("{count} convite(s) no jogo · abra Online → Amigos")
            }
            .into(),
        );
        ui.set_social_loading(self.friends_loading);
        ui.set_social_sync_enabled(!self.friends_loading && self.busy != Busy::Downloading);
    }

    fn play(&mut self) {
        if self.game_running() || self.busy == Busy::Downloading || self.friends_loading {
            return;
        }
        if install::game_in_use(&self.folder) {
            self.message = "O jogo já está aberto em outra janela.".into();
            return;
        }
        if let Some(v) = &self.active {
            match install::launch(&self.folder, v) {
                Ok(child) => {
                    self.child = Some(child);
                    self.message = "Jogo aberto.".into();
                }
                Err(err) => {
                    self.report_stage = reports::Stage::Start;
                    self.message = format!("Não consegui abrir: {err}");
                }
            }
        }
    }

    fn check(&mut self, events: mpsc::Sender<Notification>) {
        if self.busy != Busy::Idle {
            return;
        }
        self.busy = Busy::Checking;
        self.next_check = Instant::now() + Duration::from_secs(600);
        self.message = "Consultando releases oficiais…".into();
        let beta = self.prefs.beta;
        std::thread::spawn(move || {
            let result = release::client().and_then(|c| release::check(&c, beta));
            let _ = events.send(Notification::Checked(result));
        });
    }

    fn start_install(&mut self, events: mpsc::Sender<Notification>) {
        if self.busy != Busy::Idle
            || self.game_running()
            || self.friends_loading
            || install::game_in_use(&self.folder)
        {
            return;
        }
        let Some(candidate) = self.remote.clone() else {
            return;
        };
        self.busy = Busy::Downloading;
        self.progress = 0.0;
        self.message = format!("Baixando {}…", candidate.tag);
        self.cancel.store(false, Ordering::Relaxed);
        let cancel = Arc::clone(&self.cancel);
        let folder = self.folder.clone();
        std::thread::spawn(move || {
            let result = release::download_client().and_then(|c| {
                install::install(&folder, &c, &candidate, &cancel, |p, s| {
                    let _ = events.send(Notification::Progress(p, s));
                })
            });
            let _ = events.send(Notification::Installed(result));
        });
    }

    fn handle(&mut self, event: Notification) {
        match event {
            Notification::Friends(result) => {
                self.friends_loading = false;
                match result {
                    Ok(snapshot) => {
                        self.friends_stale = false;
                        if snapshot.live {
                            let new = self
                                .invite_tracker
                                .observe(snapshot.owner_key(), &snapshot.invites);
                            if self.prefs.invite_notifications {
                                invites::notify(new);
                            }
                        }
                        self.friends_status = if snapshot.friends.is_empty() {
                            format!(
                                "Conta •{} sincronizada. A lista está vazia.",
                                snapshot.owner_suffix()
                            )
                        } else {
                            format!(
                                "Conta •{} sincronizada · {} amizades",
                                snapshot.owner_suffix(),
                                snapshot.friends.len()
                            )
                        };
                        self.friends = Some(snapshot);
                    }
                    Err(e) => {
                        self.friends_stale = true;
                        self.report_stage = reports::Stage::Friends;
                        self.friends_status = if self.friends.is_some() {
                            format!("Lista anterior (desatualizada). {e}")
                        } else {
                            e.to_string()
                        };
                        self.next_friends_refresh = Instant::now() + Duration::from_secs(45);
                    }
                }
            }
            Notification::Progress(p, s) => {
                self.progress = p;
                if !self.cancel.load(Ordering::Relaxed) {
                    self.message = s;
                }
            }
            Notification::Checked(result) => {
                self.busy = Busy::Idle;
                self.no_release = false;
                match result {
                    Ok(remote) => {
                        if let Some(id) = remote.as_ref().map(|r| r.asset_id) {
                            if self.install_retry_asset != Some(id) {
                                self.install_retry_count = 0;
                                self.install_retry_at = Instant::now();
                                self.install_retry_asset = Some(id);
                            }
                        }
                        self.remote = remote;
                        self.no_release = self.remote.is_none();
                        self.message = if self.no_release {
                            format!(
                                "O canal selecionado ainda não tem pacote {} publicado.",
                                self.platform.name()
                            )
                        } else if self.newer() {
                            format!("{} está disponível.", self.remote.as_ref().unwrap().tag)
                        } else {
                            "A versão instalada já é a mais recente deste canal.".into()
                        };
                    }
                    Err(err) => {
                        self.remote = None;
                        self.report_stage = reports::Stage::Check;
                        self.message = format!("Não consegui verificar as releases: {err:#}");
                    }
                }
            }
            Notification::Installed(result) => {
                self.busy = Busy::Idle;
                match result {
                    Ok(active) => {
                        self.message = format!("{} instalada. Bora jogar.", active.tag);
                        self.active = Some(active);
                        self.install_retry_count = 0;
                        self.progress = 1.0;
                    }
                    Err(err) => {
                        if !self.cancel.load(Ordering::Relaxed) {
                            self.report_stage = reports::Stage::Install;
                        }
                        self.message = if self.cancel.load(Ordering::Relaxed) {
                            "Download cancelado.".into()
                        } else {
                            format!("Instalação não aplicada: {err:#}")
                        };
                        if self.active.is_some() {
                            self.message.push_str(" A versão instalada foi preservada.");
                        }
                        self.progress = 0.0;
                        if self.cancel.load(Ordering::Relaxed) {
                            self.auto_declined = self.remote.as_ref().map(|r| r.asset_id);
                        } else {
                            self.install_retry_count = self.install_retry_count.saturating_add(1);
                            self.install_retry_at = Instant::now()
                                + Duration::from_secs(
                                    120 * u64::from(self.install_retry_count.min(5)),
                                );
                        }
                    }
                }
            }
        }
    }

    fn tick(&mut self, tx: &mpsc::Sender<Notification>) -> bool {
        let game_closed = self
            .child
            .as_mut()
            .is_some_and(|c| c.try_wait().is_ok_and(|s| s.is_some()));
        if game_closed {
            self.child = None;
            self.invite_tracker = invites::InviteTracker::default();
            self.friends = None;
            self.friends_status =
                "Jogo fechado. Clique em Sincronizar para consultar a lista.".into();
            self.message = "Jogo fechado.".into();
        }
        if self.busy == Busy::Idle && Instant::now() >= self.next_check {
            self.check(tx.clone());
            return true;
        }
        if self.prefs.auto
            && self.active.is_some()
            && self.newer()
            && self.busy == Busy::Idle
            && !self.game_running()
            && !self.friends_loading
            && self.install_retry_count < 3
            && Instant::now() >= self.install_retry_at
            && self
                .remote
                .as_ref()
                .is_some_and(|r| Some(r.asset_id) != self.auto_declined)
        {
            self.start_install(tx.clone());
            return self.busy == Busy::Downloading || game_closed;
        }
        game_closed
    }
}

fn read_preferences(path: &Path) -> Preferences {
    fs::read(path.join("preferences.json"))
        .ok()
        .and_then(|s| serde_json::from_slice(&s).ok())
        .unwrap_or_default()
}

fn write_preferences(path: &Path, prefs: &Preferences) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(path)?;
    serde_json::to_writer(file.as_file(), prefs)?;
    file.as_file().sync_all()?;
    file.persist(path.join("preferences.json"))?;
    Ok(())
}

fn bind(ui: &Launcher, state: &Rc<RefCell<Model>>, tx: &mpsc::Sender<Notification>) {
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_primary(move || {
            let mut m = m.borrow_mut();
            if (m.newer() || !m.active_complete() && m.repairable()) && m.busy == Busy::Idle {
                m.start_install(tx.clone());
            } else {
                m.play();
            }
            if let Some(w) = w.upgrade() {
                m.paint(&w);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_play_installed(move || {
            let mut m = m.borrow_mut();
            m.play();
            if let Some(w) = w.upgrade() {
                m.paint(&w);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_refresh(move || {
            let mut m = m.borrow_mut();
            m.auto_declined = None;
            m.install_retry_count = 0;
            m.install_retry_at = Instant::now();
            m.check(tx.clone());
            if let Some(w) = w.upgrade() {
                m.paint(&w);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_repair(move || {
            let mut m = m.borrow_mut();
            if m.repairable() {
                m.start_install(tx.clone());
            }
            if let Some(w) = w.upgrade() {
                m.paint(&w);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_rollback(move || {
            let mut m = m.borrow_mut();
            if m.busy != Busy::Idle || m.game_running() || m.friends_loading || install::game_in_use(&m.folder) {
                return;
            }
            let Some(previous) = install::previous(&m.folder) else { return; };
            if !m.rollback_until.take().is_some_and(|(id, until)| id == previous.asset_id && Instant::now() < until) {
                m.rollback_until = Some((previous.asset_id, Instant::now() + Duration::from_secs(30)));
                m.message = "A versão anterior pode não ler seus saves. Vou copiar os saves locais antes de trocar. Confirme em até 30 segundos.".into();
                if let Some(ui) = w.upgrade() { m.paint(&ui); }
                return;
            }
            let rollback = (|| {
                let _profile_lock = install::lease_profile(&m.folder)?;
                let backup = saves::backup(&m.folder, &saves::profile()?)?;
                let v = install::activate_previous(&m.folder)?;
                Ok::<_, anyhow::Error>((v, backup))
            })();
            match rollback {
                Ok((v, backup)) => {
                    m.auto_declined = m.remote.as_ref().map(|r| r.asset_id);
                    m.message = format!("Versão {} restaurada. Update automático pausado.", v.tag);
                    if let Some(path) = backup {
                        m.message.push_str(&format!(" Backup dos saves locais: {}.", path.display()));
                    }
                    m.active = Some(v);
                    m.prefs.auto = false;
                    if let Some(ui) = w.upgrade() {
                        ui.set_auto_update(false);
                    }
                    if let Err(e) = write_preferences(&m.folder, &m.prefs) {
                        m.message
                            .push_str(&format!(" Não consegui salvar essa preferência: {e}."));
                    }
                }
                Err(e) => {
                    m.report_stage = reports::Stage::Restore;
                    m.message = format!("Não consegui restaurar a instalação: {e}.");
                }
            }
            if let Some(w) = w.upgrade() {
                m.paint(&w);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_cancel_transfer(move || {
            let mut m = m.borrow_mut();
            m.cancel.store(true, Ordering::Relaxed);
            m.message = "Cancelando…".into();
            if let Some(w) = w.upgrade() {
                m.paint(&w);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_preferences_changed(move || {
            if let Some(ui) = w.upgrade() {
                let mut m = m.borrow_mut();
                let update_changed =
                    m.prefs.beta != ui.get_beta() || m.prefs.auto != ui.get_auto_update();
                m.prefs.invite_notifications = ui.get_invite_notifications();
                m.prefs.beta = ui.get_beta();
                m.prefs.auto = ui.get_auto_update();
                if let Err(e) = write_preferences(&m.folder, &m.prefs) {
                    m.message = format!("Não consegui salvar as preferências: {e}.");
                } else if update_changed && m.busy == Busy::Idle {
                    m.auto_declined = None;
                    m.install_retry_count = 0;
                    m.install_retry_at = Instant::now();
                    m.remote = None;
                    m.check(tx.clone());
                }
                m.paint(&ui);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_social_refresh(move || {
            let mut m = m.borrow_mut();
            m.refresh_friends(tx.clone(), true);
            if let Some(ui) = w.upgrade() {
                m.paint(&ui);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_city_changed(move || {
            if let Some(ui) = w.upgrade() {
                let mut m = m.borrow_mut();
                m.prefs.city = ui.get_city().clamp(0, 2) as u8;
                if let Err(e) = write_preferences(&m.folder, &m.prefs) {
                    m.message = format!("Não consegui salvar a cidade: {e}.");
                    m.paint(&ui);
                }
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_generate_report(move || {
            if let Some(ui) = w.upgrade() {
                let m = m.borrow();
                let tag = m.active.as_ref().map(|a| a.tag.as_str());
                ui.set_report_draft(reports::draft(m.platform.name(), tag, m.report_stage).into());
                ui.set_report_status("Rascunho recriado com a versão e a etapa atuais.".into());
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_save_report(move || {
            if let Some(ui) = w.upgrade() {
                let m = m.borrow();
                match reports::save(&m.folder, ui.get_report_draft().as_str()) {
                    Ok(path) => ui.set_report_status(format!("Salvo em {}", path.display()).into()),
                    Err(e) => ui.set_report_status(format!("Não consegui salvar: {e}").into()),
                }
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_open_issues(move || {
            if let Some(ui) = w.upgrade() {
                let message = match open_browser(
                    "https://github.com/mibel10/CostaLivre2-Launcher/issues/new",
                ) {
                    Ok(_) => {
                        "Link solicitado. Só colaboradores têm acesso ao GitHub privado. Nada foi enviado.".into()
                    }
                    Err(e) => format!("Não consegui abrir o GitHub: {e}."),
                };
                ui.set_report_status(message.into());
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_releases(move || {
            let url = format!("https://github.com/{}/releases", release::REPO);
            let result = open_browser(&url);
            if let Err(e) = result {
                let mut m = m.borrow_mut();
                m.message = format!("Não consegui abrir o navegador: {e}.");
                if let Some(w) = w.upgrade() {
                    w.set_page(0);
                    m.paint(&w);
                }
            }
        });
    }
}

fn open_browser(url: &str) -> std::io::Result<Child> {
    #[cfg(windows)]
    {
        Command::new("rundll32.exe")
            .arg("url.dll,FileProtocolHandler")
            .arg(url)
            .spawn()
    }
    #[cfg(not(windows))]
    {
        Command::new("xdg-open").arg(url).spawn()
    }
}

type UiAction = (&'static str, fn(&Launcher));
fn primary_action_id(ui: &Launcher) -> &'static str {
    match ui.get_action_text().as_str() {
        "Atualizar" => "Atualizar",
        "Instalar" => "Instalar",
        "Reparar" => "Reparar",
        _ => "Jogar",
    }
}

fn page_actions(ui: &Launcher) -> Vec<UiAction> {
    let mut a: Vec<UiAction> = Vec::new();
    match ui.get_page() {
        0 => {
            if ui.get_action_enabled() {
                a.push((primary_action_id(ui), Launcher::invoke_primary));
            }
            if ui.get_has_game() && ui.get_action_text() != "Jogar" && !ui.get_download_running() {
                a.push(("Jogar instalada", Launcher::invoke_play_installed));
            }
            if ui.get_download_running() {
                a.push(("Cancelar download", Launcher::invoke_cancel_transfer));
            } else if !ui.get_busy() {
                a.push(("Buscar update", Launcher::invoke_refresh));
            }
        }
        1 => a.push(("Abrir releases", Launcher::invoke_releases)),
        2 if ui.get_social_sync_enabled() => {
            a.push(("Sincronizar amigos", Launcher::invoke_social_refresh))
        }
        3 => {
            if ui.get_can_repair() {
                a.push(("Reparar", Launcher::invoke_repair));
            }
            if ui.get_can_rollback() {
                a.push(("Voltar de versão", Launcher::invoke_rollback));
            }
            if ui.get_download_running() {
                a.push(("Cancelar download", Launcher::invoke_cancel_transfer));
            }
        }
        4 => {
            if !ui.get_busy() {
                a.push(("Alternar auto-update", |w| {
                    w.set_auto_update(!w.get_auto_update());
                    w.invoke_preferences_changed();
                }));
                a.push(("Alternar beta", |w| {
                    w.set_beta(!w.get_beta());
                    w.invoke_preferences_changed();
                }));
            }
            a.push(("Alternar alertas de convite", |w| {
                w.set_invite_notifications(!w.get_invite_notifications());
                w.invoke_preferences_changed();
            }));
            a.push(("Trocar cidade do fundo", |w| {
                w.set_city((w.get_city() + 1) % 3)
            }));
        }
        5 => {
            a.push(("Salvar rascunho", Launcher::invoke_save_report));
            a.push(("Abrir GitHub privado", Launcher::invoke_open_issues));
        }
        _ => {}
    }
    a
}

#[derive(Default)]
struct PadUi {
    tab: i32,
    focus: Option<&'static str>,
}
fn poll_pad(ui: &Launcher, pad: &mut GamepadInput, nav: &mut PadUi) {
    let focused = ui
        .window()
        .with_winit_window(|w| w.has_focus())
        .unwrap_or(false);
    if ui.get_page() != nav.tab {
        nav.tab = ui.get_page();
        nav.focus = None;
    }
    for ev in pad.poll(focused) {
        match ev {
            PadAction::PreviousTab => ui.set_page((ui.get_page() - 1).rem_euclid(6)),
            PadAction::NextTab => ui.set_page((ui.get_page() + 1).rem_euclid(6)),
            PadAction::Back => ui.set_page(0),
            PadAction::PreviousAction | PadAction::NextAction => {
                let actions = page_actions(ui);
                let n = actions.len();
                if n > 0 {
                    let current = actions.iter().position(|a| Some(a.0) == nav.focus);
                    let idx = match current {
                        Some(i) if ev == PadAction::NextAction => (i + 1) % n,
                        Some(i) => (i + n - 1) % n,
                        None if ev == PadAction::NextAction => 0,
                        None => n - 1,
                    };
                    nav.focus = Some(actions[idx].0);
                }
            }
            PadAction::Confirm => {
                if let Some((_, f)) = page_actions(ui).iter().find(|a| Some(a.0) == nav.focus) {
                    f(ui);
                } else {
                    // If the selected action disappeared, do not execute its replacement.
                    nav.focus = None;
                }
            }
        }
        if ui.get_page() != nav.tab {
            nav.tab = ui.get_page();
            nav.focus = None;
        }
    }
    let hint = if pad.status() == PadStatus::Connected {
        let actions = page_actions(ui);
        if nav.focus.is_none() {
            nav.focus = actions.first().map(|a| a.0);
        }
        match actions.iter().find(|a| Some(a.0) == nav.focus) {
            Some((label, _)) => format!("LB/RB  Abas · ↑↓  Ações\nA  {label}"),
            None => "LB/RB  Abas · ↑↓  Escolher ação · B  Início".into(),
        }
    } else {
        String::new()
    };
    if hint.as_str() != ui.get_controller_hint().as_str() {
        ui.set_controller_hint(hint.into());
    }
}

fn main() -> Result<()> {
    let platform = Platform::current()?;
    if std::env::args().any(|a| a == "--check-release") {
        match release::check(&release::client()?, true)? {
            Some(v) => println!(
                "{}: pacote {} selecionado ({:.0} MB)",
                v.tag,
                platform.name(),
                v.size as f64 / 1e6
            ),
            None => println!(
                "Nenhum pacote {} publicado em {}.",
                platform.name(),
                release::REPO
            ),
        }
        return Ok(());
    }
    let root = install::default_root();
    let _lock = install::lock(&root)?;
    let ui = Launcher::new().context("abrir interface Slint")?;
    ui.set_platform_label(platform.name().into());
    let prefs = read_preferences(&root);
    ui.set_beta(prefs.beta);
    ui.set_auto_update(prefs.auto);
    ui.set_invite_notifications(prefs.invite_notifications);
    ui.set_city(i32::from(prefs.city.min(2)));
    ui.set_trust_text(
        if release::SIGNING_KEY.is_some() {
            "Pacotes exigem manifesto Ed25519 e SHA-256."
        } else {
            "Pacotes oficiais: o SHA-256 publicado pelo GitHub é obrigatório."
        }
        .into(),
    );
    let active = install::selected(&root);
    let state = Rc::new(RefCell::new(Model {
        folder: root,
        platform,
        active,
        remote: None,
        busy: Busy::Idle,
        message: String::new(),
        progress: 0.0,
        child: None,
        cancel: Arc::new(AtomicBool::new(false)),
        prefs,
        next_check: Instant::now(),
        no_release: false,
        auto_declined: None,
        install_retry_at: Instant::now(),
        install_retry_count: 0,
        install_retry_asset: None,
        rollback_until: None,
        friends_loading: false,
        friends_stale: false,
        game_external: false,
        friends_status: "Abra o jogo e conecte ao menu Amigos. Depois clique em Sincronizar."
            .into(),
        friends: None,
        next_friends_refresh: Instant::now(),
        invite_tracker: invites::InviteTracker::default(),
        report_stage: reports::Stage::default(),
    }));
    let (tx, rx) = mpsc::channel();
    bind(&ui, &state, &tx);
    let weak = ui.as_weak();
    let timer = Timer::default();
    {
        let mut state = state.borrow_mut();
        state.check(tx.clone());
        state.paint(&ui);
    }
    let state_timer = Rc::clone(&state);
    let pad = RefCell::new(GamepadInput::new());
    let nav = RefCell::new(PadUi::default());
    let mut next_game_probe = Instant::now();
    timer.start(TimerMode::Repeated, Duration::from_millis(55), move || {
        if let Some(ui) = weak.upgrade() {
            let mut model = state_timer.borrow_mut();
            let mut changed = false;
            for event in rx.try_iter() {
                model.handle(event);
                changed = true;
            }
            if Instant::now() >= next_game_probe {
                next_game_probe = Instant::now() + Duration::from_secs(2);
                let running = install::game_in_use(&model.folder);
                changed |= model.game_external != running;
                model.game_external = running;
            }
            if (ui.get_page() == 2 || model.prefs.invite_notifications)
                && (model.game_running() || model.friends.as_ref().is_some_and(|v| v.live))
                && Instant::now() >= model.next_friends_refresh
                && !model.friends_loading
                && model.busy != Busy::Downloading
            {
                model.refresh_friends(tx.clone(), false);
                changed = true;
            }
            if model.tick(&tx) || changed {
                model.paint(&ui);
            }
            drop(model);
            poll_pad(&ui, &mut pad.borrow_mut(), &mut nav.borrow_mut());
        }
    });
    ui.run()?;
    state.borrow().cancel.store(true, Ordering::Relaxed);
    Ok(())
}
