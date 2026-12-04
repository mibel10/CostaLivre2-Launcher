#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::{Context, Result};
use costa_livre_launcher::{
    install::{self, Installed},
    release::{self, Candidate, Platform},
};
use serde::{Deserialize, Serialize};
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
    friends_loading: bool,
    friends_status: String,
    friends: Option<costa_livre_launcher::social::Snapshot>,
    next_friends_refresh: Instant,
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

    fn paint(&self, ui: &Launcher) {
        self.paint_friends(ui);
        let has_game = self.active.is_some();
        let downloading = self.busy == Busy::Downloading;
        let running = self.child.is_some();
        let action = if running {
            "Jogo aberto"
        } else if downloading {
            "Instalando…"
        } else if self.busy == Busy::Checking && !has_game {
            "Consultando…"
        } else if self.newer() {
            if has_game { "Atualizar" } else { "Instalar" }
        } else if has_game {
            "Jogar"
        } else {
            "Sem release"
        };
        ui.set_action_text(action.into());
        ui.set_action_enabled(
            !running
                && !downloading
                && (has_game || self.remote.is_some() && self.busy == Busy::Idle),
        );
        ui.set_has_game(has_game && !running && !self.friends_loading);
        ui.set_busy(self.busy != Busy::Idle);
        ui.set_download_running(downloading);
        ui.set_can_repair(self.busy == Busy::Idle && !running && self.repairable());
        ui.set_can_rollback(
            self.busy == Busy::Idle && !running && install::previous(&self.folder).is_some(),
        );
        ui.set_progress(self.progress);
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
        let game_open = self.child.is_some();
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
        ui.set_social_loading(self.friends_loading);
        ui.set_social_sync_enabled(!self.friends_loading && self.busy != Busy::Downloading);
    }

    fn play(&mut self) {
        if self.child.is_some() || self.busy == Busy::Downloading || self.friends_loading {
            return;
        }
        if let Some(v) = &self.active {
            match install::launch(&self.folder, v) {
                Ok(child) => {
                    self.child = Some(child);
                    self.message = "Jogo aberto.".into();
                }
                Err(err) => self.message = format!("Não consegui abrir: {err}"),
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
        if self.busy != Busy::Idle || self.child.is_some() || self.friends_loading {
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
            let result = release::client().and_then(|c| {
                install::install(&folder, &c, &candidate, &cancel, |p, s| {
                    let _ = events.send(Notification::Progress(p, s));
                })
            });
            let _ = events.send(Notification::Installed(result));
        });
    }

    fn handle(&mut self, event: Notification, sender: mpsc::Sender<Notification>) {
        match event {
            Notification::Friends(result) => {
                self.friends_loading = false;
                match result {
                    Ok(snapshot) => {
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
                        self.friends = None;
                        self.friends_status = e.to_string();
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
                        if self.prefs.auto
                            && self.active.is_some()
                            && self.newer()
                            && self
                                .remote
                                .as_ref()
                                .is_some_and(|r| Some(r.asset_id) != self.auto_declined)
                        {
                            self.start_install(sender);
                        }
                    }
                    Err(err) => {
                        self.remote = None;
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
                        self.progress = 1.0;
                    }
                    Err(err) => {
                        self.message = if self.cancel.load(Ordering::Relaxed) {
                            "Download cancelado.".into()
                        } else {
                            format!("Instalação não aplicada: {err:#}")
                        };
                        if self.active.is_some() {
                            self.message.push_str(" A versão instalada foi preservada.");
                        }
                        self.progress = 0.0;
                        self.auto_declined = self.remote.as_ref().map(|r| r.asset_id);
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
            self.message = "Jogo fechado.".into();
            if self.prefs.auto
                && self.newer()
                && self
                    .remote
                    .as_ref()
                    .is_some_and(|r| Some(r.asset_id) != self.auto_declined)
            {
                self.start_install(tx.clone());
            }
        }
        if self.busy == Busy::Idle && Instant::now() >= self.next_check {
            self.check(tx.clone());
            return true;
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
            if m.newer() && m.busy == Busy::Idle {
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
            if m.busy != Busy::Idle || m.child.is_some() {
                return;
            }
            match install::activate_previous(&m.folder) {
                Ok(v) => {
                    m.auto_declined = m.remote.as_ref().map(|r| r.asset_id);
                    m.message = format!("Versão {} restaurada. Update automático pausado.", v.tag);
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
                Err(e) => m.message = format!("Não consegui restaurar a instalação: {e}."),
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
                if m.busy != Busy::Idle {
                    return;
                }
                m.prefs = Preferences {
                    beta: ui.get_beta(),
                    auto: ui.get_auto_update(),
                };
                if let Err(e) = write_preferences(&m.folder, &m.prefs) {
                    m.message = format!("Não consegui salvar as preferências: {e}.");
                } else {
                    m.auto_declined = None;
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
        ui.on_releases(move || {
            let url = format!("https://github.com/{}/releases", release::REPO);
            let result = if cfg!(windows) {
                Command::new("rundll32.exe")
                    .arg("url.dll,FileProtocolHandler")
                    .arg(&url)
                    .spawn()
            } else {
                Command::new("xdg-open").arg(&url).spawn()
            };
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
    ui.set_location_text(root.display().to_string().into());
    ui.set_trust_text(
        if release::SIGNING_KEY.is_some() {
            "Pacotes exigem manifesto Ed25519 e SHA-256."
        } else {
            "Pacotes oficiais: o SHA-256 publicado pelo GitHub é obrigatório."
        }
        .into(),
    );
    let active = install::installed(&root);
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
        friends_loading: false,
        friends_status: "Abra o jogo e conecte ao menu Amigos. Depois clique em Sincronizar."
            .into(),
        friends: None,
        next_friends_refresh: Instant::now(),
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
    timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
        if let Some(ui) = weak.upgrade() {
            let mut model = state_timer.borrow_mut();
            let mut changed = false;
            for event in rx.try_iter() {
                model.handle(event, tx.clone());
                changed = true;
            }
            if ui.get_page() == 2
                && model.child.is_some()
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
        }
    });
    ui.run()?;
    state.borrow().cancel.store(true, Ordering::Relaxed);
    Ok(())
}
